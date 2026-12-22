//! Los archivos tal como llegaron, guardados por su huella y no por el nombre que traían.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone)]
pub struct Originales {
    carpeta: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Guardado {
    /// SHA-256 del contenido.
    pub huella: Vec<u8>,
    /// Dentro de `originales`, siempre con «/».
    pub ruta_relativa: String,
}

impl Originales {
    pub fn en(datos: &Path) -> Self {
        Self {
            carpeta: datos.join("originales"),
        }
    }

    /// Espera al disco: desde código asíncrono se llama con `spawn_blocking`.
    pub fn guardar(&self, bytes: &[u8]) -> io::Result<Guardado> {
        let huella = Sha256::digest(bytes).to_vec();
        let nombre: String = huella.iter().map(|byte| format!("{byte:02x}")).collect();
        let grupo = &nombre[..2];
        let ruta_relativa = format!("{grupo}/{nombre}");
        let carpeta = self.carpeta.join(grupo);
        fs::create_dir_all(&carpeta)?;

        // Se escribe aunque ya esté guardado: si no, la rapidez diría que alguien más lo
        // tenía. Va en la misma carpeta porque `rename` no cruza de un disco a otro.
        let temporal = Temporal(carpeta.join(format!(".{}", Uuid::new_v4())));
        let mut archivo = File::create_new(&temporal.0)?;
        archivo.write_all(bytes)?;
        archivo.sync_all()?;
        drop(archivo);

        let destino = carpeta.join(&nombre);
        let esta_completo = || {
            fs::metadata(&destino)
                .is_ok_and(|datos| usize::try_from(datos.len()) == Ok(bytes.len()))
        };
        if !esta_completo()
            && let Err(error) = fs::rename(&temporal.0, &destino)
            // En Windows falla si otra subida del mismo contenido lo pone a la vez.
            && !esta_completo()
        {
            return Err(error);
        }
        // En Linux, el nombre nuevo queda firme al sincronizar la carpeta.
        #[cfg(unix)]
        File::open(&carpeta)?.sync_all()?;
        Ok(Guardado {
            huella,
            ruta_relativa,
        })
    }
}

/// Se borra al soltarse, salvo que ya se haya movido a su lugar.
struct Temporal(PathBuf);

impl Drop for Temporal {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Carpeta(PathBuf);

    impl Carpeta {
        fn crear() -> Self {
            let ruta = std::env::temp_dir().join(format!("cerebro_prueba_{}", Uuid::new_v4()));
            fs::create_dir(&ruta).unwrap();
            Self(ruta)
        }
    }

    impl Drop for Carpeta {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // printf hola | sha256sum
    const HOLA: &str = "b2/b221d9dbb083a7f33428d7c2a3c3198ae925614d70210e28716ccaa7cd4ddb79";

    #[test]
    fn guarda_por_huella_y_no_deja_temporales() {
        let datos = Carpeta::crear();
        let originales = Originales::en(&datos.0);

        let guardado = originales.guardar(b"hola").unwrap();

        assert_eq!(guardado.ruta_relativa, HOLA);
        assert_eq!(guardado.huella[..2], [0xb2, 0x21]);
        let carpeta = datos.0.join("originales/b2");
        assert_eq!(fs::read_dir(&carpeta).unwrap().count(), 1);
        let archivo = datos.0.join("originales").join(HOLA);
        assert_eq!(fs::read(archivo).unwrap(), b"hola");
    }

    #[test]
    fn conserva_el_que_ya_esta_y_repone_el_incompleto() {
        let datos = Carpeta::crear();
        let originales = Originales::en(&datos.0);
        originales.guardar(b"hola").unwrap();
        let archivo = datos.0.join("originales").join(HOLA);

        // Mismo tamaño: no se toca.
        fs::write(&archivo, b"HOLA").unwrap();
        originales.guardar(b"hola").unwrap();
        assert_eq!(fs::read(&archivo).unwrap(), b"HOLA");

        fs::write(&archivo, b"ho").unwrap();
        originales.guardar(b"hola").unwrap();
        assert_eq!(fs::read(&archivo).unwrap(), b"hola");
        assert_eq!(fs::read_dir(archivo.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn guardar_lo_mismo_a_la_vez_no_falla() {
        let datos = Carpeta::crear();
        let originales = Originales::en(&datos.0);

        for ronda in 0..20 {
            let bytes = format!("ronda {ronda}").repeat(1000);
            let inicio = std::sync::Barrier::new(8);
            std::thread::scope(|hilos| {
                for _ in 0..8 {
                    hilos.spawn(|| {
                        inicio.wait();
                        originales.guardar(bytes.as_bytes()).unwrap();
                    });
                }
            });
        }
    }

    /// Otro programa, como un antivirus, puede tener abierto el archivo.
    #[test]
    fn un_archivo_abierto_no_impide_volver_a_guardarlo() {
        let datos = Carpeta::crear();
        let originales = Originales::en(&datos.0);
        originales.guardar(b"hola").unwrap();

        let _abierto = fs::File::open(datos.0.join("originales").join(HOLA)).unwrap();
        originales.guardar(b"hola").unwrap();
    }
}
