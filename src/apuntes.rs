//! El contexto de cada persona: apuntes cortos que comparten las IA conectadas a su nombre. Con
//! ellos se arma `contexto.md` cada vez que se pide.
//!
//! Qué apuntes recibe cada quien y quién puede cambiarlos lo decide la base (0009).

use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::postgres::PgArguments;
use sqlx::query::QueryScalar;
use uuid::Uuid;

use crate::auditoria::Entrega;
use crate::busqueda::{
    CARACTERES_POR_TOKEN, ErrorBusqueda, TOKENS_POR_BUSQUEDA, como_json, interpretar, tiene_codigo,
    tokens_aprox, turno,
};
use crate::contexto::Contexto;
use crate::db::EnLectura;
use crate::nombres;
use crate::sesion::{ErrorSesion, Sesion};
use crate::turnos::Lectura;

const APUNTE_MAXIMO: usize = 600;
const RESUMEN_MAXIMO: usize = 1_500;
const FUENTES_MAXIMAS: usize = 20;
const TOKENS_DE_CONTEXTO: usize = 800;
const HALLADOS_MAXIMOS: i32 = 20;
const HISTORIAL_MAXIMO: i32 = 1_000;
/// El tope que pone la base.
const ACTIVOS_MAXIMOS: i32 = 2_000;
/// De cada sección, los que se leen para armar `contexto.md`. Con su fecha y su autor, tantos ya
/// no caben aunque sean de una letra.
const POR_SECCION: i32 = 120;

const NO_SE_LEE: &str =
    "El texto no puede estar vacío ni llevar caracteres invisibles, como los de algunos emojis.";
const MUY_LARGO: &str =
    "Un apunte lleva como máximo 600 caracteres, y un resumen de sesión, 1,500.";
const MUCHAS_FUENTES: &str = "Indica como máximo 20 fuentes.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum Seccion {
    /// Quién es y en qué trabaja.
    Persona,
    Preferencias,
    Decisiones,
    Pendientes,
    /// El resumen de una sesión.
    Sesion,
}

#[derive(Debug, Deserialize)]
pub struct NuevoApunte {
    pub seccion: Seccion,
    pub texto: String,
    /// Los documentos en que se basa.
    #[serde(default)]
    pub fuentes: Vec<Uuid>,
    #[serde(default)]
    pub solo_ia_local: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Agregado {
    pub apunte: Uuid,
    /// Ya había uno igual, así que no se creó otro.
    pub repetido: bool,
    /// Por algo que se leyó, no lo recibirán todas las IA de la persona.
    pub limitado: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Apunte {
    pub id: Uuid,
    pub seccion: Seccion,
    pub texto: String,
    pub autor: String,
    /// El día, en la zona horaria de la empresa.
    pub creado: String,
    pub fuentes: Vec<Uuid>,
    pub solo_ia_local: bool,
    /// La versión anterior.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrige: Option<Uuid>,
    /// El día en que se retiró o se corrigió.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retirado: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Activos {
    /// De quién es el contexto.
    pub persona: String,
    pub apuntes: Vec<Apunte>,
}

/// Lo que recibe el dueño.
#[derive(Debug, Serialize)]
pub struct DeOtro {
    pub persona: String,
    /// El día en que se cerró, si está cerrado.
    pub cerrado: Option<String>,
    /// Primero los activos y después los retirados.
    pub apuntes: Vec<Apunte>,
}

/// `contexto.md`.
#[derive(Debug)]
pub struct Archivo {
    pub texto: String,
    /// Los que cupieron.
    pub apuntes: Vec<Uuid>,
}

impl Entrega for Vec<Apunte> {
    fn entregados(&self) -> Vec<Uuid> {
        self.iter().map(|apunte| apunte.id).collect()
    }
}

impl Entrega for Activos {
    fn entregados(&self) -> Vec<Uuid> {
        self.apuntes.entregados()
    }
}

impl Entrega for DeOtro {
    fn entregados(&self) -> Vec<Uuid> {
        self.apuntes.entregados()
    }
}

impl Entrega for Archivo {
    fn entregados(&self) -> Vec<Uuid> {
        self.apuntes.clone()
    }
}

#[derive(Debug)]
pub enum ErrorApunte {
    /// Los de la sesión, los turnos, la consulta y la base son los mismos que al buscar.
    Lectura(ErrorBusqueda),
    Sesion(ErrorSesion),
    /// Una IA que no va a nombre de nadie.
    SinPersona,
    /// El dueño lo cerró.
    Cerrado,
    /// El apunte o una fuente no existe o no lo puede ver: no se dice cuál.
    NoEncontrado,
    SinPermiso,
    /// Lleva la explicación.
    NoValido(&'static str),
    /// Solo se corrige lo activo.
    Retirado,
    TopeDiario,
    TopeActivos,
}

impl From<ErrorSesion> for ErrorApunte {
    fn from(error: ErrorSesion) -> Self {
        Self::Sesion(error)
    }
}

impl From<ErrorBusqueda> for ErrorApunte {
    fn from(error: ErrorBusqueda) -> Self {
        match error {
            ErrorBusqueda::Sesion(error) => Self::Sesion(error),
            error => Self::Lectura(error),
        }
    }
}

impl From<sqlx::Error> for ErrorApunte {
    fn from(error: sqlx::Error) -> Self {
        Self::Lectura(error.into())
    }
}

/// Lo que responden las funciones de la base que cambian algo.
fn segun(resultado: &str) -> Result<(), ErrorApunte> {
    Err(match resultado {
        "hecho" | "repetido" => return Ok(()),
        "sin_persona" => ErrorApunte::SinPersona,
        "cerrado" => ErrorApunte::Cerrado,
        "no_encontrado" => ErrorApunte::NoEncontrado,
        "sin_permiso" => ErrorApunte::SinPermiso,
        "retirado" => ErrorApunte::Retirado,
        "largo" => ErrorApunte::NoValido(MUY_LARGO),
        "lleno" => ErrorApunte::TopeActivos,
        "muchos_hoy" => ErrorApunte::TopeDiario,
        otro => {
            let causa = format!("resultado desconocido: {otro}");
            sqlx::Error::Decode(causa.into()).into()
        }
    })
}

/// En una sola línea, para que ningún apunte simule un encabezado ni otro apunte.
fn en_una_linea(texto: &str, maximo: usize) -> Result<String, ErrorApunte> {
    let texto = texto.split_whitespace().collect::<Vec<_>>().join(" ");
    if nombres::limpiar(&texto).is_none() {
        return Err(ErrorApunte::NoValido(NO_SE_LEE));
    }
    if texto.chars().count() > maximo {
        return Err(ErrorApunte::NoValido(MUY_LARGO));
    }
    Ok(texto)
}

/// Agrega al contexto de la persona de esa sesión. Lo que anota una IA hereda límites de lo que
/// recibió antes con ese token.
pub async fn agregar(
    contexto: &Contexto,
    sesion: &Sesion,
    nuevo: NuevoApunte,
) -> Result<Agregado, ErrorApunte> {
    let maximo = match nuevo.seccion {
        Seccion::Sesion => RESUMEN_MAXIMO,
        _ => APUNTE_MAXIMO,
    };
    let texto = en_una_linea(&nuevo.texto, maximo)?;
    if nuevo.fuentes.len() > FUENTES_MAXIMAS {
        return Err(ErrorApunte::NoValido(MUCHAS_FUENTES));
    }
    let mut tx = contexto.bases.apuntar_sesion(sesion).await?;
    let (resultado, apunte, limitado): (String, Option<Uuid>, Option<bool>) =
        sqlx::query_as("SELECT * FROM agregar_apunte($1, $2, $3, $4, $5, $6)")
            .bind(Uuid::new_v4())
            .bind(nuevo.seccion)
            .bind(texto)
            .bind(nuevo.fuentes)
            .bind(nuevo.solo_ia_local)
            .bind(sesion.token)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    segun(&resultado)?;
    Ok(Agregado {
        apunte: apunte.ok_or(sqlx::Error::RowNotFound)?,
        repetido: resultado == "repetido",
        limitado: limitado.unwrap_or_default(),
    })
}

/// Crea una versión nueva y retira la anterior. Devuelve la nueva. Con `sin_limites` deja de
/// depender de lo que había leído la IA que lo anotó, pero no de sus fuentes.
pub async fn corregir(
    contexto: &Contexto,
    sesion: &Sesion,
    apunte: Uuid,
    texto: &str,
    sin_limites: bool,
) -> Result<Uuid, ErrorApunte> {
    let texto = en_una_linea(texto, RESUMEN_MAXIMO)?;
    let nuevo = Uuid::new_v4();
    let accion = sqlx::query_scalar("SELECT corregir_apunte($1, $2, $3, $4)")
        .bind(apunte)
        .bind(nuevo)
        .bind(texto)
        .bind(sin_limites);
    cambiar(contexto, sesion, accion).await?;
    Ok(nuevo)
}

pub async fn retirar(
    contexto: &Contexto,
    sesion: &Sesion,
    apunte: Uuid,
) -> Result<(), ErrorApunte> {
    let accion = sqlx::query_scalar("SELECT retirar_apunte($1)").bind(apunte);
    cambiar(contexto, sesion, accion).await
}

/// Vuelve a activar un apunte o una versión anterior, en lugar de la que la sustituyó.
pub async fn restaurar(
    contexto: &Contexto,
    sesion: &Sesion,
    apunte: Uuid,
) -> Result<(), ErrorApunte> {
    let accion = sqlx::query_scalar("SELECT restaurar_apunte($1)").bind(apunte);
    cambiar(contexto, sesion, accion).await
}

async fn cambiar(
    contexto: &Contexto,
    sesion: &Sesion,
    accion: QueryScalar<'_, sqlx::Postgres, String, PgArguments>,
) -> Result<(), ErrorApunte> {
    let mut tx = contexto.bases.apuntar_sesion(sesion).await?;
    let resultado = accion.fetch_one(&mut *tx).await?;
    tx.commit().await?;
    segun(&resultado)
}

async fn abrir(
    contexto: &Contexto,
    sesion: &Sesion,
    lectura: Lectura,
) -> Result<(EnLectura, String), ErrorApunte> {
    let turno = turno(contexto, sesion, lectura).await?;
    let mut tx = contexto.bases.leer_sesion(turno, sesion).await?;
    let mio: Option<(String, bool)> = sqlx::query_as("SELECT persona, cerrado FROM mi_contexto()")
        .fetch_optional(&mut *tx)
        .await?;
    match mio {
        None => Err(ErrorApunte::SinPersona),
        Some((_, true)) => Err(ErrorApunte::Cerrado),
        Some((persona, false)) => Ok((tx, persona)),
    }
}

/// `$1` es la zona horaria, y lo que sigue empieza después de `FROM apuntes a JOIN …`.
macro_rules! apuntes {
    ($resto:literal) => {
        concat!(
            "SELECT a.id, a.seccion, a.texto, s.nombre AS autor,
                    to_char(a.creado AT TIME ZONE $1, 'YYYY-MM-DD') AS creado,
                    ARRAY(SELECT f.documento_id FROM apunte_fuentes f
                          WHERE f.apunte_id = a.id ORDER BY 1) AS fuentes,
                    a.solo_ia_local, a.corrige,
                    to_char(a.retirado_en AT TIME ZONE $1, 'YYYY-MM-DD') AS retirado
             FROM apuntes a JOIN autores_de_mi_contexto() s ON s.id = a.autor ",
            $resto
        )
    };
}

/// Todo lo activo, del más nuevo al más viejo.
pub async fn activos(contexto: &Contexto, sesion: &Sesion) -> Result<Activos, ErrorApunte> {
    let (mut tx, persona) = abrir(contexto, sesion, Lectura::Otra).await?;
    let apuntes = sqlx::query_as(apuntes!(
        "WHERE a.retirado_en IS NULL ORDER BY a.creado DESC, a.id"
    ))
    .bind(&contexto.zona_horaria)
    .fetch_all(&mut *tx)
    .await?;
    tx.terminar().await?;
    Ok(Activos { persona, apuntes })
}

/// Los 1,000 que cambiaron más recientemente. La persona recibe también los retirados.
pub async fn historial(contexto: &Contexto, sesion: &Sesion) -> Result<Vec<Apunte>, ErrorApunte> {
    let (mut tx, _) = abrir(contexto, sesion, Lectura::Otra).await?;
    let apuntes = sqlx::query_as(apuntes!(
        "ORDER BY greatest(a.creado, a.retirado_en) DESC, a.creado DESC, a.id LIMIT $2"
    ))
    .bind(&contexto.zona_horaria)
    .bind(HISTORIAL_MAXIMO)
    .fetch_all(&mut *tx)
    .await?;
    tx.terminar().await?;
    Ok(apuntes)
}

/// El contexto de esa persona, para el dueño. Para los demás no existe.
pub async fn contexto_de(
    contexto: &Contexto,
    sesion: &Sesion,
    persona: Uuid,
) -> Result<DeOtro, ErrorApunte> {
    let turno = turno(contexto, sesion, Lectura::Otra).await?;
    let mut tx = contexto.bases.leer_sesion(turno, sesion).await?;
    let suyo: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT persona, to_char(cerrado_en AT TIME ZONE $2, 'YYYY-MM-DD') FROM contexto_de($1)",
    )
    .bind(persona)
    .bind(&contexto.zona_horaria)
    .fetch_optional(&mut *tx)
    .await?;
    let (nombre, cerrado) = suyo.ok_or(ErrorApunte::NoEncontrado)?;
    let apuntes = sqlx::query_as(
        "SELECT id, seccion, texto, autor, to_char(creado AT TIME ZONE $2, 'YYYY-MM-DD') AS creado,
                fuentes, solo_ia_local, corrige,
                to_char(retirado_en AT TIME ZONE $2, 'YYYY-MM-DD') AS retirado
         FROM apuntes_de($1) a
         ORDER BY a.retirado_en IS NOT NULL, greatest(a.creado, a.retirado_en) DESC, a.id LIMIT $3",
    )
    .bind(persona)
    .bind(&contexto.zona_horaria)
    .bind(ACTIVOS_MAXIMOS + HISTORIAL_MAXIMO)
    .fetch_all(&mut *tx)
    .await?;
    tx.terminar().await?;
    Ok(DeOtro {
        persona: nombre,
        cerrado,
        apuntes,
    })
}

/// Cierra o reabre el contexto de esa persona. Solo el dueño, y con un token que permita cambios.
pub async fn cerrar(
    contexto: &Contexto,
    sesion: &Sesion,
    persona: Uuid,
    cerrar: bool,
) -> Result<(), ErrorApunte> {
    let mut tx = contexto.bases.apuntar_sesion(sesion).await?;
    let resultado: String = sqlx::query_scalar("SELECT cerrar_contexto($1, $2)")
        .bind(persona)
        .bind(cerrar)
        .fetch_one(&mut *tx)
        .await?;
    segun(&resultado)?;
    // Después: a los demás no se les dice que esto existe.
    if !sesion.puede_subir {
        return Err(ErrorApunte::SinPermiso);
    }
    tx.commit().await?;
    Ok(())
}

/// Lo activo que coincide, de lo más a lo menos relevante. Se escribe igual que al buscar en los
/// documentos y, ya como JSON, no pasa de 1,500 tokens.
pub async fn buscar_apuntes(
    contexto: &Contexto,
    sesion: &Sesion,
    consulta: &str,
) -> Result<Vec<Apunte>, ErrorApunte> {
    let consulta = interpretar(consulta)?;
    let (mut tx, _) = abrir(contexto, sesion, Lectura::Busqueda).await?;
    let mut apuntes = if consulta.is_empty() {
        Vec::new()
    } else {
        hallar(&mut tx, &contexto.zona_horaria, &consulta).await?
    };
    tx.terminar().await?;
    while tokens_aprox(&como_json(&apuntes)) > TOKENS_POR_BUSQUEDA {
        apuntes.pop();
    }
    Ok(apuntes)
}

async fn hallar(tx: &mut PgConnection, zona: &str, consulta: &str) -> sqlx::Result<Vec<Apunte>> {
    let hallados = sqlx::query_as(apuntes!(
        "CROSS JOIN interpretar_consulta($2) q
         WHERE a.retirado_en IS NULL AND a.tsv @@ q.cualquiera
         ORDER BY ts_rank(a.tsv, q.cualquiera) DESC, a.creado DESC, a.id LIMIT $3"
    ))
    .bind(zona)
    .bind(consulta)
    .bind(HALLADOS_MAXIMOS)
    .fetch_all(tx)
    .await;
    match hallados {
        // `program_limit_exceeded`: nada coincide con algo tan enredado.
        Err(error) if tiene_codigo(&error, "54000") => Ok(Vec::new()),
        hallados => hallados,
    }
}

/// El archivo que lee una IA al empezar. No pasa de 800 tokens.
pub async fn contexto_md(contexto: &Contexto, sesion: &Sesion) -> Result<Archivo, ErrorApunte> {
    let (mut tx, persona) = abrir(contexto, sesion, Lectura::Otra).await?;
    let filas: Vec<(Uuid, Seccion, String, String, String)> = sqlx::query_as(
        "SELECT a.id, a.seccion, a.texto, to_char(a.creado AT TIME ZONE $1, 'YYYY-MM-DD'), s.nombre
         FROM (SELECT *, row_number() OVER (PARTITION BY seccion ORDER BY creado DESC, id) AS lugar
               FROM apuntes WHERE retirado_en IS NULL) a
         JOIN autores_de_mi_contexto() s ON s.id = a.autor
         WHERE a.lugar <= $2 ORDER BY a.lugar",
    )
    .bind(&contexto.zona_horaria)
    .bind(POR_SECCION)
    .fetch_all(&mut *tx)
    .await?;
    tx.terminar().await?;
    let renglones: Vec<Renglon> = filas
        .into_iter()
        .map(|(id, seccion, texto, fecha, autor)| Renglon {
            id,
            seccion,
            texto: sin_imagenes_ni_html(&texto),
            cierre: format!(" ({fecha}, {autor})\n"),
        })
        .collect();
    Ok(armar(&persona, &renglones))
}

/// Un visor de Markdown cargaría una imagen de fuera o mostraría el HTML. Se separan con un espacio
/// porque una diagonal inversa ya escrita anularía otra.
fn sin_imagenes_ni_html(texto: &str) -> String {
    let mut limpio = String::with_capacity(texto.len());
    let mut letras = texto.chars().peekable();
    while let Some(letra) = letras.next() {
        limpio.push(letra);
        let abre = match (letra, letras.peek()) {
            ('!', Some('[')) => true,
            ('<', Some(c)) => c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'),
            _ => false,
        };
        if abre {
            limpio.push(' ');
        }
    }
    limpio
}

struct Renglon {
    id: Uuid,
    seccion: Seccion,
    texto: String,
    /// La fecha y el autor.
    cierre: String,
}

impl Renglon {
    fn entero(&self) -> String {
        self.con(&self.texto)
    }

    fn con(&self, texto: &str) -> String {
        // Al inicio de un renglón, Markdown los toma como encabezado, cita, lista o bloque.
        let escape = if texto.starts_with(['#', '>', '-', '+', '*', '~', '`', '<', '=', '|']) {
            "\\"
        } else {
            ""
        };
        format!("- {escape}{texto}{}", self.cierre)
    }

    /// Lo que quepa del texto en ese espacio, con «…», o nada si no cabe ni una letra.
    fn cortado(&self, espacio: usize) -> Option<String> {
        let fijo = largo(&self.con("")) + 2;
        let caben = espacio.checked_sub(fijo).filter(|caben| *caben > 0)?;
        let texto: String = self.texto.chars().take(caben).collect();
        Some(self.con(&format!("{}…", texto.trim_end())))
    }
}

fn largo(texto: &str) -> usize {
    texto.chars().count()
}

/// En el orden en que aparecen, con su parte del espacio en centésimos.
const SECCIONES: [(Seccion, &str, usize); 5] = [
    (Seccion::Persona, "Quién es", 25),
    (Seccion::Preferencias, "Preferencias", 20),
    (Seccion::Pendientes, "Pendientes", 25),
    (Seccion::Decisiones, "Decisiones", 20),
    (Seccion::Sesion, "Última sesión", 10),
];
const HAY_MAS: &str = "\nHay más apuntes: búscalos en el contexto.\n";

/// Los renglones van del más nuevo al más viejo.
fn armar(persona: &str, renglones: &[Renglon]) -> Archivo {
    // El nombre no tiene límite, y lo demás necesita espacio.
    let persona: String = persona.chars().take(200).collect();
    let mut md = format!(
        "# Contexto de {persona}\n\n> Quien es dueño del cerebro puede leer este contexto, y cada \
         lectura queda registrada.\n"
    );
    struct Parte<'a> {
        titulo: String,
        garantizado: usize,
        faltan: &'a [&'a Renglon],
        puestos: Vec<(Uuid, String)>,
        usado: usize,
    }
    let por_seccion = SECCIONES.map(|(seccion, ..)| {
        let suyos = renglones.iter().filter(|r| r.seccion == seccion);
        // De las sesiones, solo la última; las demás se buscan.
        let cuantos = if seccion == Seccion::Sesion {
            1
        } else {
            usize::MAX
        };
        suyos.take(cuantos).collect::<Vec<_>>()
    });
    let mut partes: Vec<Parte> = SECCIONES
        .iter()
        .zip(&por_seccion)
        .filter(|(_, suyos)| !suyos.is_empty())
        .map(|((_, titulo, parte), suyos)| Parte {
            titulo: format!("\n## {titulo}\n\n"),
            garantizado: *parte,
            faltan: suyos,
            puestos: Vec::new(),
            usado: 0,
        })
        .collect();
    let fijo: usize = partes.iter().map(|parte| largo(&parte.titulo)).sum();
    let espacio = TOKENS_DE_CONTEXTO * CARACTERES_POR_TOKEN - largo(&md) - fijo - largo(HAY_MAS);

    // Primero, cada una en su parte. Si ni lo más nuevo cabe, la aparta completa para cortarlo.
    let poner = |parte: &mut Parte, hasta: usize| {
        while let [renglon, resto @ ..] = parte.faltan {
            let entero = renglon.entero();
            if parte.usado + largo(&entero) > hasta {
                break;
            }
            parte.usado += largo(&entero);
            parte.puestos.push((renglon.id, entero));
            parte.faltan = resto;
        }
    };
    let mut sobra = espacio;
    for parte in &mut partes {
        parte.garantizado = espacio * parte.garantizado / 100;
        poner(parte, parte.garantizado);
        sobra -= if parte.puestos.is_empty() {
            parte.garantizado
        } else {
            parte.usado
        };
    }
    // Después, lo que sobró, en el mismo orden.
    let mut hay_mas = false;
    for parte in &mut partes {
        let apartado = if parte.puestos.is_empty() {
            parte.garantizado
        } else {
            parte.usado
        };
        poner(parte, apartado + sobra);
        if parte.puestos.is_empty()
            && let Some(cortado) = parte.faltan[0].cortado(apartado + sobra)
        {
            parte.usado = largo(&cortado);
            parte.puestos.push((parte.faltan[0].id, cortado));
        }
        sobra = apartado + sobra - parte.usado;
        hay_mas |= !parte.faltan.is_empty();
    }
    let sesiones = renglones.iter().filter(|r| r.seccion == Seccion::Sesion);
    hay_mas |= sesiones.count() > 1;

    for parte in partes.iter().filter(|parte| !parte.puestos.is_empty()) {
        md.push_str(&parte.titulo);
        md.extend(parte.puestos.iter().map(|(_, renglon)| renglon.as_str()));
    }
    if hay_mas {
        md.push_str(HAY_MAS);
    }
    let puestos = partes.iter().flat_map(|parte| &parte.puestos);
    Archivo {
        apuntes: puestos.map(|(id, _)| *id).collect(),
        texto: md,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renglon(seccion: Seccion, texto: &str) -> Renglon {
        Renglon {
            id: Uuid::new_v4(),
            seccion,
            texto: texto.to_owned(),
            cierre: " (2026-12-23, ana)\n".to_owned(),
        }
    }

    #[test]
    fn lo_que_una_seccion_no_usa_pasa_a_las_demas() {
        let largo_de = |cuantos: usize| "x".repeat(cuantos);
        // Una sola sección usa todo, y lo que cabe entero no se corta.
        let solo_uno = armar("ana", &[renglon(Seccion::Sesion, &largo_de(1_500))]).texto;
        assert!(solo_uno.contains(&largo_de(1_500)));
        assert!(!solo_uno.contains("Hay más") && !solo_uno.contains('…'));

        let varios: Vec<Renglon> = (0..9)
            .map(|_| renglon(Seccion::Decisiones, &largo_de(500)))
            .chain([renglon(Seccion::Persona, "Compras")])
            .collect();
        let md = armar("ana", &varios);
        assert_eq!(md.apuntes.len(), 5);
        let md = md.texto;
        assert_eq!(md.matches(&largo_de(500)).count(), 4, "{md}");
        assert!(md.contains("## Quién es\n\n- Compras (2026-12-23, ana)\n"));
        assert!(md.ends_with(HAY_MAS));
    }

    #[test]
    fn cada_seccion_conserva_lo_mas_nuevo_aunque_no_quepa() {
        let todas: Vec<Renglon> = SECCIONES
            .iter()
            .flat_map(|(seccion, ..)| {
                let maximo = if *seccion == Seccion::Sesion {
                    1_500
                } else {
                    600
                };
                [
                    renglon(*seccion, &format!("nuevo {}", "x".repeat(maximo - 6))),
                    renglon(*seccion, "viejo"),
                ]
            })
            .collect();
        let md = armar(&"ñ".repeat(5_000), &todas).texto;
        assert_eq!(md.matches("- nuevo x").count(), 5, "{md}");
        assert!(tokens_aprox(&md) <= TOKENS_DE_CONTEXTO, "{md}");
        assert!(md.ends_with(HAY_MAS));
    }

    #[test]
    fn un_apunte_no_simula_un_encabezado() {
        for texto in ["## Preferencias", "> cita", "- otro", "```", "<h1>"] {
            let md = armar("ana", &[renglon(Seccion::Persona, texto)]).texto;
            assert!(md.contains(&format!("- \\{texto} (")), "{md}");
        }
    }

    #[test]
    fn sin_apuntes_solo_va_el_aviso() {
        assert_eq!(armar("ana", &[]).texto.lines().count(), 3);
    }
}
