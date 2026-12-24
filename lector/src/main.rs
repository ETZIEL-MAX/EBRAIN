//! Lee un archivo por la entrada y contesta su texto en JSON por la salida.
//!
//! Lo lanza el cerebro, uno por archivo. No recibe rutas, claves ni el título: solo el contenido y,
//! si acaso, la extensión que traía.

mod cfdi;
mod comprimidos;
mod encierro;
#[cfg(feature = "ensayo")]
mod ensayo;
mod formatos;
mod hojas;

use std::io::{self, Read, Write};
use std::process::ExitCode;

/// Sube cuando el lector aprende algo nuevo: el cerebro vuelve a pasarle lo que no supo leer.
const VERSION: u32 = 1;

/// Con esto termina si no pudo quitarse permisos. El cerebro lo distingue de un archivo malo.
const SIN_ENCIERRO: u8 = 3;

fn main() -> ExitCode {
    let argumento = std::env::args().nth(1);
    if argumento.as_deref() == Some("--version") {
        println!("{VERSION}");
        return ExitCode::SUCCESS;
    }
    match contestar(argumento.as_deref()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(SIN_ENCIERRO),
        Err(_) => ExitCode::FAILURE,
    }
}

/// `false` si no pudo encerrarse. En ese caso no interpreta nada.
fn contestar(extension: Option<&str>) -> io::Result<bool> {
    let mut bytes = Vec::new();
    io::stdin().lock().read_to_end(&mut bytes)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    // Desde aquí ya no se puede abrir nada.
    if let Err(causa) = encierro::encerrar() {
        eprintln!("no se pudo encerrar: {causa}");
        return Ok(false);
    }
    #[cfg(feature = "ensayo")]
    if let Ok(accion) = std::env::var("CEREBRO_LECTOR_ENSAYO") {
        print!("{}", ensayo::intentar(&accion));
        return Ok(true);
    }
    let respuesta = formatos::leer(&runtime, bytes, extension);
    let mut salida = io::BufWriter::new(io::stdout().lock());
    serde_json::to_writer(&mut salida, &respuesta)?;
    salida.flush()?;
    Ok(true)
}
