//! Lanza el lector de archivos, que es un programa aparte, y desconfía de lo que contesta: lo que
//! hay en un archivo pudo haberlo escrito cualquiera.

use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::Context;
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::nombres;

const PARTES_MAXIMAS: usize = 5_000;
const TEXTO_MAXIMO: usize = 10 * 1024 * 1024;
/// Con lo que JSON agrega a ese texto.
const SALIDA_MAXIMA: usize = 40 * 1024 * 1024;
const TIPO_MAXIMO: usize = 100;
const EXTENSION_MAXIMA: usize = 10;
/// En Excel, el nombre de una hoja tiene hasta 31.
const HOJA_MAXIMA: usize = 100;
const ARCHIVO_MAXIMO: usize = 300;
/// Con esto termina el lector si no pudo quitarse permisos. No leyó nada.
const SIN_ENCIERRO: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Falla {
    Danado,
    ConClave,
    SinLector,
    Escaneado,
    DemasiadoGrande,
}

#[derive(Debug, Deserialize)]
pub struct Parte {
    pub ubicacion: Map<String, Value>,
    pub texto: String,
}

#[derive(Debug, Deserialize)]
pub struct Leido {
    pub tipo: String,
    pub partes: Vec<Parte>,
    pub incompleto: bool,
    pub falla: Option<Falla>,
}

#[derive(Debug)]
pub enum NoSeLeyo {
    Tardo,
    SeCayo,
    RespuestaInvalida,
    /// No es culpa del archivo.
    NoArranca(io::Error),
}

#[derive(Clone)]
pub struct Lector {
    programa: PathBuf,
    limite: Duration,
}

impl Lector {
    pub fn nuevo(programa: PathBuf, limite: Duration) -> Self {
        Self { programa, limite }
    }

    /// Un proceso por archivo: lo que deje uno no le llega al siguiente.
    pub async fn leer(&self, original: File, extension: Option<&str>) -> Result<Leido, NoSeLeyo> {
        let mut orden = self.orden();
        orden
            .args(extension.and_then(extension_simple))
            .stdin(original);
        let (estado, salida) = tokio::time::timeout(self.limite, correr(orden))
            .await
            // Al soltarse, el proceso se termina.
            .map_err(|_| NoSeLeyo::Tardo)?
            .map_err(NoSeLeyo::NoArranca)?;
        if salida.len() > SALIDA_MAXIMA {
            return Err(NoSeLeyo::RespuestaInvalida);
        }
        if estado.code() == Some(SIN_ENCIERRO) {
            let causa = "el lector no pudo quitarse permisos";
            return Err(NoSeLeyo::NoArranca(io::Error::other(causa)));
        }
        if !estado.success() {
            return Err(NoSeLeyo::SeCayo);
        }
        serde_json::from_slice(&salida)
            .ok()
            .and_then(revisar)
            .ok_or(NoSeLeyo::RespuestaInvalida)
    }

    /// Sube cuando el lector aprende algo.
    pub async fn version(&self) -> anyhow::Result<u32> {
        let mut orden = self.orden();
        orden.arg("--version").stdin(Stdio::null());
        let no_sirve = || format!("no se pudo usar el lector {}", self.programa.display());
        let (estado, salida) = tokio::time::timeout(self.limite, correr(orden))
            .await
            .with_context(no_sirve)?
            .with_context(no_sirve)?;
        anyhow::ensure!(estado.success(), no_sirve());
        str::from_utf8(&salida)
            .ok()
            .and_then(|version| version.trim().parse().ok())
            .with_context(no_sirve)
    }

    /// Sin las variables del cerebro: traen las claves de la base.
    fn orden(&self) -> Command {
        let mut orden = Command::new(&self.programa);
        orden.env_clear();
        // Windows lo necesita para arrancar casi cualquier programa.
        #[cfg(windows)]
        orden.envs(std::env::var_os("SystemRoot").map(|valor| ("SystemRoot", valor)));
        orden
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        orden
    }
}

/// Si contesta de más, se termina sin esperar a que acabe.
async fn correr(mut orden: Command) -> io::Result<(ExitStatus, Vec<u8>)> {
    let mut proceso = orden.spawn()?;
    let mut salida = Vec::new();
    if let Some(contesta) = proceso.stdout.take() {
        contesta
            .take(SALIDA_MAXIMA as u64 + 1)
            .read_to_end(&mut salida)
            .await?;
    }
    if salida.len() > SALIDA_MAXIMA {
        proceso.kill().await?;
    }
    Ok((proceso.wait().await?, salida))
}

/// Una extensión normal, en minúsculas. Algo más podría parecer una opción del programa.
pub fn extension_simple(extension: &str) -> Option<String> {
    let simple = (1..=EXTENSION_MAXIMA).contains(&extension.len())
        && extension.bytes().all(|b| b.is_ascii_alphanumeric());
    simple.then(|| extension.to_ascii_lowercase())
}

/// `None` si pasa de lo acordado.
fn revisar(mut leido: Leido) -> Option<Leido> {
    let largo: usize = leido.partes.iter().map(|parte| parte.texto.len()).sum();
    if leido.partes.len() > PARTES_MAXIMAS || largo > TEXTO_MAXIMO || !es_tipo(&leido.tipo) {
        return None;
    }
    for parte in &mut leido.partes {
        // PostgreSQL no admite el carácter nulo.
        parte.texto.retain(|c| c != '\0');
        parte.ubicacion = std::mem::take(&mut parte.ubicacion)
            .into_iter()
            .filter_map(|(clave, valor)| Some((revisar_dato(&clave, &valor)?, clave)))
            .map(|(valor, clave)| (clave, valor))
            .collect();
    }
    Some(leido)
}

/// Como `application/pdf`.
fn es_tipo(tipo: &str) -> bool {
    let permitido = |b: u8| b.is_ascii_alphanumeric() || b"/.+-_".contains(&b);
    tipo.len() <= TIPO_MAXIMO
        && tipo.bytes().all(permitido)
        && tipo.split('/').filter(|parte| !parte.is_empty()).count() == 2
}

/// Lo que se le puede creer de una ubicación. Lo demás se quita.
fn revisar_dato(clave: &str, valor: &Value) -> Option<Value> {
    let nombre = |maximo| {
        let nombre = nombres::limpiar(valor.as_str()?)?;
        (nombre.chars().count() <= maximo).then(|| nombre.into())
    };
    match clave {
        "pagina" | "diapositiva" | "fila" => valor
            .as_u64()
            .filter(|n| (1..=u64::from(u32::MAX)).contains(n))
            .map(Value::from),
        "hoja" => nombre(HOJA_MAXIMA),
        "archivo" => nombre(ARCHIVO_MAXIMO),
        _ => None,
    }
}
