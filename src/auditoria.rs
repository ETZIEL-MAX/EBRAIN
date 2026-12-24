//! Quién consultó qué y cuándo. Nunca guarda un token ni el texto que se devolvió.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{MatchedPath, Query, Request, State};
use axum::http::{Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::{Map, Value};
use sqlx::PgPool;
use tokio::sync::{Semaphore, oneshot};
use uuid::Uuid;

use crate::contexto::Contexto;
use crate::db::Bases;
use crate::error::ErrorApi;
use crate::sesion::{Sesion, TipoSujeto};

/// Lo que se guarda de cada texto que manda quien pregunta, en caracteres.
const TEXTO_MAXIMO: usize = 500;
/// De la dirección solo se guarda esto: lo demás no se sabe qué es.
const PARAMETROS: [&str; 4] = ["q", "tipo", "titulo", "area"];

/// Cuántas escrituras ocurren a la vez y cuántos renglones lleva cada una como máximo.
const A_LA_VEZ: usize = 2;
const JUNTOS: usize = 500;
/// Cuántos renglones pueden esperar su turno.
pub const EN_ESPERA: usize = 2_000;
/// Lo más que se espera a que quede guardado.
const ESPERA: Duration = Duration::from_secs(5);

/// La causa ya quedó en el registro del servidor.
#[derive(Debug)]
pub struct SinRegistro;

pub struct Renglon {
    pub sujeto: Option<Uuid>,
    pub accion: String,
    pub resultado: String,
    pub detalle: Value,
    /// El token de una IA y lo que recibió con él.
    pub entregas: Option<(Uuid, Vec<Uuid>)>,
}

/// Lo que se le entrega a alguien, por sus identificadores: documentos, fragmentos o apuntes. Lo
/// pide toda lectura, para que ninguna se quede sin anotar.
pub trait Entrega {
    fn entregados(&self) -> Vec<Uuid>;
}

/// Escribe con un usuario de base que solo puede agregar renglones aquí.
///
/// Los que llegan mientras se escribe esperan y se guardan juntos: así, quien manda muchas
/// peticiones no deja a los demás en la fila.
#[derive(Clone)]
pub struct Registro {
    auditor: PgPool,
    escribir: Arc<Semaphore>,
    pendientes: Arc<Mutex<Vec<Pendiente>>>,
}

type Pendiente = (Renglon, oneshot::Sender<Result<(), SinRegistro>>);

impl Registro {
    pub fn nuevo(bases: &Bases) -> Self {
        Self {
            auditor: bases.auditor.clone(),
            escribir: Arc::new(Semaphore::new(A_LA_VEZ)),
            pendientes: Arc::default(),
        }
    }

    /// Termina cuando ya quedó guardado, o con error si no se pudo a tiempo.
    pub async fn registrar(&self, renglon: Renglon) -> Result<(), SinRegistro> {
        let (avisar, aviso) = oneshot::channel();
        {
            let mut pendientes = self.pendientes();
            if pendientes.len() >= EN_ESPERA {
                return Err(SinRegistro);
            }
            pendientes.push((renglon, avisar));
        }
        tokio::time::timeout(ESPERA, self.esperar(aviso))
            .await
            .unwrap_or(Err(SinRegistro))
    }

    async fn esperar(
        &self,
        mut aviso: oneshot::Receiver<Result<(), SinRegistro>>,
    ) -> Result<(), SinRegistro> {
        loop {
            let lugar = tokio::select! {
                biased;
                guardado = &mut aviso => return guardado.unwrap_or(Err(SinRegistro)),
                lugar = self.escribir.acquire() => lugar,
            };
            let juntos: Vec<Pendiente> = {
                let mut pendientes = self.pendientes();
                // A quien ya no espera se le contestó que no: su renglón diría lo contrario.
                pendientes.retain(|(_, avisar)| !avisar.is_closed());
                let cuantos = pendientes.len().min(JUNTOS);
                pendientes.drain(..cuantos).collect()
            };
            if juntos.is_empty() {
                // El suyo lo está guardando alguien más.
                drop(lugar);
                return aviso.await.unwrap_or(Err(SinRegistro));
            }
            self.guardar(juntos).await;
        }
    }

    fn pendientes(&self) -> MutexGuard<'_, Vec<Pendiente>> {
        self.pendientes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    async fn guardar(&self, juntos: Vec<Pendiente>) {
        let (renglones, avisos): (Vec<_>, Vec<_>) = juntos.into_iter().unzip();
        let todos = self.escribir(&renglones).await;
        // Si uno no se puede guardar, los demás no tienen la culpa.
        let por_separado = renglones.len() > 1 && todos.as_ref().is_err_and(es_de_los_datos);
        for (renglon, avisar) in renglones.iter().zip(avisos) {
            let guardado = if por_separado {
                self.escribir(std::slice::from_ref(renglon)).await
            } else {
                match &todos {
                    Ok(()) => Ok(()),
                    Err(causa) => Err(sqlx::Error::Protocol(causa.to_string())),
                }
            };
            let guardado = guardado.map_err(|causa| {
                eprintln!("El registro de una petición falló: {causa}");
                SinRegistro
            });
            // Quien esperaba pudo haberse ido.
            let _ = avisar.send(guardado);
        }
    }

    async fn escribir(&self, renglones: &[Renglon]) -> sqlx::Result<()> {
        if renglones.is_empty() {
            return Ok(());
        }
        let ids: Vec<Uuid> = renglones.iter().map(|_| Uuid::new_v4()).collect();
        let sujetos: Vec<Option<Uuid>> = renglones.iter().map(|r| r.sujeto).collect();
        let acciones: Vec<&str> = renglones.iter().map(|r| r.accion.as_str()).collect();
        let resultados: Vec<&str> = renglones.iter().map(|r| r.resultado.as_str()).collect();
        let detalles: Vec<String> = renglones.iter().map(|r| r.detalle.to_string()).collect();
        let (tokens, entregados): (Vec<Uuid>, Vec<Uuid>) = renglones
            .iter()
            .filter_map(|r| r.entregas.as_ref())
            .flat_map(|(token, entregados)| entregados.iter().map(|id| (*token, *id)))
            .unzip();
        let mut tx = self.auditor.begin().await?;
        sqlx::query(
            "INSERT INTO auditoria (id, sujeto_id, accion, resultado, detalle)
             SELECT id, sujeto, accion, resultado, detalle::jsonb
             FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::text[], $5::text[])
                  r (id, sujeto, accion, resultado, detalle)",
        )
        .bind(ids)
        .bind(sujetos)
        .bind(acciones)
        .bind(resultados)
        .bind(detalles)
        .execute(&mut *tx)
        .await?;
        if !tokens.is_empty() {
            sqlx::query("SELECT anotar_entregas($1, $2)")
                .bind(tokens)
                .bind(entregados)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }
}

/// Si lo que falló fue un renglón, y no la base: valores inválidos (22) o restricciones (23).
fn es_de_los_datos(error: &sqlx::Error) -> bool {
    let codigo = error.as_database_error().and_then(|e| e.code());
    codigo.is_some_and(|codigo| codigo.starts_with("22") || codigo.starts_with("23"))
}

/// Lo que se sabe de una petición mientras se atiende.
#[derive(Clone, Default)]
pub struct Notas(Arc<Mutex<Contenido>>);

#[derive(Default)]
struct Contenido {
    sujeto: Option<Uuid>,
    accion: String,
    /// Si no es el de la respuesta HTTP: MCP avisa casi todos sus errores con un 200.
    resultado: Option<StatusCode>,
    detalle: Map<String, Value>,
    /// Solo si es de una IA: lo que anota una persona no hereda nada.
    token_de_ia: Option<Uuid>,
    entregados: Vec<Uuid>,
}

impl Notas {
    fn abrir(&self) -> MutexGuard<'_, Contenido> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn quien(&self, sesion: &Sesion) {
        {
            let mut contenido = self.abrir();
            contenido.sujeto = Some(sesion.sujeto);
            contenido.token_de_ia = (sesion.tipo == TipoSujeto::Ia).then_some(sesion.token);
        }
        self.dato("token", sesion.token.to_string());
    }

    pub fn accion(&self, accion: String) {
        self.abrir().accion = accion;
    }

    pub fn resultado(&self, codigo: StatusCode) {
        self.abrir().resultado = Some(codigo);
    }

    pub fn entregado(&self, entregados: Vec<Uuid>) {
        self.abrir().entregados = entregados;
    }

    pub fn dato(&self, nombre: &str, valor: impl Into<Value>) {
        // Desde aquí, para no retener textos enormes mientras espera.
        let valor = guardable(&valor.into());
        self.abrir().detalle.insert(nombre.to_owned(), valor);
    }
}

/// Por aquí pasa toda ruta que entrega o cambia algo. Si no se pudo registrar, quien preguntó no
/// recibe nada. Va en su propia tarea: irse antes de la respuesta no evita el registro.
pub async fn con_registro(
    State(contexto): State<Contexto>,
    mut peticion: Request,
    siguiente: Next,
) -> Result<Response, ErrorApi> {
    let notas = Notas::default();
    anotar_ruta(&notas, &peticion);
    peticion.extensions_mut().insert(notas.clone());
    let atencion = tokio::spawn(async move {
        let respuesta = siguiente.run(peticion).await;
        let notas = std::mem::take(&mut *notas.abrir());
        let resultado = notas.resultado.unwrap_or(respuesta.status());
        let renglon = Renglon {
            sujeto: notas.sujeto,
            accion: notas.accion,
            resultado: resultado.as_str().to_owned(),
            detalle: Value::Object(notas.detalle),
            entregas: notas.token_de_ia.map(|token| (token, notas.entregados)),
        };
        contexto
            .registro
            .registrar(renglon)
            .await
            .map(|()| respuesta)
    });
    // Si la tarea falló, tampoco se sabe si se registró.
    let respuesta = atencion.await.unwrap_or(Err(SinRegistro));
    respuesta.map_err(|SinRegistro| ErrorApi::BaseCaida)
}

fn anotar_ruta(notas: &Notas, peticion: &Request) {
    // Lo que se escribe en una dirección que no existe puede ser cualquier cosa.
    let Some(ruta) = peticion.extensions().get::<MatchedPath>() else {
        return notas.accion("ruta desconocida".to_owned());
    };
    let ruta = ruta.as_str();
    notas.accion(format!("{} {ruta}", metodo(peticion.method())));
    if let Some(id) = identificador(ruta, peticion.uri()) {
        notas.dato("id", id.to_string());
    }
    if let Ok(Query(datos)) = Query::<HashMap<String, String>>::try_from_uri(peticion.uri()) {
        for (nombre, valor) in datos {
            if PARAMETROS.contains(&nombre.as_str()) {
                notas.dato(&nombre, valor);
            }
        }
    }
}

/// Un método puede ser cualquier palabra, de cualquier largo.
fn metodo(metodo: &Method) -> &str {
    match *metodo {
        Method::GET | Method::POST | Method::PUT | Method::PATCH | Method::DELETE => {
            metodo.as_str()
        }
        _ => "OTRO",
    }
}

fn identificador(ruta: &str, uri: &Uri) -> Option<Uuid> {
    let mut partes = ruta.split('/').zip(uri.path().split('/'));
    partes.find(|(nombre, _)| *nombre == "{id}")?.1.parse().ok()
}

/// Sin tokens que alguien haya pegado por error, sin textos enormes y sin el carácter nulo, que
/// PostgreSQL no admite.
fn guardable(valor: &Value) -> Value {
    match valor {
        Value::String(texto) => {
            let limpio = sin_tokens(texto).replace('\0', "");
            Value::String(limpio.chars().take(TEXTO_MAXIMO).collect())
        }
        Value::Array(valores) => valores.iter().map(guardable).collect(),
        Value::Object(campos) => campos
            .iter()
            .map(|(nombre, valor)| (nombre.clone(), guardable(valor)))
            .collect(),
        otro => otro.clone(),
    }
}

fn sin_tokens(texto: &str) -> String {
    let mut partes = texto.split("crb_");
    let mut limpio = partes.next().unwrap_or_default().to_owned();
    for parte in partes {
        let sigue =
            parte.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
        limpio.push_str("crb_…");
        limpio.push_str(sigue);
    }
    limpio
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn no_se_guarda_un_token_en_ningun_campo() {
        let token = format!("crb_{}", "aZ0-_".repeat(9));
        let detalle = json!({
            "q": format!("mi llave es {token}, y otra: {token}"),
            "lista": [token, 5],
        });
        let esperado = json!({
            "q": "mi llave es crb_…, y otra: crb_…",
            "lista": ["crb_…", 5],
        });
        assert_eq!(guardable(&detalle), esperado);
    }

    #[test]
    fn los_textos_caben_en_la_base() {
        let largo = guardable(&json!(format!("\0{}", "ñ".repeat(900))));
        assert_eq!(largo, json!("ñ".repeat(TEXTO_MAXIMO)));
    }
}
