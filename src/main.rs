use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use cerebro::administracion::{Administracion, CambiosDeArea, Lista, NuevaArea, NuevoSujeto, Rol};
use cerebro::config::Config;
use cerebro::contexto::Contexto;
use cerebro::lector::Lector;
use cerebro::obrero::Obrero;
use cerebro::{api, obrero, preparar, servidor};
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
      --restringida solo queda anotada: todavía no protege nada
  area cambiar <área> [--restringida si|no] [--solo-ia-local si|no]
      Corrige lo que se indique; lo demás se queda como está
  area asignar <sujeto> <área> [--responsable]
      Sin --responsable, el sujeto solo puede leer
  area quitar <sujeto> <área>
  area lista
  sujeto persona <nombre>
  sujeto ia <nombre> [--local] [--persona <persona>]
      Sin --local, la IA se trata como externa. Con --persona va a su nombre: solo cuenta
      con las áreas que se le asignen y que esa persona también tenga
  sujeto ligar <ia> <persona>
      Pone a nombre de esa persona una IA que ya existe. Si iba a nombre de otra, revoca sus
      tokens: hay que crearle uno nuevo
  sujeto baja <sujeto>
      Revoca todos sus tokens y los de las IA a su nombre, y le quita todas sus áreas.
      Lo que subió se conserva
  sujeto lista
  token crear <sujeto> --dias <número> [--puede-subir]
      Muestra el token una sola vez. Sin --puede-subir solo lee y anota en su contexto: con él
      también se confirma, se cambian áreas, se manda a la papelera y se restaura
  token revocar <identificador del token>
  token lista

Los sujetos y las áreas se indican con su identificador, que aparece en las listas.";

/// Quien la marca puede creer que ya hace algo. Se quita cuando alguna regla la use.
const AVISO_RESTRINGIDA: &str = "\
Aviso: «restringida» todavía no protege nada; solo queda anotada. Ven el área quienes la tengan
asignada. Para que ninguna IA externa la lea, usa --solo-ia-local.";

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
            if restringida {
                eprintln!("{AVISO_RESTRINGIDA}");
            }
        }
        ["area", "cambiar", area, resto @ ..] => {
            let area = identificador(area)?;
            let cambios = cambios_de_area(resto)?;
            let avisar = cambios.restringida == Some(true);
            conectar().await?.cambiar_area(area, cambios).await?;
            eprintln!("Área corregida.");
            if avisar {
                eprintln!("{AVISO_RESTRINGIDA}");
            }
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
            let (persona, resto) = a_nombre_de(resto)?;
            let [local] = opciones(&resto, ["--local"])?;
            let id = conectar()
                .await?
                .crear_sujeto(nombre, NuevoSujeto::Ia { local, persona })
                .await?;
            println!("{id}");
            eprintln!("IA {} creada.", if local { "local" } else { "externa" });
        }
        ["sujeto", "ligar", ia, persona] => {
            let (ia, persona) = (identificador(ia)?, identificador(persona)?);
            let revocados = conectar().await?.ligar(ia, persona).await?;
            eprintln!(
                "La IA quedó a nombre de esa persona. Quien tenga su token leerá su contexto.\n\
                 Tokens revocados: {revocados}."
            );
        }
        ["sujeto", "baja", sujeto] => {
            let sujeto = identificador(sujeto)?;
            let baja = conectar().await?.dar_de_baja(sujeto).await?;
            eprintln!(
                "Baja hecha. Tokens revocados: {}. Áreas quitadas: {}.",
                baja.tokens, baja.areas
            );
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

/// La persona de `--persona`, si se dio, y las demás opciones.
fn a_nombre_de<'a>(dadas: &[&'a str]) -> anyhow::Result<(Option<Uuid>, Vec<&'a str>)> {
    let mut resto = dadas.to_vec();
    let Some(lugar) = resto.iter().position(|dada| *dada == "--persona") else {
        return Ok((None, resto));
    };
    if lugar + 1 == resto.len() {
        return no_reconocido();
    }
    let persona = identificador(resto[lugar + 1])?;
    resto.drain(lugar..=lugar + 1);
    Ok((Some(persona), resto))
}

/// Al menos una marca con su valor, cada una una sola vez.
fn cambios_de_area(dadas: &[&str]) -> anyhow::Result<CambiosDeArea> {
    let mut cambios = CambiosDeArea::default();
    let (pares, sobra) = dadas.as_chunks::<2>();
    if pares.is_empty() || !sobra.is_empty() {
        return no_reconocido();
    }
    for [opcion, valor] in pares {
        let marca = match *opcion {
            "--restringida" => &mut cambios.restringida,
            "--solo-ia-local" => &mut cambios.solo_ia_local,
            _ => return no_reconocido(),
        };
        let valor = match *valor {
            "si" | "sí" => true,
            "no" => false,
            _ => return no_reconocido(),
        };
        if marca.replace(valor).is_some() {
            return no_reconocido();
        }
    }
    Ok(cambios)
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
    let lector = Lector::nuevo(config.lector.clone(), obrero::LIMITE);
    tokio::spawn(Obrero::nuevo(contexto.clone(), lector).siempre());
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
