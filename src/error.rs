//! Respuestas de error de la API.

use axum::Json;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::busqueda::ErrorBusqueda;
use crate::documentos::{ErrorAccion, ErrorSubida};
use crate::grafo::ErrorGrafo;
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
    SinTipoJson,
    /// El cuerpo no terminó de llegar a tiempo.
    Tardanza,
    /// Ese sujeto ya tiene tantas peticiones como se le pueden atender.
    MuchasPeticiones,
    /// Ya hay tantas subidas como se pueden atender.
    MuchasSubidas,
    /// Se esperó a otra subida y no terminó a tiempo.
    SubidaEnEspera,
    /// Ese token, o todos juntos, ya tienen tantas búsquedas como se pueden atender.
    MuchasBusquedas,
    /// Lo mismo con las demás lecturas.
    MuchasLecturas,
    /// La base no terminó de buscar a tiempo.
    BusquedaLenta,
    /// La base no terminó de leer un nodo a tiempo.
    GrafoLento,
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
            ErrorSesion::SinPermiso => Self::SinPermiso,
            ErrorSesion::Base(causa) => Self::base_caida("La validación de un token", &causa),
        }
    }
}

impl From<ErrorSubida> for ErrorApi {
    fn from(error: ErrorSubida) -> Self {
        match error {
            ErrorSubida::Sesion(error) => error.into(),
            ErrorSubida::Titulo => Self::NoValido(
                "El título no puede estar vacío, pasar de 200 caracteres ni tener saltos de línea o \
                 caracteres invisibles.",
            ),
            ErrorSubida::NoEsTexto => {
                Self::NoValido("Por ahora aquí solo se aceptan notas de texto.")
            }
            ErrorSubida::Vacio => Self::NoValido("El archivo está vacío."),
            ErrorSubida::DemasiadoGrande => Self::DemasiadoGrande,
            ErrorSubida::GrafoOcupado => Self::SubidaEnEspera,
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
            ErrorAccion::Sesion(error) => error.into(),
            ErrorAccion::NoEncontrado => Self::NoEncontrado,
            ErrorAccion::SinPermiso => Self::SinPermiso,
            ErrorAccion::EstadoIncorrecto => Self::EstadoIncorrecto,
            ErrorAccion::DemasiadasAreas => Self::NoValido("Elige como máximo 100 áreas."),
            ErrorAccion::SinAreas => Self::NoValido("Elige al menos un área."),
            ErrorAccion::AreaInexistente => Self::NoValido("Esa área no existe."),
            ErrorAccion::Base(causa) => Self::base_caida("Un cambio de documento", &causa),
        }
    }
}

impl From<ErrorBusqueda> for ErrorApi {
    fn from(error: ErrorBusqueda) -> Self {
        match error {
            ErrorBusqueda::Sesion(error) => error.into(),
            ErrorBusqueda::ConsultaLarga => Self::NoValido("Escribe como máximo 500 caracteres."),
            ErrorBusqueda::MuchasPalabras => Self::NoValido(
                "Busca como máximo 16 palabras distintas, sin contar las comunes como «de» o «la».",
            ),
            ErrorBusqueda::MuchasAlternativas => {
                Self::NoValido("Busca como máximo 8 alternativas distintas separadas con «OR».")
            }
            ErrorBusqueda::MuchasBusquedas => Self::MuchasBusquedas,
            ErrorBusqueda::MuchasLecturas => Self::MuchasLecturas,
            ErrorBusqueda::Tardanza => Self::BusquedaLenta,
            ErrorBusqueda::Base(causa) => Self::base_caida("Una búsqueda", &causa),
        }
    }
}

impl From<ErrorGrafo> for ErrorApi {
    fn from(error: ErrorGrafo) -> Self {
        match error {
            ErrorGrafo::Sesion(error) => error.into(),
            ErrorGrafo::MuchasLecturas => Self::MuchasLecturas,
            ErrorGrafo::Tardanza => Self::GrafoLento,
            ErrorGrafo::Base(causa) => Self::base_caida("La lectura de un nodo", &causa),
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
            Self::SinTipoJson => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                cuerpo("Falta la cabecera «Content-Type: application/json»."),
            )
                .into_response(),
            Self::Tardanza => (
                StatusCode::REQUEST_TIMEOUT,
                cuerpo("La petición tardó demasiado en llegar."),
            )
                .into_response(),
            Self::MuchasPeticiones => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "1")],
                cuerpo("Tienes demasiadas peticiones a la vez. Intenta de nuevo en un segundo."),
            )
                .into_response(),
            Self::MuchasSubidas => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "5")],
                cuerpo("Hay demasiadas subidas a la vez. Intenta de nuevo en unos segundos."),
            )
                .into_response(),
            Self::SubidaEnEspera => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "5")],
                cuerpo(
                    "Otra subida está tardando más de lo normal y la tuya no se guardó. Intenta de \
                     nuevo en unos segundos.",
                ),
            )
                .into_response(),
            Self::MuchasBusquedas => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "1")],
                cuerpo("Hay demasiadas búsquedas a la vez. Intenta de nuevo en un segundo."),
            )
                .into_response(),
            Self::MuchasLecturas => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "1")],
                cuerpo("Hay demasiadas consultas a la vez. Intenta de nuevo en un segundo."),
            )
                .into_response(),
            Self::BusquedaLenta => (
                StatusCode::SERVICE_UNAVAILABLE,
                cuerpo("La búsqueda tardó demasiado. Usa palabras más específicas."),
            )
                .into_response(),
            Self::GrafoLento => (
                StatusCode::SERVICE_UNAVAILABLE,
                cuerpo("La consulta tardó demasiado. Intenta de nuevo."),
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
