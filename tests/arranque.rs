mod comun;

use std::collections::HashSet;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use cerebro::config::{Config, Usuario};
use cerebro::contexto::Contexto;
use cerebro::{api, preparar};
use comun::{base_de_prueba, base_vacia};
use futures_util::future::join_all;
use sqlx::{Connection, PgConnection};
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
async fn salud_responde_ok() {
    let b = base_de_prueba().await;

    let respuesta = api::rutas(b.contexto())
        .oneshot(Request::get("/salud").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(respuesta.status(), StatusCode::OK);
    let cuerpo = to_bytes(respuesta.into_body(), 1024).await.unwrap();
    assert_eq!(cuerpo, r#"{"estado":"ok"}"#);
}

#[tokio::test]
async fn el_servidor_crea_su_carpeta_o_dice_cual_no_puede_usar() {
    let b = base_de_prueba().await;
    let mut config = b.config.clone();

    config.datos = b.carpeta.0.join("nueva").join("datos");
    Contexto::conectar(&config).await.unwrap();
    assert!(config.datos.is_dir());

    config.datos = b.carpeta.0.join("ocupada");
    std::fs::write(&config.datos, "").unwrap();
    let error = Contexto::conectar(&config).await.err().unwrap();
    let esperado = format!("no se pudo usar la carpeta {}", config.datos.display());
    assert_eq!(error.to_string(), esperado);
}

#[tokio::test]
async fn el_servidor_no_arranca_con_una_zona_horaria_que_no_existe() {
    let b = base_de_prueba().await;
    let mut config = b.config.clone();

    for zona in ["UTC", "america/mexico_city"] {
        config.zona_horaria = zona.to_owned();
        Contexto::conectar(&config).await.unwrap();
    }

    config.zona_horaria = "Mexico/Centro".to_owned();
    let error = Contexto::conectar(&config).await.err().unwrap();
    assert_eq!(
        error.to_string(),
        "la variable CEREBRO_ZONA_HORARIA tiene un valor no válido: «Mexico/Centro». \
         Usa uno como America/Mexico_City"
    );
}

#[tokio::test]
async fn preparar_dos_veces_no_falla() {
    let b = base_de_prueba().await;
    sqlx::query("INSERT INTO areas (id, nombre) VALUES ($1, 'ventas')")
        .bind(Uuid::new_v4())
        .execute(&b.propietario)
        .await
        .unwrap();

    for _ in 0..2 {
        preparar::roles(&b.config).await.unwrap();
        preparar::migrar(&b.config).await.unwrap();
    }

    let areas: Vec<String> = sqlx::query_scalar("SELECT nombre FROM areas")
        .fetch_all(&b.propietario)
        .await
        .unwrap();
    assert_eq!(areas, ["ventas"]);
}

#[tokio::test]
async fn seis_bases_en_paralelo_no_chocan() {
    let bases = join_all((0..6).map(|_| base_de_prueba())).await;

    // Los usuarios son globales: sin turnos, PostgreSQL rechaza los cambios simultáneos.
    for resultado in join_all(bases.iter().map(|b| preparar::roles(&b.config))).await {
        resultado.unwrap();
    }

    let nombres: HashSet<&str> = bases.iter().map(|b| b.config.base.as_str()).collect();
    assert_eq!(nombres.len(), 6);
    sqlx::query("INSERT INTO areas (id, nombre) VALUES ($1, 'ventas')")
        .bind(Uuid::new_v4())
        .execute(&bases[0].propietario)
        .await
        .unwrap();
    for (b, esperadas) in bases.iter().zip([1, 0, 0, 0, 0, 0]) {
        let areas: i64 = sqlx::query_scalar("SELECT count(*) FROM areas")
            .fetch_one(&b.propietario)
            .await
            .unwrap();
        assert_eq!(areas, esperadas);
    }
}

#[tokio::test]
async fn migrar_a_la_vez_no_choca() {
    let b = base_vacia().await;

    for resultado in join_all((0..6).map(|_| preparar::migrar(&b.config))).await {
        resultado.unwrap();
    }
}

#[tokio::test]
async fn las_tablas_son_del_propietario() {
    let b = base_de_prueba().await;

    let tablas: Vec<(String, String)> = sqlx::query_as(
        "SELECT tablename::text, tableowner::text FROM pg_tables WHERE schemaname = 'public'",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap();

    assert!(tablas.iter().any(|(tabla, _)| tabla == "documentos"));
    for (tabla, dueno) in tablas {
        assert_eq!(dueno, "cerebro_propietario", "{tabla}");
    }
}

#[tokio::test]
async fn el_lector_no_crea_nada_en_la_base() {
    let b = base_de_prueba().await;

    let permisos: (bool, bool, bool) = sqlx::query_as(
        "SELECT has_database_privilege('cerebro_lector', current_database(), 'TEMPORARY'),
                has_database_privilege('cerebro_lector', current_database(), 'CREATE'),
                has_schema_privilege('cerebro_lector', 'public', 'CREATE')",
    )
    .fetch_one(&b.propietario)
    .await
    .unwrap();

    assert_eq!(permisos, (false, false, false));
}

#[tokio::test]
async fn no_hay_dos_fragmentos_en_el_mismo_lugar() {
    let b = base_de_prueba().await;
    sqlx::raw_sql(
        "INSERT INTO sujetos (id, tipo, nombre, externo)
         VALUES ('00000000-0000-4000-8000-000000000001', 'persona', 'Ana', false);
         INSERT INTO documentos (id, titulo, clase, subido_por)
         VALUES ('00000000-0000-4000-8000-000000000002', 'Lista', 'archivo',
                 '00000000-0000-4000-8000-000000000001');
         INSERT INTO versiones
             (id, documento_id, numero, huella, tipo_mime, tamano, ruta_relativa, vigente)
         VALUES ('00000000-0000-4000-8000-000000000003', '00000000-0000-4000-8000-000000000002',
                 1, '', 'text/plain', 1, 'a', true);",
    )
    .execute(&b.propietario)
    .await
    .unwrap();
    let agregar = || {
        sqlx::query(
            "INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
             VALUES ($1, '00000000-0000-4000-8000-000000000003',
                     '00000000-0000-4000-8000-000000000002', 0, '{}', 'hola')",
        )
        .bind(Uuid::new_v4())
        .execute(&b.propietario)
    };
    agregar().await.unwrap();

    let error = agregar().await.unwrap_err();

    assert!(error.into_database_error().unwrap().is_unique_violation());
}

#[tokio::test]
async fn roles_sin_privilegios() {
    let b = base_de_prueba().await;

    let roles: Vec<(String, bool, bool, bool)> = sqlx::query_as(
        "SELECT rolname::text, rolsuper, rolbypassrls, rolcanlogin
         FROM pg_roles WHERE starts_with(rolname, 'cerebro_') ORDER BY rolname",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap();

    let esperados = [
        ("cerebro_app", true),
        ("cerebro_auditor", true),
        ("cerebro_gestor", true),
        ("cerebro_lector", true),
        ("cerebro_obrero", true),
        ("cerebro_propietario", false),
    ]
    .map(|(nombre, entra)| (nombre.to_owned(), false, false, entra));
    assert_eq!(roles, esperados);
}

#[tokio::test]
async fn la_base_de_prueba_se_borra() {
    let b = base_de_prueba().await;
    let config = b.config.clone();
    assert!(existe(&config).await);

    drop(b);

    // Se borra aparte, para no detener a las demás pruebas.
    let borrada = async {
        while existe(&config).await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let limite = Duration::from_secs(30);
    assert!(tokio::time::timeout(limite, borrada).await.is_ok());
}

async fn existe(config: &Config) -> bool {
    let servidor = config
        .conexion(Usuario::Admin)
        .unwrap()
        .database("postgres");
    let mut conexion = PgConnection::connect_with(&servidor).await.unwrap();
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1)")
        .bind(&config.base)
        .fetch_one(&mut conexion)
        .await
        .unwrap()
}
