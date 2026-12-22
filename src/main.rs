use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, bail};
use cerebro::config::Config;
use cerebro::db::Bases;
use cerebro::{api, preparar};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const AYUDA: &str = "\
Uso: cerebro <comando>

  preparar   Crea o actualiza los usuarios de base y las tablas
  servir     Atiende la API
  salud      Comprueba que el servidor responda";

#[tokio::main]
async fn main() -> ExitCode {
    match ejecutar().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn ejecutar() -> anyhow::Result<()> {
    let argumentos: Vec<String> = std::env::args().skip(1).collect();
    let argumentos: Vec<&str> = argumentos.iter().map(String::as_str).collect();
    match argumentos[..] {
        ["preparar"] => {
            let config = Config::desde_entorno()?;
            preparar::roles(&config).await?;
            preparar::migrar(&config).await?;
            println!("La base quedó lista.");
            Ok(())
        }
        ["servir"] => servir(&Config::desde_entorno()?).await,
        ["salud"] => salud(Config::desde_entorno()?.escucha).await,
        _ => bail!("comando no reconocido\n\n{AYUDA}"),
    }
}

async fn servir(config: &Config) -> anyhow::Result<()> {
    let bases = Bases::conectar(config).await?;
    let puerta = TcpListener::bind(config.escucha)
        .await
        .with_context(|| format!("no se pudo escuchar en {}", config.escucha))?;
    println!("Cerebro atendiendo en http://{}", config.escucha);
    axum::serve(puerta, api::rutas(bases)).await?;
    Ok(())
}

/// Pregunta al servidor de esta misma máquina. Lo usa la revisión de Docker.
async fn salud(escucha: SocketAddr) -> anyhow::Result<()> {
    let direccion = match escucha {
        SocketAddr::V4(d) if d.ip().is_unspecified() => (Ipv4Addr::LOCALHOST, d.port()).into(),
        SocketAddr::V6(d) if d.ip().is_unspecified() => (Ipv6Addr::LOCALHOST, d.port()).into(),
        otra => otra,
    };
    let respuesta = tokio::time::timeout(Duration::from_secs(8), pedir_salud(direccion))
        .await
        .context("el cerebro tardó demasiado en responder")?
        .with_context(|| format!("el cerebro no responde en {direccion}"))?;
    if !respuesta.starts_with("HTTP/1.1 200 ") {
        bail!("el cerebro respondió con un problema: {respuesta}");
    }
    println!("El cerebro responde bien.");
    Ok(())
}

async fn pedir_salud(direccion: SocketAddr) -> std::io::Result<String> {
    let mut conexion = TcpStream::connect(direccion).await?;
    let peticion = format!("GET /salud HTTP/1.1\r\nHost: {direccion}\r\nConnection: close\r\n\r\n");
    conexion.write_all(peticion.as_bytes()).await?;
    let mut respuesta = String::new();
    conexion.read_to_string(&mut respuesta).await?;
    Ok(respuesta)
}
