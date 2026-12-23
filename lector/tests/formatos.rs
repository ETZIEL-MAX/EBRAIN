//! Corre el programa de verdad con archivos inventados.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

struct Leido(Value);

impl Leido {
    fn partes(&self) -> &[Value] {
        self.0["partes"].as_array().unwrap()
    }

    fn texto(&self, parte: usize) -> &str {
        self.partes()[parte]["texto"].as_str().unwrap()
    }

    fn todo(&self) -> String {
        let textos = self.partes().iter().map(|p| p["texto"].as_str().unwrap());
        textos.collect::<Vec<_>>().join("\n")
    }

    /// La primera parte que dice eso.
    fn donde(&self, texto: &str) -> &Value {
        let parte = self
            .partes()
            .iter()
            .find(|p| p["texto"].as_str().unwrap().contains(texto));
        &parte.unwrap_or_else(|| panic!("no está «{texto}» en {}", self.0))["ubicacion"]
    }
}

fn leer_bytes(bytes: &[u8], extension: Option<&str>) -> Leido {
    let mut proceso = Command::new(env!("CARGO_BIN_EXE_cerebro-lector"))
        .args(extension)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    proceso.stdin.take().unwrap().write_all(bytes).unwrap();
    let salida = proceso.wait_with_output().unwrap();
    assert!(salida.status.success(), "{:?}", salida.status);
    Leido(serde_json::from_slice(&salida.stdout).unwrap())
}

fn leer(nombre: &str) -> Leido {
    let ruta = format!("{}/tests/muestras/{nombre}", env!("CARGO_MANIFEST_DIR"));
    let extension = nombre.rsplit_once('.').map(|(_, extension)| extension);
    leer_bytes(&std::fs::read(ruta).unwrap(), extension)
}

#[test]
fn un_pdf_dice_su_pagina() {
    let pdf = leer("cotizacion.pdf");
    assert_eq!(pdf.0["tipo"], "application/pdf");
    assert_eq!(pdf.0["falla"], Value::Null);
    assert_eq!(pdf.0["incompleto"], false);
    assert_eq!(pdf.partes().len(), 3);
    assert_eq!(pdf.partes()[1]["ubicacion"], json!({ "pagina": 2 }));
    assert!(pdf.texto(1).contains("señalización y pingüinos"));
}

#[test]
fn una_pagina_escaneada_deja_el_pdf_incompleto() {
    let pdf = leer("mixto.pdf");
    assert_eq!(pdf.partes().len(), 1);
    assert_eq!(pdf.0["incompleto"], true);
    assert_eq!(pdf.0["falla"], Value::Null);
}

#[test]
fn word_con_su_tabla() {
    let word = leer("contrato.docx").todo();
    assert!(word.contains("tubería de acero en 5 días hábiles"));
    assert!(word.contains("1,250.50"));
}

#[test]
fn una_presentacion_trae_las_notas_del_orador() {
    let laminas = leer("junta.pptx");
    assert_eq!(
        laminas.partes()[1]["ubicacion"],
        json!({ "diapositiva": 2 })
    );
    assert!(laminas.texto(0).contains("año fiscal"));
    assert!(laminas.texto(0).ends_with("\nNotas: Nota del orador 1"));
}

#[test]
fn excel_dice_hoja_y_fila() {
    let libro = leer("compras.xlsx");
    let ultima = libro.partes().last().unwrap();
    assert_eq!(ultima["ubicacion"], json!({ "hoja": "Nóminas", "fila": 2 }));
    assert_eq!(ultima["texto"], "Empleado: Mariana Quiroz | Sueldo: 48250");
    assert_eq!(
        libro.donde("Proveedor: Proveedor 1 |"),
        &json!({ "hoja": "Compras 2026", "fila": 2 })
    );
    // Ninguna fila queda partida entre dos partes, y todas llevan sus encabezados.
    for renglon in libro.todo().lines().filter(|r| r.contains("Proveedor")) {
        assert!(renglon.starts_with("Fecha: 2026-"), "{renglon}");
    }
    assert!(
        libro
            .partes()
            .iter()
            .all(|p| p["texto"].as_str().unwrap().chars().count() <= 1800)
    );
}

#[test]
fn la_fila_es_la_que_se_ve_en_excel() {
    let libro = leer("movida.xlsx");
    assert_eq!(libro.partes().len(), 1);
    assert_eq!(
        libro.partes()[0]["ubicacion"],
        json!({ "hoja": "Movida", "fila": 4 })
    );
    assert_eq!(
        libro.texto(0),
        "Producto: Codo | Alta: 2026-05-06 | Precio: 85.5\nProducto: Tubo | Precio: 1250"
    );
}

#[test]
fn csv_de_excel_en_espanol() {
    let ventas = leer("ventas.csv");
    assert_eq!(ventas.0["tipo"], "text/csv");
    assert_eq!(ventas.partes()[0]["ubicacion"], json!({ "fila": 2 }));
    assert_eq!(
        ventas.texto(0),
        "Cliente: Peña y Compañía | Importe: 1500.50\nCliente: López; Hijos | Importe: 200"
    );
}

#[test]
fn una_factura_se_lee_con_sus_datos() {
    let factura = leer("factura.xml").todo();
    for dato in [
        "Factura A 77 del 2026-11-03",
        "Emisor: ACEROS DEL NORTE (RFC ANO010203AB1)",
        "Receptor: ESCUELA KEMPER URGATE (RFC EKU9003173C9)",
        "Total: 1160.00 MXN",
        "2 × Tubo de acero 2 pulgadas, a 500.00: 1000.00",
    ] {
        assert!(factura.contains(dato), "falta «{dato}» en:\n{factura}");
    }
    assert!(leer("notas.xml").todo().contains("Tornillo"));
}

#[test]
fn un_correo_y_una_pagina() {
    let correo = leer("correo.eml");
    assert_eq!(correo.0["tipo"], "message/rfc822");
    assert!(correo.todo().contains("pedido 778 de tubería"));
    assert!(correo.todo().contains("ana@ejemplo.mx"));
    assert!(correo.todo().contains("Pedido de acero"));

    let pagina = leer("pagina.html");
    assert!(pagina.todo().contains("Política de viáticos"));
    assert!(!pagina.todo().contains("malo()"));
}

#[test]
fn un_comprimido_dice_de_que_archivo_es_cada_parte() {
    let varios = leer("varios.zip");
    assert_eq!(varios.partes()[0]["ubicacion"], json!({}));
    assert_eq!(
        varios.texto(0),
        "Contiene:\ncarpeta/contrato.docx\ncarpeta/cotizacion.pdf"
    );
    assert_eq!(
        varios.donde("Cotización página 3"),
        &json!({ "archivo": "carpeta/cotizacion.pdf", "pagina": 3 })
    );
    assert_eq!(
        leer("dentro.zip").donde("días hábiles"),
        &json!({ "archivo": "otro/varios.zip/carpeta/contrato.docx" })
    );
}

#[test]
fn lo_malo_de_un_comprimido_no_estorba_a_lo_demas() {
    let mes = leer("facturas.zip");
    assert_eq!(
        mes.donde("Emisor: ACEROS DEL NORTE"),
        &json!({ "archivo": "noviembre/A77.xml" })
    );
    assert!(mes.texto(0).contains("noviembre/roto.pdf"));
    assert_eq!(mes.0["incompleto"], true);
    assert_eq!(mes.0["falla"], Value::Null);
}

#[test]
fn los_comprimidos_tienen_limites() {
    let profundo = leer("profundo.zip");
    assert!(!profundo.todo().contains("días hábiles"));
    assert_eq!(profundo.0["incompleto"], true);

    let bomba = leer("bomba.zip");
    assert_eq!(bomba.0["incompleto"], true);
    assert_eq!(bomba.partes().len(), 1, "solo la lista de lo que trae");
}

#[test]
fn dice_por_que_no_pudo() {
    for (muestra, falla) in [
        ("roto.pdf", "danado"),
        ("con_clave.pdf", "con_clave"),
        ("escaneado.pdf", "escaneado"),
        ("foto.png", "escaneado"),
    ] {
        let leido = leer(muestra);
        assert_eq!(leido.0["falla"], falla, "{muestra}");
        assert!(leido.partes().is_empty(), "{muestra}");
    }
    let raro = leer_bytes(b"AC1032\x00\x01\x02\xff\xfe", Some("dwg"));
    assert_eq!(raro.0["falla"], "sin_lector");
    let desconocido = leer_bytes(&[0, 159, 146, 150, 0, 1, 2, 3], None);
    assert_eq!(desconocido.0["falla"], "sin_lector");
}

#[test]
fn la_extension_no_contradice_al_contenido() {
    let bytes = include_bytes!("muestras/cotizacion.pdf");
    assert_eq!(leer_bytes(bytes, Some("csv")).0["tipo"], "application/pdf");
    let texto = leer_bytes("Hola, año nuevo".as_bytes(), Some("pdf"));
    assert_eq!(texto.0["tipo"], "text/plain");
    assert_eq!(texto.texto(0), "Hola, año nuevo");
}

#[test]
fn un_texto_enorme_se_corta() {
    let texto = "Renglón de prueba.\n".repeat(700_000);
    let leido = leer_bytes(texto.as_bytes(), None);
    assert_eq!(leido.0["incompleto"], true);
    let bytes: usize = leido
        .partes()
        .iter()
        .map(|p| p["texto"].as_str().unwrap().len())
        .sum();
    assert!((9_000_000..=10 * 1024 * 1024).contains(&bytes), "{bytes}");
}

#[test]
fn dice_su_version() {
    let salida = Command::new(env!("CARGO_BIN_EXE_cerebro-lector"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(salida.stdout).unwrap().trim(), "1");
}
