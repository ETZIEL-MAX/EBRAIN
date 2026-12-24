//! Quién pregunta. Cada petición trae su token y se valida de nuevo, sin caché:
//! así un token revocado deja de servir desde la siguiente llamada.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::Bases;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoSujeto {
    Persona,
    Ia,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sesion {
    pub sujeto: Uuid,
    /// Identificador del token, no el token.
    pub token: Uuid,
    pub tipo: TipoSujeto,
    /// Permite subir y también confirmar, cambiar áreas, borrar y restaurar.
    pub puede_subir: bool,
}

#[derive(Debug)]
pub enum ErrorSesion {
    /// Falta, está mal escrito, no existe, venció o fue revocado: no se dice cuál.
    Invalido,
    /// Vigente, pero de solo lectura.
    SinPermiso,
    Base(sqlx::Error),
}

impl From<sqlx::Error> for ErrorSesion {
    fn from(error: sqlx::Error) -> Self {
        Self::Base(error)
    }
}

pub async fn validar(bases: &Bases, token: &str) -> Result<Sesion, ErrorSesion> {
    if !tiene_forma_de_token(token) {
        return Err(ErrorSesion::Invalido);
    }
    let fila: Option<(Uuid, Uuid, String, bool)> =
        sqlx::query_as("SELECT sujeto, token, tipo, puede_subir FROM sesion_de_token($1)")
            .bind(huella(token))
            .fetch_optional(&bases.lector)
            .await?;
    let (sujeto, token, tipo, puede_subir) = fila.ok_or(ErrorSesion::Invalido)?;
    let tipo = match tipo.as_str() {
        "persona" => TipoSujeto::Persona,
        "ia" => TipoSujeto::Ia,
        otro => {
            let causa = format!("tipo de sujeto desconocido: {otro}");
            return Err(ErrorSesion::Base(sqlx::Error::Decode(causa.into())));
        }
    };
    Ok(Sesion {
        sujeto,
        token,
        tipo,
        puede_subir,
    })
}

/// `crb_` y 32 bytes en base64url, sin relleno.
fn tiene_forma_de_token(texto: &str) -> bool {
    texto.strip_prefix("crb_").is_some_and(|azar| {
        azar.len() == 43
            && azar
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    })
}

/// Lo único del token que llega a la base. Basta SHA-256 porque el token es azar puro:
/// no hay palabras comunes que probar.
pub(crate) fn huella(token: &str) -> Vec<u8> {
    Sha256::digest(token).to_vec()
}
