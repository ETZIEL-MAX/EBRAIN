//! Quién pregunta: cada persona y cada IA entra con su token.

mod comun;

use std::ffi::{OsStr, OsString};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::routing::get;
use cerebro::administracion::{Administracion, NuevaArea, NuevoSujeto, Rol};
use cerebro::api::EnTurno;
use cerebro::config::Usuario;
use cerebro::sesion::{self, ErrorSesion, Sesion, TipoSujeto};
use cerebro::turnos::{Lectura, Lecturas};
use comun::{BasePrueba, base_de_prueba, empresa};
use futures_util::future::join_all;
use sqlx::{Connection, PgConnection};
use tower::ServiceExt;
use uuid::Uuid;

const SIN_PERMISO: &str = "42501";

/// Un área sin restricciones.
fn area(nombre: &str) -> NuevaArea<'_> {
    NuevaArea {
        nombre,
        restringida: false,
        solo_ia_local: false,
    }
}

async fn administracion(b: &BasePrueba) -> Administracion {
    Administracion::conectar(&b.config).await.unwrap()
}

type Respuesta = (StatusCode, HeaderMap, String);

async fn pedir(b: &BasePrueba, autorizacion: Option<&str>) -> Respuesta {
    let autorizacion = autorizacion.map(|valor| HeaderValue::from_str(valor).unwrap());
    pedir_con(b, autorizacion.as_slice()).await
}

/// Pide una ruta que solo existe aquí y que responde con el sujeto de la sesión.
async fn pedir_con(b: &BasePrueba, autorizaciones: &[HeaderValue]) -> Respuesta {
    let rutas = Router::new()
        .route("/yo", get(async |s: EnTurno| s.sujeto.to_string()))
        .with_state(b.contexto());
    let mut peticion = Request::get("/yo");
    for valor in autorizaciones {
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
        let nuevo = admin.crear_token(sujeto, 30, puede_subir).await.unwrap();
        let token = nuevo.texto;

        let esperada = Sesion {
            sujeto,
            token: nuevo.id,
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

    let uno = admin
        .crear_token(e.ia_ventas, 30, false)
        .await
        .unwrap()
        .texto;
    let otro = admin
        .crear_token(e.ia_ventas, 30, false)
        .await
        .unwrap()
        .texto;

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
    let vencido = admin
        .crear_token(e.ana_ventas, 30, false)
        .await
        .unwrap()
        .texto;
    sqlx::query("UPDATE tokens SET vence = now() - interval '1 second'")
        .execute(&b.propietario)
        .await
        .unwrap();
    let revocado = admin.crear_token(e.ia_ventas, 30, false).await.unwrap();
    admin.revocar(revocado.id).await.unwrap();
    let revocado = revocado.texto;
    let vigente = admin
        .crear_token(e.luis_ventas, 30, false)
        .await
        .unwrap()
        .texto;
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

/// Un intermediario podría leer otra cabecera u otro trozo del valor que el cerebro.
#[tokio::test]
async fn una_autorizacion_dudosa_da_el_mismo_401() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;
    let ana = admin.crear_token(e.ana_ventas, 30, false).await.unwrap();
    let beto = admin.crear_token(e.beto_compras, 30, false).await.unwrap();
    let [ana, beto] = [ana.texto, beto.texto].map(|token| format!("Bearer {token}"));
    let valor = |texto: &str| HeaderValue::from_bytes(texto.as_bytes()).unwrap();
    let sin_token = pedir(&b, None).await;
    assert_eq!(sin_token.0, StatusCode::UNAUTHORIZED);

    for autorizaciones in [
        vec![valor(&ana), valor(&beto)],
        vec![valor(&ana), valor(&ana)],
        vec![valor(&ana), valor("Basic x")],
        vec![valor("Basic x"), valor(&ana)],
        vec![valor(&format!("{ana}, {beto}"))],
        vec![valor(&format!("{ana} {beto}"))],
        vec![valor(&ana.replace(' ', "  "))],
        vec![valor(&format!("{ana} "))],
        vec![valor(&format!("{ana}ñ"))],
        vec![valor(&ana.replace("crb_", "crb_ñ"))],
        vec![HeaderValue::from_bytes(b"Bearer \xff\xfe").unwrap()],
    ] {
        let respuesta = pedir_con(&b, &autorizaciones).await;
        assert_eq!(respuesta, sin_token, "{autorizaciones:?}");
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
        .unwrap()
        .texto;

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
    let nuevo = admin.crear_token(e.ia_ventas, 30, false).await.unwrap();
    let (id, token) = (nuevo.id, nuevo.texto);
    let otro = admin
        .crear_token(e.ana_ventas, 30, false)
        .await
        .unwrap()
        .texto;
    assert!(sesion::validar(&b.bases, &token).await.is_ok());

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
    let token = admin
        .crear_token(e.ia_ventas, 30, false)
        .await
        .unwrap()
        .texto;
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
        (
            NuevoSujeto::Ia {
                local: false,
                persona: None,
            },
            ("ia", true, false),
        ),
        (
            NuevoSujeto::Ia {
                local: true,
                persona: None,
            },
            ("ia", false, false),
        ),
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

    let nombre_malo =
        "el nombre no puede estar vacío, empezar con «-» ni tener caracteres invisibles";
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

/// Dos nombres que se ven iguales harían dar un área a quien no es.
#[tokio::test]
async fn los_nombres_se_guardan_como_se_ven() {
    let b = base_de_prueba().await;
    let admin = administracion(&b).await;

    for invisible in [
        '\u{0}',
        '\u{7}',
        '\u{85}',
        '\u{ad}',
        '\u{61c}',
        '\u{180e}',
        '\u{200b}',
        '\u{200d}',
        '\u{200f}',
        '\u{2028}',
        '\u{202e}',
        '\u{2060}',
        '\u{2066}',
        '\u{2069}',
        '\u{3164}',
        '\u{fe0f}',
        '\u{feff}',
        '\u{e0041}',
    ] {
        for nombre in [format!("ven{invisible}tas"), format!("ventas{invisible}")] {
            // Al final, lo que cuenta como espacio solo se recorta.
            if nombre.trim() == "ventas" {
                continue;
            }
            let resultado = admin.crear_area(area(&nombre)).await;
            assert!(resultado.is_err(), "{nombre:?}");
            let resultado = admin.crear_sujeto(&nombre, NuevoSujeto::Persona).await;
            assert!(resultado.is_err(), "{nombre:?}");
        }
    }
    assert!(admin.crear_area(area(" --restringida")).await.is_err());

    admin
        .crear_area(area("\t Diseño y compras \n"))
        .await
        .unwrap();
    admin.iniciar(" José Núñez ").await.unwrap();
    admin
        .crear_sujeto(" María ", NuevoSujeto::Persona)
        .await
        .unwrap();
    let guardados: Vec<String> = sqlx::query_scalar(
        "SELECT nombre FROM areas UNION ALL SELECT nombre FROM sujetos ORDER BY nombre",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap();
    assert_eq!(guardados, ["Diseño y compras", "José Núñez", "María"]);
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
fn cerebro(b: &BasePrueba, argumentos: &[impl AsRef<OsStr>]) -> Output {
    comando(b, argumentos).output().unwrap()
}

fn comando(b: &BasePrueba, argumentos: &[impl AsRef<OsStr>]) -> Command {
    let mut comando = Command::new(env!("CARGO_BIN_EXE_cerebro"));
    comando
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
        .env_remove("CEREBRO_CLAVE_AUDITOR");
    comando
}

/// Lo que imprime un comando que termina bien.
fn salida(b: &BasePrueba, argumentos: &[&str]) -> String {
    salida_y_avisos(b, argumentos).0
}

fn salida_y_avisos(b: &BasePrueba, argumentos: &[&str]) -> (String, String) {
    let resultado = cerebro(b, argumentos);
    let avisos = String::from_utf8(resultado.stderr).unwrap();
    assert!(resultado.status.success(), "{argumentos:?}: {avisos}");
    (String::from_utf8(resultado.stdout).unwrap(), avisos)
}

#[tokio::test]
async fn se_administra_por_comandos() {
    let b = base_de_prueba().await;

    salida(&b, &["iniciar", "--dueno", "Etna"]);
    let area = salida(&b, &["area", "crear", "nóminas", "--solo-ia-local"]);
    let ia = salida(&b, &["sujeto", "ia", "Claude"]);
    let (area, ia) = (area.trim_end(), ia.trim_end());
    let (_, avisos) = salida_y_avisos(&b, &["area", "asignar", ia, area, "--responsable"]);
    assert!(avisos.contains("responsable"), "{avisos}");
    let (_, avisos) = salida_y_avisos(&b, &["area", "asignar", ia, area]);
    assert!(avisos.contains("lector"), "{avisos}");
    let (token, avisos) =
        salida_y_avisos(&b, &["token", "crear", ia, "--dias", "30", "--puede-subir"]);

    // La salida es el token y nada más, para poder guardarla con «>».
    let token = token.strip_suffix('\n').unwrap().trim_end_matches('\r');
    let sesion = sesion::validar(&b.bases, token).await.unwrap();
    assert_eq!(sesion.sujeto.to_string(), ia);
    assert!(sesion.puede_subir);

    let id = sesion.token.to_string();
    assert!(avisos.contains(&id) && !avisos.contains(token), "{avisos}");
    let lista = salida(&b, &["token", "lista"]);
    assert!(lista.contains(&id) && lista.contains("Claude"), "{lista}");
    assert!(lista.contains(ia), "{lista}");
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

/// Lo que explica un comando que falla.
fn error_de(b: &BasePrueba, argumentos: &[&str]) -> String {
    let resultado = cerebro(b, argumentos);
    assert!(!resultado.status.success(), "{argumentos:?}");
    assert!(resultado.stdout.is_empty(), "{argumentos:?}");
    String::from_utf8(resultado.stderr).unwrap()
}

#[tokio::test]
async fn dar_de_baja_quita_todos_sus_tokens_y_areas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;
    let mut suyos = Vec::new();
    for puede_subir in [true, false] {
        let nuevo = admin.crear_token(e.ana_ventas, 30, puede_subir).await;
        suyos.push(nuevo.unwrap().texto);
    }
    let de_luis = admin.crear_token(e.luis_ventas, 30, false).await.unwrap();
    let ana = e.ana_ventas.to_string();

    let (_, avisos) = salida_y_avisos(&b, &["sujeto", "baja", &ana]);

    assert!(avisos.contains("Tokens revocados: 2"), "{avisos}");
    assert!(avisos.contains("Áreas quitadas: 1"), "{avisos}");
    for token in &suyos {
        let resultado = sesion::validar(&b.bases, token).await;
        assert!(matches!(resultado, Err(ErrorSesion::Invalido)));
    }
    // Nadie más pierde nada, y lo que subió se conserva.
    assert!(sesion::validar(&b.bases, &de_luis.texto).await.is_ok());
    let quedan: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM sujeto_areas WHERE sujeto_id = $1),
                (SELECT count(*) FROM sujeto_areas),
                (SELECT count(*) FROM documentos WHERE subido_por = $1 AND estado = 'listo')",
    )
    .bind(e.ana_ventas)
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert_eq!(quedan, (0, 3, 1));

    // Repetirlo no falla: lo que se pide ya está hecho.
    let (_, avisos) = salida_y_avisos(&b, &["sujeto", "baja", &ana]);
    assert!(avisos.contains("Tokens revocados: 0"), "{avisos}");
}

#[tokio::test]
async fn ligar_exige_ia_y_persona() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let [ana, luis, ia, nadie] =
        [e.ana_ventas, e.luis_ventas, e.ia_ventas, Uuid::new_v4()].map(|id| id.to_string());

    let (_, avisos) = salida_y_avisos(&b, &["sujeto", "ligar", &ia, &ana]);
    assert!(avisos.contains("a nombre de"), "{avisos}");
    let (nueva, _) = salida_y_avisos(
        &b,
        &["sujeto", "ia", "Asistente", "--local", "--persona", &luis],
    );
    let (lista, _) = salida_y_avisos(&b, &["sujeto", "lista"]);
    let renglon = |id: &str| lista.lines().find(|r| r.starts_with(id)).unwrap();
    assert!(renglon(&ia).contains("IA externa\ta nombre de ana_ventas"));
    assert!(renglon(nueva.trim()).ends_with("IA local\ta nombre de luis_ventas"));

    for (argumentos, esperado) in [
        (["sujeto", "ligar", &ana, &luis], "solo una IA"),
        (["sujeto", "ligar", &ia, nueva.trim()], "de una persona"),
        (["sujeto", "ligar", &ia, &nadie], "no existe esa persona"),
        (["sujeto", "ligar", &nadie, &ana], "no existe ese sujeto"),
    ] {
        let error = error_de(&b, &argumentos);
        assert!(error.contains(esperado), "{argumentos:?}: {error}");
    }
    let error = error_de(&b, &["sujeto", "ia", "X", "--persona", &nadie]);
    assert!(error.contains("no existe esa persona"), "{error}");
    for mal in [
        &["sujeto", "ia", "X", "--persona"][..],
        &["sujeto", "ia", "X", "--persona", &ana, "--persona", &luis],
        &["sujeto", "persona", "X", "--persona", &ana],
    ] {
        assert!(error_de(&b, mal).contains("comando no reconocido"));
    }
    let (despues, _) = salida_y_avisos(&b, &["sujeto", "lista"]);
    assert_eq!(despues, lista);
}

/// El token sigue guardado en la computadora de la primera persona: si sirviera, desde ahí se
/// leería el contexto de la segunda.
#[tokio::test]
async fn cambiar_de_persona_revoca_los_tokens_de_la_ia() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;
    let [ana, luis, ia] = [e.ana_ventas, e.luis_ventas, e.ia_ventas].map(|id| id.to_string());
    let ligar = |persona: &str| salida_y_avisos(&b, &["sujeto", "ligar", &ia, persona]).1;
    let suyo = admin.crear_token(e.ia_ventas, 30, false).await.unwrap();
    let de_ana = admin.crear_token(e.ana_ventas, 30, false).await.unwrap();
    let sirve = async |token: &str| sesion::validar(&b.bases, token).await.is_ok();

    // Al ponerla a nombre de alguien por primera vez se avisa, y repetirlo no cambia nada.
    let avisos = ligar(&ana);
    assert!(avisos.contains("leerá su contexto"), "{avisos}");
    ligar(&ana);
    assert!(sirve(&suyo.texto).await);

    let avisos = ligar(&luis);

    assert!(avisos.contains("Tokens revocados: 1"), "{avisos}");
    assert!(!sirve(&suyo.texto).await);
    assert!(sirve(&de_ana.texto).await);
    let nuevo = admin.crear_token(e.ia_ventas, 30, false).await.unwrap();
    assert!(sirve(&nuevo.texto).await);
}

/// Las IA de quien se va dejan de entrar. Las áreas de la IA se conservan por si se liga a otra
/// persona, pero sus tokens ya no sirven.
#[tokio::test]
async fn la_baja_de_una_persona_revoca_los_tokens_de_sus_ia() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = administracion(&b).await;
    salida(
        &b,
        &[
            "sujeto",
            "ligar",
            &e.ia_ventas.to_string(),
            &e.ana_ventas.to_string(),
        ],
    );
    let ajena = comun::ia_de(&b, "ajena", true, e.luis_ventas, &[e.ventas]).await;
    let mut tokens = Vec::new();
    for quien in [e.ana_ventas, e.ia_ventas, ajena] {
        tokens.push(admin.crear_token(quien, 30, false).await.unwrap().texto);
    }

    let (_, avisos) = salida_y_avisos(&b, &["sujeto", "baja", &e.ana_ventas.to_string()]);

    assert!(avisos.contains("Tokens revocados: 2"), "{avisos}");
    assert!(avisos.contains("Áreas quitadas: 1"), "{avisos}");
    for (token, sirve) in tokens.iter().zip([false, false, true]) {
        assert_eq!(sesion::validar(&b.bases, token).await.is_ok(), sirve);
    }
}

/// Sin dueño nadie podría revisar, mover ni restaurar documentos.
#[tokio::test]
async fn al_dueno_no_se_le_da_de_baja() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let token = administracion(&b)
        .await
        .crear_token(e.dueno, 30, true)
        .await
        .unwrap()
        .texto;

    let error = error_de(&b, &["sujeto", "baja", &e.dueno.to_string()]);
    assert!(
        error.contains("al dueño no se le puede dar de baja"),
        "{error}"
    );
    assert!(sesion::validar(&b.bases, &token).await.is_ok());

    let error = error_de(&b, &["sujeto", "baja", &Uuid::new_v4().to_string()]);
    assert!(error.contains("no existe ese sujeto"), "{error}");
}

/// Si otra ventana le está creando un token en ese momento, la baja lo espera y lo revoca.
#[tokio::test]
async fn la_baja_alcanza_al_token_que_se_esta_creando() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let mut tx = b.propietario.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO tokens (id, sujeto_id, hash, vence)
         VALUES ($1, $1, 'x', now() + interval '1 day')",
    )
    .bind(e.ana_ventas)
    .execute(&mut *tx)
    .await
    .unwrap();

    let mut baja = comando(&b, &["sujeto", "baja", &e.ana_ventas.to_string()])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut admin = b.administrador().await;
    let limite = Instant::now() + Duration::from_secs(20);
    loop {
        let espera: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_stat_activity
                            WHERE datname = current_database() AND wait_event_type = 'Lock')",
        )
        .fetch_one(&mut admin)
        .await
        .unwrap();
        if espera {
            break;
        }
        let termino = baja.try_wait().unwrap();
        assert!(termino.is_none(), "la baja no esperó: {termino:?}");
        assert!(Instant::now() < limite, "la baja nunca llegó a esperar");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tx.commit().await.unwrap();

    assert!(baja.wait().unwrap().success());
    let revocado: bool = sqlx::query_scalar("SELECT revocado FROM tokens WHERE id = $1")
        .bind(e.ana_ventas)
        .fetch_one(&b.propietario)
        .await
        .unwrap();
    assert!(revocado);
}

#[tokio::test]
async fn corregir_un_area_aplica_en_la_siguiente_llamada() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ventas = e.ventas.to_string();
    let ve = async || {
        let mut tx = b.bases.leer_como(e.ia_ventas).await.unwrap();
        let vistos: i64 = sqlx::query_scalar("SELECT count(*) FROM documentos")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        vistos
    };
    let marcas = async || {
        let marcas: (bool, bool) =
            sqlx::query_as("SELECT restringida, solo_ia_local FROM areas WHERE id = $1")
                .bind(e.ventas)
                .fetch_one(&b.propietario)
                .await
                .unwrap();
        marcas
    };
    assert_eq!(ve().await, 1);

    salida(&b, &["area", "cambiar", &ventas, "--solo-ia-local", "si"]);
    assert_eq!((ve().await, marcas().await), (0, (false, true)));

    // Lo que no se menciona se queda como estaba.
    salida(&b, &["area", "cambiar", &ventas, "--restringida", "sí"]);
    assert_eq!(marcas().await, (true, true));

    let ambas = ["--solo-ia-local", "no", "--restringida", "no"];
    salida(&b, &[&["area", "cambiar", &ventas][..], &ambas].concat());
    assert_eq!((ve().await, marcas().await), (1, (false, false)));

    // Las demás áreas no cambian.
    let nominas: bool = sqlx::query_scalar("SELECT solo_ia_local FROM areas WHERE id = $1")
        .bind(e.nominas)
        .fetch_one(&b.propietario)
        .await
        .unwrap();
    assert!(nominas);
}

#[tokio::test]
async fn una_correccion_dudosa_no_cambia_nada() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let nominas = e.nominas.to_string();

    for resto in [
        &[][..],
        &["--solo-ia-local"],
        &["--solo-ia-local", "quizá"],
        &["--solo-ia-local", "no", "--otra", "no"],
        &["--solo-ia-local", "no", "--solo-ia-local", "si"],
    ] {
        error_de(&b, &[&["area", "cambiar", &nominas][..], resto].concat());
    }
    let nadie = Uuid::new_v4().to_string();
    let error = error_de(&b, &["area", "cambiar", &nadie, "--restringida", "no"]);
    assert!(error.contains("no existe esa área"), "{error}");

    let marcas: (bool, bool) =
        sqlx::query_as("SELECT restringida, solo_ia_local FROM areas WHERE id = $1")
            .bind(e.nominas)
            .fetch_one(&b.propietario)
            .await
            .unwrap();
    assert_eq!(marcas, (true, true));
}

/// Mientras ninguna regla use la marca, quien la pone debe saberlo.
#[tokio::test]
async fn al_marcar_restringida_se_avisa_que_aun_no_protege() {
    let b = base_de_prueba().await;
    let aviso = "«restringida» todavía no protege";

    let (id, avisos) = salida_y_avisos(&b, &["area", "crear", "nóminas", "--restringida"]);
    assert!(avisos.contains(aviso), "{avisos}");
    let cambiar = |valor| {
        let argumentos = ["area", "cambiar", id.trim_end(), "--restringida", valor];
        salida_y_avisos(&b, &argumentos).1
    };
    assert!(cambiar("si").contains(aviso));
    assert!(!cambiar("no").contains(aviso));
    let (_, avisos) = salida_y_avisos(&b, &["area", "crear", "ventas", "--solo-ia-local"]);
    assert!(!avisos.contains(aviso), "{avisos}");
}

/// Es fácil pegar el token donde va su identificador.
#[tokio::test]
async fn un_comando_mal_escrito_no_repite_el_token() {
    let b = base_de_prueba().await;
    let token = format!("crb_{}", "A".repeat(43));
    let nadie = Uuid::new_v4().to_string();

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
        &["sujeto", "baja", &token],
        &["area", "cambiar", &token, "--restringida", "si"],
        &["area", "cambiar", &nadie, "--restringida", &token],
    ] {
        let resultado = cerebro(&b, argumentos);
        assert!(!resultado.status.success(), "{argumentos:?}");
        let texto = String::from_utf8([resultado.stdout, resultado.stderr].concat()).unwrap();
        assert!(texto.starts_with("Error: "), "{texto}");
        assert!(!texto.contains(&token), "{texto}");
    }
}

/// Un argumento que el sistema acepta pero que no es Unicode.
#[cfg(unix)]
fn no_unicode() -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(b"Jos\xe9".to_vec())
}

#[cfg(windows)]
fn no_unicode() -> OsString {
    use std::os::windows::ffi::OsStringExt;
    OsString::from_wide(&[0x4a, 0xd800])
}

#[tokio::test]
async fn un_argumento_que_no_es_unicode_da_un_error_claro() {
    let b = base_de_prueba().await;

    let resultado = cerebro(&b, &["sujeto".into(), "persona".into(), no_unicode()]);

    assert_eq!(resultado.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(resultado.stderr).unwrap().trim_end(),
        "Error: el argumento 3 tiene caracteres que no son texto Unicode válido"
    );
}

/// Lo que pasó con el token después de empezar la petición también cuenta.
#[tokio::test]
async fn cada_transaccion_vuelve_a_comprobar_el_token() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let nuevo = administracion(&b)
        .await
        .crear_token(e.ana_ventas, 1, true)
        .await
        .unwrap();
    let sesion = sesion::validar(&b.bases, &nuevo.texto).await.unwrap();
    let probar = async |sesion: &Sesion| {
        let turno = Lecturas::nuevas().tomar(sesion.sujeto, Lectura::Otra).await;
        (
            b.bases.leer_sesion(turno.unwrap(), sesion).await.map(drop),
            b.bases.escribir_sesion(sesion).await.map(drop),
        )
    };
    let cambiar = async |cambio: &'static str| {
        sqlx::query(cambio).execute(&b.propietario).await.unwrap();
    };
    assert!(matches!(probar(&sesion).await, (Ok(()), Ok(()))));

    let de_otro = Sesion {
        sujeto: e.dueno,
        ..sesion.clone()
    };
    let inventado = Sesion {
        token: Uuid::new_v4(),
        ..sesion.clone()
    };
    for ajena in [de_otro, inventado] {
        assert!(matches!(
            probar(&ajena).await,
            (Err(ErrorSesion::Invalido), Err(ErrorSesion::Invalido))
        ));
    }

    cambiar("UPDATE tokens SET puede_subir = false").await;
    assert!(matches!(
        probar(&sesion).await,
        (Ok(()), Err(ErrorSesion::SinPermiso))
    ));
    for cambio in [
        "UPDATE tokens SET puede_subir = true, revocado = true",
        "UPDATE tokens SET revocado = false, vence = now()",
    ] {
        cambiar(cambio).await;
        assert!(
            matches!(
                probar(&sesion).await,
                (Err(ErrorSesion::Invalido), Err(ErrorSesion::Invalido))
            ),
            "{cambio}"
        );
    }
}
