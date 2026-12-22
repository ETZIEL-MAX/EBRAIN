//! Respuestas de error de la API.

use axum::Json;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::sesion::ErrorSesion;

#[derive(Debug)]
pub enum ErrorApi {
    /// Lo mismo para lo que no existe y para lo ajeno, con el mismo cuerpo.
    NoEncontrado,
    /// Lo mismo si el token falta, no existe, venció o fue revocado.
    SinSesion,
    BaseCaida,
}

impl ErrorApi {
    /// La causa es para quien administra; quien pregunta solo recibe el aviso.
    pub fn base_caida(accion: &str, causa: &sqlx::Error) -> Self {
        eprintln!("{accion} falló: {causa}");
        Self::BaseCaida
    }
}

impl From<ErrorSesion> for ErrorApi {
    fn from(error: ErrorSesion) -> Self {
        match error {
            ErrorSesion::Invalido => Self::SinSesion,
            ErrorSesion::Base(causa) => Self::base_caida("La validación de un token", &causa),
        }
    }
}

impl IntoResponse for ErrorApi {
    fn into_response(self) -> Response {
        let cuerpo = |mensaje| Json(json!({ "error": mensaje }));
        match self {
            Self::NoEncontrado => {
                (StatusCode::NOT_FOUND, cuerpo("No se encontró.")).into_response()
            }
            Self::SinSesion => (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
                cuerpo("El token falta o no es válido."),
            )
                .into_response(),
            Self::BaseCaida => (
                StatusCode::SERVICE_UNAVAILABLE,
                cuerpo("La base de datos no responde."),
            )
                .into_response(),
        }
    }
}
