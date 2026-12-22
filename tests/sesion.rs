//! Quién pregunta: cada persona y cada IA entra con su token.

mod comun;

use std::process::{Command, Output};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::routing::get;
use cerebro::administracion::{Administracion, NuevaArea, NuevoSujeto, Rol};
use cerebro::config::Usuario;
use cerebro::sesion::{self, ErrorSesion, Sesion, TipoSujeto};
use comun::{BasePrueba, base_de_prueba, empresa};
use futures_util::future::join_all;
use sqlx::{Connection, PgConnection};
use tower::ServiceExt;
use uuid::Uuid;

const SIN_PERMISO: &str = "42501";

async fn administracion(b: &BasePrueba) -> Administracion {
    Administracion::conectar(&b.config).await.unwrap()
}

/// El identificador del único token de ese sujeto.
async fn id_de_token(b: &BasePrueba, sujeto: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT id FROM tokens WHERE sujeto_id = $1")
        .bind(sujeto)
        .fetch_one(&b.propietario)
        .await
        .unwrap()
}

/// Pide una ruta que solo existe aquí y que responde con el sujeto de la sesión.
async fn pedir(b: &BasePrueba, autorizacion: Option<&str>) -> (StatusCode, HeaderMap, String) {
    let rutas = Router::new()
        .route("/yo", get(async |s: Sesion| s.sujeto.to_string()))
        .with_state(b.bases.clone());
    let mut peticion = Request::get("/yo");
    if let Some(valor) = autorizacion {
        peticion = peticion.header(header::AUTHORIZATION, valor);
    }
    let respuesta = rutas
        .oneshot(peticion.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (partes, cuerpo) = respuesta.into_parts();
    let cuerpo = to_bytes(cuerpo, 1024).await.unwrap();
    let cuerpo = String::from_utf8(cuerpo.to_vec()).unwrap();
    (partes.status, partes.headers, cuerpo)
}

#[tokio::test]
async fn token_valido_da_su_sujeto() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;

    for (sujeto, tipo, puede_subir) in [
        (e.ana_ventas, TipoSujeto::Persona, true),
        (e.ia_ventas, TipoSujeto::Ia, false),
    ] {
        let token = admin.crear_token(sujeto, 30, puede_subir).await.unwrap();

        let esperada = Sesion {
            sujeto,
            token: id_de_token(&b, sujeto).await,
            tipo,
            puede_subir,
        };
        assert_eq!(sesion::validar(&b.bases, &token).await.unwrap(), esperada);

        for esquema in ["Bearer", "bearer"] {
            let (codigo, _, cuerpo) = pedir(&b, Some(&format!("{esquema} {token}"))).await;
            assert_eq!((codigo, cuerpo), (StatusCode::OK, sujeto.to_string()));
        }
    }
}

#[tokio::test]
async fn el_token_es_largo_y_no_se_repite() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;

    let uno = admin.crear_token(e.ia_ventas, 30, false).await.unwrap();
    let otro = admin.crear_token(e.ia_ventas, 30, false).await.unwrap();

    assert_ne!(uno, otro);
    let azar = uno.strip_prefix("crb_").unwrap();
    // 32 bytes en base64url, sin relleno.
    assert_eq!(azar.len(), 43);
    assert!(
        azar.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    );
}

/// Una diferencia diría si el token existió alguna vez.
#[tokio::test]
async fn vencido_revocado_e_inventado_dan_el_mismo_401() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;
    let vencido = admin.crear_token(e.ana_ventas, 30, false).await.unwrap();
    sqlx::query("UPDATE tokens SET vence = now() - interval '1 second'")
        .execute(&b.propietario)
        .await
        .unwrap();
    let revocado = admin.crear_token(e.ia_ventas, 30, false).await.unwrap();
    admin
        .revocar(id_de_token(&b, e.ia_ventas).await)
        .await
        .unwrap();
    let vigente = admin.crear_token(e.luis_ventas, 30, false).await.unwrap();
    let inventado = format!("crb_{}", "A".repeat(43));

    let mut respuestas = Vec::new();
    for autorizacion in [
        None,
        Some(String::new()),
        Some("Bearer".to_owned()),
        Some("Bearer crb_corto".to_owned()),
        Some(format!("Bearer {inventado}")),
        Some(format!("Bearer {vencido}")),
        Some(format!("Bearer {revocado}")),
        Some(format!("Basic {vigente}")),
        Some(vigente.clone()),
        Some(format!("Bearer {vigente}A")),
        Some(format!("Bearer {}", vigente.trim_start_matches("crb_"))),
    ] {
        respuestas.push(pedir(&b, autorizacion.as_deref()).await);
    }

    let (codigo, cabeceras, cuerpo) = &respuestas[0];
    assert_eq!(*codigo, StatusCode::UNAUTHORIZED);
    assert_eq!(cabeceras[header::WWW_AUTHENTICATE], "Bearer");
    assert_eq!(cuerpo, r#"{"error":"El token falta o no es válido."}"#);
    for respuesta in &respuestas {
        assert_eq!(respuesta, &respuestas[0]);
    }
}

#[tokio::test]
async fn la_base_no_guarda_el_token() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let token = administracion(&b)
        .await
        .crear_token(e.ia_ventas, 30, false)
        .await
        .unwrap();

    let (fila, es_su_huella): (String, bool) =
        sqlx::query_as("SELECT t::text, hash = sha256(convert_to($1, 'UTF8')) FROM tokens t")
            .bind(&token)
            .fetch_one(&b.propietario)
            .await
            .unwrap();

    assert!(es_su_huella);
    assert!(!fila.contains(token.trim_start_matches("crb_")));
}

#[tokio::test]
async fn revocar_aplica_en_la_siguiente_llamada() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;
    let token = admin.crear_token(e.ia_ventas, 30, false).await.unwrap();
    let otro = admin.crear_token(e.ana_ventas, 30, false).await.unwrap();
    assert!(sesion::validar(&b.bases, &token).await.is_ok());

    let id = id_de_token(&b, e.ia_ventas).await;
    admin.revocar(id).await.unwrap();

    let resultado = sesion::validar(&b.bases, &token).await;
    assert!(matches!(resultado, Err(ErrorSesion::Invalido)));
    assert!(sesion::validar(&b.bases, &otro).await.is_ok());
    // Repetirlo no falla: lo que se pide ya está hecho.
    admin.revocar(id).await.unwrap();
    let error = admin.revocar(Uuid::new_v4()).await.unwrap_err();
    assert_eq!(error.to_string(), "no existe ese token");
}

#[tokio::test]
async fn quitar_area_aplica_en_la_siguiente_llamada() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;
    let token = admin.crear_token(e.ia_ventas, 30, false).await.unwrap();
    let ve = async || {
        let sesion = sesion::validar(&b.bases, &token).await.unwrap();
        let mut tx = b.bases.leer_como(sesion.sujeto).await.unwrap();
        sqlx::query_scalar::<_, String>("SELECT titulo FROM documentos")
            .fetch_all(&mut *tx)
            .await
            .unwrap()
    };
    assert_eq!(ve().await, ["Cotización Norte"]);

    admin.quitar_area(e.ia_ventas, e.ventas).await.unwrap();
    assert_eq!(ve().await, [""; 0]);

    admin
        .asignar_area(e.ia_ventas, e.compras, Rol::Lector)
        .await
        .unwrap();
    assert_eq!(ve().await, ["Factura Acero"]);
}

#[tokio::test]
async fn iniciar_dos_veces_falla() {
    let b = base_de_prueba().await;
    let admin = administracion(&b).await;

    let dueno = admin.iniciar("Etna").await.unwrap();
    let error = admin.iniciar("Otra").await.unwrap_err();

    assert_eq!(error.to_string(), "el cerebro ya tiene dueño");
    assert_eq!(duenos(&b).await, [dueno]);
}

#[tokio::test]
async fn iniciar_a_la_vez_deja_un_solo_dueno() {
    let b = base_de_prueba().await;
    let admins = join_all((0..4).map(|_| administracion(&b))).await;

    let resultados = join_all(admins.iter().map(|a| a.iniciar("Etna"))).await;

    let creados: Vec<Uuid> = resultados.into_iter().flatten().collect();
    assert_eq!(creados.len(), 1);
    assert_eq!(duenos(&b).await, creados);
}

async fn duenos(b: &BasePrueba) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM sujetos WHERE es_dueno")
        .fetch_all(&b.propietario)
        .await
        .unwrap()
}

#[tokio::test]
async fn ia_nueva_es_externa() {
    let b = base_de_prueba().await;
    let admin = administracion(&b).await;

    for (nuevo, esperado) in [
        (NuevoSujeto::Ia { local: false }, ("ia", true, false)),
        (NuevoSujeto::Ia { local: true }, ("ia", false, false)),
        (NuevoSujeto::Persona, ("persona", false, false)),
    ] {
        let id = admin.crear_sujeto("Nuevo", nuevo).await.unwrap();

        let (tipo, externo, es_dueno): (String, bool, bool) =
            sqlx::query_as("SELECT tipo, externo, es_dueno FROM sujetos WHERE id = $1")
                .bind(id)
                .fetch_one(&b.propietario)
                .await
                .unwrap();
        assert_eq!((tipo.as_str(), externo, es_dueno), esperado);
    }
}

#[tokio::test]
async fn el_area_nueva_guarda_sus_restricciones() {
    let b = base_de_prueba().await;
    let admin = administracion(&b).await;

    for (nombre, restringida, solo_ia_local) in [("a", true, false), ("b", false, true)] {
        let nueva = NuevaArea {
            nombre,
            restringida,
            solo_ia_local,
        };
        let id = admin.crear_area(nueva).await.unwrap();

        let guardada: (String, bool, bool) =
            sqlx::query_as("SELECT nombre, restringida, solo_ia_local FROM areas WHERE id = $1")
                .bind(id)
                .fetch_one(&b.propietario)
                .await
                .unwrap();
        assert_eq!(guardada, (nombre.to_owned(), restringida, solo_ia_local));
    }
}

#[tokio::test]
async fn asignar_de_nuevo_cambia_el_rol() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;

    admin
        .asignar_area(e.luis_ventas, e.ventas, Rol::Responsable)
        .await
        .unwrap();

    let roles: Vec<String> =
        sqlx::query_scalar("SELECT rol FROM sujeto_areas WHERE sujeto_id = $1")
            .bind(e.luis_ventas)
            .fetch_all(&b.propietario)
            .await
            .unwrap();
    assert_eq!(roles, ["responsable"]);
}

#[tokio::test]
async fn los_errores_de_administracion_son_claros() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;
    let nadie = Uuid::new_v4();
    let area = |nombre| NuevaArea {
        nombre,
        restringida: false,
        solo_ia_local: false,
    };

    let errores = [
        admin.crear_token(nadie, 30, false).await.map(drop),
        admin.crear_token(e.ia_ventas, 0, false).await.map(drop),
        admin
            .crear_token(e.ia_ventas, u32::MAX, false)
            .await
            .map(drop),
        admin.asignar_area(nadie, e.ventas, Rol::Lector).await,
        admin.asignar_area(e.ia_ventas, nadie, Rol::Lector).await,
        admin.quitar_area(e.ia_ventas, e.compras).await,
        admin.crear_area(area("ventas")).await.map(drop),
        admin.crear_area(area("  ")).await.map(drop),
        admin.crear_area(area("a\nb")).await.map(drop),
        admin
            .crear_sujeto("--local", NuevoSujeto::Persona)
            .await
            .map(drop),
        admin.iniciar("").await.map(drop),
    ]
    .map(|resultado| resultado.unwrap_err().to_string());

    let nombre_malo = "el nombre no puede estar vacío, empezar con «-» ni tener saltos de línea";
    let dias_malos = "los días de vigencia deben estar entre 1 y 3650";
    assert_eq!(
        errores,
        [
            "no existe ese sujeto",
            dias_malos,
            dias_malos,
            "no existe ese sujeto",
            "no existe esa área",
            "ese sujeto no tiene esa área",
            "ya existe un área con ese nombre",
            nombre_malo,
            nombre_malo,
            nombre_malo,
            nombre_malo,
        ]
    );
}

#[tokio::test]
async fn gestor_no_lee_contenido() {
    let b = base_de_prueba().await;
    let mut gestor = entrar(&b, Usuario::Gestor).await;

    for consulta in ["SELECT FROM documentos", "SELECT FROM fragmentos"] {
        let error = sqlx::query(consulta)
            .execute(&mut gestor)
            .await
            .unwrap_err();
        assert_eq!(codigo(error), SIN_PERMISO, "{consulta}");
    }
}

#[tokio::test]
async fn solo_el_lector_valida_tokens() {
    let b = base_de_prueba().await;

    for usuario in [Usuario::App, Usuario::Auditor, Usuario::Gestor] {
        let error = sqlx::query("SELECT FROM sesion_de_token('')")
            .execute(&mut entrar(&b, usuario).await)
            .await
            .unwrap_err();
        assert_eq!(codigo(error), SIN_PERMISO, "{}", usuario.nombre());
    }
}

async fn entrar(b: &BasePrueba, usuario: Usuario) -> PgConnection {
    PgConnection::connect_with(&b.config.conexion(usuario).unwrap())
        .await
        .unwrap()
}

fn codigo(error: sqlx::Error) -> String {
    let error = error.into_database_error().unwrap();
    error.code().unwrap().into_owned()
}

/// Ejecuta el programa como lo haría quien administra, solo con la clave del gestor.
fn cerebro(b: &BasePrueba, argumentos: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cerebro"))
        .args(argumentos)
        .env("CEREBRO_DB_SERVIDOR", &b.config.servidor)
        .env("CEREBRO_DB_PUERTO", b.config.puerto.to_string())
        .env("CEREBRO_DB_NOMBRE", &b.config.base)
        .env(
            "CEREBRO_CLAVE_GESTOR",
            b.config.clave(Usuario::Gestor).unwrap(),
        )
        .env_remove("CEREBRO_CLAVE_ADMIN")
        .env_remove("CEREBRO_CLAVE_LECTOR")
        .env_remove("CEREBRO_CLAVE_APP")
        .env_remove("CEREBRO_CLAVE_AUDITOR")
        .output()
        .unwrap()
}

/// Lo que imprime un comando que termina bien.
fn salida(b: &BasePrueba, argumentos: &[&str]) -> String {
    let resultado = cerebro(b, argumentos);
    let errores = String::from_utf8(resultado.stderr).unwrap();
    assert!(resultado.status.success(), "{argumentos:?}: {errores}");
    String::from_utf8(resultado.stdout).unwrap()
}

#[tokio::test]
async fn se_administra_por_comandos() {
    let b = base_de_prueba().await;

    salida(&b, &["iniciar", "--dueno", "Etna"]);
    let area = salida(&b, &["area", "crear", "nóminas", "--solo-ia-local"]);
    let ia = salida(&b, &["sujeto", "ia", "Claude"]);
    let (area, ia) = (area.trim_end(), ia.trim_end());
    salida(&b, &["area", "asignar", ia, area]);
    let token = salida(&b, &["token", "crear", ia, "--dias", "30", "--puede-subir"]);

    // La salida es el token y nada más, para poder guardarla con «>».
    let token = token.strip_suffix('\n').unwrap().trim_end_matches('\r');
    let sesion = sesion::validar(&b.bases, token).await.unwrap();
    assert_eq!(sesion.sujeto.to_string(), ia);
    assert!(sesion.puede_subir);

    let id = sesion.token.to_string();
    let lista = salida(&b, &["token", "lista"]);
    assert!(lista.contains(&id) && lista.contains("Claude"), "{lista}");
    assert!(!lista.contains(token));
    let areas = salida(&b, &["area", "lista"]);
    assert!(
        areas.contains(area) && areas.contains("solo IA local"),
        "{areas}"
    );
    let sujetos = salida(&b, &["sujeto", "lista"]);
    assert!(
        sujetos.contains("IA externa") && sujetos.contains("dueño"),
        "{sujetos}"
    );
    assert!(sujetos.contains("nóminas (lector)"), "{sujetos}");

    salida(&b, &["token", "revocar", &id]);
    assert!(sesion::validar(&b.bases, token).await.is_err());
    salida(&b, &["area", "quitar", ia, area]);
}

/// Es fácil pegar el token donde va su identificador.
#[tokio::test]
async fn un_comando_mal_escrito_no_repite_el_token() {
    let b = base_de_prueba().await;
    let token = format!("crb_{}", "A".repeat(43));

    for argumentos in [
        &["token", "revocar", &token][..],
        &["token", "crear", &token, "--dias", "30"],
        &[
            "token",
            "crear",
            &Uuid::new_v4().to_string(),
            "--dias",
            &token,
        ],
        &["sujeto", "ia", "Claude", &token],
        &["token", &token],
        &["iniciar", "--dueno"],
    ] {
        let resultado = cerebro(&b, argumentos);
        assert!(!resultado.status.success(), "{argumentos:?}");
        let texto = String::from_utf8([resultado.stdout, resultado.stderr].concat()).unwrap();
        assert!(texto.starts_with("Error: "), "{texto}");
        assert!(!texto.contains(&token), "{texto}");
    }
}
