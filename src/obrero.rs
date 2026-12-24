//! Lee los archivos que esperan en la cola, uno a la vez, y guarda lo que dicen.
//!
//! Trabaja con un usuario de base que solo puede tomar el siguiente y decir cómo terminó. No sabe
//! de quién es cada archivo, ni quién lo puede ver.

use std::io::ErrorKind;
use std::time::Duration;

use anyhow::Context;
use serde_json::json;
use sqlx::{Connection, PgPool};
use tokio::sync::OnceCell;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

use crate::auditoria::Renglon;
use crate::contexto::Contexto;
use crate::documentos::{conectar, tiempo_en_el_grafo};
use crate::fragmentar::fragmentar_partes;
use crate::grafo::extraer_todo;
use crate::lector::{Falla, Lector, Leido, NoSeLeyo};
use crate::paso::hasta_el_paso;

/// Lo que puede tardar en leerse un archivo.
pub const LIMITE: Duration = Duration::from_mins(2);
/// Cada cuánto se revisa la cola aunque nadie avise, y lo que se espera después de un problema.
const ESPERA: Duration = Duration::from_secs(30);
/// Si el lector se cae o tarda de más, se intenta otra vez.
const INTENTOS: i32 = 2;
/// El turno de obrero, para que no trabajen dos cerebros en la misma cola.
pub const CANDADO: i64 = 0xCE4E_B400_0004;

pub struct Obrero {
    contexto: Contexto,
    lector: Lector,
    version: OnceCell<i32>,
}

#[derive(sqlx::FromRow)]
struct Tomado {
    version: Uuid,
    documento: Uuid,
    ruta: String,
    extension: Option<String>,
    intentos: i32,
}

impl Obrero {
    pub fn nuevo(contexto: Contexto, lector: Lector) -> Self {
        Self {
            contexto,
            lector,
            version: OnceCell::new(),
        }
    }

    /// Un problema no lo detiene: lo dice en el registro del servidor y vuelve a intentar.
    pub async fn siempre(self) {
        let mut anterior = String::new();
        loop {
            let inicio = Instant::now();
            if let Err(error) = self.trabajar().await {
                let error = format!("{error:#}");
                // Uno que sigue igual se dice una sola vez.
                if error != anterior || inicio.elapsed() > ESPERA {
                    eprintln!("Por ahora no se leen archivos: {error}");
                }
                anterior = error;
            }
            sleep(ESPERA).await;
        }
    }

    /// Solo termina si algo falla o si ya trabaja otro.
    async fn trabajar(&self) -> anyhow::Result<()> {
        // Fuera de la reserva: el candado dura lo que la conexión.
        let mut candado = self.reserva().acquire().await?.detach();
        let es_mio: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(CANDADO)
            .fetch_one(&mut candado)
            .await?;
        if !es_mio {
            return Ok(());
        }
        sqlx::query("SELECT devolver_lecturas($1)")
            .bind(self.version().await?)
            .execute(self.reserva())
            .await?;
        loop {
            // Sin esa conexión, otro pudo haber tomado el turno.
            candado.ping().await?;
            if !self.uno().await? {
                let _ = timeout(ESPERA, self.contexto.hay_archivos.notified()).await;
            }
        }
    }

    /// Lee el siguiente de la cola. Falso si no hay ninguno. Da error solo si el problema no es
    /// del archivo, que entonces sigue en la cola.
    pub async fn uno(&self) -> anyhow::Result<bool> {
        let version = self.version().await?;
        let tomado: Option<Tomado> = sqlx::query_as(
            "SELECT version, documento, ruta, extension, intentos FROM tomar_lectura()",
        )
        .fetch_optional(self.reserva())
        .await?;
        let Some(tomado) = tomado else {
            return Ok(false);
        };
        match self.leer(&tomado, version).await {
            Ok(resultado) => {
                // Si no se pudo anotar, ya lo dijo el registro del servidor.
                let _ = self
                    .contexto
                    .registro
                    .registrar(Renglon {
                        sujeto: None,
                        accion: "leer_archivo".to_owned(),
                        resultado: resultado.to_owned(),
                        detalle: json!({ "documento": tomado.documento }),
                        entregas: None,
                    })
                    .await;
                Ok(true)
            }
            Err(error) => {
                self.aplazar(&tomado, false).await?;
                Err(error)
            }
        }
    }

    /// Dice cómo terminó: «lista», o por qué no.
    async fn leer(&self, tomado: &Tomado, version: i32) -> anyhow::Result<&'static str> {
        let ruta = self.contexto.originales.carpeta().join(&tomado.ruta);
        let original = match tokio::fs::File::open(&ruta).await {
            Ok(original) => original.into_std().await,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                eprintln!("Falta el original {}", ruta.display());
                return self.fallo(tomado, version, "se_cayo").await;
            }
            Err(error) => return Err(error).context("no se pudo abrir un original"),
        };
        match self
            .lector
            .leer(original, tomado.extension.as_deref())
            .await
        {
            Ok(leido) => match leido.falla {
                None => self.guardar(tomado, version, leido).await,
                Some(falla) => {
                    let motivo = motivo(falla);
                    self.terminar(tomado, version, Some(&leido.tipo), motivo)
                        .await?;
                    Ok(motivo)
                }
            },
            Err(NoSeLeyo::Tardo) => self.fallo(tomado, version, "tardo").await,
            Err(NoSeLeyo::SeCayo | NoSeLeyo::RespuestaInvalida) => {
                self.fallo(tomado, version, "se_cayo").await
            }
            Err(NoSeLeyo::NoArranca(error)) => Err(error).context("no se pudo usar el lector"),
        }
    }

    async fn guardar(
        &self,
        tomado: &Tomado,
        version: i32,
        leido: Leido,
    ) -> anyhow::Result<&'static str> {
        let Leido {
            tipo,
            partes,
            incompleto,
            ..
        } = leido;
        // Dividir un texto largo detendría las peticiones.
        let (fragmentos, extracciones) = tokio::task::spawn_blocking(move || {
            let fragmentos = fragmentar_partes(&partes);
            let (extracciones, _) = extraer_todo(fragmentos.iter().map(|f| f.texto.as_str()));
            (fragmentos, extracciones)
        })
        .await?;
        let ids: Vec<Uuid> = fragmentos.iter().map(|_| Uuid::new_v4()).collect();
        let ordenes: Vec<i32> = fragmentos.iter().map(|f| f.orden).collect();
        let ubicaciones: Vec<String> = fragmentos.iter().map(|f| f.ubicacion.to_string()).collect();
        let textos: Vec<String> = fragmentos.into_iter().map(|f| f.texto).collect();

        // Todo o nada: si algo falla a la mitad, al repetir no queda dos veces.
        let mut tx = self.reserva().begin().await?;
        let suyo: bool = sqlx::query_scalar("SELECT guardar_fragmentos($1, $2, $3, $4, $5)")
            .bind(tomado.version)
            .bind(&ids)
            .bind(ordenes)
            .bind(ubicaciones)
            .bind(textos)
            .fetch_one(&mut *tx)
            .await?;
        anyhow::ensure!(suyo, "otro obrero tomó el mismo archivo");
        let desde = conectar(&mut tx, tomado.documento, &ids, &extracciones).await?;
        sqlx::query("SELECT terminar_lectura($1, $2, 'lista', NULL, $3, $4)")
            .bind(tomado.version)
            .bind(tipo)
            .bind(incompleto)
            .bind(version)
            .execute(&mut *tx)
            .await?;
        if let Some(desde) = desde {
            // Como al subir una nota: que lo que tarda no diga qué había ya en el grafo.
            hasta_el_paso(desde, tiempo_en_el_grafo(self.contexto.paso, &extracciones)).await;
        }
        tx.commit().await?;
        Ok("lista")
    }

    /// Puede ser culpa del archivo o no: se intenta otra vez antes de darlo por perdido.
    async fn fallo(
        &self,
        tomado: &Tomado,
        version: i32,
        motivo: &'static str,
    ) -> anyhow::Result<&'static str> {
        if tomado.intentos < INTENTOS {
            self.aplazar(tomado, true).await?;
            return Ok("se_repite");
        }
        self.terminar(tomado, version, None, motivo).await?;
        Ok(motivo)
    }

    async fn terminar(
        &self,
        tomado: &Tomado,
        version: i32,
        tipo: Option<&str>,
        motivo: &str,
    ) -> sqlx::Result<()> {
        let resultado = if motivo == "sin_lector" {
            "sin_lector"
        } else {
            "error"
        };
        sqlx::query("SELECT terminar_lectura($1, $2, $3, $4, false, $5)")
            .bind(tomado.version)
            .bind(tipo)
            .bind(resultado)
            .bind(motivo)
            .bind(version)
            .execute(self.reserva())
            .await?;
        Ok(())
    }

    async fn aplazar(&self, tomado: &Tomado, cuenta: bool) -> sqlx::Result<()> {
        sqlx::query("SELECT aplazar_lectura($1, $2)")
            .bind(tomado.version)
            .bind(cuenta)
            .execute(self.reserva())
            .await?;
        Ok(())
    }

    async fn version(&self) -> anyhow::Result<i32> {
        let version = self
            .version
            .get_or_try_init(async || {
                Ok::<_, anyhow::Error>(self.lector.version().await?.try_into()?)
            })
            .await?;
        Ok(*version)
    }

    fn reserva(&self) -> &PgPool {
        &self.contexto.bases.obrero
    }
}

fn motivo(falla: Falla) -> &'static str {
    match falla {
        Falla::Danado => "danado",
        Falla::ConClave => "con_clave",
        Falla::SinLector => "sin_lector",
        Falla::Escaneado => "escaneado",
        Falla::DemasiadoGrande => "demasiado_grande",
    }
}
