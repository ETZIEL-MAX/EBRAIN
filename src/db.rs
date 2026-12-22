//! Conexiones con las que trabaja el servidor.

use std::time::Duration;

use anyhow::Context;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::config::{Config, Usuario};
use crate::sesion::{ErrorSesion, Sesion};

/// Lo que puede durar una consulta de lectura. La corta PostgreSQL: así queda libre la conexión
/// aunque quien preguntó ya se haya ido.
const LECTURA_MAXIMA: &str = "3s";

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

    /// Para leer en nombre de una sesión. Comprueba otra vez el token: pudo revocarse
    /// mientras llegaba el cuerpo de la petición.
    pub async fn leer_sesion(
        &self,
        sesion: &Sesion,
    ) -> Result<Transaction<'static, Postgres>, ErrorSesion> {
        let mut tx = self.leer_como(sesion.sujeto).await?;
        let vigente: bool = sqlx::query_scalar("SELECT token_vigente($1, $2)")
            .bind(sesion.token)
            .bind(sesion.sujeto)
            .fetch_one(&mut *tx)
            .await?;
        if !vigente {
            return Err(ErrorSesion::Invalido);
        }
        Ok(tx)
    }

    /// Para cambiar algo en nombre de una sesión. Además del token vigente, exige que
    /// siga permitiendo subir.
    pub async fn escribir_sesion(
        &self,
        sesion: &Sesion,
    ) -> Result<Transaction<'static, Postgres>, ErrorSesion> {
        let mut tx = self.escribir_como(sesion.sujeto).await?;
        let (vigente, puede_subir): (bool, bool) =
            sqlx::query_as("SELECT token_vigente($1, $2), token_puede_subir($1, $2)")
                .bind(sesion.token)
                .bind(sesion.sujeto)
                .fetch_one(&mut *tx)
                .await?;
        if !vigente {
            return Err(ErrorSesion::Invalido);
        }
        if !puede_subir {
            return Err(ErrorSesion::SinPermiso);
        }
        Ok(tx)
    }

    /// Transacción que solo puede leer, y solo lo que ese sujeto puede ver. No comprueba
    /// el token: fuera de aquí y de las pruebas se usa `leer_sesion`.
    pub async fn leer_como(&self, sujeto: Uuid) -> sqlx::Result<Transaction<'static, Postgres>> {
        let mut tx = self.lector.begin_with("BEGIN READ ONLY").await?;
        fijar_sujeto(&mut tx, sujeto).await?;
        sqlx::query("SELECT set_config('statement_timeout', $1, true)")
            .bind(LECTURA_MAXIMA)
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    /// Transacción para agregar en nombre de ese sujeto. No comprueba el token: fuera de
    /// aquí y de las pruebas se usa `escribir_sesion`.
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
    let conexiones = match usuario {
        Usuario::Lector => config.conexiones_de_lectura,
        _ => config.conexiones_por_reserva,
    };
    PgPoolOptions::new()
        .max_connections(conexiones)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(config.conexion(usuario)?)
        .await
        .with_context(|| format!("no se pudo entrar a la base como {}", usuario.nombre()))
}
