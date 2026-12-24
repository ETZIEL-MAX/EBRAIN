//! Intenta, ya encerrado, lo que haría un archivo malicioso que lograra tomar el control. Solo se
//! compila para las pruebas.

use std::fs;
use std::net::{TcpStream, UdpSocket};
use std::process::Command;

pub fn intentar(accion: &str) -> String {
    let resultado = match accion {
        "abrir" => fs::read("Cargo.toml").map(|_| ()),
        "claves" => fs::read("/proc/self/environ").map(|_| ()),
        "listar" => fs::read_dir(".").map(|_| ()),
        "escribir" => fs::write("rastro-del-ensayo", "x"),
        "tcp" => TcpStream::connect("127.0.0.1:9").map(|_| ()),
        "udp" => UdpSocket::bind("127.0.0.1:0").map(|_| ()),
        "ejecutar" => {
            let programa = std::env::current_exe().unwrap_or_else(|_| "/bin/true".into());
            Command::new(programa).arg("--version").output().map(|_| ())
        }
        #[cfg(unix)]
        "unix" => std::os::unix::net::UnixDatagram::unbound().map(|_| ()),
        "memoria" => {
            let bloque = vec![1_u8; 2 * 1024 * 1024 * 1024];
            std::hint::black_box(&bloque);
            Ok(())
        }
        otra => return format!("no existe el ensayo {otra}"),
    };
    match resultado {
        Ok(()) => "pudo".to_owned(),
        Err(error) => format!("{:?}", error.kind()),
    }
}
