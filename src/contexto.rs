//! Lo que comparten todas las peticiones.

use anyhow::Context;
use axum::extract::FromRef;

use crate::config::Config;
use crate::db::Bases;
use crate::originales::Originales;

#[derive(Clone)]
pub struct Contexto {
    pub bases: Bases,
    pub originales: Originales,
}

impl Contexto {
    pub async fn conectar(config: &Config) -> anyhow::Result<Self> {
        // Mejor saberlo al arrancar que al subir el primer archivo.
        std::fs::create_dir_all(&config.datos)
            .with_context(|| format!("no se pudo usar la carpeta {}", config.datos.display()))?;
        Ok(Self {
            originales: Originales::en(&config.datos),
            bases: Bases::conectar(config).await?,
        })
    }
}

/// Lo pide el extractor de `Sesion`.
impl FromRef<Contexto> for Bases {
    fn from_ref(contexto: &Contexto) -> Self {
        contexto.bases.clone()
    }
}
