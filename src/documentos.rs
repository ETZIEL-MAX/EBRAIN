//! Lo que entra al cerebro: subir, confirmar, cambiar de área, papelera y restaurar.
//!
//! Quién puede hacer cada cosa lo deciden las funciones de la base (0004). `escribir_sesion`
//! comprueba antes que el token siga vigente y permita hacer cambios.

use std::collections::HashSet;
use std::io;
use std::iter::once;
use std::time::Duration;

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use serde::Serialize;
use serde_json::Value;
use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use sqlx::{PgConnection, Postgres};
use tokio::time::Instant;
use uuid::Uuid;

use crate::busqueda::tiene_codigo;
use crate::contexto::Contexto;
use crate::fragmentar::{Fragmento, fragmentar};
use crate::grafo::{Extraccion, extraer_todo};
use crate::lector::extension_simple;
use crate::nombres;
use crate::originales::{Guardado, Recepcion};
use crate::paso::hasta_el_paso;
use crate::sesion::{ErrorSesion, Sesion};

/// De un texto más largo que esto se encarga el lector de archivos.
pub const NOTA_MAXIMA: usize = 10 * 1024 * 1024;
const TITULO_MAXIMO: usize = 200;
const NOMBRE_MAXIMO: usize = 200;
const AREAS_MAXIMAS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Estado {
    PorRevisar,
    Listo,
}

/// En qué va la lectura de un archivo. Las notas se leen al subirlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EstadoLectura {
    Lista,
    Pendiente,
    /// Nadie sabe leer ese formato todavía.
    SinLector,
    Error,
}

impl EstadoLectura {
    fn de(lectura: &str) -> Self {
        match lectura {
            "lista" => Self::Lista,
            "sin_lector" => Self::SinLector,
            "error" => Self::Error,
            _ => Self::Pendiente,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Subida {
    pub documento: Uuid,
    pub estado: Estado,
    /// Ya podía ver ese contenido, así que no se creó otro documento.
    pub repetido: bool,
    pub lectura: EstadoLectura,
    /// Dice que la nota menciona más de lo que se conecta.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aviso: Option<&'static str>,
}

/// Lo que dura guardar en el grafo con un paso de 100 ms, en microsegundos. Con un millón de nodos
/// es entre cinco y once veces lo que suele tardar: 2,000 nodos, unos 110 ms si ya existían y 140
/// si son nuevos; conectados en cadena, 210 y 380. El margen es para cuando el disco va lento:
/// pasarse, que duplica la espera, le toca más a lo nuevo. Repetir una mención cuesta lo mismo
/// exista o no el nodo, así que lleva menos margen.
const POR_NOTA: usize = 20_000;
const POR_NODO: usize = 550;
const POR_MENCION: usize = 60;
const POR_CONEXION: usize = 300;

const NO_CUPO_TODO: &str = "La nota menciona demasiadas cosas: algunas no se conectaron.";

#[derive(Debug)]
pub enum ErrorSubida {
    Sesion(ErrorSesion),
    Titulo,
    Vacio,
    /// Otra subida lleva demasiado tiempo guardando en el grafo.
    GrafoOcupado,
    Archivo(io::Error),
    Base(sqlx::Error),
}

impl From<ErrorSesion> for ErrorSubida {
    fn from(error: ErrorSesion) -> Self {
        Self::Sesion(error)
    }
}

impl From<sqlx::Error> for ErrorSubida {
    fn from(error: sqlx::Error) -> Self {
        // `lock_not_available`: solo `guardar_extraccion` pone un límite.
        if tiene_codigo(&error, "55P03") {
            Self::GrafoOcupado
        } else {
            Self::Base(error)
        }
    }
}

#[derive(Debug)]
pub enum ErrorAccion {
    Sesion(ErrorSesion),
    /// No existe o no lo puede ver: no se dice cuál.
    NoEncontrado,
    SinPermiso,
    EstadoIncorrecto,
    SinAreas,
    DemasiadasAreas,
    /// Solo lo recibe el dueño; a los demás les falta permiso exista o no.
    AreaInexistente,
    Base(sqlx::Error),
}

impl From<ErrorSesion> for ErrorAccion {
    fn from(error: ErrorSesion) -> Self {
        Self::Sesion(error)
    }
}

impl From<sqlx::Error> for ErrorAccion {
    fn from(error: sqlx::Error) -> Self {
        Self::Base(error)
    }
}

pub fn revisar_titulo(titulo: &str) -> Result<&str, ErrorSubida> {
    nombres::limpiar(titulo)
        .filter(|titulo| titulo.chars().count() <= TITULO_MAXIMO)
        .ok_or(ErrorSubida::Titulo)
}

/// Guarda un archivo. Las notas de texto se leen aquí; lo demás queda en la cola del lector, y
/// mientras tanto se encuentra por su ficha.
///
/// Queda publicado solo si quien lo sube es el dueño o responsable del área; si no, espera en
/// «por revisar», también cuando el área pedida es ajena o no existe.
pub async fn subir(
    contexto: &Contexto,
    sesion: &Sesion,
    titulo: &str,
    nombre: Option<&str>,
    recibido: Recepcion,
    area: Option<Uuid>,
) -> Result<Subida, ErrorSubida> {
    if !sesion.puede_subir {
        return Err(ErrorSesion::SinPermiso.into());
    }
    let titulo = revisar_titulo(titulo)?;
    let nombre = nombre.and_then(nombres::de_archivo);
    let extension = nombre
        .as_deref()
        .and_then(|nombre| nombre.rsplit_once('.'))
        .and_then(|(_, extension)| extension_simple(extension));
    let nombre: Option<String> = nombre.map(|n| n.chars().take(NOMBRE_MAXIMO).collect());

    let tamano = recibido.tamano();
    let de_la_ficha = titulo.to_owned();
    let de_la_nota = extension.clone();
    // Leer, dividir y escribir en disco detendría las demás peticiones.
    let (guardado, fragmentos, (extracciones, incompleta)) =
        tokio::task::spawn_blocking(move || {
            let nota = leer_nota(&recibido, de_la_nota.as_deref())?;
            let guardado = recibido.terminar().map_err(ErrorSubida::Archivo)?;
            let fragmentos = nota.map(|texto| fragmentar(&texto));
            // El título está en el primer fragmento, que se escribe en la base.
            let textos = once(de_la_ficha.as_str())
                .chain(fragmentos.iter().flatten().map(|f| f.texto.as_str()));
            let extraido = extraer_todo(textos);
            Ok::<_, ErrorSubida>((guardado, fragmentos, extraido))
        })
        .await
        .map_err(|error| ErrorSubida::Archivo(error.into()))??;

    // Si algo falla de aquí en adelante, el original se queda: puede ser el de otra subida.
    let mut tx = contexto.bases.escribir_sesion(sesion).await?;
    let aviso = incompleta.then_some(NO_CUPO_TODO);
    if let Some((documento, estado, lectura)) = repetida(&mut tx, &guardado.huella, area).await? {
        return Ok(Subida {
            documento,
            estado,
            repetido: true,
            lectura,
            aviso,
        });
    }
    let archivo = Archivo {
        titulo,
        nombre: nombre.as_deref(),
        extension: extension.as_deref(),
        guardado: &guardado,
        tamano,
        zona_horaria: &contexto.zona_horaria,
    };
    let lectura = if fragmentos.is_some() {
        EstadoLectura::Lista
    } else {
        EstadoLectura::Pendiente
    };
    let (documento, fragmentos) = agregar(&mut tx, sesion.sujeto, archivo, fragmentos).await?;
    let turno = conectar(&mut tx, documento, &fragmentos, &extracciones).await?;
    let estado = publicar(&mut tx, documento, area).await?;
    if let Some(desde) = turno {
        // Hasta aquí, lo que tardó depende de lo que ya había en el grafo. Al terminar la
        // transacción aparece la nota y puede guardar quien espera el turno, así que se completa
        // antes hasta un tiempo que depende solo de la nota.
        hasta_el_paso(desde, tiempo_en_el_grafo(contexto.paso, &extracciones)).await;
    }
    tx.commit().await?;
    if lectura == EstadoLectura::Pendiente {
        contexto.hay_archivos.notify_one();
    }
    Ok(Subida {
        documento,
        estado,
        repetido: false,
        lectura,
        aviso,
    })
}

/// Lo que dura guardar eso en el grafo, con cualquier grafo. `guardar_extraccion` trabaja según
/// lo que trae la nota y no según lo que ya hay.
pub fn tiempo_en_el_grafo(paso: Duration, extracciones: &[Extraccion]) -> Duration {
    let menciones = || extracciones.iter().flat_map(|e| &e.nodos);
    let nodos: HashSet<_> = menciones().map(|nodo| &nodo.identificador).collect();
    let conexiones: usize = extracciones.iter().map(|e| e.conexiones.len()).sum();
    let micros = POR_NOTA
        + nodos.len() * POR_NODO
        + menciones().count() * POR_MENCION
        + conexiones * POR_CONEXION;
    paso.saturating_mul(u32::try_from(micros).unwrap_or(u32::MAX)) / 100_000
}

/// Cómo empiezan los archivos que no son texto aunque no tengan caracteres nulos.
const NO_SON_TEXTO: [&[u8]; 11] = [
    b"%PDF-",
    // ZIP, y con él Word, Excel y PowerPoint. El segundo es el de uno vacío.
    b"PK\x03\x04",
    b"PK\x05\x06",
    b"\x89PNG\r\n\x1a\n",
    b"\xff\xd8\xff",                     // JPEG
    b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1", // Office anterior a 2007
    b"GIF8",
    b"\x1f\x8b", // gzip
    b"7z\xbc\xaf\x27\x1c",
    b"Rar!\x1a\x07",
    b"{\\rtf",
];

/// Son texto, pero el lector les saca más: filas, asuntos o los datos de una factura.
const CON_FORMATO: [&str; 9] = [
    "csv", "eml", "htm", "html", "rtf", "svg", "tsv", "xhtml", "xml",
];

/// El texto, si es una nota. `None` si le toca al lector de archivos.
fn leer_nota(recibido: &Recepcion, extension: Option<&str>) -> Result<Option<String>, ErrorSubida> {
    if recibido.tamano() == 0 {
        return Err(ErrorSubida::Vacio);
    }
    if recibido.tamano() > NOTA_MAXIMA as u64 {
        return Ok(None);
    }
    let bytes = recibido.leer().map_err(ErrorSubida::Archivo)?;
    let Some(texto) = leer_texto(&bytes) else {
        return Ok(None);
    };
    let inicio = texto.trim_start();
    if inicio.is_empty() {
        return Err(ErrorSubida::Vacio);
    }
    let empieza = |con: &str| {
        inicio
            .get(..con.len())
            .is_some_and(|parte| parte.eq_ignore_ascii_case(con))
    };
    let con_formato = extension.is_some_and(|extension| CON_FORMATO.contains(&extension))
        || ["<?xml", "<!doctype html", "<html"]
            .into_iter()
            .any(empieza);
    Ok((!con_formato).then_some(texto))
}

/// `None` si no parece texto. Lo es si trae la marca de UTF-16, si es UTF-8 válido o, en
/// otro caso, se toma como Windows-1252, aunque traiga la marca de UTF-8.
fn leer_texto(bytes: &[u8]) -> Option<String> {
    if NO_SON_TEXTO.iter().any(|inicio| bytes.starts_with(inicio)) {
        return None;
    }
    let (mut codificacion, marca) = Encoding::for_bom(bytes).unwrap_or((UTF_8, 0));
    // La marca no es parte del texto.
    let contenido = &bytes[marca..];
    if codificacion == UTF_8 && str::from_utf8(contenido).is_err() {
        codificacion = WINDOWS_1252;
    }
    let (texto, _) = codificacion.decode_without_bom_handling(contenido);
    // Un texto no tiene caracteres nulos, y PostgreSQL tampoco los admite.
    (!texto.contains('\0')).then(|| texto.into_owned())
}

/// El documento que ya tiene ese contenido en el área a la que va, si lo hay.
async fn repetida(
    tx: &mut PgConnection,
    huella: &[u8],
    pedida: Option<Uuid>,
) -> sqlx::Result<Option<(Uuid, Estado, EstadoLectura)>> {
    let fila: Option<(Uuid, bool, String)> = sqlx::query_as(
        "SELECT r.documento, r.publicado, v.lectura
         FROM documento_repetido($1, $2) r
         JOIN versiones v ON v.documento_id = r.documento AND v.vigente",
    )
    .bind(huella)
    .bind(pedida)
    .fetch_optional(tx)
    .await?;
    Ok(fila.map(|(documento, publicado, lectura)| {
        let estado = if publicado {
            Estado::Listo
        } else {
            Estado::PorRevisar
        };
        (documento, estado, EstadoLectura::de(&lectura))
    }))
}

struct Archivo<'a> {
    titulo: &'a str,
    nombre: Option<&'a str>,
    extension: Option<&'a str>,
    guardado: &'a Guardado,
    tamano: u64,
    zona_horaria: &'a str,
}

impl Archivo<'_> {
    /// Lo que dice la ficha antes de la fecha.
    fn que_es(&self, es_nota: bool) -> String {
        match self.nombre {
            Some(nombre) => format!("Archivo {nombre}, subido"),
            None if es_nota => "Nota de texto, subida".to_owned(),
            None => "Archivo, subido".to_owned(),
        }
    }

    /// PostgreSQL toma «factura_acme.pdf» como una sola palabra: así se encuentra por cada una.
    fn palabras(&self) -> Option<String> {
        let nombre = self.nombre?;
        let separadas = nombre.replace(['_', '-', '.'], " ");
        (separadas != nombre).then_some(separadas)
    }
}

/// Agrega el documento «por revisar», con su versión y sus fragmentos; sin ellos, queda en la
/// cola del lector. Devuelve también los identificadores de los fragmentos, en orden.
async fn agregar(
    tx: &mut PgConnection,
    sujeto: Uuid,
    archivo: Archivo<'_>,
    fragmentos: Option<Vec<Fragmento>>,
) -> sqlx::Result<(Uuid, Vec<Uuid>)> {
    let [documento, version, ficha] = [(); 3].map(|()| Uuid::new_v4());
    sqlx::query(
        "INSERT INTO documentos (id, titulo, clase, subido_por) VALUES ($1, $2, 'archivo', $3)",
    )
    .bind(documento)
    .bind(archivo.titulo)
    .bind(sujeto)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO versiones (id, documento_id, numero, huella, tipo_mime, tamano,
                                ruta_relativa, lectura, extension, vigente)
         VALUES ($1, $2, 1, $3, $4, $5, $6, $7, $8, true)",
    )
    .bind(version)
    .bind(documento)
    .bind(&archivo.guardado.huella)
    // El de los demás lo dice el lector.
    .bind(if fragmentos.is_some() {
        "text/plain"
    } else {
        "application/octet-stream"
    })
    .bind(archivo.tamano as i64)
    .bind(&archivo.guardado.ruta_relativa)
    .bind(if fragmentos.is_some() {
        "lista"
    } else {
        "pendiente"
    })
    .bind(archivo.extension)
    .execute(&mut *tx)
    .await?;

    // La ficha permite encontrar el archivo por su título, tipo, fecha o autor.
    sqlx::query(
        "INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         SELECT $1, $2, $3, 0, '{}',
                concat_ws(E'\\n', $4,
                          format('%s el %s por %s', $6,
                                 to_char(now() AT TIME ZONE $5, 'YYYY-MM-DD'), mi_nombre()),
                          $7)",
    )
    .bind(ficha)
    .bind(version)
    .bind(documento)
    .bind(archivo.titulo)
    .bind(archivo.zona_horaria)
    .bind(archivo.que_es(fragmentos.is_some()))
    .bind(archivo.palabras())
    .execute(&mut *tx)
    .await?;

    let Some(fragmentos) = fragmentos else {
        return Ok((documento, vec![ficha]));
    };
    // Todos en una sola orden. Casi todo lo que tarda es PostgreSQL preparando el texto para
    // buscarlo en español.
    let ids: Vec<Uuid> = fragmentos.iter().map(|_| Uuid::new_v4()).collect();
    let ordenes: Vec<i32> = fragmentos.iter().map(|f| f.orden).collect();
    let ubicaciones: Vec<String> = fragmentos.iter().map(|f| f.ubicacion.to_string()).collect();
    let textos: Vec<String> = fragmentos.into_iter().map(|f| f.texto).collect();
    sqlx::query(
        "INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         SELECT f.id, $1, $2, f.orden, f.ubicacion::jsonb, f.texto
         FROM unnest($3::uuid[], $4::int[], $5::text[], $6::text[])
                  AS f (id, orden, ubicacion, texto)",
    )
    .bind(version)
    .bind(documento)
    .bind(&ids)
    .bind(ordenes)
    .bind(ubicaciones)
    .bind(textos)
    .execute(&mut *tx)
    .await?;
    Ok((documento, once(ficha).chain(ids).collect()))
}

/// Pasa al grafo lo que se sacó de cada fragmento. Va al final porque desde aquí hasta que esta
/// termine esperan las demás subidas que agregan algo al grafo. Devuelve cuándo le tocó, si tenía
/// algo que agregar.
pub(crate) async fn conectar(
    tx: &mut PgConnection,
    documento: Uuid,
    fragmentos: &[Uuid],
    extracciones: &[Extraccion],
) -> sqlx::Result<Option<Instant>> {
    let con_algo: Vec<Value> = fragmentos
        .iter()
        .zip(extracciones)
        .filter(|(_, extraccion)| !extraccion.nodos.is_empty())
        .map(|(fragmento, extraccion)| extraccion.para_guardar(*fragmento))
        .collect();
    if con_algo.is_empty() {
        return Ok(None);
    }
    let lleva: f64 = sqlx::query_scalar("SELECT guardar_extraccion($1, $2::jsonb)")
        .bind(documento)
        .bind(Value::Array(con_algo).to_string())
        .fetch_one(tx)
        .await?;
    // El reloj de la base podría ajustarse a media consulta.
    let lleva = Duration::try_from_secs_f64(lleva).unwrap_or_default();
    let ahora = Instant::now();
    Ok(Some(ahora.checked_sub(lleva).unwrap_or(ahora)))
}

/// Confirma lo recién subido si la base dice en qué área puede publicarlo esta persona.
async fn publicar(
    tx: &mut PgConnection,
    documento: Uuid,
    pedida: Option<Uuid>,
) -> sqlx::Result<Estado> {
    let area: Option<Uuid> = sqlx::query_scalar("SELECT area_para_publicar($1)")
        .bind(pedida)
        .fetch_one(&mut *tx)
        .await?;
    let Some(area) = area else {
        return Ok(Estado::PorRevisar);
    };
    let resultado: String = sqlx::query_scalar("SELECT confirmar_documento($1, $2)")
        .bind(documento)
        .bind([area])
        .fetch_one(&mut *tx)
        .await?;
    // Si acaba de perder el área, la nota se queda por revisar.
    Ok(if resultado == "hecho" {
        Estado::Listo
    } else {
        Estado::PorRevisar
    })
}

/// Publica en esas áreas algo que estaba por revisar.
pub async fn confirmar(
    contexto: &Contexto,
    sesion: &Sesion,
    documento: Uuid,
    areas: &[Uuid],
) -> Result<(), ErrorAccion> {
    comprobar_cantidad(areas)?;
    let accion = sqlx::query_scalar("SELECT confirmar_documento($1, $2)")
        .bind(documento)
        .bind(areas);
    pedir(contexto, sesion, accion).await
}

/// Reemplaza la lista completa de áreas de algo ya publicado.
pub async fn cambiar_areas(
    contexto: &Contexto,
    sesion: &Sesion,
    documento: Uuid,
    areas: &[Uuid],
) -> Result<(), ErrorAccion> {
    comprobar_cantidad(areas)?;
    let accion = sqlx::query_scalar("SELECT cambiar_areas_documento($1, $2)")
        .bind(documento)
        .bind(areas);
    pedir(contexto, sesion, accion).await
}

pub async fn a_papelera(
    contexto: &Contexto,
    sesion: &Sesion,
    documento: Uuid,
) -> Result<(), ErrorAccion> {
    let accion = sqlx::query_scalar("SELECT a_papelera($1)").bind(documento);
    pedir(contexto, sesion, accion).await
}

/// Saca de la papelera. Queda como estaba: publicado en sus áreas o «por revisar».
pub async fn restaurar(
    contexto: &Contexto,
    sesion: &Sesion,
    documento: Uuid,
) -> Result<(), ErrorAccion> {
    let accion = sqlx::query_scalar("SELECT restaurar_documento($1)").bind(documento);
    pedir(contexto, sesion, accion).await
}

fn comprobar_cantidad(areas: &[Uuid]) -> Result<(), ErrorAccion> {
    if areas.len() > AREAS_MAXIMAS {
        return Err(ErrorAccion::DemasiadasAreas);
    }
    Ok(())
}

async fn pedir(
    contexto: &Contexto,
    sesion: &Sesion,
    accion: QueryScalar<'_, Postgres, String, PgArguments>,
) -> Result<(), ErrorAccion> {
    let mut tx = contexto.bases.escribir_sesion(sesion).await?;
    let resultado = accion.fetch_one(&mut *tx).await?;
    tx.commit().await?;
    match resultado.as_str() {
        "hecho" => Ok(()),
        "no_encontrado" => Err(ErrorAccion::NoEncontrado),
        "sin_permiso" => Err(ErrorAccion::SinPermiso),
        "estado_incorrecto" => Err(ErrorAccion::EstadoIncorrecto),
        "sin_areas" => Err(ErrorAccion::SinAreas),
        "area_inexistente" => Err(ErrorAccion::AreaInexistente),
        otro => {
            let causa = format!("resultado desconocido: {otro}");
            Err(ErrorAccion::Base(sqlx::Error::Decode(causa.into())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_tiempo_en_el_grafo_depende_de_lo_que_trae_la_nota() {
        let ms = |textos: &[String]| {
            let (extracciones, _) = extraer_todo(textos.iter().map(String::as_str));
            tiempo_en_el_grafo(Duration::from_millis(100), &extracciones).as_micros() as f64
                / 1000.0
        };
        let parte = |desde: usize| -> String {
            (desde..desde + 50)
                .map(|i| format!("[[dato:n{i}]] "))
                .collect()
        };
        assert_eq!(ms(&["[[dato:uno]]".to_owned()]), 20.61);
        assert_eq!(ms(&["[[dato:uno|es|dato:dos]]".to_owned()]), 21.52);
        let distintos: Vec<String> = (0..40).map(|i| parte(i * 50)).collect();
        assert_eq!(ms(&distintos[..10]), 325.0);
        assert_eq!(ms(&distintos[..20]), 630.0);
        assert_eq!(ms(&distintos), 1240.0);
        // Repetir los mismos 50 nodos 20,000 veces no es traer 20,000 nodos.
        assert_eq!(ms(&vec![parte(0); 400]), 1247.5);
        // Una lista de 2,000 con cada uno conectado al siguiente no debe pasar de 2 segundos.
        let cadena: Vec<String> = (0..50)
            .map(|i| {
                let enlaces =
                    (i * 40..(i + 1) * 40).map(|j| format!("[[dato:{j}|es|dato:{}]]", j + 1));
                enlaces.collect()
            })
            .collect();
        assert_eq!(ms(&cadena[..49]), 1807.09);
        // Sin paso, como en casi todas las pruebas, no se espera.
        let (extracciones, _) = extraer_todo(["[[dato:uno]]"]);
        assert!(tiempo_en_el_grafo(Duration::ZERO, &extracciones).is_zero());
    }
}
