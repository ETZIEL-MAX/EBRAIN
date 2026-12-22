//! Rutas HTTP.

use axum::extract::{FromRef, FromRequestParts, State};
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::db::Bases;
use crate::error::ErrorApi;
use crate::sesion::{self, ErrorSesion, Sesion};

pub fn rutas(bases: Bases) -> Router {
    Router::new()
        .route("/salud", get(salud))
        .fallback(async || ErrorApi::NoEncontrado)
        .with_state(bases)
}

async fn salud(State(bases): State<Bases>) -> Result<Json<Value>, ErrorApi> {
    sqlx::query("SELECT 1")
        .execute(&bases.lector)
        .await
        .map_err(|causa| ErrorApi::base_caida("La revisión de salud", &causa))?;
    Ok(Json(json!({ "estado": "ok" })))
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

    /// Reservas que apuntan a un puerto donde no hay nadie.
    fn bases_caidas() -> Bases {
        let reserva = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(100))
            .connect_lazy_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(1),
            );
        Bases {
            lector: reserva.clone(),
            app: reserva.clone(),
            auditor: reserva,
        }
    }

    async fn pedir(ruta: &str) -> (u16, String) {
        pedir_con(ruta, &format!("crb_{}", "A".repeat(43))).await
    }

    async fn pedir_con(ruta: &str, token: &str) -> (u16, String) {
        // «/privada» solo existe aquí, para probar qué pasa al pedir la sesión.
        let rutas = rutas(bases_caidas()).merge(
            Router::new()
                .route("/privada", get(async |_: Sesion| ()))
                .with_state(bases_caidas()),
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
