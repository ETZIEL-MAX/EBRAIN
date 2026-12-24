//! Divide un texto en fragmentos que una IA pueda abrir gastando pocos tokens.

use std::ops::Range;

use serde_json::{Value, json};

use crate::grafo::{ENLACE_CON_CORCHETES, enlaces};
use crate::lector::Parte;

/// Al abrir un fragmento, la respuesta tiene hasta 800 tokens, de 3 caracteres. Lo que sobra es
/// para el título, los demás datos y lo que JSON escribe con dos caracteres.
pub const CARACTERES_MAXIMOS: usize = 2000;

#[derive(Debug, PartialEq, Eq)]
pub struct Fragmento {
    /// Empieza en 1: el 0 es la ficha del archivo.
    pub orden: i32,
    /// El renglón donde empieza.
    pub ubicacion: Value,
    pub texto: String,
}

/// Corta al final de un párrafo; si el párrafo no cabe, al final de una oración; si la
/// oración no cabe, entre palabras. Los fragmentos seguidos forman el texto original.
pub fn fragmentar(texto: &str) -> Vec<Fragmento> {
    let mut fragmentos = Vec::new();
    let mut resto = texto;
    let mut renglon = 1;
    for orden in 1.. {
        if resto.is_empty() {
            break;
        }
        let (parte, siguiente) = resto.split_at(corte(resto));
        let blancos = &parte[..inicio(parte)];
        fragmentos.push(Fragmento {
            orden,
            ubicacion: json!({ "renglon": renglon + blancos.matches('\n').count() }),
            texto: parte.to_owned(),
        });
        renglon += parte.matches('\n').count();
        resto = siguiente;
    }
    fragmentos
}

/// Lo mismo con cada parte de un archivo, sin juntar nunca dos: así, lo que se encuentra dice en
/// qué página está. El renglón es dentro de su parte.
pub fn fragmentar_partes(partes: &[Parte]) -> Vec<Fragmento> {
    let de_una = |parte: &Parte| {
        let fragmentos = fragmentar(&parte.texto);
        let basta = fragmentos.len() == 1 && !parte.ubicacion.is_empty();
        let lugar = parte.ubicacion.clone();
        fragmentos.into_iter().map(move |mut fragmento| {
            let mut ubicacion = lugar.clone();
            if !basta && let Some(renglon) = fragmento.ubicacion.get("renglon") {
                ubicacion.insert("renglon".to_owned(), renglon.clone());
            }
            fragmento.ubicacion = ubicacion.into();
            fragmento
        })
    };
    (1..)
        .zip(partes.iter().flat_map(de_una))
        .map(|(orden, fragmento)| Fragmento { orden, ..fragmento })
        .collect()
}

/// Dónde empieza lo que no son espacios.
fn inicio(texto: &str) -> usize {
    texto.len() - texto.trim_start().len()
}

fn corte(texto: &str) -> usize {
    let Some((limite, _)) = texto.char_indices().nth(CARACTERES_MAXIMOS) else {
        return texto.len();
    };
    let ventana = &texto[..limite];
    // Un enlace partido ya no conecta nada.
    let fin = texto[limite..]
        .char_indices()
        .nth(ENLACE_CON_CORCHETES)
        .map_or(texto.len(), |(i, _)| limite + i);
    let enlaces: Vec<Range<usize>> = enlaces(&texto[..fin]).collect();
    let partido = |i: usize| enlaces.iter().find(|e| e.start < i && i < e.end);
    // Antes de aquí, el fragmento quedaría en blanco.
    let inicio = inicio(ventana);
    let sirve = |i: &usize| *i > inicio && partido(*i).is_none();

    fines_de_parrafo(ventana)
        .filter(sirve)
        .last()
        .or_else(|| fines_de_oracion(ventana).filter(sirve).last())
        .or_else(|| fines_de_palabra(ventana).find(sirve))
        .unwrap_or_else(|| match partido(limite) {
            Some(enlace) if enlace.start > inicio => enlace.start,
            _ => sin_separar_acentos(texto, limite),
        })
}

/// Después de cada renglón en blanco.
fn fines_de_parrafo(ventana: &str) -> impl Iterator<Item = usize> {
    let mut fin = 0;
    ventana.split_inclusive('\n').filter_map(move |renglon| {
        fin += renglon.len();
        let en_blanco = renglon.ends_with('\n') && renglon.trim().is_empty();
        en_blanco.then_some(fin)
    })
}

/// Un salto de renglón también cuenta: así no se parten las listas.
fn fines_de_oracion(ventana: &str) -> impl Iterator<Item = usize> {
    let mut anterior = ' ';
    ventana.char_indices().filter_map(move |(i, c)| {
        let tras_punto = matches!(anterior, '.' | '!' | '?' | '…') && c.is_whitespace();
        anterior = c;
        (c == '\n' || tras_punto).then_some(i + c.len_utf8())
    })
}

/// Del último al primero.
fn fines_de_palabra(ventana: &str) -> impl Iterator<Item = usize> {
    let espacios = ventana
        .char_indices()
        .rev()
        .filter(|(_, c)| c.is_whitespace());
    espacios.map(|(i, espacio)| i + espacio.len_utf8())
}

/// Un acento puede venir como carácter aparte de su letra.
fn sin_separar_acentos(texto: &str, limite: usize) -> usize {
    let empieza_con_acento =
        |i: usize| texto[i..].starts_with(|c| ('\u{300}'..='\u{36f}').contains(&c));
    if !empieza_con_acento(limite) {
        return limite;
    }
    texto[..limite]
        .char_indices()
        .rev()
        .map(|(i, _)| i)
        .find(|i| *i > 0 && !empieza_con_acento(*i))
        .unwrap_or(limite)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn textos(texto: &str) -> Vec<String> {
        let fragmentos = fragmentar(texto);
        for (i, fragmento) in fragmentos.iter().enumerate() {
            assert_eq!(fragmento.orden, i32::try_from(i + 1).unwrap());
            assert!(fragmento.texto.chars().count() <= CARACTERES_MAXIMOS);
            assert!(!fragmento.texto.is_empty());
        }
        let textos: Vec<String> = fragmentos.into_iter().map(|f| f.texto).collect();
        assert_eq!(textos.concat(), texto, "se perdió o cambió algo");
        textos
    }

    #[test]
    fn un_texto_corto_queda_entero() {
        let texto = "Uno.\n\nDos. Tres.\n";
        assert_eq!(textos(texto), [texto]);
        let justo = "ñ".repeat(CARACTERES_MAXIMOS);
        assert_eq!(textos(&justo), [justo]);
        assert_eq!(textos(""), [""; 0]);
    }

    #[test]
    fn corta_primero_en_parrafos() {
        for salto in ["\n\n", "\r\n\r\n", "\n \t\n"] {
            let uno = format!("{}. Fin.{salto}", "a".repeat(1500));
            let dos = format!("{}. Fin.{salto}", "b".repeat(1500));
            assert_eq!(textos(&format!("{uno}{dos}")), [uno, dos]);
        }
    }

    #[test]
    fn un_parrafo_largo_se_corta_en_oraciones() {
        for fin in [". ", "? ", "! ", "… ", ".\n", "\n"] {
            let uno = format!("Es {}{fin}", "a a".repeat(500));
            let dos = format!("Es {}{fin}", "b b".repeat(500));
            assert_eq!(textos(&format!("{uno}{dos}")), [uno, dos], "{fin:?}");
        }
        // El punto de una cifra no termina la oración.
        let uno = format!("{} ", "a".repeat(1600));
        let dos = format!("cuesta 1.500 {}", "b".repeat(800));
        let partes = textos(&format!("{uno}{dos}"));
        assert!(partes.iter().all(|p| !p.ends_with("1.")), "{partes:?}");
    }

    #[test]
    fn una_oracion_larga_se_corta_entre_palabras() {
        let texto = "información ".repeat(1000);
        for parte in textos(&texto) {
            assert!(parte.ends_with(' '), "{parte}");
        }
    }

    #[test]
    fn no_parte_caracteres_con_acento() {
        // Una sola palabra, sin dónde cortar.
        assert_eq!(textos(&"ñá".repeat(3000)).len(), 3);
        // Con el acento como carácter aparte, como en macOS.
        let texto = format!("x{}", "o\u{301}".repeat(3000));
        for parte in textos(&texto) {
            assert!(!parte.starts_with('\u{301}'));
        }
        // Un texto extraño tampoco lo detiene.
        textos(&"\u{301}".repeat(5000));
        textos(&"\n".repeat(5000));
    }

    #[test]
    fn no_parte_un_enlace() {
        let enlace = "[[proveedor:Aceros S. A. de C. V.|vende. a|producto:Tubo de 1. Largo]]";
        // Con el límite en cada lugar del enlace, y con cada forma de cortar.
        for (letra, antes) in [
            ("a", " "),
            ("a", ""),
            ("a a", " "),
            ("a. a", ""),
            ("ñ", ". "),
        ] {
            for sobra in 0..=enlace.len() + 2 {
                let mut relleno = letra.repeat(CARACTERES_MAXIMOS / letra.chars().count() + 1);
                relleno = relleno.chars().take(CARACTERES_MAXIMOS - sobra).collect();
                let texto = format!("{relleno}{antes}{enlace} y sigue {}", "b ".repeat(1500));
                let enteros = textos(&texto).iter().filter(|p| p.contains(enlace)).count();
                assert_eq!(enteros, 1, "{letra:?} {antes:?} {sobra}");
            }
        }
        // Uno más largo de lo normal no es un enlace.
        textos(&format!("[[dato:{}]]", "a ".repeat(3000)));
        textos(&"[[".repeat(3000));
        textos(&"[[dato:a. b]]".repeat(500));
    }

    #[test]
    fn la_ubicacion_es_el_renglon() {
        let texto = format!("{}\n\n{}\n\nfin", "a\n".repeat(900), "b".repeat(1999));
        let renglones: Vec<Value> = fragmentar(&texto)
            .into_iter()
            .map(|f| f.ubicacion)
            .collect();
        assert_eq!(
            renglones,
            [
                json!({ "renglon": 1 }),
                json!({ "renglon": 903 }),
                json!({ "renglon": 905 })
            ]
        );
    }
}
