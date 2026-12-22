//! Encontrar lo que se puede ver, y nada más, gastando pocos tokens.

mod comun;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use cerebro::administracion::Administracion;
use cerebro::api;
use cerebro::busqueda::{ErrorBusqueda, Ficha, abrir_fragmento, buscar, tokens_aprox};
use cerebro::contexto::Contexto;
use cerebro::db::Bases;
use cerebro::documentos::{a_papelera, subir_texto};
use cerebro::sesion::ErrorSesion;
use comun::{BasePrueba, Empresa, base_de_prueba, dar_tokens, sesion};
use futures_util::future::join_all;
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tower::ServiceExt;
use uuid::Uuid;

const FICHAS: usize = 10;
const TOKENS_BUSQUEDA: usize = 1500;
const TOKENS_FRAGMENTO: usize = 800;
const EXTRACTO: usize = 240;

async fn empresa(b: &BasePrueba) -> Empresa {
    let empresa = comun::empresa(b).await;
    dar_tokens(b).await;
    empresa
}

async fn encontrar(c: &Contexto, sujeto: Uuid, consulta: &str) -> Vec<Ficha> {
    buscar(c, &sesion(sujeto), consulta).await.unwrap()
}

async fn titulos(c: &Contexto, sujeto: Uuid, consulta: &str) -> Vec<String> {
    let fichas = encontrar(c, sujeto, consulta).await;
    fichas.into_iter().map(|f| f.titulo).collect()
}

/// Sube una nota. Ana la publica en ventas, Beto en compras y los demás la dejan por revisar.
async fn nota(c: &Contexto, sujeto: Uuid, titulo: &str, texto: &str) -> Uuid {
    subir_texto(c, &sesion(sujeto), titulo, texto.as_bytes(), None)
        .await
        .unwrap()
        .documento
}

/// Publica en un área muchas notas iguales, salvo por el número al final del título, con un
/// fragmento cada una. La 1 es la más nueva.
async fn sembrar(b: &BasePrueba, area: Uuid, cuantas: i32, titulo: &str, texto: &str) {
    sqlx::query(
        "WITH nuevos AS (
             SELECT i, gen_random_uuid() AS doc, gen_random_uuid() AS ver
             FROM generate_series(1, $2) i),
         d AS (INSERT INTO documentos (id, titulo, clase, estado, subido_por, creado)
               SELECT doc, $3 || i, 'archivo', 'listo', (SELECT id FROM sujetos WHERE es_dueno),
                      now() - i * interval '1 minute'
               FROM nuevos),
         a AS (INSERT INTO documento_areas SELECT doc, $1 FROM nuevos),
         v AS (INSERT INTO versiones (id, documento_id, numero, huella, tipo_mime, tamano,
                                      ruta_relativa, lectura, vigente)
               SELECT ver, doc, 1, '', 'text/plain', 1, 'x', 'lista', true FROM nuevos)
         INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         SELECT gen_random_uuid(), ver, doc, 1, '{\"renglon\": 1}', $4 FROM nuevos",
    )
    .bind(area)
    .bind(cuantas)
    .bind(titulo)
    .bind(texto)
    .execute(&b.propietario)
    .await
    .unwrap();
}

async fn fragmento_de(b: &BasePrueba, documento: Uuid, orden: i32) -> Uuid {
    sqlx::query_scalar("SELECT id FROM fragmentos WHERE documento_id = $1 AND orden = $2")
        .bind(documento)
        .bind(orden)
        .fetch_one(&b.propietario)
        .await
        .unwrap()
}

// Qué encuentra

#[tokio::test]
async fn encuentra_sin_acentos() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    // El orden tampoco debe depender de cómo se escriba lo que se busca.
    for (escritas, consultas) in [
        (
            ["nómina", "NOMINA", "NÓMINA"],
            ["nomina", "NÓMINA", "nómina", "Nomina", "  nóminas "],
        ),
        (
            ["antigüedad", "ANTIGUEDAD", "ANTIGÜEDAD"],
            [
                "antiguedad",
                "ANTIGÜEDAD",
                "antigüedad",
                "Antiguedad",
                " Antigüedad ",
            ],
        ),
    ] {
        for escrita in escritas {
            nota(&c, e.ana_ventas, "Nota", &format!("La {escrita}")).await;
        }

        let esperadas = encontrar(&c, e.ana_ventas, consultas[0]).await;

        assert_eq!(esperadas.len(), 3);
        for consulta in consultas {
            let fichas = encontrar(&c, e.ana_ventas, consulta).await;
            assert_eq!(fichas, esperadas, "{consulta}");
        }
    }
}

#[tokio::test]
async fn facturacion_con_acento_encuentra_facturaciones() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.ana_ventas, "Uno", "Van dos facturaciones atrasadas").await;

    let fichas = encontrar(&c, e.ana_ventas, "facturación").await;

    assert_eq!(fichas.len(), 1);
    assert_eq!(fichas[0].extracto, "Van dos facturaciones atrasadas");
}

#[tokio::test]
async fn encuentra_por_titulo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let documento = nota(&c, e.ana_ventas, "Contrato Zafiro", "Sin más datos.").await;
    let ficha = fragmento_de(&b, documento, 0).await;
    let hoy: String = sqlx::query_scalar("SELECT to_char(now() AT TIME ZONE $1, 'YYYY-MM-DD')")
        .bind(&c.zona_horaria)
        .fetch_one(&b.propietario)
        .await
        .unwrap();

    assert_eq!(
        encontrar(&c, e.ana_ventas, "zafiro").await,
        [Ficha {
            fragmento: ficha,
            documento,
            titulo: "Contrato Zafiro".to_owned(),
            ubicacion: "ficha".to_owned(),
            extracto: format!("Contrato Zafiro Nota de texto, subida el {hoy} por ana_ventas"),
            fecha: hoy,
        }]
    );
}

#[tokio::test]
async fn con_varias_palabras_exige_todas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.ana_ventas, "Uno", "zafiro azul").await;
    nota(&c, e.ana_ventas, "Dos", "zafiro rojo").await;

    assert_eq!(titulos(&c, e.ana_ventas, "azul zafiro").await, ["Uno"]);
    assert_eq!(titulos(&c, e.ana_ventas, "\"zafiro rojo\"").await, ["Dos"]);
    assert_eq!(titulos(&c, e.ana_ventas, "zafiro -rojo").await, ["Uno"]);
    assert_eq!(titulos(&c, e.ana_ventas, "azul OR rojo").await.len(), 2);
}

#[tokio::test]
async fn el_extracto_incluye_lo_encontrado() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let relleno = "palabras que no importan, ".repeat(35);
    for (escrito, consulta) in [
        ("nómina", "nomina"),
        ("nomina", "nómina"),
        ("facturaciones", "facturación"),
        ("facturación", "facturaciones"),
        ("pingüino", "PINGUINO"),
        ("pinguino", "pingüino"),
        ("Cotización-especial", "cotizacion"),
        ("https://ejemplo.mx/lista/zafiro", "ejemplo.mx"),
        ("ana@ejemplo.mx", "ana@ejemplo.mx"),
    ] {
        let texto = format!("{relleno}\n\n🙂 {escrito} 🙂\n\n{relleno}");
        let documento = nota(&c, e.ana_ventas, "Larga", &texto).await;

        let fichas = encontrar(&c, e.ana_ventas, consulta).await;

        let extracto = &fichas
            .iter()
            .find(|f| f.documento == documento)
            .unwrap()
            .extracto;
        assert!(extracto.contains(escrito), "{consulta}: {extracto}");
        assert!(extracto.chars().count() <= EXTRACTO, "{extracto}");
        assert!(
            extracto.starts_with('…') && extracto.ends_with('…'),
            "{extracto}"
        );
        assert!(!extracto.contains('\n'), "{extracto}");
        a_papelera(&c, &sesion(e.ana_ventas), documento)
            .await
            .unwrap();
    }
}

/// Marcar lo encontrado no debe quitar ni agregar nada.
#[tokio::test]
async fn el_extracto_no_cambia_el_texto() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let texto = "<b>Zafiro</b> &amp; zafiro-azul_1 https://zafiro.mx/a-b?c=d#e ana@zafiro.mx \
                 C:\\zafiro\\x -1.5e3 ½ «zafíro» 日本 zafiro\u{e000}fin 'StopSel=x' \"zafiro\"";
    nota(&c, e.ana_ventas, "Rara", texto).await;

    let fichas = encontrar(&c, e.ana_ventas, "zafiro").await;

    assert_eq!(fichas[0].extracto, texto.replace('\u{e000}', " "));
}

#[tokio::test]
async fn a_igual_relevancia_primero_lo_mas_nuevo_y_luego_por_identificador() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    sembrar(&b, e.ventas, 30, "Nota ", "un zafiro").await;
    let nuevas: Vec<String> = (1..=10).map(|i| format!("Nota {i}")).collect();
    assert_eq!(titulos(&c, e.ana_ventas, "zafiro").await, nuevas);

    sqlx::query("UPDATE documentos SET creado = '2026-01-01'")
        .execute(&b.propietario)
        .await
        .unwrap();
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM fragmentos WHERE texto = 'un zafiro' ORDER BY id LIMIT 10",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap();
    let fichas = encontrar(&c, e.ana_ventas, "zafiro").await;
    assert_eq!(fichas.iter().map(|f| f.fragmento).collect::<Vec<_>>(), ids);

    // La relevancia va antes que la fecha.
    nota(&c, e.beto_compras, "Ajena", "zafiro zafiro zafiro zafiro").await;
    let mejor = nota(&c, e.ana_ventas, "Mejor", "zafiro zafiro zafiro").await;
    sqlx::query("UPDATE documentos SET creado = '2020-01-01' WHERE id = $1")
        .bind(mejor)
        .execute(&b.propietario)
        .await
        .unwrap();
    assert_eq!(titulos(&c, e.ana_ventas, "zafiro").await[0], "Mejor");
}

// Qué no muestra

#[tokio::test]
async fn no_muestra_lo_ajeno_ni_lo_cuenta() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    // Ajenas, más nuevas y más relevantes que la propia: no deben quitarle su lugar.
    nota(&c, e.ana_ventas, "Propia", "un zafiro").await;
    sembrar(&b, e.compras, 50, "Ajena ", "zafiro zafiro zafiro").await;
    nota(&c, e.beto_compras, "Ajena", "esmeralda").await;

    assert_eq!(titulos(&c, e.ana_ventas, "zafiro").await, ["Propia"]);
    let ajena = encontrar(&c, e.ana_ventas, "esmeralda").await;
    assert_eq!(ajena, encontrar(&c, e.ana_ventas, "inexistente").await);
    assert_eq!(ajena, []);
    assert_eq!(titulos(&c, e.beto_compras, "esmeralda").await, ["Ajena"]);

    // El plan está en ventas y en nóminas, que es «solo IA local».
    assert_eq!(
        titulos(&c, e.luis_ventas, "plan").await,
        ["Plan de comisiones"]
    );
    assert_eq!(titulos(&c, e.ia_ventas, "plan").await, [""; 0]);
    assert_eq!(
        titulos(&c, e.ia_ventas, "cotizacion").await,
        ["Cotización Norte"]
    );
    assert_eq!(titulos(&c, e.dueno, "sueldos").await, ["Sueldos"]);
}

#[tokio::test]
async fn no_muestra_versiones_viejas_ni_papelera() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let vieja = nota(&c, e.ana_ventas, "Vieja", "zafiro").await;
    let borrada = nota(&c, e.ana_ventas, "Borrada", "zafiro azul").await;
    let vigente = nota(&c, e.ana_ventas, "Vigente", "zafiro rojo").await;
    sqlx::query("UPDATE versiones SET vigente = false WHERE documento_id = $1")
        .bind(vieja)
        .execute(&b.propietario)
        .await
        .unwrap();
    a_papelera(&c, &sesion(e.ana_ventas), borrada)
        .await
        .unwrap();

    // El dueño sí ve la papelera, pero no buscando ni abriendo.
    for sujeto in [e.ana_ventas, e.dueno] {
        assert_eq!(titulos(&c, sujeto, "zafiro").await, ["Vigente"]);
        for (documento, se_abre) in [(vieja, false), (borrada, false), (vigente, true)] {
            let fragmento = fragmento_de(&b, documento, 1).await;
            let abierto = abrir_fragmento(&c, &sesion(sujeto), fragmento)
                .await
                .unwrap();
            assert_eq!(abierto.is_some(), se_abre);
        }
    }
}

/// Lo que nadie ha revisado todavía no es conocimiento de la empresa.
#[tokio::test]
async fn lo_que_esta_por_revisar_se_abre_pero_no_se_encuentra() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let documento = nota(&c, e.luis_ventas, "Borrador", "zafiro").await;
    let fragmento = fragmento_de(&b, documento, 1).await;

    for (sujeto, se_abre) in [
        (e.luis_ventas, true),
        (e.dueno, true),
        (e.ana_ventas, false),
    ] {
        assert_eq!(titulos(&c, sujeto, "zafiro").await, [""; 0]);
        let abierto = abrir_fragmento(&c, &sesion(sujeto), fragmento)
            .await
            .unwrap();
        assert_eq!(abierto.is_some(), se_abre);
    }
}

/// La primera barrera por sí sola: las funciones corren con los permisos del propietario, así
/// que RLS no las detiene.
#[tokio::test]
async fn las_funciones_solas_no_devuelven_nada_ajeno() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.luis_ventas, "Borrador", "norte").await;
    let consulta = "norte OR factura OR sueldos OR plan";
    let candidatos = "SELECT id FROM buscar_candidatos($1, 1000)";

    for (sujeto, visibles) in [
        (
            e.dueno,
            vec![&e.cotizacion, &e.factura, &e.sueldos, &e.plan],
        ),
        (e.ana_ventas, vec![&e.cotizacion, &e.plan]),
        (e.luis_ventas, vec![&e.cotizacion, &e.plan]),
        (e.beto_compras, vec![&e.factura]),
        (e.ia_ventas, vec![&e.cotizacion]),
        (Uuid::new_v4(), vec![]),
    ] {
        let mut tx = b.bases.leer_como(sujeto).await.unwrap();
        let ids: Vec<Uuid> = sqlx::query_scalar(candidatos)
            .bind(consulta)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        let esperados: BTreeSet<Uuid> = visibles.iter().map(|d| d.fragmento).collect();
        assert_eq!(ids.into_iter().collect::<BTreeSet<_>>(), esperados);
        for documento in [&e.cotizacion, &e.factura, &e.sueldos, &e.plan] {
            let se_abre: Option<Uuid> = sqlx::query_scalar("SELECT fragmento_para_abrir($1)")
                .bind(documento.fragmento)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            let esperado = esperados.get(&documento.fragmento).copied();
            assert_eq!(se_abre, esperado);
        }
    }

    let sin_sujeto: Vec<Uuid> = sqlx::query_scalar(candidatos)
        .bind(consulta)
        .fetch_all(&b.bases.lector)
        .await
        .unwrap();
    assert!(sin_sujeto.is_empty());
}

/// La segunda barrera por sí sola: aunque las funciones fallaran, RLS no deja leer lo ajeno.
#[tokio::test]
async fn si_las_funciones_fallaran_rls_oculta_lo_ajeno() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    sqlx::raw_sql(
        "CREATE OR REPLACE FUNCTION buscar_candidatos(consulta text, n integer)
             RETURNS TABLE (id uuid, rango real)
             LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
             AS 'SELECT id, 1::real FROM fragmentos';
         CREATE OR REPLACE FUNCTION fragmento_para_abrir(fragmento uuid) RETURNS uuid
             LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
             AS 'SELECT fragmento'",
    )
    .execute(&b.propietario)
    .await
    .unwrap();

    assert_eq!(titulos(&c, e.dueno, "x").await.len(), 4);
    assert_eq!(titulos(&c, e.beto_compras, "x").await, ["Factura Acero"]);
    assert_eq!(titulos(&c, e.ia_ventas, "x").await, ["Cotización Norte"]);
    for (documento, se_abre) in [(&e.factura, true), (&e.cotizacion, false)] {
        let abierto = abrir_fragmento(&c, &sesion(e.beto_compras), documento.fragmento)
            .await
            .unwrap();
        assert_eq!(abierto.is_some(), se_abre);
    }
}

/// Si lo ajeno costara más, el tiempo diría que existe.
#[tokio::test]
async fn las_coincidencias_ajenas_no_dan_mas_trabajo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    sembrar(&b, e.compras, 300, "Ajena ", "un zafiro").await;
    sembrar(&b, e.ventas, 300, "Propia ", "un rubí").await;
    sqlx::query("ANALYZE")
        .execute(&b.propietario)
        .await
        .unwrap();
    let mut trabajos = Vec::new();

    for consulta in ["zafiro", "inexistente"] {
        // Solo un administrador puede activar la cuenta de llamadas.
        let mut conexion = b.administrador().await;
        sqlx::raw_sql("SET track_functions = 'all'; SET ROLE cerebro_lector; BEGIN;")
            .execute(&mut conexion)
            .await
            .unwrap();
        sqlx::query("SELECT set_config('cerebro.sujeto', $1, true)")
            .bind(e.luis_ventas.to_string())
            .execute(&mut conexion)
            .await
            .unwrap();
        let encontrados: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM buscar_candidatos($1, 10)")
            .bind(consulta)
            .fetch_all(&mut conexion)
            .await
            .unwrap();
        assert!(encontrados.is_empty());
        let llamadas: Vec<(String, i64)> = sqlx::query_as(
            "SELECT funcname::text, calls FROM pg_stat_xact_user_functions ORDER BY funcname",
        )
        .fetch_all(&mut conexion)
        .await
        .unwrap();
        assert!(llamadas.contains(&("docs_visibles".to_owned(), 1)));
        // Filas de fragmentos leídas, con o sin índice.
        let leidas: i64 = sqlx::query_scalar(
            "SELECT seq_tup_read + coalesce(idx_tup_fetch, 0) FROM pg_stat_xact_user_tables
             WHERE relname = 'fragmentos'",
        )
        .fetch_one(&mut conexion)
        .await
        .unwrap();
        trabajos.push((llamadas, leidas));
    }

    assert_eq!(trabajos[0], trabajos[1]);
    // Ni siquiera se leen: como mucho, las propias.
    let propias = 302;
    assert!(trabajos[0].1 <= propias, "se leyeron {}", trabajos[0].1);
}

/// RLS calcula lo visible solo si encuentra la fila: el tiempo diría que lo ajeno existe.
#[tokio::test]
async fn abrir_lo_ajeno_cuesta_lo_mismo_que_lo_inexistente() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let mut admin = b.administrador().await;
    // Solo un administrador puede activar la cuenta de llamadas. Vale para conexiones nuevas.
    let base = &b.config.base;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "ALTER DATABASE {base} SET track_functions = 'all'"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
    let mut config = b.config.clone();
    config.conexiones_por_reserva = 1;
    let c = Contexto::nuevo(Bases::conectar(&config).await.unwrap(), &config);
    let mut trabajos = Vec::new();

    for id in [e.factura.fragmento, Uuid::new_v4()] {
        sqlx::query("SELECT pg_stat_reset()")
            .execute(&mut admin)
            .await
            .unwrap();
        let abierto = abrir_fragmento(&c, &sesion(e.ana_ventas), id)
            .await
            .unwrap();
        assert_eq!(abierto, None);
        sqlx::query("SELECT pg_stat_force_next_flush()")
            .execute(&c.bases.lector)
            .await
            .unwrap();
        let llamadas: Vec<(String, i64)> = sqlx::query_as(
            "SELECT funcname::text, calls FROM pg_stat_user_functions ORDER BY funcname",
        )
        .fetch_all(&mut admin)
        .await
        .unwrap();
        assert!(
            llamadas.contains(&("docs_visibles".to_owned(), 1)),
            "{llamadas:?}"
        );
        trabajos.push(llamadas);
    }

    assert_eq!(trabajos[0], trabajos[1]);
}

#[tokio::test]
async fn un_token_revocado_ya_no_busca_ni_abre() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    sqlx::query("UPDATE tokens SET revocado = true WHERE id = $1")
        .bind(e.ana_ventas)
        .execute(&b.propietario)
        .await
        .unwrap();
    let ana = sesion(e.ana_ventas);

    let busqueda = buscar(&c, &ana, "norte").await;
    let abierto = abrir_fragmento(&c, &ana, e.cotizacion.fragmento).await;

    assert!(matches!(
        busqueda,
        Err(ErrorBusqueda::Sesion(ErrorSesion::Invalido))
    ));
    assert!(matches!(
        abierto,
        Err(ErrorBusqueda::Sesion(ErrorSesion::Invalido))
    ));
}

// Cuánto gasta

#[tokio::test]
async fn maximo_10_fichas_y_1500_tokens() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let relleno = "relleno y más ".repeat(60);
    sembrar(
        &b,
        e.ventas,
        200,
        "Nota ",
        &format!("{relleno} zafiro {relleno}"),
    )
    .await;
    // Lo que más ocupa: títulos largos y caracteres que JSON escribe con dos.
    let titulo = "\"\\".repeat(98);
    let comillas = "\"\\ ".repeat(300);
    sembrar(
        &b,
        e.ventas,
        200,
        &titulo,
        &format!("{comillas} rubí {comillas}"),
    )
    .await;

    for (consulta, escrito) in [("zafiro", "zafiro"), ("rubi", "rubí")] {
        let fichas = encontrar(&c, e.ana_ventas, consulta).await;
        assert_eq!(fichas.len(), FICHAS, "{consulta}");
        for ficha in &fichas {
            assert!(ficha.extracto.contains(escrito), "{}", ficha.extracto);
            assert!(ficha.extracto.chars().count() <= EXTRACTO);
        }
        let (codigo, cuerpo) = ana.get(&format!("/api/buscar?q={consulta}")).await;
        assert_eq!(codigo, StatusCode::OK);
        let tokens = tokens_aprox(&cuerpo);
        assert!(tokens <= TOKENS_BUSQUEDA, "{consulta}: {tokens}");
        assert_eq!(cuerpo, serde_json::to_string(&fichas).unwrap());
    }
}

#[tokio::test]
async fn un_documento_largo_no_ocupa_todas_las_fichas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let parrafo = format!("{}\n\n", "zafiro ".repeat(200));
    let largo = nota(&c, e.ana_ventas, "Largo", &parrafo.repeat(20)).await;
    for i in 1..=9 {
        nota(
            &c,
            e.ana_ventas,
            &format!("Corto {i}"),
            &format!("zafiro {i}"),
        )
        .await;
    }

    let fichas = encontrar(&c, e.ana_ventas, "zafiro").await;

    let mut por_documento = BTreeMap::new();
    for ficha in &fichas {
        *por_documento.entry(ficha.documento).or_insert(0) += 1;
    }
    assert_eq!(fichas.len(), FICHAS);
    assert_eq!(por_documento[&largo], 3);
    // Sus tres son lo más relevante, así que van primero.
    assert!(fichas[..3].iter().all(|f| f.documento == largo));
}

#[tokio::test]
async fn fragmento_maximo_800_tokens() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let corto = "Uno.\n\n«Dos» \"tres\" ñandú 🙂";

    for (texto, se_corta) in [
        (corto.to_owned(), false),
        ("ñ".repeat(1500), false),
        ("palabra ñandú ".repeat(170), true),
        ("ñ".repeat(2400), true),
        ("\"\\\n".repeat(799) + "fin", true),
        ("o\u{301}".repeat(1200), true),
        ("\u{1}".repeat(2000), true),
    ] {
        let documento = nota(&c, e.ana_ventas, &"T".repeat(200), &texto).await;
        let id = fragmento_de(&b, documento, 1).await;

        let (codigo, cuerpo) = ana.get(&format!("/api/fragmentos/{id}")).await;

        assert_eq!(codigo, StatusCode::OK);
        let tokens = tokens_aprox(&cuerpo);
        assert!(tokens <= TOKENS_FRAGMENTO, "{tokens}");
        let abierto = abrir_fragmento(&c, &sesion(e.ana_ventas), id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cuerpo, serde_json::to_string(&abierto).unwrap());
        assert_eq!(abierto.aviso.is_some(), se_corta);
        assert_eq!(cuerpo.contains("se cortó"), se_corta);
        if se_corta {
            assert!(texto.starts_with(&abierto.texto) && !abierto.texto.is_empty());
            assert!(!texto[abierto.texto.len()..].starts_with('\u{301}'));
            assert!(tokens > TOKENS_FRAGMENTO - 10, "se cortó de más: {tokens}");
        } else {
            assert_eq!(abierto.texto, texto);
        }
    }
}

// Lo que se pregunta

#[tokio::test]
async fn consulta_vacia_o_con_simbolos_no_falla() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    sembrar(&b, e.ventas, 3, "Nota ", "zafiro de prueba").await;

    for consulta in [
        "",
        "   ",
        "\t\n",
        "\0",
        "\0\u{1}\u{7f}\u{9d}",
        "?",
        "¿?¡!…",
        "🙂",
        "-",
        "--",
        "\"",
        "\"\"",
        "&|!",
        "():*<->",
        "'",
        "\\",
        "' OR 1=1 --",
        "%",
        "$1",
        "de la",
        "OR",
        "-zafiro",
        "-zafiro -norte",
    ] {
        let fichas = encontrar(&c, e.ana_ventas, consulta).await;
        assert_eq!(fichas, [], "{consulta:?}");
    }
    // Lo invisible separa palabras, como un espacio.
    for consulta in [
        "zafiro\0prueba",
        " \u{1}zafiro\r\n",
        "\"zafiro",
        "zafiro:*",
        "zafiro ' \\ &",
    ] {
        let fichas = encontrar(&c, e.ana_ventas, consulta).await;
        assert_eq!(fichas.len(), 3, "{consulta:?}");
    }
}

#[tokio::test]
async fn la_consulta_tiene_hasta_500_caracteres() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);

    // Se cuentan caracteres, no bytes, y sin los espacios de los lados.
    for consulta in [
        "ñ".repeat(500),
        format!("  {}  ", "ñ".repeat(500)),
        "a ".repeat(250),
    ] {
        assert_eq!(buscar(&c, &ana, &consulta).await.unwrap(), []);
    }
    let larga = buscar(&c, &ana, &"a".repeat(501)).await;
    assert!(matches!(larga, Err(ErrorBusqueda::ConsultaLarga)));
}

// API

struct Cliente {
    contexto: Contexto,
    token: String,
}

impl Cliente {
    async fn nuevo(b: &BasePrueba, sujeto: Uuid) -> Self {
        let admin = Administracion::conectar(&b.config).await.unwrap();
        Self {
            contexto: b.contexto(),
            token: admin.crear_token(sujeto, 1, false).await.unwrap().texto,
        }
    }

    async fn get(&self, ruta: &str) -> (StatusCode, String) {
        let peticion = Request::get(ruta)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .body(Body::empty())
            .unwrap();
        let respuesta = api::rutas(self.contexto.clone())
            .oneshot(peticion)
            .await
            .unwrap();
        let codigo = respuesta.status();
        let cuerpo = to_bytes(respuesta.into_body(), 64 * 1024).await.unwrap();
        (codigo, String::from_utf8(cuerpo.to_vec()).unwrap())
    }
}

#[tokio::test]
async fn la_api_busca_y_abre() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let documento = nota(&c, e.ana_ventas, "Precios", "\n\nEl zafiro\ncuesta 5").await;
    let fragmento = fragmento_de(&b, documento, 1).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;

    let (codigo, cuerpo) = ana.get("/api/buscar?q=Zafir%C3%B3").await;
    assert_eq!(codigo, StatusCode::OK);
    let fichas: Value = serde_json::from_str(&cuerpo).unwrap();
    let fecha = fichas[0]["fecha"].clone();
    assert_eq!(
        fichas,
        json!([{
            "fragmento": fragmento,
            "documento": documento,
            "titulo": "Precios",
            "ubicacion": "renglón 3",
            "extracto": "El zafiro cuesta 5",
            "fecha": fecha,
        }])
    );

    let (codigo, cuerpo) = ana.get(&format!("/api/fragmentos/{fragmento}")).await;
    assert_eq!(codigo, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&cuerpo).unwrap(),
        json!({
            "documento": documento,
            "titulo": "Precios",
            "ubicacion": "renglón 3",
            "fecha": fecha,
            "texto": "\n\nEl zafiro\ncuesta 5",
        })
    );

    for ruta in [
        "/api/buscar",
        "/api/buscar?q=",
        "/api/buscar?q=%00",
        "/api/buscar?q=%FF",
    ] {
        assert_eq!(
            ana.get(ruta).await,
            (StatusCode::OK, "[]".to_owned()),
            "{ruta}"
        );
    }
    let (codigo, cuerpo) = ana.get(&format!("/api/buscar?q={}", "a".repeat(501))).await;
    assert_eq!(codigo, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(cuerpo, r#"{"error":"Escribe como máximo 500 caracteres."}"#);
}

#[tokio::test]
async fn ajeno_igual_a_inexistente() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let borrado = nota(&c, e.ana_ventas, "Borrado", "zafiro").await;
    let borrado_fragmento = fragmento_de(&b, borrado, 1).await;
    a_papelera(&c, &sesion(e.ana_ventas), borrado)
        .await
        .unwrap();

    let no_encontrado = (
        StatusCode::NOT_FOUND,
        r#"{"error":"No se encontró."}"#.to_owned(),
    );
    for id in [
        e.factura.fragmento.to_string(),
        e.sueldos.fragmento.to_string(),
        borrado_fragmento.to_string(),
        // Existe y es suyo, pero es un documento.
        e.cotizacion.id.to_string(),
        Uuid::new_v4().to_string(),
        "nada".to_owned(),
    ] {
        assert_eq!(
            ana.get(&format!("/api/fragmentos/{id}")).await,
            no_encontrado
        );
    }
    assert_eq!(
        ana.get("/api/buscar?q=acero").await,
        ana.get("/api/buscar?q=inexistente").await
    );
}

// Rapidez

const FRAGMENTOS: i32 = 500_000;
const POR_DOCUMENTO: i32 = 10;
const LIMITE: Duration = Duration::from_millis(300);

/// Medio millón de fragmentos de 40 palabras. «factura» está en la mitad y «zafiro» en uno de
/// cada 5,000. Uno de cada diez documentos es de ventas y los demás, de compras.
async fn sembrar_medio_millon(b: &BasePrueba, e: &Empresa) {
    let mut admin = b.administrador().await;
    // Al final es mucho más rápido crear el índice de una vez.
    sqlx::raw_sql(
        "DROP INDEX fragmentos_tsv_idx;
         CREATE TABLE frases AS
             SELECT f, (
                 SELECT string_agg(
                     (ARRAY['ca','me','ti','lo','ru','pa','de','si','ño','tá','bri','cla','fre','gó'])
                         [1 + floor(random() * 14)::int]
                     || (ARRAY['la','ne','ri','to','mu','sa','le','vi','ro','ná','pe','di'])
                         [1 + floor(random() * 12)::int]
                     || (ARRAY['r','da','dos','ción','mente','je','ble','s','no','ría'])
                         [1 + floor(random() * 10)::int], ' ')
                 FROM generate_series(1, 13) palabra WHERE palabra + f > 0
             ) AS texto
             FROM generate_series(0, 1999) f;
         ALTER TABLE frases ADD PRIMARY KEY (f);",
    )
    .execute(&mut admin)
    .await
    .unwrap();
    // Los fragmentos son casi todo el trabajo: se reparten entre tres conexiones.
    join_all((0..3).map(|parte| sembrar_parte(b, e, parte))).await;
    sqlx::raw_sql(
        "SET maintenance_work_mem = '512MB';
         CREATE INDEX fragmentos_tsv_idx ON fragmentos USING gin (tsv);",
    )
    .execute(&mut admin)
    .await
    .unwrap();
    sqlx::query("VACUUM ANALYZE")
        .execute(&mut admin)
        .await
        .unwrap();
}

async fn sembrar_parte(b: &BasePrueba, e: &Empresa, parte: i32) {
    let mut admin = b.administrador().await;
    // Sin comprobar cada referencia ni esperar al disco: son datos inventados.
    sqlx::raw_sql("SET session_replication_role = replica; SET synchronous_commit = off;")
        .execute(&mut admin)
        .await
        .unwrap();
    let documentos = FRAGMENTOS / POR_DOCUMENTO;
    sqlx::query(
        "WITH d AS (
             INSERT INTO documentos (id, titulo, clase, estado, subido_por, creado)
             SELECT md5('d' || i)::uuid, 'Documento ' || i, 'archivo', 'listo', $3,
                    now() - i * interval '1 minute'
             FROM generate_series(1, $2) i WHERE i % 3 = $1),
         a AS (
             INSERT INTO documento_areas (documento_id, area_id)
             SELECT md5('d' || i)::uuid, CASE WHEN i % 10 = 0 THEN $4 ELSE $5 END
             FROM generate_series(1, $2) i WHERE i % 3 = $1)
         INSERT INTO versiones (id, documento_id, numero, huella, tipo_mime, tamano,
                                ruta_relativa, lectura, vigente)
         SELECT md5('v' || i)::uuid, md5('d' || i)::uuid, 1, '', 'text/plain', 1, 'x', 'lista', true
         FROM generate_series(1, $2) i WHERE i % 3 = $1",
    )
    .bind(parte)
    .bind(documentos)
    .bind(e.dueno)
    .bind(e.ventas)
    .bind(e.compras)
    .execute(&mut admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         SELECT md5('f' || d || '-' || orden)::uuid, md5('v' || d)::uuid, md5('d' || d)::uuid,
                orden, '{}',
                concat_ws(' ', a.texto,
                          CASE WHEN hashint4(n) % 2 = 0 THEN 'factura' ELSE 'recibo' END, b.texto,
                          CASE WHEN hashint4(n) % 5000 = 0 THEN 'zafiro' ELSE 'papel' END, c.texto)
         FROM generate_series(1, $2) d
         CROSS JOIN generate_series(0, $3 - 1) orden
         CROSS JOIN LATERAL (SELECT d * $3 + orden AS n) x
         JOIN frases a ON a.f = abs(hashint4(n + 1) % 2000)
         JOIN frases b ON b.f = abs(hashint4(n + 2) % 2000)
         JOIN frases c ON c.f = abs(hashint4(n + 3) % 2000)
         WHERE d % 3 = $1",
    )
    .bind(parte)
    .bind(documentos)
    .bind(POR_DOCUMENTO)
    .execute(&mut admin)
    .await
    .unwrap();
}

/// La mediana de cinco búsquedas.
async fn mediana(c: &Contexto, sujeto: Uuid, consulta: &str) -> Duration {
    let mut tiempos = Vec::new();
    for _ in 0..5 {
        let inicio = Instant::now();
        let fichas = encontrar(c, sujeto, consulta).await;
        tiempos.push(inicio.elapsed());
        assert_eq!(fichas.len(), FICHAS, "{consulta}");
    }
    tiempos.sort();
    tiempos[2]
}

/// Con `--release -- --ignored --nocapture` muestra los tiempos. El límite es para quien ve
/// una parte; el dueño, que lo ve todo, solo se mide.
#[tokio::test]
#[ignore = "tarda minutos y ocupa unos 2 GB mientras corre"]
async fn medio_millon_en_menos_de_300_ms() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let inicio = Instant::now();
    sembrar_medio_millon(&b, &e).await;
    println!("Datos listos en {:.0?}", inicio.elapsed());
    let mut tx = b.bases.leer_como(e.luis_ventas).await.unwrap();
    let visibles: i64 = sqlx::query_scalar("SELECT count(*) FROM fragmentos")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    drop(tx);
    assert_eq!(visibles, i64::from(FRAGMENTOS / 10) + 2);

    let mut tiempos = Vec::new();
    for (quien, sujeto) in [("ve 10 %", e.luis_ventas), ("dueño", e.dueno)] {
        for consulta in ["zafiro", "factura", "fácturas recibo OR factura"] {
            let tiempo = mediana(&c, sujeto, consulta).await;
            println!("{quien}, «{consulta}»: {tiempo:.0?}");
            tiempos.push((quien, consulta, tiempo));
        }
    }

    for (quien, consulta, tiempo) in tiempos {
        let medido = quien == "dueño" || consulta.contains(' ');
        assert!(medido || tiempo < LIMITE, "«{consulta}» tardó {tiempo:?}");
    }
}
