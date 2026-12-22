//! Respuestas en pasos de tiempo fijos, para que lo que tarda una lectura no diga si existe
//! algo que quien pregunta no puede ver.
//!
//! Queda un residuo: cerca del borde entre dos pasos, o con la base muy cargada, una diferencia
//! pequeña todavía puede cambiar de paso.

use std::time::Duration;

use tokio::time::{Instant, sleep_until};

/// Entrega el resultado en el siguiente múltiplo de `paso` desde que empezó, haya encontrado
/// algo o no. La lectura debe soltar antes la conexión y los lugares que son de todos; los de quien
/// pregunta, hasta que esto termine. Con cero no espera.
pub async fn a_paso<T>(paso: Duration, lectura: impl Future<Output = T>) -> T {
    let inicio = Instant::now();
    let resultado = lectura.await;
    hasta_el_paso(inicio, paso).await;
    resultado
}

/// Espera al siguiente múltiplo de `paso` desde `inicio`.
pub async fn hasta_el_paso(inicio: Instant, paso: Duration) {
    sleep_until(inicio + al_siguiente(inicio.elapsed(), paso)).await;
}

/// Lo que falta para el siguiente múltiplo de `paso`.
pub fn lo_que_falta(transcurrido: Duration, paso: Duration) -> Duration {
    al_siguiente(transcurrido, paso).saturating_sub(transcurrido)
}

fn al_siguiente(transcurrido: Duration, paso: Duration) -> Duration {
    if paso.is_zero() {
        return Duration::ZERO;
    }
    let pasos = transcurrido.as_nanos().div_ceil(paso.as_nanos()).max(1);
    paso.saturating_mul(u32::try_from(pasos).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redondea_hacia_arriba() {
        let ms = Duration::from_millis;
        for (transcurrido, esperado) in [
            (ms(0), ms(100)),
            (ms(1), ms(100)),
            (ms(100), ms(100)),
            (ms(100) + Duration::from_nanos(1), ms(200)),
            (ms(3012), ms(3100)),
        ] {
            assert_eq!(al_siguiente(transcurrido, ms(100)), esperado);
        }
        assert_eq!(al_siguiente(ms(12), Duration::ZERO), Duration::ZERO);
    }
}
