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
use crate::nombres;
use crate::originales::Guardado;
use crate::paso::hasta_el_paso;
use crate::sesion::{ErrorSesion, Sesion};

pub const TAMANO_MAXIMO: usize = 10 * 1024 * 1024;
const TITULO_MAXIMO: usize = 200;
const AREAS_MAXIMAS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Estado {
    PorRevisar,
    Listo,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Subida {
    pub documento: Uuid,
    pub estado: Estado,
    /// Ya podía ver ese contenido, así que no se creó otro documento.
    pub repetido: bool,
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
    DemasiadoGrande,
    NoEsTexto,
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

/// Guarda una nota. Queda publicada solo si quien la sube es el dueño o responsable del
/// área; si no, espera en «por revisar», también cuando el área pedida es ajena o no existe.
pub async fn subir_texto(
    contexto: &Contexto,
    sesion: &Sesion,
    titulo: &str,
    bytes: &[u8],
    area: Option<Uuid>,
) -> Result<Subida, ErrorSubida> {
    if !sesion.puede_subir {
        return Err(ErrorSesion::SinPermiso.into());
    }
    let titulo = nombres::limpiar(titulo)
        .filter(|titulo| titulo.chars().count() <= TITULO_MAXIMO)
        .ok_or(ErrorSubida::Titulo)?;
    if bytes.len() > TAMANO_MAXIMO {
        return Err(ErrorSubida::DemasiadoGrande);
    }

    let originales = contexto.originales.clone();
    let contenido = bytes.to_vec();
    let de_la_ficha = titulo.to_owned();
    // Leer, dividir y escribir en disco detendría las demás peticiones.
    let (guardado, fragmentos, (extracciones, incompleta)) =
        tokio::task::spawn_blocking(move || {
            let texto = leer_texto(&contenido).ok_or(ErrorSubida::NoEsTexto)?;
            if texto.trim().is_empty() {
                return Err(ErrorSubida::Vacio);
            }
            let guardado = originales
                .guardar(&contenido)
                .map_err(ErrorSubida::Archivo)?;
            let fragmentos = fragmentar(&texto);
            // El título está en el primer fragmento, que se escribe en la base.
            let textos =
                once(de_la_ficha.as_str()).chain(fragmentos.iter().map(|f| f.texto.as_str()));
            let extraido = extraer_todo(textos);
            Ok((guardado, fragmentos, extraido))
        })
        .await
        .map_err(|error| ErrorSubida::Archivo(error.into()))??;

    // Si algo falla de aquí en adelante, el original se queda: puede ser el de otra subida.
    let mut tx = contexto.bases.escribir_sesion(sesion).await?;
    let aviso = incompleta.then_some(NO_CUPO_TODO);
    if let Some((documento, estado)) = repetida(&mut tx, &guardado.huella, area).await? {
        return Ok(Subida {
            documento,
            estado,
            repetido: true,
            aviso,
        });
    }
    let nota = Nota {
        titulo,
        guardado: &guardado,
        tamano: bytes.len(),
        zona_horaria: &contexto.zona_horaria,
    };
    let (documento, fragmentos) = agregar(&mut tx, sesion.sujeto, nota, fragmentos).await?;
    let turno = conectar(&mut tx, documento, &fragmentos, &extracciones).await?;
    let estado = publicar(&mut tx, documento, area).await?;
    if let Some(desde) = turno {
        // Hasta aquí, lo que tardó depende de lo que ya había en el grafo. Al terminar la
        // transacción aparece la nota y puede guardar quien espera el turno, así que se completa
        // antes hasta un tiempo que depende solo de la nota.
        hasta_el_paso(desde, tiempo_en_el_grafo(contexto.paso, &extracciones)).await;
    }
    tx.commit().await?;
    Ok(Subida {
        documento,
        estado,
        repetido: false,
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
const NO_SON_TEXTO: [&[u8]; 10] = [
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
];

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
) -> sqlx::Result<Option<(Uuid, Estado)>> {
    let fila: Option<(Uuid, bool)> =
        sqlx::query_as("SELECT documento, publicado FROM documento_repetido($1, $2)")
            .bind(huella)
            .bind(pedida)
            .fetch_optional(tx)
            .await?;
    Ok(fila.map(|(documento, publicado)| {
        let estado = if publicado {
            Estado::Listo
        } else {
            Estado::PorRevisar
        };
        (documento, estado)
    }))
}

struct Nota<'a> {
    titulo: &'a str,
    guardado: &'a Guardado,
    tamano: usize,
    zona_horaria: &'a str,
}

/// Agrega el documento «por revisar», con su versión y sus fragmentos. Devuelve también los
/// identificadores de los fragmentos, en orden.
async fn agregar(
    tx: &mut PgConnection,
    sujeto: Uuid,
    nota: Nota<'_>,
    fragmentos: Vec<Fragmento>,
) -> sqlx::Result<(Uuid, Vec<Uuid>)> {
    let [documento, version, ficha] = [(); 3].map(|()| Uuid::new_v4());
    sqlx::query(
        "INSERT INTO documentos (id, titulo, clase, subido_por) VALUES ($1, $2, 'archivo', $3)",
    )
    .bind(documento)
    .bind(nota.titulo)
    .bind(sujeto)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO versiones (id, documento_id, numero, huella, tipo_mime, tamano,
                                ruta_relativa, lectura, vigente)
         VALUES ($1, $2, 1, $3, 'text/plain', $4, $5, 'lista', true)",
    )
    .bind(version)
    .bind(documento)
    .bind(&nota.guardado.huella)
    .bind(nota.tamano as i64)
    .bind(&nota.guardado.ruta_relativa)
    .execute(&mut *tx)
    .await?;

    // La ficha permite encontrar el archivo por su título, tipo, fecha o autor.
    sqlx::query(
        "INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         SELECT $1, $2, $3, 0, '{}',
                format(E'%s\\nNota de texto, subida el %s por %s',
                       $4, to_char(now() AT TIME ZONE $5, 'YYYY-MM-DD'), mi_nombre())",
    )
    .bind(ficha)
    .bind(version)
    .bind(documento)
    .bind(nota.titulo)
    .bind(nota.zona_horaria)
    .execute(&mut *tx)
    .await?;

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
async fn conectar(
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
