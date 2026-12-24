//! Lo que entra al cerebro y quién decide dónde queda.

mod comun;

use std::collections::BTreeSet;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use cerebro::administracion::Administracion;
use cerebro::api;
use cerebro::busqueda::buscar;
use cerebro::contexto::Contexto;
use cerebro::documentos::{
    ErrorAccion, ErrorSubida, Estado, EstadoLectura, NOTA_MAXIMA, Subida, a_papelera,
    cambiar_areas, confirmar, restaurar,
};
use cerebro::originales::Originales;
use cerebro::sesion::{ErrorSesion, Sesion, TipoSujeto};
use comun::{
    BasePrueba, Empresa, base_de_prueba, dar_area, dar_tokens, sesion, subir_archivo, subir_texto,
};
use futures_util::future::join_all;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const TEXTO: &[u8] = "Lista de precios del catálogo.".as_bytes();

async fn empresa(b: &BasePrueba) -> Empresa {
    let empresa = comun::empresa(b).await;
    dar_tokens(b).await;
    empresa
}

async fn persona(b: &BasePrueba, nombre: &str, area: Uuid, rol: &str) -> Uuid {
    let id = comun::persona(b, nombre, area, rol).await;
    dar_tokens(b).await;
    id
}

async fn ia(b: &BasePrueba, nombre: &str, externa: bool) -> Uuid {
    let id = comun::ia(b, nombre, externa, &[]).await;
    dar_tokens(b).await;
    id
}

fn sesion_de_ia(sujeto: Uuid) -> Sesion {
    Sesion {
        tipo: TipoSujeto::Ia,
        ..sesion(sujeto)
    }
}

/// Estado, áreas y si tiene fecha de borrado, como están en la base.
async fn como_esta(b: &BasePrueba, documento: Uuid) -> (String, BTreeSet<Uuid>, bool) {
    let (estado, borrado): (String, bool) =
        sqlx::query_as("SELECT estado, borrado_en IS NOT NULL FROM documentos WHERE id = $1")
            .bind(documento)
            .fetch_one(&b.propietario)
            .await
            .unwrap();
    let areas: Vec<Uuid> =
        sqlx::query_scalar("SELECT area_id FROM documento_areas WHERE documento_id = $1")
            .bind(documento)
            .fetch_all(&b.propietario)
            .await
            .unwrap();
    (estado, areas.into_iter().collect(), borrado)
}

fn queda<const N: usize>(estado: &str, areas: [Uuid; N]) -> (String, BTreeSet<Uuid>, bool) {
    (estado.to_owned(), areas.into(), estado == "papelera")
}

async fn cuantos_documentos(b: &BasePrueba) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM documentos")
        .fetch_one(&b.propietario)
        .await
        .unwrap()
}

/// Los fragmentos en orden; el 0 es la ficha del archivo.
async fn fragmentos(b: &BasePrueba, documento: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT texto FROM fragmentos WHERE documento_id = $1 ORDER BY orden")
        .bind(documento)
        .fetch_all(&b.propietario)
        .await
        .unwrap()
}

async fn texto_de(b: &BasePrueba, subida: Result<Subida, ErrorSubida>) -> String {
    fragmentos(b, subida.unwrap().documento).await[1..].concat()
}

fn archivos_en(carpeta: &Path) -> Vec<PathBuf> {
    let mut encontrados = Vec::new();
    for entrada in std::fs::read_dir(carpeta).unwrap() {
        let ruta = entrada.unwrap().path();
        if ruta.is_dir() {
            encontrados.extend(archivos_en(&ruta));
        } else {
            encontrados.push(ruta);
        }
    }
    encontrados
}

macro_rules! falla {
    ($resultado:expr, $error:pat) => {
        let resultado = $resultado;
        assert!(
            matches!(resultado, Err($error)),
            "se esperaba {}: {resultado:?}",
            stringify!($error)
        );
    };
}

// Subir

#[tokio::test]
async fn responsable_de_una_sola_area_publica_en_ella() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();

    let subida = subir_texto(&c, &sesion(e.ana_ventas), "Lista", TEXTO, None)
        .await
        .unwrap();

    assert_eq!(subida.estado, Estado::Listo);
    assert!(!subida.repetido);
    let esperado = queda("listo", [e.ventas]);
    assert_eq!(como_esta(&b, subida.documento).await, esperado);
}

#[tokio::test]
async fn responsable_de_varias_areas_publica_solo_en_la_que_elige() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_area(&b, e.ana_ventas, e.compras, "responsable").await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);

    let sin_elegir = subir_texto(&c, &ana, "Uno", b"uno", None).await.unwrap();
    let elegida = subir_texto(&c, &ana, "Dos", b"dos", Some(e.compras))
        .await
        .unwrap();

    assert_eq!(sin_elegir.estado, Estado::PorRevisar);
    let esperado = queda("por_revisar", []);
    assert_eq!(como_esta(&b, sin_elegir.documento).await, esperado);
    assert_eq!(elegida.estado, Estado::Listo);
    let esperado = queda("listo", [e.compras]);
    assert_eq!(como_esta(&b, elegida.documento).await, esperado);
}

#[tokio::test]
async fn el_dueno_publica_en_el_area_que_elige() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let dueno = sesion(e.dueno);

    for (texto, area, estado) in [
        ("uno", Some(e.compras), queda("listo", [e.compras])),
        ("dos", None, queda("por_revisar", [])),
        ("tres", Some(Uuid::new_v4()), queda("por_revisar", [])),
    ] {
        let subida = subir_texto(&c, &dueno, "Nota", texto.as_bytes(), area)
            .await
            .unwrap();
        assert_eq!(como_esta(&b, subida.documento).await, estado, "{texto}");
        assert_eq!(subida.estado == Estado::Listo, estado.0 == "listo");
    }
}

#[tokio::test]
async fn lector_sube_pero_no_publica() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    // Responsable en compras, pero en ventas solo lee.
    let mixto = persona(&b, "mixto", e.compras, "responsable").await;
    dar_area(&b, mixto, e.ventas, "lector").await;

    for (sujeto, texto, area) in [
        (e.luis_ventas, "uno", None),
        (e.luis_ventas, "dos", Some(e.ventas)),
        (mixto, "tres", Some(e.ventas)),
    ] {
        let subida = subir_texto(&c, &sesion(sujeto), "Nota", texto.as_bytes(), area)
            .await
            .unwrap();
        assert_eq!(subida.estado, Estado::PorRevisar);
        falla!(
            confirmar(&c, &sesion(sujeto), subida.documento, &[e.ventas]).await,
            ErrorAccion::SinPermiso
        );
        let esperado = queda("por_revisar", []);
        assert_eq!(como_esta(&b, subida.documento).await, esperado, "{texto}");
    }
}

#[tokio::test]
async fn un_area_ajena_y_una_inexistente_dan_lo_mismo_al_subir() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();

    for (texto, area) in [("uno", e.compras), ("dos", Uuid::new_v4())] {
        let subida = subir_texto(
            &c,
            &sesion(e.ana_ventas),
            "Nota",
            texto.as_bytes(),
            Some(area),
        )
        .await
        .unwrap();
        // Tampoco se publica en el área propia: no es la que pidió.
        assert_eq!(subida.estado, Estado::PorRevisar);
        let esperado = queda("por_revisar", []);
        assert_eq!(como_esta(&b, subida.documento).await, esperado);
    }
}

#[tokio::test]
async fn subir_exige_permiso_de_subir() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let antes = cuantos_documentos(&b).await;

    for base in [sesion(e.dueno), sesion_de_ia(e.ia_ventas)] {
        let sin_permiso = Sesion {
            puede_subir: false,
            ..base
        };
        falla!(
            subir_texto(&c, &sin_permiso, "Lista", TEXTO, None).await,
            ErrorSubida::Sesion(ErrorSesion::SinPermiso)
        );
    }

    assert_eq!(cuantos_documentos(&b).await, antes);
    assert!(archivos_en(&b.carpeta.0).is_empty());
}

/// Dos áreas suben lo mismo: ninguna se entera de la otra y ambas pueden verlo.
#[tokio::test]
async fn repetido_solo_si_ya_puede_verlo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let [ana, beto, luis] = [e.ana_ventas, e.beto_compras, e.luis_ventas].map(sesion);

    // Uno que nadie más ve porque está por revisar.
    let de_luis = subir_texto(&c, &luis, "Lista", TEXTO, None).await.unwrap();
    let a = subir_texto(&c, &ana, "Lista", TEXTO, None).await.unwrap();
    let d = subir_texto(&c, &beto, "Lista", TEXTO, None).await.unwrap();
    for (subida, estado) in [
        (&de_luis, Estado::PorRevisar),
        (&a, Estado::Listo),
        (&d, Estado::Listo),
    ] {
        assert!(!subida.repetido);
        assert_eq!(subida.estado, estado);
    }
    let distintos = BTreeSet::from([de_luis.documento, a.documento, d.documento]);
    assert_eq!(distintos.len(), 3);

    let antes = cuantos_documentos(&b).await;
    // El dueño ve los tres y Luis dos: se prefiere uno publicado.
    for quien in [&ana, &luis, &sesion(e.dueno)] {
        let otra_vez = subir_texto(&c, quien, "Otro título", TEXTO, None)
            .await
            .unwrap();
        assert!(otra_vez.repetido);
        assert_eq!(otra_vez.documento, a.documento);
        assert_eq!(otra_vez.estado, Estado::Listo);
    }
    assert_eq!(cuantos_documentos(&b).await, antes);
}

/// Lo que alguien dejó por revisar no se traga una subida oficial, ni se publica con ella.
#[tokio::test]
async fn lo_que_otro_dejo_por_revisar_no_cuenta_como_repetido() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let [ia, dueno] = [sesion_de_ia(e.ia_ventas), sesion(e.dueno)];
    let falsa = subir_texto(&c, &ia, "Título falso", TEXTO, None)
        .await
        .unwrap();

    // El dueño sí ve lo de la IA.
    for area in [None, Some(e.ventas)] {
        let oficial = subir_texto(&c, &dueno, "Lista", TEXTO, area).await.unwrap();
        assert!(!oficial.repetido);
        assert_ne!(oficial.documento, falsa.documento);
        assert!(fragmentos(&b, oficial.documento).await[0].starts_with("Lista\n"));
    }

    assert_eq!(
        como_esta(&b, falsa.documento).await,
        queda("por_revisar", [])
    );
    assert!(fragmentos(&b, falsa.documento).await[0].starts_with("Título falso\n"));
}

#[tokio::test]
async fn repetido_se_mide_en_el_area_a_la_que_va() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    dar_area(&b, e.ana_ventas, e.compras, "responsable").await;
    dar_area(&b, e.luis_ventas, e.compras, "lector").await;
    let [ana, luis] = [e.ana_ventas, e.luis_ventas].map(sesion);
    let subir = async |quien, area| subir_texto(&c, quien, "Lista", TEXTO, area).await.unwrap();

    let en_ventas = subir(&ana, Some(e.ventas)).await;
    // A quien solo lee le pasa igual: lo de ventas no responde por compras.
    let de_luis = subir(&luis, Some(e.compras)).await;
    assert!(!de_luis.repetido);
    assert_eq!(de_luis.estado, Estado::PorRevisar);
    let en_compras = subir(&ana, Some(e.compras)).await;
    assert!(!en_compras.repetido);
    assert_eq!(en_compras.estado, Estado::Listo);
    let esperado = queda("listo", [e.compras]);
    assert_eq!(como_esta(&b, en_compras.documento).await, esperado);

    let antes = cuantos_documentos(&b).await;
    for (quien, area, documento) in [
        (&ana, Some(e.ventas), en_ventas.documento),
        (&ana, Some(e.compras), en_compras.documento),
        (&ana, None, en_ventas.documento),
        (&luis, Some(e.compras), en_compras.documento),
        (&sesion(e.dueno), Some(e.compras), en_compras.documento),
    ] {
        let otra_vez = subir(quien, area).await;
        assert!(otra_vez.repetido);
        assert_eq!(otra_vez.documento, documento);
    }
    assert_eq!(cuantos_documentos(&b).await, antes);
}

#[tokio::test]
async fn repetir_lo_propio_por_revisar_no_lo_duplica() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ia = sesion_de_ia(e.ia_ventas);
    let primera = subir_texto(&c, &ia, "Nota", TEXTO, None).await.unwrap();

    // El área pedida no se guarda, así que otra copia no diría nada nuevo.
    for area in [None, Some(e.ventas), Some(e.compras), Some(Uuid::new_v4())] {
        let otra_vez = subir_texto(&c, &ia, "Nota", TEXTO, area).await.unwrap();
        assert!(otra_vez.repetido);
        assert_eq!(otra_vez.documento, primera.documento);
        assert_eq!(otra_vez.estado, Estado::PorRevisar);
    }
}

/// Ana ve el plan por ventas. Que también esté en compras no se lo dice la respuesta.
#[tokio::test]
async fn repetido_no_dice_en_que_otras_areas_esta() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let [ana, dueno] = [e.ana_ventas, e.dueno].map(sesion);

    for (texto, area) in [("uno", e.compras), ("dos", Uuid::new_v4())] {
        let texto = texto.as_bytes();
        let subida = subir_texto(&c, &dueno, "Plan", texto, Some(e.ventas))
            .await
            .unwrap();
        cambiar_areas(&c, &dueno, subida.documento, &[e.ventas, e.compras])
            .await
            .unwrap();

        let de_ana = subir_texto(&c, &ana, "Plan", texto, Some(area))
            .await
            .unwrap();

        assert!(!de_ana.repetido);
        assert_eq!(de_ana.estado, Estado::PorRevisar);
    }
}

#[tokio::test]
async fn una_copia_que_no_se_ve_no_cuenta_como_repetida() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    // Es parte de nóminas, pero por ser externa no ve lo que hay ahí.
    let externa = ia(&b, "externa", true).await;
    dar_area(&b, externa, e.nominas, "lector").await;
    subir_texto(&c, &sesion(e.dueno), "Nota", TEXTO, Some(e.nominas))
        .await
        .unwrap();

    // Luis no pide área ni tiene dónde publicar: cuenta todo lo publicado que él vea.
    for (quien, area) in [
        (sesion(e.luis_ventas), None),
        (sesion_de_ia(externa), Some(e.nominas)),
    ] {
        let subida = subir_texto(&c, &quien, "Nota", TEXTO, area).await.unwrap();
        assert!(!subida.repetido);
        assert_eq!(subida.estado, Estado::PorRevisar);
    }
}

/// La IA conserva el área asignada, pero la persona a cuyo nombre está ya no la tiene.
#[tokio::test]
async fn subir_con_ia_ligada_no_publica_en_area_que_la_persona_perdio() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let suya = comun::ia_de(&b, "suya", false, e.luis_ventas, &[e.ventas]).await;
    dar_tokens(&b).await;
    let suya = sesion_de_ia(suya);
    let publicada = subir_texto(&c, &sesion(e.ana_ventas), "Precios", TEXTO, Some(e.ventas))
        .await
        .unwrap();
    for area in [Some(e.ventas), None] {
        let subida = subir_texto(&c, &suya, "Precios", TEXTO, area)
            .await
            .unwrap();
        assert!(subida.repetido);
        assert_eq!(subida.documento, publicada.documento);
    }

    sqlx::query("DELETE FROM sujeto_areas WHERE sujeto_id = $1")
        .bind(e.luis_ventas)
        .execute(&b.propietario)
        .await
        .unwrap();

    // Ni se publica ni se le dice que ya existía.
    let subida = subir_texto(&c, &suya, "Precios", TEXTO, Some(e.ventas))
        .await
        .unwrap();
    assert!(!subida.repetido);
    assert_eq!(
        como_esta(&b, subida.documento).await,
        queda("por_revisar", [])
    );
}

#[tokio::test]
async fn lo_que_esta_en_la_papelera_no_cuenta_como_repetido() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let [ana, dueno] = [e.ana_ventas, e.dueno].map(sesion);
    let a = subir_texto(&c, &ana, "Lista", TEXTO, None).await.unwrap();
    a_papelera(&c, &ana, a.documento).await.unwrap();

    // El dueño sí ve la papelera.
    for quien in [&dueno, &ana] {
        let nueva = subir_texto(&c, quien, "Lista", TEXTO, None).await.unwrap();
        assert!(!nueva.repetido);
        assert_ne!(nueva.documento, a.documento);
    }
}

/// Vale para una versión que ya fue reemplazada: devolverla perdería lo que se sube.
#[tokio::test]
async fn una_version_vieja_no_cuenta_como_repetido() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);
    let a = subir_texto(&c, &ana, "Lista", TEXTO, None).await.unwrap();
    sqlx::query("UPDATE versiones SET vigente = false WHERE documento_id = $1")
        .bind(a.documento)
        .execute(&b.propietario)
        .await
        .unwrap();

    let nueva = subir_texto(&c, &ana, "Lista", TEXTO, None).await.unwrap();

    assert!(!nueva.repetido);
}

#[tokio::test]
async fn subir_lo_mismo_a_la_vez_no_falla() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let sesiones = [e.ana_ventas, e.beto_compras, e.luis_ventas, e.dueno].map(sesion);

    let subidas = join_all(
        sesiones
            .iter()
            .cycle()
            .take(12)
            .map(|quien| subir_texto(&c, quien, "Lista", TEXTO, None)),
    )
    .await;

    for subida in subidas {
        subida.unwrap();
    }
    assert_eq!(archivos_en(&b.carpeta.0).len(), 1);
}

// Contenido

#[tokio::test]
async fn el_texto_conserva_sus_acentos() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);
    let subir = async |bytes: &[u8]| subir_texto(&c, &ana, "Nota", bytes, None).await;

    assert_eq!(
        texto_de(&b, subir("nómina".as_bytes()).await).await,
        "nómina"
    );
    // Windows-1252, como guardaba el Bloc de notas antiguo.
    assert_eq!(texto_de(&b, subir(b"n\xf3mina").await).await, "nómina");
    assert_eq!(
        texto_de(&b, subir(b"\x93a\xf1o\x94 \x80 5").await).await,
        "“año” € 5"
    );
    // Con la marca que agrega el Bloc de notas al guardar en UTF-8.
    assert_eq!(
        texto_de(&b, subir(b"\xef\xbb\xbfn\xc3\xb3mina").await).await,
        "nómina"
    );
    // Con esa marca, pero guardado después por un programa antiguo.
    assert_eq!(
        texto_de(&b, subir(b"\xef\xbb\xbfa\xf1o: n\xf3mina").await).await,
        "año: nómina"
    );
    // Cinco valores no son nada en Windows-1252; se conservan como caracteres de control.
    assert_eq!(
        texto_de(&b, subir(b"\xf1\x81\x8d\x8f\x90\x9d").await).await,
        "ñ\u{81}\u{8d}\u{8f}\u{90}\u{9d}"
    );
    // «Unicode» en el Bloc de notas es UTF-16.
    for (marca, a_bytes) in [
        ([0xff, 0xfe], u16::to_le_bytes as fn(u16) -> [u8; 2]),
        ([0xfe, 0xff], u16::to_be_bytes),
    ] {
        let mut bytes = marca.to_vec();
        bytes.extend("nómina 🙂".encode_utf16().flat_map(a_bytes));
        assert_eq!(texto_de(&b, subir(&bytes).await).await, "nómina 🙂");
        falla!(subir(&marca).await, ErrorSubida::Vacio);
    }
}

#[tokio::test]
async fn un_pdf_ya_no_se_rechaza() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);

    for bytes in [
        &b"a\0b"[..],
        // UTF-16 con un carácter nulo, y UTF-32.
        b"\xff\xfea\0\0\0",
        b"\xff\xfe\0\0a\0\0\0",
        b"%PDF-1.7\nsolo texto",
        b"PK\x03\x04 Office o ZIP",
        b"PK\x05\x06 ZIP sin archivos",
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff\xe0 JPEG",
        b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1 Office antiguo",
        b"GIF89a",
        b"\x1f\x8b\x08 gzip",
        b"7z\xbc\xaf\x27\x1c",
        b"Rar!\x1a\x07",
        b"{\\rtf1 hola}",
    ] {
        let subida = subir_texto(&c, &ana, "Archivo", bytes, None).await.unwrap();
        assert_eq!(subida.lectura, EstadoLectura::Pendiente, "{bytes:?}");
        assert_eq!(subida.estado, Estado::Listo);
        assert_eq!(en_la_cola(&b, subida.documento).await, (true, None));
        // Mientras no se lea, solo tiene su ficha.
        assert_eq!(fragmentos(&b, subida.documento).await.len(), 1);

        let otra_vez = subir_texto(&c, &ana, "Archivo", bytes, None).await.unwrap();
        assert_eq!(otra_vez.documento, subida.documento);
        assert!(otra_vez.repetido);
        assert_eq!(otra_vez.lectura, EstadoLectura::Pendiente);
    }
    assert_eq!(archivos_en(&b.carpeta.0).len(), 14);
}

/// Si está en la cola para leerse, y con qué extensión.
async fn en_la_cola(b: &BasePrueba, documento: Uuid) -> (bool, Option<String>) {
    sqlx::query_as("SELECT lectura = 'pendiente', extension FROM versiones WHERE documento_id = $1")
        .bind(documento)
        .fetch_one(&b.propietario)
        .await
        .unwrap()
}

#[tokio::test]
async fn el_texto_con_formato_va_a_la_cola() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);

    for (nombre, texto, extension) in [
        (Some("ventas.csv"), "mes,total\nenero,5", Some("csv")),
        (Some("Correo.EML"), "From: a@b.mx\n\nHola", Some("eml")),
        (Some("pagina.html"), "<p>Hola", Some("html")),
        (Some("sin extension"), "<!DOCTYPE html><p>Hola 2", None),
        (None, "\u{feff}<?xml version=\"1.0\"?><a/>", None),
        (None, "\n <HTML><p>Hola 3", None),
    ] {
        let subida = subir_archivo(&c, &ana, "Archivo", nombre, texto.as_bytes(), None).await;
        let cola = en_la_cola(&b, subida.unwrap().documento).await;
        assert_eq!(cola, (true, extension.map(str::to_owned)), "{texto}");
    }
    // Más grande que una nota.
    let grande = vec![b'a'; NOTA_MAXIMA + 1];
    let subida = subir_archivo(&c, &ana, "Registro", Some("a.log"), &grande, None).await;
    assert_eq!(subida.unwrap().lectura, EstadoLectura::Pendiente);
}

#[tokio::test]
async fn una_nota_sigue_igual() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);

    for (nombre, texto, ficha) in [
        (None, "Uno", "Nota\nNota de texto, subida el "),
        // Lo que dice de sí mismo no cambia que sea una nota.
        (
            Some("precios.md"),
            "Dos",
            "Nota\nArchivo precios.md, subido el ",
        ),
        (
            Some(" \u{200e} "),
            "Tres",
            "Nota\nNota de texto, subida el ",
        ),
    ] {
        let subida = subir_archivo(&c, &ana, "Nota", nombre, texto.as_bytes(), None)
            .await
            .unwrap();
        assert_eq!(subida.lectura, EstadoLectura::Lista);
        let guardado = fragmentos(&b, subida.documento).await;
        assert!(guardado[0].starts_with(ficha), "{}", guardado[0]);
        assert_eq!(guardado[1..], [texto]);
    }
}

#[tokio::test]
async fn se_encuentra_por_nombre_antes_de_leerse() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    // Windows agrega caracteres invisibles al copiar una ruta.
    let nombre = "\u{202a}C:\\Mis cosas\\Propuesta_Zafiro-2026.v2.pdf";

    let subida = subir_archivo(
        &c,
        &sesion(e.ana_ventas),
        "Doc",
        Some(nombre),
        b"%PDF-",
        None,
    )
    .await
    .unwrap();

    let ficha = fragmentos(&b, subida.documento).await.remove(0);
    assert!(
        ficha.starts_with("Doc\nArchivo Propuesta_Zafiro-2026.v2.pdf, subido el "),
        "{ficha}"
    );
    assert!(!ficha.contains("cosas"), "{ficha}");
    assert_eq!(
        en_la_cola(&b, subida.documento).await,
        (true, Some("pdf".to_owned()))
    );
    for consulta in ["zafiro", "propuesta 2026", "Propuesta_Zafiro-2026.v2.pdf"] {
        let encontrado = buscar(&c, &sesion(e.luis_ventas), consulta).await.unwrap();
        assert_eq!(encontrado.fichas.len(), 1, "{consulta}");
        assert_eq!(encontrado.fichas[0].documento, subida.documento);
        let ajeno = buscar(&c, &sesion(e.beto_compras), consulta).await.unwrap();
        assert!(ajeno.fichas.is_empty(), "{consulta}");
    }
}

#[tokio::test]
async fn pasarse_del_maximo_da_413_y_no_deja_nada() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    b.config.tamano_maximo_mb = NonZeroU16::new(2).unwrap();
    let antes = cuantos_documentos(&b).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas, true).await;
    let ruta = "/api/documentos?titulo=Lista&nombre=lista.csv";
    let muy_grande = error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "El archivo pasa del límite de 2 MB.",
    );
    let trozos = |cuantos| {
        let trozos = (0..cuantos).map(|_| Ok::<_, std::io::Error>(vec![b'a'; 512 * 1024]));
        Body::from_stream(futures_util::stream::iter(trozos))
    };

    assert_eq!(
        ana.post(ruta, vec![b'a'; 2 * 1024 * 1024 + 1]).await,
        muy_grande
    );
    // Sin tamaño anunciado, el límite se aplica al ir recibiendo.
    assert_eq!(ana.post(ruta, trozos(5)).await, muy_grande);
    assert_eq!(cuantos_documentos(&b).await, antes);
    assert!(archivos_en(&b.carpeta.0).is_empty());

    let (codigo, cuerpo) = ana.post(ruta, trozos(4)).await;
    assert_eq!(codigo, StatusCode::CREATED);
    assert_eq!(cuerpo["lectura"], "pendiente");
}

#[tokio::test]
async fn lo_vacio_no_entra() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);
    let antes = cuantos_documentos(&b).await;
    let subir = async |bytes: &[u8]| subir_texto(&c, &ana, "Nota", bytes, None).await;

    for vacio in [&b""[..], b"  \n", b"\t\r\n", b"\xef\xbb\xbf \n"] {
        falla!(subir(vacio).await, ErrorSubida::Vacio);
    }

    assert_eq!(cuantos_documentos(&b).await, antes);
    assert!(archivos_en(&b.carpeta.0).is_empty());
}

#[tokio::test]
async fn la_fecha_del_primer_fragmento_es_la_local() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let mut c = b.contexto();
    let mut fechas = Vec::new();

    // Entre estas dos hay 26 horas: nunca están en el mismo día.
    for zona in ["Etc/GMT+12", "Pacific/Kiritimati"] {
        c.zona_horaria = zona.to_owned();
        let subida = subir_texto(&c, &sesion(e.dueno), "Nota", zona.as_bytes(), None)
            .await
            .unwrap();
        let esperada: String =
            sqlx::query_scalar("SELECT to_char(now() AT TIME ZONE $1, 'YYYY-MM-DD')")
                .bind(zona)
                .fetch_one(&b.propietario)
                .await
                .unwrap();
        let primero = fragmentos(&b, subida.documento).await[0].clone();
        assert!(primero.contains(&esperada), "{zona}: {primero}");
        fechas.push(esperada);
    }

    assert_ne!(fechas[0], fechas[1]);
}

/// Si buscar una copia ajena costara más, el tiempo diría que existe.
#[tokio::test]
async fn una_copia_ajena_no_da_mas_trabajo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ajena = b"ajena".to_vec();
    sqlx::query("UPDATE versiones SET huella = $1 WHERE documento_id = $2")
        .bind(&ajena)
        .bind(e.factura.id)
        .execute(&b.propietario)
        .await
        .unwrap();
    let mut trabajos = Vec::new();

    for huella in [ajena, b"nueva".to_vec()] {
        // Solo un administrador puede activar la cuenta de llamadas.
        let mut conexion = b.administrador().await;
        sqlx::raw_sql("SET track_functions = 'all'; SET ROLE cerebro_app; BEGIN;")
            .execute(&mut conexion)
            .await
            .unwrap();
        sqlx::query("SELECT set_config('cerebro.sujeto', $1, true)")
            .bind(e.luis_ventas.to_string())
            .execute(&mut conexion)
            .await
            .unwrap();
        let repetido: Option<Uuid> =
            sqlx::query_scalar("SELECT documento FROM documento_repetido($1, NULL)")
                .bind(huella)
                .fetch_optional(&mut conexion)
                .await
                .unwrap();
        assert_eq!(repetido, None);
        let llamadas: Vec<(String, i64)> = sqlx::query_as(
            "SELECT funcname::text, calls FROM pg_stat_xact_user_functions ORDER BY funcname",
        )
        .fetch_all(&mut conexion)
        .await
        .unwrap();
        assert!(llamadas.contains(&("docs_visibles".to_owned(), 1)));
        trabajos.push(llamadas);
    }

    assert_eq!(trabajos[0], trabajos[1]);
}

#[tokio::test]
async fn el_titulo_se_revisa() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);

    let largo = "ñ".repeat(201);
    for titulo in [
        "",
        "  ",
        "a\nb",
        "a\u{0}b",
        "a\u{9b}b",
        "a\u{2028}b",
        "a\u{2029}b",
        "a\u{200b}b",
        "factura\u{202e}fdp.txt",
        "\u{2800}",
        "\u{3164}",
        &largo,
    ] {
        falla!(
            subir_texto(&c, &ana, titulo, TEXTO, None).await,
            ErrorSubida::Titulo
        );
    }

    let justo = format!(" {} ", "ñ".repeat(200));
    let subida = subir_texto(&c, &ana, &justo, TEXTO, None).await.unwrap();
    let guardado: String = sqlx::query_scalar("SELECT titulo FROM documentos WHERE id = $1")
        .bind(subida.documento)
        .fetch_one(&b.propietario)
        .await
        .unwrap();
    assert_eq!(guardado, "ñ".repeat(200));
}

#[tokio::test]
async fn el_primer_fragmento_describe_el_archivo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();

    let subida = subir_texto(&c, &sesion(e.ana_ventas), " Lista ", TEXTO, None)
        .await
        .unwrap();

    let hoy: String = sqlx::query_scalar(
        "SELECT to_char(creado AT TIME ZONE $2, 'YYYY-MM-DD') FROM documentos WHERE id = $1",
    )
    .bind(subida.documento)
    .bind(&c.zona_horaria)
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert_eq!(
        fragmentos(&b, subida.documento).await,
        [
            format!("Lista\nNota de texto, subida el {hoy} por ana_ventas"),
            "Lista de precios del catálogo.".to_owned(),
        ]
    );
}

#[tokio::test]
async fn una_nota_larga_se_guarda_completa_y_en_orden() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let texto: String = (0..2000)
        .map(|n| format!("Renglón {n} de la bitácora.\n\n"))
        .collect();

    let subida = subir_texto(
        &c,
        &sesion(e.ana_ventas),
        "Bitácora",
        texto.as_bytes(),
        None,
    )
    .await
    .unwrap();

    let guardados = fragmentos(&b, subida.documento).await;
    assert!(guardados.len() > 20, "{}", guardados.len());
    assert_eq!(guardados[1..].concat(), texto);
    let (numero, tipo, lectura, vigente, tamano): (i32, String, String, bool, i64) =
        sqlx::query_as(
            "SELECT numero, tipo_mime, lectura, vigente, tamano FROM versiones
             WHERE documento_id = $1",
        )
        .bind(subida.documento)
        .fetch_one(&b.propietario)
        .await
        .unwrap();
    assert_eq!(
        (numero, tipo.as_str(), lectura.as_str(), vigente),
        (1, "text/plain", "lista", true)
    );
    assert_eq!(tamano, i64::try_from(texto.len()).unwrap());
}

// Originales

#[tokio::test]
async fn titulo_con_ruta_no_sale_de_la_carpeta() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    // Un nivel más adentro, para poder ver si algo se escapa.
    let datos = b.carpeta.0.join("a").join("b");
    let c = Contexto {
        originales: Originales::en(&datos),
        ..b.contexto()
    };
    let antes = archivos_en(&b.carpeta.0);

    for (titulo, texto) in [
        ("../../x", &b"uno\xf1"[..]),
        ("..\\..\\x", b"dos"),
        ("/x", b"tres"),
        ("C:\\x", b"cuatro"),
    ] {
        let subida = subir_texto(&c, &sesion(e.ana_ventas), titulo, texto, None)
            .await
            .unwrap();
        let (huella, ruta): (Vec<u8>, String) =
            sqlx::query_as("SELECT huella, ruta_relativa FROM versiones WHERE documento_id = $1")
                .bind(subida.documento)
                .fetch_one(&b.propietario)
                .await
                .unwrap();
        assert_eq!(huella, Sha256::digest(texto).to_vec());
        let nombre: String = huella.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(ruta, format!("{}/{nombre}", &nombre[..2]));
        // Se guarda tal como llegó, sin convertir.
        let guardado = std::fs::read(datos.join("originales").join(ruta)).unwrap();
        assert_eq!(guardado, texto);
    }

    let nuevos = archivos_en(&b.carpeta.0);
    assert_eq!(nuevos.len(), antes.len() + 4);
    for ruta in nuevos {
        assert!(ruta.starts_with(datos.join("originales")), "{ruta:?}");
    }
}

#[tokio::test]
async fn sin_original_no_hay_documento() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let antes = cuantos_documentos(&b).await;
    let ocupado = b.carpeta.0.join("originales");
    std::fs::write(ocupado, "un archivo donde va la carpeta").unwrap();

    falla!(
        subir_texto(&c, &sesion(e.ana_ventas), "Lista", TEXTO, None).await,
        ErrorSubida::Archivo(_)
    );

    assert_eq!(cuantos_documentos(&b).await, antes);
}

#[tokio::test]
async fn si_la_base_falla_a_la_mitad_no_queda_nada() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let antes = cuantos_documentos(&b).await;
    // Falla en el último fragmento, con el documento y la versión ya agregados.
    sqlx::query("ALTER TABLE fragmentos ADD CHECK (texto NOT LIKE '%FIN%')")
        .execute(&b.propietario)
        .await
        .unwrap();
    let texto = format!("{}FIN", "Renglón.\n".repeat(1000));

    falla!(
        subir_texto(&c, &sesion(e.ana_ventas), "Nota", texto.as_bytes(), None).await,
        ErrorSubida::Base(_)
    );

    let quedaron: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM versiones), (SELECT count(*) FROM documento_areas)",
    )
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert_eq!(cuantos_documentos(&b).await, antes);
    assert_eq!(quedaron, (4, 5));
    // El original se queda: otra subida del mismo contenido puede estar usándolo.
    assert_eq!(archivos_en(&b.carpeta.0).len(), 1);
}

// Confirmar

#[tokio::test]
async fn confirmar_lo_hace_el_dueno_o_quien_subio_si_es_responsable() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let [ana, dueno] = [e.ana_ventas, e.dueno].map(sesion);
    dar_area(&b, e.ana_ventas, e.nominas, "lector").await;

    // Elige un área inexistente para que quede por revisar.
    let subir = async |quien: &Sesion, texto: &str| {
        subir_texto(&c, quien, "Nota", texto.as_bytes(), Some(Uuid::new_v4()))
            .await
            .unwrap()
            .documento
    };
    let nota = subir(&ana, "uno").await;

    // De todas las áreas pedidas, no solo de alguna; y no dice cuáles existen.
    for areas in [
        &[e.compras][..],
        &[e.nominas],
        &[e.ventas, e.compras],
        &[e.ventas, e.nominas],
        &[e.ventas, Uuid::new_v4()],
    ] {
        falla!(
            confirmar(&c, &ana, nota, areas).await,
            ErrorAccion::SinPermiso
        );
    }
    falla!(confirmar(&c, &ana, nota, &[]).await, ErrorAccion::SinAreas);
    assert_eq!(como_esta(&b, nota).await, queda("por_revisar", []));
    confirmar(&c, &ana, nota, &[e.ventas, e.ventas])
        .await
        .unwrap();
    assert_eq!(como_esta(&b, nota).await, queda("listo", [e.ventas]));

    let de_la_ia = subir(&sesion_de_ia(e.ia_ventas), "dos").await;
    falla!(
        confirmar(&c, &dueno, de_la_ia, &[]).await,
        ErrorAccion::SinAreas
    );
    falla!(
        confirmar(&c, &dueno, de_la_ia, &[e.ventas, Uuid::new_v4()]).await,
        ErrorAccion::AreaInexistente
    );
    assert_eq!(como_esta(&b, de_la_ia).await, queda("por_revisar", []));
    confirmar(&c, &dueno, de_la_ia, &[e.ventas, e.compras])
        .await
        .unwrap();
    let esperado = queda("listo", [e.ventas, e.compras]);
    assert_eq!(como_esta(&b, de_la_ia).await, esperado);
}

/// Quien subió algo no puede moverlo de área ni recuperarlo volviendo a confirmar.
#[tokio::test]
async fn confirmar_no_reetiqueta_ni_restaura() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    dar_area(&b, e.ana_ventas, e.compras, "responsable").await;
    let [ana, dueno] = [e.ana_ventas, e.dueno].map(sesion);
    let documento = e.cotizacion.id;

    for quien in [&ana, &dueno] {
        falla!(
            confirmar(&c, quien, documento, &[e.compras]).await,
            ErrorAccion::EstadoIncorrecto
        );
        assert_eq!(como_esta(&b, documento).await, queda("listo", [e.ventas]));
    }

    a_papelera(&c, &ana, documento).await.unwrap();
    falla!(
        confirmar(&c, &ana, documento, &[e.compras]).await,
        ErrorAccion::NoEncontrado
    );
    falla!(
        confirmar(&c, &dueno, documento, &[e.compras]).await,
        ErrorAccion::EstadoIncorrecto
    );
    assert_eq!(
        como_esta(&b, documento).await,
        queda("papelera", [e.ventas])
    );
}

// Cambiar áreas

#[tokio::test]
async fn solo_el_dueno_cambia_areas_y_reemplaza_la_lista() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    dar_area(&b, e.ana_ventas, e.compras, "responsable").await;
    let dueno = sesion(e.dueno);
    let documento = e.plan.id;
    let original = queda("listo", [e.ventas, e.nominas]);

    // Ana lo ve y es responsable del área pedida.
    falla!(
        cambiar_areas(&c, &sesion(e.ana_ventas), documento, &[e.compras]).await,
        ErrorAccion::SinPermiso
    );
    falla!(
        cambiar_areas(&c, &sesion(e.ana_ventas), e.cotizacion.id, &[e.compras]).await,
        ErrorAccion::SinPermiso
    );
    falla!(
        cambiar_areas(&c, &dueno, documento, &[]).await,
        ErrorAccion::SinAreas
    );
    falla!(
        cambiar_areas(&c, &dueno, documento, &[e.compras, Uuid::new_v4()]).await,
        ErrorAccion::AreaInexistente
    );
    assert_eq!(como_esta(&b, documento).await, original);

    cambiar_areas(&c, &dueno, documento, &[e.compras, e.nominas])
        .await
        .unwrap();

    let esperado = queda("listo", [e.compras, e.nominas]);
    assert_eq!(como_esta(&b, documento).await, esperado);
}

#[tokio::test]
async fn solo_se_cambian_areas_de_lo_publicado() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let dueno = sesion(e.dueno);
    let nota = subir_texto(&c, &sesion(e.luis_ventas), "Nota", TEXTO, None)
        .await
        .unwrap()
        .documento;
    a_papelera(&c, &dueno, e.cotizacion.id).await.unwrap();

    for (documento, estado) in [
        (nota, queda("por_revisar", [])),
        (e.cotizacion.id, queda("papelera", [e.ventas])),
    ] {
        falla!(
            cambiar_areas(&c, &dueno, documento, &[e.compras]).await,
            ErrorAccion::EstadoIncorrecto
        );
        assert_eq!(como_esta(&b, documento).await, estado);
    }
}

#[tokio::test]
async fn hay_un_maximo_de_areas_por_documento() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let dueno = sesion(e.dueno);
    let nota = subir_texto(&c, &dueno, "Nota", TEXTO, None)
        .await
        .unwrap()
        .documento;
    let justas = vec![e.ventas; 100];
    let demasiadas = vec![e.ventas; 101];

    falla!(
        confirmar(&c, &dueno, nota, &demasiadas).await,
        ErrorAccion::DemasiadasAreas
    );
    confirmar(&c, &dueno, nota, &justas).await.unwrap();
    falla!(
        cambiar_areas(&c, &dueno, nota, &demasiadas).await,
        ErrorAccion::DemasiadasAreas
    );
    cambiar_areas(&c, &dueno, nota, &justas).await.unwrap();
}

// Papelera

#[tokio::test]
async fn a_la_papelera_el_dueno_o_el_responsable_de_todas_sus_areas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let [ana, luis, dueno] = [e.ana_ventas, e.luis_ventas, e.dueno].map(sesion);

    // El plan también es de nóminas, que no es de Ana.
    falla!(
        a_papelera(&c, &ana, e.plan.id).await,
        ErrorAccion::SinPermiso
    );
    falla!(
        a_papelera(&c, &luis, e.cotizacion.id).await,
        ErrorAccion::SinPermiso
    );
    assert_eq!(
        como_esta(&b, e.plan.id).await,
        queda("listo", [e.ventas, e.nominas])
    );

    a_papelera(&c, &ana, e.cotizacion.id).await.unwrap();
    let esperado = queda("papelera", [e.ventas]);
    assert_eq!(como_esta(&b, e.cotizacion.id).await, esperado);
    // Ya no lo ve, así que para Ana no existe.
    falla!(
        a_papelera(&c, &ana, e.cotizacion.id).await,
        ErrorAccion::NoEncontrado
    );
    falla!(
        a_papelera(&c, &dueno, e.cotizacion.id).await,
        ErrorAccion::EstadoIncorrecto
    );

    dar_area(&b, e.ana_ventas, e.nominas, "responsable").await;
    a_papelera(&c, &ana, e.plan.id).await.unwrap();
    let esperado = queda("papelera", [e.ventas, e.nominas]);
    assert_eq!(como_esta(&b, e.plan.id).await, esperado);

    a_papelera(&c, &dueno, e.factura.id).await.unwrap();
    assert_eq!(como_esta(&b, e.factura.id).await.0, "papelera");
}

#[tokio::test]
async fn por_revisar_lo_descarta_quien_lo_subio_o_el_dueno() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let [ana, luis, dueno] = [e.ana_ventas, e.luis_ventas, e.dueno].map(sesion);

    for (autor, quien) in [
        (&luis, &luis),
        (&luis, &dueno),
        (&sesion_de_ia(e.ia_ventas), &dueno),
    ] {
        let nota = subir_texto(&c, autor, "Nota", TEXTO, None)
            .await
            .unwrap()
            .documento;
        falla!(a_papelera(&c, &ana, nota).await, ErrorAccion::NoEncontrado);
        assert_eq!(como_esta(&b, nota).await, queda("por_revisar", []));

        a_papelera(&c, quien, nota).await.unwrap();
        assert_eq!(como_esta(&b, nota).await, queda("papelera", []));
    }
}

// Restaurar

#[tokio::test]
async fn solo_el_dueno_restaura_y_queda_como_estaba() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let [ana, dueno] = [e.ana_ventas, e.dueno].map(sesion);

    // Publicado: Ana lo ve pero no puede; el dueño puede, pero no hay qué restaurar.
    falla!(
        restaurar(&c, &ana, e.cotizacion.id).await,
        ErrorAccion::SinPermiso
    );
    falla!(
        restaurar(&c, &dueno, e.cotizacion.id).await,
        ErrorAccion::EstadoIncorrecto
    );

    let nota = subir_texto(&c, &sesion(e.luis_ventas), "Nota", TEXTO, None)
        .await
        .unwrap()
        .documento;
    for (documento, estado) in [
        (e.plan.id, queda("listo", [e.ventas, e.nominas])),
        (nota, queda("por_revisar", [])),
    ] {
        assert_eq!(como_esta(&b, documento).await, estado);
        a_papelera(&c, &dueno, documento).await.unwrap();
        falla!(
            restaurar(&c, &ana, documento).await,
            ErrorAccion::NoEncontrado
        );
        assert_eq!(como_esta(&b, documento).await.0, "papelera");

        restaurar(&c, &dueno, documento).await.unwrap();
        assert_eq!(como_esta(&b, documento).await, estado);
    }
}

/// Lo que el dueño movió a un área más cerrada no vuelve a la anterior por la papelera.
#[tokio::test]
async fn restaurar_no_deja_que_quien_subio_elija_otra_area() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let [ana, dueno] = [e.ana_ventas, e.dueno].map(sesion);
    let documento = e.cotizacion.id;
    cambiar_areas(&c, &dueno, documento, &[e.nominas])
        .await
        .unwrap();
    a_papelera(&c, &dueno, documento).await.unwrap();
    restaurar(&c, &dueno, documento).await.unwrap();

    falla!(
        confirmar(&c, &ana, documento, &[e.ventas]).await,
        ErrorAccion::NoEncontrado
    );

    assert_eq!(como_esta(&b, documento).await, queda("listo", [e.nominas]));
}

// Para todas las acciones

const ACCIONES: [&str; 4] = ["confirmar", "areas", "papelera", "restaurar"];

async fn actuar(
    c: &Contexto,
    sesion: &Sesion,
    accion: &str,
    documento: Uuid,
    areas: &[Uuid],
) -> Result<(), ErrorAccion> {
    match accion {
        "confirmar" => confirmar(c, sesion, documento, areas).await,
        "areas" => cambiar_areas(c, sesion, documento, areas).await,
        "papelera" => a_papelera(c, sesion, documento).await,
        "restaurar" => restaurar(c, sesion, documento).await,
        otra => panic!("acción desconocida: {otra}"),
    }
}

/// Aunque figure como responsable: el rol no basta.
#[tokio::test]
async fn una_ia_responsable_sube_pero_no_decide() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let externa = ia(&b, "externa", true).await;
    let local = ia(&b, "local", false).await;

    for sujeto in [externa, local] {
        dar_area(&b, sujeto, e.ventas, "responsable").await;
        let sesion = sesion_de_ia(sujeto);
        let mut propias = Vec::new();
        for area in [None, Some(e.ventas)] {
            let texto = format!("{sujeto} {area:?}");
            let subida = subir_texto(&c, &sesion, "Nota", texto.as_bytes(), area)
                .await
                .unwrap();
            assert_eq!(subida.estado, Estado::PorRevisar);
            propias.push((subida.documento, queda("por_revisar", [])));
        }
        propias.push((e.cotizacion.id, queda("listo", [e.ventas])));

        for (documento, estado) in propias {
            for accion in ACCIONES {
                falla!(
                    actuar(&c, &sesion, accion, documento, &[e.ventas]).await,
                    ErrorAccion::SinPermiso
                );
                assert_eq!(como_esta(&b, documento).await, estado, "{accion}");
            }
        }
    }
}

#[tokio::test]
async fn lo_ajeno_y_lo_inexistente_dan_el_mismo_error() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let nota_de_luis = subir_texto(&c, &sesion(e.luis_ventas), "Nota", TEXTO, None)
        .await
        .unwrap()
        .documento;
    a_papelera(&c, &sesion(e.dueno), e.plan.id).await.unwrap();

    for quien in [sesion(e.ana_ventas), sesion_de_ia(e.ia_ventas)] {
        for documento in [e.factura.id, nota_de_luis, e.plan.id, Uuid::new_v4()] {
            for accion in ACCIONES {
                for areas in [&[][..], &[e.ventas], &[e.compras]] {
                    falla!(
                        actuar(&c, &quien, accion, documento, areas).await,
                        ErrorAccion::NoEncontrado
                    );
                }
            }
        }
    }
    falla!(
        a_papelera(&c, &sesion(e.dueno), Uuid::new_v4()).await,
        ErrorAccion::NoEncontrado
    );
    assert_eq!(como_esta(&b, e.factura.id).await.0, "listo");
    assert_eq!(como_esta(&b, nota_de_luis).await.0, "por_revisar");
}

/// La acción espera a la que va en curso y decide con lo que esta dejó.
#[tokio::test]
async fn una_accion_espera_a_la_que_va_en_curso() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    dar_area(&b, e.ana_ventas, e.compras, "responsable").await;
    let ana = sesion(e.ana_ventas);
    let nota = subir_texto(&c, &ana, "Nota", TEXTO, None)
        .await
        .unwrap()
        .documento;

    // Alguien lo publica en compras mientras Ana confirma en ventas.
    let mut otra = b.propietario.begin().await.unwrap();
    sqlx::query("UPDATE documentos SET estado = 'listo' WHERE id = $1")
        .bind(nota)
        .execute(&mut *otra)
        .await
        .unwrap();
    sqlx::query("INSERT INTO documento_areas (documento_id, area_id) VALUES ($1, $2)")
        .bind(nota)
        .bind(e.compras)
        .execute(&mut *otra)
        .await
        .unwrap();
    let terminar = async {
        esperar_bloqueo(&b.propietario).await;
        otra.commit().await.unwrap();
    };
    let areas = [e.ventas];
    let (resultado, ()) = tokio::join!(confirmar(&c, &ana, nota, &areas), terminar);

    falla!(resultado, ErrorAccion::EstadoIncorrecto);
    assert_eq!(como_esta(&b, nota).await, queda("listo", [e.compras]));

    // Alguien lo manda a la papelera: para Ana deja de existir.
    let mut otra = b.propietario.begin().await.unwrap();
    sqlx::query("UPDATE documentos SET estado = 'papelera', borrado_en = now() WHERE id = $1")
        .bind(nota)
        .execute(&mut *otra)
        .await
        .unwrap();
    let terminar = async {
        esperar_bloqueo(&b.propietario).await;
        otra.commit().await.unwrap();
    };
    let (resultado, ()) = tokio::join!(a_papelera(&c, &ana, nota), terminar);

    falla!(resultado, ErrorAccion::NoEncontrado);
}

/// Vuelve cuando alguna conexión de la aplicación espera a otra.
async fn esperar_bloqueo(reserva: &PgPool) {
    for _ in 0..250 {
        let espera: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT FROM pg_stat_activity
                 WHERE datname = current_database() AND usename = 'cerebro_app'
                   AND cardinality(pg_blocking_pids(pid)) > 0)",
        )
        .fetch_one(reserva)
        .await
        .unwrap();
        if espera {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("nadie esperó");
}

/// Un documento ajeno que alguien está cambiando no hace esperar: la demora diría que existe.
#[tokio::test]
async fn lo_ajeno_no_hace_esperar() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let mut otra = b.propietario.begin().await.unwrap();
    sqlx::query("SELECT FROM documentos WHERE id = $1 FOR UPDATE")
        .bind(e.factura.id)
        .execute(&mut *otra)
        .await
        .unwrap();

    for accion in ACCIONES {
        let resultado = tokio::time::timeout(
            Duration::from_secs(5),
            actuar(&c, &sesion(e.ana_ventas), accion, e.factura.id, &[e.ventas]),
        )
        .await
        .expect("se quedó esperando");
        falla!(resultado, ErrorAccion::NoEncontrado);
    }
}

// API

struct Cliente {
    contexto: Contexto,
    token: String,
}

impl Cliente {
    async fn nuevo(b: &BasePrueba, sujeto: Uuid, puede_subir: bool) -> Self {
        let admin = Administracion::conectar(&b.config).await.unwrap();
        Self {
            contexto: b.contexto(),
            token: admin
                .crear_token(sujeto, 1, puede_subir)
                .await
                .unwrap()
                .texto,
        }
    }

    async fn post(&self, ruta: &str, cuerpo: impl Into<Body>) -> (StatusCode, Value) {
        let peticion = Request::post(ruta)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(cuerpo.into())
            .unwrap();
        responder(&self.contexto, peticion).await
    }

    async fn accion(&self, accion: &str, documento: Uuid, areas: &[Uuid]) -> (StatusCode, Value) {
        let cuerpo = match accion {
            "confirmar" | "areas" => json!({ "areas": areas }).to_string(),
            _ => String::new(),
        };
        self.post(&format!("/api/documentos/{documento}/{accion}"), cuerpo)
            .await
    }
}

async fn responder(c: &Contexto, peticion: Request<Body>) -> (StatusCode, Value) {
    let respuesta = api::rutas(c.clone()).oneshot(peticion).await.unwrap();
    let codigo = respuesta.status();
    let cuerpo = to_bytes(respuesta.into_body(), 4096).await.unwrap();
    let cuerpo = if cuerpo.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&cuerpo).unwrap()
    };
    (codigo, cuerpo)
}

fn error(codigo: StatusCode, mensaje: &str) -> (StatusCode, Value) {
    (codigo, json!({ "error": mensaje }))
}

#[tokio::test]
async fn la_api_sube_notas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas, true).await;
    let ruta = "/api/documentos?titulo=Lista%20de%20a%C3%B1o";

    let (codigo, primera) = ana.post(ruta, TEXTO).await;
    assert_eq!(codigo, StatusCode::CREATED);
    let id: Uuid = primera["documento"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        primera,
        json!({ "documento": id, "estado": "listo", "repetido": false, "lectura": "lista" })
    );
    let fragmento = fragmentos(&b, id).await[0].clone();
    assert!(fragmento.starts_with("Lista de año\n"), "{fragmento}");

    assert_eq!(
        ana.post(ruta, TEXTO).await,
        (
            StatusCode::OK,
            json!({ "documento": id, "estado": "listo", "repetido": true, "lectura": "lista" })
        )
    );

    // Un área ajena y una inexistente: misma respuesta, salvo el documento.
    for (area, texto) in [(e.compras, "uno"), (Uuid::new_v4(), "dos")] {
        let (codigo, mut cuerpo) = ana.post(&format!("{ruta}&area={area}"), texto).await;
        assert_eq!(codigo, StatusCode::CREATED);
        cuerpo["documento"] = Value::Null;
        assert_eq!(
            cuerpo,
            json!({ "documento": null, "estado": "por_revisar", "repetido": false, "lectura": "lista" })
        );
    }
}

#[tokio::test]
async fn la_api_explica_por_que_no_acepta_una_nota() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas, true).await;
    let sin_permiso = Cliente::nuevo(&b, e.ana_ventas, false).await;
    let ruta = "/api/documentos?titulo=Lista";
    let titulo_malo = error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "El título no puede estar vacío, pasar de 200 caracteres ni tener saltos de línea o \
         caracteres invisibles.",
    );
    let mal_escrita = error(StatusCode::BAD_REQUEST, "La petición está mal escrita.");

    assert_eq!(
        ana.post(ruta, " \n").await,
        error(StatusCode::UNPROCESSABLE_ENTITY, "El archivo está vacío.")
    );
    assert_eq!(ana.post("/api/documentos", TEXTO).await, titulo_malo);
    assert_eq!(
        ana.post("/api/documentos?titulo=%0A", TEXTO).await,
        titulo_malo
    );
    assert_eq!(
        ana.post(&format!("{ruta}&area=ventas"), TEXTO).await,
        mal_escrita
    );
    assert_eq!(
        sin_permiso.post(ruta, TEXTO).await,
        error(StatusCode::FORBIDDEN, "No tienes permiso para hacer eso.")
    );

    let sin_token = Request::post(ruta).body(Body::from(TEXTO)).unwrap();
    assert_eq!(
        responder(&ana.contexto, sin_token).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn la_api_acepta_hasta_10_mb() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas, true).await;
    let renglon = "Renglón de una bitácora muy larga.\n";
    let mut texto = renglon.repeat(NOTA_MAXIMA / renglon.len());
    texto.extend(std::iter::repeat_n('.', NOTA_MAXIMA - texto.len()));

    let (codigo, subida) = ana
        .post("/api/documentos?titulo=Bit%C3%A1cora", texto.clone())
        .await;

    assert_eq!(codigo, StatusCode::CREATED, "{subida}");
    let id = subida["documento"].as_str().unwrap().parse().unwrap();
    assert!(fragmentos(&b, id).await[1..].concat() == texto);
}

/// Quien no puede subir recibe el 403 sin que se lea el archivo.
#[tokio::test]
async fn sin_permiso_no_se_lee_el_archivo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let sin_permiso = Cliente::nuevo(&b, e.ana_ventas, false).await;

    let nunca = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
    let respuesta = tokio::time::timeout(
        Duration::from_secs(10),
        sin_permiso.post("/api/documentos?titulo=Lista", Body::from_stream(nunca)),
    )
    .await
    .expect("esperó el archivo");

    assert_eq!(respuesta.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn la_api_cambia_estados_y_areas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let dueno = Cliente::nuevo(&b, e.dueno, true).await;
    let luis = Cliente::nuevo(&b, e.luis_ventas, true).await;
    let hecho = (StatusCode::NO_CONTENT, Value::Null);
    let (_, nota) = luis.post("/api/documentos?titulo=Nota", TEXTO).await;
    let nota: Uuid = nota["documento"].as_str().unwrap().parse().unwrap();

    for (accion, areas, estado) in [
        ("confirmar", vec![e.ventas], queda("listo", [e.ventas])),
        ("areas", vec![e.compras], queda("listo", [e.compras])),
        ("papelera", vec![], queda("papelera", [e.compras])),
        ("restaurar", vec![], queda("listo", [e.compras])),
    ] {
        assert_eq!(dueno.accion(accion, nota, &areas).await, hecho, "{accion}");
        assert_eq!(como_esta(&b, nota).await, estado, "{accion}");
    }
}

/// Un token sin «puede subir» es de solo lectura. No dice si el documento existe.
#[tokio::test]
async fn un_token_de_solo_lectura_no_cambia_nada() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let dueno = Cliente::nuevo(&b, e.dueno, false).await;
    let prohibido = error(StatusCode::FORBIDDEN, "No tienes permiso para hacer eso.");

    for accion in ACCIONES {
        for documento in [e.cotizacion.id, Uuid::new_v4()] {
            let respuesta = dueno.accion(accion, documento, &[e.compras]).await;
            assert_eq!(respuesta, prohibido, "{accion}");
        }
    }

    let esperado = queda("listo", [e.ventas]);
    assert_eq!(como_esta(&b, e.cotizacion.id).await, esperado);
}

/// Un cuerpo que, justo antes de llegar, ejecuta esa orden en la base.
fn cuerpo_tras(b: &BasePrueba, orden: &'static str, bytes: Vec<u8>) -> Body {
    let propietario = b.propietario.clone();
    Body::from_stream(futures_util::stream::once(async move {
        sqlx::query(orden).execute(&propietario).await.unwrap();
        Ok::<_, std::io::Error>(bytes)
    }))
}

/// El token se comprueba al recibir la petición y otra vez al ejecutarla.
#[tokio::test]
async fn lo_que_cambia_mientras_llega_el_cuerpo_cuenta() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let antes = cuantos_documentos(&b).await;
    let sin_sesion = error(StatusCode::UNAUTHORIZED, "El token falta o no es válido.");
    let prohibido = error(StatusCode::FORBIDDEN, "No tienes permiso para hacer eso.");

    for (orden, esperada) in [
        ("UPDATE tokens SET revocado = true", &sin_sesion),
        ("UPDATE tokens SET vence = now()", &sin_sesion),
        ("UPDATE tokens SET puede_subir = false", &prohibido),
    ] {
        let subida = Cliente::nuevo(&b, e.ana_ventas, true).await;
        let cuerpo = cuerpo_tras(&b, orden, TEXTO.to_vec());
        let respuesta = subida.post("/api/documentos?titulo=Nota", cuerpo).await;
        assert_eq!(&respuesta, esperada, "{orden}");

        for (accion, documento) in [("areas", e.cotizacion.id), ("confirmar", Uuid::new_v4())] {
            let dueno = Cliente::nuevo(&b, e.dueno, true).await;
            let cuerpo = json!({ "areas": [e.compras] }).to_string().into_bytes();
            let respuesta = dueno
                .post(
                    &format!("/api/documentos/{documento}/{accion}"),
                    cuerpo_tras(&b, orden, cuerpo),
                )
                .await;
            assert_eq!(&respuesta, esperada, "{accion}: {orden}");
        }
    }

    assert_eq!(cuantos_documentos(&b).await, antes);
    let esperado = queda("listo", [e.ventas]);
    assert_eq!(como_esta(&b, e.cotizacion.id).await, esperado);
}

#[tokio::test]
async fn la_api_distingue_ajeno_prohibido_y_a_destiempo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas, true).await;
    let dueno = Cliente::nuevo(&b, e.dueno, true).await;
    let areas = [e.compras];
    let no_existe = error(StatusCode::NOT_FOUND, "No se encontró.");

    for accion in ACCIONES {
        for documento in [e.factura.id, Uuid::new_v4()] {
            assert_eq!(ana.accion(accion, documento, &areas).await, no_existe);
        }
        let mal_escrito = ana
            .post(
                &format!("/api/documentos/x/{accion}"),
                r#"{"areas":[]}"#.to_owned(),
            )
            .await;
        assert_eq!(mal_escrito, no_existe, "{accion}");
    }

    let prohibido = error(StatusCode::FORBIDDEN, "No tienes permiso para hacer eso.");
    for accion in ["areas", "restaurar"] {
        let respuesta = ana.accion(accion, e.cotizacion.id, &areas).await;
        assert_eq!(respuesta, prohibido, "{accion}");
    }
    let a_destiempo = error(
        StatusCode::CONFLICT,
        "El documento no está en un estado que permita hacer eso.",
    );
    for accion in ["confirmar", "restaurar"] {
        let respuesta = dueno.accion(accion, e.cotizacion.id, &areas).await;
        assert_eq!(respuesta, a_destiempo, "{accion}");
    }

    let areas_ruta = format!("/api/documentos/{}/areas", e.cotizacion.id);
    assert_eq!(
        dueno.post(&areas_ruta, r#"{"areas":[]}"#).await,
        error(StatusCode::UNPROCESSABLE_ENTITY, "Elige al menos un área.")
    );
    assert_eq!(
        dueno
            .accion("areas", e.cotizacion.id, &[Uuid::new_v4()])
            .await,
        error(StatusCode::UNPROCESSABLE_ENTITY, "Esa área no existe.")
    );
    let sin_tipo = Request::post(&areas_ruta)
        .header(header::AUTHORIZATION, format!("Bearer {}", dueno.token))
        .body(Body::from(r#"{"areas":[]}"#))
        .unwrap();
    assert_eq!(
        responder(&dueno.contexto, sin_tipo).await,
        error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Falta la cabecera «Content-Type: application/json»."
        )
    );
    for cuantas in [101, 1000] {
        let demasiadas = vec![e.compras; cuantas];
        assert_eq!(
            dueno.accion("areas", e.cotizacion.id, &demasiadas).await,
            error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Elige como máximo 100 áreas."
            )
        );
    }
    for cuerpo in ["", "{}", "no es json", r#"{"areas":["ventas"]}"#] {
        assert_eq!(
            dueno.post(&areas_ruta, cuerpo).await,
            error(StatusCode::BAD_REQUEST, "La petición está mal escrita."),
            "{cuerpo}"
        );
    }
    let esperado = queda("listo", [e.ventas]);
    assert_eq!(como_esta(&b, e.cotizacion.id).await, esperado);
}
