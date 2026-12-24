//! Lector falso, solo para las pruebas: hace lo que le pida el archivo. El de verdad está en
//! `lector/` y tarda mucho en compilarse.
//!
//! Sin una orden, contesta el archivo como PDF, con una página por cada salto de página.

use std::io::{Read, Write};
use std::time::Duration;

use serde_json::{Value, json};

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("7");
        return;
    }
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes).unwrap();
    let archivo = String::from_utf8_lossy(&bytes);
    let (orden, resto) = archivo.split_once('\n').unwrap_or((&archivo, ""));
    match orden {
        "cuelgate" => {
            // Deja rastro mientras siga vivo.
            let mut rastro = std::fs::File::create(resto).unwrap();
            loop {
                rastro.write_all(b".").unwrap();
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        // Hasta que exista ese archivo.
        "espera" => {
            let (ruta, texto) = resto.split_once('\n').unwrap();
            while !std::path::Path::new(ruta).exists() {
                std::thread::sleep(Duration::from_millis(10));
            }
            responder(
                &[json!({ "ubicacion": { "pagina": 1 }, "texto": texto })],
                None,
            );
        }
        "caete" => std::process::abort(),
        "no te encierres" => std::process::exit(3),
        "no pares" => loop {
            if std::io::stdout().write_all(&[b' '; 65536]).is_err() {
                return;
            }
        },
        "contesta" => print!("{resto}"),
        "entorno" => {
            let nombres: Vec<String> = std::env::vars().map(|(nombre, _)| nombre).collect();
            responder(
                &[json!({ "ubicacion": {}, "texto": nombres.join(" ") })],
                None,
            );
        }
        "extension" => {
            let extension = std::env::args().nth(1).unwrap_or("ninguna".to_owned());
            responder(&[json!({ "ubicacion": {}, "texto": extension })], None);
        }
        "falla" => responder(&[], Some(resto.trim())),
        _ => {
            let paginas = archivo.split('\u{c}');
            let partes: Vec<Value> = (1..)
                .zip(paginas)
                .map(|(n, texto)| json!({ "ubicacion": { "pagina": n }, "texto": texto }))
                .collect();
            responder(&partes, None);
        }
    }
}

fn responder(partes: &[Value], falla: Option<&str>) {
    let respuesta = json!({
        "version": 7, "tipo": "application/pdf", "partes": partes,
        "incompleto": false, "falla": falla,
    });
    print!("{respuesta}");
}
