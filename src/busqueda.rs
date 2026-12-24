//! Encontrar gastando pocos tokens: primero fichas cortas y después un fragmento a la vez.
//!
//! El permiso se aplica dos veces: las funciones de la base (0005) solo devuelven
//! identificadores de lo visible, y lo que hay en ellos se lee con RLS.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auditoria::Entrega;
use crate::contexto::Contexto;
use crate::sesion::{ErrorSesion, Sesion};
use crate::turnos::{Lectura, TurnoDeLectura};

const FICHAS_MAXIMAS: i32 = 10;
const NODOS_MAXIMOS: i32 = 5;
const CONSULTA_MAXIMA: usize = 500;
pub(crate) const TOKENS_POR_BUSQUEDA: usize = 1500;
const TOKENS_POR_FRAGMENTO: usize = 800;
pub(crate) const CARACTERES_POR_TOKEN: usize = 3;

/// Lo que se muestra del texto y del título, en caracteres. Si no cabe todo en el límite se
/// prueba la medida siguiente.
const MEDIDAS: [(usize, usize); 8] = [
    (240, 200),
    (200, 200),
    (160, 200),
    (120, 200),
    (120, 120),
    (80, 80),
    (60, 60),
    // Aquí caben siempre 10 fichas y 5 nodos, aunque JSON escriba cada carácter con dos.
    (40, 40),
];
/// De dónde está cada fragmento: una hoja o un archivo pueden tener un nombre largo.
const UBICACION_MAXIMA: usize = 120;
/// Del nombre de cada nodo. En la última medida va como el título.
const NOMBRE_MAXIMO: usize = 80;

/// Encierran lo encontrado. Son caracteres sin significado propio; si el texto los trae, se
/// cambian por espacios.
const ABRE: char = '\u{e000}';
const CIERRA: char = '\u{e001}';

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Resultado {
    pub fichas: Vec<Ficha>,
    /// Los más mencionados en los fragmentos de esas fichas, una sola vez.
    pub nodos: Vec<NodoBreve>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct NodoBreve {
    pub id: Uuid,
    /// Como se escribió en el más reciente de esos fragmentos.
    pub nombre: String,
    pub tipo: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Ficha {
    pub fragmento: Uuid,
    pub documento: Uuid,
    pub titulo: String,
    pub ubicacion: String,
    /// Una parte del texto, en un solo renglón, con lo que se buscó.
    pub extracto: String,
    /// El día en que se subió, en la zona horaria de la empresa.
    pub fecha: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct FragmentoAbierto {
    pub documento: Uuid,
    pub titulo: String,
    pub ubicacion: String,
    pub fecha: String,
    /// Dice que el texto no está completo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aviso: Option<&'static str>,
    pub texto: String,
}

/// Los nodos salen de los mismos fragmentos.
impl Entrega for Resultado {
    fn entregados(&self) -> Vec<Uuid> {
        self.fichas.iter().map(|ficha| ficha.documento).collect()
    }
}

impl Entrega for FragmentoAbierto {
    fn entregados(&self) -> Vec<Uuid> {
        vec![self.documento]
    }
}

#[derive(Debug)]
pub enum ErrorBusqueda {
    Sesion(ErrorSesion),
    ConsultaLarga,
    MuchasPalabras,
    MuchasAlternativas,
    /// Ese sujeto, o todos juntos, ya tienen tantas búsquedas como se pueden atender.
    MuchasBusquedas,
    /// Ya hay tantas lecturas de cualquier tipo como se pueden atender.
    MuchasLecturas,
    /// La base no terminó a tiempo.
    Tardanza,
    Base(sqlx::Error),
}

impl From<ErrorSesion> for ErrorBusqueda {
    fn from(error: ErrorSesion) -> Self {
        Self::Sesion(error)
    }
}

impl From<sqlx::Error> for ErrorBusqueda {
    fn from(error: sqlx::Error) -> Self {
        if tiene_codigo(&error, "57014") {
            // `query_canceled`: pasó del límite que pone `leer_como`.
            Self::Tardanza
        } else if tiene_codigo(&error, "CB001") {
            // Este y el siguiente los pone `interpretar_consulta`.
            Self::MuchasPalabras
        } else if tiene_codigo(&error, "CB002") {
            Self::MuchasAlternativas
        } else {
            Self::Base(error)
        }
    }
}

pub(crate) fn tiene_codigo(error: &sqlx::Error, codigo: &str) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.code())
        .is_some_and(|este| este == codigo)
}

/// Se calcula igual para cualquier modelo, sin depender de ninguno.
pub fn tokens_aprox(texto: &str) -> usize {
    texto.chars().count().div_ceil(CARACTERES_POR_TOKEN)
}

/// Hasta 10 fichas de lo publicado que esa sesión puede ver, de la más a la menos relevante, y
/// los nodos que más mencionan. Todo, ya como JSON, no pasa de 1,500 tokens.
///
/// Varias palabras deben estar todas; entre comillas, juntas. «OR» separa alternativas y «-»
/// antes de una palabra la excluye.
pub async fn buscar(
    contexto: &Contexto,
    sesion: &Sesion,
    consulta: &str,
) -> Result<Resultado, ErrorBusqueda> {
    let consulta = interpretar(consulta)?;
    if consulta.is_empty() {
        // Un token revocado se rechaza aunque no haya nada que buscar.
        let turno = turno(contexto, sesion, Lectura::Otra).await?;
        contexto.bases.leer_sesion(turno, sesion).await?;
        return Ok(Resultado::default());
    }
    let (filas, nodos) = encontrar(contexto, sesion, &consulta).await?;
    Ok(ajustar_resultado(&filas, &nodos))
}

pub(crate) async fn turno(
    contexto: &Contexto,
    sesion: &Sesion,
    lectura: Lectura,
) -> Result<TurnoDeLectura, ErrorBusqueda> {
    let turno = contexto.lecturas.tomar(sesion.sujeto, lectura).await;
    turno.ok_or(match lectura {
        Lectura::Busqueda => ErrorBusqueda::MuchasBusquedas,
        _ => ErrorBusqueda::MuchasLecturas,
    })
}

async fn encontrar(
    contexto: &Contexto,
    sesion: &Sesion,
    consulta: &str,
) -> Result<(Vec<Fila>, Vec<NodoBreve>), ErrorBusqueda> {
    let turno = turno(contexto, sesion, Lectura::Busqueda).await?;
    let mut tx = contexto.bases.leer_sesion(turno, sesion).await?;
    // Cada forma de leer el texto encuentra palabras que la otra no: «facturación» y
    // «facturaciones» coinciden solo con acentos; «antigüedad» y «antiguedad», solo sin ellos.
    let filas: sqlx::Result<Vec<Fila>> = sqlx::query_as(
        "SELECT f.id AS fragmento, d.id AS documento, d.titulo, f.ubicacion::text AS ubicacion,
                to_char(d.creado AT TIME ZONE $3, 'YYYY-MM-DD') AS fecha,
                ts_headline('spanish', t.texto, q.marcas, $4) AS con_acentos,
                ts_headline('espanol_sin_acentos', t.texto, q.marcas, $4) AS sin_acentos
         FROM buscar_candidatos($1, $2) c
         JOIN fragmentos f ON f.id = c.id
         JOIN documentos d ON d.id = f.documento_id
         CROSS JOIN LATERAL (SELECT translate(f.texto, $5, '  ') AS texto) t
         CROSS JOIN interpretar_consulta($1) q
         ORDER BY c.rango DESC, d.creado DESC, f.id",
    )
    .bind(consulta)
    .bind(FICHAS_MAXIMAS)
    .bind(&contexto.zona_horaria)
    .bind(format!(
        "HighlightAll=true, StartSel={ABRE}, StopSel={CIERRA}"
    ))
    .bind(format!("{ABRE}{CIERRA}"))
    .fetch_all(&mut *tx)
    .await;
    let filas = match filas {
        // `program_limit_exceeded`: nada coincide con algo tan enredado.
        Err(error) if tiene_codigo(&error, "54000") => Vec::new(),
        filas => filas?,
    };
    let nodos = if filas.is_empty() {
        Vec::new()
    } else {
        nodos_de(&mut tx, &filas).await?
    };
    tx.terminar().await?;
    Ok((filas, nodos))
}

/// Los nodos que están en más de esos fragmentos; a igual número, los de la primera ficha.
async fn nodos_de(tx: &mut PgConnection, filas: &[Fila]) -> sqlx::Result<Vec<NodoBreve>> {
    let fragmentos: Vec<Uuid> = filas.iter().map(|fila| fila.fragmento).collect();
    sqlx::query_as(
        "SELECT n.nodo AS id, m.nombre_visto AS nombre, n.tipo
         FROM nodos_de_fragmentos($1, $2) n
         JOIN menciones m ON m.documento_id = n.documento AND m.nodo_id = n.nodo
                         AND m.fragmento_id = n.fragmento AND m.nombre_visto = n.nombre
         ORDER BY n.lugar",
    )
    .bind(fragmentos)
    .bind(NODOS_MAXIMOS)
    .fetch_all(tx)
    .await
}

/// Lo que se escribió, como lo espera `interpretar_consulta`. Sin nada que buscar queda vacío.
pub(crate) fn interpretar(consulta: &str) -> Result<String, ErrorBusqueda> {
    if consulta.trim().chars().count() > CONSULTA_MAXIMA {
        return Err(ErrorBusqueda::ConsultaLarga);
    }
    let consulta = sin_guiones_sueltos(&consulta.replace(char::is_control, " "));
    let mut alternativas = vec![Vec::new()];
    let mut resto = consulta.trim_start();
    while !resto.is_empty() {
        let (signo, sin_guion) = match resto.strip_prefix('-') {
            Some(sin_guion) => ('-', sin_guion),
            None => ('+', resto),
        };
        let (texto, siguiente) = match sin_guion.strip_prefix('"') {
            Some(frase) => frase.split_once('"').unwrap_or((frase, "")),
            None => sin_guion.split_at(
                sin_guion
                    .find(|c: char| c.is_whitespace() || c == '"')
                    .unwrap_or(sin_guion.len()),
            ),
        };
        if resto.starts_with(texto) && texto.eq_ignore_ascii_case("or") {
            alternativas.push(Vec::new());
        } else if texto.contains(char::is_alphanumeric) {
            // Lo que no trae letras ni números no busca nada.
            let actual = alternativas.last_mut().expect("empieza con una");
            actual.push(format!("{signo}{texto}"));
        }
        resto = siguiente.trim_start();
    }
    // Con solo exclusiones no hay nada que buscar.
    alternativas.retain(|terminos| terminos.iter().any(|t| t.starts_with('+')));
    let alternativas: Vec<String> = alternativas.iter().map(|t| t.join("\n")).collect();
    Ok(alternativas.join("\n\n"))
}

/// Deja solo los guiones que excluyen o unen: uno normal junto a una palabra. Los demás son
/// adorno y separan, igual que en el texto guardado.
fn sin_guiones_sueltos(texto: &str) -> String {
    // El primero, después del normal, es el guion invisible que solo marca dónde partir.
    let guion = |c: &char| "-\u{ad}‐‑‒–—―−﹘﹣－".contains(*c);
    let caracteres: Vec<char> = texto.chars().collect();
    let es_guion = |i: usize| caracteres.get(i).is_some_and(guion);
    caracteres
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let solo = c == '-' && !es_guion(i + 1) && (i == 0 || !es_guion(i - 1));
            let junto = caracteres.get(i + 1).is_some_and(|c| !c.is_whitespace());
            if guion(&c) && !(solo && junto) {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Un fragmento con su fuente, o `None` si no existe, no lo puede ver, es de una versión
/// anterior o está en la papelera. Ya como JSON, no pasa de 800 tokens.
pub async fn abrir_fragmento(
    contexto: &Contexto,
    sesion: &Sesion,
    id: Uuid,
) -> Result<Option<FragmentoAbierto>, ErrorBusqueda> {
    let turno = turno(contexto, sesion, Lectura::Otra).await?;
    let mut tx = contexto.bases.leer_sesion(turno, sesion).await?;
    let fila: Option<(Uuid, String, String, String, String)> = sqlx::query_as(
        "SELECT d.id, d.titulo, f.ubicacion::text,
                to_char(d.creado AT TIME ZONE $2, 'YYYY-MM-DD'), f.texto
         FROM fragmento_para_abrir($1) permitido (id)
         JOIN fragmentos f ON f.id = permitido.id
         JOIN documentos d ON d.id = f.documento_id",
    )
    .bind(id)
    .bind(&contexto.zona_horaria)
    .fetch_optional(&mut *tx)
    .await?;
    tx.terminar().await?;
    Ok(fila.map(|(documento, titulo, ubicacion, fecha, texto)| {
        ajustar_fragmento(FragmentoAbierto {
            documento,
            titulo,
            ubicacion: recortar(&ubicacion_legible(&ubicacion), UBICACION_MAXIMA),
            fecha,
            aviso: None,
            texto,
        })
    }))
}

#[derive(sqlx::FromRow)]
struct Fila {
    fragmento: Uuid,
    documento: Uuid,
    titulo: String,
    ubicacion: String,
    fecha: String,
    con_acentos: String,
    sin_acentos: String,
}

fn ajustar_resultado(filas: &[Fila], nodos: &[NodoBreve]) -> Resultado {
    let textos: Vec<Marcado> = filas
        .iter()
        .map(|fila| Marcado::leer(&fila.con_acentos, &fila.sin_acentos))
        .collect();
    let con_medida = |(extracto, titulo): (usize, usize)| Resultado {
        fichas: filas
            .iter()
            .zip(&textos)
            .map(|(fila, texto)| Ficha {
                fragmento: fila.fragmento,
                documento: fila.documento,
                titulo: recortar(&fila.titulo, titulo),
                // Menos que el título, para que en la última medida sigan cabiendo todas.
                ubicacion: recortar(
                    &ubicacion_legible(&fila.ubicacion),
                    (titulo * 3 / 4).min(UBICACION_MAXIMA),
                ),
                extracto: texto.extracto(extracto),
                fecha: fila.fecha.clone(),
            })
            .collect(),
        nodos: nodos
            .iter()
            .map(|nodo| NodoBreve {
                nombre: recortar(&nodo.nombre, titulo.min(NOMBRE_MAXIMO)),
                ..nodo.clone()
            })
            .collect(),
    };
    let cabe = |resultado: &Resultado| tokens_aprox(&como_json(resultado)) <= TOKENS_POR_BUSQUEDA;
    if let Some(resultado) = MEDIDAS.into_iter().map(con_medida).find(cabe) {
        return resultado;
    }
    let mut resultado = con_medida(MEDIDAS[MEDIDAS.len() - 1]);
    // Sin todas las fichas, los nodos ya no serían los suyos.
    resultado.nodos.clear();
    while !cabe(&resultado) {
        resultado.fichas.pop();
    }
    resultado
}

/// En un solo renglón y con «…» si se cortó.
pub(crate) fn recortar(texto: &str, maximo: usize) -> String {
    Marcado::sin_marcas(texto).extracto(maximo)
}

/// Corta el texto solo si la respuesta completa pasa del límite, y lo avisa.
fn ajustar_fragmento(mut abierto: FragmentoAbierto) -> FragmentoAbierto {
    if tokens_aprox(&como_json(&abierto)) <= TOKENS_POR_FRAGMENTO {
        return abierto;
    }
    abierto.aviso = Some("El texto se cortó: con él, la respuesta pasa de 800 tokens.");
    let texto: Vec<char> = std::mem::take(&mut abierto.texto).chars().collect();
    let resto = como_json(&abierto).chars().count();
    let mut disponible = (TOKENS_POR_FRAGMENTO * CARACTERES_POR_TOKEN).saturating_sub(resto);
    let caben = texto
        .iter()
        .take_while(|c| {
            // Sin las comillas. JSON escribe algunos caracteres con dos o con seis.
            let ocupa = como_json(c).chars().count() - 2;
            let cabe = ocupa <= disponible;
            disponible = disponible.saturating_sub(ocupa);
            cabe
        })
        .count();
    abierto.texto = texto[..fin_limpio(&texto, 0, caben)].iter().collect();
    abierto
}

pub(crate) fn como_json(valor: &impl Serialize) -> String {
    serde_json::to_string(valor).expect("son textos e identificadores")
}

/// `{"renglon": 3}` queda como «renglón 3». Sin datos es la ficha del archivo. Lo más preciso va
/// primero, por si hay que recortar.
fn ubicacion_legible(ubicacion: &str) -> String {
    const NOMBRES: [(&str, &str); 6] = [
        ("pagina", "página"),
        ("diapositiva", "diapositiva"),
        ("fila", "fila"),
        ("renglon", "renglón"),
        ("hoja", "hoja"),
        ("archivo", "archivo"),
    ];
    let datos: Value = serde_json::from_str(ubicacion).unwrap_or_default();
    let partes: Vec<String> = NOMBRES
        .into_iter()
        .filter_map(|(clave, nombre)| match datos.get(clave)? {
            // JSON escribiría esos dos con más caracteres.
            Value::String(valor) => Some(format!(
                "{nombre} «{}»",
                valor.replace('"', "'").replace('\\', "/")
            )),
            valor => Some(format!("{nombre} {valor}")),
        })
        .collect();
    if partes.is_empty() {
        "ficha".to_owned()
    } else {
        partes.join(", ")
    }
}

/// Un texto en un solo renglón y dónde está, en caracteres, lo encontrado.
struct Marcado {
    texto: Vec<char>,
    marcas: Vec<(usize, usize)>,
    /// La palabra de cada marca, como número: las iguales tienen el mismo.
    palabras: Vec<usize>,
}

impl Marcado {
    /// Recibe el mismo texto marcado de dos formas.
    fn leer(marcado: &str, otro: &str) -> Self {
        let mut este = Self::leer_uno(marcado);
        let otro = Self::leer_uno(otro);
        if este.texto == otro.texto {
            este.marcas.extend(otro.marcas);
            este.marcas.sort_unstable();
            este.marcas.dedup();
        }
        let mut numeros = HashMap::new();
        for &(inicio, fin) in &este.marcas {
            let palabra: String = este.texto[inicio..fin].iter().collect();
            let siguiente = numeros.len();
            let numero = *numeros.entry(palabra.to_lowercase()).or_insert(siguiente);
            este.palabras.push(numero);
        }
        este
    }

    /// Para lo que no pasó por la base: aquí esos caracteres no marcan nada.
    fn sin_marcas(texto: &str) -> Self {
        Self::leer_uno(&texto.replace([ABRE, CIERRA], " "))
    }

    fn leer_uno(marcado: &str) -> Self {
        let mut texto: Vec<char> = Vec::new();
        let mut marcas = Vec::new();
        let mut inicio = 0;
        for c in marcado.chars() {
            match c {
                ABRE => inicio = texto.len(),
                CIERRA => marcas.push((inicio, texto.len())),
                c if c.is_whitespace() || c.is_control() => {
                    if texto.last().is_some_and(|ultimo| *ultimo != ' ') {
                        texto.push(' ');
                    }
                }
                c => texto.push(c),
            }
        }
        if texto.last() == Some(&' ') {
            texto.pop();
        }
        Self {
            texto,
            marcas,
            palabras: Vec::new(),
        }
    }

    /// Hasta `maximo` caracteres, con «…» donde se cortó. Elige la parte con más palabras
    /// distintas de las encontradas o, si no hay ninguna, el principio.
    fn extracto(&self, maximo: usize) -> String {
        if self.texto.len() <= maximo {
            return self.texto.iter().collect();
        }
        let ancho = maximo - 2;
        let (primera, ultima) = self.mejor_tramo(ancho);
        // Un poco de lo que va antes ayuda a entender; lo que sigue suele importar más.
        let antes = ancho.saturating_sub(ultima - primera) / 3;
        // Cerca del final sobra lugar, así que se empieza antes.
        let desde = primera
            .saturating_sub(antes)
            .min(self.texto.len().saturating_sub(ancho));
        let inicio = inicio_limpio(&self.texto, desde, primera);
        let limite = self.texto.len().min(inicio + ancho);
        let fin = if limite == self.texto.len() {
            limite
        } else {
            // Si lo encontrado no cabe entero, se corta.
            let desde = if ultima <= limite { ultima } else { primera };
            fin_limpio(&self.texto, desde, limite)
        };
        let mut extracto = String::new();
        if inicio > 0 {
            extracto.push('…');
        }
        extracto.extend(&self.texto[inicio..fin]);
        if fin < self.texto.len() {
            extracto.push('…');
        }
        extracto
    }

    /// Recorre las marcas una sola vez: cada una entra y sale de la ventana a lo más una vez.
    fn mejor_tramo(&self, ancho: usize) -> (usize, usize) {
        let palabras = &self.palabras;
        // Cuántas veces está cada palabra en la ventana, que va de `i` a `hasta`.
        let mut veces = vec![0_usize; self.marcas.len()];
        let mut distintas = 0;
        let mut hasta = 0;
        let mut mejor = (0, 0, 0);
        for (i, &(inicio, _)) in self.marcas.iter().enumerate() {
            while hasta < self.marcas.len() && self.marcas[hasta].1 <= inicio + ancho {
                distintas += usize::from(veces[palabras[hasta]] == 0);
                veces[palabras[hasta]] += 1;
                hasta += 1;
            }
            if hasta == i {
                // Una palabra más larga que el extracto también cuenta: se muestra su principio.
                if mejor.0 == 0 {
                    mejor = (1, i, i + 1);
                }
                hasta += 1;
                continue;
            }
            if distintas > mejor.0 {
                mejor = (distintas, i, hasta);
            }
            veces[palabras[i]] -= 1;
            distintas -= usize::from(veces[palabras[i]] == 0);
        }
        let (_, desde, hasta) = mejor;
        // Termina donde aparece la última palabra nueva.
        let mut vistas = HashSet::new();
        let ultima = (desde..hasta)
            .filter(|&i| vistas.insert(palabras[i]))
            .map(|i| self.marcas[i].1)
            .max();
        ultima.map_or((0, 0), |ultima| (self.marcas[desde].0, ultima))
    }
}

/// El principio de una palabra entre `desde` y `hasta`, o `hasta` si no hay.
fn inicio_limpio(texto: &[char], desde: usize, hasta: usize) -> usize {
    (desde..hasta)
        .find(|&i| i == 0 || texto[i - 1] == ' ')
        .unwrap_or(hasta)
}

/// El último lugar para cortar entre `desde` y `hasta`: donde acaba una palabra o, si no hay,
/// donde acaba un carácter.
fn fin_limpio(texto: &[char], desde: usize, hasta: usize) -> usize {
    if hasta == texto.len() {
        return hasta;
    }
    // Más atrás se perdería demasiado texto por no partir una palabra.
    let cerca = desde.max(hasta.saturating_sub(100));
    (cerca + 1..=hasta)
        .rev()
        .find(|&i| texto[i].is_whitespace())
        .or_else(|| {
            (desde + 1..=hasta)
                .rev()
                .find(|&i| !parte_un_caracter(texto, i))
        })
        .unwrap_or(hasta)
}

/// Lo que se ve como un solo carácter puede venir en varios: una letra y su acento, o un
/// emoji con su tono de piel.
fn parte_un_caracter(texto: &[char], i: usize) -> bool {
    const UNE: char = '\u{200d}';
    texto[i - 1] == UNE
        || matches!(
            texto[i],
            UNE | '\u{300}'..='\u{36f}'
                | '\u{20e3}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{1f3fb}'..='\u{1f3ff}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lo que va entre corchetes es lo encontrado.
    fn extracto(texto: &str, maximo: usize) -> String {
        let marcado = texto.replace('[', "\u{e000}").replace(']', "\u{e001}");
        let extracto = Marcado::leer(&marcado, "").extracto(maximo);
        assert!(extracto.chars().count() <= maximo, "{extracto}");
        extracto
    }

    #[test]
    fn un_token_son_tres_caracteres() {
        for (texto, tokens) in [("", 0), ("ñ", 1), ("ñañ", 1), ("ñaña", 2)] {
            assert_eq!(tokens_aprox(texto), tokens);
        }
    }

    #[test]
    fn el_extracto_va_en_un_renglon_y_corta_entre_palabras() {
        assert_eq!(extracto(" uno\r\n\n\tdos\u{1} [tres] ", 20), "uno dos tres");
        assert_eq!(extracto("uno dos tres cuatro", 12), "uno dos…");
        assert_eq!(
            extracto("uno dos tres cuatro cinco seis [siete] ocho nueve diez", 24),
            "…seis siete ocho nueve…"
        );
        assert_eq!(
            extracto("uno dos tres cuatro cinco [seis]", 12),
            "…cinco seis"
        );
    }

    #[test]
    fn el_extracto_elige_donde_hay_mas_palabras_distintas() {
        let lejos = "y ".repeat(20);
        let texto = format!("[pago] [pago] [pago] {lejos}[pago] [enero] {lejos}[enero]");
        let extracto = extracto(&texto, 20);
        assert!(extracto.contains("pago enero"), "{extracto}");
    }

    #[test]
    fn las_marcas_de_las_dos_formas_se_suman() {
        let marcado = Marcado::leer("\u{e000}a\u{e001} b", "a \u{e000}b\u{e001}");
        assert_eq!(marcado.marcas, [(0, 1), (2, 3)]);
        // Si no son el mismo texto, los lugares no coinciden.
        let marcado = Marcado::leer("\u{e000}a\u{e001} b", "\u{e000}otro\u{e001}");
        assert_eq!(marcado.marcas, [(0, 1)]);
    }

    #[test]
    fn un_titulo_puede_traer_los_caracteres_de_las_marcas() {
        let titulo = format!("{} \u{e000}\u{e001}", "a".repeat(30));
        assert_eq!(
            Marcado::sin_marcas(&titulo).extracto(20),
            format!("{}…", "a".repeat(18))
        );
    }

    #[test]
    fn el_extracto_no_parte_caracteres() {
        // Sin espacios donde cortar.
        for (unidad, letras) in [
            ("o\u{301}", 2),
            ("👍🏽", 2),
            ("👩\u{200d}👧", 3),
            ("❤\u{fe0f}", 2),
        ] {
            for maximo in 20..30 {
                for texto in [
                    unidad.repeat(50),
                    format!("[{}]", unidad.repeat(50)),
                    format!("{} [x] {}", unidad.repeat(50), unidad.repeat(50)),
                ] {
                    let extracto = extracto(&texto, maximo);
                    let enteros = extracto.replace(unidad, "");
                    assert!(
                        enteros.chars().all(|c| "… x".contains(c)),
                        "{unidad} ({letras}) a {maximo}: {extracto}"
                    );
                }
            }
        }
    }

    #[test]
    fn la_ubicacion_se_lee() {
        assert_eq!(ubicacion_legible(r#"{"renglon": 3}"#), "renglón 3");
        assert_eq!(ubicacion_legible(r#"{"pagina": 2}"#), "página 2");
        assert_eq!(
            ubicacion_legible(r#"{"archivo": "a\\\"b.xlsx", "fila": 4, "hoja": "Ventas"}"#),
            "fila 4, hoja «Ventas», archivo «a/'b.xlsx»"
        );
        assert_eq!(ubicacion_legible("{}"), "ficha");
    }
}
