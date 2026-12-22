//! Lo que comparten todas las peticiones.

use std::time::Duration;

use anyhow::{Context, ensure};
use axum::extract::FromRef;

use crate::config::Config;
use crate::db::Bases;
use crate::originales::Originales;
use crate::turnos::Turnos;

#[derive(Clone)]
pub struct Contexto {
    pub bases: Bases,
    pub originales: Originales,
    /// Uno por sujeto y dos en total: cada subida ocupa además memoria y disco.
    pub subidas: Turnos,
    /// Tres en total: de las conexiones de lectura siempre quedan para validar tokens.
    pub busquedas: Turnos,
    pub zona_horaria: String,
    pub espera_cuerpo: Duration,
    pub paso: Duration,
}

impl Contexto {
    /// Con lo que diga la configuración, sin comprobarlo.
    pub fn nuevo(bases: Bases, config: &Config) -> Self {
        Self {
            bases,
            originales: Originales::en(&config.datos),
            subidas: Turnos::nuevos(2, 1),
            busquedas: Turnos::nuevos(3, 2),
            zona_horaria: config.zona_horaria.clone(),
            espera_cuerpo: config.espera_cuerpo,
            paso: config.paso,
        }
    }

    /// Para arrancar el servidor. Mejor saber ahora que algo falta que al subir el primer
    /// archivo.
    pub async fn conectar(config: &Config) -> anyhow::Result<Self> {
        let mut config = config.clone();
        let no_se_pudo = || format!("no se pudo usar la carpeta {}", config.datos.display());
        let datos = std::path::absolute(&config.datos).with_context(no_se_pudo)?;
        Originales::en(&datos).preparar().with_context(no_se_pudo)?;
        config.datos = datos;

        let contexto = Self::nuevo(Bases::conectar(&config).await?, &config);
        let existe: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_timezone_names WHERE lower(name) = lower($1))",
        )
        .bind(&config.zona_horaria)
        .fetch_one(&contexto.bases.lector)
        .await?;
        ensure!(
            existe,
            "la variable CEREBRO_ZONA_HORARIA tiene un valor no válido: «{}». \
             Usa uno como America/Mexico_City",
            config.zona_horaria
        );
        Ok(contexto)
    }
}

/// Lo pide el extractor de `Sesion`.
impl FromRef<Contexto> for Bases {
    fn from_ref(contexto: &Contexto) -> Self {
        contexto.bases.clone()
    }
}
