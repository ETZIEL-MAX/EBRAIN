//! Los permisos comparados con un modelo aparte.
//!
//! Aquí están escritas otra vez, en Rust y a partir del diseño, las reglas de quién ve qué y quién
//! puede hacer qué. Se arman empresas al azar y se compara lo que dice el modelo con lo que hace
//! el cerebro: cada sujeto contra cada documento, por cada ruta, tabla y acción. Los números al
//! azar salen de semillas fijas, así que una falla se repite.

mod comun;

use std::collections::{BTreeMap, BTreeSet};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cerebro::administracion::Administracion;
use cerebro::config::Usuario;
use cerebro::db::Bases;
use comun::{BasePrueba, Cliente, base_de_prueba, leer};
use futures_util::{StreamExt, stream};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

const AREAS: usize = 5;
const PERSONAS: usize = 6;
const IAS: usize = 5;
/// Menos de 20, para que quepan todos en los vecinos del nodo común.
const DOCUMENTOS: usize = 18;
/// Sujetos que preguntan al mismo tiempo, cada uno con su conexión.
const A_LA_VEZ: usize = 6;
/// Con tantas diferencias ya no hace falta seguir comparando.
const SUFICIENTES: usize = 20;

/// SplitMix64: basta para variar los casos y no agrega dependencias.
struct Azar(u64);

impl Azar {
    fn hasta(&mut self, tope: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % tope as u64) as usize
    }

    fn uno_de<T: Copy>(&mut self, opciones: &[T]) -> T {
        opciones[self.hasta(opciones.len())]
    }
}

struct Sujeto {
    id: Uuid,
    nombre: String,
    dueno: bool,
    persona: bool,
    externo: bool,
    /// Si es una IA a nombre de alguien, su lugar en la lista de sujetos.
    a_nombre_de: Option<usize>,
    /// Sus áreas, y si es responsable de cada una.
    areas: BTreeMap<Uuid, bool>,
}

struct Doc {
    id: Uuid,
    /// Palabra que solo está en este documento.
    clave: String,
    /// Palabra que solo está en su versión anterior.
    clave_vieja: String,
    fragmento: Uuid,
    fragmento_viejo: Uuid,
    nodo: Uuid,
    conexion: Uuid,
    subido_por: Uuid,
    estado: &'static str,
    areas: BTreeSet<Uuid>,
}

struct Mundo {
    /// Si cada área es «solo IA local».
    areas: BTreeMap<Uuid, bool>,
    sujetos: Vec<Sujeto>,
    docs: Vec<Doc>,
    comun: Uuid,
    conexion_comun: Uuid,
}

// ---- El modelo: las reglas del diseño, sin mirar cómo las aplica la base.

impl Mundo {
    /// El dueño ve todo. Los demás, lo publicado en alguna de sus áreas y lo propio por revisar.
    /// Una IA externa, nada que tenga un área «solo IA local». Una IA a nombre de alguien, solo por
    /// las áreas que esa persona también tiene; el dueño cuenta como si las tuviera todas.
    fn ve(&self, s: &Sujeto, d: &Doc) -> bool {
        if s.dueno {
            return true;
        }
        if s.externo && d.areas.iter().any(|area| self.areas[area]) {
            return false;
        }
        match d.estado {
            "listo" => d.areas.iter().any(|area| {
                let tambien = s.a_nombre_de.map(|i| &self.sujetos[i]);
                s.areas.contains_key(area)
                    && tambien.is_none_or(|p| p.dueno || p.areas.contains_key(area))
            }),
            "por_revisar" => d.subido_por == s.id,
            _ => false,
        }
    }

    /// Lo que aparece al buscar y en el grafo: solo lo publicado, también para el dueño.
    fn encuentra(&self, s: &Sujeto, d: &Doc) -> bool {
        d.estado == "listo" && self.ve(s, d)
    }

    /// Una IA nunca decide, aunque figure como responsable.
    fn responsable(s: &Sujeto, area: &Uuid) -> bool {
        s.persona && s.areas.get(area) == Some(&true)
    }

    fn revisar_areas(&self, nuevas: &[Uuid]) -> Result<BTreeSet<Uuid>, &'static str> {
        if nuevas.is_empty() {
            return Err("sin_areas");
        }
        if nuevas.iter().any(|area| !self.areas.contains_key(area)) {
            return Err("area_inexistente");
        }
        Ok(nuevas.iter().copied().collect())
    }

    /// Cómo queda el documento, o por qué no cambia.
    fn resultado(
        &self,
        s: &Sujeto,
        d: &Doc,
        accion: &Accion,
    ) -> Result<(&'static str, BTreeSet<Uuid>), &'static str> {
        if !self.ve(s, d) {
            return Err("no_encontrado");
        }
        let suyo = d.subido_por == s.id;
        let permitido = s.dueno
            || match accion {
                Accion::Confirmar(nuevas) => {
                    s.persona && suyo && nuevas.iter().all(|area| Self::responsable(s, area))
                }
                Accion::Papelera if d.estado == "por_revisar" => s.persona && suyo,
                Accion::Papelera => d.areas.iter().all(|area| Self::responsable(s, area)),
                Accion::CambiarAreas(_) | Accion::Restaurar => false,
            };
        if !permitido {
            return Err("sin_permiso");
        }
        let a_tiempo = match accion {
            Accion::Confirmar(_) => d.estado == "por_revisar",
            Accion::CambiarAreas(_) => d.estado == "listo",
            Accion::Papelera => d.estado != "papelera",
            Accion::Restaurar => d.estado == "papelera",
        };
        if !a_tiempo {
            return Err("estado_incorrecto");
        }
        Ok(match accion {
            Accion::Confirmar(nuevas) | Accion::CambiarAreas(nuevas) => {
                ("listo", self.revisar_areas(nuevas)?)
            }
            Accion::Papelera => ("papelera", d.areas.clone()),
            Accion::Restaurar if d.areas.is_empty() => ("por_revisar", BTreeSet::new()),
            Accion::Restaurar => ("listo", d.areas.clone()),
        })
    }

    /// El área en la que se publica al subir, o `None` si queda por revisar.
    fn destino(&self, s: &Sujeto, pedida: Option<Uuid>) -> Option<Uuid> {
        let suyas: Vec<Uuid> = s.areas.keys().copied().collect();
        let suyas: Vec<Uuid> = suyas
            .into_iter()
            .filter(|area| Self::responsable(s, area))
            .collect();
        match pedida {
            Some(area) if s.dueno => self.areas.contains_key(&area).then_some(area),
            Some(area) => suyas.contains(&area).then_some(area),
            None if suyas.len() == 1 => Some(suyas[0]),
            None => None,
        }
    }
}

#[derive(Debug)]
enum Accion {
    Confirmar(Vec<Uuid>),
    CambiarAreas(Vec<Uuid>),
    Papelera,
    Restaurar,
}

// ---- Empresas al azar.

/// Una base de prueba con conexiones para varios sujetos a la vez.
async fn base_amplia() -> BasePrueba {
    let mut b = base_de_prueba().await;
    b.config.conexiones_de_lectura = A_LA_VEZ as u32;
    b.config.conexiones_por_reserva = A_LA_VEZ as u32;
    b.bases = Bases::conectar(&b.config).await.unwrap();
    b.propietario = PgPoolOptions::new()
        .max_connections(A_LA_VEZ as u32)
        .after_connect(|conexion, _| {
            Box::pin(async move {
                sqlx::raw_sql("SET ROLE cerebro_propietario")
                    .execute(conexion)
                    .await?;
                Ok(())
            })
        })
        .connect_with(b.config.conexion(Usuario::Admin).unwrap())
        .await
        .unwrap();
    b
}

/// Áreas, sujetos y documentos, todavía sin repartir.
async fn mundo(b: &BasePrueba) -> Mundo {
    let mut sujetos: Vec<Sujeto> = Vec::new();
    for i in 0..=PERSONAS + IAS {
        let persona = i <= PERSONAS;
        let externo = !persona && i % 2 == 1;
        let tipo = if persona { "persona" } else { "ia" };
        let nombre = match (i, externo) {
            (0, _) => "dueno".to_owned(),
            (_, true) => format!("ia_externa{i}"),
            _ => format!("{tipo}{i}"),
        };
        let s = Sujeto {
            id: Uuid::new_v4(),
            nombre,
            dueno: i == 0,
            persona,
            externo,
            // Dos de una misma persona, una del dueño, una de otra persona y una de nadie.
            a_nombre_de: [Some(1), Some(1), Some(0), Some(2), None]
                .get(i.wrapping_sub(PERSONAS + 1))
                .copied()
                .flatten(),
            areas: BTreeMap::new(),
        };
        sqlx::query(
            "INSERT INTO sujetos (id, tipo, nombre, es_dueno, externo, a_nombre_de)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(s.id)
        .bind(tipo)
        .bind(&s.nombre)
        .bind(s.dueno)
        .bind(s.externo)
        .bind(s.a_nombre_de.map(|i| sujetos[i].id))
        .execute(&b.propietario)
        .await
        .unwrap();
        sujetos.push(s);
    }
    let areas: BTreeMap<Uuid, bool> = (0..AREAS).map(|_| (Uuid::new_v4(), false)).collect();
    for area in areas.keys() {
        sqlx::query("INSERT INTO areas (id, nombre) VALUES ($1, $1::text)")
            .bind(area)
            .execute(&b.propietario)
            .await
            .unwrap();
    }
    let [comun, conexion_comun] = [(); 2].map(|()| Uuid::new_v4());
    sqlx::query(
        "WITH n AS (INSERT INTO nodos (id, tipo) VALUES ($1, 'proyecto'))
         INSERT INTO conexiones (id, origen, destino, tipo) VALUES ($2, $1, $1, 'sigue')",
    )
    .bind(comun)
    .bind(conexion_comun)
    .execute(&b.propietario)
    .await
    .unwrap();
    let mut docs = Vec::new();
    for i in 0..DOCUMENTOS {
        docs.push(sembrar(b, i, sujetos[i % sujetos.len()].id, comun, conexion_comun).await);
    }
    Mundo {
        areas,
        sujetos,
        docs,
        comun,
        conexion_comun,
    }
}

/// Un documento con versión vigente y anterior. La vigente menciona un nodo propio y el común, y
/// prueba la conexión entre los dos y la del común consigo mismo.
async fn sembrar(b: &BasePrueba, i: usize, por: Uuid, comun: Uuid, conexion_comun: Uuid) -> Doc {
    let [
        id,
        version,
        anterior,
        fragmento,
        fragmento_viejo,
        nodo,
        conexion,
    ] = [(); 7].map(|()| Uuid::new_v4());
    let (clave, clave_vieja) = (format!("zq{i}v"), format!("zq{i}w"));
    sqlx::query(
        "WITH
         d AS (INSERT INTO documentos (id, titulo, clase, subido_por)
               VALUES ($1, $2, 'archivo', $3)),
         v AS (INSERT INTO versiones
                   (id, documento_id, numero, huella, tipo_mime, tamano, ruta_relativa,
                    lectura, vigente)
               VALUES ($4, $1, 2, convert_to($2, 'UTF8'), 'text/plain', 1, 'x', 'lista', true),
                      ($5, $1, 1, convert_to($8, 'UTF8'), 'text/plain', 1, 'y', 'lista', false)),
         f AS (INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
               VALUES ($6, $4, $1, 0, '{}', 'La empresa guarda ' || $2),
                      ($7, $5, $1, 0, '{}', 'La empresa guarda ' || $8)),
         n AS (INSERT INTO nodos (id, tipo) VALUES ($9, 'dato')),
         m AS (INSERT INTO menciones (nodo_id, fragmento_id, documento_id, nombre_visto)
               VALUES ($9, $6, $1, $2), ($10, $6, $1, 'común de ' || $2)),
         c AS (INSERT INTO conexiones (id, origen, destino, tipo) VALUES ($11, $9, $10, 'cita'))
         INSERT INTO pruebas (conexion_id, fragmento_id, documento_id, metodo)
         VALUES ($11, $6, $1, 'regla'), ($12, $6, $1, 'regla')",
    )
    .bind(id)
    .bind(&clave)
    .bind(por)
    .bind(version)
    .bind(anterior)
    .bind(fragmento)
    .bind(fragmento_viejo)
    .bind(&clave_vieja)
    .bind(nodo)
    .bind(comun)
    .bind(conexion)
    .bind(conexion_comun)
    .execute(&b.propietario)
    .await
    .unwrap();
    Doc {
        id,
        clave,
        clave_vieja,
        fragmento,
        fragmento_viejo,
        nodo,
        conexion,
        subido_por: por,
        estado: "por_revisar",
        areas: BTreeSet::new(),
    }
}

/// Reparte otra vez áreas, roles y estados, en la base y en el modelo.
async fn repartir(b: &BasePrueba, m: &mut Mundo, azar: &mut Azar) {
    let todas: Vec<Uuid> = m.areas.keys().copied().collect();
    let mut tx = b.propietario.begin().await.unwrap();
    sqlx::raw_sql("DELETE FROM sujeto_areas; DELETE FROM documento_areas")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (area, solo_local) in &mut m.areas {
        *solo_local = azar.hasta(3) == 0;
        sqlx::query("UPDATE areas SET solo_ia_local = $2 WHERE id = $1")
            .bind(area)
            .bind(*solo_local)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    for s in &mut m.sujetos {
        s.areas.clear();
        for _ in 0..azar.hasta(4) {
            s.areas.insert(azar.uno_de(&todas), azar.hasta(2) == 0);
        }
        for (area, responsable) in &s.areas {
            sqlx::query("INSERT INTO sujeto_areas (sujeto_id, area_id, rol) VALUES ($1, $2, $3)")
                .bind(s.id)
                .bind(area)
                .bind(if *responsable {
                    "responsable"
                } else {
                    "lector"
                })
                .execute(&mut *tx)
                .await
                .unwrap();
        }
    }
    for d in &mut m.docs {
        d.estado = azar.uno_de(&["listo", "listo", "listo", "por_revisar", "papelera"]);
        let cuantas = match d.estado {
            "listo" => 1 + azar.hasta(2),
            "papelera" => azar.hasta(3),
            _ => 0,
        };
        d.areas = (0..cuantas).map(|_| azar.uno_de(&todas)).collect();
        sqlx::query(
            "WITH a AS (INSERT INTO documento_areas (documento_id, area_id) SELECT $1, unnest($3))
             UPDATE documentos SET estado = $2 WHERE id = $1",
        )
        .bind(d.id)
        .bind(d.estado)
        .bind(d.areas.iter().copied().collect::<Vec<_>>())
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

// ---- Comparaciones. Cada una devuelve lo que no coincide.

/// Lo que cada sujeto ve al leer directo cada tabla, con los dos usuarios de base que leen.
async fn comparar_tablas(b: &BasePrueba, m: &Mundo) -> Vec<String> {
    stream::iter(&m.sujetos)
        .map(|s| comparar_tablas_de(b, m, s))
        .buffer_unordered(A_LA_VEZ)
        .concat()
        .await
}

async fn comparar_tablas_de(b: &BasePrueba, m: &Mundo, s: &Sujeto) -> Vec<String> {
    let mut diferencias = Vec::new();
    let visibles: Vec<&Doc> = m.docs.iter().filter(|d| m.ve(s, d)).collect();
    let docs: BTreeSet<Uuid> = visibles.iter().map(|d| d.id).collect();
    let mut nodos: BTreeSet<Uuid> = visibles.iter().map(|d| d.nodo).collect();
    let mut conexiones: BTreeSet<Uuid> = visibles.iter().map(|d| d.conexion).collect();
    if !visibles.is_empty() {
        nodos.insert(m.comun);
        conexiones.insert(m.conexion_comun);
    }
    for (usuario, mut tx) in [
        ("lector", b.bases.leer_como(s.id).await.unwrap()),
        ("app", b.bases.escribir_como(s.id).await.unwrap()),
    ] {
        for (columna, tabla, esperado) in [
            ("id", "documentos", &docs),
            ("documento_id", "versiones", &docs),
            ("documento_id", "fragmentos", &docs),
            ("documento_id", "menciones", &docs),
            ("documento_id", "pruebas", &docs),
            ("id", "nodos", &nodos),
            ("id", "conexiones", &conexiones),
        ] {
            let consulta = format!("SELECT DISTINCT {columna} FROM {tabla}");
            let visto: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(consulta))
                .fetch_all(&mut *tx)
                .await
                .unwrap();
            let visto: BTreeSet<Uuid> = visto.into_iter().collect();
            if visto != *esperado {
                let (de_mas, faltan) = (visto.difference(esperado), esperado.difference(&visto));
                diferencias.push(format!(
                    "{} como {usuario} en {tabla}: {} de más, faltan {}",
                    s.nombre,
                    de_mas.count(),
                    faltan.count()
                ));
            }
        }
    }
    diferencias
}

/// Lo que responde cada ruta de lectura. Además de acertar cuándo responde, ninguna respuesta
/// puede traer un identificador o una palabra de algo que no se ve.
async fn comparar_rutas(m: &Mundo, clientes: &[Cliente]) -> Vec<String> {
    stream::iter(m.sujetos.iter().zip(clientes))
        .map(|(s, cliente)| rutas_de(m, s, cliente))
        .buffer_unordered(A_LA_VEZ)
        .concat()
        .await
}

async fn rutas_de(m: &Mundo, s: &Sujeto, cliente: &Cliente) -> Vec<String> {
    let mut diferencias = Vec::new();
    // Lo ajeno debe contestar igual que esto.
    let nadie = Uuid::new_v4();
    let (_, inexistente) = cliente.get(&format!("/api/fragmentos/{nadie}")).await;
    for ruta in [
        format!("/api/nodos/{nadie}"),
        format!("/api/nodos/{nadie}/vecinos"),
    ] {
        let esperado = (StatusCode::NOT_FOUND, inexistente.clone());
        assert_eq!(cliente.get(&ruta).await, esperado, "{ruta}");
    }
    let (_, sin_hallar) = cliente.get("/api/buscar?q=zqnadie").await;
    let mut respuestas = Vec::new();
    for d in &m.docs {
        let encuentra = m.encuentra(s, d);
        let abre = m.ve(s, d) && d.estado != "papelera";
        for (ruta, esperado) in [
            (format!("/api/fragmentos/{}", d.fragmento), abre),
            (format!("/api/fragmentos/{}", d.fragmento_viejo), false),
            (format!("/api/nodos/{}", d.nodo), encuentra),
            (format!("/api/nodos/{}/vecinos", d.nodo), encuentra),
            // Con el identificador de otra cosa tampoco se llega a nada.
            (format!("/api/fragmentos/{}", d.id), false),
            (format!("/api/nodos/{}", d.fragmento), false),
        ] {
            let (codigo, cuerpo) = cliente.get(&ruta).await;
            let bien = if esperado {
                codigo == StatusCode::OK
            } else {
                codigo == StatusCode::NOT_FOUND && cuerpo == inexistente
            };
            if !bien {
                diferencias.push(format!(
                    "{} en {ruta} ({}): {codigo}, y se esperaba que {}",
                    s.nombre,
                    d.estado,
                    if esperado { "sí" } else { "no" }
                ));
            }
            respuestas.push((ruta, cuerpo));
        }
        for (palabra, esperado) in [(&d.clave, encuentra), (&d.clave_vieja, false)] {
            let ruta = format!("/api/buscar?q={palabra}");
            let (codigo, cuerpo) = cliente.get(&ruta).await;
            let hallado = cuerpo.contains(&d.id.to_string());
            if codigo != StatusCode::OK || hallado != esperado {
                diferencias.push(format!(
                    "{} en {ruta} ({}): {codigo}, hallado {hallado}, se esperaba {esperado}",
                    s.nombre, d.estado
                ));
            }
            // Buscar algo ajeno responde igual que buscar algo que nadie tiene.
            if !esperado && cuerpo != sin_hallar {
                diferencias.push(format!(
                    "{} en {ruta}: distinto de lo inexistente",
                    s.nombre
                ));
            }
            respuestas.push((ruta, cuerpo));
        }
    }
    // Lo que comparten todos los documentos.
    for ruta in [
        format!("/api/nodos/{}", m.comun),
        format!("/api/nodos/{}/vecinos", m.comun),
        "/api/buscar?q=empresa".to_owned(),
        "/api/buscar?q=empresa+-zqnadie".to_owned(),
    ] {
        let (codigo, cuerpo) = cliente.get(&ruta).await;
        let algo = m.docs.iter().any(|d| m.encuentra(s, d));
        if (codigo == StatusCode::OK) != (algo || ruta.contains("buscar")) {
            diferencias.push(format!("{} en {ruta}: {codigo}", s.nombre));
        }
        if ruta.ends_with("vecinos") {
            for d in &m.docs {
                if cuerpo.contains(&d.nodo.to_string()) != m.encuentra(s, d) {
                    diferencias.push(format!("{}: vecino {} equivocado", s.nombre, d.clave));
                }
            }
        }
        respuestas.push((ruta, cuerpo));
    }
    for d in m.docs.iter().filter(|d| !m.ve(s, d)) {
        let secretos = [d.id, d.fragmento, d.fragmento_viejo, d.nodo, d.conexion]
            .map(|id| id.to_string())
            .into_iter()
            .chain([d.clave.clone(), d.clave_vieja.clone()]);
        for secreto in secretos {
            for (ruta, cuerpo) in &respuestas {
                if cuerpo.contains(&secreto) {
                    diferencias.push(format!("{} recibió {secreto} en {ruta}", s.nombre));
                }
            }
        }
    }
    diferencias
}

type Estados = BTreeMap<Uuid, (String, BTreeSet<Uuid>)>;

async fn estados(conexion: &mut PgConnection) -> Estados {
    let filas: Vec<(Uuid, String, Vec<Uuid>)> = sqlx::query_as(
        "SELECT id, estado,
                ARRAY(SELECT area_id FROM documento_areas a WHERE a.documento_id = d.id)
         FROM documentos d",
    )
    .fetch_all(conexion)
    .await
    .unwrap();
    filas
        .into_iter()
        .map(|(id, estado, areas)| (id, (estado, areas.into_iter().collect())))
        .collect()
}

/// Qué contesta cada acción y cómo deja todos los documentos, no solo el que se pidió. Cada una
/// se deshace antes de la siguiente.
async fn comparar_acciones(b: &BasePrueba, m: &Mundo, azar: &mut Azar) -> Vec<String> {
    let antes = estados(&mut b.propietario.acquire().await.unwrap()).await;
    let semillas: Vec<Azar> = m
        .sujetos
        .iter()
        .map(|_| Azar(azar.hasta(usize::MAX) as u64))
        .collect();
    stream::iter(m.sujetos.iter().zip(semillas))
        .map(|(s, azar)| comparar_acciones_de(b, m, s, &antes, azar))
        .buffer_unordered(A_LA_VEZ)
        .concat()
        .await
}

async fn comparar_acciones_de(
    b: &BasePrueba,
    m: &Mundo,
    s: &Sujeto,
    antes: &Estados,
    mut azar: Azar,
) -> Vec<String> {
    let mut diferencias = Vec::new();
    let mut elegibles: Vec<Uuid> = m.areas.keys().copied().collect();
    let todas = elegibles.clone();
    // Una que no existe.
    elegibles.push(Uuid::new_v4());
    let suyas: Vec<Uuid> = s.areas.keys().copied().collect();
    for d in &m.docs {
        if diferencias.len() >= SUFICIENTES {
            return diferencias;
        }
        let al_azar: Vec<Uuid> = (0..azar.hasta(3))
            .map(|_| azar.uno_de(&elegibles))
            .collect();
        let propia = vec![azar.uno_de(if suyas.is_empty() { &todas } else { &suyas })];
        for accion in [
            Accion::Confirmar(propia.clone()),
            Accion::Confirmar(al_azar.clone()),
            Accion::Confirmar(suyas.clone()),
            Accion::CambiarAreas(propia),
            Accion::CambiarAreas(al_azar),
            Accion::Papelera,
            Accion::Restaurar,
        ] {
            let mut tx = b.propietario.begin().await.unwrap();
            sqlx::query(
                "SELECT set_config('cerebro.sujeto', $1, true),
                        set_config('role', 'cerebro_app', true)",
            )
            .bind(s.id.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
            let pedido = match &accion {
                Accion::Confirmar(nuevas) => {
                    sqlx::query_scalar("SELECT confirmar_documento($1, $2)")
                        .bind(d.id)
                        .bind(nuevas)
                }
                Accion::CambiarAreas(nuevas) => {
                    sqlx::query_scalar("SELECT cambiar_areas_documento($1, $2)")
                        .bind(d.id)
                        .bind(nuevas)
                }
                Accion::Papelera => sqlx::query_scalar("SELECT a_papelera($1)").bind(d.id),
                Accion::Restaurar => {
                    sqlx::query_scalar("SELECT restaurar_documento($1)").bind(d.id)
                }
            };
            let contesta: String = pedido.fetch_one(&mut *tx).await.unwrap();
            sqlx::raw_sql("SET LOCAL ROLE cerebro_propietario")
                .execute(&mut *tx)
                .await
                .unwrap();
            let despues = estados(&mut tx).await;
            tx.rollback().await.unwrap();

            let mut esperado = antes.clone();
            let motivo = match m.resultado(s, d, &accion) {
                Ok((estado, areas)) => {
                    esperado.insert(d.id, (estado.to_owned(), areas));
                    "hecho"
                }
                Err(motivo) => motivo,
            };
            if contesta != motivo || despues != esperado {
                diferencias.push(format!(
                    "{} con {accion:?} en {} ({}): {contesta}, se esperaba {motivo}{}",
                    s.nombre,
                    d.clave,
                    d.estado,
                    if despues == esperado {
                        ""
                    } else {
                        "; los documentos no quedaron como debían"
                    }
                ));
            }
        }
    }
    diferencias
}

/// «Ya lo tenías» solo puede señalar algo que esa persona ve.
async fn comparar_repetidos(b: &BasePrueba, m: &Mundo) -> Vec<String> {
    stream::iter(&m.sujetos)
        .map(|s| comparar_repetidos_de(b, m, s))
        .buffer_unordered(A_LA_VEZ)
        .concat()
        .await
}

async fn comparar_repetidos_de(b: &BasePrueba, m: &Mundo, s: &Sujeto) -> Vec<String> {
    let mut diferencias = Vec::new();
    let pedidas: Vec<Option<Uuid>> = m.areas.keys().copied().map(Some).chain([None]).collect();
    let mut tx = b.bases.escribir_como(s.id).await.unwrap();
    for d in &m.docs {
        for pedida in &pedidas {
            let hallado: Option<Uuid> =
                sqlx::query_scalar("SELECT documento FROM documento_repetido($1, $2)")
                    .bind(d.clave.as_bytes())
                    .bind(pedida)
                    .fetch_optional(&mut *tx)
                    .await
                    .unwrap();
            if hallado.is_some() && !(hallado == Some(d.id) && m.ve(s, d)) {
                diferencias.push(format!("{} supo que existe {}", s.nombre, d.clave));
            }
        }
    }
    diferencias
}

async fn clientes_de(b: &BasePrueba, m: &Mundo, puede_subir: bool) -> Vec<Cliente> {
    let admin = Administracion::conectar(&b.config).await.unwrap();
    let mut clientes = Vec::new();
    for s in &m.sujetos {
        clientes.push(Cliente {
            contexto: b.contexto(),
            token: admin.crear_token(s.id, 1, puede_subir).await.unwrap().texto,
        });
    }
    clientes
}

fn sin_diferencias(vuelta: usize, diferencias: &[String]) {
    assert!(
        diferencias.is_empty(),
        "vuelta {vuelta}, {} diferencias:\n{}",
        diferencias.len(),
        diferencias.join("\n")
    );
}

// ---- Pruebas.

/// Los mismos tokens en todas las vueltas: lo que cambia se aplica desde la siguiente petición.
async fn las_rutas_coinciden(semilla: u64) {
    let b = base_amplia().await;
    let mut m = mundo(&b).await;
    let clientes = clientes_de(&b, &m, false).await;
    let mut azar = Azar(semilla);
    for vuelta in 0..2 {
        repartir(&b, &mut m, &mut azar).await;
        sin_diferencias(vuelta, &comparar_rutas(&m, &clientes).await);
    }
}

#[tokio::test]
async fn las_rutas_muestran_lo_que_dice_el_modelo() {
    las_rutas_coinciden(1).await;
}

#[tokio::test]
async fn las_rutas_muestran_lo_que_dice_el_modelo_en_otra_empresa() {
    las_rutas_coinciden(2).await;
}

#[tokio::test]
async fn las_tablas_muestran_lo_que_dice_el_modelo() {
    let b = base_amplia().await;
    let mut m = mundo(&b).await;
    let mut azar = Azar(3);
    for vuelta in 0..4 {
        repartir(&b, &mut m, &mut azar).await;
        sin_diferencias(vuelta, &comparar_tablas(&b, &m).await);
        sin_diferencias(vuelta, &comparar_repetidos(&b, &m).await);
    }
}

#[tokio::test]
async fn las_acciones_hacen_lo_que_dice_el_modelo() {
    let b = base_amplia().await;
    let mut m = mundo(&b).await;
    let mut azar = Azar(4);
    for vuelta in 0..2 {
        repartir(&b, &mut m, &mut azar).await;
        let diferencias = comparar_acciones(&b, &m, &mut azar).await;
        sin_diferencias(vuelta, &diferencias);
    }
}

#[tokio::test]
async fn subir_publica_solo_donde_dice_el_modelo() {
    let b = base_amplia().await;
    let mut m = mundo(&b).await;
    let clientes = clientes_de(&b, &m, true).await;
    let mut azar = Azar(5);
    let mut numero = 0;
    for vuelta in 0..2 {
        repartir(&b, &mut m, &mut azar).await;
        let mut pedidas: Vec<Option<Uuid>> = m.areas.keys().copied().map(Some).collect();
        pedidas.extend([None, Some(Uuid::new_v4())]);
        let mut diferencias = Vec::new();
        for (s, cliente) in m.sujetos.iter().zip(&clientes) {
            for pedida in &pedidas {
                numero += 1;
                let area = pedida.map_or(String::new(), |area| format!("&area={area}"));
                let ruta = format!("/api/documentos?titulo=nota{area}");
                let cuerpo = Body::from(format!("nota número {numero}"));
                let respuesta = cliente.enviar(Request::post(&ruta), cuerpo).await;
                let (codigo, cuerpo) = leer(respuesta).await;
                assert_eq!(codigo, StatusCode::CREATED, "{cuerpo}");
                let subida: serde_json::Value = serde_json::from_str(&cuerpo).unwrap();
                let id: Uuid = subida["documento"].as_str().unwrap().parse().unwrap();

                let quedo = estados(&mut b.propietario.acquire().await.unwrap())
                    .await
                    .remove(&id)
                    .unwrap();
                let esperado = match m.destino(s, *pedida) {
                    Some(area) => ("listo".to_owned(), BTreeSet::from([area])),
                    None => ("por_revisar".to_owned(), BTreeSet::new()),
                };
                if quedo != esperado || subida["estado"] != *esperado.0 {
                    diferencias.push(format!(
                        "{} en {pedida:?}: {quedo:?}, se esperaba {esperado:?}",
                        s.nombre
                    ));
                }
            }
        }
        sin_diferencias(vuelta, &diferencias);
    }
}

enum Rota {
    Tablas,
    Rutas,
    Acciones,
}

/// Se rompe una regla a la vez y la comparación debe notarlo. Sin esto, las pruebas de arriba
/// podrían pasar por no comparar nada.
#[tokio::test]
async fn el_modelo_nota_cada_regla_rota() {
    let b = base_amplia().await;
    let mut m = mundo(&b).await;
    let clientes = clientes_de(&b, &m, false).await;
    let mut azar = Azar(6);
    repartir(&b, &mut m, &mut azar).await;

    for (funcion, regla, rota, donde) in [
        ("docs_visibles", "a.solo_ia_local", "false", Rota::Tablas),
        ("docs_visibles", "d.estado = 'listo'", "true", Rota::Tablas),
        (
            "docs_visibles",
            "subido_por = sujeto_actual() AND",
            "",
            Rota::Tablas,
        ),
        (
            "mis_areas",
            "sa.sujeto_id = sujeto_actual()",
            "true",
            Rota::Tablas,
        ),
        (
            "mis_areas",
            "suya.area_id = sa.area_id",
            "true",
            Rota::Tablas,
        ),
        ("mis_areas", "persona.es_dueno", "false", Rota::Tablas),
        (
            "fragmento_para_abrir",
            "AND d.estado <> 'papelera'",
            "",
            Rota::Rutas,
        ),
        (
            "confirmar_documento",
            "WHERE NOT soy_responsable(area)",
            "WHERE false",
            Rota::Acciones,
        ),
        (
            "cambiar_areas_documento",
            "IF NOT soy_dueno()",
            "IF false",
            Rota::Acciones,
        ),
        (
            "a_papelera",
            "AND NOT soy_responsable(area_id)",
            "AND false",
            Rota::Acciones,
        ),
        (
            "restaurar_documento",
            "THEN 'listo' ELSE 'por_revisar'",
            "THEN 'por_revisar' ELSE 'por_revisar'",
            Rota::Acciones,
        ),
        // Quitarlo solo de `soy_responsable` no cambia nada: las acciones lo piden otra vez.
        ("soy_persona", "AND tipo = 'persona'", "", Rota::Acciones),
        (
            "soy_responsable",
            "AND rol = 'responsable'",
            "",
            Rota::Acciones,
        ),
    ] {
        let original: String = sqlx::query_scalar("SELECT pg_get_functiondef($1::regproc::oid)")
            .bind(funcion)
            .fetch_one(&b.propietario)
            .await
            .unwrap();
        assert!(original.contains(regla), "{funcion} ya no dice «{regla}»");
        cambiar(&b, &original.replace(regla, rota)).await;
        // No todo reparto tiene un caso que muestre cada regla.
        let mut notadas = Vec::new();
        for _ in 0..6 {
            notadas = match donde {
                Rota::Tablas => comparar_tablas(&b, &m).await,
                Rota::Rutas => comparar_rutas(&m, &clientes).await,
                Rota::Acciones => comparar_acciones(&b, &m, &mut azar).await,
            };
            if !notadas.is_empty() {
                break;
            }
            repartir(&b, &mut m, &mut azar).await;
        }
        cambiar(&b, &original).await;
        assert!(
            !notadas.is_empty(),
            "{funcion} sin «{regla}» pasó inadvertida"
        );
    }

    // Con todo de vuelta en su lugar, nada difiere.
    sin_diferencias(0, &comparar_tablas(&b, &m).await);
    sin_diferencias(0, &comparar_acciones(&b, &m, &mut azar).await);
}

#[tokio::test]
async fn el_modelo_nota_cada_tabla_sin_proteger() {
    let b = base_amplia().await;
    let mut m = mundo(&b).await;
    repartir(&b, &mut m, &mut Azar(7)).await;
    for tabla in [
        "documentos",
        "versiones",
        "fragmentos",
        "menciones",
        "pruebas",
        "nodos",
        "conexiones",
    ] {
        cambiar(
            &b,
            &format!("ALTER TABLE {tabla} DISABLE ROW LEVEL SECURITY"),
        )
        .await;
        let notadas = comparar_tablas(&b, &m).await;
        cambiar(
            &b,
            &format!("ALTER TABLE {tabla} ENABLE ROW LEVEL SECURITY"),
        )
        .await;
        assert!(!notadas.is_empty(), "{tabla} sin RLS pasó inadvertida");
    }

    sin_diferencias(0, &comparar_tablas(&b, &m).await);
}

async fn cambiar(b: &BasePrueba, orden: &str) {
    sqlx::raw_sql(AssertSqlSafe(orden.to_owned()))
        .execute(&b.propietario)
        .await
        .unwrap();
}
