//! Lo que entra al cerebro: subir, confirmar, cambiar de área, papelera y restaurar.
//!
//! Quién puede hacer cada cosa lo deciden las funciones de la base (0004). Aquí solo se
//! comprueba lo que la base no sabe: si el token permite subir.

use std::io;

use encoding_rs::WINDOWS_1252;
use serde::Serialize;
use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use sqlx::{PgConnection, Postgres};
use uuid::Uuid;

use crate::contexto::Contexto;
use crate::fragmentar::{Fragmento, fragmentar};
use crate::originales::Guardado;
use crate::sesion::Sesion;

pub const TAMANO_MAXIMO: usize = 10 * 1024 * 1024;
const TITULO_MAXIMO: usize = 200;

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
}

#[derive(Debug)]
pub enum ErrorSubida {
    SinPermiso,
    Titulo,
    Vacio,
    DemasiadoGrande,
    Archivo(io::Error),
    Base(sqlx::Error),
}

impl From<sqlx::Error> for ErrorSubida {
    fn from(error: sqlx::Error) -> Self {
        Self::Base(error)
    }
}

#[derive(Debug)]
pub enum ErrorAccion {
    /// No existe o no lo puede ver: no se dice cuál.
    NoEncontrado,
    SinPermiso,
    EstadoIncorrecto,
    SinAreas,
    /// Solo lo recibe el dueño; a los demás les falta permiso exista o no.
    AreaInexistente,
    Base(sqlx::Error),
}

impl From<sqlx::Error> for ErrorAccion {
    fn from(error: sqlx::Error) -> Self {
        Self::Base(error)
    }
}

/// Guarda una nota. Queda publicada solo si quien la sube es responsable del área; si no,
/// espera en «por revisar», también cuando el área pedida es ajena o no existe.
pub async fn subir_texto(
    contexto: &Contexto,
    sesion: &Sesion,
    titulo: &str,
    bytes: &[u8],
    area: Option<Uuid>,
) -> Result<Subida, ErrorSubida> {
    if !sesion.puede_subir {
        return Err(ErrorSubida::SinPermiso);
    }
    let titulo = titulo.trim();
    if titulo.is_empty()
        || titulo.contains(char::is_control)
        || titulo.chars().count() > TITULO_MAXIMO
    {
        return Err(ErrorSubida::Titulo);
    }
    if bytes.len() > TAMANO_MAXIMO {
        return Err(ErrorSubida::DemasiadoGrande);
    }

    let originales = contexto.originales.clone();
    let contenido = bytes.to_vec();
    // Leer, dividir y escribir en disco detendría las demás peticiones.
    let (guardado, fragmentos) = tokio::task::spawn_blocking(move || {
        let texto = leer_texto(&contenido);
        if texto.trim().is_empty() {
            return Err(ErrorSubida::Vacio);
        }
        let guardado = originales
            .guardar(&contenido)
            .map_err(ErrorSubida::Archivo)?;
        Ok((guardado, fragmentar(&texto)))
    })
    .await
    .map_err(|error| ErrorSubida::Archivo(error.into()))??;

    let mut tx = contexto.bases.escribir_como(sesion.sujeto).await?;
    if let Some(subida) = ya_visible(&mut tx, &guardado.huella).await? {
        return Ok(subida);
    }
    let documento = agregar(
        &mut tx,
        sesion.sujeto,
        titulo,
        &guardado,
        bytes.len(),
        fragmentos,
    )
    .await?;
    let estado = publicar(&mut tx, documento, area).await?;
    tx.commit().await?;
    Ok(Subida {
        documento,
        estado,
        repetido: false,
    })
}

fn leer_texto(bytes: &[u8]) -> String {
    // La marca que agrega el Bloc de notas no es parte del texto.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let texto = match str::from_utf8(bytes) {
        Ok(texto) => texto.into(),
        Err(_) => WINDOWS_1252.decode_without_bom_handling(bytes).0,
    };
    // PostgreSQL no admite el carácter nulo. El original lo conserva.
    texto.replace('\0', "\u{fffd}")
}

/// Un documento con ese contenido que este sujeto ya puede ver, sin contar la papelera.
/// La base oculta los ajenos, así que no se sabe si existen.
async fn ya_visible(tx: &mut PgConnection, huella: &[u8]) -> sqlx::Result<Option<Subida>> {
    let fila: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT d.id, d.estado = 'listo'
         FROM versiones v JOIN documentos d ON d.id = v.documento_id
         WHERE v.huella = $1 AND v.vigente AND d.estado IN ('listo', 'por_revisar')
         ORDER BY d.estado = 'listo' DESC, d.creado, d.id LIMIT 1",
    )
    .bind(huella)
    .fetch_optional(tx)
    .await?;
    Ok(fila.map(|(documento, publicado)| Subida {
        documento,
        estado: if publicado {
            Estado::Listo
        } else {
            Estado::PorRevisar
        },
        repetido: true,
    }))
}

/// Agrega el documento «por revisar», con su versión y sus fragmentos.
async fn agregar(
    tx: &mut PgConnection,
    sujeto: Uuid,
    titulo: &str,
    guardado: &Guardado,
    tamano: usize,
    fragmentos: Vec<Fragmento>,
) -> sqlx::Result<Uuid> {
    let [documento, version] = [(); 2].map(|()| Uuid::new_v4());
    sqlx::query(
        "INSERT INTO documentos (id, titulo, clase, subido_por) VALUES ($1, $2, 'archivo', $3)",
    )
    .bind(documento)
    .bind(titulo)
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
    .bind(&guardado.huella)
    .bind(tamano as i64)
    .bind(&guardado.ruta_relativa)
    .execute(&mut *tx)
    .await?;

    // La ficha permite encontrar el archivo por su título, tipo, fecha o autor.
    sqlx::query(
        "INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         SELECT $1, $2, $3, 0, '{}',
                format(E'%s\\nNota de texto, subida el %s por %s',
                       $4, to_char(now(), 'YYYY-MM-DD'), mi_nombre())",
    )
    .bind(Uuid::new_v4())
    .bind(version)
    .bind(documento)
    .bind(titulo)
    .execute(&mut *tx)
    .await?;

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
    .bind(ids)
    .bind(ordenes)
    .bind(ubicaciones)
    .bind(textos)
    .execute(&mut *tx)
    .await?;
    Ok(documento)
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

/// Saca de la papelera. Vuelve a «por revisar», no a donde estaba publicado.
pub async fn restaurar(
    contexto: &Contexto,
    sesion: &Sesion,
    documento: Uuid,
) -> Result<(), ErrorAccion> {
    let accion = sqlx::query_scalar("SELECT restaurar_documento($1)").bind(documento);
    pedir(contexto, sesion, accion).await
}

async fn pedir(
    contexto: &Contexto,
    sesion: &Sesion,
    accion: QueryScalar<'_, Postgres, String, PgArguments>,
) -> Result<(), ErrorAccion> {
    let mut tx = contexto.bases.escribir_como(sesion.sujeto).await?;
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
