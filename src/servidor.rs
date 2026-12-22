//! Atiende conexiones con límites: quien abre muchas, o las deja a medias, no debe dejar
//! sin servicio a los demás.

use std::sync::Arc;

use axum::Router;
use axum::serve::Listener;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::config::Config;

pub async fn atender(mut puerta: TcpListener, rutas: Router, config: &Config) {
    let lugares = Arc::new(Semaphore::new(config.conexiones_maximas.get().into()));
    let mut http = http1::Builder::new();
    // Cuenta desde que se espera la petición, así que también cierra las inactivas.
    http.timer(TokioTimer::new())
        .header_read_timeout(config.espera_cabeceras);

    // Las que no caben esperan en la cola del sistema.
    while let Ok(lugar) = lugares.clone().acquire_owned().await {
        let (conexion, _) = Listener::accept(&mut puerta).await;
        let servicio = TowerToHyperService::new(rutas.clone());
        let atencion = http.serve_connection(TokioIo::new(conexion), servicio);
        tokio::spawn(async move {
            // Un error aquí es de quien llama: se fue o tardó demasiado.
            let _ = atencion.await;
            drop(lugar);
        });
    }
}
