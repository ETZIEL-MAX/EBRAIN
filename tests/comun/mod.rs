//! Base temporal por prueba.
//!
//! Cada corrida arma una base plantilla ya migrada y cada prueba trabaja en su
//! propia copia. La copia se borra al soltarse y la plantilla, con la última
//! copia que la usa. Si una corrida muere a medias, la siguiente limpia sus restos.

// Cada archivo de pruebas compila este módulo por su cuenta y usa solo una parte.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Weak, mpsc};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::request::Builder;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use cerebro::administracion::Administracion;
use cerebro::api;
use cerebro::config::{Config, Usuario};
use cerebro::contexto::Contexto;
use cerebro::db::Bases;
use cerebro::documentos::{self, ErrorSubida, Subida};
use cerebro::preparar;
use cerebro::sesion::{Sesion, TipoSujeto};
use futures_util::future::join_all;
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::runtime::Runtime;
use tokio::sync::{Mutex, OnceCell};
use tower::ServiceExt;
use uuid::Uuid;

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
    pub carpeta: CarpetaTemporal,
    _temporal: BaseTemporal,
    _plantilla: Arc<BaseTemporal>,
}

impl BasePrueba {
    pub fn contexto(&self) -> Contexto {
        Contexto::nuevo(self.bases.clone(), &self.config)
    }

    /// Entra como administrador, para leer catálogos que nadie más puede ver.
    pub async fn administrador(&self) -> PgConnection {
        PgConnection::connect_with(&self.config.conexion(Usuario::Admin).unwrap())
            .await
            .unwrap()
    }
}

pub async fn base_de_prueba() -> BasePrueba {
    let plantilla = plantilla().await;
    let temporal = BaseTemporal::crear(Some(&plantilla.nombre)).await;
    let carpeta = CarpetaTemporal::crear();
    let mut config = config_de(&temporal.nombre);
    config.datos = carpeta.0.clone();
    // PostgreSQL no copia el dueño ni los permisos de la base al clonarla.
    preparar::migrar(&config).await.unwrap();

    let propietario = PgPoolOptions::new()
        .max_connections(config.conexiones_por_reserva)
        .after_connect(|conexion, _| {
            Box::pin(async move {
                // Lo que se siembra no se cuenta: PostgreSQL lo entregaría segundos después, a
                // media medición de `contar_trabajo`.
                sqlx::raw_sql("SET track_counts = off; SET ROLE cerebro_propietario")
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
        carpeta,
        _temporal: temporal,
        _plantilla: plantilla,
    }
}

/// Una carpeta que se borra al soltarse, aunque la prueba falle.
pub struct CarpetaTemporal(pub PathBuf);

impl CarpetaTemporal {
    pub fn crear() -> Self {
        let ruta = std::env::temp_dir().join(format!("{PREFIJO}{}", Uuid::new_v4()));
        std::fs::create_dir(&ruta).unwrap();
        Self(ruta)
    }
}

impl Drop for CarpetaTemporal {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("no se pudo borrar {}: {error}", self.0.display());
        }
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

/// Una base que solo existe para esto, con claves propias. No usa las de `.env`: las pruebas
/// crean y borran bases y cambian claves, y eso nunca debe ocurrir en una instalación real.
fn config_de(base: &str) -> Config {
    let mut config = Config::desde_variables(|nombre| match nombre {
        "CEREBRO_DB_SERVIDOR" => std::env::var("CEREBRO_PRUEBAS_SERVIDOR").ok(),
        "CEREBRO_DB_PUERTO" => {
            Some(std::env::var("CEREBRO_PRUEBAS_PUERTO").unwrap_or_else(|_| "5435".to_owned()))
        }
        "CEREBRO_LECTOR" => Some(env!("CARGO_BIN_EXE_lector_de_prueba").to_owned()),
        _ => nombre
            .starts_with("CEREBRO_CLAVE_")
            .then(|| "solo-para-pruebas".to_owned()),
    })
    .unwrap();
    config.base = base.to_owned();
    config.conexiones_de_lectura = 2;
    config.conexiones_por_reserva = 2;
    config.paso = Duration::ZERO;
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
        VIVAS.fetch_add(1, Ordering::SeqCst);
        Self { nombre }
    }
}

/// Bases que alguna prueba todavía usa.
static VIVAS: AtomicU32 = AtomicU32::new(0);

impl Drop for BaseTemporal {
    /// Borrar espera a las conexiones que estén entrando a PostgreSQL, y las de esta prueba solo
    /// avanzan en este hilo: si se quedara esperando, detendría a todas las pruebas. Solo espera
    /// la última, para que el programa no termine antes de borrar.
    fn drop(&mut self) {
        let nombre = std::mem::take(&mut self.nombre);
        let (avisar, esperar) = mpsc::channel();
        FONDO.spawn(async move {
            let orden = format!("DROP DATABASE IF EXISTS {nombre} WITH (FORCE)");
            // Sin `panic!`: soltar durante el fallo de una prueba abortaría la corrida.
            if let Err(error) = corrida().await.ejecutar(orden).await {
                eprintln!("no se pudo borrar {nombre}: {error}");
            }
            let _ = avisar.send(());
        });
        if VIVAS.fetch_sub(1, Ordering::SeqCst) == 1 {
            let _ = esperar.recv();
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
        .expect("no hay base de pruebas: ejecuta «docker compose up -d --wait db-pruebas»");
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

/// Empresa inventada: tres áreas, cinco sujetos y cuatro documentos publicados.
pub struct Empresa {
    pub dueno: Uuid,
    /// Responsable de ventas.
    pub ana_ventas: Uuid,
    /// Responsable de compras.
    pub beto_compras: Uuid,
    /// Lector de ventas.
    pub luis_ventas: Uuid,
    /// IA externa con acceso a ventas.
    pub ia_ventas: Uuid,
    pub ventas: Uuid,
    pub compras: Uuid,
    /// Restringida y solo para IA local.
    pub nominas: Uuid,
    /// «Cotización Norte», de ventas. La subió Ana.
    pub cotizacion: Documento,
    /// «Factura Acero», de compras. La subió Beto.
    pub factura: Documento,
    /// «Sueldos», de nóminas. Lo subió el dueño.
    pub sueldos: Documento,
    /// «Plan de comisiones», de ventas y nóminas. Lo subió el dueño.
    pub plan: Documento,
    /// Nodo mencionado en los cuatro documentos.
    pub nodo_comun: Uuid,
    /// Conexión del nodo común consigo mismo, con una prueba en cada documento.
    pub conexion_comun: Uuid,
}

/// Un documento con una versión, un fragmento y un nodo propio unido al nodo común.
pub struct Documento {
    pub id: Uuid,
    pub version: Uuid,
    pub fragmento: Uuid,
    pub nodo: Uuid,
    pub conexion: Uuid,
}

pub async fn empresa(b: &BasePrueba) -> Empresa {
    let [ventas, compras, nominas] = [(); 3].map(|()| Uuid::new_v4());
    for (id, nombre, delicada) in [
        (ventas, "ventas", false),
        (compras, "compras", false),
        (nominas, "nominas", true),
    ] {
        sqlx::query(
            "INSERT INTO areas (id, nombre, restringida, solo_ia_local) VALUES ($1, $2, $3, $3)",
        )
        .bind(id)
        .bind(nombre)
        .bind(delicada)
        .execute(&b.propietario)
        .await
        .unwrap();
    }

    let dueno = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO sujetos (id, tipo, nombre, es_dueno, externo)
         VALUES ($1, 'persona', 'dueno', true, false)",
    )
    .bind(dueno)
    .execute(&b.propietario)
    .await
    .unwrap();
    let ana_ventas = persona(b, "ana_ventas", ventas, "responsable").await;
    let beto_compras = persona(b, "beto_compras", compras, "responsable").await;
    let luis_ventas = persona(b, "luis_ventas", ventas, "lector").await;
    let ia_ventas = ia(b, "ia_ventas", true, &[ventas]).await;

    let [nodo_comun, conexion_comun] = [(); 2].map(|()| Uuid::new_v4());
    sqlx::query("INSERT INTO nodos (id, tipo) VALUES ($1, 'proyecto')")
        .bind(nodo_comun)
        .execute(&b.propietario)
        .await
        .unwrap();
    sqlx::query("INSERT INTO conexiones (id, origen, destino, tipo) VALUES ($1, $2, $2, 'sigue')")
        .bind(conexion_comun)
        .bind(nodo_comun)
        .execute(&b.propietario)
        .await
        .unwrap();
    let grafo = (nodo_comun, conexion_comun);

    Empresa {
        dueno,
        ana_ventas,
        beto_compras,
        luis_ventas,
        ia_ventas,
        ventas,
        compras,
        nominas,
        cotizacion: publicar(b, "Cotización Norte", ana_ventas, &[ventas], grafo).await,
        factura: publicar(b, "Factura Acero", beto_compras, &[compras], grafo).await,
        sueldos: publicar(b, "Sueldos", dueno, &[nominas], grafo).await,
        plan: publicar(b, "Plan de comisiones", dueno, &[ventas, nominas], grafo).await,
        nodo_comun,
        conexion_comun,
    }
}

pub async fn persona(b: &BasePrueba, nombre: &str, area: Uuid, rol: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO sujetos (id, tipo, nombre, externo) VALUES ($1, 'persona', $2, false)",
    )
    .bind(id)
    .bind(nombre)
    .execute(&b.propietario)
    .await
    .unwrap();
    dar_area(b, id, area, rol).await;
    id
}

/// Agrega una IA que puede leer esas áreas.
pub async fn ia(b: &BasePrueba, nombre: &str, externa: bool, areas: &[Uuid]) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO sujetos (id, tipo, nombre, externo) VALUES ($1, 'ia', $2, $3)")
        .bind(id)
        .bind(nombre)
        .bind(externa)
        .execute(&b.propietario)
        .await
        .unwrap();
    for area in areas {
        dar_area(b, id, *area, "lector").await;
    }
    id
}

/// Una IA a nombre de esa persona.
pub async fn ia_de(
    b: &BasePrueba,
    nombre: &str,
    externa: bool,
    persona: Uuid,
    areas: &[Uuid],
) -> Uuid {
    let id = ia(b, nombre, externa, areas).await;
    sqlx::query("UPDATE sujetos SET a_nombre_de = $2 WHERE id = $1")
        .bind(id)
        .bind(persona)
        .execute(&b.propietario)
        .await
        .unwrap();
    id
}

pub async fn dar_area(b: &BasePrueba, sujeto: Uuid, area: Uuid, rol: &str) {
    sqlx::query("INSERT INTO sujeto_areas (sujeto_id, area_id, rol) VALUES ($1, $2, $3)")
        .bind(sujeto)
        .bind(area)
        .bind(rol)
        .execute(&b.propietario)
        .await
        .unwrap();
}

/// Un token vigente por sujeto, con su mismo identificador para no tener que buscarlo.
pub async fn dar_tokens(b: &BasePrueba) {
    sqlx::query(
        "INSERT INTO tokens (id, sujeto_id, hash, vence, puede_subir)
         SELECT id, id, uuid_send(id), now() + interval '1 day', true FROM sujetos
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&b.propietario)
    .await
    .unwrap();
}

pub fn sesion(sujeto: Uuid) -> Sesion {
    Sesion {
        sujeto,
        token: sujeto,
        tipo: TipoSujeto::Persona,
        puede_subir: true,
    }
}

async fn publicar(
    b: &BasePrueba,
    titulo: &str,
    subido_por: Uuid,
    areas: &[Uuid],
    (nodo_comun, conexion_comun): (Uuid, Uuid),
) -> Documento {
    let [id, version, fragmento, nodo, conexion] = [(); 5].map(|()| Uuid::new_v4());
    sqlx::query(
        "WITH
         d AS (INSERT INTO documentos (id, titulo, clase, estado, subido_por)
               VALUES ($1, $2, 'archivo', 'listo', $3)),
         a AS (INSERT INTO documento_areas (documento_id, area_id) SELECT $1, unnest($4)),
         v AS (INSERT INTO versiones
                   (id, documento_id, numero, huella, tipo_mime, tamano, ruta_relativa,
                    lectura, vigente)
               VALUES ($5, $1, 1, sha256(convert_to($2, 'UTF8')), 'text/plain', 1, 'x', 'lista', true)),
         f AS (INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
               VALUES ($6, $5, $1, 0, '{}', $2)),
         n AS (INSERT INTO nodos (id, tipo) VALUES ($7, 'dato')),
         m AS (INSERT INTO menciones (nodo_id, fragmento_id, documento_id, nombre_visto)
               VALUES ($7, $6, $1, $2), ($8, $6, $1, 'común')),
         c AS (INSERT INTO conexiones (id, origen, destino, tipo) VALUES ($9, $7, $8, 'cita'))
         INSERT INTO pruebas (conexion_id, fragmento_id, documento_id, metodo)
         VALUES ($9, $6, $1, 'regla'), ($10, $6, $1, 'regla')",
    )
    .bind(id)
    .bind(titulo)
    .bind(subido_por)
    .bind(areas)
    .bind(version)
    .bind(fragmento)
    .bind(nodo)
    .bind(nodo_comun)
    .bind(conexion)
    .bind(conexion_comun)
    .execute(&b.propietario)
    .await
    .unwrap();
    Documento {
        id,
        version,
        fragmento,
        nodo,
        conexion,
    }
}

pub async fn fragmento_de(b: &BasePrueba, documento: Uuid, orden: i32) -> Uuid {
    sqlx::query_scalar("SELECT id FROM fragmentos WHERE documento_id = $1 AND orden = $2")
        .bind(documento)
        .bind(orden)
        .fetch_one(&b.propietario)
        .await
        .unwrap()
}

/// Lo que hizo la base en cada índice y en cada tabla: recorridos, filas y bloques leídos.
pub type Trabajo = BTreeMap<String, (i64, i64, i64)>;

/// Lo que se hace en esa reserva, que debe tener una sola conexión.
pub async fn contar_trabajo(
    admin: &mut PgConnection,
    reserva: &PgPool,
    trabajo: impl Future<Output = ()>,
) -> Trabajo {
    entregar_cuentas(reserva).await;
    sqlx::query("SELECT pg_stat_reset()")
        .execute(&mut *admin)
        .await
        .unwrap();
    trabajo.await;
    entregar_cuentas(reserva).await;
    let filas: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT * FROM (
             SELECT i.indexrelname::text, i.idx_scan AS recorridos, i.idx_tup_read,
                    b.idx_blks_read + b.idx_blks_hit AS bloques
             FROM pg_stat_user_indexes i JOIN pg_statio_user_indexes b USING (indexrelid)
             UNION ALL
             SELECT t.relname::text, t.seq_scan, t.seq_tup_read + coalesce(t.idx_tup_fetch, 0),
                    b.heap_blks_read + b.heap_blks_hit
             FROM pg_stat_user_tables t JOIN pg_statio_user_tables b USING (relid)
         ) cuentas WHERE recorridos > 0 OR bloques > 0",
    )
    .fetch_all(&mut *admin)
    .await
    .unwrap();
    filas
        .into_iter()
        .map(|(nombre, recorridos, filas, bloques)| (nombre, (recorridos, filas, bloques)))
        .collect()
}

/// PostgreSQL guarda aparte lo contado hasta que la conexión lo entrega.
async fn entregar_cuentas(reserva: &PgPool) {
    sqlx::query("SELECT pg_stat_force_next_flush()")
        .execute(reserva)
        .await
        .unwrap();
}

/// Alguien que lee por la API, con su token.
pub struct Cliente {
    pub contexto: Contexto,
    pub token: String,
}

impl Cliente {
    pub async fn nuevo(b: &BasePrueba, sujeto: Uuid) -> Self {
        let admin = Administracion::conectar(&b.config).await.unwrap();
        Self {
            contexto: b.contexto(),
            token: admin.crear_token(sujeto, 1, false).await.unwrap().texto,
        }
    }

    pub async fn peticion(&self, ruta: &str) -> Response {
        self.enviar(Request::get(ruta), Body::empty()).await
    }

    pub async fn enviar(&self, peticion: Builder, cuerpo: Body) -> Response {
        let peticion = peticion
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .body(cuerpo)
            .unwrap();
        api::rutas(self.contexto.clone())
            .oneshot(peticion)
            .await
            .unwrap()
    }

    pub async fn get(&self, ruta: &str) -> (StatusCode, String) {
        leer(self.peticion(ruta).await).await
    }

    pub async fn post(&self, ruta: &str, cuerpo: impl Into<Body>) -> (StatusCode, String) {
        leer(self.enviar(Request::post(ruta), cuerpo.into()).await).await
    }
}

/// Sube un archivo que ya llegó completo.
pub async fn subir_archivo(
    contexto: &Contexto,
    sesion: &Sesion,
    titulo: &str,
    nombre: Option<&str>,
    bytes: &[u8],
    area: Option<Uuid>,
) -> Result<Subida, ErrorSubida> {
    let mut recibido = contexto
        .originales
        .recibir()
        .map_err(ErrorSubida::Archivo)?;
    recibido.escribir(bytes).map_err(ErrorSubida::Archivo)?;
    documentos::subir(contexto, sesion, titulo, nombre, recibido, area).await
}

pub async fn subir_texto(
    contexto: &Contexto,
    sesion: &Sesion,
    titulo: &str,
    bytes: &[u8],
    area: Option<Uuid>,
) -> Result<Subida, ErrorSubida> {
    subir_archivo(contexto, sesion, titulo, None, bytes, area).await
}

pub async fn leer(respuesta: Response) -> (StatusCode, String) {
    let codigo = respuesta.status();
    let cuerpo = to_bytes(respuesta.into_body(), 64 * 1024).await.unwrap();
    (codigo, String::from_utf8(cuerpo.to_vec()).unwrap())
}

/// Contextos y clientes que comparten turnos, con las conexiones del servidor de verdad.
pub async fn clientes<const N: usize>(b: &mut BasePrueba, sujetos: [Uuid; N]) -> [Cliente; N] {
    let servidor = Config::desde_variables(|_| None).unwrap();
    b.config.conexiones_de_lectura = servidor.conexiones_de_lectura;
    b.bases = Bases::conectar(&b.config).await.unwrap();
    let maximas = b.bases.lector.options().get_max_connections();
    assert_eq!(maximas, 10);
    let contexto = b.contexto();
    let mut clientes = Vec::new();
    for sujeto in sujetos {
        let mut cliente = Cliente::nuevo(b, sujeto).await;
        cliente.contexto = contexto.clone();
        clientes.push(cliente);
    }
    clientes.try_into().ok().unwrap()
}

/// Al arrancar, abrir las conexiones y estrenarlas retrasa hasta los rechazos. Donde se mide el
/// reparto de turnos, se hace antes. Esas pruebas usan varios hilos, como el servidor.
pub async fn abrir_conexiones(cliente: &Cliente, sujeto: Uuid) {
    let bases = &cliente.contexto.bases;
    let lecturas = join_all((0..10).map(|_| bases.leer_como(sujeto))).await;
    assert!(lecturas.iter().all(Result::is_ok));

    let abiertas = join_all((0..2).map(|_| bases.auditor.begin())).await;
    for tx in abiertas {
        let mut tx = tx.unwrap();
        sqlx::query("INSERT INTO auditoria (id, accion, resultado) VALUES ($1, 'abrir', '200')")
            .bind(Uuid::new_v4())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
    }
}
