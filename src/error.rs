//! Respuestas de error de la API.

use axum::Json;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::documentos::{ErrorAccion, ErrorSubida};
use crate::sesion::ErrorSesion;

#[derive(Debug)]
pub enum ErrorApi {
    /// Lo mismo para lo que no existe y para lo ajeno, con el mismo cuerpo.
    NoEncontrado,
    /// Lo mismo si el token falta, no existe, venció o fue revocado.
    SinSesion,
    /// Lo que se pide es visible, pero falta permiso para hacerlo.
    SinPermiso,
    /// Es visible y hay permiso, pero el estado del documento no lo admite.
    EstadoIncorrecto,
    /// La petición no se entiende.
    MalEscrita,
    /// Se entiende, pero lo que trae no sirve. Lleva la explicación.
    NoValido(&'static str),
    DemasiadoGrande,
    /// No se pudo guardar el original.
    DiscoCaido,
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

impl From<ErrorSubida> for ErrorApi {
    fn from(error: ErrorSubida) -> Self {
        match error {
            ErrorSubida::SinPermiso => Self::SinPermiso,
            ErrorSubida::Titulo => Self::NoValido(
                "El título no puede estar vacío, pasar de 200 caracteres ni tener saltos de línea.",
            ),
            ErrorSubida::Vacio => Self::NoValido("El archivo está vacío."),
            ErrorSubida::DemasiadoGrande => Self::DemasiadoGrande,
            ErrorSubida::Archivo(causa) => {
                eprintln!("No se pudo guardar un original: {causa}");
                Self::DiscoCaido
            }
            ErrorSubida::Base(causa) => Self::base_caida("Una subida", &causa),
        }
    }
}

impl From<ErrorAccion> for ErrorApi {
    fn from(error: ErrorAccion) -> Self {
        match error {
            ErrorAccion::NoEncontrado => Self::NoEncontrado,
            ErrorAccion::SinPermiso => Self::SinPermiso,
            ErrorAccion::EstadoIncorrecto => Self::EstadoIncorrecto,
            ErrorAccion::SinAreas => Self::NoValido("Elige al menos un área."),
            ErrorAccion::AreaInexistente => Self::NoValido("Esa área no existe."),
            ErrorAccion::Base(causa) => Self::base_caida("Un cambio de documento", &causa),
        }
    }
}

impl IntoResponse for ErrorApi {
    fn into_response(self) -> Response {
        let cuerpo = |mensaje: &str| Json(json!({ "error": mensaje }));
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
            Self::SinPermiso => (
                StatusCode::FORBIDDEN,
                cuerpo("No tienes permiso para hacer eso."),
            )
                .into_response(),
            Self::EstadoIncorrecto => (
                StatusCode::CONFLICT,
                cuerpo("El documento no está en un estado que permita hacer eso."),
            )
                .into_response(),
            Self::MalEscrita => (
                StatusCode::BAD_REQUEST,
                cuerpo("La petición está mal escrita."),
            )
                .into_response(),
            Self::NoValido(mensaje) => {
                (StatusCode::UNPROCESSABLE_ENTITY, cuerpo(mensaje)).into_response()
            }
            Self::DemasiadoGrande => (
                StatusCode::PAYLOAD_TOO_LARGE,
                cuerpo("El archivo pasa del límite de 10 MB."),
            )
                .into_response(),
            Self::DiscoCaido => (
                StatusCode::SERVICE_UNAVAILABLE,
                cuerpo("No se pudo guardar el archivo."),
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
