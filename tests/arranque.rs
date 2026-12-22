mod comun;

use std::collections::HashSet;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use cerebro::config::{Config, Usuario};
use cerebro::{api, preparar};
use comun::base_de_prueba;
use futures_util::future::join_all;
use sqlx::{Connection, PgConnection};
use tower::ServiceExt;

#[tokio::test]
async fn salud_responde_ok() {
    let b = base_de_prueba().await;

    let respuesta = api::rutas(b.bases.clone())
        .oneshot(Request::get("/salud").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(respuesta.status(), StatusCode::OK);
    let cuerpo = to_bytes(respuesta.into_body(), 1024).await.unwrap();
    assert_eq!(cuerpo, r#"{"estado":"ok"}"#);
}

#[tokio::test]
async fn preparar_dos_veces_no_falla() {
    let b = base_de_prueba().await;
    sqlx::query("INSERT INTO areas (id, nombre) VALUES (gen_random_uuid(), 'ventas')")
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
    sqlx::query("INSERT INTO areas (id, nombre) VALUES (gen_random_uuid(), 'ventas')")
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

    assert!(!existe(&config).await);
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
