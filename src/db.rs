//! Conexiones con las que trabaja el servidor.

use std::time::Duration;

use anyhow::Context;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use crate::config::{Config, Usuario};

/// Una reserva por usuario limitado. Aquí nunca entran el administrador ni el gestor.
#[derive(Clone)]
pub struct Bases {
    pub lector: PgPool,
    pub app: PgPool,
    pub auditor: PgPool,
}

impl Bases {
    pub async fn conectar(config: &Config) -> anyhow::Result<Self> {
        let (lector, app, auditor) = tokio::try_join!(
            reserva(config, Usuario::Lector),
            reserva(config, Usuario::App),
            reserva(config, Usuario::Auditor),
        )?;
        Ok(Self {
            lector,
            app,
            auditor,
        })
    }
}

async fn reserva(config: &Config, usuario: Usuario) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(config.conexiones_por_reserva)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(config.conexion(usuario)?)
        .await
        .with_context(|| format!("no se pudo entrar a la base como {}", usuario.nombre()))
}
