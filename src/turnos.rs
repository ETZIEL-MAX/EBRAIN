//! Cuánto trabajo pesado se atiende a la vez. Cada subida o búsqueda ocupa una conexión a la
//! base, a veces durante segundos: sin límite, unas pocas dejarían sin servicio a los demás.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

#[derive(Clone)]
pub struct Turnos {
    en_total: usize,
    por_sujeto: usize,
    /// Cuántos tiene cada sujeto. Quien no tiene ninguno no está.
    ocupados: Arc<Mutex<HashMap<Uuid, usize>>>,
}

impl Turnos {
    pub fn nuevos(en_total: usize, por_sujeto: usize) -> Self {
        Self {
            en_total,
            por_sujeto,
            ocupados: Arc::default(),
        }
    }

    /// `None` si ese sujeto ya tiene los suyos o si no hay lugar.
    pub fn tomar(&self, sujeto: Uuid) -> Option<Turno> {
        let mut ocupados = self.ocupados();
        let suyos = ocupados.get(&sujeto).copied().unwrap_or(0);
        if suyos >= self.por_sujeto || ocupados.values().sum::<usize>() >= self.en_total {
            return None;
        }
        ocupados.insert(sujeto, suyos + 1);
        Some(Turno {
            turnos: self.clone(),
            sujeto,
        })
    }

    fn ocupados(&self) -> MutexGuard<'_, HashMap<Uuid, usize>> {
        self.ocupados.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Se devuelve al soltarse.
pub struct Turno {
    turnos: Turnos,
    sujeto: Uuid,
}

impl Drop for Turno {
    fn drop(&mut self) {
        let mut ocupados = self.turnos.ocupados();
        if let Some(suyos) = ocupados.get_mut(&self.sujeto) {
            *suyos -= 1;
            if *suyos == 0 {
                ocupados.remove(&self.sujeto);
            }
        }
    }
}
