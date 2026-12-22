//! Respuestas de error de la API.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

#[derive(Debug)]
pub enum ErrorApi {
    /// Lo mismo para lo que no existe y para lo ajeno, con el mismo cuerpo.
    NoEncontrado,
    BaseCaida,
}

impl IntoResponse for ErrorApi {
    fn into_response(self) -> Response {
        let (codigo, mensaje) = match self {
            Self::NoEncontrado => (StatusCode::NOT_FOUND, "No se encontró."),
            Self::BaseCaida => (
                StatusCode::SERVICE_UNAVAILABLE,
                "La base de datos no responde.",
            ),
        };
        (codigo, Json(json!({ "error": mensaje }))).into_response()
    }
}
