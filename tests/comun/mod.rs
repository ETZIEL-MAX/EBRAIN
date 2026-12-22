//! Base temporal por prueba.
//!
//! Cada corrida arma una base plantilla ya migrada y cada prueba trabaja en su
//! propia copia. La copia se borra al soltarse y la plantilla, con la última
//! copia que la usa. Si una corrida muere a medias, la siguiente limpia sus restos.

// Cada archivo de pruebas compila este módulo por su cuenta y usa solo una parte.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Weak, mpsc};

use cerebro::config::{Config, Usuario};
use cerebro::db::Bases;
use cerebro::preparar;
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::runtime::Runtime;
use tokio::sync::{Mutex, OnceCell};

const PREFIJO: &str = "cerebro_prueba_";
/// Primer número de los candados que marcan una corrida como viva.
const CANDADO_CORRIDA: i32 = 0x00CE_4EB0;

/// Atiende la conexión de administrador. Va aparte porque cada prueba tiene su
/// propio runtime y esa conexión debe durar toda la corrida.
static FONDO: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("no se pudo iniciar el runtime de las pruebas")
});
static CORRIDA: OnceCell<Corrida> = OnceCell::const_new();
static PLANTILLA: Mutex<Weak<BaseTemporal>> = Mutex::const_new(Weak::new());

pub struct BasePrueba {
    pub bases: Bases,
    pub config: Config,
    /// Entra como `cerebro_propietario`. Solo existe en pruebas, para sembrar datos.
    pub propietario: PgPool,
    _temporal: BaseTemporal,
    _plantilla: Arc<BaseTemporal>,
}

pub async fn base_de_prueba() -> BasePrueba {
    let plantilla = plantilla().await;
    let temporal = BaseTemporal::crear(Some(&plantilla.nombre)).await;
    let config = config_de(&temporal.nombre);
    // PostgreSQL no copia el dueño ni los permisos de la base al clonarla.
    preparar::migrar(&config).await.unwrap();

    let propietario = PgPoolOptions::new()
        .max_connections(config.conexiones_por_reserva)
        .after_connect(|conexion, _| {
            Box::pin(async move {
                sqlx::query("SET ROLE cerebro_propietario")
                    .execute(conexion)
                    .await?;
                Ok(())
            })
        })
        .connect_with(config.conexion(Usuario::Admin).unwrap())
        .await
        .unwrap();

    BasePrueba {
        bases: Bases::conectar(&config).await.unwrap(),
        config,
        propietario,
        _temporal: temporal,
        _plantilla: plantilla,
    }
}

/// Una base recién creada, sin preparar. Los usuarios de base ya existen.
pub struct BaseVacia {
    pub config: Config,
    _temporal: BaseTemporal,
}

pub async fn base_vacia() -> BaseVacia {
    let temporal = BaseTemporal::crear(None).await;
    let config = config_de(&temporal.nombre);
    preparar::roles(&config).await.unwrap();
    BaseVacia {
        config,
        _temporal: temporal,
    }
}

async fn plantilla() -> Arc<BaseTemporal> {
    let mut vigente = PLANTILLA.lock().await;
    if let Some(plantilla) = vigente.upgrade() {
        return plantilla;
    }
    let plantilla = Arc::new(BaseTemporal::crear(None).await);
    let config = config_de(&plantilla.nombre);
    preparar::roles(&config).await.unwrap();
    preparar::migrar(&config).await.unwrap();
    *vigente = Arc::downgrade(&plantilla);
    plantilla
}

/// Configuración del entorno o, si falta algo, de `.env`, sobre la base indicada.
fn config_de(base: &str) -> Config {
    static ARCHIVO: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
        let ruta = Path::new(env!("CARGO_MANIFEST_DIR")).join(".env");
        match dotenvy::from_path_iter(ruta) {
            Ok(variables) => variables
                .collect::<Result<_, _>>()
                .expect(".env mal escrito"),
            Err(_) => HashMap::new(),
        }
    });
    let mut config = Config::desde_variables(|nombre| {
        std::env::var(nombre)
            .ok()
            .or_else(|| ARCHIVO.get(nombre).cloned())
    })
    .unwrap();
    config.base = base.to_owned();
    config.conexiones_por_reserva = 2;
    config
}

/// Una base que se borra al soltarse, aunque la prueba falle.
struct BaseTemporal {
    nombre: String,
}

impl BaseTemporal {
    async fn crear(plantilla: Option<&str>) -> Self {
        static SIGUIENTE: AtomicU32 = AtomicU32::new(1);
        let corrida = corrida().await;
        let numero = SIGUIENTE.fetch_add(1, Ordering::Relaxed);
        let nombre = format!("{PREFIJO}{}_{numero}", corrida.id);
        let plantilla = plantilla.unwrap_or("template1");
        let orden = format!("CREATE DATABASE {nombre} TEMPLATE {plantilla}");
        FONDO.spawn(corrida.ejecutar(orden)).await.unwrap().unwrap();
        Self { nombre }
    }
}

impl Drop for BaseTemporal {
    fn drop(&mut self) {
        let orden = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.nombre);
        let (avisar, esperar) = mpsc::channel();
        FONDO.spawn(async move {
            let _ = avisar.send(corrida().await.ejecutar(orden).await);
        });
        // Sin `panic!`: soltar durante el fallo de una prueba abortaría la corrida.
        match esperar.recv() {
            Ok(Ok(())) => {}
            otro => eprintln!("no se pudo borrar {}: {otro:?}", self.nombre),
        }
    }
}

struct Corrida {
    id: i32,
    administrador: Mutex<PgConnection>,
}

impl Corrida {
    async fn ejecutar(&self, orden: String) -> sqlx::Result<()> {
        let mut conexion = self.administrador.lock().await;
        sqlx::raw_sql(AssertSqlSafe(orden))
            .execute(&mut *conexion)
            .await?;
        Ok(())
    }
}

async fn corrida() -> &'static Corrida {
    CORRIDA
        .get_or_init(|| async { FONDO.spawn(iniciar_corrida()).await.unwrap() })
        .await
}

async fn iniciar_corrida() -> Corrida {
    let opciones = config_de("postgres").conexion(Usuario::Admin).unwrap();
    let mut conexion = PgConnection::connect_with(&opciones)
        .await
        .expect("no hay base: ejecuta «docker compose up -d --wait db»");
    borrar_restos(&mut conexion).await.unwrap();
    // El candado dura lo que esta conexión, así que marca la corrida como viva.
    let id: i32 = sqlx::query_scalar("SELECT (random() * 2147483646)::int")
        .fetch_one(&mut conexion)
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_lock($1, $2)")
        .bind(CANDADO_CORRIDA)
        .bind(id)
        .execute(&mut conexion)
        .await
        .unwrap();
    Corrida {
        id,
        administrador: Mutex::new(conexion),
    }
}

/// Borra las bases de corridas que ya terminaron, sin tocar las de otra en curso.
async fn borrar_restos(conexion: &mut PgConnection) -> sqlx::Result<()> {
    let nombres: Vec<String> =
        sqlx::query_scalar("SELECT datname::text FROM pg_database WHERE starts_with(datname, $1)")
            .bind(PREFIJO)
            .fetch_all(&mut *conexion)
            .await?;
    for nombre in nombres {
        let id = nombre[PREFIJO.len()..]
            .split('_')
            .next()
            .and_then(|id| id.parse::<i32>().ok());
        let Some(id) = id else { continue };
        let terminada: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1, $2)")
            .bind(CANDADO_CORRIDA)
            .bind(id)
            .fetch_one(&mut *conexion)
            .await?;
        if !terminada {
            continue;
        }
        let orden = format!("DROP DATABASE IF EXISTS {nombre} WITH (FORCE)");
        sqlx::raw_sql(AssertSqlSafe(orden))
            .execute(&mut *conexion)
            .await?;
        sqlx::query("SELECT pg_advisory_unlock($1, $2)")
            .bind(CANDADO_CORRIDA)
            .bind(id)
            .execute(&mut *conexion)
            .await?;
    }
    Ok(())
}
