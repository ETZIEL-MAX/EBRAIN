//! El servidor de verdad, por la red: lo que tarda, lo que sobra y lo que llega a medias.

mod comun;

use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cerebro::administracion::Administracion;
use cerebro::contexto::Contexto;
use cerebro::{api, servidor};
use comun::{BasePrueba, base_de_prueba, empresa, persona};
use sqlx::Connection;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tower::ServiceExt;
use uuid::Uuid;

/// Mucho más de lo que debe tardar cualquier respuesta.
const PACIENCIA: Duration = Duration::from_secs(20);
const SALUD: &str = "GET /salud HTTP/1.1\r\nHost: x\r\n\r\n";

struct Servidor {
    direccion: SocketAddr,
    tarea: tokio::task::JoinHandle<()>,
}

impl Servidor {
    async fn abrir(b: &BasePrueba) -> Self {
        let puerta = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let direccion = puerta.local_addr().unwrap();
        let (rutas, config) = (api::rutas(b.contexto()), b.config.clone());
        let tarea = tokio::spawn(async move { servidor::atender(puerta, rutas, &config).await });
        Self { direccion, tarea }
    }

    async fn conectar(&self, enviar: &str) -> TcpStream {
        let mut conexion = TcpStream::connect(self.direccion).await.unwrap();
        conexion.write_all(enviar.as_bytes()).await.unwrap();
        conexion
    }
}

impl Drop for Servidor {
    fn drop(&mut self) {
        self.tarea.abort();
    }
}

/// Lo que llega hasta que el servidor cierra la conexión.
async fn hasta_el_cierre(conexion: &mut TcpStream) -> String {
    let mut recibido = Vec::new();
    // Si quedó algo sin leer, el sistema corta en vez de despedirse.
    let _ = timeout(PACIENCIA, conexion.read_to_end(&mut recibido))
        .await
        .expect("la conexión sigue abierta");
    String::from_utf8(recibido).unwrap()
}

/// Lo siguiente que llega, sin esperar el cierre.
async fn lo_siguiente(conexion: &mut TcpStream) -> String {
    let mut bufer = [0; 4096];
    let leidos = timeout(PACIENCIA, conexion.read(&mut bufer))
        .await
        .expect("no respondió")
        .unwrap();
    String::from_utf8(bufer[..leidos].to_vec()).unwrap()
}

async fn token(b: &BasePrueba, sujeto: Uuid) -> String {
    let admin = Administracion::conectar(&b.config).await.unwrap();
    admin.crear_token(sujeto, 1, true).await.unwrap().texto
}

fn cabeceras(ruta: &str, token: &str, tamano: usize) -> String {
    format!(
        "POST {ruta} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {tamano}\r\n"
    )
}

#[tokio::test]
async fn cierra_las_conexiones_que_no_terminan_de_pedir() {
    let mut b = base_de_prueba().await;
    b.config.espera_cabeceras = Duration::from_millis(500);
    let servidor = Servidor::abrir(&b).await;

    for (enviar, respuesta) in [
        ("", ""),
        ("GET /salud HTTP/1.1\r\nHost: x\r\n", ""),
        // Ya la atendió, y se queda sin pedir nada más.
        (SALUD, "HTTP/1.1 200 OK"),
    ] {
        let mut conexion = servidor.conectar(enviar).await;
        let recibido = hasta_el_cierre(&mut conexion).await;
        assert!(recibido.starts_with(respuesta), "{enviar:?}: {recibido}");
    }
}

#[tokio::test]
async fn no_espera_para_siempre_el_cuerpo() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    b.config.espera_cuerpo = Duration::from_millis(500);
    b.config.espera_trozo = Duration::from_millis(500);
    let token = token(&b, e.ana_ventas).await;
    let servidor = Servidor::abrir(&b).await;

    // La subida va dos veces: la primera no debe dejar ocupado el turno.
    for ruta in [
        "/api/documentos?titulo=Nota".to_owned(),
        "/api/documentos?titulo=Nota".to_owned(),
        format!("/api/documentos/{}/areas", e.cotizacion.id),
    ] {
        let peticion = format!("{}\r\n{{\"areas\"", cabeceras(&ruta, &token, 100));
        let mut conexion = servidor.conectar(&peticion).await;
        let recibido = hasta_el_cierre(&mut conexion).await;
        assert!(recibido.starts_with("HTTP/1.1 408 "), "{ruta}: {recibido}");
        assert!(recibido.ends_with(r#"{"error":"La petición tardó demasiado en llegar."}"#));
    }
}

#[tokio::test]
async fn las_conexiones_que_no_caben_esperan_su_lugar() {
    let mut b = base_de_prueba().await;
    b.config.conexiones_maximas = NonZeroU16::new(2).unwrap();
    let servidor = Servidor::abrir(&b).await;
    let mut abiertas = Vec::new();
    for _ in 0..2 {
        let mut conexion = servidor.conectar(SALUD).await;
        assert!(
            lo_siguiente(&mut conexion)
                .await
                .starts_with("HTTP/1.1 200 ")
        );
        abiertas.push(conexion);
    }

    let mut tercera = servidor.conectar(SALUD).await;
    let mut bufer = [0; 1];
    let espera = timeout(Duration::from_millis(500), tercera.peek(&mut bufer)).await;
    assert!(espera.is_err(), "la atendió sin tener lugar");

    abiertas.pop();
    assert!(
        lo_siguiente(&mut tercera)
            .await
            .starts_with("HTTP/1.1 200 ")
    );
}

/// Con «Expect: 100-continue», el servidor pide el cuerpo cuando ya aceptó el token.
#[tokio::test]
async fn un_token_revocado_mientras_llega_el_cuerpo_ya_no_sirve() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let servidor = Servidor::abrir(&b).await;
    let areas = format!(r#"{{"areas":["{}"]}}"#, e.compras);

    for (ruta, cuerpo) in [
        ("/api/documentos?titulo=Nota".to_owned(), "Una nota"),
        (format!("/api/documentos/{}/areas", e.cotizacion.id), &areas),
    ] {
        let token = token(&b, e.dueno).await;
        let inicio = cabeceras(&ruta, &token, cuerpo.len());
        let mut conexion = servidor
            .conectar(&format!("{inicio}Expect: 100-continue\r\n\r\n"))
            .await;
        assert_eq!(
            lo_siguiente(&mut conexion).await,
            "HTTP/1.1 100 Continue\r\n\r\n"
        );
        sqlx::query("UPDATE tokens SET revocado = true")
            .execute(&b.propietario)
            .await
            .unwrap();

        conexion.write_all(cuerpo.as_bytes()).await.unwrap();

        let respuesta = lo_siguiente(&mut conexion).await;
        assert!(respuesta.starts_with("HTTP/1.1 401 "), "{respuesta}");
    }

    let quedaron: (i64, Vec<Uuid>) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM documentos),
                ARRAY(SELECT area_id FROM documento_areas WHERE documento_id = $1)",
    )
    .bind(e.cotizacion.id)
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert_eq!(quedaron, (4, vec![e.ventas]));
}

fn subida(token: &str, cuerpo: Body) -> Request<Body> {
    Request::post("/api/documentos?titulo=Nota")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(cuerpo)
        .unwrap()
}

async fn subir(contexto: &Contexto, token: &str, texto: &'static str) -> StatusCode {
    let peticion = subida(token, Body::from(texto));
    let respuesta = api::rutas(contexto.clone()).oneshot(peticion).await;
    respuesta.unwrap().status()
}

#[tokio::test]
async fn hay_un_maximo_de_subidas_a_la_vez() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let [ana, beto, luis] = [
        token(&b, e.ana_ventas).await,
        token(&b, e.beto_compras).await,
        token(&b, e.luis_ventas).await,
    ];
    let servidor = Servidor::abrir(&b).await;
    let ruta = "/api/documentos?titulo=Nota";
    let empezar = async |token: &str| {
        let inicio = cabeceras(ruta, token, 4);
        let mut conexion = servidor
            .conectar(&format!("{inicio}Expect: 100-continue\r\n\r\n"))
            .await;
        let respuesta = lo_siguiente(&mut conexion).await;
        (conexion, respuesta)
    };
    let lleno = |respuesta: &str| {
        // Contesta sin pedir el cuerpo.
        assert!(respuesta.starts_with("HTTP/1.1 429 "), "{respuesta}");
        assert!(respuesta.contains("\r\nretry-after: 5\r\n"), "{respuesta}");
        assert!(respuesta.contains("Hay demasiadas subidas a la vez."));
    };

    let (mut de_ana, respuesta) = empezar(&ana).await;
    assert!(respuesta.starts_with("HTTP/1.1 100 "), "{respuesta}");
    // Una por sujeto, aunque quede lugar.
    lleno(&empezar(&ana).await.1);
    let (de_beto, respuesta) = empezar(&beto).await;
    assert!(respuesta.starts_with("HTTP/1.1 100 "), "{respuesta}");
    // Ocho en total.
    let mut otras = Vec::new();
    for numero in 0..6 {
        let otra = persona(&b, &format!("Persona {numero}"), e.ventas, "lector").await;
        otras.push(empezar(&token(&b, otra).await).await);
    }
    for (_, respuesta) in &otras {
        assert!(respuesta.starts_with("HTTP/1.1 100 "), "{respuesta}");
    }
    lleno(&empezar(&luis).await.1);

    // Al terminar una queda libre su lugar.
    de_ana.write_all(b"nota").await.unwrap();
    let respuesta = lo_siguiente(&mut de_ana).await;
    assert!(respuesta.starts_with("HTTP/1.1 201 "), "{respuesta}");
    let (_de_luis, respuesta) = empezar(&luis).await;
    assert!(respuesta.starts_with("HTTP/1.1 100 "), "{respuesta}");

    // Y también si quien subía se va a la mitad.
    drop(de_beto);
    let limite = Instant::now() + PACIENCIA;
    while !empezar(&ana).await.1.starts_with("HTTP/1.1 100 ") {
        assert!(Instant::now() < limite, "el turno no quedó libre");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn quien_envia_lento_no_detiene_a_otros() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let servidor = Servidor::abrir(&b).await;
    let mut lentos = Vec::new();
    for numero in 0..5 {
        let lento = persona(&b, &format!("Lento {numero}"), e.ventas, "lector").await;
        let inicio = cabeceras(
            "/api/documentos?titulo=Nota",
            &token(&b, lento).await,
            1_000_000,
        );
        lentos.push(servidor.conectar(&format!("{inicio}\r\nlento")).await);
    }
    // Que ya los esté atendiendo.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let ana = token(&b, e.ana_ventas).await;
    let inicio = cabeceras("/api/documentos?titulo=Nota", &ana, 4);
    let mut conexion = servidor.conectar(&format!("{inicio}\r\nnota")).await;
    let respuesta = lo_siguiente(&mut conexion).await;
    assert!(respuesta.starts_with("HTTP/1.1 201 "), "{respuesta}");
}

/// Quien manda poco a poco no se queda para siempre, aunque nunca deje de mandar.
#[tokio::test]
async fn recibir_tiene_un_limite_en_total() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    b.config.espera_archivo = Duration::from_secs(1);
    let ana = token(&b, e.ana_ventas).await;
    let trozos = futures_util::stream::unfold((), |()| async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Some((Ok::<_, std::io::Error>("a"), ()))
    });

    let peticion = subida(&ana, Body::from_stream(trozos));
    let respuesta = timeout(PACIENCIA, api::rutas(b.contexto()).oneshot(peticion)).await;

    let codigo = respuesta.expect("no se cortó").unwrap().status();
    assert_eq!(codigo, StatusCode::REQUEST_TIMEOUT);
}

/// Desconectarse no debe servir para saltarse el límite: el trabajo sigue en la base.
#[tokio::test]
async fn irse_no_libera_el_turno_antes_de_tiempo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let contexto = b.contexto();
    let ana = token(&b, e.ana_ventas).await;
    let mut otra = b.administrador().await;
    let mut candado = otra.begin().await.unwrap();
    sqlx::query("LOCK TABLE versiones IN EXCLUSIVE MODE")
        .execute(&mut *candado)
        .await
        .unwrap();

    let atorada = subir(&contexto, &ana, "uno");
    assert!(
        timeout(Duration::from_secs(1), atorada).await.is_err(),
        "no esperó"
    );
    let segunda = timeout(PACIENCIA, subir(&contexto, &ana, "dos")).await;
    assert_eq!(
        segunda.expect("entró sin turno"),
        StatusCode::TOO_MANY_REQUESTS
    );

    candado.rollback().await.unwrap();
    let limite = Instant::now() + PACIENCIA;
    while subir(&contexto, &ana, "dos").await != StatusCode::CREATED {
        assert!(Instant::now() < limite, "el turno no quedó libre");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let documentos: i64 = sqlx::query_scalar("SELECT count(*) FROM documentos")
        .fetch_one(&b.propietario)
        .await
        .unwrap();
    assert_eq!(documentos, 6);
}
