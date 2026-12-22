//! Conexiones con las que trabaja el servidor.

use std::time::Duration;

use anyhow::Context;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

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

    /// Transacción que solo puede leer, y solo lo que ese sujeto puede ver.
    pub async fn leer_como(&self, sujeto: Uuid) -> sqlx::Result<Transaction<'static, Postgres>> {
        let mut tx = self.lector.begin_with("BEGIN READ ONLY").await?;
        fijar_sujeto(&mut tx, sujeto).await?;
        Ok(tx)
    }

    /// Transacción para agregar en nombre de ese sujeto.
    pub async fn escribir_como(
        &self,
        sujeto: Uuid,
    ) -> sqlx::Result<Transaction<'static, Postgres>> {
        let mut tx = self.app.begin().await?;
        fijar_sujeto(&mut tx, sujeto).await?;
        Ok(tx)
    }
}

/// Dura lo que la transacción: la conexión vuelve a la reserva sin sujeto.
async fn fijar_sujeto(tx: &mut Transaction<'_, Postgres>, sujeto: Uuid) -> sqlx::Result<()> {
    sqlx::query("SELECT set_config('cerebro.sujeto', $1, true)")
        .bind(sujeto.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn reserva(config: &Config, usuario: Usuario) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(config.conexiones_por_reserva)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(config.conexion(usuario)?)
        .await
        .with_context(|| format!("no se pudo entrar a la base como {}", usuario.nombre()))
}
