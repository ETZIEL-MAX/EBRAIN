//! Conexiones con las que trabaja el servidor.

use std::ops::{Deref, DerefMut};
use std::time::Duration;

use anyhow::Context;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::config::{Config, Usuario};
use crate::sesion::{ErrorSesion, Sesion};
use crate::turnos::TurnoDeLectura;

/// Lo que puede durar una consulta de lectura. La corta PostgreSQL: así queda libre la conexión
/// aunque quien preguntó ya se haya ido.
const LECTURA_MAXIMA: &str = "3s";

/// Lo que puede durar cada escritura del registro, aunque la tabla esté ocupada.
const REGISTRO_MAXIMO: &str = "3s";

/// Una reserva por usuario limitado. Aquí nunca entran el administrador ni el gestor.
#[derive(Clone)]
pub struct Bases {
    /// Directo, solo para validar tokens y revisar la salud. Lo demás, con `leer_sesion`.
    pub lector: PgPool,
    pub app: PgPool,
    pub auditor: PgPool,
    /// Para leer los archivos que llegan.
    pub obrero: PgPool,
}

impl Bases {
    pub async fn conectar(config: &Config) -> anyhow::Result<Self> {
        let (lector, app, auditor, obrero) = tokio::try_join!(
            reserva(config, Usuario::Lector),
            reserva(config, Usuario::App),
            reserva(config, Usuario::Auditor),
            reserva(config, Usuario::Obrero),
        )?;
        Ok(Self {
            lector,
            app,
            auditor,
            obrero,
        })
    }

    /// Para leer en nombre de una sesión. Comprueba otra vez el token: pudo revocarse
    /// mientras llegaba el cuerpo de la petición. Es la única forma de leer para alguien, y
    /// pide un turno: así ninguna lectura se salta el límite.
    pub async fn leer_sesion(
        &self,
        turno: TurnoDeLectura,
        sesion: &Sesion,
    ) -> Result<EnLectura, ErrorSesion> {
        let mut tx = EnLectura {
            tx: Some(self.leer_como(sesion.sujeto).await?),
            turno: Some(turno),
        };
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
        let mut tx = self.apuntar_sesion(sesion).await?;
        let puede_subir: bool = sqlx::query_scalar("SELECT token_puede_subir($1, $2)")
            .bind(sesion.token)
            .bind(sesion.sujeto)
            .fetch_one(&mut *tx)
            .await?;
        if !puede_subir {
            return Err(ErrorSesion::SinPermiso);
        }
        Ok(tx)
    }

    /// Para agregar al contexto de una persona. Basta el token vigente: solo la usa
    /// `apuntes.rs`, y lo demás pasa por `escribir_sesion`.
    pub(crate) async fn apuntar_sesion(
        &self,
        sesion: &Sesion,
    ) -> Result<Transaction<'static, Postgres>, ErrorSesion> {
        let mut tx = self.escribir_como(sesion.sujeto).await?;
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

    /// Transacción que solo puede leer, y solo lo que ese sujeto puede ver. No comprueba
    /// el token ni pide turno: fuera de aquí y de las pruebas se usa `leer_sesion`.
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

/// Una transacción de lectura con su turno, que no queda libre hasta que la base termina,
/// aunque quien preguntó ya se haya ido.
pub struct EnLectura {
    /// Solo falta mientras se cierra.
    tx: Option<Transaction<'static, Postgres>>,
    turno: Option<TurnoDeLectura>,
}

impl EnLectura {
    /// Devuelve primero la conexión y después el turno.
    pub async fn terminar(mut self) -> sqlx::Result<()> {
        match self.tx.take() {
            Some(tx) => tx.rollback().await,
            None => Ok(()),
        }
    }
}

impl Drop for EnLectura {
    fn drop(&mut self) {
        // Cerrar espera a la consulta en curso. Sin runtime el programa ya está terminando.
        if let (Some(tx), Ok(runtime)) = (self.tx.take(), Handle::try_current()) {
            let turno = self.turno.take();
            runtime.spawn(async move {
                // Si falla, sqlx descarta la conexión.
                let _ = tx.rollback().await;
                drop(turno);
            });
        }
    }
}

impl Deref for EnLectura {
    type Target = PgConnection;

    fn deref(&self) -> &PgConnection {
        self.tx.as_ref().expect("solo falta al cerrar")
    }
}

impl DerefMut for EnLectura {
    fn deref_mut(&mut self) -> &mut PgConnection {
        self.tx.as_mut().expect("solo falta al cerrar")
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
    let mut opciones = config.conexion(usuario)?;
    if let Usuario::Auditor = usuario {
        opciones = opciones.options([("statement_timeout", REGISTRO_MAXIMO)]);
    }
    PgPoolOptions::new()
        .max_connections(conexiones)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(opciones)
        .await
        .with_context(|| format!("no se pudo entrar a la base como {}", usuario.nombre()))
}
