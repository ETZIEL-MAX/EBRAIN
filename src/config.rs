//! Configuración tomada de variables de entorno.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{anyhow, ensure};
use axum::http::uri::Authority;
use sqlx::postgres::PgConnectOptions;

/// Usuarios de PostgreSQL con los que se puede entrar.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Usuario {
    Admin,
    Lector,
    App,
    Auditor,
    Gestor,
    /// Lee los archivos que llegan. Solo puede llamar a sus funciones.
    Obrero,
}

impl Usuario {
    const TODOS: [Self; 6] = [
        Self::Admin,
        Self::Lector,
        Self::App,
        Self::Auditor,
        Self::Gestor,
        Self::Obrero,
    ];

    pub fn nombre(self) -> &'static str {
        match self {
            Self::Admin => "postgres",
            Self::Lector => "cerebro_lector",
            Self::App => "cerebro_app",
            Self::Auditor => "cerebro_auditor",
            Self::Gestor => "cerebro_gestor",
            Self::Obrero => "cerebro_obrero",
        }
    }

    fn variable(self) -> &'static str {
        match self {
            Self::Admin => "CEREBRO_CLAVE_ADMIN",
            Self::Lector => "CEREBRO_CLAVE_LECTOR",
            Self::App => "CEREBRO_CLAVE_APP",
            Self::Auditor => "CEREBRO_CLAVE_AUDITOR",
            Self::Gestor => "CEREBRO_CLAVE_GESTOR",
            Self::Obrero => "CEREBRO_CLAVE_OBRERO",
        }
    }
}

/// No implementa `Debug` para que las claves no acaben en un registro.
#[derive(Clone)]
pub struct Config {
    pub servidor: String,
    pub puerto: u16,
    pub base: String,
    pub escucha: SocketAddr,
    /// Nombres públicos con los que una IA puede llegar a `/mcp`, además de esta computadora.
    pub hosts: Vec<String>,
    /// Carpeta donde se guardan los archivos originales.
    pub datos: PathBuf,
    /// El programa que lee los archivos.
    pub lector: PathBuf,
    /// Para la fecha que se muestra de cada archivo.
    pub zona_horaria: String,
    /// Conexiones HTTP abiertas a la vez.
    pub conexiones_maximas: NonZeroU16,
    /// Lo que se espera a que lleguen las cabeceras de una petición.
    pub espera_cabeceras: Duration,
    /// Lo que se espera a que llegue el cuerpo.
    pub espera_cuerpo: Duration,
    /// Si es un archivo, lo que se espera sin recibir nada y lo que se espera en total.
    pub espera_trozo: Duration,
    pub espera_archivo: Duration,
    /// De cada archivo que se sube.
    pub tamano_maximo_mb: NonZeroU16,
    /// Las lecturas responden en múltiplos de este tiempo. Con cero, lo que tardan podría
    /// revelar lo que no se puede ver: solo para pruebas.
    pub paso: Duration,
    /// Conexiones a la base para leer. Las usa toda petición, para validar su token.
    pub conexiones_de_lectura: u32,
    /// Conexiones de cada uno de los demás usuarios de base.
    pub conexiones_por_reserva: u32,
    claves: HashMap<Usuario, String>,
}

impl Config {
    pub fn desde_entorno() -> anyhow::Result<Self> {
        Self::desde_variables(|nombre| std::env::var(nombre).ok())
    }

    /// Las claves son opcionales aquí porque cada comando necesita solo algunas:
    /// si falta una, el error aparece al usarla. Una variable vacía cuenta como ausente.
    pub fn desde_variables(leer: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let leer = |nombre: &str| leer(nombre).filter(|valor| !valor.is_empty());
        let texto = |nombre, defecto: &str| leer(nombre).unwrap_or_else(|| defecto.to_owned());

        Ok(Self {
            servidor: texto("CEREBRO_DB_SERVIDOR", "127.0.0.1"),
            puerto: interpretar("CEREBRO_DB_PUERTO", &texto("CEREBRO_DB_PUERTO", "5434"))?,
            base: texto("CEREBRO_DB_NOMBRE", "cerebro"),
            escucha: interpretar(
                "CEREBRO_ESCUCHA",
                &texto("CEREBRO_ESCUCHA", "127.0.0.1:8090"),
            )?,
            hosts: nombres_publicos(&texto("CEREBRO_HOSTS", ""))?,
            datos: texto("CEREBRO_DATOS", "datos").into(),
            lector: leer("CEREBRO_LECTOR").map_or_else(junto_a_este, PathBuf::from),
            zona_horaria: texto("CEREBRO_ZONA_HORARIA", "America/Mexico_City"),
            conexiones_maximas: interpretar(
                "CEREBRO_CONEXIONES",
                &texto("CEREBRO_CONEXIONES", "256"),
            )?,
            espera_cabeceras: Duration::from_secs(10),
            espera_cuerpo: Duration::from_mins(1),
            espera_trozo: Duration::from_secs(30),
            espera_archivo: Duration::from_mins(10),
            tamano_maximo_mb: interpretar(
                "CEREBRO_TAMANO_MAXIMO_MB",
                &texto("CEREBRO_TAMANO_MAXIMO_MB", "100"),
            )?,
            paso: Duration::from_millis(
                interpretar::<u16>("CEREBRO_PASO_MS", &texto("CEREBRO_PASO_MS", "100"))?.into(),
            ),
            conexiones_de_lectura: 10,
            conexiones_por_reserva: 5,
            claves: Usuario::TODOS
                .into_iter()
                .filter_map(|usuario| Some((usuario, leer(usuario.variable())?)))
                .collect(),
        })
    }

    pub fn clave(&self, usuario: Usuario) -> anyhow::Result<&str> {
        self.claves
            .get(&usuario)
            .map(String::as_str)
            .ok_or_else(|| anyhow!("falta la variable {}", usuario.variable()))
    }

    /// Datos para entrar a la base del cerebro con ese usuario.
    pub fn conexion(&self, usuario: Usuario) -> anyhow::Result<PgConnectOptions> {
        Ok(PgConnectOptions::new_without_pgpass()
            .host(&self.servidor)
            .port(self.puerto)
            .username(usuario.nombre())
            .password(self.clave(usuario)?)
            .database(&self.base))
    }
}

/// Los dos programas se instalan en la misma carpeta.
fn junto_a_este() -> PathBuf {
    let nombre = format!("cerebro-lector{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe().map_or_else(
        |_| nombre.clone().into(),
        |este| este.with_file_name(&nombre),
    )
}

/// Separados por comas, cada uno con su puerto o sin él. Uno mal escrito nunca coincidiría con
/// nada, y nadie sabría por qué.
fn nombres_publicos(valor: &str) -> anyhow::Result<Vec<String>> {
    valor
        .split(',')
        .map(str::trim)
        .filter(|nombre| !nombre.is_empty())
        .map(|nombre| {
            let bien_escrito = Authority::from_str(nombre).is_ok_and(|partes| {
                let letras = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
                partes.host().chars().all(letras) && !nombre.contains('@')
            });
            ensure!(
                bien_escrito,
                "la variable CEREBRO_HOSTS tiene un valor no válido: «{nombre}». \
                 Escribe solo el nombre, como cerebro.empresa.mx"
            );
            Ok(nombre.to_ascii_lowercase())
        })
        .collect()
}

fn interpretar<T: FromStr>(variable: &str, valor: &str) -> anyhow::Result<T> {
    valor
        .parse()
        .map_err(|_| anyhow!("la variable {variable} tiene un valor no válido: «{valor}»"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_con(variables: &[(&str, &str)]) -> anyhow::Result<Config> {
        Config::desde_variables(|nombre| {
            variables
                .iter()
                .find(|(clave, _)| *clave == nombre)
                .map(|(_, valor)| (*valor).to_owned())
        })
    }

    #[test]
    fn el_servidor_no_necesita_claves_de_administracion() {
        let config = config_con(&[
            ("CEREBRO_CLAVE_LECTOR", "a"),
            ("CEREBRO_CLAVE_APP", "b"),
            ("CEREBRO_CLAVE_AUDITOR", "c"),
            ("CEREBRO_CLAVE_OBRERO", "d"),
        ])
        .unwrap();

        for usuario in [
            Usuario::Lector,
            Usuario::App,
            Usuario::Auditor,
            Usuario::Obrero,
        ] {
            assert!(config.conexion(usuario).is_ok());
        }
        let error = config.conexion(Usuario::Admin).unwrap_err().to_string();
        assert_eq!(error, "falta la variable CEREBRO_CLAVE_ADMIN");
    }

    #[test]
    fn sin_variables_usa_los_puertos_del_cerebro() {
        let config = config_con(&[]).unwrap();

        assert_eq!(config.puerto, 5434);
        assert_eq!(config.escucha.to_string(), "127.0.0.1:8090");
        assert_eq!(config.datos, PathBuf::from("datos"));
        assert!(config.lector.is_absolute());
        assert_eq!(config.lector.file_stem().unwrap(), "cerebro-lector");
        assert_eq!(config.zona_horaria, "America/Mexico_City");
        assert_eq!(config.conexiones_maximas.get(), 256);
        assert_eq!(config.tamano_maximo_mb.get(), 100);
        assert_eq!(config.paso, Duration::from_millis(100));
        assert_eq!(config.conexiones_de_lectura, 10);
        assert_eq!(config.conexiones_por_reserva, 5);
    }

    #[test]
    fn los_nombres_publicos_se_revisan() {
        assert_eq!(config_con(&[]).unwrap().hosts, [""; 0]);
        let config = config_con(&[("CEREBRO_HOSTS", " Cerebro.Empresa.mx, otro.mx:8443 ,")]);
        let hosts = config.unwrap().hosts;
        assert_eq!(hosts, ["cerebro.empresa.mx", "otro.mx:8443"]);
        for mal in [
            "https://cerebro.mx",
            "cerebro.mx/mcp",
            "*",
            "*.mx",
            "a@b.mx",
            "a b",
        ] {
            let error = config_con(&[("CEREBRO_HOSTS", mal)]).err().unwrap();
            assert!(error.to_string().contains("CEREBRO_HOSTS"), "{mal}");
        }
    }

    #[test]
    fn clave_vacia_cuenta_como_faltante() {
        let config = config_con(&[("CEREBRO_CLAVE_APP", "")]).unwrap();

        let error = config.conexion(Usuario::App).unwrap_err().to_string();
        assert_eq!(error, "falta la variable CEREBRO_CLAVE_APP");
    }

    #[test]
    fn puerto_invalido_dice_que_variable_corregir() {
        let error = config_con(&[("CEREBRO_DB_PUERTO", "abc")]).err().unwrap();

        assert_eq!(
            error.to_string(),
            "la variable CEREBRO_DB_PUERTO tiene un valor no válido: «abc»"
        );
        // Con cero conexiones no atendería a nadie.
        assert!(config_con(&[("CEREBRO_CONEXIONES", "0")]).is_err());
    }
}
