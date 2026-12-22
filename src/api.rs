//! Rutas HTTP.

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::db::Bases;
use crate::error::ErrorApi;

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
        .map_err(|causa| {
            // La causa es para quien administra; quien pregunta solo recibe el aviso.
            eprintln!("La revisión de salud falló: {causa}");
            ErrorApi::BaseCaida
        })?;
    Ok(Json(json!({ "estado": "ok" })))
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
        let respuesta = rutas(bases_caidas())
            .oneshot(Request::get(ruta).body(Body::empty()).unwrap())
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
    async fn salud_avisa_si_la_base_no_responde() {
        let esperado = (
            503,
            r#"{"error":"La base de datos no responde."}"#.to_owned(),
        );
        assert_eq!(pedir("/salud").await, esperado);
    }
}
