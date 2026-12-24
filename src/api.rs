//! Rutas HTTP.

use std::io;
use std::ops::Deref;
use std::time::Duration;

use axum::body::{Body, HttpBody};
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::middleware::from_fn_with_state;
use axum::response::IntoResponse;
use axum::routing::{any, get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use crate::apuntes::{self, Activos, Agregado, Apunte, DeOtro, NuevoApunte};
use crate::auditoria::{Entrega, Notas, con_registro};
use crate::busqueda::{self, FragmentoAbierto, Resultado};
use crate::contexto::Contexto;
use crate::db::Bases;
use crate::documentos::{self, ErrorAccion, ErrorSubida, Subida};
use crate::error::ErrorApi;
use crate::grafo::{self, FichaNodo, Vecinos};
use crate::mcp;
use crate::originales::Recepcion;
use crate::paso::{a_paso, hasta_el_paso};
use crate::sesion::{self, ErrorSesion, Sesion};
use crate::turnos::Turno;

/// De sobra para la lista más larga de áreas.
const JSON_MAXIMO: usize = 16 * 1024;
/// El resumen de sesión más largo cabe aunque JSON escriba cada carácter con doce.
const APUNTE_MAXIMO: usize = 32 * 1024;

pub fn rutas(contexto: Contexto) -> Router {
    let servicio = mcp::servicio(&contexto);
    let mcp = any(
        move |State(contexto): State<Contexto>, sesion: EnTurno, peticion: Request| {
            mcp::atender(servicio.clone(), contexto, sesion, peticion)
        },
    );
    let registro = from_fn_with_state(contexto.clone(), con_registro);
    Router::new()
        .route("/api/buscar", get(buscar))
        .route("/api/fragmentos/{id}", get(abrir_fragmento))
        .route("/api/nodos/{id}", get(ver_ficha))
        .route("/api/nodos/{id}/vecinos", get(vecinos))
        // Lleva su propio límite, que se puede configurar.
        .route("/api/documentos", post(subir))
        .route(
            "/api/documentos/{id}/confirmar",
            post(confirmar).layer(DefaultBodyLimit::max(JSON_MAXIMO)),
        )
        .route(
            "/api/documentos/{id}/areas",
            post(cambiar_areas).layer(DefaultBodyLimit::max(JSON_MAXIMO)),
        )
        .route("/api/documentos/{id}/papelera", post(a_papelera))
        .route("/api/documentos/{id}/restaurar", post(restaurar))
        .route("/api/personas/{id}/contexto", get(contexto_de))
        .route("/api/personas/{id}/contexto/cerrar", post(cerrar_contexto))
        .route(
            "/api/personas/{id}/contexto/reabrir",
            post(reabrir_contexto),
        )
        .route("/api/contexto", get(contexto_activo))
        .route("/api/contexto.md", get(contexto_md))
        .route("/api/contexto/buscar", get(buscar_apuntes))
        .route("/api/contexto/historial", get(historial))
        .route(
            "/api/contexto/apuntes",
            post(agregar_apunte).layer(DefaultBodyLimit::max(APUNTE_MAXIMO)),
        )
        .route(
            "/api/contexto/apuntes/{id}/corregir",
            post(corregir_apunte).layer(DefaultBodyLimit::max(APUNTE_MAXIMO)),
        )
        .route("/api/contexto/apuntes/{id}/retirar", post(retirar_apunte))
        .route(
            "/api/contexto/apuntes/{id}/restaurar",
            post(restaurar_apunte),
        )
        .fallback(async || ErrorApi::NoEncontrado)
        .route("/mcp", mcp.layer(DefaultBodyLimit::max(JSON_MAXIMO)))
        .layer(registro)
        // Después del registro: no dice nada de nadie y se revisa cada pocos segundos.
        .route("/salud", get(salud))
        .with_state(contexto)
}

async fn salud(State(bases): State<Bases>) -> Result<Json<Value>, ErrorApi> {
    sqlx::query("SELECT 1")
        .execute(&bases.lector)
        .await
        .map_err(|causa| ErrorApi::base_caida("La revisión de salud", &causa))?;
    Ok(Json(json!({ "estado": "ok" })))
}

/// Lo que espera un archivo que ya llegó a que se guarden otros.
const ESPERA_PROCESO: Duration = Duration::from_secs(30);
/// Lo que se junta antes de escribirlo en disco.
const A_LA_VEZ: usize = 1024 * 1024;

#[derive(Deserialize)]
struct DatosDeSubida {
    /// Si falta, la respuesta es la misma que si está vacío.
    #[serde(default)]
    titulo: String,
    /// El del archivo, si es uno.
    nombre: Option<String>,
    area: Option<Uuid>,
}

/// El cuerpo de la petición es el contenido del archivo, sin envoltura.
async fn subir(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    datos: Result<Query<DatosDeSubida>, QueryRejection>,
    peticion: Request,
) -> Result<(StatusCode, Json<Subida>), ErrorApi> {
    // Antes de recibir el archivo, para no gastar memoria en quien no puede subir.
    if !sesion.puede_subir {
        return Err(ErrorApi::SinPermiso);
    }
    let Query(datos) = datos.map_err(|_| ErrorApi::MalEscrita)?;
    documentos::revisar_titulo(&datos.titulo)?;
    let turno = contexto
        .subidas
        .tomar(sesion.sujeto)
        .await
        .ok_or(ErrorApi::MuchasSubidas)?;
    let recibido = recibir(&contexto, peticion.into_body()).await?;
    let proceso = contexto
        .procesos
        .esperar(sesion.sujeto, ESPERA_PROCESO)
        .await
        .ok_or(ErrorApi::MuchasSubidas)?;
    // En su propia tarea: si quien sube se desconecta, el trabajo termina igual y los turnos no
    // quedan libres antes de tiempo. Los de subir se quedan completos hasta la respuesta, también
    // los lugares que son de todos: son pocos, y una persona puede ocupar dos con dos tokens.
    let notas = sesion.notas().clone();
    let subida = tokio::spawn(async move {
        // El paso se cuenta desde que llegó el archivo: si contara el envío, quien sube elegiría
        // dónde cae el borde.
        let nombre = datos.nombre.as_deref();
        let subida = a_paso(
            contexto.paso,
            documentos::subir(
                &contexto,
                &sesion,
                &datos.titulo,
                nombre,
                recibido,
                datos.area,
            ),
        )
        .await;
        drop((proceso, turno, sesion));
        subida
    });
    let subida = subida
        .await
        .map_err(|error| ErrorSubida::Archivo(error.into()))??;
    notas.dato("documento", subida.documento.to_string());
    let codigo = if subida.repetido {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((codigo, Json(subida)))
}

/// Pasa el archivo al disco conforme llega.
async fn recibir(contexto: &Contexto, cuerpo: Body) -> Result<Recepcion, ErrorApi> {
    let maximo = u64::from(contexto.tamano_maximo_mb) * 1024 * 1024;
    let muy_grande = || ErrorApi::DemasiadoGrande(contexto.tamano_maximo_mb);
    // Es lo que anuncia quien envía, si anuncia algo.
    if cuerpo.size_hint().lower() > maximo {
        return Err(muy_grande());
    }
    let originales = contexto.originales.clone();
    let mut recibido = en_disco(move || originales.recibir()).await?;
    let mut trozos = cuerpo.into_data_stream();
    let limite = Instant::now() + contexto.espera_archivo;
    let mut juntos = Vec::new();
    loop {
        let hasta = limite.min(Instant::now() + contexto.espera_trozo);
        let trozo = timeout_at(hasta, trozos.next())
            .await
            .map_err(|_| ErrorApi::Tardanza)?
            .transpose()
            .map_err(|_| ErrorApi::MalEscrita)?;
        let termino = trozo.is_none();
        // Se copia: guardar los trozos como llegan retendría la memoria de la conexión.
        juntos.extend_from_slice(&trozo.unwrap_or_default());
        if recibido.tamano() + juntos.len() as u64 > maximo {
            return Err(muy_grande());
        }
        if termino || juntos.len() >= A_LA_VEZ {
            (recibido, juntos) = en_disco(move || {
                recibido.escribir(&juntos)?;
                juntos.clear();
                Ok((recibido, juntos))
            })
            .await?;
        }
        if termino {
            return Ok(recibido);
        }
    }
}

/// Escribir en disco detendría las demás peticiones.
async fn en_disco<T: Send + 'static>(
    trabajo: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, ErrorSubida> {
    tokio::task::spawn_blocking(trabajo)
        .await
        .map_err(io::Error::from)
        .and_then(|resultado| resultado)
        .map_err(ErrorSubida::Archivo)
}

/// Sin esto, una petición que nunca termina ocuparía memoria para siempre.
pub(crate) async fn a_tiempo<T>(
    espera: Duration,
    lectura: impl Future<Output = T>,
) -> Result<T, ErrorApi> {
    tokio::time::timeout(espera, lectura)
        .await
        .map_err(|_| ErrorApi::Tardanza)
}

type Identificador = Result<Path<Uuid>, PathRejection>;

/// Algo que no es un identificador tampoco es de nada que exista.
fn identificador(id: Identificador) -> Result<Uuid, ErrorApi> {
    id.map(|Path(id)| id).map_err(|_| ErrorApi::NoEncontrado)
}

#[derive(Deserialize)]
struct Areas {
    areas: Vec<Uuid>,
}

async fn areas(
    contexto: &Contexto,
    sesion: &EnTurno,
    peticion: Request,
) -> Result<Vec<Uuid>, ErrorApi> {
    let Areas { areas } = cuerpo(contexto, peticion)
        .await
        .map_err(|error| match error {
            // Lo único que cabe en este cuerpo es la lista de áreas.
            ErrorApi::MensajeLargo => ErrorAccion::DemasiadasAreas.into(),
            otro => otro,
        })?;
    let elegidas: Vec<String> = areas.iter().map(Uuid::to_string).collect();
    sesion.notas().dato("areas", elegidas);
    Ok(areas)
}

async fn cuerpo<T: DeserializeOwned>(
    contexto: &Contexto,
    peticion: Request,
) -> Result<T, ErrorApi> {
    let leido = a_tiempo(contexto.espera_cuerpo, Json::from_request(peticion, &())).await?;
    leido
        .map(|Json(datos)| datos)
        .map_err(|rechazo| match rechazo {
            JsonRejection::MissingJsonContentType(_) => ErrorApi::SinTipoJson,
            otro if otro.status() == StatusCode::PAYLOAD_TOO_LARGE => ErrorApi::MensajeLargo,
            _ => ErrorApi::MalEscrita,
        })
}

async fn confirmar(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
    peticion: Request,
) -> Result<StatusCode, ErrorApi> {
    let documento = identificador(id)?;
    let areas = areas(&contexto, &sesion, peticion).await?;
    documentos::confirmar(&contexto, &sesion, documento, &areas).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cambiar_areas(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
    peticion: Request,
) -> Result<StatusCode, ErrorApi> {
    let documento = identificador(id)?;
    let areas = areas(&contexto, &sesion, peticion).await?;
    documentos::cambiar_areas(&contexto, &sesion, documento, &areas).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn a_papelera(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
) -> Result<StatusCode, ErrorApi> {
    documentos::a_papelera(&contexto, &sesion, identificador(id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn restaurar(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
) -> Result<StatusCode, ErrorApi> {
    documentos::restaurar(&contexto, &sesion, identificador(id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Pregunta {
    /// Si falta, no hay nada que buscar, igual que si está vacía.
    #[serde(default)]
    q: String,
}

async fn buscar(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    pregunta: Result<Query<Pregunta>, QueryRejection>,
) -> Result<Json<Resultado>, ErrorApi> {
    let lectura = |contexto: Contexto, sesion: Sesion| async move {
        let Query(Pregunta { q }) = pregunta.map_err(|_| ErrorApi::MalEscrita)?;
        Ok(busqueda::buscar(&contexto, &sesion, &q).await?)
    };
    sesion.leer(contexto, lectura).await
}

async fn abrir_fragmento(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
) -> Result<Json<FragmentoAbierto>, ErrorApi> {
    let lectura = |contexto: Contexto, sesion: Sesion| async move {
        busqueda::abrir_fragmento(&contexto, &sesion, identificador(id)?)
            .await?
            .ok_or(ErrorApi::NoEncontrado)
    };
    sesion.leer(contexto, lectura).await
}

async fn ver_ficha(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
) -> Result<Json<FichaNodo>, ErrorApi> {
    let lectura = |contexto: Contexto, sesion: Sesion| async move {
        grafo::ver_ficha(&contexto, &sesion, identificador(id)?)
            .await?
            .ok_or(ErrorApi::NoEncontrado)
    };
    sesion.leer(contexto, lectura).await
}

#[derive(Deserialize)]
struct Filtro {
    tipo: Option<String>,
}

async fn vecinos(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
    filtro: Result<Query<Filtro>, QueryRejection>,
) -> Result<Json<Vecinos>, ErrorApi> {
    let lectura = |contexto: Contexto, sesion: Sesion| async move {
        let id = identificador(id)?;
        let Query(Filtro { tipo }) = filtro.map_err(|_| ErrorApi::MalEscrita)?;
        grafo::vecinos(&contexto, &sesion, id, tipo.as_deref())
            .await?
            .ok_or(ErrorApi::NoEncontrado)
    };
    sesion.leer(contexto, lectura).await
}

async fn contexto_activo(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
) -> Result<Json<Activos>, ErrorApi> {
    let lectura = |contexto: Contexto, sesion: Sesion| async move {
        Ok(apuntes::activos(&contexto, &sesion).await?)
    };
    sesion.leer(contexto, lectura).await
}

async fn contexto_md(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
) -> Result<impl IntoResponse, ErrorApi> {
    let lectura = |contexto: Contexto, sesion: Sesion| async move {
        Ok(apuntes::contexto_md(&contexto, &sesion).await?)
    };
    let Json(archivo) = sesion.leer(contexto, lectura).await?;
    let cabeceras = [
        (CONTENT_TYPE, "text/markdown; charset=utf-8"),
        (CONTENT_DISPOSITION, "attachment; filename=\"contexto.md\""),
    ];
    Ok((cabeceras, archivo.texto))
}

async fn buscar_apuntes(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    pregunta: Result<Query<Pregunta>, QueryRejection>,
) -> Result<Json<Vec<Apunte>>, ErrorApi> {
    let lectura = |contexto: Contexto, sesion: Sesion| async move {
        let Query(Pregunta { q }) = pregunta.map_err(|_| ErrorApi::MalEscrita)?;
        Ok(apuntes::buscar_apuntes(&contexto, &sesion, &q).await?)
    };
    sesion.leer(contexto, lectura).await
}

async fn historial(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
) -> Result<Json<Vec<Apunte>>, ErrorApi> {
    let lectura = |contexto: Contexto, sesion: Sesion| async move {
        Ok(apuntes::historial(&contexto, &sesion).await?)
    };
    sesion.leer(contexto, lectura).await
}

async fn agregar_apunte(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    peticion: Request,
) -> Result<(StatusCode, Json<Agregado>), ErrorApi> {
    let nuevo: NuevoApunte = cuerpo(&contexto, peticion).await?;
    let agregado = a_paso(contexto.paso, apuntes::agregar(&contexto, &sesion, nuevo)).await?;
    sesion.notas().dato("apunte", agregado.apunte.to_string());
    let codigo = if agregado.repetido {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((codigo, Json(agregado)))
}

#[derive(Deserialize)]
struct Correccion {
    texto: String,
    #[serde(default)]
    sin_limites: bool,
}

async fn corregir_apunte(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
    peticion: Request,
) -> Result<(StatusCode, Json<Value>), ErrorApi> {
    let id = identificador(id)?;
    let Correccion { texto, sin_limites } = cuerpo(&contexto, peticion).await?;
    let correccion = apuntes::corregir(&contexto, &sesion, id, &texto, sin_limites);
    let nuevo = a_paso(contexto.paso, correccion).await?;
    sesion.notas().dato("apunte", nuevo.to_string());
    Ok((StatusCode::CREATED, Json(json!({ "apunte": nuevo }))))
}

async fn retirar_apunte(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
) -> Result<StatusCode, ErrorApi> {
    let id = identificador(id)?;
    a_paso(contexto.paso, apuntes::retirar(&contexto, &sesion, id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn restaurar_apunte(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
) -> Result<StatusCode, ErrorApi> {
    let id = identificador(id)?;
    a_paso(contexto.paso, apuntes::restaurar(&contexto, &sesion, id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn contexto_de(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
) -> Result<Json<DeOtro>, ErrorApi> {
    let lectura = |contexto: Contexto, sesion: Sesion| async move {
        Ok(apuntes::contexto_de(&contexto, &sesion, identificador(id)?).await?)
    };
    sesion.leer(contexto, lectura).await
}

async fn cerrar_contexto(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
) -> Result<StatusCode, ErrorApi> {
    cerrar(&contexto, &sesion, id, true).await
}

async fn reabrir_contexto(
    State(contexto): State<Contexto>,
    sesion: EnTurno,
    id: Identificador,
) -> Result<StatusCode, ErrorApi> {
    cerrar(&contexto, &sesion, id, false).await
}

async fn cerrar(
    contexto: &Contexto,
    sesion: &Sesion,
    id: Identificador,
    cerrar: bool,
) -> Result<StatusCode, ErrorApi> {
    let id = identificador(id)?;
    let cambio = apuntes::cerrar(contexto, sesion, id, cerrar);
    a_paso(contexto.paso, cambio).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Una ruta que recibe esto exige un token vigente y ocupa uno de los turnos de su sujeto hasta
/// que lo suelta. Es la única forma de obtener la sesión, así que ninguna ruta se salta el
/// límite.
pub struct EnTurno {
    sesion: Sesion,
    notas: Notas,
    _turno: Turno,
}

impl EnTurno {
    /// Lo que quedará en el registro de esta petición.
    pub(crate) fn notas(&self) -> &Notas {
        &self.notas
    }

    /// Por aquí pasa toda ruta que lee. Lo que tarda no debe decir si existe algo ajeno: ni la
    /// respuesta ni los turnos de quien pide, que quedan libres hasta el siguiente paso. Va en
    /// su propia tarea para que irse no cambie nada.
    ///
    /// El paso se cuenta desde que tiene todos sus turnos: si contara la espera por ellos, quien
    /// pide elegiría dónde cae el borde.
    pub(crate) async fn leer<T, F>(
        self,
        contexto: Contexto,
        lectura: impl FnOnce(Contexto, Sesion) -> F,
    ) -> Result<Json<T>, ErrorApi>
    where
        T: Entrega + Send + 'static,
        F: Future<Output = Result<T, ErrorApi>> + Send + 'static,
    {
        let paso = contexto.paso;
        let (lecturas, propios) = contexto.lecturas.con_propios_aparte();
        let contexto = Contexto {
            lecturas,
            ..contexto
        };
        let lectura = lectura(contexto, self.sesion.clone());
        tokio::spawn(async move {
            let inicio = Instant::now();
            let resultado = lectura.await;
            if let Ok(entrega) = &resultado {
                self.notas.entregado(entrega.entregados());
            }
            hasta_el_paso(propios.desde().unwrap_or(inicio), paso).await;
            propios.soltar();
            drop(self);
            resultado
        })
        .await
        .map_err(|error| ErrorApi::base_caida("Una lectura", &sqlx::Error::Io(error.into())))?
        .map(Json)
    }
}

impl Deref for EnTurno {
    type Target = Sesion;

    fn deref(&self) -> &Sesion {
        &self.sesion
    }
}

impl FromRequestParts<Contexto> for EnTurno {
    type Rejection = ErrorApi;

    async fn from_request_parts(partes: &mut Parts, contexto: &Contexto) -> Result<Self, ErrorApi> {
        // Con dos cabeceras, un intermediario podría haber revisado la otra.
        let mut cabeceras = partes.headers.get_all(AUTHORIZATION).iter();
        let unica = cabeceras.next().filter(|_| cabeceras.next().is_none());
        let token = unica
            .and_then(|valor| valor.to_str().ok()?.split_once(' '))
            .filter(|(esquema, _)| esquema.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token)
            .ok_or(ErrorSesion::Invalido)?;
        let sesion = sesion::validar(&contexto.bases, token).await?;
        let notas = partes.extensions.get::<Notas>().cloned();
        let notas = notas.unwrap_or_default();
        notas.quien(&sesion);
        let turno = contexto.peticiones.tomar(sesion.sujeto).await;
        Ok(Self {
            sesion,
            notas,
            _turno: turno.ok_or(ErrorApi::MuchasPeticiones)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use tower::ServiceExt;

    use super::*;
    use crate::config::Config;

    /// Con reservas que apuntan a un puerto donde no hay nadie.
    fn contexto_sin_base() -> Contexto {
        let reserva = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(100))
            .connect_lazy_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(1),
            );
        let bases = Bases {
            lector: reserva.clone(),
            app: reserva.clone(),
            auditor: reserva.clone(),
            obrero: reserva,
        };
        Contexto::nuevo(bases, &Config::desde_variables(|_| None).unwrap())
    }

    async fn pedir(ruta: &str) -> (u16, String) {
        pedir_con(ruta, &format!("crb_{}", "A".repeat(43))).await
    }

    async fn pedir_con(ruta: &str, token: &str) -> (u16, String) {
        // «/privada» solo existe aquí, para probar qué pasa al pedir la sesión.
        let rutas = rutas(contexto_sin_base()).merge(
            Router::new()
                .route("/privada", get(async |_: EnTurno| ()))
                .with_state(contexto_sin_base()),
        );
        let peticion = Request::get(ruta).header(AUTHORIZATION, format!("Bearer {token}"));
        let respuesta = rutas
            .oneshot(peticion.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let codigo = respuesta.status().as_u16();
        let cuerpo = to_bytes(respuesta.into_body(), 1024).await.unwrap();
        (codigo, String::from_utf8(cuerpo.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn sin_base_se_avisa_en_vez_de_rechazar_el_token() {
        let esperado = (
            503,
            r#"{"error":"La base de datos no responde."}"#.to_owned(),
        );
        assert_eq!(pedir("/salud").await, esperado);
        assert_eq!(pedir("/privada").await, esperado);
        // Tampoco se puede registrar que alguien preguntó.
        assert_eq!(pedir("/no-existe").await, esperado);
    }

    /// Lo que no puede ser un token se rechaza sin ocupar la base, que aquí no responde.
    #[tokio::test]
    async fn un_token_mal_formado_no_llega_a_la_base() {
        let azar = "A".repeat(43);
        for token in [
            String::new(),
            "crb_".to_owned(),
            azar.clone(),
            format!("crb_{}", &azar[1..]),
            format!("crb_{azar}A"),
            format!("CRB_{azar}"),
            format!("crb_{}=", &azar[1..]),
            format!("crb_{}+", &azar[1..]),
            format!("crb_{}/", &azar[1..]),
        ] {
            assert_eq!(pedir_con("/privada", &token).await.0, 401, "{token}");
        }
        for final_valido in ["-", "_", "z", "9"] {
            let token = format!("crb_{}{final_valido}", &azar[1..]);
            assert_eq!(pedir_con("/privada", &token).await.0, 503, "{token}");
        }
    }
}
