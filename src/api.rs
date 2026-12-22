//! Rutas HTTP.

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{
    DefaultBodyLimit, FromRef, FromRequest, FromRequestParts, Path, Query, Request, State,
};
use axum::http::StatusCode;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::contexto::Contexto;
use crate::db::Bases;
use crate::documentos::{self, Subida, TAMANO_MAXIMO};
use crate::error::ErrorApi;
use crate::sesion::{self, ErrorSesion, Sesion};

pub fn rutas(contexto: Contexto) -> Router {
    Router::new()
        .route("/salud", get(salud))
        .route(
            "/api/documentos",
            post(subir).layer(DefaultBodyLimit::max(TAMANO_MAXIMO)),
        )
        .route("/api/documentos/{id}/confirmar", post(confirmar))
        .route("/api/documentos/{id}/areas", post(cambiar_areas))
        .route("/api/documentos/{id}/papelera", post(a_papelera))
        .route("/api/documentos/{id}/restaurar", post(restaurar))
        .fallback(async || ErrorApi::NoEncontrado)
        .with_state(contexto)
}

async fn salud(State(bases): State<Bases>) -> Result<Json<Value>, ErrorApi> {
    sqlx::query("SELECT 1")
        .execute(&bases.lector)
        .await
        .map_err(|causa| ErrorApi::base_caida("La revisión de salud", &causa))?;
    Ok(Json(json!({ "estado": "ok" })))
}

#[derive(Deserialize)]
struct DatosDeSubida {
    /// Si falta, la respuesta es la misma que si está vacío.
    #[serde(default)]
    titulo: String,
    area: Option<Uuid>,
}

/// El cuerpo de la petición es el contenido del archivo, sin envoltura.
async fn subir(
    State(contexto): State<Contexto>,
    sesion: Sesion,
    datos: Result<Query<DatosDeSubida>, QueryRejection>,
    peticion: Request,
) -> Result<(StatusCode, Json<Subida>), ErrorApi> {
    // Antes de recibir el archivo, para no gastar memoria en quien no puede subir.
    if !sesion.puede_subir {
        return Err(ErrorApi::SinPermiso);
    }
    let Query(datos) = datos.map_err(|_| ErrorApi::MalEscrita)?;
    let bytes = Bytes::from_request(peticion, &())
        .await
        .map_err(|rechazo| match rechazo.status() {
            StatusCode::PAYLOAD_TOO_LARGE => ErrorApi::DemasiadoGrande,
            _ => ErrorApi::MalEscrita,
        })?;
    let subida =
        documentos::subir_texto(&contexto, &sesion, &datos.titulo, &bytes, datos.area).await?;
    let codigo = if subida.repetido {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((codigo, Json(subida)))
}

type Identificador = Result<Path<Uuid>, PathRejection>;

/// Algo que no es un identificador tampoco es de ningún documento.
fn documento(id: Identificador) -> Result<Uuid, ErrorApi> {
    id.map(|Path(id)| id).map_err(|_| ErrorApi::NoEncontrado)
}

#[derive(Deserialize)]
struct Areas {
    areas: Vec<Uuid>,
}

fn areas(cuerpo: Result<Json<Areas>, JsonRejection>) -> Result<Vec<Uuid>, ErrorApi> {
    cuerpo
        .map(|Json(cuerpo)| cuerpo.areas)
        .map_err(|_| ErrorApi::MalEscrita)
}

async fn confirmar(
    State(contexto): State<Contexto>,
    sesion: Sesion,
    id: Identificador,
    cuerpo: Result<Json<Areas>, JsonRejection>,
) -> Result<StatusCode, ErrorApi> {
    documentos::confirmar(&contexto, &sesion, documento(id)?, &areas(cuerpo)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cambiar_areas(
    State(contexto): State<Contexto>,
    sesion: Sesion,
    id: Identificador,
    cuerpo: Result<Json<Areas>, JsonRejection>,
) -> Result<StatusCode, ErrorApi> {
    documentos::cambiar_areas(&contexto, &sesion, documento(id)?, &areas(cuerpo)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn a_papelera(
    State(contexto): State<Contexto>,
    sesion: Sesion,
    id: Identificador,
) -> Result<StatusCode, ErrorApi> {
    documentos::a_papelera(&contexto, &sesion, documento(id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn restaurar(
    State(contexto): State<Contexto>,
    sesion: Sesion,
    id: Identificador,
) -> Result<StatusCode, ErrorApi> {
    documentos::restaurar(&contexto, &sesion, documento(id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Una ruta que recibe `Sesion` exige un token vigente.
impl<S> FromRequestParts<S> for Sesion
where
    Bases: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ErrorApi;

    async fn from_request_parts(partes: &mut Parts, estado: &S) -> Result<Self, ErrorApi> {
        // Con dos cabeceras, un intermediario podría haber revisado la otra.
        let mut cabeceras = partes.headers.get_all(AUTHORIZATION).iter();
        let unica = cabeceras.next().filter(|_| cabeceras.next().is_none());
        let token = unica
            .and_then(|valor| valor.to_str().ok()?.split_once(' '))
            .filter(|(esquema, _)| esquema.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token)
            .ok_or(ErrorSesion::Invalido)?;
        Ok(sesion::validar(&Bases::from_ref(estado), token).await?)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use tower::ServiceExt;

    use super::*;
    use crate::originales::Originales;

    /// Con reservas que apuntan a un puerto donde no hay nadie.
    fn contexto_sin_base() -> Contexto {
        let reserva = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(100))
            .connect_lazy_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(1),
            );
        Contexto {
            bases: Bases {
                lector: reserva.clone(),
                app: reserva.clone(),
                auditor: reserva,
            },
            originales: Originales::en(std::path::Path::new("no-se-usa")),
        }
    }

    async fn pedir(ruta: &str) -> (u16, String) {
        pedir_con(ruta, &format!("crb_{}", "A".repeat(43))).await
    }

    async fn pedir_con(ruta: &str, token: &str) -> (u16, String) {
        // «/privada» solo existe aquí, para probar qué pasa al pedir la sesión.
        let rutas = rutas(contexto_sin_base()).merge(
            Router::new()
                .route("/privada", get(async |_: Sesion| ()))
                .with_state(contexto_sin_base()),
        );
        let peticion = Request::get(ruta).header(AUTHORIZATION, format!("Bearer {token}"));
        let respuesta = rutas
            .oneshot(peticion.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let codigo = respuesta.status().as_u16();
        let cuerpo = to_bytes(respuesta.into_body(), 1024).await.unwrap();
        (codigo, String::from_utf8(cuerpo.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn ruta_inexistente_da_404_con_mensaje() {
        let esperado = (404, r#"{"error":"No se encontró."}"#.to_owned());
        assert_eq!(pedir("/no-existe").await, esperado);
    }

    #[tokio::test]
    async fn sin_base_se_avisa_en_vez_de_rechazar_el_token() {
        let esperado = (
            503,
            r#"{"error":"La base de datos no responde."}"#.to_owned(),
        );
        assert_eq!(pedir("/salud").await, esperado);
        assert_eq!(pedir("/privada").await, esperado);
    }

    /// Lo que no puede ser un token se rechaza sin ocupar la base, que aquí no responde.
    #[tokio::test]
    async fn un_token_mal_formado_no_llega_a_la_base() {
        let azar = "A".repeat(43);
        for token in [
            String::new(),
            "crb_".to_owned(),
            azar.clone(),
            format!("crb_{}", &azar[1..]),
            format!("crb_{azar}A"),
            format!("CRB_{azar}"),
            format!("crb_{}=", &azar[1..]),
            format!("crb_{}+", &azar[1..]),
            format!("crb_{}/", &azar[1..]),
        ] {
            assert_eq!(pedir_con("/privada", &token).await.0, 401, "{token}");
        }
        for final_valido in ["-", "_", "z", "9"] {
            let token = format!("crb_{}{final_valido}", &azar[1..]);
            assert_eq!(pedir_con("/privada", &token).await.0, 503, "{token}");
        }
    }
}
