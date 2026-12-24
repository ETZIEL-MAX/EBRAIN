//! Los archivos tal como llegaron, guardados por su huella y no por el nombre que traían.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use uuid::Uuid;

const ABANDONADO: Duration = Duration::from_hours(24);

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

    pub fn carpeta(&self) -> &Path {
        &self.carpeta
    }

    /// Comprueba al arrancar que se pueda escribir y borrar, y quita lo que dejaron a medias
    /// las subidas interrumpidas.
    pub fn preparar(&self) -> io::Result<()> {
        crear_carpeta(&self.carpeta)?;
        let prueba = Temporal::en(&self.carpeta);
        crear_archivo(&prueba.0)?.write_all(b"prueba")?;
        fs::remove_file(&prueba.0)?;

        borrar_abandonados(&self.carpeta)?;
        for grupo in fs::read_dir(&self.carpeta)? {
            let grupo = grupo?;
            // Las demás no son nuestras, y puede que ni se dejen leer.
            if es_grupo(&grupo.file_name()) && grupo.file_type()?.is_dir() {
                borrar_abandonados(&grupo.path())?;
            }
        }
        Ok(())
    }

    /// Para guardar un archivo conforme llega, sin tenerlo completo en memoria. Todo lo de una
    /// recepción espera al disco: desde código asíncrono se llama con `spawn_blocking`.
    pub fn recibir(&self) -> io::Result<Recepcion> {
        crear_carpeta(&self.carpeta)?;
        let temporal = Temporal::en(&self.carpeta);
        Ok(Recepcion {
            archivo: crear_archivo(&temporal.0)?,
            temporal,
            carpeta: self.carpeta.clone(),
            suma: Sha256::new(),
            tamano: 0,
        })
    }
}

/// Un archivo que está llegando. Si se suelta sin terminar, no queda nada.
pub struct Recepcion {
    // Va antes que el temporal: Windows no borra un archivo abierto.
    archivo: File,
    temporal: Temporal,
    carpeta: PathBuf,
    suma: Sha256,
    tamano: u64,
}

impl Recepcion {
    pub fn escribir(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.archivo.write_all(bytes)?;
        self.suma.update(bytes);
        self.tamano += bytes.len() as u64;
        Ok(())
    }

    pub fn tamano(&self) -> u64 {
        self.tamano
    }

    /// Lo recibido hasta ahora.
    pub fn leer(&self) -> io::Result<Vec<u8>> {
        fs::read(&self.temporal.0)
    }

    /// Lo pone en su lugar definitivo.
    pub fn terminar(self) -> io::Result<Guardado> {
        let Self {
            archivo,
            temporal,
            carpeta: originales,
            suma,
            ..
        } = self;
        archivo.sync_all()?;
        drop(archivo);
        let huella = suma.finalize().to_vec();
        let nombre: String = huella.iter().map(|byte| format!("{byte:02x}")).collect();
        let grupo = &nombre[..2];
        let ruta_relativa = format!("{grupo}/{nombre}");
        let carpeta = originales.join(grupo);
        crear_carpeta(&carpeta)?;

        // Se reemplaza aunque ya esté: el que está podría haberse dañado, y saltarse el paso
        // diría, por la rapidez, que alguien más lo tenía.
        let destino = carpeta.join(&nombre);
        if let Err(error) = fs::rename(&temporal.0, &destino) {
            // Windows no lo permite si otro programa lo tiene abierto, o si otra subida del
            // mismo contenido lo pone a la vez. Sirve el que está si de verdad es el mismo.
            let esta_sano = huella_de(&destino).is_ok_and(|guardada| guardada == huella);
            if !esta_sano {
                return Err(error);
            }
        }
        // En Linux, los nombres nuevos quedan firmes al sincronizar su carpeta.
        #[cfg(unix)]
        for carpeta in [&carpeta, &originales] {
            File::open(carpeta)?.sync_all()?;
        }
        Ok(Guardado {
            huella,
            ruta_relativa,
        })
    }
}

fn huella_de(ruta: &Path) -> io::Result<Vec<u8>> {
    let mut suma = Sha256::new();
    let mut archivo = File::open(ruta)?;
    let mut bufer = vec![0; 64 * 1024];
    loop {
        match archivo.read(&mut bufer)? {
            0 => return Ok(suma.finalize().to_vec()),
            leidos => suma.update(&bufer[..leidos]),
        }
    }
}

/// En un servidor compartido, solo entra el usuario del cerebro.
fn crear_carpeta(ruta: &Path) -> io::Result<()> {
    let mut opciones = fs::DirBuilder::new();
    opciones.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut opciones, 0o700);
    opciones.create(ruta)
}

fn crear_archivo(ruta: &Path) -> io::Result<File> {
    let mut opciones = File::options();
    opciones.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opciones, 0o600);
    opciones.open(ruta)
}

/// Las carpetas donde van los originales se llaman como el principio de su huella.
fn es_grupo(nombre: &OsStr) -> bool {
    let nombre = nombre.as_encoded_bytes();
    nombre.len() == 2 && nombre.iter().all(u8::is_ascii_hexdigit)
}

/// Solo toca archivos con nombre de temporal. Los de menos de un día pueden estar en uso.
fn borrar_abandonados(carpeta: &Path) -> io::Result<()> {
    for entrada in fs::read_dir(carpeta)? {
        let entrada = entrada?;
        let es_temporal = entrada
            .file_name()
            .to_str()
            .and_then(|nombre| nombre.strip_prefix('.')?.parse::<Uuid>().ok())
            .is_some();
        if !es_temporal {
            continue;
        }
        let datos = entrada.metadata()?;
        let abandonado = datos.is_file()
            && datos
                .modified()?
                .elapsed()
                .is_ok_and(|edad| edad > ABANDONADO);
        if abandonado {
            fs::remove_file(entrada.path())?;
        }
    }
    Ok(())
}

/// Se borra al soltarse, salvo que ya se haya movido a su lugar.
struct Temporal(PathBuf);

impl Temporal {
    fn en(carpeta: &Path) -> Self {
        Self(carpeta.join(format!(".{}", Uuid::new_v4())))
    }
}

impl Drop for Temporal {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Originales {
        fn guardar(&self, bytes: &[u8]) -> io::Result<Guardado> {
            let mut recepcion = self.recibir()?;
            // En dos partes, como llega por la red.
            let (inicio, resto) = bytes.split_at(bytes.len() / 2);
            recepcion.escribir(inicio)?;
            recepcion.escribir(resto)?;
            recepcion.terminar()
        }
    }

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
    fn lo_que_no_termina_de_llegar_no_deja_nada() {
        let datos = Carpeta::crear();
        let originales = Originales::en(&datos.0);

        let mut recepcion = originales.recibir().unwrap();
        recepcion.escribir(b"ho").unwrap();
        assert_eq!(recepcion.leer().unwrap(), b"ho");
        assert_eq!(recepcion.tamano(), 2);
        drop(recepcion);

        assert_eq!(fs::read_dir(originales.carpeta()).unwrap().count(), 0);
    }

    #[test]
    fn repone_el_danado_aunque_mida_lo_mismo() {
        let datos = Carpeta::crear();
        let originales = Originales::en(&datos.0);
        originales.guardar(b"hola").unwrap();
        let archivo = datos.0.join("originales").join(HOLA);

        for danado in [&b"HOLA"[..], b"ho"] {
            fs::write(&archivo, danado).unwrap();
            originales.guardar(b"hola").unwrap();
            assert_eq!(fs::read(&archivo).unwrap(), b"hola");
        }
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

    /// Otro programa, como un antivirus, puede tener el archivo abierto e impedir que se
    /// reemplace. Basta con el que está si de verdad es el mismo.
    #[cfg(windows)]
    #[test]
    fn un_archivo_ocupado_sirve_solo_si_esta_sano() {
        use std::os::windows::fs::OpenOptionsExt;
        const SOLO_COMPARTE_LECTURA: u32 = 1;

        let datos = Carpeta::crear();
        let originales = Originales::en(&datos.0);
        originales.guardar(b"hola").unwrap();
        let archivo = datos.0.join("originales").join(HOLA);
        let ocupar = || {
            fs::OpenOptions::new()
                .read(true)
                .share_mode(SOLO_COMPARTE_LECTURA)
                .open(&archivo)
                .unwrap()
        };

        let ocupado = ocupar();
        originales.guardar(b"hola").unwrap();
        drop(ocupado);

        fs::write(&archivo, b"HOLA").unwrap();
        let _ocupado = ocupar();
        assert!(originales.guardar(b"hola").is_err());
        assert_eq!(fs::read_dir(archivo.parent().unwrap()).unwrap().count(), 1);
    }

    /// En un servidor compartido, los demás usuarios no deben leer los archivos.
    #[cfg(unix)]
    #[test]
    fn solo_el_usuario_del_cerebro_entra() {
        use std::os::unix::fs::PermissionsExt;

        let datos = Carpeta::crear();
        Originales::en(&datos.0).guardar(b"hola").unwrap();

        for (ruta, esperado) in [
            ("originales".to_owned(), 0o700),
            ("originales/b2".to_owned(), 0o700),
            (format!("originales/{HOLA}"), 0o600),
        ] {
            let modo = fs::metadata(datos.0.join(&ruta))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(modo & 0o777, esperado, "{ruta}");
        }
    }

    #[test]
    fn preparar_quita_solo_los_temporales_viejos() {
        let datos = Carpeta::crear();
        let originales = Originales::en(&datos.0);
        originales.preparar().unwrap();
        assert_eq!(fs::read_dir(originales.carpeta()).unwrap().count(), 0);
        originales.guardar(b"hola").unwrap();
        let grupo = originales.carpeta().join("b2");
        let original = originales.carpeta().join(HOLA);
        let [viejo, reciente] = [(); 2].map(|()| grupo.join(format!(".{}", Uuid::new_v4())));
        let suelto = originales.carpeta().join(format!(".{}", Uuid::new_v4()));
        let ajeno = grupo.join(".nota");
        let hace_dos_dias = std::time::SystemTime::now() - 2 * ABANDONADO;
        for ruta in [&viejo, &suelto, &ajeno, &original] {
            let archivo = File::options()
                .append(true)
                .create(true)
                .open(ruta)
                .unwrap();
            archivo.set_modified(hace_dos_dias).unwrap();
        }
        fs::write(&reciente, "en uso").unwrap();

        originales.preparar().unwrap();

        assert!(!viejo.exists() && !suelto.exists());
        assert!(reciente.exists() && ajeno.exists() && original.exists());
    }

    /// Si «originales» es un disco aparte, Linux pone ahí «lost+found», que no se puede leer.
    #[test]
    fn preparar_no_entra_en_carpetas_ajenas() {
        let datos = Carpeta::crear();
        let originales = Originales::en(&datos.0);
        let hace_dos_dias = std::time::SystemTime::now() - 2 * ABANDONADO;
        let mut dentro = Vec::new();
        for nombre in ["lost+found", "b", "b2b", "zz", "ñ"] {
            let carpeta = originales.carpeta().join(nombre);
            crear_carpeta(&carpeta).unwrap();
            let archivo = carpeta.join(format!(".{}", Uuid::new_v4()));
            File::create(&archivo)
                .unwrap()
                .set_modified(hace_dos_dias)
                .unwrap();
            dentro.push(archivo);
        }

        originales.preparar().unwrap();

        for archivo in dentro {
            assert!(archivo.exists(), "entró en {}", archivo.display());
        }
    }
}
