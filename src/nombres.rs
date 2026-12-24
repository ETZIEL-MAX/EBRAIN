//! Nombres y títulos: que se guarden como se ven. Dos que parecen iguales harían dar
//! permisos a quien no es, y uno que se lee al revés puede disfrazar un archivo.

/// Sin espacios alrededor, o `None` si no queda nada o trae algo que no se ve.
pub fn limpiar(nombre: &str) -> Option<&str> {
    let nombre = nombre.trim();
    (!nombre.is_empty() && nombre.chars().all(se_ve)).then_some(nombre)
}

/// El nombre de un archivo, sin su carpeta ni lo que no se ve. Los que vienen de Windows o de
/// WhatsApp traen a veces caracteres invisibles: no es culpa de quien sube. `None` si no queda
/// nada.
pub fn de_archivo(nombre: &str) -> Option<String> {
    let nombre = nombre.rsplit(['/', '\\']).next()?;
    let visible: String = nombre.chars().filter(|c| se_ve(*c)).collect();
    let visible = visible.trim();
    (!visible.is_empty()).then(|| visible.to_owned())
}

fn se_ve(c: char) -> bool {
    !c.is_control() && !es_invisible(c)
}

/// Lo que no se ve o cambia el orden en que se lee lo demás. Son los caracteres que
/// Unicode llama «default ignorable», más los separadores de línea, las notas al margen
/// y el braille en blanco.
fn es_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{17b4}'
            | '\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}
