//! Cuánto trabajo se atiende a la vez. Las conexiones a la base son pocas y algunas peticiones
//! las ocupan durante segundos: sin límite, una sola persona dejaría sin servicio a los demás.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

/// Lo que se espera por un turno, en todas sus filas juntas.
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
        self.tomar_antes(sujeto, Instant::now() + ESPERA).await
    }

    /// Lo mismo, con otra paciencia.
    pub async fn esperar(&self, sujeto: Uuid, espera: Duration) -> Option<Turno> {
        self.tomar_antes(sujeto, Instant::now() + espera).await
    }

    async fn tomar_antes(&self, sujeto: Uuid, limite: Instant) -> Option<Turno> {
        Some(Turno {
            _suyo: self.el_suyo(sujeto, limite).await?,
            _de_todos: self.el_de_todos(limite).await?,
        })
    }

    async fn el_suyo(&self, sujeto: Uuid, limite: Instant) -> Option<OwnedSemaphorePermit> {
        let fila = self
            .filas
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(sujeto)
            .or_insert_with(|| Fila::nueva(self.por_sujeto))
            .clone();
        fila.entrar(limite).await
    }

    /// `Some(None)` si no hay límite para todos juntos.
    async fn el_de_todos(&self, limite: Instant) -> Option<Option<OwnedSemaphorePermit>> {
        match &self.todos {
            Some(fila) => fila.entrar(limite).await.map(Some),
            None => Some(None),
        }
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
    async fn entrar(&self, limite: Instant) -> Option<OwnedSemaphorePermit> {
        if let Ok(lugar) = self.lugares.clone().try_acquire_owned() {
            return Some(lugar);
        }
        let _esperando = self.en_espera.try_acquire().ok()?;
        timeout_at(limite, self.lugares.clone().acquire_owned())
            .await
            .ok()?
            .ok()
    }
}

/// Para qué se lee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lectura {
    Busqueda,
    /// La ficha o los vecinos de un nodo.
    Grafo,
    Otra,
}

/// Reparte las conexiones de lectura. Quien ya tiene lugar en una fila puede esperar en la
/// siguiente, y siempre van en el mismo orden: la del sujeto, la del tipo de lectura y la de
/// todas. Así nadie se queda esperando a quien lo espera.
#[derive(Clone)]
pub struct Lecturas {
    busquedas: Turnos,
    grafo: Turnos,
    todas: Fila,
    propios: Option<Propios>,
}

/// Lugares que solo cuentan para un sujeto. Quien los tiene puede notar cuándo se desocupan, así
/// que duran hasta que recibe la respuesta: si no, le dirían cuánto tardó de verdad. Los de
/// todos y la conexión sí se sueltan al terminar el trabajo, para no detener a los demás.
#[derive(Clone, Default)]
pub struct Propios(Arc<Mutex<Vec<(OwnedSemaphorePermit, Instant)>>>);

impl Propios {
    fn lista(&self) -> MutexGuard<'_, Vec<(OwnedSemaphorePermit, Instant)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn guardar(&self, lugar: OwnedSemaphorePermit) {
        self.lista().push((lugar, Instant::now()));
    }

    /// Cuándo obtuvo el último, si tomó alguno.
    pub fn desde(&self) -> Option<Instant> {
        self.lista().last().map(|(_, desde)| *desde)
    }

    pub fn soltar(self) {
        self.lista().clear();
    }
}

impl Lecturas {
    /// Siete a la vez: de las diez conexiones quedan tres para validar tokens y revisar la
    /// salud. Las búsquedas y el grafo juntos no llenan las siete.
    pub fn nuevas() -> Self {
        let cupo = |lugares, en_espera| Cupo { lugares, en_espera };
        Self {
            // Cada sujeto tiene hasta cuatro peticiones a la vez: las dos que no caben esperan.
            busquedas: Turnos::por_sujeto(cupo(2, 2)).en_total(cupo(3, 16)),
            grafo: Turnos::por_sujeto(cupo(2, 2)).en_total(cupo(3, 16)),
            todas: Fila::nueva(cupo(7, 64)),
            propios: None,
        }
    }

    /// Las mismas filas, pero los lugares del sujeto quedan ocupados hasta que se sueltan aparte.
    pub fn con_propios_aparte(&self) -> (Self, Propios) {
        let propios = Propios::default();
        let lecturas = Self {
            propios: Some(propios.clone()),
            ..self.clone()
        };
        (lecturas, propios)
    }

    /// Como `Turnos::tomar`.
    pub async fn tomar(&self, sujeto: Uuid, lectura: Lectura) -> Option<TurnoDeLectura> {
        let limite = Instant::now() + ESPERA;
        let de_su_tipo = match lectura {
            Lectura::Busqueda => Some(&self.busquedas),
            Lectura::Grafo => Some(&self.grafo),
            Lectura::Otra => None,
        };
        let (mut suyo, mut de_tipo) = (None, None);
        if let Some(turnos) = de_su_tipo {
            let lugar = turnos.el_suyo(sujeto, limite).await?;
            match &self.propios {
                Some(propios) => propios.guardar(lugar),
                None => suyo = Some(lugar),
            }
            de_tipo = turnos.el_de_todos(limite).await?;
        }
        Some(TurnoDeLectura {
            _suyo: suyo,
            _de_tipo: de_tipo,
            _de_todas: self.todas.entrar(limite).await?,
        })
    }
}

/// Lo exige `Bases::leer_sesion`, y solo lo da `Lecturas`.
pub struct TurnoDeLectura {
    _suyo: Option<OwnedSemaphorePermit>,
    _de_tipo: Option<OwnedSemaphorePermit>,
    _de_todas: OwnedSemaphorePermit,
}

#[cfg(test)]
mod tests {
    use tokio::time::timeout;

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

    /// Turnos para leer eso, uno por cada sujeto.
    async fn varias(l: &Lecturas, sujetos: &[Uuid], que: Lectura) -> Vec<TurnoDeLectura> {
        let mut turnos = Vec::new();
        for sujeto in sujetos {
            turnos.push(l.tomar(*sujeto, que).await.expect("no hubo lugar"));
        }
        turnos
    }

    #[tokio::test]
    async fn siempre_quedan_lugares_para_las_demas_lecturas() {
        let l = Lecturas::nuevas();
        let sujetos = [1, 2, 3, 4].map(Uuid::from_u128);
        let _buscan = varias(&l, &[sujetos[0], sujetos[0], sujetos[1]], Lectura::Busqueda).await;
        let _exploran = varias(&l, &[sujetos[0], sujetos[0], sujetos[1]], Lectura::Grafo).await;
        for que in [Lectura::Busqueda, Lectura::Grafo] {
            assert!(l.tomar(sujetos[3], que).await.is_none());
        }
        let abre = varias(&l, &[sujetos[3]], Lectura::Otra).await;
        // Siete en total.
        assert!(l.tomar(sujetos[2], Lectura::Otra).await.is_none());
        drop(abre);
        assert!(l.tomar(sujetos[2], Lectura::Otra).await.is_some());
    }

    #[tokio::test]
    async fn cada_quien_explora_con_dos_y_la_espera_es_de_un_segundo_en_total() {
        let l = Lecturas::nuevas();
        let suyos = varias(&l, &[UNO, UNO], Lectura::Grafo).await;
        assert!(l.tomar(UNO, Lectura::Grafo).await.is_none());
        let otro = varias(&l, &[OTRO], Lectura::Grafo).await;
        let _demas = varias(&l, &[UNO; 4], Lectura::Otra).await;

        // Espera su propio lugar, después el de su tipo y al final el de todas.
        let soltar = async {
            tokio::time::sleep(Duration::from_millis(600)).await;
            drop(suyos);
        };
        let inicio = Instant::now();
        let (primera, ()) = tokio::join!(l.tomar(UNO, Lectura::Grafo), soltar);
        assert!(primera.is_some());
        drop((primera, otro));
        assert!(inicio.elapsed() < ESPERA);

        let _todas = varias(&l, &[OTRO; 3], Lectura::Otra).await;
        let inicio = Instant::now();
        assert!(l.tomar(UNO, Lectura::Grafo).await.is_none());
        assert!(inicio.elapsed() < ESPERA + Duration::from_millis(300));
        // No se le quedó ocupado el lugar que sí había tomado.
        drop(_todas);
        varias(&l, &[UNO, UNO], Lectura::Grafo).await;
    }
}
