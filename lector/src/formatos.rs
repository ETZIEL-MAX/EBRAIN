//! De los bytes de un archivo a partes de texto, cada una con su lugar en el archivo.

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::runtime::Runtime;
use xberg::{
    ExtractInput, ExtractedDocument, ExtractionConfig, PageConfig, SecurityLimits, XbergError,
};

use crate::{cfdi, comprimidos, hojas};

const TEXTO_MAXIMO: usize = 10 * 1024 * 1024;
const PARTES_MAXIMAS: usize = 5_000;
const ABIERTO_MAXIMO: usize = 500 * 1024 * 1024;
const NIVELES: usize = 3;

pub type Ubicacion = Map<String, Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Falla {
    Danado,
    ConClave,
    SinLector,
    /// Una imagen, o un PDF hecho solo de imágenes.
    Escaneado,
    DemasiadoGrande,
}

#[derive(Serialize)]
pub struct Parte {
    pub ubicacion: Ubicacion,
    pub texto: String,
}

#[derive(Serialize)]
pub struct Respuesta {
    version: u32,
    tipo: String,
    partes: Vec<Parte>,
    /// Hay algo en el archivo que no está en las partes.
    incompleto: bool,
    falla: Option<Falla>,
}

/// Lo que va saliendo del archivo, con sus topes.
#[derive(Default)]
pub struct Partes {
    lista: Vec<Parte>,
    bytes: usize,
    pub incompleto: bool,
}

impl Partes {
    /// Lo que esté en blanco no cuenta.
    pub fn agregar(&mut self, ubicacion: Ubicacion, texto: &str) {
        // PostgreSQL no admite el carácter nulo.
        let mut texto = texto.replace('\0', "");
        texto.truncate(texto.trim_end().len());
        if texto.trim_start().is_empty() {
            return;
        }
        let queda = TEXTO_MAXIMO - self.bytes;
        if self.lleno() {
            self.incompleto = true;
            return;
        }
        if texto.len() > queda {
            texto.truncate(texto.floor_char_boundary(queda));
            self.incompleto = true;
        }
        self.bytes += texto.len();
        self.lista.push(Parte { ubicacion, texto });
    }

    pub fn lleno(&self) -> bool {
        self.lista.len() >= PARTES_MAXIMAS || self.bytes >= TEXTO_MAXIMO
    }

    pub fn cuantas(&self) -> usize {
        self.lista.len()
    }
}

/// Dónde se está: para lo que viene dentro de un comprimido.
#[derive(Clone, Default)]
pub struct Lugar {
    archivo: Option<String>,
    pub nivel: usize,
}

impl Lugar {
    pub fn dentro(&self, nombre: &str) -> Self {
        let archivo = match &self.archivo {
            Some(archivo) => format!("{archivo}/{nombre}"),
            None => nombre.to_owned(),
        };
        Self {
            archivo: Some(archivo),
            nivel: self.nivel + 1,
        }
    }

    pub fn con(&self, datos: impl IntoIterator<Item = (&'static str, Value)>) -> Ubicacion {
        let archivo = self.archivo.iter().map(|a| ("archivo", a.as_str().into()));
        archivo
            .chain(datos)
            .map(|(clave, valor)| (clave.to_owned(), valor))
            .collect()
    }
}

pub fn leer(runtime: &Runtime, bytes: Vec<u8>, extension: Option<&str>) -> Respuesta {
    let mut partes = Partes::default();
    let extension = extension.map(str::to_ascii_lowercase);
    let (tipo, resultado) = interpretar(
        runtime,
        bytes,
        extension.as_deref(),
        &Lugar::default(),
        &mut partes,
    );
    let falla = resultado.err();
    Respuesta {
        version: crate::VERSION,
        tipo,
        partes: if falla.is_none() {
            partes.lista
        } else {
            Vec::new()
        },
        incompleto: falla.is_none() && partes.incompleto,
        falla,
    }
}

pub fn interpretar(
    runtime: &Runtime,
    bytes: Vec<u8>,
    extension: Option<&str>,
    lugar: &Lugar,
    partes: &mut Partes,
) -> (String, Result<(), Falla>) {
    let Some(tipo) = tipo_de(&bytes, extension) else {
        return ("application/octet-stream".to_owned(), Err(Falla::SinLector));
    };
    let resultado = match tipo.as_str() {
        "application/zip" => comprimidos::leer(runtime, bytes, lugar, partes),
        "text/csv" => hojas::csv(&texto_de(&bytes), lugar, partes),
        "text/plain" | "text/markdown" => {
            partes.agregar(lugar.con([]), &texto_de(&bytes));
            Ok(())
        }
        "text/xml" | "application/xml" => match cfdi::leer(&texto_de(&bytes)) {
            Some(factura) => {
                partes.agregar(lugar.con([]), &factura);
                Ok(())
            }
            None => con_xberg(runtime, bytes, &tipo, lugar, partes),
        },
        _ => con_xberg(runtime, bytes, &tipo, lugar, partes),
    };
    (tipo, resultado)
}

/// Manda lo que dicen los bytes. La extensión solo distingue entre formatos que son texto.
fn tipo_de(bytes: &[u8], extension: Option<&str>) -> Option<String> {
    let detectado = xberg::detect_mime_type_from_bytes(bytes).ok();
    if let Some(tipo) = &detectado
        && !tipo.starts_with("text/")
        && tipo != "application/octet-stream"
    {
        return detectado;
    }
    if !es_texto(bytes) {
        return None;
    }
    let por_extension = match extension {
        Some("eml") => "message/rfc822",
        Some("csv" | "tsv") => "text/csv",
        Some("html" | "htm") => "text/html",
        Some("md") => "text/markdown",
        _ => return Some(detectado.unwrap_or_else(|| "text/plain".to_owned())),
    };
    Some(por_extension.to_owned())
}

fn es_texto(bytes: &[u8]) -> bool {
    Encoding::for_bom(bytes).is_some() || !bytes.contains(&0)
}

/// UTF-16 si trae su marca, UTF-8 si es válido y, si no, Windows-1252. Igual que en las notas.
fn texto_de(bytes: &[u8]) -> String {
    let (mut codificacion, marca) = Encoding::for_bom(bytes).unwrap_or((UTF_8, 0));
    let contenido = &bytes[marca..];
    if codificacion == UTF_8 && str::from_utf8(contenido).is_err() {
        codificacion = WINDOWS_1252;
    }
    codificacion
        .decode_without_bom_handling(contenido)
        .0
        .into_owned()
}

fn configuracion() -> ExtractionConfig {
    ExtractionConfig {
        use_cache: false,
        max_archive_depth: NIVELES,
        pages: Some(PageConfig {
            extract_pages: true,
            ..Default::default()
        }),
        security_limits: Some(SecurityLimits {
            max_archive_size: ABIERTO_MAXIMO,
            max_compression_ratio: comprimidos::RAZON_MAXIMA,
            max_files_in_archive: comprimidos::ARCHIVOS_MAXIMOS,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn con_xberg(
    runtime: &Runtime,
    bytes: Vec<u8>,
    tipo: &str,
    lugar: &Lugar,
    partes: &mut Partes,
) -> Result<(), Falla> {
    let filas = hojas::primeras_filas(&bytes, tipo);
    let cifrado = office_cifrado(&bytes);
    let entrada = ExtractInput::from_bytes(bytes, tipo, None);
    let leido = runtime
        .block_on(xberg::extract(entrada, &configuracion()))
        .map_err(|error| {
            if cifrado {
                Falla::ConClave
            } else {
                falla_de(&error, tipo)
            }
        })?;
    for documento in &leido.results {
        acomodar(documento, tipo, &filas, lugar, partes)?;
    }
    Ok(())
}

fn acomodar(
    documento: &ExtractedDocument,
    tipo: &str,
    filas: &hojas::Filas,
    lugar: &Lugar,
    partes: &mut Partes,
) -> Result<(), Falla> {
    let paginas = documento.pages.as_deref().unwrap_or_default();
    let es_pdf = tipo == "application/pdf";
    let clave = if es_pdf {
        "pagina"
    } else if tipo.contains("presentation") || tipo.contains("powerpoint") {
        "diapositiva"
    } else if hojas::es_libro(tipo) {
        for pagina in paginas {
            hojas::hoja(pagina, filas, lugar, partes);
        }
        return Ok(());
    } else {
        // Las páginas de Word son una suposición: dependen de la impresora.
        partes.agregar(lugar.con([]), &documento.content);
        for hijo in documento.children.iter().flatten() {
            let dentro = lugar.dentro(&hijo.path);
            partes.agregar(dentro.con([]), &hijo.result.content);
        }
        return Ok(());
    };

    let antes = partes.cuantas();
    let mut en_blanco = false;
    for pagina in paginas {
        let mut texto = pagina.content.trim().to_owned();
        en_blanco |= texto.is_empty();
        if let Some(notas) = pagina.speaker_notes.as_deref().map(str::trim)
            && !notas.is_empty()
        {
            texto = format!("{texto}\nNotas: {notas}");
        }
        partes.agregar(lugar.con([(clave, pagina.page_number.into())]), &texto);
    }
    if es_pdf && partes.cuantas() == antes {
        return Err(Falla::Escaneado);
    }
    partes.incompleto |= es_pdf && en_blanco;
    Ok(())
}

/// Un Word o Excel con contraseña es un archivo del Office anterior con esto adentro.
fn office_cifrado(bytes: &[u8]) -> bool {
    let nombre: Vec<u8> = "EncryptedPackage"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    bytes.starts_with(b"\xd0\xcf\x11\xe0") && bytes.windows(nombre.len()).any(|v| v == nombre)
}

fn falla_de(error: &XbergError, tipo: &str) -> Falla {
    let mensaje = error.to_string().to_lowercase();
    match error {
        XbergError::UnsupportedFormat(_) => {
            const FOTOS: [&str; 8] = ["png", "jpeg", "gif", "tiff", "webp", "bmp", "heic", "heif"];
            let foto = tipo
                .strip_prefix("image/")
                .is_some_and(|t| FOTOS.contains(&t));
            if foto {
                Falla::Escaneado
            } else {
                Falla::SinLector
            }
        }
        XbergError::Security { .. } => Falla::DemasiadoGrande,
        _ if mensaje.contains("password") || mensaje.contains("encrypted") => Falla::ConClave,
        XbergError::Validation { .. } if mensaje.contains("bomb") => Falla::DemasiadoGrande,
        _ => Falla::Danado,
    }
}
