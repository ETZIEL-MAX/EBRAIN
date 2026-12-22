//! Cuánto trabajo se atiende a la vez. Las conexiones a la base son pocas y algunas peticiones
//! las ocupan durante segundos: sin límite, una sola persona dejaría sin servicio a los demás.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;
use uuid::Uuid;

/// Lo que se espera por un lugar.
const ESPERA: Duration = Duration::from_secs(1);

/// Cuántos caben a la vez y cuántos más pueden esperar. Los demás se rechazan de inmediato,
/// para que la espera no se llene.
#[derive(Clone, Copy)]
pub struct Cupo {
    pub lugares: usize,
    pub en_espera: usize,
}

#[derive(Clone)]
pub struct Turnos {
    por_sujeto: Cupo,
    /// Una por cada sujeto que ha entrado: no son más que los que hay en la empresa.
    filas: Arc<Mutex<HashMap<Uuid, Fila>>>,
    todos: Option<Fila>,
}

impl Turnos {
    pub fn por_sujeto(cupo: Cupo) -> Self {
        Self {
            por_sujeto: cupo,
            filas: Arc::default(),
            todos: None,
        }
    }

    /// Además, un límite para todos los sujetos juntos.
    pub fn en_total(self, cupo: Cupo) -> Self {
        Self {
            todos: Some(Fila::nueva(cupo)),
            ..self
        }
    }

    /// `None` si no hubo lugar. Quien espera su turno no debe tener una conexión.
    pub async fn tomar(&self, sujeto: Uuid) -> Option<Turno> {
        let fila = self
            .filas
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(sujeto)
            .or_insert_with(|| Fila::nueva(self.por_sujeto))
            .clone();
        let suyo = fila.entrar().await?;
        let de_todos = match &self.todos {
            Some(fila) => Some(fila.entrar().await?),
            None => None,
        };
        Some(Turno {
            _suyo: suyo,
            _de_todos: de_todos,
        })
    }
}

/// Se devuelve al soltarse.
pub struct Turno {
    _suyo: OwnedSemaphorePermit,
    _de_todos: Option<OwnedSemaphorePermit>,
}

#[derive(Clone)]
struct Fila {
    lugares: Arc<Semaphore>,
    en_espera: Arc<Semaphore>,
}

impl Fila {
    fn nueva(cupo: Cupo) -> Self {
        Self {
            lugares: Arc::new(Semaphore::new(cupo.lugares)),
            en_espera: Arc::new(Semaphore::new(cupo.en_espera)),
        }
    }

    /// Un lugar que se desocupa es de quien lleva más tiempo esperando.
    async fn entrar(&self) -> Option<OwnedSemaphorePermit> {
        if let Ok(lugar) = self.lugares.clone().try_acquire_owned() {
            return Some(lugar);
        }
        let _esperando = self.en_espera.try_acquire().ok()?;
        timeout(ESPERA, self.lugares.clone().acquire_owned())
            .await
            .ok()?
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const UNO: Uuid = Uuid::from_u128(1);
    const OTRO: Uuid = Uuid::from_u128(2);

    fn cupo(lugares: usize, en_espera: usize) -> Cupo {
        Cupo { lugares, en_espera }
    }

    /// Si se obtuvo un turno y si hubo que esperar.
    async fn probar(turnos: &Turnos, sujeto: Uuid) -> (bool, bool) {
        let inicio = Instant::now();
        let turno = turnos.tomar(sujeto).await;
        (turno.is_some(), inicio.elapsed() >= ESPERA)
    }

    #[tokio::test]
    async fn cada_sujeto_tiene_los_suyos_y_una_espera_limitada() {
        let turnos = Turnos::por_sujeto(cupo(2, 1));
        let _a = turnos.tomar(UNO).await.unwrap();
        let _b = turnos.tomar(UNO).await.unwrap();

        // Una espera en vano y otra, que ya no cabe, se rechaza de inmediato.
        let intentos = tokio::join!(probar(&turnos, UNO), probar(&turnos, UNO));

        assert_eq!(intentos, ((false, true), (false, false)));
        assert_eq!(probar(&turnos, OTRO).await, (true, false));
    }

    #[tokio::test]
    async fn quien_espera_recibe_el_primero_que_se_suelta() {
        let turnos = Turnos::por_sujeto(cupo(1, 1));
        let primero = turnos.tomar(UNO).await.unwrap();
        let soltar = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(primero);
        };

        let (segundo, ()) = tokio::join!(turnos.tomar(UNO), soltar);

        assert!(segundo.is_some());
    }

    #[tokio::test]
    async fn irse_o_fallar_devuelve_el_turno_y_el_lugar_en_la_espera() {
        let turnos = Turnos::por_sujeto(cupo(1, 1));
        for _ in 0..3 {
            let suyos = turnos.clone();
            let falla = tokio::spawn(async move {
                let _turno = suyos.tomar(UNO).await.unwrap();
                panic!("a propósito");
            });
            assert!(falla.await.unwrap_err().is_panic());

            let turno = turnos.tomar(UNO).await.unwrap();
            let espera = timeout(Duration::from_millis(20), turnos.tomar(UNO)).await;
            assert!(espera.is_err(), "no esperó");
            drop(turno);
        }
    }

    #[tokio::test]
    async fn el_limite_de_todos_tambien_cuenta() {
        let turnos = Turnos::por_sujeto(cupo(1, 0)).en_total(cupo(1, 0));
        let turno = turnos.tomar(UNO).await.unwrap();
        assert_eq!(probar(&turnos, OTRO).await, (false, false));
        drop(turno);
        // Al otro no se le quedó ocupado el suyo.
        assert_eq!(probar(&turnos, OTRO).await, (true, false));
    }
}
