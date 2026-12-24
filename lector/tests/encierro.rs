//! Lo que el lector ya no puede hacer cuando empieza a interpretar un archivo.
//!
//!   cargo test --features ensayo
#![cfg(feature = "ensayo")]

use std::process::{Command, Output, Stdio};

fn ensayar(accion: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cerebro-lector"))
        .env("CEREBRO_LECTOR_ENSAYO", accion)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn resultado(accion: &str) -> String {
    let salida = ensayar(accion);
    assert!(salida.status.success(), "{accion}: {:?}", salida.status);
    String::from_utf8(salida.stdout).unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn no_abre_archivos_ni_red() {
    for accion in [
        "abrir", "claves", "listar", "escribir", "tcp", "udp", "unix",
    ] {
        assert_eq!(resultado(accion), "PermissionDenied", "{accion}");
    }
}

#[test]
fn no_ejecuta_nada() {
    assert_ne!(resultado("ejecutar"), "pudo");
}

#[test]
fn pedir_dos_gigas_lo_termina() {
    let salida = ensayar("memoria");
    assert!(!salida.status.success());
    assert!(salida.stdout.is_empty());
}
