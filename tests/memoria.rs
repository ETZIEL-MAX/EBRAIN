//! Cuánta memoria pide el cerebro. Va en su propio programa: lo que piden otras pruebas a la vez
//! también contaría.

mod comun;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode, header};
use cerebro::administracion::Administracion;
use cerebro::api;
use comun::{base_de_prueba, empresa};
use tower::ServiceExt;

const MB: usize = 1024 * 1024;

static EN_USO: AtomicUsize = AtomicUsize::new(0);
static MAXIMO: AtomicUsize = AtomicUsize::new(0);

struct Contada;

// Lo hace todo el de siempre; aquí solo se lleva la cuenta.
unsafe impl GlobalAlloc for Contada {
    unsafe fn alloc(&self, forma: Layout) -> *mut u8 {
        let ahora = EN_USO.fetch_add(forma.size(), Ordering::Relaxed) + forma.size();
        MAXIMO.fetch_max(ahora, Ordering::Relaxed);
        unsafe { System.alloc(forma) }
    }

    unsafe fn dealloc(&self, lugar: *mut u8, forma: Layout) {
        EN_USO.fetch_sub(forma.size(), Ordering::Relaxed);
        unsafe { System.dealloc(lugar, forma) }
    }
}

#[global_allocator]
static CONTADA: Contada = Contada;

#[tokio::test]
async fn lo_grande_no_pasa_por_la_memoria() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let admin = Administracion::conectar(&b.config).await.unwrap();
    let token = admin.crear_token(e.ana_ventas, 1, true).await.unwrap();
    let trozos = (0..90 * 16).map(|_| Ok::<_, std::io::Error>(Bytes::from(vec![b'%'; MB / 16])));
    let peticion = Request::post("/api/documentos?titulo=Plano&nombre=plano.pdf")
        .header(header::AUTHORIZATION, format!("Bearer {}", token.texto))
        .body(Body::from_stream(futures_util::stream::iter(trozos)))
        .unwrap();
    let rutas = api::rutas(b.contexto());
    let antes = EN_USO.load(Ordering::Relaxed);
    MAXIMO.store(antes, Ordering::Relaxed);

    let respuesta = rutas.oneshot(peticion).await.unwrap();

    let mas = MAXIMO.load(Ordering::Relaxed) - antes;
    assert_eq!(respuesta.status(), StatusCode::CREATED);
    assert!(mas < 30 * MB, "pidió {} MB más", mas / MB);
}
