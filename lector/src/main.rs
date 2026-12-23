//! Lee un archivo por la entrada y contesta su texto en JSON por la salida.
//!
//! Lo lanza el cerebro, uno por archivo. No recibe rutas, claves ni el título: solo el contenido y,
//! si acaso, la extensión que traía.

mod cfdi;
mod comprimidos;
mod formatos;
mod hojas;

use std::io::{self, Read, Write};
use std::process::ExitCode;

/// Sube cuando el lector aprende algo nuevo: el cerebro vuelve a pasarle lo que no supo leer.
const VERSION: u32 = 1;

fn main() -> ExitCode {
    let argumento = std::env::args().nth(1);
    if argumento.as_deref() == Some("--version") {
        println!("{VERSION}");
        return ExitCode::SUCCESS;
    }
    match contestar(argumento.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn contestar(extension: Option<&str>) -> io::Result<()> {
    let mut bytes = Vec::new();
    io::stdin().lock().read_to_end(&mut bytes)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let respuesta = formatos::leer(&runtime, bytes, extension);
    let mut salida = io::BufWriter::new(io::stdout().lock());
    serde_json::to_writer(&mut salida, &respuesta)?;
    salida.flush()
}
