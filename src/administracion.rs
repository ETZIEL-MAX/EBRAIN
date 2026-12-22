//! Alta de sujetos, áreas y tokens. Solo la usan los comandos, nunca el servidor.

use anyhow::{Context, anyhow, bail, ensure};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::{Config, Usuario};
use crate::db;
use crate::sesion::huella;

const DIAS_MAXIMOS: u32 = 3650;

pub struct NuevaArea<'a> {
    pub nombre: &'a str,
    pub restringida: bool,
    pub solo_ia_local: bool,
}

#[derive(Clone, Copy)]
pub enum NuevoSujeto {
    Persona,
    /// `local` lo declara quien administra; el cerebro no puede comprobarlo.
    Ia {
        local: bool,
    },
}

#[derive(Clone, Copy)]
pub enum Rol {
    Responsable,
    Lector,
}

#[derive(Clone, Copy)]
pub enum Lista {
    Areas,
    Sujetos,
    Tokens,
}

pub struct TokenNuevo {
    /// Sirve para revocarlo; no da acceso.
    pub id: Uuid,
    /// Es la única vez que se conoce: la base solo guarda su huella.
    pub texto: String,
}

/// Entra como `cerebro_gestor`, que no puede leer el contenido.
pub struct Administracion {
    gestor: PgPool,
}

impl Administracion {
    pub async fn conectar(config: &Config) -> anyhow::Result<Self> {
        let gestor = db::reserva(config, Usuario::Gestor).await?;
        Ok(Self { gestor })
    }

    /// Crea al primer dueño.
    pub async fn iniciar(&self, nombre: &str) -> anyhow::Result<Uuid> {
        let nombre = limpiar_nombre(nombre)?;
        let mut tx = self.gestor.begin().await?;
        // Sin esto, dos ejecuciones simultáneas verían que no hay dueño.
        sqlx::query("LOCK TABLE sujetos IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await?;
        let hay_dueno: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT FROM sujetos WHERE es_dueno)")
                .fetch_one(&mut *tx)
                .await?;
        ensure!(!hay_dueno, "el cerebro ya tiene dueño");
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO sujetos (id, tipo, nombre, es_dueno, externo)
             VALUES ($1, 'persona', $2, true, false)",
        )
        .bind(id)
        .bind(nombre)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn crear_sujeto(&self, nombre: &str, nuevo: NuevoSujeto) -> anyhow::Result<Uuid> {
        let nombre = limpiar_nombre(nombre)?;
        let (tipo, externo) = match nuevo {
            NuevoSujeto::Persona => ("persona", false),
            NuevoSujeto::Ia { local } => ("ia", !local),
        };
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO sujetos (id, tipo, nombre, externo) VALUES ($1, $2, $3, $4)")
            .bind(id)
            .bind(tipo)
            .bind(nombre)
            .bind(externo)
            .execute(&self.gestor)
            .await?;
        Ok(id)
    }

    pub async fn crear_area(&self, nueva: NuevaArea<'_>) -> anyhow::Result<Uuid> {
        let nombre = limpiar_nombre(nueva.nombre)?;
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO areas (id, nombre, restringida, solo_ia_local) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(nombre)
        .bind(nueva.restringida)
        .bind(nueva.solo_ia_local)
        .execute(&self.gestor)
        .await
        .map_err(explicar)?;
        Ok(id)
    }

    /// Si ya tenía el área, cambia su rol.
    pub async fn asignar_area(&self, sujeto: Uuid, area: Uuid, rol: Rol) -> anyhow::Result<()> {
        let rol = match rol {
            Rol::Responsable => "responsable",
            Rol::Lector => "lector",
        };
        sqlx::query(
            "INSERT INTO sujeto_areas (sujeto_id, area_id, rol) VALUES ($1, $2, $3)
             ON CONFLICT (sujeto_id, area_id) DO UPDATE SET rol = excluded.rol",
        )
        .bind(sujeto)
        .bind(area)
        .bind(rol)
        .execute(&self.gestor)
        .await
        .map_err(explicar)?;
        Ok(())
    }

    pub async fn quitar_area(&self, sujeto: Uuid, area: Uuid) -> anyhow::Result<()> {
        let cambio = sqlx::query("DELETE FROM sujeto_areas WHERE sujeto_id = $1 AND area_id = $2")
            .bind(sujeto)
            .bind(area)
            .execute(&self.gestor)
            .await?;
        ensure!(cambio.rows_affected() == 1, "ese sujeto no tiene esa área");
        Ok(())
    }

    pub async fn crear_token(
        &self,
        sujeto: Uuid,
        dias: u32,
        puede_subir: bool,
    ) -> anyhow::Result<TokenNuevo> {
        if !(1..=DIAS_MAXIMOS).contains(&dias) {
            bail!("los días de vigencia deben estar entre 1 y {DIAS_MAXIMOS}");
        }
        let mut azar = [0; 32];
        getrandom::fill(&mut azar).context("el sistema no dio números al azar")?;
        let id = Uuid::new_v4();
        let texto = format!("crb_{}", BASE64_URL_SAFE_NO_PAD.encode(azar));
        sqlx::query(
            "INSERT INTO tokens (id, sujeto_id, hash, vence, puede_subir)
             VALUES ($1, $2, $3, now() + make_interval(days => $4), $5)",
        )
        .bind(id)
        .bind(sujeto)
        .bind(huella(&texto))
        .bind(i32::try_from(dias)?)
        .bind(puede_subir)
        .execute(&self.gestor)
        .await
        .map_err(explicar)?;
        Ok(TokenNuevo { id, texto })
    }

    /// `token` es el identificador que muestra la lista, no el token.
    pub async fn revocar(&self, token: Uuid) -> anyhow::Result<()> {
        let cambio = sqlx::query("UPDATE tokens SET revocado = true WHERE id = $1")
            .bind(token)
            .execute(&self.gestor)
            .await?;
        ensure!(cambio.rows_affected() == 1, "no existe ese token");
        Ok(())
    }

    /// Un renglón por elemento, con las columnas separadas por tabuladores.
    pub async fn listar(&self, lista: Lista) -> anyhow::Result<Vec<String>> {
        let consulta = match lista {
            Lista::Areas => {
                "SELECT concat_ws(E'\\t', id, nombre,
                            CASE WHEN restringida THEN 'restringida' END,
                            CASE WHEN solo_ia_local THEN 'solo IA local' END)
                 FROM areas ORDER BY nombre"
            }
            Lista::Sujetos => {
                "SELECT concat_ws(E'\\t', s.id, s.nombre,
                            CASE WHEN s.es_dueno THEN 'dueño'
                                 WHEN s.tipo = 'persona' THEN 'persona'
                                 WHEN s.externo THEN 'IA externa'
                                 ELSE 'IA local' END,
                            string_agg(format('%s (%s)', a.nombre, sa.rol), ', ' ORDER BY a.nombre))
                 FROM sujetos s
                 LEFT JOIN sujeto_areas sa ON sa.sujeto_id = s.id
                 LEFT JOIN areas a ON a.id = sa.area_id
                 GROUP BY s.id ORDER BY s.nombre, s.id"
            }
            Lista::Tokens => {
                "SELECT concat_ws(E'\\t', t.id, s.id, s.nombre,
                            CASE WHEN t.revocado THEN 'revocado'
                                 WHEN t.vence <= now() THEN 'vencido'
                                 ELSE 'vence el ' || to_char(t.vence, 'YYYY-MM-DD') END,
                            CASE WHEN t.puede_subir THEN 'puede subir' END)
                 FROM tokens t JOIN sujetos s ON s.id = t.sujeto_id
                 ORDER BY s.nombre, t.vence, t.id"
            }
        };
        Ok(sqlx::query_scalar(consulta).fetch_all(&self.gestor).await?)
    }
}

/// Un nombre como «--local» casi siempre es una opción mal colocada, y dos nombres que
/// se ven iguales harían dar permisos a quien no es.
fn limpiar_nombre(nombre: &str) -> anyhow::Result<&str> {
    let nombre = nombre.trim();
    ensure!(
        !nombre.is_empty()
            && !nombre.starts_with('-')
            && !nombre.contains(|c: char| c.is_control() || es_invisible(c)),
        "el nombre no puede estar vacío, empezar con «-» ni tener caracteres invisibles"
    );
    Ok(nombre)
}

/// Lo que no se ve o cambia el orden en que se lee lo demás. Son los caracteres que
/// Unicode llama «default ignorable», más los separadores de línea y las notas al margen.
fn es_invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{2800}'
        | '\u{3164}'
        | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}'
        | '\u{ffa0}'
        | '\u{fff0}'..='\u{fffb}'
        | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..='\u{e0fff}')
}

/// Traduce las restricciones de la base que puede romper quien administra.
fn explicar(error: sqlx::Error) -> anyhow::Error {
    let restriccion = error.as_database_error().and_then(|e| e.constraint());
    match restriccion {
        Some("areas_nombre_key") => anyhow!("ya existe un área con ese nombre"),
        Some("sujeto_areas_sujeto_id_fkey" | "tokens_sujeto_id_fkey") => {
            anyhow!("no existe ese sujeto")
        }
        Some("sujeto_areas_area_id_fkey") => anyhow!("no existe esa área"),
        _ => error.into(),
    }
}
