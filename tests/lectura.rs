//! Leer archivos: el programa aparte, la cola y el obrero.

mod comun;

use std::fs::File;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cerebro::busqueda::buscar;
use cerebro::documentos::{a_papelera, cambiar_areas, restaurar, tiempo_en_el_grafo};
use cerebro::grafo::extraer_todo;
use cerebro::lector::{Falla, Lector, Leido, NoSeLeyo};
use cerebro::obrero::{CANDADO, Obrero};
use comun::{
    BasePrueba, CarpetaTemporal, base_de_prueba, dar_tokens, empresa, fragmento_de, persona,
    sesion, subir_archivo,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn lector() -> Lector {
    let programa = PathBuf::from(env!("CARGO_BIN_EXE_lector_de_prueba"));
    Lector::nuevo(programa, Duration::from_secs(30))
}

/// Lo que contesta el lector con un archivo que dice eso.
async fn leer_con(
    lector: &Lector,
    contenido: &str,
    extension: Option<&str>,
) -> Result<Leido, NoSeLeyo> {
    let carpeta = CarpetaTemporal::crear();
    let ruta = carpeta.0.join("original");
    std::fs::write(&ruta, contenido).unwrap();
    lector.leer(File::open(&ruta).unwrap(), extension).await
}

async fn leer(contenido: &str) -> Result<Leido, NoSeLeyo> {
    leer_con(&lector(), contenido, None).await
}

async fn contesta(respuesta: &Value) -> Result<Leido, NoSeLeyo> {
    leer(&format!("contesta\n{respuesta}")).await
}

fn respuesta(partes: Value) -> Value {
    json!({ "version": 7, "tipo": "application/pdf", "partes": partes,
            "incompleto": false, "falla": null })
}

#[tokio::test]
async fn lee_y_dice_donde_esta_cada_parte() {
    let leido = leer("Página uno\u{c}Año dos").await.unwrap();
    assert_eq!(leido.tipo, "application/pdf");
    assert_eq!(leido.partes[1].texto, "Año dos");
    assert_eq!(
        Value::Object(leido.partes[1].ubicacion.clone()),
        json!({ "pagina": 2 })
    );
    assert_eq!((leido.incompleto, leido.falla), (false, None));

    let cerrado = leer("falla\ncon_clave").await.unwrap();
    assert_eq!(cerrado.falla, Some(Falla::ConClave));
    assert_eq!(lector().version().await.unwrap(), 7);
}

#[tokio::test]
async fn el_que_se_cuelga_se_corta_a_tiempo() {
    let carpeta = CarpetaTemporal::crear();
    let rastro = carpeta.0.join("rastro");
    let programa = PathBuf::from(env!("CARGO_BIN_EXE_lector_de_prueba"));
    let lector = Lector::nuevo(programa, Duration::from_secs(2));
    let inicio = Instant::now();
    let orden = format!("cuelgate\n{}", rastro.display());

    let resultado = leer_con(&lector, &orden, None).await;

    assert!(matches!(resultado, Err(NoSeLeyo::Tardo)), "{resultado:?}");
    assert!(inicio.elapsed() < Duration::from_secs(20));
    // El programa ya no está: deja de crecer su rastro.
    let largo = || std::fs::metadata(&rastro).unwrap().len();
    let antes = largo();
    assert!(antes > 0, "nunca empezó");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(largo(), antes);
}

#[tokio::test]
async fn el_que_se_cae_no_tumba_nada() {
    let resultado = leer("caete").await;
    assert!(matches!(resultado, Err(NoSeLeyo::SeCayo)), "{resultado:?}");
    assert!(leer("Otro").await.is_ok());
}

#[tokio::test]
async fn sin_encierro_no_es_culpa_del_archivo() {
    let resultado = leer("no te encierres").await;
    assert!(
        matches!(resultado, Err(NoSeLeyo::NoArranca(_))),
        "{resultado:?}"
    );
    let ausente = Lector::nuevo("no-existe-este-lector".into(), Duration::from_secs(5));
    let resultado = leer_con(&ausente, "Hola", None).await;
    assert!(
        matches!(resultado, Err(NoSeLeyo::NoArranca(_))),
        "{resultado:?}"
    );
}

#[tokio::test]
async fn la_salida_sin_fin_se_corta() {
    let resultado = leer("no pares").await;
    assert!(
        matches!(resultado, Err(NoSeLeyo::RespuestaInvalida)),
        "{resultado:?}"
    );
}

#[tokio::test]
async fn no_recibe_las_claves() {
    assert!(std::env::var_os("PATH").is_some());
    let leido = leer("entorno").await.unwrap();
    let nombres = leido
        .partes
        .first()
        .map_or("", |parte| parte.texto.as_str());
    assert!(
        nombres.is_empty() || nombres.eq_ignore_ascii_case("SystemRoot"),
        "{nombres}"
    );
}

#[tokio::test]
async fn la_extension_no_lleva_nada_raro() {
    for (extension, llega) in [
        (Some("PDF"), "pdf"),
        (Some("--version"), "ninguna"),
        (Some("a/b"), "ninguna"),
        (Some("demasiado-larga"), "ninguna"),
        (Some("abcdefghijk"), "ninguna"),
        (None, "ninguna"),
    ] {
        let leido = leer_con(&lector(), "extension", extension).await.unwrap();
        assert_eq!(leido.partes[0].texto, llega, "{extension:?}");
    }
}

#[tokio::test]
async fn una_respuesta_rara_no_se_acepta() {
    let muchas = vec![json!({ "ubicacion": {}, "texto": "x" }); 5_001];
    let larga = json!([{ "ubicacion": {}, "texto": "x".repeat(10 * 1024 * 1024 + 1) }]);
    let mut sin_tipo = respuesta(json!([]));
    sin_tipo["tipo"] = "no es un tipo\n".into();
    let mut falla_nueva = respuesta(json!([]));
    falla_nueva["falla"] = "otra".into();
    for mala in [
        Value::from("texto"),
        json!({}),
        respuesta(json!(muchas)),
        respuesta(larga),
        sin_tipo,
        falla_nueva,
    ] {
        let resultado = contesta(&mala).await;
        assert!(
            matches!(resultado, Err(NoSeLeyo::RespuestaInvalida)),
            "{resultado:?}"
        );
    }
    assert!(matches!(
        leer("contesta\n").await,
        Err(NoSeLeyo::RespuestaInvalida)
    ));
}

#[tokio::test]
async fn las_ubicaciones_desconocidas_se_quitan() {
    let partes = json!([
        { "ubicacion": { "pagina": 3, "area": "ventas", "renglon": 9 }, "texto": "uno" },
        { "ubicacion": { "pagina": "3", "fila": -1, "diapositiva": 0 }, "texto": "dos" },
        { "ubicacion": { "hoja": " Nóminas ", "fila": 2 }, "texto": "tres" },
        { "ubicacion": { "archivo": "a\u{202e}fdp.exe", "hoja": "h".repeat(101) }, "texto": "cuatro" },
        { "ubicacion": { "archivo": "carpeta/x.docx" }, "texto": "cin\u{0}co" },
    ]);
    let leido = contesta(&respuesta(partes)).await.unwrap();
    let ubicaciones: Vec<Value> = leido
        .partes
        .iter()
        .map(|p| Value::Object(p.ubicacion.clone()))
        .collect();
    assert_eq!(
        ubicaciones,
        [
            json!({ "pagina": 3 }),
            json!({}),
            json!({ "hoja": "Nóminas", "fila": 2 }),
            json!({}),
            json!({ "archivo": "carpeta/x.docx" }),
        ]
    );
    assert_eq!(leido.partes[4].texto, "cinco");
}

// La cola

fn codigo<T>(resultado: sqlx::Result<T>) -> Option<String> {
    let error = resultado.err()?;
    Some(error.as_database_error()?.code()?.into_owned())
}

/// Un archivo que espera a que lo lean, con su ficha. Sin área queda por revisar.
async fn en_cola(b: &BasePrueba, de: Uuid, titulo: &str, area: Option<Uuid>) -> Uuid {
    let documento = Uuid::new_v4();
    sqlx::query(
        "WITH d AS (INSERT INTO documentos (id, titulo, clase, estado, subido_por)
                    VALUES ($1, $2, 'archivo', CASE WHEN $4::uuid IS NULL THEN 'por_revisar'
                                                    ELSE 'listo' END, $3)),
              a AS (INSERT INTO documento_areas SELECT $1, $4 WHERE $4 IS NOT NULL),
              v AS (INSERT INTO versiones (id, documento_id, numero, huella, tipo_mime, tamano,
                                           ruta_relativa, vigente, en_cola)
                    VALUES ($1, $1, 1, sha256($2::bytea), 'application/octet-stream', 1, $2, true,
                            clock_timestamp()))
         INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         VALUES (gen_random_uuid(), $1, $1, 0, '{}', $2)",
    )
    .bind(documento)
    .bind(titulo)
    .bind(de)
    .bind(area)
    .execute(&b.propietario)
    .await
    .unwrap();
    documento
}

/// La versión tiene el mismo identificador que su documento.
async fn tomar(obrero: &PgPool) -> Option<Uuid> {
    sqlx::query_scalar("SELECT version FROM tomar_lectura()")
        .fetch_optional(obrero)
        .await
        .unwrap()
}

async fn guardar(obrero: &PgPool, version: Uuid, texto: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT guardar_fragmentos($1, $2, '{1}', $3, $4)")
        .bind(version)
        .bind([Uuid::new_v4()])
        .bind([r#"{"pagina": 1}"#])
        .bind([texto])
        .fetch_one(obrero)
        .await
}

async fn terminar(obrero: &PgPool, version: Uuid, resultado: &str, motivo: Option<&str>) -> bool {
    sqlx::query_scalar("SELECT terminar_lectura($1, 'application/pdf', $2, $3, false, 1)")
        .bind(version)
        .bind(resultado)
        .bind(motivo)
        .fetch_one(obrero)
        .await
        .unwrap()
}

async fn devolver(obrero: &PgPool, version_lector: i32) {
    sqlx::query("SELECT devolver_lecturas($1)")
        .bind(version_lector)
        .execute(obrero)
        .await
        .unwrap();
}

/// Cómo va: el estado, el motivo y los intentos.
async fn estado(b: &BasePrueba, version: Uuid) -> (String, Option<String>, i32) {
    sqlx::query_as("SELECT lectura, error, intentos FROM versiones WHERE id = $1")
        .bind(version)
        .fetch_one(&b.propietario)
        .await
        .unwrap()
}

fn va(lectura: &str, motivo: Option<&str>, intentos: i32) -> (String, Option<String>, i32) {
    (lectura.to_owned(), motivo.map(str::to_owned), intentos)
}

/// Cuántos fragmentos con ese texto ve alguien.
async fn cuantos_ve(b: &BasePrueba, quien: Uuid, texto: &str) -> i64 {
    let mut tx = b.bases.leer_como(quien).await.unwrap();
    sqlx::query_scalar("SELECT count(*) FROM fragmentos WHERE texto = $1")
        .bind(texto)
        .fetch_one(&mut *tx)
        .await
        .unwrap()
}

#[tokio::test]
async fn una_persona_no_acapara_la_cola() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let acaparadora = persona(&b, "Acaparadora", e.ventas, "lector").await;
    let otra = persona(&b, "Otra", e.ventas, "lector").await;
    let mut suyos = Vec::new();
    for i in 0..20 {
        suyos.push(en_cola(&b, acaparadora, &format!("a{i}"), None).await);
    }
    let unico = en_cola(&b, otra, "b", None).await;

    let obrero = &b.bases.obrero;
    let orden = [
        tomar(obrero).await,
        tomar(obrero).await,
        tomar(obrero).await,
    ];

    assert_eq!(orden, [Some(suyos[0]), Some(unico), Some(suyos[1])]);
}

#[tokio::test]
async fn lo_de_la_papelera_espera_y_nadie_toma_lo_mismo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let quien = persona(&b, "Ana", e.ventas, "lector").await;
    let tirado = en_cola(&b, quien, "tirado", None).await;
    let uno = en_cola(&b, quien, "uno", None).await;
    let mover = async |estado: &str| {
        sqlx::query("UPDATE documentos SET estado = $2 WHERE id = $1")
            .bind(tirado)
            .bind(estado)
            .execute(&b.propietario)
            .await
            .unwrap();
    };
    mover("papelera").await;

    let obrero = &b.bases.obrero;
    let (a, z) = tokio::join!(tomar(obrero), tomar(obrero));
    let mut tomados = [a, z];
    tomados.sort();
    assert_eq!(tomados, [None, Some(uno)]);

    mover("por_revisar").await;
    assert_eq!(tomar(obrero).await, Some(tirado));
}

#[tokio::test]
async fn el_obrero_no_lee_tablas() {
    let b = base_de_prueba().await;
    for tabla in [
        "documentos",
        "versiones",
        "fragmentos",
        "sujetos",
        "turnos_de_lectura",
    ] {
        let orden = sqlx::AssertSqlSafe(format!("SELECT FROM {tabla}"));
        let resultado = sqlx::query(orden).execute(&b.bases.obrero).await;
        assert_eq!(codigo(resultado).as_deref(), Some("42501"), "{tabla}");
    }
    for reserva in [&b.bases.app, &b.bases.lector] {
        let resultado = sqlx::query("SELECT tomar_lectura()").execute(reserva).await;
        assert_eq!(codigo(resultado).as_deref(), Some("42501"));
    }
}

#[tokio::test]
async fn el_obrero_no_guarda_en_lo_que_no_tomo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let quien = persona(&b, "Ana", e.ventas, "lector").await;
    let documento = en_cola(&b, quien, "uno", None).await;
    let ficha = fragmento_de(&b, documento, 0).await;
    let obrero = &b.bases.obrero;
    let al_grafo = async || {
        let extraccion = json!([{ "fragmento": ficha, "conexiones": [],
            "nodos": [{ "clase": "rfc", "valor": "ANO010203AB1", "nombre": "ANO010203AB1" }] }]);
        let orden = sqlx::query("SELECT guardar_extraccion($1, $2::jsonb)");
        orden
            .bind(documento)
            .bind(extraccion.to_string())
            .execute(obrero)
            .await
    };

    assert!(!guardar(obrero, documento, "colado").await.unwrap());
    assert!(!terminar(obrero, documento, "lista", None).await);
    assert_eq!(codigo(al_grafo().await).as_deref(), Some("42501"));

    assert_eq!(tomar(obrero).await, Some(documento));
    assert!(guardar(obrero, documento, "leído").await.unwrap());
    al_grafo().await.unwrap();
    assert!(terminar(obrero, documento, "lista", None).await);
    // Ya terminó: no se le agrega más.
    assert!(!guardar(obrero, documento, "colado").await.unwrap());
    assert_eq!(codigo(al_grafo().await).as_deref(), Some("42501"));
    assert_eq!(cuantos_ve(&b, quien, "leído").await, 1);
    assert_eq!(cuantos_ve(&b, quien, "colado").await, 0);
    assert_eq!(estado(&b, documento).await, va("lista", None, 1));
}

#[tokio::test]
async fn lo_leido_hereda_las_areas_de_ahora() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ana = persona(&b, "Ana", e.ventas, "responsable").await;
    let vende = persona(&b, "Vende", e.ventas, "lector").await;
    let compra = persona(&b, "Compra", e.compras, "lector").await;
    let documento = en_cola(&b, ana, "uno", Some(e.ventas)).await;
    let obrero = &b.bases.obrero;
    assert_eq!(tomar(obrero).await, Some(documento));

    sqlx::query("UPDATE documento_areas SET area_id = $2 WHERE documento_id = $1")
        .bind(documento)
        .bind(e.compras)
        .execute(&b.propietario)
        .await
        .unwrap();
    assert!(guardar(obrero, documento, "contenido").await.unwrap());

    assert_eq!(cuantos_ve(&b, vende, "contenido").await, 0);
    assert_eq!(cuantos_ve(&b, compra, "contenido").await, 1);
}

#[tokio::test]
async fn dos_intentos_y_queda_con_error() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let quien = persona(&b, "Ana", e.ventas, "lector").await;
    let documento = en_cola(&b, quien, "uno", None).await;
    let obrero = &b.bases.obrero;

    // Un problema del disco no cuenta.
    assert_eq!(tomar(obrero).await, Some(documento));
    sqlx::query("SELECT aplazar_lectura($1, false)")
        .bind(documento)
        .execute(obrero)
        .await
        .unwrap();
    assert_eq!(estado(&b, documento).await, va("pendiente", None, 0));

    assert_eq!(tomar(obrero).await, Some(documento));
    devolver(obrero, 1).await;
    assert_eq!(estado(&b, documento).await, va("pendiente", None, 1));
    assert_eq!(tomar(obrero).await, Some(documento));
    devolver(obrero, 1).await;
    assert_eq!(estado(&b, documento).await, va("error", Some("se_cayo"), 2));
    assert_eq!(tomar(obrero).await, None);
}

#[tokio::test]
async fn lo_sin_lector_vuelve_con_un_lector_nuevo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let quien = persona(&b, "Ana", e.ventas, "lector").await;
    let [raro, roto] = [
        en_cola(&b, quien, "raro", None).await,
        en_cola(&b, quien, "roto", None).await,
    ];
    let obrero = &b.bases.obrero;
    tomar(obrero).await;
    tomar(obrero).await;
    assert!(terminar(obrero, raro, "sin_lector", Some("sin_lector")).await);
    assert!(terminar(obrero, roto, "error", Some("danado")).await);

    devolver(obrero, 1).await;
    assert_eq!(
        estado(&b, raro).await,
        va("sin_lector", Some("sin_lector"), 1)
    );
    devolver(obrero, 2).await;
    assert_eq!(estado(&b, raro).await, va("pendiente", None, 0));
    assert_eq!(estado(&b, roto).await, va("error", Some("danado"), 1));
}

// El obrero

fn obrero(b: &BasePrueba) -> Obrero {
    Obrero::nuevo(b.contexto(), lector())
}

/// Sube algo para que lo lea el lector falso, que hace lo que dice su primer renglón.
async fn subir(b: &BasePrueba, de: Uuid, contenido: &str) -> Uuid {
    // Por su extensión no es una nota.
    let nombre = Some("Reporte.csv");
    let bytes = contenido.as_bytes();
    let subida = subir_archivo(&b.contexto(), &sesion(de), "Doc", nombre, bytes, None).await;
    subida.unwrap().documento
}

/// Dónde está cada fragmento, sin la ficha.
async fn ubicaciones(b: &BasePrueba, documento: Uuid) -> Vec<Value> {
    let ubicaciones: Vec<String> = sqlx::query_scalar(
        "SELECT ubicacion::text FROM fragmentos WHERE documento_id = $1 AND orden > 0
         ORDER BY orden",
    )
    .bind(documento)
    .fetch_all(&b.propietario)
    .await
    .unwrap();
    ubicaciones
        .iter()
        .map(|u| serde_json::from_str(u).unwrap())
        .collect()
}

async fn como_va(b: &BasePrueba, documento: Uuid) -> (String, Option<String>, i32) {
    sqlx::query_as("SELECT lectura, error, intentos FROM versiones WHERE documento_id = $1")
        .bind(documento)
        .fetch_one(&b.propietario)
        .await
        .unwrap()
}

async fn hasta_que(b: &BasePrueba, documento: Uuid, lectura: &str) {
    let limite = Instant::now() + Duration::from_secs(20);
    while como_va(b, documento).await.0 != lectura {
        assert!(Instant::now() < limite, "no llegó a {lectura}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn sube_se_lee_y_se_encuentra() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let c = b.contexto();
    let documento = subir(&b, e.ana_ventas, "Uno\u{c}La garantía del zafiro").await;
    let encontrar = async |quien| buscar(&c, &sesion(quien), "garantía").await.unwrap().fichas;
    assert!(encontrar(e.luis_ventas).await.is_empty());

    assert!(obrero(&b).uno().await.unwrap());

    let fichas = encontrar(e.luis_ventas).await;
    assert_eq!(fichas.len(), 1);
    assert_eq!(fichas[0].documento, documento);
    assert_eq!(fichas[0].ubicacion, "página 2");
    assert!(encontrar(e.beto_compras).await.is_empty());
    assert_eq!(como_va(&b, documento).await, va("lista", None, 1));
    assert!(!obrero(&b).uno().await.unwrap());

    let (resultado, detalle): (String, String) = sqlx::query_as(
        "SELECT resultado, detalle::text FROM auditoria WHERE accion = 'leer_archivo'",
    )
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert_eq!(resultado, "lista");
    let detalle: Value = serde_json::from_str(&detalle).unwrap();
    assert_eq!(detalle, json!({ "documento": documento }));
}

#[tokio::test]
async fn cada_fragmento_dice_su_pagina() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let largo = "Un renglón de treinta letras.\n".repeat(100);
    let documento = subir(&b, e.ana_ventas, &format!("Corta\u{c}{largo}\u{c}Fin")).await;
    let suelto = respuesta(json!([{ "ubicacion": {}, "texto": "Hola" }]));
    let sin_paginas = subir(&b, e.ana_ventas, &format!("contesta\n{suelto}")).await;

    assert!(obrero(&b).uno().await.unwrap());
    assert!(obrero(&b).uno().await.unwrap());

    let lugares = ubicaciones(&b, documento).await;
    assert_eq!(lugares.len(), 4);
    assert_eq!(lugares[0], json!({ "pagina": 1 }));
    assert_eq!(lugares[1], json!({ "pagina": 2, "renglon": 1 }));
    assert_eq!(lugares[2]["pagina"], 2);
    assert!(lugares[2]["renglon"].as_u64().unwrap() > 50);
    assert_eq!(lugares[3], json!({ "pagina": 3 }));
    // Vacía querría decir que es la ficha.
    assert_eq!(
        ubicaciones(&b, sin_paginas).await,
        [json!({ "renglon": 1 })]
    );
}

#[tokio::test]
async fn los_rfc_de_un_archivo_llegan_al_grafo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let documento = subir(&b, e.ana_ventas, "Factura\u{c}Emisor: ANO010203AB1").await;

    assert!(obrero(&b).uno().await.unwrap());

    let orden: i32 = sqlx::query_scalar(
        "SELECT f.orden FROM nodo_identificadores i
         JOIN menciones m USING (nodo_id) JOIN fragmentos f ON f.id = m.fragmento_id
         WHERE i.clase = 'rfc' AND i.valor = 'ANO010203AB1' AND m.documento_id = $1",
    )
    .bind(documento)
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert_eq!(orden, 2);
}

#[tokio::test]
async fn si_se_cae_a_media_lectura_no_repite() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let documento = subir(&b, e.ana_ventas, "Emisor: ANO010203AB1").await;
    let cambiar = async |orden: &'static str| {
        sqlx::query(orden).execute(&b.propietario).await.unwrap();
    };
    // Falla después de guardar los fragmentos.
    cambiar("ALTER TABLE menciones ADD CONSTRAINT falla CHECK (false) NOT VALID").await;

    assert!(obrero(&b).uno().await.is_err());
    // No fue culpa del archivo.
    assert_eq!(como_va(&b, documento).await, va("pendiente", None, 0));
    assert!(ubicaciones(&b, documento).await.is_empty());

    cambiar("ALTER TABLE menciones DROP CONSTRAINT falla").await;
    assert!(obrero(&b).uno().await.unwrap());
    assert_eq!(ubicaciones(&b, documento).await.len(), 1);
}

#[tokio::test]
async fn uno_malo_no_detiene_a_los_demas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let c = b.contexto();
    let ana = e.ana_ventas;
    let se_cae = subir(&b, ana, "caete").await;
    let danado = subir(&b, ana, "falla\ndanado").await;
    let raro = subir(&b, ana, "falla\nsin_lector").await;
    let perdido = subir(&b, ana, "Este se pierde").await;
    let bueno = subir(&b, ana, "Bueno").await;
    let ruta: String =
        sqlx::query_scalar("SELECT ruta_relativa FROM versiones WHERE documento_id = $1")
            .bind(perdido)
            .fetch_one(&b.propietario)
            .await
            .unwrap();
    std::fs::remove_file(c.originales.carpeta().join(ruta)).unwrap();

    let trabaja = tokio::spawn(Obrero::nuevo(c.clone(), lector()).siempre());
    hasta_que(&b, bueno, "lista").await;
    hasta_que(&b, se_cae, "error").await;
    hasta_que(&b, perdido, "error").await;

    assert_eq!(como_va(&b, se_cae).await, va("error", Some("se_cayo"), 2));
    assert_eq!(como_va(&b, perdido).await, va("error", Some("se_cayo"), 2));
    assert_eq!(como_va(&b, danado).await, va("error", Some("danado"), 1));
    let sin_lector = va("sin_lector", Some("sin_lector"), 1);
    assert_eq!(como_va(&b, raro).await, sin_lector);

    // Lo que se sube después no espera a la siguiente revisión.
    let inicio = Instant::now();
    let subida = subir_archivo(&c, &sesion(ana), "Doc", Some("a.csv"), b"Otro", None).await;
    hasta_que(&b, subida.unwrap().documento, "lista").await;
    assert!(inicio.elapsed() < Duration::from_secs(10));
    trabaja.abort();
}

#[tokio::test]
async fn el_que_tarda_se_intenta_dos_veces() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let programa = PathBuf::from(env!("CARGO_BIN_EXE_lector_de_prueba"));
    let impaciente = Lector::nuevo(programa, Duration::from_secs(2));
    let obrero = Obrero::nuevo(b.contexto(), impaciente);
    let nunca = b.carpeta.0.join("nunca");
    let documento = subir(&b, e.ana_ventas, &format!("espera\n{}\nx", nunca.display())).await;

    assert!(obrero.uno().await.unwrap());
    assert_eq!(como_va(&b, documento).await, va("pendiente", None, 1));
    assert!(obrero.uno().await.unwrap());
    assert_eq!(como_va(&b, documento).await, va("error", Some("tardo"), 2));
}

#[tokio::test]
async fn sin_programa_los_archivos_esperan() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let documento = subir(&b, e.ana_ventas, "Uno").await;
    let lector = Lector::nuevo("no-existe".into(), Duration::from_secs(5));

    assert!(Obrero::nuevo(b.contexto(), lector).uno().await.is_err());
    assert_eq!(como_va(&b, documento).await, va("pendiente", None, 0));
}

#[tokio::test]
async fn dos_cerebros_no_leen_la_misma_cola() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let documento = subir(&b, e.ana_ventas, "Uno").await;
    let mut otro = b.bases.obrero.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(CANDADO)
        .execute(&mut *otro)
        .await
        .unwrap();

    let trabaja = tokio::spawn(obrero(&b).siempre());
    tokio::time::sleep(Duration::from_secs(2)).await;

    assert_eq!(como_va(&b, documento).await, va("pendiente", None, 0));
    trabaja.abort();
}

/// Sube algo, hace un cambio mientras se lee y espera a que termine.
async fn mientras_se_lee(b: &BasePrueba, de: Uuid, cambio: impl AsyncFnOnce(Uuid)) -> Uuid {
    let sigue = b.carpeta.0.join("sigue");
    let contenido = format!("espera\n{}\nzafiro", sigue.display());
    let documento = subir(b, de, &contenido).await;
    let obrero = obrero(b);
    let lectura = tokio::spawn(async move { obrero.uno().await });
    hasta_que(b, documento, "leyendo").await;
    cambio(documento).await;
    std::fs::write(sigue, "").unwrap();
    assert!(lectura.await.unwrap().unwrap());
    documento
}

#[tokio::test]
async fn cambiar_de_area_mientras_se_lee() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let c = b.contexto();

    mientras_se_lee(&b, e.ana_ventas, async |documento| {
        let cambio = cambiar_areas(&c, &sesion(e.dueno), documento, &[e.compras]).await;
        cambio.unwrap();
    })
    .await;

    assert_eq!(cuantos_ve(&b, e.beto_compras, "zafiro").await, 1);
    assert_eq!(cuantos_ve(&b, e.luis_ventas, "zafiro").await, 0);
}

#[tokio::test]
async fn a_la_papelera_mientras_se_lee() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    let c = b.contexto();
    let ana = sesion(e.ana_ventas);

    let documento = mientras_se_lee(&b, e.ana_ventas, async |documento| {
        a_papelera(&c, &ana, documento).await.unwrap();
    })
    .await;
    assert_eq!(cuantos_ve(&b, e.luis_ventas, "zafiro").await, 0);

    restaurar(&c, &ana, documento).await.unwrap();
    assert_eq!(cuantos_ve(&b, e.luis_ventas, "zafiro").await, 1);
}

#[tokio::test]
async fn el_grafo_no_dice_por_su_tiempo_lo_que_ya_habia() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_tokens(&b).await;
    b.config.paso = Duration::from_secs(5);
    let texto = "Emisor: ANO010203AB1";
    let minimo = tiempo_en_el_grafo(b.config.paso, &extraer_todo([texto]).0);
    assert!(minimo > Duration::from_secs(1));
    // Sin mencionar nada, subirlo no espera.
    subir(&b, e.ana_ventas, texto).await;

    let inicio = Instant::now();
    assert!(obrero(&b).uno().await.unwrap());

    assert!(inicio.elapsed() >= minimo, "{:?}", inicio.elapsed());
}
