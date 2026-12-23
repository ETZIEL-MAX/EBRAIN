//! Leer archivos: el programa aparte, la cola y el obrero.

mod comun;

use std::fs::File;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cerebro::lector::{Falla, Lector, Leido, NoSeLeyo};
use comun::{BasePrueba, CarpetaTemporal, base_de_prueba, empresa, fragmento_de, persona};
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
    sqlx::query("SELECT aplazar_lectura($1)")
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
