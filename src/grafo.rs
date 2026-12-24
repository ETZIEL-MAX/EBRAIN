//! Quién, qué y cómo se relaciona, con el fragmento que lo prueba.
//!
//! Aquí se saca de cada texto lo que va al grafo, solo con reglas, y se lee lo ya guardado. Como
//! en la búsqueda, el permiso se aplica dos veces: las funciones de la base (0006) solo
//! devuelven lo que se puede ver, y los nombres y las pruebas se leen con RLS.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use serde::Serialize;
use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::auditoria::Entrega;
use crate::busqueda::{como_json, recortar, tiene_codigo, tokens_aprox};
use crate::contexto::Contexto;
use crate::db::EnLectura;
use crate::nombres;
use crate::sesion::{ErrorSesion, Sesion};
use crate::turnos::Lectura;

const NODOS_POR_FRAGMENTO: usize = 50;
const CONEXIONES_POR_FRAGMENTO: usize = 50;
const NODOS_POR_DOCUMENTO: usize = 2000;
/// Con todo al máximo, guardar un documento ocupa el turno del grafo unos segundos. Mientras,
/// las demás subidas esperan.
const CONEXIONES_POR_DOCUMENTO: usize = 5000;
/// Un mismo nodo cuenta una vez por cada fragmento y forma de escribirlo.
const MENCIONES_POR_DOCUMENTO: usize = 20_000;
const NOMBRE_MAXIMO: usize = 200;
const RELACION_MAXIMA: usize = 60;
/// Caracteres entre los corchetes. Alcanza para dos nombres y una relación de los más largos.
const ENLACE_MAXIMO: usize = 500;
pub(crate) const ENLACE_CON_CORCHETES: usize = ENLACE_MAXIMO + 4;

/// «Público en general» y «extranjero»: como nodos, unirían a clientes sin relación.
const RFC_GENERICOS: [&str; 2] = ["XAXX010101000", "XEXX010101000"];

/// Lo que hace único a un nodo. Dos áreas que escriben el mismo llegan al mismo nodo.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Identificador {
    pub clase: &'static str,
    pub valor: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct NodoNuevo {
    #[serde(flatten)]
    pub identificador: Identificador,
    /// Como se escribió aquí.
    pub nombre: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConexionNueva {
    pub origen: Identificador,
    pub destino: Identificador,
    pub tipo: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Extraccion {
    pub nodos: Vec<NodoNuevo>,
    pub conexiones: Vec<ConexionNueva>,
    /// Pasó de algún límite y algo quedó fuera.
    pub incompleta: bool,
}

impl Extraccion {
    /// Como lo recibe `guardar_extraccion`.
    pub fn para_guardar(&self, fragmento: Uuid) -> Value {
        let lugar = |id: &Identificador| self.nodos.iter().position(|n| n.identificador == *id);
        let conexiones = self.conexiones.iter();
        let conexiones: Vec<Value> = conexiones
            .map(|c| {
                json!({ "origen": lugar(&c.origen), "destino": lugar(&c.destino), "tipo": c.tipo })
            })
            .collect();
        json!({ "fragmento": fragmento, "nodos": self.nodos, "conexiones": conexiones })
    }
}

/// Lo que reconoce una regla en un fragmento: RFC, correos y enlaces `[[tipo:Nombre]]` o
/// `[[tipo:Nombre|relación|tipo:Nombre]]`. Lo mal escrito se ignora.
pub fn extraer(texto: &str) -> Extraccion {
    // La misma letra con acento puede venir en uno o en dos caracteres.
    let texto: String = texto.nfc().collect();
    let caracteres: Vec<char> = texto.chars().collect();
    let mut recolector = Recolector::default();
    // Primero lo que identifica mejor, por si no cabe todo.
    for (clase, valor) in rfcs(&caracteres)
        .map(|rfc| ("rfc", rfc))
        .chain(correos(&caracteres).map(|correo| ("correo", correo)))
    {
        recolector.nodo(NodoNuevo {
            nombre: valor.clone(),
            identificador: Identificador { clase, valor },
        });
    }
    for rango in enlaces(&texto) {
        match leer_enlace(&texto[rango]) {
            Some(Enlace::Nodo(nodo)) => {
                recolector.nodo(nodo);
            }
            Some(Enlace::Conexion(origen, tipo, destino)) => {
                recolector.conexion(origen, tipo, destino);
            }
            None => {}
        }
    }
    recolector.extraccion
}

/// Lo de cada fragmento de un documento, en el mismo orden, y si algo quedó fuera por pasar de
/// un límite.
pub fn extraer_todo<'a>(textos: impl IntoIterator<Item = &'a str>) -> (Vec<Extraccion>, bool) {
    let mut distintos = HashSet::new();
    let (mut menciones, mut conexiones) = (0, 0);
    let extracciones: Vec<Extraccion> = textos
        .into_iter()
        .map(|texto| {
            let mut parte = extraer(texto);
            let habia = (parte.nodos.len(), parte.conexiones.len());
            parte.nodos.retain(|nodo| {
                let id = &nodo.identificador;
                let cabe = menciones < MENCIONES_POR_DOCUMENTO
                    && (distintos.contains(id)
                        || distintos.len() < NODOS_POR_DOCUMENTO && distintos.insert(id.clone()));
                menciones += usize::from(cabe);
                cabe
            });
            // Los dos nodos de una conexión se mencionan en su mismo fragmento.
            let quedan: HashSet<_> = parte.nodos.iter().map(|n| &n.identificador).collect();
            parte.conexiones.retain(|c| {
                let cabe = conexiones < CONEXIONES_POR_DOCUMENTO
                    && quedan.contains(&c.origen)
                    && quedan.contains(&c.destino);
                conexiones += usize::from(cabe);
                cabe
            });
            parte.incompleta |= (parte.nodos.len(), parte.conexiones.len()) != habia;
            parte
        })
        .collect();
    let incompleta = extracciones.iter().any(|parte| parte.incompleta);
    (extracciones, incompleta)
}

/// Junta sin repetir y sin pasar de los límites de un fragmento.
#[derive(Default)]
struct Recolector {
    extraccion: Extraccion,
    distintos: HashSet<Identificador>,
    menciones: HashSet<NodoNuevo>,
    conexiones: HashSet<ConexionNueva>,
}

impl Recolector {
    /// Dice si hubo lugar.
    fn nodo(&mut self, nodo: NodoNuevo) -> bool {
        if !self.distintos.contains(&nodo.identificador) {
            if self.distintos.len() == NODOS_POR_FRAGMENTO {
                self.extraccion.incompleta = true;
                return false;
            }
            self.distintos.insert(nodo.identificador.clone());
        }
        if self.menciones.insert(nodo.clone()) {
            self.extraccion.nodos.push(nodo);
        }
        true
    }

    fn conexion(&mut self, origen: NodoNuevo, tipo: String, destino: NodoNuevo) {
        let conexion = ConexionNueva {
            origen: origen.identificador.clone(),
            destino: destino.identificador.clone(),
            tipo,
        };
        let [cabe_origen, cabe_destino] = [origen, destino].map(|nodo| self.nodo(nodo));
        if !(cabe_origen && cabe_destino) || self.conexiones.contains(&conexion) {
            return;
        }
        if self.conexiones.len() == CONEXIONES_POR_FRAGMENTO {
            self.extraccion.incompleta = true;
            return;
        }
        self.conexiones.insert(conexion.clone());
        self.extraccion.conexiones.push(conexion);
    }
}

/// Los RFC del texto, en mayúsculas y sin separadores.
fn rfcs(texto: &[char]) -> impl Iterator<Item = String> {
    (0..texto.len())
        .filter_map(|i| rfc_en(texto, i))
        .filter(|rfc| !RFC_GENERICOS.contains(&rfc.as_str()))
}

/// El RFC que empieza ahí: tres o cuatro letras, una fecha y tres de homoclave, donde el último
/// siempre es un número o una A. Entre las partes puede haber guiones o espacios. Con solo
/// espacios, además debe ir en mayúsculas y con el dígito verificador correcto: «por 251201 100»
/// son palabras y números.
fn rfc_en(texto: &[char], inicio: usize) -> Option<String> {
    let es_letra = |c: &char| c.is_ascii_alphabetic() || matches!(c, 'ñ' | 'Ñ' | '&');
    // Pegado a otra cosa es parte de una palabra, una clave más larga o un correo.
    let pegado = |c: &char| c.is_alphanumeric() || *c == '@';
    if inicio > 0 && (pegado(&texto[inicio - 1]) || texto[inicio - 1] == '&') {
        return None;
    }
    let sin_separador = |desde: usize| {
        let es_separador = |c: &&char| " \u{a0}-‐‑‒–".contains(**c);
        let separador = texto[desde..].iter().take(3).take_while(es_separador);
        let largo = separador.clone().count();
        let solo_espacios = largo > 0 && separador.clone().all(|c| c.is_whitespace());
        (desde + largo, solo_espacios)
    };

    let letras = texto[inicio..].iter().take(5).take_while(|c| es_letra(c));
    let fin_letras = inicio + letras.count();
    if !(3..=4).contains(&(fin_letras - inicio)) {
        return None;
    }
    let (fecha, con_espacio) = sin_separador(fin_letras);
    let digitos = texto.get(fecha..fecha + 6)?;
    if !digitos.iter().all(char::is_ascii_digit) || !es_fecha(digitos) {
        return None;
    }
    let (clave, con_otro_espacio) = sin_separador(fecha + 6);
    let homoclave = texto.get(clave..clave + 3)?;
    let bien = homoclave.iter().all(char::is_ascii_alphanumeric)
        && matches!(homoclave[2], '0'..='9' | 'a' | 'A')
        && !texto.get(clave + 3).is_some_and(pegado);
    let letras = &texto[inicio..fin_letras];
    let rfc = [letras, digitos, homoclave].concat();
    let seguro = !(con_espacio || con_otro_espacio)
        || !rfc.iter().any(|c| c.is_lowercase()) && digito_verificador(&rfc) == rfc.last().copied();
    (bien && seguro).then(|| rfc.iter().flat_map(|c| c.to_uppercase()).collect())
}

/// El último carácter que debe tener ese RFC en mayúsculas, según el instructivo del SAT: cada
/// uno de los anteriores vale su lugar en la tabla por un peso, de 13 a 2, y el dígito completa
/// un múltiplo de 11. Los de empresa llevan un espacio antes.
fn digito_verificador(rfc: &[char]) -> Option<char> {
    const TABLA: &str = "0123456789ABCDEFGHIJKLMN&OPQRSTUVWXYZ Ñ";
    let (_, anteriores) = rfc.split_last()?;
    let mut suma = 0;
    for (c, peso) in anteriores.iter().rev().chain(&[' ']).zip(2..=13) {
        suma += TABLA.chars().position(|t| t == *c)? * peso;
    }
    TABLA.chars().nth((11 - suma % 11) % 11)
}

/// Año, mes y día, de dos cifras cada uno. No se sabe el siglo.
fn es_fecha(digitos: &[char]) -> bool {
    let numero = |i: usize| {
        digitos[i..i + 2]
            .iter()
            .fold(0, |n, c| n * 10 + (*c as u32 - 48))
    };
    let (anio, mes, dia) = (numero(0), numero(2), numero(4));
    let dias = match mes {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if anio.is_multiple_of(4) => 29,
        2 => 28,
        _ => 0,
    };
    (1..=dias).contains(&dia)
}

/// Los correos del texto, en minúsculas.
fn correos(texto: &[char]) -> impl Iterator<Item = String> {
    (0..texto.len())
        .filter(|&i| texto[i] == '@')
        .filter_map(|arroba| correo_en(texto, arroba))
}

fn correo_en(texto: &[char], arroba: usize) -> Option<String> {
    let es_de_nombre = |c: &&char| c.is_ascii_alphanumeric() || "._%+-'".contains(**c);
    let es_de_dominio = |c: &&char| c.is_ascii_alphanumeric() || ".-".contains(**c);
    let pegado = |c: &char| c.is_alphanumeric() || *c == '@';

    let antes = texto[..arroba].iter().rev();
    let inicio = arroba - antes.take(65).take_while(es_de_nombre).count();
    let fin = arroba
        + 1
        + texto[arroba + 1..]
            .iter()
            .take(254)
            .take_while(es_de_dominio)
            .count();
    if inicio > 0 && pegado(&texto[inicio - 1]) || texto.get(fin).is_some_and(pegado) {
        return None;
    }
    let minusculas =
        |parte: &[char]| -> String { parte.iter().map(char::to_ascii_lowercase).collect() };
    let nombre = minusculas(&texto[inicio..arroba]);
    let dominio = minusculas(&texto[arroba + 1..fin]);
    let nombre = nombre.trim_start_matches(['.', '-', '\'']);
    let dominio = dominio.trim_end_matches(['.', '-']);

    let (_, terminacion) = dominio.rsplit_once('.')?;
    let bien = (1..=64).contains(&nombre.len())
        && !nombre.ends_with('.')
        && dominio.len() <= 253
        && dominio
            .split('.')
            .all(|parte| !parte.is_empty() && !parte.starts_with('-') && !parte.ends_with('-'))
        && terminacion.len() >= 2
        && (terminacion.starts_with("xn--") || terminacion.chars().all(|c| c.is_ascii_lowercase()));
    bien.then(|| format!("{nombre}@{dominio}"))
}

/// Dónde está cada `[[…]]` de largo normal, con sus corchetes. No revisa lo que dice.
pub(crate) fn enlaces(texto: &str) -> impl Iterator<Item = Range<usize>> {
    let mut desde = 0;
    std::iter::from_fn(move || {
        loop {
            let cierre = desde + texto[desde..].find("]]")?;
            let abre = texto[desde..cierre].rfind("[[").map(|i| desde + i);
            desde = cierre + 2;
            let Some(abre) = abre else { continue };
            let dentro = &texto[abre + 2..cierre];
            if dentro.chars().count() <= ENLACE_MAXIMO && !dentro.contains(char::is_control) {
                return Some(abre..desde);
            }
        }
    })
}

enum Enlace {
    Nodo(NodoNuevo),
    Conexion(NodoNuevo, String, NodoNuevo),
}

/// `None` si está mal escrito o el tipo no existe.
fn leer_enlace(enlace: &str) -> Option<Enlace> {
    let dentro = enlace.strip_prefix("[[")?.strip_suffix("]]")?;
    let partes: Vec<&str> = dentro.split('|').collect();
    match partes[..] {
        [nodo] => Some(Enlace::Nodo(leer_nodo(nodo)?)),
        [origen, relacion, destino] => Some(Enlace::Conexion(
            leer_nodo(origen)?,
            leer_relacion(relacion)?,
            leer_nodo(destino)?,
        )),
        _ => None,
    }
}

fn leer_nodo(texto: &str) -> Option<NodoNuevo> {
    let (tipo, nombre) = texto.split_once(':')?;
    let tipo = match tipo.trim().to_lowercase().as_str() {
        // Un mismo RFC puede ser cliente y proveedor: el papel va en la conexión.
        "entidad" | "cliente" | "proveedor" | "empresa" => "entidad",
        "producto" => "producto",
        "empleado" => "empleado",
        "proyecto" => "proyecto",
        "dato" => "dato",
        _ => return None,
    };
    let nombre = leer_nombre(nombre, NOMBRE_MAXIMO)?;
    let igualado = sin_acentos(&nombre);
    (!igualado.trim().is_empty()).then(|| NodoNuevo {
        identificador: Identificador {
            clase: "nombre",
            valor: format!("{tipo}:{igualado}"),
        },
        nombre,
    })
}

/// Una relación como se guarda, o `None` si no puede serlo.
fn leer_relacion(texto: &str) -> Option<String> {
    leer_nombre(&texto.to_lowercase(), RELACION_MAXIMA)
}

/// Con las reglas de los títulos y un solo espacio entre palabras.
fn leer_nombre(texto: &str, maximo: usize) -> Option<String> {
    let palabras: Vec<&str> = nombres::limpiar(texto)?.split_whitespace().collect();
    let nombre = palabras.join(" ");
    (nombre.chars().count() <= maximo).then_some(nombre)
}

/// En minúsculas y sin los acentos del alfabeto latino, para que «PEÑA» y «pena» sean lo mismo.
fn sin_acentos(nombre: &str) -> String {
    let es_acento = |c: &char| ('\u{300}'..='\u{36f}').contains(c);
    let minusculas = nombre.to_lowercase();
    minusculas.nfd().filter(|c| !es_acento(c)).nfc().collect()
}

const TOKENS_POR_FICHA: usize = 800;
const TOKENS_POR_VECINOS: usize = 1500;
const VECINOS_MAXIMOS: usize = 20;

/// Largo de los nombres y títulos de una ficha. Si no cabe se prueba el siguiente; con el
/// último caben siempre, aunque JSON escriba cada carácter con dos.
const MEDIDAS_DE_FICHA: [usize; 4] = [200, 120, 80, 60];

/// Largo de los nombres y pruebas por vecino. Antes de dejar fuera vecinos se quitan pruebas:
/// con una basta para comprobar la conexión.
const MEDIDAS_DE_VECINOS: [(usize, usize); 7] = [
    (200, 3),
    (120, 3),
    (60, 3),
    (60, 2),
    (60, 1),
    (40, 1),
    (30, 1),
];

const HAY_MAS_VECINOS: &str = "Hay más vecinos. Para verlos, pide una sola relación con «tipo».";

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct FichaNodo {
    pub id: Uuid,
    /// Como se escribió en la mención más reciente que puede ver quien pregunta.
    pub nombre: String,
    pub tipo: String,
    pub otros_nombres: Vec<String>,
    pub menciones: Vec<Mencion>,
    /// Los fragmentos de donde salen los nombres y las menciones.
    #[serde(skip)]
    pub fuentes: Vec<Uuid>,
}

impl Entrega for FichaNodo {
    fn entregados(&self) -> Vec<Uuid> {
        self.fuentes.clone()
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Mencion {
    pub fragmento: Uuid,
    pub titulo: String,
    pub fecha: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Vecinos {
    pub vecinos: Vec<Vecino>,
    /// Dice que hay más de los que caben.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aviso: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Vecino {
    pub nodo: Uuid,
    pub nombre: String,
    pub tipo_nodo: String,
    /// La relación, como «vende».
    pub conexion: String,
    pub sentido: Sentido,
    /// Fragmentos que la prueban, del más reciente al más antiguo.
    pub pruebas: Vec<Uuid>,
    /// El fragmento de donde sale el nombre.
    #[serde(skip)]
    pub fuente: Uuid,
}

impl Entrega for Vecinos {
    fn entregados(&self) -> Vec<Uuid> {
        let vecinos = self.vecinos.iter();
        vecinos
            .flat_map(|vecino| vecino.pruebas.iter().chain([&vecino.fuente]).copied())
            .collect()
    }
}

/// Del nodo por el que se pregunta hacia el vecino, o al revés.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Sentido {
    Sale,
    Entra,
}

#[derive(Debug)]
pub enum ErrorGrafo {
    Sesion(ErrorSesion),
    /// Ya hay tantas lecturas como se pueden atender.
    MuchasLecturas,
    /// La base no terminó a tiempo.
    Tardanza,
    Base(sqlx::Error),
}

impl From<ErrorSesion> for ErrorGrafo {
    fn from(error: ErrorSesion) -> Self {
        Self::Sesion(error)
    }
}

impl From<sqlx::Error> for ErrorGrafo {
    fn from(error: sqlx::Error) -> Self {
        // `query_canceled`: pasó del límite que pone `leer_como`.
        if tiene_codigo(&error, "57014") {
            Self::Tardanza
        } else {
            Self::Base(error)
        }
    }
}

async fn empezar(contexto: &Contexto, sesion: &Sesion) -> Result<EnLectura, ErrorGrafo> {
    let turno = contexto.lecturas.tomar(sesion.sujeto, Lectura::Grafo).await;
    let turno = turno.ok_or(ErrorGrafo::MuchasLecturas)?;
    Ok(contexto.bases.leer_sesion(turno, sesion).await?)
}

/// Un nodo y dónde se menciona, o `None` si no existe o no aparece en nada publicado que pueda
/// ver. Ya como JSON, no pasa de 800 tokens.
pub async fn ver_ficha(
    contexto: &Contexto,
    sesion: &Sesion,
    nodo: Uuid,
) -> Result<Option<FichaNodo>, ErrorGrafo> {
    #[derive(sqlx::FromRow)]
    struct Fila {
        tipo: String,
        es_nombre: bool,
        nombre: String,
        fragmento: Uuid,
        titulo: String,
        fecha: String,
    }
    let mut tx = empezar(contexto, sesion).await?;
    let filas: Vec<Fila> = sqlx::query_as(
        "SELECT c.tipo, c.es_nombre, m.nombre_visto AS nombre, m.fragmento_id AS fragmento,
                d.titulo, to_char(d.creado AT TIME ZONE $2, 'YYYY-MM-DD') AS fecha
         FROM ficha_de_nodo($1) c
         JOIN menciones m ON m.documento_id = c.documento AND m.nodo_id = $1
                         AND m.fragmento_id = c.fragmento AND m.nombre_visto = c.nombre
         JOIN documentos d ON d.id = m.documento_id
         ORDER BY c.lugar",
    )
    .bind(nodo)
    .bind(&contexto.zona_horaria)
    .fetch_all(&mut *tx)
    .await?;
    tx.terminar().await?;

    let fuentes: Vec<Uuid> = filas.iter().map(|fila| fila.fragmento).collect();
    let (nombres, menciones): (Vec<Fila>, Vec<Fila>) = filas.into_iter().partition(|f| f.es_nombre);
    let Some((principal, otros)) = nombres.split_first() else {
        return Ok(None);
    };
    let con_medida = |largo| FichaNodo {
        id: nodo,
        nombre: recortar(&principal.nombre, largo),
        tipo: principal.tipo.clone(),
        otros_nombres: otros.iter().map(|f| recortar(&f.nombre, largo)).collect(),
        menciones: menciones
            .iter()
            .map(|f| Mencion {
                fragmento: f.fragmento,
                titulo: recortar(&f.titulo, largo),
                fecha: f.fecha.clone(),
            })
            .collect(),
        fuentes: fuentes.clone(),
    };
    let ficha = MEDIDAS_DE_FICHA
        .into_iter()
        .map(con_medida)
        .find(|ficha| tokens_aprox(&como_json(ficha)) <= TOKENS_POR_FICHA);
    Ok(Some(ficha.unwrap_or_else(|| {
        con_medida(MEDIDAS_DE_FICHA[MEDIDAS_DE_FICHA.len() - 1])
    })))
}

/// Con qué se conecta un nodo, o `None` como en `ver_ficha`. Con `tipo`, solo por esa relación.
/// Primero lo que más pruebas visibles tiene. Ya como JSON, no pasa de 1,500 tokens.
pub async fn vecinos(
    contexto: &Contexto,
    sesion: &Sesion,
    nodo: Uuid,
    tipo: Option<&str>,
) -> Result<Option<Vecinos>, ErrorGrafo> {
    // Lo que no puede ser una relación busca una vacía, que no existe.
    let relacion = tipo
        .filter(|tipo| !tipo.trim().is_empty())
        .map(|tipo| leer_relacion(tipo).unwrap_or_default());
    let mut tx = empezar(contexto, sesion).await?;
    let conexiones: Vec<(Uuid, String, bool, Vec<Uuid>)> = sqlx::query_as(
        "SELECT c.vecino, c.tipo, c.sale, v.pruebas
         FROM vecinos_de_nodo($1, $2, $3) c
         CROSS JOIN LATERAL (
             SELECT ARRAY(
                 SELECT u.fragmento FROM unnest(c.pruebas) WITH ORDINALITY u (fragmento, lugar)
                 -- LIMIT obliga a buscar cada una. Con EXISTS, PostgreSQL puede leer todas las
                 -- de la conexión, también las ajenas.
                 CROSS JOIN LATERAL (
                     SELECT FROM pruebas p
                     WHERE p.conexion_id = c.conexion AND p.fragmento_id = u.fragmento LIMIT 1
                 ) p
                 ORDER BY u.lugar
             ) AS pruebas
         ) v
         WHERE cardinality(v.pruebas) > 0
         ORDER BY c.lugar",
    )
    .bind(nodo)
    .bind(relacion)
    // Uno más, para saber si hay que avisar.
    .bind(VECINOS_MAXIMOS as i32 + 1)
    .fetch_all(&mut *tx)
    .await?;
    // Una prueba visible también menciona al nodo. Sin ninguna, falta saber si se puede ver.
    let buscados: Vec<Uuid> = if conexiones.is_empty() {
        vec![nodo]
    } else {
        conexiones.iter().map(|(vecino, ..)| *vecino).collect()
    };
    let nombres: Vec<(Uuid, String, String, Uuid)> = sqlx::query_as(
        "SELECT n.nodo, m.nombre_visto, n.tipo, n.fragmento
         FROM nombres_de_nodos($1) n
         JOIN menciones m ON m.documento_id = n.documento AND m.nodo_id = n.nodo
                         AND m.fragmento_id = n.fragmento AND m.nombre_visto = n.nombre",
    )
    .bind(buscados)
    .fetch_all(&mut *tx)
    .await?;
    tx.terminar().await?;

    let nombres: HashMap<Uuid, (String, String, Uuid)> = nombres
        .into_iter()
        .map(|(id, nombre, tipo, fragmento)| (id, (nombre, tipo, fragmento)))
        .collect();
    if nombres.is_empty() {
        return Ok(None);
    }
    let vecinos = conexiones
        .into_iter()
        .filter_map(|(vecino, conexion, sale, pruebas)| {
            let (nombre, tipo_nodo, fuente) = nombres.get(&vecino)?.clone();
            Some(Vecino {
                nodo: vecino,
                nombre,
                tipo_nodo,
                conexion,
                sentido: if sale { Sentido::Sale } else { Sentido::Entra },
                pruebas,
                fuente,
            })
        })
        .collect();
    Ok(Some(ajustar_vecinos(vecinos)))
}

fn ajustar_vecinos(mut todos: Vec<Vecino>) -> Vecinos {
    let cabe = |v: &Vecinos| tokens_aprox(&como_json(v)) <= TOKENS_POR_VECINOS;
    let mut aviso = (todos.len() > VECINOS_MAXIMOS).then_some(HAY_MAS_VECINOS);
    todos.truncate(VECINOS_MAXIMOS);
    let con_medida = |(largo, pruebas), aviso| Vecinos {
        vecinos: todos
            .iter()
            .map(|vecino| Vecino {
                nombre: recortar(&vecino.nombre, largo),
                pruebas: vecino.pruebas.iter().take(pruebas).copied().collect(),
                ..vecino.clone()
            })
            .collect(),
        aviso,
    };
    let medidas = MEDIDAS_DE_VECINOS.into_iter();
    if let Some(vecinos) = medidas.map(|medida| con_medida(medida, aviso)).find(cabe) {
        return vecinos;
    }
    aviso = Some(HAY_MAS_VECINOS);
    let mut vecinos = con_medida(MEDIDAS_DE_VECINOS[MEDIDAS_DE_VECINOS.len() - 1], aviso);
    while !cabe(&vecinos) {
        vecinos.vecinos.pop();
    }
    vecinos
}

#[cfg(test)]
mod tests {
    use super::*;

    /// «clase valor → nombre» de cada nodo.
    fn nodos(texto: &str) -> Vec<String> {
        extraer(texto)
            .nodos
            .into_iter()
            .map(|n| {
                let Identificador { clase, valor } = n.identificador;
                format!("{clase} {valor} → {}", n.nombre)
            })
            .collect()
    }

    fn valores(clase: &str, texto: &str) -> Vec<String> {
        let nodos = extraer(texto).nodos.into_iter();
        nodos
            .filter(|n| n.identificador.clase == clase)
            .map(|n| n.identificador.valor)
            .collect()
    }

    /// «origen tipo destino» de cada conexión.
    fn conexiones(texto: &str) -> Vec<String> {
        extraer(texto)
            .conexiones
            .into_iter()
            .map(|c| format!("{} {} {}", c.origen.valor, c.tipo, c.destino.valor))
            .collect()
    }

    #[test]
    fn el_rfc_se_reconoce_con_cualquier_escritura() {
        for texto in [
            "ABC010101AB1",
            "abc010101ab1",
            "ABC-010101-AB1",
            "Abc - 010101-aB1",
            "ABC - 010101 - AB1",
            "RFC:ABC010101AB1.",
            "(ABC010101AB1)",
            "RFC-ABC010101AB1",
            "de ABC 010101 AB1, y",
            "factura_n.º1/ABC010101AB1.xml",
        ] {
            assert_eq!(nodos(texto), ["rfc ABC010101AB1 → ABC010101AB1"], "{texto}");
        }
        // De persona, con trece; y con las letras que no son del inglés.
        for (texto, rfc) in [
            ("GODE561231GR8", "GODE561231GR8"),
            ("gode-561231-gr8", "GODE561231GR8"),
            ("ñu&-000229-q5a", "ÑU&000229Q5A"),
            ("&ab010101ab1", "&AB010101AB1"),
            // La tilde como carácter aparte, como en macOS.
            ("N\u{303}UN010101AB1", "ÑUN010101AB1"),
        ] {
            assert_eq!(valores("rfc", texto), [rfc], "{texto}");
        }
    }

    #[test]
    fn lo_que_parece_rfc_y_no_lo_es_no_cuenta() {
        for texto in [
            "",
            "AB010101AB1",
            "ABCDE010101AB1",
            "XABCD010101AB1",
            "1ABC010101AB1",
            "ABC010101AB12",
            "ABC010101AB",
            "ABC010101AB1Z",
            "ABC010101AB1ñ",
            "éABC010101AB1",
            // Fechas que no existen.
            "ABC011301AB1",
            "ABC010001AB1",
            "ABC010100AB1",
            "ABC010132AB1",
            "ABC010431AB1",
            "ABC010229AB1",
            // El último siempre es un número o una A.
            "del 251201 por",
            // Con espacios, solo como lo escribe el SAT: aquí son palabras y números.
            "abc 010101 ab1",
            "Pedido por 251201 100 piezas",
            "Pago del 251201 200 pesos",
            "Para 260115 350 cajas de tubo",
            "Son 010203 101 facturas",
            "Folio con 250630 12a entrega",
            "Lote tipo 240229 001",
            "Pago DEL 251201 12A entrega",
            "PAGO DEL 251201 200 PESOS",
            "PEDIDO POR 251201 100 PIEZAS",
            "SON 010203 101 FACTURAS",
            "LOTE TIPO 240229 001",
            // De prueba, con el dígito cambiado o en minúsculas.
            "EKU 900317 3C8",
            "eku 900317 3c9",
            "Eku 900317 3C9",
            "EKU 900317 3c9",
            "Entra a las 251201 900, sale 251202 180",
            "ABC\u{a0}010101\u{a0}111",
            "por 251201-100 piezas",
            // Es de un correo.
            "abc010101ab1@x.mx",
            // En otro renglón ya es otra cosa.
            "ABC\n010101\nAB1",
            "ABC010101A B1",
            "ABC٠١٠١٠١AB1",
        ] {
            assert_eq!(valores("rfc", texto), [""; 0], "{texto}");
        }
    }

    /// Los de prueba que publica el SAT, de empresas y personas inventadas, y el ejemplo de su
    /// instructivo. Con espacios solo cuentan si el dígito verificador es correcto.
    #[test]
    fn con_espacios_se_comprueba_el_digito() {
        for (separado, junto) in [
            ("EKU 900317 3C9", "EKU9003173C9"),
            ("GODE 561231 GR8", "GODE561231GR8"),
            ("CACX 760510 1P8", "CACX7605101P8"),
            // Sin letras en la homoclave.
            ("H&E 951128 469", "H&E951128469"),
            ("GODE 561231 118", "GODE561231118"),
            ("IAÑL\u{a0}750210\u{a0}963", "IAÑL750210963"),
            // Terminan en A o en 0.
            ("L&O 950913 MSA", "L&O950913MSA"),
            ("JES 900109 Q90", "JES900109Q90"),
            ("OÑO 120726 RX3", "OÑO120726RX3"),
            ("ZUÑ 920208-KL4", "ZUÑ920208KL4"),
            ("XIA190128 J61", "XIA190128J61"),
        ] {
            assert_eq!(valores("rfc", separado), [junto], "{separado}");
        }
        // Juntos o con guiones no se comprueba: así nadie escribe otra cosa.
        for texto in ["EKU9003173C8", "eku-900317-3c8"] {
            assert_eq!(valores("rfc", texto), ["EKU9003173C8"], "{texto}");
        }
    }

    /// Son «público en general» y «extranjero»: unirían a clientes que no tienen relación.
    #[test]
    fn los_rfc_genericos_no_son_nodos() {
        for texto in ["XAXX010101000", "xexx-010101-000", "XEXX 010101 000"] {
            assert_eq!(nodos(texto), [""; 0], "{texto}");
        }
    }

    #[test]
    fn el_correo_va_en_minusculas_y_sin_puntuacion() {
        for texto in [
            "Ventas@Norte.com.MX",
            "Escribe a ventas@norte.com.mx.",
            "<ventas@norte.com.mx>, ...",
            "mailto:ventas@norte.com.mx?x=1",
            "¿ventas@norte.com.mx?",
            "'ventas@norte.com.mx'",
            "ventas@norte.com.mx...",
            "ventas@norte.com.mx-",
        ] {
            let esperado = "correo ventas@norte.com.mx → ventas@norte.com.mx";
            assert_eq!(nodos(texto), [esperado], "{texto}");
        }
        assert_eq!(
            valores("correo", "a.b+c_d%e@x-1.io; 7@y.co"),
            ["a.b+c_d%e@x-1.io", "7@y.co"]
        );
        for texto in [
            "@",
            "a@",
            "@norte.com",
            "a@norte",
            "a@norte.",
            "a@.com",
            "a@norte..com",
            "a@-norte.com",
            "a@norte.c",
            "a@1.2.3.4",
            "a@b.com@c.com",
            "josé@norte.com",
            "a@norte.comé",
            "a @norte.com",
            &format!("{}@norte.com", "a".repeat(65)),
            &format!("a@{}.com", "a".repeat(300)),
        ] {
            assert_eq!(valores("correo", texto), [""; 0], "{texto}");
        }
    }

    #[test]
    fn los_enlaces_dan_nodos_y_conexiones() {
        assert_eq!(
            nodos("Va [[empleado:Juan Peña]] y [[ Producto : Tubo  de\u{a0}1/2\" ]]."),
            [
                "nombre empleado:juan pena → Juan Peña",
                "nombre producto:tubo de 1/2\" → Tubo de 1/2\"",
            ]
        );
        let enlace = "[[proveedor:Aceros|  Le VENDE\u{a0} a |cliente:Núñez: hijos]]";
        assert_eq!(
            nodos(enlace),
            [
                "nombre entidad:aceros → Aceros",
                "nombre entidad:nunez: hijos → Núñez: hijos",
            ]
        );
        assert_eq!(
            conexiones(enlace),
            ["entidad:aceros le vende a entidad:nunez: hijos"]
        );
        // Los cinco tipos y los tres que son una entidad.
        for (tipo, guardado) in [
            ("entidad", "entidad"),
            ("producto", "producto"),
            ("empleado", "empleado"),
            ("proyecto", "proyecto"),
            ("dato", "dato"),
            ("cliente", "entidad"),
            ("Proveedor", "entidad"),
            ("EMPRESA", "entidad"),
        ] {
            assert_eq!(
                valores("nombre", &format!("[[{tipo}:X]]")),
                [format!("{guardado}:x")]
            );
        }
    }

    #[test]
    fn el_mismo_nombre_escrito_distinto_es_un_nodo() {
        for nombre in ["PEÑA", "peña", "pen\u{303}a", "Péna", " Peña "] {
            let texto = format!("[[empleado:{nombre}]]");
            assert_eq!(valores("nombre", &texto), ["empleado:pena"], "{nombre}");
        }
        // Fuera del español los signos pueden cambiar la palabra.
        assert_eq!(valores("nombre", "[[dato:が]]"), ["dato:が"]);
        assert_ne!(
            valores("nombre", "[[dato:कि]]"),
            valores("nombre", "[[dato:की]]")
        );
        // Lo repetido va una vez; otra grafía del mismo nodo, no.
        assert_eq!(
            nodos("[[dato:Té]] [[dato:Té]] [[dato:té]]"),
            ["nombre dato:te → Té", "nombre dato:te → té"]
        );
        assert_eq!(conexiones(&"[[dato:a|es|dato:B]]".repeat(3)).len(), 1);
    }

    #[test]
    fn los_enlaces_mal_escritos_se_ignoran() {
        let largo = "ñ".repeat(200);
        for bueno in [
            format!("[[dato:{largo}]]"),
            format!("[[dato:x|{}|dato:{largo}]]", "r".repeat(60)),
            "[[[dato:x]]]".to_owned(),
            "[[roto [[dato:x]] ]]".to_owned(),
            "]] [[dato:x]] [[".to_owned(),
            "[[dato:a]b[c]]".to_owned(),
        ] {
            assert!(!nodos(&bueno).is_empty(), "{bueno}");
        }
        for malo in [
            "[[]]",
            "[[:]]",
            "[[dato]]",
            "[[dato:]]",
            "[[dato: \u{a0}]]",
            "[[dato:\u{301}]]",
            "[[:x]]",
            "[[otro:x]]",
            "[[dato:x",
            "[dato:x]",
            "[[dato:x|es]]",
            "[[dato:x|es|]]",
            "[[dato:x||dato:y]]",
            "[[dato:x|es|otro:y]]",
            "[[otro:x|es|dato:y]]",
            "[[dato:x|es|dato:y|z]]",
            "[[dato:x\ny]]",
            "[[dato:x\ty]]",
            // Lo que no se ve, igual que en los títulos.
            "[[dato:x\u{200b}y]]",
            "[[dato:x\u{202e}y]]",
            "[[dato:x|e\u{ad}s|dato:y]]",
            &format!("[[dato:{largo}ñ]]"),
            &format!("[[dato:x|{}|dato:y]]", "r".repeat(61)),
        ] {
            assert_eq!(extraer(malo), Extraccion::default(), "{malo:?}");
        }
    }

    #[test]
    fn hasta_50_nodos_y_50_conexiones_por_fragmento() {
        let enlaces = |desde: i32, hasta: i32| -> String {
            (desde..=hasta).map(|i| format!("[[dato:{i}]]")).collect()
        };
        let justo = extraer(&format!("{}[[dato:1]]", enlaces(1, 50)));
        assert_eq!((justo.nodos.len(), justo.incompleta), (50, false));
        let pasado = extraer(&enlaces(1, 51));
        assert_eq!((pasado.nodos.len(), pasado.incompleta), (50, true));
        // Otra grafía no es otro nodo.
        let grafias = extraer(&format!("{}[[dato:é]][[dato:e]]", enlaces(1, 49)));
        assert_eq!((grafias.nodos.len(), grafias.incompleta), (51, false));

        let relaciones = |cuantas: i32| -> Extraccion {
            let enlaces = (1..=cuantas).map(|i| format!("[[dato:a|r{i}|dato:b]]"));
            extraer(&enlaces.collect::<String>())
        };
        let justo = relaciones(50);
        assert_eq!((justo.conexiones.len(), justo.incompleta), (50, false));
        let pasado = relaciones(51);
        assert_eq!((pasado.conexiones.len(), pasado.incompleta), (50, true));

        // Una conexión no queda sin sus dos nodos.
        let sin_lugar = extraer(&format!("{}[[dato:1|es|dato:51]]", enlaces(1, 50)));
        assert_eq!((sin_lugar.nodos.len(), sin_lugar.incompleta), (50, true));
        assert_eq!(sin_lugar.conexiones, []);
    }

    #[test]
    fn hasta_2000_nodos_distintos_por_documento() {
        let parte = |desde: i32| -> String {
            let enlaces = (desde..desde + 40).map(|i| format!("[[dato:{i}|es|dato:0]]"));
            enlaces.collect()
        };
        // El 0 y del 1 al 2,000: sobra uno.
        let mut textos: Vec<String> = (0..50).map(|i| parte(1 + i * 40)).collect();
        // Los que ya entraron se siguen mencionando.
        textos.push("[[dato:7]]".to_owned());
        let (partes, incompleta) = extraer_todo(textos.iter().map(String::as_str));
        assert!(incompleta);
        assert_eq!(partes.len(), 51);
        assert_eq!(partes[49].nodos.len(), 40);
        assert_eq!(partes[49].conexiones.len(), 39);
        assert_eq!(partes[50].nodos.len(), 1);

        let (_, incompleta) = extraer_todo(textos[..49].iter().map(String::as_str));
        assert!(!incompleta);
        // También avisa si lo que pasó fue el límite de un fragmento.
        let uno: String = (0..51).map(|i| format!("[[dato:{i}]]")).collect();
        assert!(extraer_todo([uno.as_str()]).1);
    }

    #[test]
    fn hasta_5000_conexiones_por_documento() {
        let parte = |i: usize| -> String {
            let enlaces = (0..50).map(|j| format!("[[dato:a|r{i}-{j}|dato:b]]"));
            enlaces.collect()
        };
        let mut textos: Vec<String> = (0..100).map(parte).collect();
        let (_, incompleta) = extraer_todo(textos.iter().map(String::as_str));
        assert!(!incompleta);
        textos.push("[[dato:a|otra|dato:b]] [[dato:c]]".to_owned());
        let (partes, incompleta) = extraer_todo(textos.iter().map(String::as_str));
        assert!(incompleta);
        let total: usize = partes.iter().map(|parte| parte.conexiones.len()).sum();
        assert_eq!(total, 5000);
        // Lo que no se conecta se sigue mencionando.
        assert_eq!(partes[100].nodos.len(), 3);
    }

    #[test]
    fn hasta_20000_menciones_por_documento() {
        let parte: String = (0..50).map(|i| format!("[[dato:{i}]]")).collect();
        let mut textos = vec![parte.as_str(); 399];
        textos.push(&parte[..parte.len() - "[[dato:49]]".len()]);
        let (_, incompleta) = extraer_todo(textos.iter().copied());
        assert!(!incompleta);
        // Solo cabe una más: la conexión perdería su otro nodo.
        textos.push("[[dato:1|es|dato:2]] [[dato:1|es|dato:1]]");
        let (partes, incompleta) = extraer_todo(textos.iter().copied());
        assert!(incompleta);
        let total: usize = partes.iter().map(|parte| parte.nodos.len()).sum();
        assert_eq!(total, 20_000);
        assert_eq!(partes[400].nodos.len(), 1);
        let conexiones = &partes[400].conexiones;
        assert_eq!(conexiones.len(), 1);
        assert_eq!(conexiones[0].origen, conexiones[0].destino);
    }

    #[test]
    fn un_texto_extrano_no_lo_detiene() {
        let inicio = std::time::Instant::now();
        for unidad in [
            "[[",
            "]]",
            "[[a",
            "a@",
            "@",
            "ABC010101",
            "ABC ",
            "[[dato:x|",
            "a.",
            "&",
        ] {
            extraer(&unidad.repeat(1_000_000 / unidad.len()));
        }
        assert!(inicio.elapsed().as_secs() < 20, "{:?}", inicio.elapsed());
    }

    #[test]
    fn los_enlaces_se_ubican_en_el_texto() {
        let texto = "ñ [[a]] [[b [[c]] [[d\n]]";
        let partes: Vec<&str> = enlaces(texto).map(|rango| &texto[rango]).collect();
        assert_eq!(partes, ["[[a]]", "[[c]]"]);
    }
}
