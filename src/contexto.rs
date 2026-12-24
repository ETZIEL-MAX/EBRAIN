//! Lo que comparten todas las peticiones.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use axum::extract::FromRef;
use tokio::sync::Notify;

use crate::auditoria::Registro;
use crate::config::Config;
use crate::db::Bases;
use crate::originales::Originales;
use crate::turnos::{Cupo, Lecturas, Turnos};

#[derive(Clone)]
pub struct Contexto {
    pub bases: Bases,
    pub registro: Registro,
    pub originales: Originales,
    /// Para cualquier petición con sesión. Los demás se suman a este.
    pub peticiones: Turnos,
    /// Uno por sujeto y ocho en total, desde que empieza a llegar el archivo hasta la respuesta.
    pub subidas: Turnos,
    /// Dos en total, para guardar lo que ya llegó. Va aparte para que quien envía lento no
    /// detenga a los demás. Los otros seis esperan.
    pub procesos: Turnos,
    /// Para usar una conexión de lectura después de validar el token.
    pub lecturas: Lecturas,
    /// Avisa al obrero que hay algo nuevo por leer.
    pub hay_archivos: Arc<Notify>,
    pub zona_horaria: String,
    /// Nombres públicos con los que se puede llegar a `/mcp`.
    pub hosts: Arc<[String]>,
    pub espera_cuerpo: Duration,
    pub espera_trozo: Duration,
    pub espera_archivo: Duration,
    pub tamano_maximo_mb: u16,
    pub paso: Duration,
}

impl Contexto {
    /// Con lo que diga la configuración, sin comprobarlo.
    pub fn nuevo(bases: Bases, config: &Config) -> Self {
        let cupo = |lugares, en_espera| Cupo { lugares, en_espera };
        Self {
            registro: Registro::nuevo(&bases),
            bases,
            originales: Originales::en(&config.datos),
            peticiones: Turnos::por_sujeto(cupo(4, 16)),
            subidas: Turnos::por_sujeto(cupo(1, 0)).en_total(cupo(8, 0)),
            procesos: Turnos::por_sujeto(cupo(1, 0)).en_total(cupo(2, 6)),
            lecturas: Lecturas::nuevas(),
            hay_archivos: Arc::default(),
            zona_horaria: config.zona_horaria.clone(),
            hosts: config.hosts.as_slice().into(),
            espera_cuerpo: config.espera_cuerpo,
            espera_trozo: config.espera_trozo,
            espera_archivo: config.espera_archivo,
            tamano_maximo_mb: config.tamano_maximo_mb.get(),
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
