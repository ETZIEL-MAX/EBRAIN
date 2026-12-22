//! Cuántas subidas se atienden a la vez. Cada una ocupa memoria, disco y una conexión a la
//! base durante segundos: sin límite, unas pocas dejarían sin servicio a los demás.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

const SUBIDAS_A_LA_VEZ: usize = 2;

/// Los sujetos que están subiendo algo. Cada uno puede tener una subida.
#[derive(Clone, Default)]
pub struct Turnos(Arc<Mutex<HashSet<Uuid>>>);

impl Turnos {
    /// `None` si ese sujeto ya está subiendo algo o si no hay lugar.
    pub fn tomar(&self, sujeto: Uuid) -> Option<Turno> {
        let mut ocupados = self.ocupados();
        (ocupados.len() < SUBIDAS_A_LA_VEZ && ocupados.insert(sujeto)).then(|| Turno {
            turnos: self.clone(),
            sujeto,
        })
    }

    fn ocupados(&self) -> MutexGuard<'_, HashSet<Uuid>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Se devuelve al soltarse.
pub struct Turno {
    turnos: Turnos,
    sujeto: Uuid,
}

impl Drop for Turno {
    fn drop(&mut self) {
        self.turnos.ocupados().remove(&self.sujeto);
    }
}
