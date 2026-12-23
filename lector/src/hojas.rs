//! Excel y CSV: cada fila con sus encabezados, para que se entienda sola.

use std::collections::HashMap;
use std::io::{Cursor, Read, Seek};

use calamine::{DataRef, Reader, Sheets, Xlsx, open_workbook_auto_from_rs};
use xberg::PageContent;

use crate::formatos::{Falla, Lugar, Partes, Ubicacion};

/// Cabe en un fragmento del cerebro, que admite 2,000.
const CARACTERES_MAXIMOS: usize = 1_800;

/// En qué fila empieza y termina lo escrito en cada hoja, contando desde 1.
pub type Filas = HashMap<String, (usize, usize)>;

pub fn es_libro(tipo: &str) -> bool {
    tipo.contains("spreadsheet") || tipo.contains("ms-excel")
}

/// `xberg` entrega las filas sin decir en cuál empiezan. Lo que no se pueda saber, falta.
pub fn primeras_filas(bytes: &[u8], tipo: &str) -> Filas {
    if !es_libro(tipo) {
        return Filas::new();
    }
    let mut filas = Filas::new();
    match open_workbook_auto_from_rs(Cursor::new(bytes)) {
        Ok(Sheets::Xlsx(mut libro)) => {
            for hoja in libro.sheet_names() {
                if let Some(rango) = rango_xlsx(&mut libro, &hoja) {
                    filas.insert(hoja, rango);
                }
            }
        }
        // En los demás formatos una hoja tiene un tamaño máximo razonable.
        Ok(mut libro) => {
            for (hoja, rango) in libro.worksheets() {
                if let (Some(inicio), Some(fin)) = (rango.start(), rango.end()) {
                    filas.insert(hoja, (inicio.0 as usize + 1, fin.0 as usize + 1));
                }
            }
        }
        Err(_) => {}
    }
    filas
}

/// Celda por celda: una hoja puede decir que mide un millón de filas y tener dos.
fn rango_xlsx<R: Read + Seek>(libro: &mut Xlsx<R>, hoja: &str) -> Option<(usize, usize)> {
    let mut celdas = libro.worksheet_cells_reader(hoja).ok()?;
    let mut rango: Option<(usize, usize)> = None;
    while let Some(celda) = celdas.next_cell().ok()? {
        if matches!(celda.get_value(), DataRef::Empty) {
            continue;
        }
        let fila = celda.get_position().0 as usize + 1;
        rango = Some(rango.map_or((fila, fila), |(a, b)| (a.min(fila), b.max(fila))));
    }
    rango
}

pub fn hoja(pagina: &PageContent, filas: &Filas, lugar: &Lugar, partes: &mut Partes) {
    let nombre = pagina.sheet_name.clone().unwrap_or_default();
    let tablas: Vec<_> = pagina.tables.iter().collect();
    let [tabla] = tablas[..] else {
        // Una hoja casi vacía pero enorme sale de otra forma, o sin tabla si no tiene nada.
        if pagina.is_blank != Some(true) {
            partes.agregar(lugar.con([("hoja", nombre.into())]), &pagina.content);
        }
        return;
    };
    // Si no son las mismas filas, el número sería falso.
    let primera = filas
        .get(&nombre)
        .filter(|(inicio, fin)| fin - inicio + 1 == tabla.cells.len())
        .map(|(inicio, _)| *inicio);
    let ubicar = |fila: usize| {
        let fila = primera.map(|primera| ("fila", (primera + fila).into()));
        lugar.con([("hoja", nombre.as_str().into())].into_iter().chain(fila))
    };
    renglones(tabla.cells.iter().map(Vec::as_slice), ubicar, partes);
}

pub fn csv(texto: &str, lugar: &Lugar, partes: &mut Partes) -> Result<(), Falla> {
    let mut lector = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(separador(texto))
        .from_reader(texto.as_bytes());
    let filas: Vec<Vec<String>> = lector
        .records()
        .map(|fila| fila.map(|fila| fila.iter().map(str::to_owned).collect()))
        .collect::<Result<_, _>>()
        .map_err(|_| Falla::Danado)?;
    let ubicar = |fila: usize| lugar.con([("fila", (fila + 1).into())]);
    renglones(filas.iter().map(Vec::as_slice), ubicar, partes);
    Ok(())
}

/// El que más aparece en el primer renglón, fuera de comillas.
fn separador(texto: &str) -> u8 {
    let mut entre_comillas = false;
    let mut cuentas = [(b',', 0), (b';', 0), (b'\t', 0), (b'|', 0)];
    for byte in texto.trim_start().bytes() {
        match byte {
            b'"' => entre_comillas = !entre_comillas,
            _ if entre_comillas => {}
            b'\n' => break,
            _ => {
                for (separador, cuenta) in &mut cuentas {
                    *cuenta += usize::from(*separador == byte);
                }
            }
        }
    }
    // Con empate gana el primero: `max_by_key` se queda con el último.
    let (separador, _) = cuentas
        .into_iter()
        .rev()
        .max_by_key(|(_, cuenta)| *cuenta)
        .unwrap();
    separador
}

/// La primera fila son los encabezados. Una hoja de una sola fila se escribe tal cual.
fn renglones<'a>(
    mut filas: impl ExactSizeIterator<Item = &'a [String]>,
    ubicar: impl Fn(usize) -> Ubicacion,
    partes: &mut Partes,
) {
    let sola = filas.len() == 1;
    let Some(encabezados) = filas.next() else {
        return;
    };
    if sola {
        partes.agregar(ubicar(0), &escribir(&[], encabezados));
        return;
    }
    let mut desde = 0;
    let mut junto = String::new();
    for (fila, celdas) in (1..).zip(filas) {
        if partes.lleno() {
            break;
        }
        let renglon = escribir(encabezados, celdas);
        if renglon.is_empty() {
            continue;
        }
        let largo = junto.chars().count() + 1 + renglon.chars().count();
        if !junto.is_empty() && largo > CARACTERES_MAXIMOS {
            partes.agregar(ubicar(desde), &junto);
            junto.clear();
        }
        if junto.is_empty() {
            desde = fila;
        } else {
            junto.push('\n');
        }
        junto.push_str(&renglon);
    }
    partes.agregar(ubicar(desde), &junto);
}

fn escribir(encabezados: &[String], celdas: &[String]) -> String {
    let una_linea = |texto: &str| texto.split_whitespace().collect::<Vec<_>>().join(" ");
    let datos = celdas.iter().enumerate().filter_map(|(columna, celda)| {
        let celda = una_linea(celda);
        let encabezado = una_linea(encabezados.get(columna).map_or("", String::as_str));
        match (celda.is_empty(), encabezado.is_empty()) {
            (true, _) => None,
            (_, true) => Some(celda),
            _ => Some(format!("{encabezado}: {celda}")),
        }
    });
    datos.collect::<Vec<_>>().join(" | ")
}
