//! Prepara PostgreSQL: usuarios, extensiones y tablas.
//!
//! Es lo único que entra como administrador. El servidor no pasa por aquí.

use anyhow::Context;
use sqlx::migrate::Migrator;
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgConnection};

use crate::config::{Config, Usuario};

static MIGRACIONES: Migrator = sqlx::migrate!();

/// Identifican los turnos. Los valores son arbitrarios, pero no deben cambiar.
const TURNO_ROLES: i64 = 0x0000_CE4E_B400_0001;
const TURNO_MIGRAR: i64 = 0x0000_CE4E_B400_0002;

const SIN_PRIVILEGIOS: &str = "NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION";

/// Crea o actualiza los usuarios de base, que son comunes a todo el servidor.
pub async fn roles(config: &Config) -> anyhow::Result<()> {
    let opciones = config
        .conexion(Usuario::Admin)?
        // Los candados son por base: solo hay un turno si todos entran a la misma.
        .database("postgres")
        // Las órdenes llevan claves; no deben quedar en ningún registro.
        .options([
            ("log_statement", "none"),
            ("log_min_duration_statement", "-1"),
            ("log_min_error_statement", "panic"),
        ])
        .disable_statement_logging();
    let mut admin = PgConnection::connect_with(&opciones)
        .await
        .context("no se pudo entrar a PostgreSQL como administrador")?;

    esperar_turno(&mut admin, TURNO_ROLES).await?;

    ajustar_rol(&mut admin, "cerebro_propietario", "NOLOGIN PASSWORD NULL").await?;
    for usuario in [
        Usuario::Lector,
        Usuario::App,
        Usuario::Auditor,
        Usuario::Gestor,
        Usuario::Obrero,
    ] {
        let clave: String = sqlx::query_scalar("SELECT quote_literal($1)")
            .bind(config.clave(usuario)?)
            .fetch_one(&mut admin)
            .await?;
        let acceso = format!("LOGIN PASSWORD {clave}");
        ajustar_rol(&mut admin, usuario.nombre(), &acceso).await?;
    }
    admin.close().await?;
    Ok(())
}

/// El turno termina al cerrarse la conexión, también si algo falla.
async fn esperar_turno(admin: &mut PgConnection, turno: i64) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(turno)
        .execute(admin)
        .await?;
    Ok(())
}

async fn ajustar_rol(admin: &mut PgConnection, nombre: &str, acceso: &str) -> anyhow::Result<()> {
    let existe: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_roles WHERE rolname = $1)")
            .bind(nombre)
            .fetch_one(&mut *admin)
            .await?;
    let accion = if existe { "ALTER" } else { "CREATE" };
    let orden = format!("{accion} ROLE {nombre} WITH {SIN_PRIVILEGIOS} {acceso}");
    sqlx::raw_sql(AssertSqlSafe(orden))
        .execute(admin)
        .await
        .with_context(|| format!("no se pudo ajustar el usuario {nombre}"))?;
    Ok(())
}

/// Deja la base lista: extensiones, dueño y tablas. Requiere `roles`.
pub async fn migrar(config: &Config) -> anyhow::Result<()> {
    let mut admin = PgConnection::connect_with(&config.conexion(Usuario::Admin)?)
        .await
        .with_context(|| format!("no se pudo entrar a la base {}", config.base))?;
    esperar_turno(&mut admin, TURNO_MIGRAR).await?;

    sqlx::raw_sql(
        "CREATE EXTENSION IF NOT EXISTS vector SCHEMA public;
         CREATE EXTENSION IF NOT EXISTS unaccent SCHEMA public;
         DO $$ BEGIN
             EXECUTE format('ALTER DATABASE %I OWNER TO cerebro_propietario', current_database());
             EXECUTE format('REVOKE CREATE, TEMPORARY ON DATABASE %I FROM PUBLIC', current_database());
         END $$;
         REVOKE CREATE ON SCHEMA public FROM PUBLIC;
         -- Los objetos grandes se guardan fuera de las tablas y PostgreSQL deja a todos crearlos.
         REVOKE EXECUTE ON FUNCTION lo_creat(integer), lo_create(oid), lo_from_bytea(oid, bytea)
             FROM PUBLIC;
         SET ROLE cerebro_propietario;",
    )
    .execute(&mut admin)
    .await
    .context("no se pudo preparar la base")?;

    MIGRACIONES
        .run(&mut admin)
        .await
        .context("no se pudieron crear las tablas")?;
    admin.close().await?;
    Ok(())
}
