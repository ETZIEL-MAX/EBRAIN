//! Encontrar lo que se puede ver, y nada más, gastando pocos tokens.

mod comun;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use axum::http::{StatusCode, header};
use cerebro::busqueda::{ErrorBusqueda, Ficha, Resultado, abrir_fragmento, buscar, tokens_aprox};
use cerebro::contexto::Contexto;
use cerebro::db::Bases;
use cerebro::documentos::{a_papelera, subir_texto, tiempo_en_el_grafo};
use cerebro::fragmentar::CARACTERES_MAXIMOS;
use cerebro::grafo::{Extraccion, extraer_todo, vecinos, ver_ficha};
use cerebro::sesion::ErrorSesion;
use cerebro::turnos::Lectura;
use comun::{
    BasePrueba, Cliente, Empresa, Trabajo, base_de_prueba, clientes, contar_trabajo, dar_tokens,
    fragmento_de, sesion,
};
use futures_util::future::join_all;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::time::timeout;
use uuid::Uuid;

const FICHAS: usize = 10;
const NODOS: usize = 5;
const TOKENS_BUSQUEDA: usize = 1500;
const TOKENS_FRAGMENTO: usize = 800;
const SIN_RESULTADOS: &str = r#"{"fichas":[],"nodos":[]}"#;
const EXTRACTO: usize = 240;

async fn empresa(b: &BasePrueba) -> Empresa {
    let empresa = comun::empresa(b).await;
    dar_tokens(b).await;
    empresa
}

async fn resultado(c: &Contexto, sujeto: Uuid, consulta: &str) -> Resultado {
    buscar(c, &sesion(sujeto), consulta).await.unwrap()
}

async fn encontrar(c: &Contexto, sujeto: Uuid, consulta: &str) -> Vec<Ficha> {
    resultado(c, sujeto, consulta).await.fichas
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
    let consulta = "+norte\n\n+factura\n\n+sueldos\n\n+plan";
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

/// Busca con una sola conexión y cuenta el trabajo.
async fn trabajo(admin: &mut PgConnection, c: &Contexto, sujeto: Uuid, consulta: &str) -> Trabajo {
    let mut trabajo = contar_trabajo(admin, &c.bases.lector, async {
        assert_eq!(encontrar(c, sujeto, consulta).await, [], "{consulta}");
    })
    .await;
    // La coincidencia ajena está en la lista de su palabra: es lo único distinto.
    trabajo.get_mut("fragmentos_tsv_idx").unwrap().1 = 0;
    trabajo
}

/// Si una sola coincidencia ajena cambiara el trabajo, el tiempo diría que existe.
#[tokio::test]
async fn una_coincidencia_ajena_no_cambia_el_trabajo() {
    // PostgreSQL elige cómo buscar según el tamaño y las estadísticas. Con menos no cruza los
    // índices: lee la fila ajena, y lo tapan los pasos de tiempo.
    for (notas, ordenes) in [
        (100, "VACUUM"),
        (100, "VACUUM ANALYZE"),
        (1500, "VACUUM ANALYZE"),
    ] {
        comparar_trabajo(notas, ordenes).await;
    }
}

async fn comparar_trabajo(notas: i32, ordenes: &'static str) {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let normal = b.contexto();
    sembrar(&b, e.ventas, notas, "Propia ", "un rubí").await;
    sembrar(&b, e.compras, notas, "Ajena ", "otro texto").await;
    nota(&normal, e.beto_compras, "Secreto", SECRETO).await;
    let borrada = nota(&normal, e.ana_ventas, "Borrada", "papelero").await;
    a_papelera(&normal, &sesion(e.ana_ventas), borrada)
        .await
        .unwrap();
    let vieja = nota(&normal, e.ana_ventas, "Vieja", "anticuado").await;
    sqlx::query("UPDATE versiones SET vigente = false WHERE documento_id = $1")
        .bind(vieja)
        .execute(&b.propietario)
        .await
        .unwrap();
    sqlx::query(ordenes).execute(&b.propietario).await.unwrap();
    let mut admin = b.administrador().await;
    let mut config = b.config.clone();
    config.conexiones_de_lectura = 1;
    let c = Contexto::nuevo(Bases::conectar(&config).await.unwrap(), &config);
    // Las primeras veces, PostgreSQL además prepara los planes.
    for _ in 0..10 {
        encontrar(&c, e.luis_ventas, "inexistente").await;
    }

    for (existe, no_existe) in [
        ("quiroz", "quirozz"),
        ("mariana quiroz", "mariana quirozz"),
        ("mariana quiroz 48250", "mariana quiroz 48251"),
        ("\"sueldo de mariana\"", "\"mariana de sueldo\""),
        ("\"sueldo de mariana\"", "\"sueldo de marianna\""),
        ("papelero", "papelerox"),
        ("anticuado", "anticuadox"),
    ] {
        for relleno in ["", " OR xq1 OR xq2 OR xq3 OR xq4"] {
            let con = trabajo(&mut admin, &c, e.luis_ventas, &format!("{existe}{relleno}")).await;
            let sin = trabajo(
                &mut admin,
                &c,
                e.luis_ventas,
                &format!("{no_existe}{relleno}"),
            )
            .await;
            assert_eq!(con, sin, "{existe}{relleno}, {notas} notas, {ordenes}");
            assert!(con["fragmentos_tsv_idx"].0 > 0, "no usó el índice: {con:?}");
        }
    }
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
    config.conexiones_de_lectura = 1;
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

    // Cada nota menciona siete nodos con los nombres más largos.
    sqlx::query(
        "WITH n AS (INSERT INTO nodos (id, tipo)
                    SELECT gen_random_uuid(), 'empleado' FROM generate_series(1, 7) RETURNING id)
         INSERT INTO menciones (nodo_id, fragmento_id, documento_id, nombre_visto)
         SELECT n.id, f.id, f.documento_id, $1 FROM n, fragmentos f WHERE f.orden = 1",
    )
    .bind("\"\\".repeat(100))
    .execute(&b.propietario)
    .await
    .unwrap();

    for (consulta, escrito) in [("zafiro", "zafiro"), ("rubi", "rubí")] {
        let resultado = resultado(&c, e.ana_ventas, consulta).await;
        assert_eq!(resultado.fichas.len(), FICHAS, "{consulta}");
        assert_eq!(resultado.nodos.len(), NODOS, "{consulta}");
        for ficha in &resultado.fichas {
            assert!(ficha.extracto.contains(escrito), "{}", ficha.extracto);
            assert!(ficha.extracto.chars().count() <= EXTRACTO);
        }
        let (codigo, cuerpo) = ana.get(&format!("/api/buscar?q={consulta}")).await;
        assert_eq!(codigo, StatusCode::OK);
        let tokens = tokens_aprox(&cuerpo);
        assert!(tokens <= TOKENS_BUSQUEDA, "{consulta}: {tokens}");
        assert_eq!(cuerpo, serde_json::to_string(&resultado).unwrap());
    }
}

/// Salen de los fragmentos de esas fichas, no de todo lo que se puede ver.
#[tokio::test]
async fn los_nodos_mas_mencionados_van_una_vez() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = e.ana_ventas;
    nota(
        &c,
        ana,
        "1",
        "zafiro [[dato:a]] [[dato:B]] [[dato:c]] [[dato:c]] [[dato:c]]",
    )
    .await;
    nota(&c, ana, "2", "zafiro [[dato:a]] [[dato:b]]").await;
    nota(&c, ana, "3", "zafiro [[dato:a]]").await;
    nota(
        &c,
        ana,
        "4",
        &format!("{}otro [[dato:d]]", "zafiro.\n\n".repeat(249)),
    )
    .await;
    nota(&c, ana, "5", "Aquí no está. [[empleado:á]] [[dato:B́]]").await;
    // Lo de otra área no cuenta ni se nota.
    for i in 0..5 {
        nota(
            &c,
            e.beto_compras,
            "6",
            &format!("zafiro {i} [[dato:c]] [[dato:z]]"),
        )
        .await;
    }

    let nombres = async |sujeto, consulta: &str| -> Vec<String> {
        let nodos = resultado(&c, sujeto, consulta).await.nodos;
        nodos.into_iter().map(|n| n.nombre).collect()
    };
    // El nombre es el de la más reciente de las fichas. La nota 4 es la más relevante: por eso
    // «d» va antes que «c».
    for sujeto in [ana, e.ia_ventas] {
        assert_eq!(nombres(sujeto, "zafiro").await, ["a", "b", "d", "c"]);
    }
    let cinco = "topacio [[dato:1]] [[dato:2]] [[dato:3]] [[dato:4]] [[dato:5]] [[dato:6]]";
    nota(&c, ana, "7", cinco).await;
    assert_eq!(nombres(ana, "topacio").await.len(), NODOS);
    assert_eq!(nombres(ana, "inexistente").await, [""; 0]);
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
    assert_eq!(CARACTERES_MAXIMOS, 2000);

    for (texto, se_corta) in [
        (corto.to_owned(), false),
        ("ñ".repeat(1500), false),
        // Lo más que mide un fragmento, con los saltos de renglón de un texto normal.
        (format!("{}.\n", "ñ".repeat(48)).repeat(40), false),
        ("ñ".repeat(2000), false),
        ("\"\\\n".repeat(666) + "\"\"", true),
        ("o\u{301}\"".repeat(666), true),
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

/// PostgreSQL no admite más de 32 exclusiones seguidas.
#[tokio::test]
async fn los_guiones_repetidos_separan_palabras() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.ana_ventas, "Con", "factura del norte").await;
    nota(&c, e.ana_ventas, "Sin", "factura").await;

    for guion in [
        "-", "- ", "\u{ad}", "–", "—", "―", "−", "‐", "‑", "﹣", "－",
    ] {
        for veces in [32, 33, 200] {
            let guiones = guion.repeat(veces);
            assert_eq!(encontrar(&c, e.ana_ventas, &guiones).await, []);
            // Pegados o no a las palabras.
            for espacio in ["", " "] {
                let consulta = format!("factura{espacio}{guiones}{espacio}. norte");
                let encontrados = titulos(&c, e.ana_ventas, &consulta).await;
                assert_eq!(encontrados, ["Con"], "{consulta}");
            }
        }
    }
    let quinientos = "-".repeat(500);
    assert_eq!(encontrar(&c, e.ana_ventas, &quinientos).await, []);
    // Uno solo antes de una palabra la excluye; dentro, la deja unida.
    assert_eq!(titulos(&c, e.ana_ventas, "factura -norte").await, ["Sin"]);
    nota(&c, e.ana_ventas, "Clave", "va el ZX-81-b").await;
    assert_eq!(titulos(&c, e.ana_ventas, "zx-81-b").await, ["Clave"]);
}

#[tokio::test]
async fn excluir_vale_con_y_sin_acentos() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.ana_ventas, "Sola", "factura").await;
    nota(&c, e.ana_ventas, "Con", "factura con antigüedad laboral").await;
    nota(&c, e.ana_ventas, "Sin", "factura con antiguedad laboral").await;

    for excluida in [
        "-antigüedad",
        "-antiguedad",
        "-\"antigüedad laboral\"",
        "-\"antiguedad laboral\"",
    ] {
        let consulta = format!("factura {excluida}");
        assert_eq!(titulos(&c, e.ana_ventas, &consulta).await, ["Sola"]);
    }
}

/// Entre comillas, el guion es parte de lo que se busca.
#[tokio::test]
async fn una_frase_puede_empezar_con_guion() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.ana_ventas, "Frío", "el congelador va a -5 grados").await;
    nota(&c, e.ana_ventas, "Tibio", "el congelador va a 8 grados").await;

    for (consulta, esperado) in [
        ("\"-5 grados\"", "Frío"),
        ("congelador \"-5 grados\"", "Frío"),
        ("congelador -\"-5 grados\"", "Tibio"),
        ("congelador -\"8 grados\"", "Frío"),
        ("congelador -8", "Frío"),
    ] {
        let encontrados = titulos(&c, e.ana_ventas, consulta).await;
        assert_eq!(encontrados, [esperado], "{consulta}");
    }
}

/// Repetir lo mismo, aunque cambie el plural o el orden, no da más trabajo.
#[tokio::test]
async fn lo_repetido_se_busca_una_vez() {
    let b = base_de_prueba().await;
    for (repetida, sencilla) in [
        ("+factura\n\n+facturas\n\n+factura", "+factura"),
        ("+factura\n+facturas", "+factura"),
        ("+nómina\n\n+nomina", "+nomina"),
        (
            "+factura\n+norte\n\n+norte\n+facturas\n\n+sur",
            "+factura\n+norte\n\n+sur",
        ),
        ("+factura\n-sur\n\n-sur\n+factura\n-sur", "+factura\n-sur"),
        // Esto no es lo mismo.
        ("+factura\n-sur\n\n+factura", "+factura\n-sur\n\n+factura"),
    ] {
        let leidas: Vec<String> = sqlx::query_scalar(
            "SELECT interpretar_consulta(consulta)::text FROM unnest($1::text[]) consulta",
        )
        .bind([repetida, sencilla])
        .fetch_all(&b.propietario)
        .await
        .unwrap();
        assert_eq!(leidas[0], leidas[1], "{repetida}");
    }
    let distintas: i32 = sqlx::query_scalar(
        "SELECT numnode((interpretar_consulta(E'+factura\\n-sur\\n\\n+factura')).cualquiera)",
    )
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert_eq!(distintas, 6);
}

#[tokio::test]
async fn hasta_16_palabras_distintas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let frase = "¿Cuál es el estado de la factura que el proveedor de la bodega del norte le \
                 mandó a la empresa, y por qué no se ha pagado en lo que va de este mes ni en \
                 el otro, si ya se había hablado con ellos?";
    nota(&c, e.ana_ventas, "Nota", &format!("zafiro. {frase}")).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let palabras = |cuantas: usize, union: &str| {
        let otras: Vec<String> = (1..cuantas).map(|i| format!("x{i}")).collect();
        format!("zafiro{union}{}", otras.join(union))
    };

    // Repetir no cuenta, tampoco en plural o con mayúsculas. «De», «la» y otras así, tampoco.
    for consulta in [
        palabras(16, " ").replace("zafiro x1", "zafiro OR x1"),
        "zafiro ".repeat(60),
        "zafiro ZAFIRO OR Zafiros ".repeat(20),
        format!("zafiro OR {} de la el que en OR zafiros", palabras(16, " ")),
        frase.to_owned(),
    ] {
        let encontrados = titulos(&c, e.ana_ventas, &consulta).await;
        assert_eq!(encontrados, ["Nota"], "{consulta}");
    }
    for consulta in [
        format!("zafiro OR {}", palabras(17, " ")),
        palabras(17, " "),
        // Sin espacios también son varias.
        palabras(17, ","),
        palabras(17, "-"),
        format!("\"{}\"", palabras(17, " ")),
        format!("{} -x17", palabras(16, " ")),
    ] {
        let consulta = consulta.replace(' ', "+").replace('"', "%22");
        assert_eq!(
            ana.get(&format!("/api/buscar?q={consulta}")).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                r#"{"error":"Busca como máximo 16 palabras distintas, sin contar las comunes como «de» o «la»."}"#
                    .to_owned()
            )
        );
    }
}

#[tokio::test]
async fn hasta_8_alternativas_distintas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.ana_ventas, "Nota", "zafiro").await;
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let ocho = "zafiro OR x1 OR x2 OR x3 OR x4 OR x5 OR x6 OR x7";

    // No cuentan las repetidas, aunque cambie el orden o el plural, ni las que no buscan nada.
    for consulta in [
        ocho.to_owned(),
        format!("{ocho} OR Zafiros OR x7 OR ZAFIRO"),
        format!("{ocho} OR de OR la OR -x9 OR ... OR"),
        "zafiro x1 OR x1 zafiros OR ".repeat(10) + ocho.rsplit_once(" OR ").unwrap().0,
    ] {
        let encontrados = titulos(&c, e.ana_ventas, &consulta).await;
        assert_eq!(encontrados, ["Nota"], "{consulta}");
    }
    for consulta in [
        format!("{ocho} OR x8"),
        format!("{ocho} OR x7 -x6"),
        format!("{ocho} OR x6 x7"),
    ] {
        let consulta = consulta.replace(' ', "+");
        assert_eq!(
            ana.get(&format!("/api/buscar?q={consulta}")).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                r#"{"error":"Busca como máximo 8 alternativas distintas separadas con «OR»."}"#
                    .to_owned()
            )
        );
    }
}

/// Con cada alternativa de varias palabras, señalarlas podía costar el doble.
#[tokio::test]
async fn muchas_alternativas_no_agotan_la_base() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let palabras = ["k1", "k2", "k3", "k4", "k5", "k6", "k7", "k8", "k9"];
    nota(&c, e.ana_ventas, "Nota", &palabras.join(" ")).await;
    let alternativas: Vec<String> = palabras.windows(2).map(|dos| dos.join(" ")).collect();
    assert_eq!(alternativas.len(), 8);

    let fichas = encontrar(&c, e.ana_ventas, &alternativas.join(" OR ")).await;

    assert_eq!(fichas.len(), 1);
}

#[tokio::test]
async fn si_la_base_no_termina_se_dice_que_hacer() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let reemplazar = async |cuerpo: &str| {
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE OR REPLACE FUNCTION buscar_candidatos(consulta text, n integer)
                 RETURNS TABLE (id uuid, rango real)
                 LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = public, pg_temp
                 AS $$ BEGIN {cuerpo}; END $$"
        )))
        .execute(&b.propietario)
        .await
        .unwrap();
    };

    reemplazar("PERFORM pg_sleep(30)").await;
    let inicio = Instant::now();
    let respuesta = ana.get("/api/buscar?q=norte").await;
    let tardo = inicio.elapsed();
    assert_eq!(
        respuesta,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"error":"La búsqueda tardó demasiado. Usa palabras más específicas."}"#.to_owned()
        )
    );
    assert!(tardo >= Duration::from_secs(3), "{tardo:?}");
    assert!(tardo < Duration::from_secs(10), "{tardo:?}");

    // PostgreSQL dice así que una consulta es demasiado enredada.
    reemplazar("RAISE 'too complex' USING ERRCODE = '54000'").await;
    let respuesta = ana.get("/api/buscar?q=norte").await;
    assert_eq!(respuesta, (StatusCode::OK, SIN_RESULTADOS.to_owned()));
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
        assert_eq!(buscar(&c, &ana, &consulta).await.unwrap().fichas, []);
    }
    let larga = buscar(&c, &ana, &"a".repeat(501)).await;
    assert!(matches!(larga, Err(ErrorBusqueda::ConsultaLarga)));
}

// API

#[tokio::test]
async fn la_api_busca_y_abre() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let documento = nota(
        &c,
        e.ana_ventas,
        "Precios",
        "\n\nEl zafiro\ncuesta 5 [[cliente:Joyas]]",
    )
    .await;
    let fragmento = fragmento_de(&b, documento, 1).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;

    let (codigo, cuerpo) = ana.get("/api/buscar?q=Zafir%C3%B3").await;
    assert_eq!(codigo, StatusCode::OK);
    let resultado: Value = serde_json::from_str(&cuerpo).unwrap();
    let fecha = resultado["fichas"][0]["fecha"].clone();
    let nodo = resultado["nodos"][0]["id"].clone();
    assert_eq!(
        resultado,
        json!({
            "fichas": [{
                "fragmento": fragmento,
                "documento": documento,
                "titulo": "Precios",
                "ubicacion": "renglón 3",
                "extracto": "El zafiro cuesta 5 [[cliente:Joyas]]",
                "fecha": fecha,
            }],
            "nodos": [{ "id": nodo, "nombre": "Joyas", "tipo": "entidad" }],
        })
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
            "texto": "\n\nEl zafiro\ncuesta 5 [[cliente:Joyas]]",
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
            (StatusCode::OK, SIN_RESULTADOS.to_owned()),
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

/// Lo que tarda una respuesta no debe decir si hay algo ajeno.
#[tokio::test]
async fn las_lecturas_responden_en_pasos_de_tiempo() {
    const PASO: Duration = Duration::from_secs(2);
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    b.config.paso = PASO;
    b.config.conexiones_de_lectura = 1;
    b.bases = Bases::conectar(&b.config).await.unwrap();
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let abrir = |id: Uuid| format!("/api/fragmentos/{id}");
    let nodo = |id: Uuid| format!("/api/nodos/{id}");

    for (ruta, codigo) in [
        ("/api/buscar?q=norte".to_owned(), StatusCode::OK),
        ("/api/buscar?q=acero".to_owned(), StatusCode::OK),
        ("/api/buscar?q=".to_owned(), StatusCode::OK),
        (abrir(e.cotizacion.fragmento), StatusCode::OK),
        (abrir(e.factura.fragmento), StatusCode::NOT_FOUND),
        (abrir(Uuid::new_v4()), StatusCode::NOT_FOUND),
        (abrir(Uuid::nil()) + "x", StatusCode::NOT_FOUND),
        (nodo(e.nodo_comun), StatusCode::OK),
        (nodo(e.factura.nodo), StatusCode::NOT_FOUND),
        (nodo(Uuid::new_v4()), StatusCode::NOT_FOUND),
        (nodo(e.nodo_comun) + "/vecinos", StatusCode::OK),
        (nodo(e.factura.nodo) + "/vecinos", StatusCode::NOT_FOUND),
    ] {
        let inicio = Instant::now();
        let respuesta = async { (ana.get(&ruta).await.0, inicio.elapsed()) };
        // Mientras espera ya soltó la única conexión y los lugares que son de todos.
        let mientras = async {
            tokio::time::sleep(PASO / 2).await;
            let todas = (0..7).map(|_| ana.contexto.lecturas.tomar(Uuid::new_v4(), Lectura::Otra));
            assert!(join_all(todas).await.iter().all(Option::is_some));
            drop(b.bases.leer_como(e.ana_ventas).await.unwrap());
            inicio.elapsed()
        };
        let ((obtenido, tardo), libre) = tokio::join!(respuesta, mientras);

        assert_eq!(obtenido, codigo, "{ruta}");
        assert!(tardo >= PASO && tardo < PASO * 2, "{ruta}: {tardo:?}");
        assert!(libre < PASO, "{ruta}: la conexión seguía ocupada");
    }
}

const UN_MOMENTO: Duration = Duration::from_millis(400);

/// Con la máquina ocupada pueden ser varios pasos, pero siempre completos.
fn en_un_borde(tardo: Duration, paso: Duration) -> bool {
    tardo.as_millis() % paso.as_millis() < UN_MOMENTO.as_millis()
}

/// Quien pide puede elegir cuánto espera por sus propios turnos. Si esa espera contara, también
/// elegiría dónde cae el borde del paso, y podría medir el trabajo con tanta precisión como
/// quisiera.
#[tokio::test]
async fn el_paso_no_cuenta_la_espera_por_un_turno_propio() {
    const PASO: Duration = Duration::from_secs(2);
    const ESPERA: Duration = Duration::from_millis(700);
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    b.config.paso = PASO;
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let Contexto {
        peticiones,
        lecturas,
        ..
    } = &ana.contexto;
    let ruta = format!("/api/nodos/{}", e.nodo_comun);

    let generales = join_all((0..4).map(|_| peticiones.tomar(e.ana_ventas))).await;
    let del_grafo = join_all((0..2).map(|_| lecturas.tomar(e.ana_ventas, Lectura::Grafo))).await;
    let inicio = Instant::now();
    let soltar = async {
        tokio::time::sleep(ESPERA).await;
        drop(generales);
        tokio::time::sleep(ESPERA).await;
        drop(del_grafo);
    };
    let ((codigo, _), ()) = tokio::join!(ana.get(&ruta), soltar);
    let tardo = inicio.elapsed();
    assert_eq!(codigo, StatusCode::OK);
    let despues = tardo.saturating_sub(ESPERA * 2);
    assert!(despues >= PASO && en_un_borde(despues, PASO), "{tardo:?}");
}

/// Un turno propio que se soltara antes de la respuesta diría cuánto tardó de verdad.
#[tokio::test]
async fn los_turnos_de_quien_lee_duran_hasta_la_respuesta() {
    const PASO: Duration = Duration::from_secs(2);
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    b.config.paso = PASO;
    let [ana] = clientes(&mut b, [e.ana_ventas]).await;
    let Contexto {
        peticiones,
        lecturas,
        ..
    } = &ana.contexto;
    let nodo = format!("/api/nodos/{}", e.nodo_comun);

    for (ruta, cuantas, tipo) in [
        (
            format!("/api/fragmentos/{}", e.cotizacion.fragmento),
            4,
            Lectura::Otra,
        ),
        ("/api/buscar?q=norte".to_owned(), 2, Lectura::Busqueda),
        (nodo.clone(), 2, Lectura::Grafo),
        (nodo + "/vecinos", 2, Lectura::Grafo),
    ] {
        for se_va in [false, true] {
            let inicio = Instant::now();
            let primeras = async {
                let todas = join_all((0..cuantas).map(|_| ana.get(&ruta)));
                if se_va {
                    assert!(timeout(UN_MOMENTO, todas).await.is_err());
                } else {
                    let respuestas = todas.await;
                    assert!(respuestas.iter().all(|r| r.0 == StatusCode::OK));
                }
            };
            let siguiente = async {
                tokio::time::sleep(PASO / 2).await;
                // Los lugares de todos ya están libres; de los suyos, solo los que no usa.
                let ajenos = (0..3).map(|_| lecturas.tomar(Uuid::new_v4(), tipo));
                assert!(join_all(ajenos).await.iter().all(Option::is_some), "{ruta}");
                let propios = (0..4).map(|_| timeout(UN_MOMENTO, peticiones.tomar(e.ana_ventas)));
                let libres = join_all(propios).await.iter().flatten().flatten().count();
                assert_eq!(libres, 4 - cuantas, "{ruta}, se va: {se_va}");
                while match tipo {
                    Lectura::Otra => peticiones.tomar(e.ana_ventas).await.is_none(),
                    _ => lecturas.tomar(e.ana_ventas, tipo).await.is_none(),
                } {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                inicio.elapsed()
            };
            let ((), entro) = tokio::join!(primeras, siguiente);
            assert!(
                entro >= PASO && en_un_borde(entro, PASO),
                "{ruta}, se va: {se_va}: {entro:?}"
            );
        }
    }
}

/// Con las búsquedas detenidas en la base.
#[tokio::test]
async fn hay_un_maximo_de_busquedas_a_la_vez() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    let [ana, beto, luis] = clientes(&mut b, [e.ana_ventas, e.beto_compras, e.luis_ventas]).await;
    let ruta = "/api/buscar?q=norte";
    let lleno = (
        StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":"Hay demasiadas búsquedas a la vez. Intenta de nuevo en un segundo."}"#
            .to_owned(),
    );
    let mut otra = b.administrador().await;
    let mut candado = otra.begin().await.unwrap();
    sqlx::query("LOCK TABLE fragmentos IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *candado)
        .await
        .unwrap();

    // Ana se va sin esperar: sus dos búsquedas siguen en la base y ocupan sus turnos.
    let dos = async { tokio::join!(ana.get(ruta), ana.get(ruta)) };
    assert!(timeout(UN_MOMENTO, dos).await.is_err(), "no esperaron");
    // La tercera de Ana espera un segundo, sin quitarle a Beto el lugar que queda.
    let inicio = Instant::now();
    let tercera = async { (ana.get(ruta).await, inicio.elapsed()) };
    let una = timeout(UN_MOMENTO, beto.get(ruta));
    let ((respuesta, tardo), una) = tokio::join!(tercera, una);
    assert_eq!(respuesta, lleno);
    assert!(tardo >= Duration::from_secs(1), "no esperó: {tardo:?}");
    assert!(una.is_err(), "no esperó");
    // Tres en total: quien llega después espera un segundo, sin ocupar una conexión.
    let inicio = Instant::now();
    let espera = async { (luis.peticion(ruta).await, inicio.elapsed()) };
    let mientras = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let conexiones = [(); 2].map(|()| b.bases.leer_como(e.luis_ventas));
        timeout(UN_MOMENTO, join_all(conexiones)).await.is_ok()
    };
    let ((respuesta, tardo), conexiones) = tokio::join!(espera, mientras);
    assert!(conexiones, "la espera ocupó una conexión");
    assert_eq!(respuesta.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(respuesta.headers()[header::RETRY_AFTER], "1");
    assert!(tardo >= Duration::from_secs(1), "no esperó: {tardo:?}");
    // Todavía hay conexiones para validar tokens.
    let vacia = timeout(UN_MOMENTO, luis.get("/api/buscar?q=")).await;
    assert_eq!(vacia.expect("no hubo conexión").0, StatusCode::OK);

    // Si en ese segundo se desocupa un lugar, se atiende.
    let desocupar = async {
        tokio::time::sleep(UN_MOMENTO).await;
        candado.rollback().await.unwrap();
    };
    let ((codigo, _), ()) = tokio::join!(luis.get(ruta), desocupar);
    assert_eq!(codigo, StatusCode::OK);
}

/// Cada búsqueda tarda, como con muchos documentos.
async fn busquedas_lentas(b: &BasePrueba) {
    sqlx::raw_sql(
        "ALTER FUNCTION buscar_candidatos(text, integer) RENAME TO buscar_de_verdad;
         CREATE FUNCTION buscar_candidatos(consulta text, n integer)
             RETURNS TABLE (id uuid, rango real)
             LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = public, pg_temp
             AS $$ BEGIN
                 PERFORM pg_sleep(0.2);
                 RETURN QUERY SELECT * FROM buscar_de_verdad(consulta, n);
             END $$;
         GRANT EXECUTE ON FUNCTION buscar_candidatos(text, integer) TO cerebro_lector;",
    )
    .execute(&b.propietario)
    .await
    .unwrap();
}

/// Una IA suele mandar varias búsquedas juntas.
#[tokio::test]
async fn cuatro_busquedas_juntas_de_un_sujeto_se_atienden() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    b.config.paso = Duration::from_millis(100);
    let [ana] = clientes(&mut b, [e.ana_ventas]).await;
    busquedas_lentas(&b).await;
    let nodo = format!("/api/nodos/{}", e.nodo_comun);
    let vecinos = format!("{nodo}/vecinos");
    let busqueda = "/api/buscar?q=norte";

    for rutas in [[busqueda; 4], [&nodo, &vecinos, &nodo, &vecinos]] {
        for (codigo, cuerpo) in join_all(rutas.map(|ruta| ana.get(ruta))).await {
            assert_eq!(codigo, StatusCode::OK, "{cuerpo}");
        }
    }
}

/// Al arrancar, abrir las conexiones retrasa hasta los rechazos. Donde se mide el reparto de
/// turnos, se abren antes.
async fn abrir_conexiones(cliente: &Cliente, sujeto: Uuid) {
    let conexiones = (0..10).map(|_| cliente.contexto.bases.leer_como(sujeto));
    assert!(join_all(conexiones).await.iter().all(Result::is_ok));
}

#[tokio::test]
async fn quien_busca_mucho_no_detiene_a_los_demas() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    let [ana, beto] = clientes(&mut b, [e.ana_ventas, e.beto_compras]).await;
    busquedas_lentas(&b).await;
    abrir_conexiones(&ana, e.ana_ventas).await;

    let muchas = join_all((0..150).map(async |_| {
        let inicio = Instant::now();
        (ana.get("/api/buscar?q=norte").await.0, inicio.elapsed())
    }));
    let otra = async {
        let mut tardaron = Vec::new();
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let inicio = Instant::now();
            let codigo = beto.get("/api/buscar?q=acero").await.0;
            assert_eq!(codigo, StatusCode::OK);
            tardaron.push(inicio.elapsed());
        }
        tardaron.into_iter().max().unwrap()
    };
    let (muchas, tardo) = tokio::join!(muchas, otra);

    assert!(tardo < Duration::from_secs(1), "{tardo:?}");
    let atendidas = muchas
        .iter()
        .filter(|(codigo, _)| *codigo == StatusCode::OK);
    assert!(atendidas.count() >= 4);
    // Las que no caben ni esperando.
    let de_inmediato = muchas.iter().filter(|(codigo, tardo)| {
        *codigo == StatusCode::TOO_MANY_REQUESTS && *tardo < Duration::from_secs(1)
    });
    assert!(de_inmediato.count() >= 100);
}

/// Cada apertura tarda, como con muchos documentos.
async fn aperturas_lentas(b: &BasePrueba) {
    sqlx::raw_sql(
        "CREATE OR REPLACE FUNCTION fragmento_para_abrir(fragmento uuid) RETURNS uuid
             LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = public, pg_temp
             AS $$ BEGIN PERFORM pg_sleep(0.2); RETURN fragmento; END $$",
    )
    .execute(&b.propietario)
    .await
    .unwrap();
}

#[tokio::test]
async fn quien_pide_mucho_no_detiene_a_los_demas() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    let [ana, beto] = clientes(&mut b, [e.ana_ventas, e.beto_compras]).await;
    aperturas_lentas(&b).await;
    abrir_conexiones(&ana, e.ana_ventas).await;
    let ruta = format!("/api/fragmentos/{}", e.cotizacion.fragmento);

    let muchas = join_all((0..150).map(async |_| {
        let inicio = Instant::now();
        (ana.get(&ruta).await, inicio.elapsed())
    }));
    let otra = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let inicio = Instant::now();
        let codigo = beto.get("/api/buscar?q=acero").await.0;
        (codigo, inicio.elapsed())
    };
    let (muchas, (codigo, tardo)) = tokio::join!(muchas, otra);

    assert_eq!(codigo, StatusCode::OK);
    assert!(tardo < Duration::from_secs(1), "{tardo:?}");
    let (abiertas, rechazadas): (Vec<_>, Vec<_>) = muchas
        .into_iter()
        .partition(|((codigo, _), _)| *codigo == StatusCode::OK);
    assert!(abiertas.len() >= 4, "{}", abiertas.len());
    // Solo caben dieciséis esperando: las demás no llenan la espera.
    let de_inmediato = rechazadas
        .iter()
        .filter(|(_, tardo)| *tardo < Duration::from_secs(1));
    let de_inmediato = de_inmediato.count();
    assert!(de_inmediato >= 100, "{de_inmediato}");
    for (respuesta, _) in rechazadas {
        assert_eq!(
            respuesta,
            (
                StatusCode::TOO_MANY_REQUESTS,
                r#"{"error":"Tienes demasiadas peticiones a la vez. Intenta de nuevo en un segundo."}"#
                    .to_owned()
            )
        );
    }
    // Todos los turnos quedaron libres.
    let cuatro = || join_all((0..4).map(|_| ana.get(&ruta)));
    let otras = cuatro().await;
    assert!(otras.iter().all(|(codigo, _)| *codigo == StatusCode::OK));

    // Irse no sirve para saltarse el límite: el turno se libera cuando la base termina.
    let un_poco = Duration::from_millis(100);
    assert!(timeout(un_poco, cuatro()).await.is_err(), "no tardaron");
    let peticiones = &ana.contexto.peticiones;
    let turno = timeout(Duration::from_millis(10), peticiones.tomar(e.ana_ventas)).await;
    assert!(turno.is_err(), "el turno quedó libre antes de tiempo");
    assert!(peticiones.tomar(e.ana_ventas).await.is_some());
}

// Rapidez

const FRAGMENTOS: i32 = 500_000;
const POR_DOCUMENTO: i32 = 10;
/// Con una palabra y con varias.
const LIMITE_UNA: Duration = Duration::from_millis(300);
const LIMITE_VARIAS: Duration = Duration::from_millis(500);
const VECES: usize = 21;
/// Un solo fragmento ajeno trae esto.
const SECRETO: &str = "Reservado: el sueldo de Mariana Quiroz es 48250 pesos";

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
    sqlx::query("UPDATE fragmentos SET texto = $1 WHERE id = md5('f1-1')::uuid")
        .bind(SECRETO)
        .execute(&mut admin)
        .await
        .unwrap();
    sembrar_grafo(&mut admin).await;
    sembrar_nodos_ajenos(&mut admin).await;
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

/// «popular» está en 100,000 fragmentos, los dos primeros de cada documento, y se conecta con
/// 500 productos y con 10,000 clientes. «ajeno» está en 45,000, todos de compras.
async fn sembrar_grafo(admin: &mut PgConnection) {
    sqlx::raw_sql(
        "SET session_replication_role = replica;
         CREATE TEMP TABLE m AS
             SELECT md5('f' || d || '-' || orden)::uuid AS fragmento,
                    md5('d' || d)::uuid AS documento, d, orden,
                    'producto ' || abs(hashint4(d * 2 + orden) % 500) AS producto,
                    'cliente ' || d AS cliente
             FROM generate_series(1, 50000) d, generate_series(0, 2) orden;
         INSERT INTO nodos (id, tipo)
             SELECT md5(nodo)::uuid, 'entidad' FROM (
                 VALUES ('popular'), ('ajeno')
                 UNION ALL SELECT DISTINCT producto FROM m WHERE orden < 2
                 UNION ALL SELECT cliente FROM m WHERE orden = 0 AND d % 5 < 1
             ) n (nodo);
         INSERT INTO menciones (nodo_id, fragmento_id, documento_id, nombre_visto)
             SELECT md5('popular')::uuid, fragmento, documento, 'Mi Empresa ' || d % 3
                 FROM m WHERE orden < 2
             UNION ALL SELECT md5(producto)::uuid, fragmento, documento, producto
                 FROM m WHERE orden < 2
             UNION ALL SELECT md5(cliente)::uuid, fragmento, documento, cliente
                 FROM m WHERE orden = 0 AND d % 5 < 1
             UNION ALL SELECT md5('ajeno')::uuid, fragmento, documento, 'Ajeno'
                 FROM m WHERE orden = 2 AND d % 10 > 0;
         INSERT INTO conexiones (id, origen, destino, tipo)
             SELECT DISTINCT md5('vende ' || producto)::uuid, md5('popular')::uuid,
                    md5(producto)::uuid, 'vende'
                 FROM m WHERE orden < 2
             UNION ALL SELECT md5('compra ' || cliente)::uuid, md5(cliente)::uuid,
                    md5('popular')::uuid, 'compra'
                 FROM m WHERE orden = 0 AND d % 5 < 1;
         INSERT INTO pruebas (conexion_id, fragmento_id, documento_id, metodo)
             SELECT md5('vende ' || producto)::uuid, fragmento, documento, 'regla'
                 FROM m WHERE orden < 2
             UNION ALL SELECT md5('compra ' || cliente)::uuid, fragmento, documento, 'regla'
                 FROM m WHERE orden = 0 AND d % 5 < 1;
         DROP TABLE m;",
    )
    .execute(admin)
    .await
    .unwrap();
}

const NODOS_AJENOS: usize = 1_000_000;

/// Un millón de nodos de documentos que no están en la prueba, cada uno con su mención y su
/// conexión. Así las tablas y los índices del grafo tienen el tamaño de una empresa de años.
async fn sembrar_nodos_ajenos(admin: &mut PgConnection) {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE TEMP TABLE m AS
             SELECT i, gen_random_uuid() AS nodo, gen_random_uuid() AS conexion,
                    md5('ajeno ' || i / 10)::uuid AS fragmento
             FROM generate_series(0, {NODOS_AJENOS} - 1) i;
         CREATE UNIQUE INDEX ON m (i);
         ANALYZE m;
         INSERT INTO nodos (id, tipo) SELECT nodo, 'dato' FROM m;
         INSERT INTO nodo_identificadores (nodo_id, clase, valor)
             SELECT nodo, 'nombre', 'dato:ajeno ' || i FROM m;
         INSERT INTO menciones (nodo_id, fragmento_id, documento_id, nombre_visto)
             SELECT nodo, fragmento, fragmento, 'ajeno ' || i FROM m;
         INSERT INTO conexiones (id, origen, destino, tipo)
             SELECT a.conexion, a.nodo, b.nodo, 'es'
             FROM m a JOIN m b ON b.i = (a.i + {SALTO}) % {NODOS_AJENOS};
         INSERT INTO pruebas (conexion_id, fragmento_id, documento_id, metodo)
             SELECT conexion, fragmento, fragmento, 'regla' FROM m;
         DROP TABLE m;"
    )))
    .execute(admin)
    .await
    .unwrap();
}

/// Entre un nodo ajeno y el que sigue en su cadena: los de una lista quedan repartidos.
const SALTO: usize = 487;

/// Una lista de esos nodos, cuarenta por fragmento y cada uno conectado con el siguiente si
/// lleva enlaces. Solo existen los que empiezan con «ajeno».
fn lista_de_nodos(inicio: &str, desde: usize, cuantos: usize, enlaces: bool) -> Vec<Extraccion> {
    let nombre = |i: usize| format!("{inicio} {}", (desde + i * SALTO) % NODOS_AJENOS);
    let renglon = |i: usize| match i + 1 {
        sigue if enlaces && sigue % 40 > 0 && sigue < cuantos => {
            format!("[[dato:{}|es|dato:{}]]", nombre(i), nombre(sigue))
        }
        _ => format!("[[dato:{}]]", nombre(i)),
    };
    let renglones: Vec<String> = (0..cuantos).map(renglon).collect();
    let partes: Vec<String> = renglones.chunks(40).map(|parte| parte.concat()).collect();
    let (extracciones, incompleta) = extraer_todo(partes.iter().map(String::as_str));
    assert!(!incompleta);
    extracciones
}

/// Lo que trabaja la base con el turno del grafo para guardar eso.
async fn guardar_en_el_grafo(
    b: &BasePrueba,
    sujeto: Uuid,
    extracciones: &[Extraccion],
) -> Duration {
    let documento = Uuid::new_v4();
    let fragmentos: Vec<Uuid> = extracciones.iter().map(|_| Uuid::new_v4()).collect();
    sqlx::query(
        "WITH d AS (INSERT INTO documentos (id, titulo, clase, subido_por)
                    VALUES ($1, 'Lista', 'archivo', $2)),
         v AS (INSERT INTO versiones (id, documento_id, numero, huella, tipo_mime, tamano,
                                      ruta_relativa, lectura, vigente)
               VALUES ($1, $1, 1, '', 'text/plain', 1, 'x', 'lista', true))
         INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         SELECT id, $1, $1, orden, '{}', 'x' FROM unnest($3) WITH ORDINALITY f (id, orden)",
    )
    .bind(documento)
    .bind(sujeto)
    .bind(&fragmentos)
    .execute(&b.propietario)
    .await
    .unwrap();
    let partes = extracciones.iter().zip(&fragmentos);
    let partes: Vec<_> = partes.map(|(e, f)| e.para_guardar(*f)).collect();
    let mut tx = b.bases.escribir_como(sujeto).await.unwrap();
    let segundos: f64 = sqlx::query_scalar("SELECT guardar_extraccion($1, $2::jsonb)")
        .bind(documento)
        .bind(serde_json::to_string(&partes).unwrap())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    Duration::from_secs_f64(segundos)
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

/// Lo que tarda cada consulta, por mediana. Las alterna para que un momento lento de la máquina
/// les toque a todas.
async fn medianas<const N: usize>(
    c: &Contexto,
    sujeto: Uuid,
    consultas: [&str; N],
    fichas: usize,
) -> [Duration; N] {
    let mut tiempos = [(); N].map(|()| Vec::new());
    for _ in 0..VECES {
        for (consulta, suyos) in consultas.iter().zip(&mut tiempos) {
            let inicio = Instant::now();
            let encontradas = encontrar(c, sujeto, consulta).await;
            suyos.push(inicio.elapsed());
            assert_eq!(encontradas.len(), fichas, "{consulta}");
        }
    }
    tiempos.map(|mut suyos| {
        suyos.sort();
        suyos[VECES / 2]
    })
}

/// Lo que tardan la ficha y los vecinos de cada grupo de nodos, por mediana. Los pide todos
/// revueltos: con un orden fijo, lo que cambie en la máquina caería siempre del mismo lado.
async fn medianas_del_grafo<const N: usize>(
    c: &Contexto,
    sujeto: Uuid,
    grupos: [(Vec<Uuid>, usize); N],
) -> [[Duration; 2]; N] {
    let mut pedidos: Vec<(Uuid, usize, Uuid)> = grupos
        .iter()
        .enumerate()
        .flat_map(|(grupo, (ids, _))| ids.iter().map(move |id| (Uuid::new_v4(), grupo, *id)))
        .collect();
    pedidos.sort();
    let mut tiempos = [(); N].map(|()| [Vec::new(), Vec::new()]);
    for (_, grupo, nodo) in pedidos {
        let conocidos = grupos[grupo].1;
        let inicio = Instant::now();
        let ficha = ver_ficha(c, &sesion(sujeto), nodo).await.unwrap();
        tiempos[grupo][0].push(inicio.elapsed());
        assert_eq!(ficha.is_some(), conocidos > 0);
        let inicio = Instant::now();
        let vecindad = vecinos(c, &sesion(sujeto), nodo, None).await.unwrap();
        tiempos[grupo][1].push(inicio.elapsed());
        assert_eq!(vecindad.map_or(0, |v| v.vecinos.len()), conocidos);
    }
    tiempos.map(|suyos| {
        suyos.map(|mut suyos| {
            suyos.sort();
            suyos[suyos.len() / 2]
        })
    })
}

/// Con `--release -- --ignored --nocapture` muestra los tiempos. Los límites son para quien ve
/// una parte; al dueño, que lo ve todo, solo lo detiene el de la base.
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

    let repetida = ["factura"; 40].join(" OR ");
    let consultas = ["zafiro", "factura", "fácturas recibo OR factura", &repetida];
    let mut lentas = Vec::new();
    let tiempos = medianas(&c, e.luis_ventas, consultas, FICHAS).await;
    for (consulta, tiempo) in consultas.into_iter().zip(tiempos) {
        println!("ve 10 %, «{consulta}»: {} ms", tiempo.as_millis());
        let limite = if consulta.contains(' ') {
            LIMITE_VARIAS
        } else {
            LIMITE_UNA
        };
        if tiempo >= limite {
            lentas.push((consulta, tiempo));
        }
    }
    for consulta in consultas {
        let mut tomas = Vec::new();
        for _ in 0..5 {
            let inicio = Instant::now();
            match buscar(&c, &sesion(e.dueno), consulta).await {
                Ok(encontrado) => assert_eq!(encontrado.fichas.len(), FICHAS),
                Err(ErrorBusqueda::Tardanza) => println!("la base cortó la siguiente"),
                Err(error) => panic!("{error:?}"),
            }
            tomas.push(inicio.elapsed().as_millis());
        }
        println!("dueño, «{consulta}»: {tomas:?} ms");
    }

    // Un nodo popular, como el RFC de la propia empresa.
    let [popular, producto, ajeno]: [Uuid; 3] = sqlx::query_scalar(
        "SELECT md5(nodo)::uuid
         FROM unnest(ARRAY['popular', 'producto 7', 'ajeno']) WITH ORDINALITY u (nodo, lugar)
         ORDER BY lugar",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap()
    .try_into()
    .unwrap();
    // El popular de compras y, junto a él, clientes de sus documentos.
    let mut ajenos: Vec<Uuid> = sqlx::query_scalar(
        "SELECT md5('cliente ' || d)::uuid FROM generate_series(5, 50000, 10) d
         ORDER BY random() LIMIT 59",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap();
    ajenos.push(ajeno);
    let inexistentes = ajenos.iter().map(|id| Uuid::from_u128(id.as_u128() ^ 1));
    let nodos = [
        (vec![popular; VECES], 20),
        (vec![producto; VECES], 1),
        (ajenos.clone(), 0),
        (inexistentes.collect(), 0),
    ];
    let nombres = ["popular", "común", "ajeno", "inexistente"];
    let tiempos = medianas_del_grafo(&c, e.luis_ventas, nodos).await;
    for (nombre, [ficha, vecinos]) in nombres.into_iter().zip(tiempos) {
        println!("ve 10 %, nodo {nombre}: ficha {ficha:.1?}, vecinos {vecinos:.1?}");
        for tiempo in [ficha, vecinos] {
            if tiempo >= LIMITE_UNA {
                lentas.push((nombre, tiempo));
            }
        }
    }
    let [
        _,
        _,
        [ficha_ajena, vecinos_ajenos],
        [sin_ficha, sin_vecinos],
    ] = tiempos;
    let [del_popular, del_comun] = medianas_del_grafo(
        &c,
        e.dueno,
        [(vec![popular; VECES], 20), (vec![producto; VECES], 1)],
    )
    .await;
    println!("dueño, ficha y vecinos: popular {del_popular:.1?}, común {del_comun:.1?}");

    // Lo que tarda no debe decir si existe algo ajeno.
    let mut distintas = Vec::new();
    for (parte, con, sin) in [
        ("ficha", ficha_ajena, sin_ficha),
        ("vecinos", vecinos_ajenos, sin_vecinos),
    ] {
        if con.abs_diff(sin) > sin / 4 {
            distintas.push((parte, "", con, sin));
        }
    }
    for (existe, no_existe) in [
        ("quiroz", "quirozz"),
        ("mariana quiroz 48250", "mariana quiroz 48251"),
        ("\"sueldo de mariana\"", "\"mariana de sueldo\""),
        ("\"sueldo de mariana\"", "\"sueldo de marianna\""),
    ] {
        for relleno in ["", " OR xq1 OR xq2 OR xq3 OR xq4"] {
            let consultas = [existe, no_existe].map(|consulta| format!("{consulta}{relleno}"));
            let [con, sin] =
                medianas(&c, e.luis_ventas, consultas.each_ref().map(|c| &**c), 0).await;
            println!("ajena, «{existe}{relleno}»: {con:.1?}; sin ella: {sin:.1?}");
            if con.abs_diff(sin) > sin / 4 {
                distintas.push((existe, relleno, con, sin));
            }
        }
    }
    let sin_margen = margen_del_grafo(&b, e.ana_ventas).await;
    assert!(lentas.is_empty(), "{lentas:?}");
    assert!(distintas.is_empty(), "{distintas:?}");
    assert!(sin_margen.is_empty(), "{sin_margen:?}");
}

/// Lo que se espera al subir debe cubrir con holgura lo que trabaja la base, sean los nodos
/// nuevos o no. Devuelve las listas que no la tienen.
async fn margen_del_grafo(b: &BasePrueba, sujeto: Uuid) -> Vec<(usize, bool, bool, Duration)> {
    const VUELTAS: usize = 15;
    let mut casos = Vec::new();
    for cuantos in [2, 500, 1000, 2000] {
        for (enlaces, nuevos) in [(false, false), (false, true), (true, false), (true, true)] {
            for _ in 0..VUELTAS {
                casos.push((Uuid::new_v4(), cuantos, enlaces, nuevos));
            }
        }
    }
    // Revueltas, para que un momento lento de la máquina les toque a todas.
    casos.sort();
    let mut tiempos: BTreeMap<_, (Duration, Vec<Duration>)> = BTreeMap::new();
    for (al_azar, cuantos, enlaces, nuevos) in casos {
        let desde = (al_azar.as_u128() % NODOS_AJENOS as u128) as usize;
        let inicio = if nuevos {
            al_azar.simple().to_string()
        } else {
            "ajeno".to_owned()
        };
        let lista = lista_de_nodos(&inicio, desde, cuantos, enlaces);
        let limite = tiempo_en_el_grafo(Duration::from_millis(100), &lista);
        let trabajo = guardar_en_el_grafo(b, sujeto, &lista).await;
        let grupo = tiempos.entry((cuantos, enlaces, nuevos)).or_default();
        grupo.0 = limite;
        grupo.1.push(trabajo);
    }
    let mut sin_margen = Vec::new();
    for ((cuantos, enlaces, nuevos), (limite, mut suyos)) in tiempos {
        suyos.sort();
        let [mediana, mayor] = [suyos[VUELTAS / 2], suyos[VUELTAS - 1]];
        println!(
            "guardar {cuantos} nodos, enlaces {enlaces}, nuevos {nuevos}: mediana {mediana:.1?}, \
             mayor {mayor:.1?}, se esperan {limite:.1?}"
        );
        // Con la mediana: el disco a veces se detiene segundos, y no por lo que se guarda.
        if mediana * 3 > limite {
            sin_margen.push((cuantos, enlaces, nuevos, mediana));
        }
    }
    sin_margen
}
