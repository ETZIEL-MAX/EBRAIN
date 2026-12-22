use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use cerebro::administracion::{Administracion, Lista, NuevaArea, NuevoSujeto, Rol};
use cerebro::config::Config;
use cerebro::contexto::Contexto;
use cerebro::{api, preparar, servidor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

const AYUDA: &str = "\
Uso: cerebro <comando>

  preparar   Crea o actualiza los usuarios de base y las tablas
  servir     Atiende la API
  salud      Comprueba que el servidor responda

Administración:

  iniciar --dueno <nombre>
      Crea al dueño. Solo funciona si todavía no hay uno
  area crear <nombre> [--restringida] [--solo-ia-local]
  area asignar <sujeto> <área> [--responsable]
      Sin --responsable, el sujeto solo puede leer
  area quitar <sujeto> <área>
  area lista
  sujeto persona <nombre>
  sujeto ia <nombre> [--local]
      Sin --local, la IA se trata como externa
  sujeto lista
  token crear <sujeto> --dias <número> [--puede-subir]
      Muestra el token una sola vez. Sin --puede-subir es de solo lectura: con él
      también se confirma, se cambian áreas, se manda a la papelera y se restaura
  token revocar <identificador del token>
  token lista

Los sujetos y las áreas se indican con su identificador, que aparece en las listas.";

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
    let argumentos = std::env::args_os()
        .skip(1)
        .enumerate()
        .map(|(i, argumento)| {
            // Tampoco aquí se repite lo escrito.
            argumento.into_string().map_err(|_| {
                let lugar = i + 1;
                anyhow!("el argumento {lugar} tiene caracteres que no son texto Unicode válido")
            })
        })
        .collect::<anyhow::Result<Vec<String>>>()?;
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
        ["iniciar" | "area" | "sujeto" | "token", ..] => administrar(&argumentos).await,
        _ => no_reconocido(),
    }
}

/// No repite lo escrito: podría incluir un token.
fn no_reconocido<T>() -> anyhow::Result<T> {
    bail!("comando no reconocido\n\n{AYUDA}")
}

/// Por la salida normal va solo el resultado, para poder guardarlo o encadenarlo;
/// las explicaciones van por la de errores.
async fn administrar(argumentos: &[&str]) -> anyhow::Result<()> {
    let conectar = async || Administracion::conectar(&Config::desde_entorno()?).await;
    match argumentos {
        ["iniciar", "--dueno", nombre] => {
            println!("{}", conectar().await?.iniciar(nombre).await?);
            eprintln!("Dueño creado. Dale un token con «cerebro token crear».");
        }
        ["area", "crear", nombre, resto @ ..] => {
            let [restringida, solo_ia_local] =
                opciones(resto, ["--restringida", "--solo-ia-local"])?;
            let nueva = NuevaArea {
                nombre,
                restringida,
                solo_ia_local,
            };
            println!("{}", conectar().await?.crear_area(nueva).await?);
            eprintln!("Área creada.");
        }
        ["area", "asignar", sujeto, area, resto @ ..] => {
            let [responsable] = opciones(resto, ["--responsable"])?;
            let (sujeto, area) = (identificador(sujeto)?, identificador(area)?);
            let (rol, nombre) = if responsable {
                (Rol::Responsable, "responsable")
            } else {
                (Rol::Lector, "lector")
            };
            conectar().await?.asignar_area(sujeto, area, rol).await?;
            eprintln!("Área asignada. Su rol en ella ahora es: {nombre}.");
        }
        ["area", "quitar", sujeto, area] => {
            let (sujeto, area) = (identificador(sujeto)?, identificador(area)?);
            conectar().await?.quitar_area(sujeto, area).await?;
            eprintln!("Área quitada.");
        }
        ["sujeto", "persona", nombre] => {
            let id = conectar()
                .await?
                .crear_sujeto(nombre, NuevoSujeto::Persona)
                .await?;
            println!("{id}");
            eprintln!("Persona creada.");
        }
        ["sujeto", "ia", nombre, resto @ ..] => {
            let [local] = opciones(resto, ["--local"])?;
            let id = conectar()
                .await?
                .crear_sujeto(nombre, NuevoSujeto::Ia { local })
                .await?;
            println!("{id}");
            eprintln!("IA {} creada.", if local { "local" } else { "externa" });
        }
        ["token", "crear", sujeto, "--dias", dias, resto @ ..] => {
            let [puede_subir] = opciones(resto, ["--puede-subir"])?;
            let sujeto = identificador(sujeto)?;
            let Ok(dias) = dias.parse() else {
                bail!("después de --dias va un número de días");
            };
            let token = conectar()
                .await?
                .crear_token(sujeto, dias, puede_subir)
                .await?;
            println!("{}", token.texto);
            eprintln!("Guárdalo ahora: no se puede volver a mostrar.");
            eprintln!("Para revocarlo: cerebro token revocar {}", token.id);
        }
        ["token", "revocar", token] => {
            let token = identificador(token)?;
            conectar().await?.revocar(token).await?;
            eprintln!("Token revocado.");
        }
        [cual @ ("area" | "sujeto" | "token"), "lista"] => {
            let lista = match *cual {
                "area" => Lista::Areas,
                "sujeto" => Lista::Sujetos,
                _ => Lista::Tokens,
            };
            for renglon in conectar().await?.listar(lista).await? {
                println!("{renglon}");
            }
        }
        _ => return no_reconocido(),
    }
    Ok(())
}

/// Cuáles de las opciones conocidas se dieron. Cualquier otra cosa es un error.
fn opciones<const N: usize>(dadas: &[&str], conocidas: [&str; N]) -> anyhow::Result<[bool; N]> {
    if dadas.iter().any(|dada| !conocidas.contains(dada)) {
        return no_reconocido();
    }
    Ok(conocidas.map(|conocida| dadas.contains(&conocida)))
}

/// El error no repite el valor: es fácil pegar aquí el token en vez de su identificador.
fn identificador(texto: &str) -> anyhow::Result<Uuid> {
    let Ok(id) = texto.parse() else {
        bail!("se esperaba un identificador como los que muestran las listas");
    };
    Ok(id)
}

async fn servir(config: &Config) -> anyhow::Result<()> {
    let contexto = Contexto::conectar(config).await?;
    let puerta = TcpListener::bind(config.escucha)
        .await
        .with_context(|| format!("no se pudo escuchar en {}", config.escucha))?;
    println!(
        "Los originales se guardan en {}",
        contexto.originales.carpeta().display()
    );
    println!("Cerebro atendiendo en http://{}", config.escucha);
    servidor::atender(puerta, api::rutas(contexto), config).await;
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
