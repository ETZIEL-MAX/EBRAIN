//! Respuestas de error de la API.

use std::borrow::Cow;

use axum::Json;
use axum::http::{HeaderName, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::apuntes::ErrorApunte;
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
    /// Lo mismo fuera de los documentos. Lleva la explicación.
    Choca(&'static str),
    /// La persona llegó a su tope de apuntes por día.
    MuchosApuntes,
    /// La petición no se entiende.
    MalEscrita,
    /// Se entiende, pero lo que trae no sirve. Lleva la explicación.
    NoValido(&'static str),
    /// Lleva el máximo, en MB.
    DemasiadoGrande(u16),
    /// Lo mismo, pero de un mensaje de MCP.
    MensajeLargo,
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
            ErrorSubida::Vacio => Self::NoValido("El archivo está vacío."),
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

impl From<ErrorApunte> for ErrorApi {
    fn from(error: ErrorApunte) -> Self {
        match error {
            ErrorApunte::Sesion(error) => error.into(),
            ErrorApunte::Lectura(error) => error.into(),
            ErrorApunte::SinPersona => {
                Self::Choca("Esta IA no está conectada a nombre de una persona.")
            }
            ErrorApunte::Cerrado => Self::Choca("Este contexto está cerrado."),
            ErrorApunte::NoEncontrado => Self::NoEncontrado,
            ErrorApunte::SinPermiso => Self::SinPermiso,
            ErrorApunte::NoValido(mensaje) => Self::NoValido(mensaje),
            ErrorApunte::Retirado => {
                Self::Choca("Ese apunte ya no está activo: restáuralo antes de corregirlo.")
            }
            ErrorApunte::TopeActivos => Self::Choca(
                "El contexto ya tiene 2,000 apuntes activos. Retira los que ya no sirvan.",
            ),
            ErrorApunte::TopeDiario => Self::MuchosApuntes,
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

impl ErrorApi {
    pub fn codigo(&self) -> StatusCode {
        self.partes().0
    }

    pub fn mensaje(&self) -> Cow<'static, str> {
        match self {
            Self::DemasiadoGrande(mb) => format!("El archivo pasa del límite de {mb} MB.").into(),
            _ => self.partes().1.into(),
        }
    }

    fn partes(&self) -> (StatusCode, &'static str) {
        match self {
            Self::NoEncontrado => (StatusCode::NOT_FOUND, "No se encontró."),
            Self::SinSesion => (StatusCode::UNAUTHORIZED, "El token falta o no es válido."),
            Self::SinPermiso => (StatusCode::FORBIDDEN, "No tienes permiso para hacer eso."),
            Self::EstadoIncorrecto => (
                StatusCode::CONFLICT,
                "El documento no está en un estado que permita hacer eso.",
            ),
            Self::Choca(mensaje) => (StatusCode::CONFLICT, *mensaje),
            Self::MuchosApuntes => (
                StatusCode::TOO_MANY_REQUESTS,
                "Ya se agregaron 200 apuntes en las últimas 24 horas. Intenta más tarde.",
            ),
            Self::MalEscrita => (StatusCode::BAD_REQUEST, "La petición está mal escrita."),
            Self::NoValido(mensaje) => (StatusCode::UNPROCESSABLE_ENTITY, *mensaje),
            // `mensaje` le agrega el límite.
            Self::DemasiadoGrande(_) => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "El archivo es demasiado grande.",
            ),
            Self::MensajeLargo => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "El mensaje es demasiado largo.",
            ),
            Self::SinTipoJson => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Falta la cabecera «Content-Type: application/json».",
            ),
            Self::Tardanza => (
                StatusCode::REQUEST_TIMEOUT,
                "La petición tardó demasiado en llegar.",
            ),
            Self::MuchasPeticiones => (
                StatusCode::TOO_MANY_REQUESTS,
                "Tienes demasiadas peticiones a la vez. Intenta de nuevo en un segundo.",
            ),
            Self::MuchasSubidas => (
                StatusCode::TOO_MANY_REQUESTS,
                "Hay demasiadas subidas a la vez. Intenta de nuevo en unos segundos.",
            ),
            Self::SubidaEnEspera => (
                StatusCode::TOO_MANY_REQUESTS,
                "Otra subida está tardando más de lo normal y la tuya no se guardó. Intenta de \
                     nuevo en unos segundos.",
            ),
            Self::MuchasBusquedas => (
                StatusCode::TOO_MANY_REQUESTS,
                "Hay demasiadas búsquedas a la vez. Intenta de nuevo en un segundo.",
            ),
            Self::MuchasLecturas => (
                StatusCode::TOO_MANY_REQUESTS,
                "Hay demasiadas consultas a la vez. Intenta de nuevo en un segundo.",
            ),
            Self::BusquedaLenta => (
                StatusCode::SERVICE_UNAVAILABLE,
                "La búsqueda tardó demasiado. Usa palabras más específicas.",
            ),
            Self::GrafoLento => (
                StatusCode::SERVICE_UNAVAILABLE,
                "La consulta tardó demasiado. Intenta de nuevo.",
            ),
            Self::DiscoCaido => (
                StatusCode::SERVICE_UNAVAILABLE,
                "No se pudo guardar el archivo.",
            ),
            Self::BaseCaida => (
                StatusCode::SERVICE_UNAVAILABLE,
                "La base de datos no responde.",
            ),
        }
    }

    fn cabecera(&self) -> Option<(HeaderName, &'static str)> {
        match self {
            Self::SinSesion => Some((header::WWW_AUTHENTICATE, "Bearer")),
            Self::MuchasPeticiones | Self::MuchasBusquedas | Self::MuchasLecturas => {
                Some((header::RETRY_AFTER, "1"))
            }
            Self::MuchasSubidas | Self::SubidaEnEspera => Some((header::RETRY_AFTER, "5")),
            _ => None,
        }
    }
}

impl IntoResponse for ErrorApi {
    fn into_response(self) -> Response {
        let cuerpo = Json(json!({ "error": self.mensaje() }));
        let cabecera = self.cabecera().map(|cabecera| [cabecera]);
        (self.codigo(), cabecera, cuerpo).into_response()
    }
}
