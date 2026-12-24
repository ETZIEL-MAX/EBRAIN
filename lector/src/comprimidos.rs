//! ZIP, archivo por archivo: así las facturas que vienen dentro se leen como facturas.

use std::borrow::Cow;
use std::io::{Cursor, Read};

use tokio::runtime::Runtime;
use zip::ZipArchive;
use zip::result::ZipError;

use crate::formatos::{Falla, Lugar, Partes, interpretar};

pub const ARCHIVOS_MAXIMOS: usize = 1_000;
pub const RAZON_MAXIMA: usize = 100;
const NIVELES: usize = 3;
const ABIERTO_MAXIMO: u64 = 100 * 1024 * 1024;
/// Algo tan chico no hace daño, por más que se haya comprimido.
const SIN_RAZON: u64 = 1024 * 1024;

pub fn leer(
    runtime: &Runtime,
    bytes: Vec<u8>,
    lugar: &Lugar,
    partes: &mut Partes,
) -> Result<(), Falla> {
    if lugar.nivel >= NIVELES {
        return Err(Falla::DemasiadoGrande);
    }
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| Falla::Danado)?;
    let nombres: Vec<String> = zip
        .file_names()
        // Un nombre ilegible no impide leer lo demás.
        .filter_map(|nombre| nombre.ok().map(Cow::into_owned))
        .filter(|nombre| !nombre.ends_with('/'))
        .take(ARCHIVOS_MAXIMOS)
        .collect();
    partes.incompleto |= zip.len() > ARCHIVOS_MAXIMOS;
    // Aunque algo no se pueda leer, se encuentra el comprimido que lo trae.
    partes.agregar(lugar.con([]), &format!("Contiene:\n{}", nombres.join("\n")));

    let mut con_clave = 0;
    for nombre in &nombres {
        if partes.lleno() {
            partes.incompleto = true;
            break;
        }
        let contenido = match abrir(&mut zip, nombre) {
            Ok(contenido) => contenido,
            Err(falla) => {
                con_clave += usize::from(falla == Falla::ConClave);
                partes.incompleto = true;
                continue;
            }
        };
        let extension = nombre.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
        let dentro = lugar.dentro(nombre);
        let (_, resultado) = interpretar(runtime, contenido, extension.as_deref(), &dentro, partes);
        partes.incompleto |= resultado.is_err();
    }
    if con_clave > 0 && con_clave == nombres.len() {
        return Err(Falla::ConClave);
    }
    Ok(())
}

/// No se confía en el tamaño que declara: se cuenta lo que sale.
fn abrir(zip: &mut ZipArchive<Cursor<Vec<u8>>>, nombre: &str) -> Result<Vec<u8>, Falla> {
    let archivo = zip.by_name(nombre).map_err(|error| match error {
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => Falla::ConClave,
        _ => Falla::Danado,
    })?;
    let limite = (archivo
        .compressed_size()
        .saturating_mul(RAZON_MAXIMA as u64))
    .clamp(SIN_RAZON, ABIERTO_MAXIMO);
    let mut contenido = Vec::new();
    archivo
        .take(limite + 1)
        .read_to_end(&mut contenido)
        .map_err(|_| Falla::Danado)?;
    if contenido.len() as u64 > limite {
        return Err(Falla::DemasiadoGrande);
    }
    Ok(contenido)
}
