//! Quién, qué y cómo se relaciona, sin que nadie deduzca lo que no puede ver.

mod comun;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use axum::http::{Request, StatusCode, header};
use cerebro::administracion::Administracion;
use cerebro::busqueda::{buscar, tokens_aprox};
use cerebro::contexto::Contexto;
use cerebro::db::Bases;
use cerebro::documentos::{
    ErrorSubida, Subida, a_papelera, cambiar_areas, confirmar, restaurar, subir_texto,
};
use cerebro::grafo::{ErrorGrafo, FichaNodo, Sentido, Vecinos, vecinos, ver_ficha};
use cerebro::sesion::ErrorSesion;
use cerebro::turnos::Lectura;
use comun::{
    BasePrueba, Cliente, Empresa, abrir_conexiones, base_de_prueba, clientes, contar_trabajo,
    dar_tokens, fragmento_de, ia, leer, persona, sesion,
};
use futures_util::future::join_all;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

const TOKENS_FICHA: usize = 800;
const TOKENS_VECINOS: usize = 1500;

async fn empresa(b: &BasePrueba) -> Empresa {
    let empresa = comun::empresa(b).await;
    dar_tokens(b).await;
    empresa
}

async fn subir(c: &Contexto, sujeto: Uuid, area: Option<Uuid>, texto: &str) -> Subida {
    subir_texto(c, &sesion(sujeto), "Nota", texto.as_bytes(), area)
        .await
        .unwrap()
}

/// Ana la publica en ventas y Beto, en compras.
async fn nota(c: &Contexto, sujeto: Uuid, texto: &str) -> Uuid {
    subir(c, sujeto, None, texto).await.documento
}

/// La publica el dueño en esa área.
async fn nota_en(c: &Contexto, e: &Empresa, area: Uuid, texto: &str) -> Uuid {
    subir(c, e.dueno, Some(area), texto).await.documento
}

/// El nodo que tiene ese identificador. Solo el propietario puede preguntarlo.
async fn nodo(b: &BasePrueba, valor: &str) -> Uuid {
    sqlx::query_scalar("SELECT nodo_id FROM nodo_identificadores WHERE valor = $1")
        .bind(valor)
        .fetch_one(&b.propietario)
        .await
        .unwrap_or_else(|error| panic!("{valor}: {error}"))
}

async fn cuantos(b: &BasePrueba, tabla: &str) -> i64 {
    sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {tabla}")))
        .fetch_one(&b.propietario)
        .await
        .unwrap()
}

async fn ficha(c: &Contexto, sujeto: Uuid, nodo: Uuid) -> Option<FichaNodo> {
    ver_ficha(c, &sesion(sujeto), nodo).await.unwrap()
}

/// De un nodo que sí ve.
async fn conocidos(c: &Contexto, sujeto: Uuid, nodo: Uuid, tipo: Option<&str>) -> Vecinos {
    let vecinos = vecinos(c, &sesion(sujeto), nodo, tipo).await.unwrap();
    vecinos.expect("no ve ese nodo")
}

/// «relación nombre» de cada vecino.
async fn relaciones(c: &Contexto, sujeto: Uuid, nodo: Uuid) -> Vec<String> {
    let vecinos = conocidos(c, sujeto, nodo, None).await.vecinos.into_iter();
    vecinos
        .map(|v| format!("{} {}", v.conexion, v.nombre))
        .collect()
}

/// Todo lo que alguien puede leer del grafo sobre esos nodos, tal como se envía.
async fn todo_lo_que_ve(c: &Contexto, sujeto: Uuid, nodos: &[Uuid], palabra: &str) -> String {
    let mut visto = Vec::new();
    for id in nodos {
        let ficha = ficha(c, sujeto, *id).await;
        let vecinos = vecinos(c, &sesion(sujeto), *id, None).await.unwrap();
        visto.push(json!([ficha, vecinos]));
    }
    let encontrado = buscar(c, &sesion(sujeto), palabra).await.unwrap();
    visto.push(json!(encontrado));
    serde_json::to_string_pretty(&visto).unwrap()
}

// Quién ve qué

#[tokio::test]
async fn un_sueldo_solo_lo_ve_quien_puede() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.ana_ventas, "[[empleado:Juan]] atiende el norte").await;
    nota_en(&c, &e, e.nominas, "[[empleado:Juan|gana|dato:30000]]").await;
    let [juan, sueldo] = [
        nodo(&b, "empleado:juan").await,
        nodo(&b, "dato:30000").await,
    ];

    assert!(ficha(&c, e.ana_ventas, juan).await.is_some());
    assert_eq!(relaciones(&c, e.ana_ventas, juan).await, [""; 0]);
    assert!(ficha(&c, e.ana_ventas, sueldo).await.is_none());
    let del_sueldo = vecinos(&c, &sesion(e.ana_ventas), sueldo, None).await;
    assert!(del_sueldo.unwrap().is_none());
    assert_eq!(relaciones(&c, e.dueno, juan).await, ["gana 30000"]);
    assert_eq!(relaciones(&c, e.dueno, sueldo).await, ["gana Juan"]);
}

#[tokio::test]
async fn mismo_rfc_es_un_solo_nodo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let antes = cuantos(&b, "nodos").await;
    nota(&c, e.ana_ventas, "RFC ABC010101AB1").await;
    nota(&c, e.beto_compras, "rfc abc-010101-ab1, Ventas@X.mx").await;
    nota(&c, e.ana_ventas, "ventas@x.mx").await;

    assert_eq!(cuantos(&b, "nodos").await, antes + 2);
    let rfc = ficha(&c, e.dueno, nodo(&b, "ABC010101AB1").await)
        .await
        .unwrap();
    assert_eq!(
        (rfc.nombre.as_str(), rfc.tipo.as_str()),
        ("ABC010101AB1", "entidad")
    );
    assert_eq!(rfc.menciones.len(), 2);
    let correo = ficha(&c, e.dueno, nodo(&b, "ventas@x.mx").await)
        .await
        .unwrap();
    assert_eq!(correo.tipo, "entidad");
}

#[tokio::test]
async fn cliente_y_proveedor_con_mismo_rfc_son_un_nodo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.ana_ventas, "Cliente: [[cliente:Acme]] ABC010101AB1").await;
    nota(
        &c,
        e.beto_compras,
        "Proveedor: [[proveedor:ACMÉ]] ABC010101AB1",
    )
    .await;

    for valor in ["ABC010101AB1", "entidad:acme"] {
        let ficha = ficha(&c, e.dueno, nodo(&b, valor).await).await.unwrap();
        assert_eq!((ficha.tipo.as_str(), ficha.menciones.len()), ("entidad", 2));
    }
}

#[tokio::test]
async fn nombre_no_viene_de_otra_area() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(
        &c,
        e.ana_ventas,
        "[[empleado:Juan Pérez|atiende|cliente:Norte]]",
    )
    .await;
    nota_en(
        &c,
        &e,
        e.nominas,
        "[[empleado:JUAN PEREZ|gana|dato:1]] [[cliente:NORTE]]",
    )
    .await;
    let [juan, norte] = [
        nodo(&b, "empleado:juan perez").await,
        nodo(&b, "entidad:norte").await,
    ];

    let de_ana = ficha(&c, e.ana_ventas, juan).await.unwrap();
    assert_eq!(de_ana.nombre, "Juan Pérez");
    assert_eq!(de_ana.otros_nombres, [""; 0]);
    assert_eq!(relaciones(&c, e.ana_ventas, juan).await, ["atiende Norte"]);
    // Al dueño le toca la más reciente, y ve la otra.
    let del_dueno = ficha(&c, e.dueno, juan).await.unwrap();
    assert_eq!(del_dueno.nombre, "JUAN PEREZ");
    assert_eq!(del_dueno.otros_nombres, ["Juan Pérez"]);
    assert_eq!(relaciones(&c, e.dueno, norte).await, ["atiende JUAN PEREZ"]);
}

#[tokio::test]
async fn solo_muestra_pruebas_visibles() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let enlace = "[[proveedor:Aceros|vende|producto:Tubo]]";
    let de_ventas = nota(&c, e.ana_ventas, &format!("a {enlace}")).await;
    let de_compras = nota(&c, e.beto_compras, &format!("b {enlace}")).await;
    let aceros = nodo(&b, "entidad:aceros").await;
    let [ventas, compras] = [
        fragmento_de(&b, de_ventas, 1).await,
        fragmento_de(&b, de_compras, 1).await,
    ];

    for (sujeto, esperadas) in [
        (e.ana_ventas, vec![ventas]),
        (e.ia_ventas, vec![ventas]),
        (e.beto_compras, vec![compras]),
        // La más reciente primero.
        (e.dueno, vec![compras, ventas]),
    ] {
        let vecinos = conocidos(&c, sujeto, aceros, None).await.vecinos;
        assert_eq!(vecinos.len(), 1);
        assert_eq!(vecinos[0].pruebas, esperadas);
        let menciones = ficha(&c, sujeto, aceros).await.unwrap().menciones;
        let menciones: Vec<Uuid> = menciones.into_iter().map(|m| m.fragmento).collect();
        assert_eq!(menciones, esperadas);
    }
}

/// Lo oculto a una IA externa por ser de «solo IA local» también se oculta en el grafo.
#[tokio::test]
async fn una_ia_externa_no_ve_nodos_de_areas_de_solo_ia_local() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let local = ia(&b, "ia_local", false, &[e.ventas]).await;
    dar_tokens(&b).await;
    let plan = nota(&c, e.ana_ventas, "[[empleado:Juan|gana|dato:5]]").await;
    let juan = nodo(&b, "empleado:juan").await;
    assert!(ficha(&c, e.ia_ventas, juan).await.is_some());

    cambiar_areas(&c, &sesion(e.dueno), plan, &[e.ventas, e.nominas])
        .await
        .unwrap();

    assert!(ficha(&c, e.ia_ventas, juan).await.is_none());
    assert_eq!(relaciones(&c, local, juan).await, ["gana 5"]);
    assert_eq!(relaciones(&c, e.ana_ventas, juan).await, ["gana 5"]);
}

/// Igual que en `buscar`: lo borrado, lo no revisado y lo anterior no cuentan, ni para el dueño.
#[tokio::test]
async fn papelera_oculta_sus_conexiones() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    nota(&c, e.ana_ventas, "[[empleado:Juan|vende|producto:Tubo]]").await;
    let otra = nota(&c, e.ana_ventas, "[[empleado:JUAN|cuida|dato:Llave]]").await;
    let [juan, llave] = [
        nodo(&b, "empleado:juan").await,
        nodo(&b, "dato:llave").await,
    ];
    let dos = ["cuida Llave", "vende Tubo"];
    assert_eq!(relaciones(&c, e.ana_ventas, juan).await, dos);

    let poner = async |estado: &str, vigente: bool| {
        sqlx::query(
            "WITH v AS (UPDATE versiones SET vigente = $3 WHERE documento_id = $1)
             UPDATE documentos SET estado = $2 WHERE id = $1",
        )
        .bind(otra)
        .bind(estado)
        .bind(vigente)
        .execute(&b.propietario)
        .await
        .unwrap();
    };
    for (estado, vigente) in [("papelera", true), ("por_revisar", true), ("listo", false)] {
        poner(estado, vigente).await;
        for sujeto in [e.ana_ventas, e.dueno] {
            assert_eq!(
                relaciones(&c, sujeto, juan).await,
                ["vende Tubo"],
                "{estado}"
            );
            let de_juan = ficha(&c, sujeto, juan).await.unwrap();
            assert_eq!(de_juan.nombre, "Juan");
            assert_eq!(de_juan.otros_nombres, [""; 0]);
            assert_eq!(de_juan.menciones.len(), 1);
            assert!(ficha(&c, sujeto, llave).await.is_none(), "{estado}");
        }
    }
    poner("listo", true).await;
    assert_eq!(relaciones(&c, e.ana_ventas, juan).await, dos);
}

/// Lo que hay en otra área no cambia orden, nombres, pruebas ni avisos.
#[tokio::test]
async fn lo_oculto_no_cambia_ninguna_respuesta() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    // Justo los 20 que caben en una respuesta.
    for i in 1..=20 {
        nota(
            &c,
            e.ana_ventas,
            &format!("zafiro [[cliente:Acme|compra|producto:{i}]]"),
        )
        .await;
    }
    nota(
        &c,
        e.ana_ventas,
        "zafiro [[cliente:Acme|compra|producto:7]] otra vez",
    )
    .await;
    let mut nodos = vec![nodo(&b, "entidad:acme").await];
    for i in 1..=20 {
        nodos.push(nodo(&b, &format!("producto:{i}")).await);
    }
    let antes = todo_lo_que_ve(&c, e.ana_ventas, &nodos, "zafiro").await;
    let de_acme = conocidos(&c, e.ana_ventas, nodos[0], None).await;
    assert_eq!((de_acme.vecinos.len(), de_acme.aviso), (20, None));
    assert_eq!(de_acme.vecinos[0].nombre, "7");

    for i in 1..=60 {
        let texto = format!(
            "zafiro {i} [[cliente:ACME|compra|producto:3]] [[cliente:ACMÉ|paga|dato:{i}]]
             [[producto:{i}|es de|cliente:acme]]",
        );
        nota(&c, e.beto_compras, &texto).await;
    }

    assert_eq!(
        todo_lo_que_ve(&c, e.ana_ventas, &nodos, "zafiro").await,
        antes
    );
    let del_dueno = conocidos(&c, e.dueno, nodos[0], None).await;
    assert_eq!(del_dueno.vecinos[0].pruebas.len(), 3);
    assert!(del_dueno.aviso.is_some());
}

/// La primera barrera por sí sola: las funciones corren sin RLS.
#[tokio::test]
async fn las_funciones_solas_no_devuelven_nada_ajeno() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let documentos = [&e.cotizacion, &e.factura, &e.sueldos, &e.plan];

    for (sujeto, visibles) in [
        (Some(e.dueno), vec![0, 1, 2, 3]),
        (Some(e.ana_ventas), vec![0, 3]),
        (Some(e.beto_compras), vec![1]),
        (Some(e.ia_ventas), vec![0]),
        (Some(Uuid::new_v4()), vec![]),
        (None, vec![]),
    ] {
        let mut tx = match sujeto {
            Some(sujeto) => b.bases.leer_como(sujeto).await.unwrap(),
            None => b.bases.lector.begin().await.unwrap(),
        };
        let mut pedir = async |consulta: &'static str, id: Uuid| -> BTreeSet<Uuid> {
            let ids: Vec<Uuid> = sqlx::query_scalar(consulta)
                .bind(id)
                .fetch_all(&mut *tx)
                .await
                .unwrap();
            ids.into_iter().collect()
        };
        let suyos = visibles.iter().map(|i| documentos[*i]);
        let fragmentos: BTreeSet<Uuid> = suyos.clone().map(|d| d.fragmento).collect();
        let nodos: BTreeSet<Uuid> = suyos.map(|d| d.nodo).collect();
        let menciones = "SELECT fragmento FROM ficha_de_nodo($1)";
        assert_eq!(pedir(menciones, e.nodo_comun).await, fragmentos);
        let vecinos = "SELECT vecino FROM vecinos_de_nodo($1, NULL, 100) WHERE vecino <> $1";
        assert_eq!(pedir(vecinos, e.nodo_comun).await, nodos);
        let pruebas = "SELECT unnest(pruebas) FROM vecinos_de_nodo($1, NULL, 100)";
        assert_eq!(pedir(pruebas, e.nodo_comun).await, fragmentos);
        for documento in documentos {
            let nombres = "SELECT nodo FROM nombres_de_nodos(ARRAY[$1])";
            let visto = !pedir(nombres, documento.nodo).await.is_empty();
            assert_eq!(visto, nodos.contains(&documento.nodo));
        }
    }
}

/// La segunda por sí sola: aunque las funciones fallaran, RLS no deja leer lo ajeno.
#[tokio::test]
async fn si_las_funciones_fallaran_rls_oculta_lo_ajeno() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    sqlx::raw_sql(
        "CREATE OR REPLACE FUNCTION publicados_visibles() RETURNS uuid[]
             LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
             AS 'SELECT array_agg(id) FROM documentos'",
    )
    .execute(&b.propietario)
    .await
    .unwrap();

    let documentos = [&e.cotizacion, &e.factura, &e.sueldos, &e.plan];
    for (sujeto, suyo) in [(e.beto_compras, &e.factura), (e.ia_ventas, &e.cotizacion)] {
        let mut tx = b.bases.leer_como(sujeto).await.unwrap();
        let de_todos: i64 =
            sqlx::query_scalar("SELECT count(DISTINCT fragmento) FROM ficha_de_nodo($1)")
                .bind(e.nodo_comun)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(de_todos, 4, "la función debía fallar");
        drop(tx);

        let nodos = documentos.map(|d| d.nodo);
        let visto = todo_lo_que_ve(&c, sujeto, &nodos, "x").await
            + &todo_lo_que_ve(&c, sujeto, &[e.nodo_comun], "x").await;
        for documento in documentos {
            let ve_algo = [documento.fragmento, documento.nodo]
                .iter()
                .any(|id| visto.contains(&id.to_string()));
            assert_eq!(ve_algo, documento.id == suyo.id, "{visto}");
        }
    }
}

/// Si pedir un nodo ajeno diera más trabajo, el tiempo diría que existe.
#[tokio::test]
async fn un_nodo_ajeno_cuesta_lo_mismo_que_uno_inexistente() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let normal = b.contexto();
    for i in 0..60 {
        nota(
            &normal,
            e.ana_ventas,
            &format!("{i} [[dato:{i}|es|dato:propio]]"),
        )
        .await;
        nota(
            &normal,
            e.beto_compras,
            &format!("{i} [[dato:{i}|es|cliente:Ajeno]]"),
        )
        .await;
    }
    let borrada = nota(&normal, e.ana_ventas, "[[dato:borrado|es|dato:x]]").await;
    a_papelera(&normal, &sesion(e.ana_ventas), borrada)
        .await
        .unwrap();
    let mut config = b.config.clone();
    config.conexiones_de_lectura = 1;
    let c = Contexto::nuevo(Bases::conectar(&config).await.unwrap(), &config);
    let mut admin = b.administrador().await;

    for ordenes in ["VACUUM", "VACUUM ANALYZE"] {
        sqlx::query(ordenes).execute(&b.propietario).await.unwrap();
        // Las primeras veces, PostgreSQL además prepara los planes.
        for _ in 0..10 {
            pedir_ambas(&c, e.ana_ventas, Uuid::new_v4()).await;
        }
        for valor in ["entidad:ajeno", "dato:borrado"] {
            let existe = nodo(&b, valor).await;
            // El identificador de junto: PostgreSQL lo buscaría en el mismo lugar.
            let no_existe = Uuid::from_u128(existe.as_u128() ^ 1);
            let mut trabajos = Vec::new();
            for id in [existe, no_existe] {
                let pedir = pedir_ambas(&c, e.ana_ventas, id);
                trabajos.push(contar_trabajo(&mut admin, &c.bases.lector, pedir).await);
            }
            assert_eq!(trabajos[0], trabajos[1], "{valor}, {ordenes}");
            assert!(trabajos[0]["menciones_pkey"].0 > 0, "{trabajos:?}");
        }
    }
}

/// Lo ajeno tampoco debe notarse en un nodo conocido.
#[tokio::test]
async fn lo_ajeno_no_agrega_trabajo_a_un_nodo_conocido() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let normal = b.contexto();
    for i in 0..5 {
        for enlace in ["[[dato:solo|es|dato:a]]", "[[dato:popular|es|dato:b]]"] {
            nota(&normal, e.ana_ventas, &format!("{i} {enlace}")).await;
        }
    }
    for i in 0..100 {
        let ajena = format!("{i} [[dato:popular|es|dato:b]] [[dato:popular|es|dato:{i}]]");
        nota(&normal, e.beto_compras, &ajena).await;
    }
    let mut config = b.config.clone();
    config.conexiones_de_lectura = 1;
    let c = Contexto::nuevo(Bases::conectar(&config).await.unwrap(), &config);
    let mut admin = b.administrador().await;

    for ordenes in ["VACUUM", "VACUUM ANALYZE"] {
        sqlx::query(ordenes).execute(&b.propietario).await.unwrap();
        for _ in 0..10 {
            pedir_ambas(&c, e.ana_ventas, Uuid::new_v4()).await;
        }
        let mut leido = Vec::new();
        for valor in ["dato:solo", "dato:popular"] {
            let conocido = nodo(&b, valor).await;
            let pedir = async {
                let nodo = ficha(&c, e.ana_ventas, conocido).await.unwrap();
                assert_eq!(nodo.menciones.len(), 5);
                let vecinos = conocidos(&c, e.ana_ventas, conocido, None).await.vecinos;
                assert_eq!(vecinos.len(), 1);
            };
            let trabajo = contar_trabajo(&mut admin, &c.bases.lector, pedir).await;
            let del_grafo = trabajo.into_iter().filter(|(nombre, _)| {
                ["menciones", "pruebas", "conexiones", "nodos"]
                    .iter()
                    .any(|tabla| nombre.starts_with(tabla))
            });
            // Los bloques dependen de dónde quedó cada fila.
            leido.push(
                del_grafo
                    .map(|(nombre, (recorridos, filas, _))| (nombre, recorridos, filas))
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(leido[0], leido[1], "{ordenes}");
        // Una vez por cada documento visible en cada una de las tres lecturas, y las que hace
        // RLS; no por cada documento de la empresa.
        let por_menciones = leido[0]
            .iter()
            .find(|(nombre, ..)| nombre == "menciones_pkey");
        assert!((1..60).contains(&por_menciones.unwrap().1), "{leido:?}");
    }
}

/// La ficha y los vecinos de un nodo que no ve.
async fn pedir_ambas(c: &Contexto, sujeto: Uuid, nodo: Uuid) {
    assert_eq!(ficha(c, sujeto, nodo).await, None);
    let vecinos = vecinos(c, &sesion(sujeto), nodo, None).await.unwrap();
    assert_eq!(vecinos, None);
}

#[tokio::test]
async fn un_token_revocado_ya_no_ve_el_grafo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    sqlx::query("UPDATE tokens SET revocado = true WHERE id = $1")
        .bind(e.ana_ventas)
        .execute(&b.propietario)
        .await
        .unwrap();
    let ana = sesion(e.ana_ventas);

    let invalido = |error| matches!(error, ErrorGrafo::Sesion(ErrorSesion::Invalido));
    assert!(invalido(
        ver_ficha(&c, &ana, e.nodo_comun).await.unwrap_err()
    ));
    let vecinos = vecinos(&c, &ana, e.nodo_comun, None).await;
    assert!(invalido(vecinos.unwrap_err()));
}

// Qué muestra

#[tokio::test]
async fn los_vecinos_dicen_hacia_donde_va_la_conexion() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = e.ana_ventas;
    nota(&c, ana, "[[proveedor:Aceros|Vende|producto:Tubo]]").await;
    nota(
        &c,
        ana,
        "[[empleado:Juan|usa|producto:Tubo]] [[producto:Tubo|es|producto:Tubo]]",
    )
    .await;
    let tubo = nodo(&b, "producto:tubo").await;

    let vistos = |vecinos: Vecinos| -> Vec<(String, Sentido, String, String)> {
        let vecinos = vecinos.vecinos.into_iter();
        let mut vistos: Vec<_> = vecinos
            .map(|v| (v.conexion, v.sentido, v.nombre, v.tipo_nodo))
            .collect();
        vistos.sort_by(|a, b| a.0.cmp(&b.0));
        vistos
    };
    let entra = |conexion: &str, nombre: &str, tipo: &str| {
        (
            conexion.to_owned(),
            Sentido::Entra,
            nombre.to_owned(),
            tipo.to_owned(),
        )
    };
    let sale = |conexion: &str, nombre: &str, tipo: &str| {
        (
            conexion.to_owned(),
            Sentido::Sale,
            nombre.to_owned(),
            tipo.to_owned(),
        )
    };
    assert_eq!(
        vistos(conocidos(&c, ana, tubo, None).await),
        [
            sale("es", "Tubo", "producto"),
            entra("usa", "Juan", "empleado"),
            entra("vende", "Aceros", "entidad"),
        ]
    );
    let aceros = nodo(&b, "entidad:aceros").await;
    assert_eq!(
        vistos(conocidos(&c, ana, aceros, None).await),
        [sale("vende", "Tubo", "producto")]
    );

    // El filtro es la relación, escrita como sea.
    for (filtro, cuantos) in [
        ("vende", 1),
        (" VENDE ", 1),
        ("usa", 1),
        ("", 3),
        ("producto", 0),
        ("vend", 0),
        ("%", 0),
        ("ven\0de", 0),
        (&"x".repeat(500), 0),
    ] {
        let vecinos = conocidos(&c, ana, tubo, Some(filtro)).await;
        assert_eq!(vecinos.vecinos.len(), cuantos, "{filtro:?}");
        assert_eq!(vecinos.aviso, None);
    }
}

/// Primero lo que más pruebas tiene; luego, lo más reciente.
#[tokio::test]
async fn los_vecinos_van_en_orden() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = e.ana_ventas;
    for texto in ["1 [[dato:X|es|dato:tres]]", "2 [[dato:X|es|dato:tres]]"] {
        nota(&c, ana, texto).await;
    }
    nota(&c, ana, "[[dato:X|es|dato:antes]]").await;
    // Dos veces en el mismo fragmento es una sola prueba.
    nota(
        &c,
        ana,
        "[[dato:X|es|dato:despues]] [[dato:X|es|dato:despues]]",
    )
    .await;
    let ultima = nota(&c, ana, "3 [[dato:X|es|dato:tres]] 4 [[dato:x]]").await;
    let x = nodo(&b, "dato:x").await;

    assert_eq!(
        relaciones(&c, ana, x).await,
        ["es tres", "es despues", "es antes"]
    );
    let vecinos = conocidos(&c, ana, x, None).await.vecinos;
    assert_eq!(vecinos[0].pruebas[0], fragmento_de(&b, ultima, 1).await);
    // Con cuatro pruebas se muestran las tres más recientes.
    nota(&c, ana, "5 [[dato:X|es|dato:tres]]").await;
    let vecinos = conocidos(&c, ana, x, None).await.vecinos;
    assert_eq!(vecinos[0].pruebas.len(), 3);
    assert_eq!(vecinos[0].pruebas[1], fragmento_de(&b, ultima, 1).await);
}

#[tokio::test]
async fn la_ficha_muestra_lo_mas_reciente() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let mut fragmentos = Vec::new();
    for nombre in ["te", "Te", "tE", "TE", "té", "Té", "tÉ", "té"] {
        let texto = format!("{} [[dato:{nombre}]]", Uuid::new_v4());
        let documento = nota(&c, e.ana_ventas, &texto).await;
        fragmentos.insert(0, fragmento_de(&b, documento, 1).await);
    }
    let te = nodo(&b, "dato:te").await;

    let ficha = ficha(&c, e.ana_ventas, te).await.unwrap();

    assert_eq!((ficha.id, ficha.tipo.as_str()), (te, "dato"));
    assert_eq!(ficha.nombre, "té");
    assert_eq!(ficha.otros_nombres, ["tÉ", "Té", "TE", "tE", "Te"]);
    let menciones: Vec<Uuid> = ficha.menciones.iter().map(|m| m.fragmento).collect();
    assert_eq!(menciones, fragmentos[..5]);
    assert!(ficha.menciones.iter().all(|m| m.titulo == "Nota"));
}

/// El título también dice de qué trata el archivo.
#[tokio::test]
async fn el_titulo_tambien_conecta() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let titulo = "Factura ABC010101AB1";
    let subida = subir_texto(&c, &sesion(e.ana_ventas), titulo, b"Sin datos", None)
        .await
        .unwrap();

    let rfc = nodo(&b, "ABC010101AB1").await;
    let menciones = ficha(&c, e.ana_ventas, rfc).await.unwrap().menciones;

    assert_eq!(menciones.len(), 1);
    assert_eq!(menciones[0].titulo, titulo);
    assert_eq!(
        menciones[0].fragmento,
        fragmento_de(&b, subida.documento, 0).await
    );
}

// Cuánto gasta

#[tokio::test]
async fn la_ficha_y_los_vecinos_caben_en_sus_tokens() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    // Lo que más ocupa: textos largos con caracteres que JSON escribe con dos.
    let titulo = "\"\\".repeat(100);
    let publicar = async |texto: String| {
        subir_texto(&c, &sesion(e.ana_ventas), &titulo, texto.as_bytes(), None)
            .await
            .unwrap()
    };
    for i in 0..8 {
        let variante: String = (0..3)
            .map(|bit| if i >> bit & 1 == 1 { 'X' } else { 'x' })
            .collect();
        publicar(format!("{i} [[dato:{variante}{}]]", "\"\\".repeat(98))).await;
    }
    let largo = nodo(&b, &format!("dato:xxx{}", "\"\\".repeat(98))).await;
    let relacion = "\"".repeat(58);
    let texto_largo = |i: i32| {
        format!(
            "[[dato:centro|{i:02}{relacion}|dato:{i:02}{}]]",
            "\"\\".repeat(99)
        )
    };
    let texto_normal = |i: i32| format!("[[dato:normal|le vende a|cliente:Refacciones {i}]]");
    for vez in 0..3 {
        for enlace in [&texto_largo as &dyn Fn(i32) -> String, &texto_normal] {
            let enlaces: String = (0..20).map(enlace).collect();
            // Cada parte cabe en un fragmento.
            for parte in enlaces.split_inclusive("]]").collect::<Vec<_>>().chunks(4) {
                publicar(format!("{vez} {}", parte.concat())).await;
            }
        }
    }

    let (codigo, cuerpo) = ana.get(&format!("/api/nodos/{largo}")).await;
    assert_eq!(codigo, StatusCode::OK);
    assert!(
        tokens_aprox(&cuerpo) <= TOKENS_FICHA,
        "{}",
        tokens_aprox(&cuerpo)
    );
    let ficha: Value = serde_json::from_str(&cuerpo).unwrap();
    assert_eq!(ficha["otros_nombres"].as_array().unwrap().len(), 5);
    assert_eq!(ficha["menciones"].as_array().unwrap().len(), 5);
    assert!(ficha["nombre"].as_str().unwrap().ends_with('…'));

    for (valor, todos) in [("dato:normal", true), ("dato:centro", false)] {
        let id = nodo(&b, valor).await;
        let (codigo, cuerpo) = ana.get(&format!("/api/nodos/{id}/vecinos")).await;
        assert_eq!(codigo, StatusCode::OK);
        assert!(
            tokens_aprox(&cuerpo) <= TOKENS_VECINOS,
            "{}",
            tokens_aprox(&cuerpo)
        );
        let respuesta: Value = serde_json::from_str(&cuerpo).unwrap();
        let vecinos = respuesta["vecinos"].as_array().unwrap();
        assert_eq!(vecinos.len() == 20, todos, "{valor}: {}", vecinos.len());
        assert!(vecinos.len() >= 8, "{valor}: {}", vecinos.len());
        assert_eq!(respuesta.get("aviso").is_none(), todos, "{valor}");
        for vecino in vecinos {
            assert!(!vecino["pruebas"].as_array().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn hasta_20_vecinos_y_se_avisa_si_hay_mas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let enlaces = |desde: i32, hasta: i32| -> String {
        (desde..=hasta)
            .map(|i| format!("[[dato:x|es|dato:{i}]]"))
            .collect()
    };
    nota(&c, e.ana_ventas, &enlaces(1, 20)).await;
    let x = nodo(&b, "dato:x").await;
    let vecinos = conocidos(&c, e.ana_ventas, x, None).await;
    assert_eq!((vecinos.vecinos.len(), vecinos.aviso), (20, None));

    nota(&c, e.ana_ventas, &enlaces(21, 21)).await;
    let vecinos = conocidos(&c, e.ana_ventas, x, None).await;
    assert_eq!(vecinos.vecinos.len(), 20);
    let aviso = vecinos.aviso.expect("no avisó");
    assert!(!aviso.contains(|c: char| c.is_ascii_digit()), "{aviso}");
}

// Cómo se guarda

/// Con la fecha en el identificador se sabría que otra área ya tenía el nodo.
#[tokio::test]
async fn los_identificadores_son_al_azar() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    nota(
        &b.contexto(),
        e.ana_ventas,
        "[[dato:a|es|dato:b]] ABC010101AB1",
    )
    .await;

    for tabla in ["nodos", "conexiones"] {
        let consulta = format!("SELECT id FROM {tabla}");
        let ids: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(consulta))
            .fetch_all(&b.propietario)
            .await
            .unwrap();
        assert!(ids.iter().all(|id| id.get_version_num() == 4), "{ids:?}");
    }
}

#[tokio::test]
async fn nodo_creado_por_otra_area_no_provoca_error_al_subir() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let texto = "[[empleado:Juan|gana|dato:30000]] ABC010101AB1 a@b.mx";
    nota_en(&c, &e, e.nominas, texto).await;
    let antes = [cuantos(&b, "nodos").await, cuantos(&b, "conexiones").await];

    // La respuesta es la misma con nodos nuevos o ya existentes.
    let repetidos = subir(&c, e.ana_ventas, None, texto).await;
    let nuevos = subir(&c, e.ana_ventas, None, "[[empleado:Eva|gana|dato:7]]").await;

    assert_eq!(
        repetidos,
        Subida {
            documento: repetidos.documento,
            ..nuevos
        }
    );
    let juan = nodo(&b, "empleado:juan").await;
    assert_eq!(relaciones(&c, e.ana_ventas, juan).await, ["gana 30000"]);
    let despues = [cuantos(&b, "nodos").await, cuantos(&b, "conexiones").await];
    assert_eq!(despues, [antes[0] + 2, antes[1] + 1]);
}

/// Lo de una IA queda por revisar: entra al grafo cuando una persona lo confirma.
#[tokio::test]
async fn lo_por_revisar_se_ve_al_confirmarse() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let documento = nota(&c, e.ia_ventas, "[[dato:a|es|dato:b]]").await;
    let a = nodo(&b, "dato:a").await;
    for sujeto in [e.ia_ventas, e.dueno] {
        assert!(ficha(&c, sujeto, a).await.is_none());
    }

    confirmar(&c, &sesion(e.dueno), documento, &[e.ventas])
        .await
        .unwrap();

    assert_eq!(relaciones(&c, e.ia_ventas, a).await, ["es b"]);
}

#[tokio::test]
async fn si_algo_no_cabe_se_avisa() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let enlaces =
        |cuantos: i32| -> String { (0..cuantos).map(|i| format!("[[dato:{i}]]")).collect() };

    let justo = subir(&c, e.ana_ventas, None, &enlaces(50)).await;
    assert_eq!(justo.aviso, None);
    let pasado = subir(&c, e.ana_ventas, None, &enlaces(51)).await;
    let aviso = pasado.aviso.expect("no avisó");
    assert!(aviso.chars().count() <= 100, "{aviso}");
    // Quien la vuelve a subir también se entera.
    let repetida = subir(&c, e.ana_ventas, None, &enlaces(51)).await;
    assert_eq!((repetida.repetido, repetida.aviso), (true, Some(aviso)));
    assert_eq!(
        subir(&c, e.ana_ventas, None, &enlaces(50)).await.aviso,
        None
    );
    let menciones: i64 =
        sqlx::query_scalar("SELECT count(*) FROM menciones WHERE documento_id = $1")
            .bind(pasado.documento)
            .fetch_one(&b.propietario)
            .await
            .unwrap();
    assert_eq!(menciones, 50);
}

/// Una nota del tamaño máximo, llena de enlaces, no debe detener el servidor.
#[tokio::test]
async fn una_nota_llena_de_enlaces_se_guarda_a_tiempo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let texto: String = (0..60_000)
        .map(|i| format!("[[dato:{}|es|dato:{}]]\n", i % 3000, i % 7))
        .collect();
    let inicio = Instant::now();

    let subida = subir(&c, e.ana_ventas, None, &texto).await;

    println!("{} KB en {:.1?}", texto.len() / 1024, inicio.elapsed());
    assert!(subida.aviso.is_some());
    let guardado: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(DISTINCT nodo_id), count(*),
                (SELECT count(*) FROM pruebas WHERE documento_id = $1)
         FROM menciones WHERE documento_id = $1",
    )
    .bind(subida.documento)
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert_eq!(guardado, (2000, 20_000, 5000));
    assert!(inicio.elapsed() < Duration::from_secs(20));
}

/// Dos subidas a la vez que mencionan lo mismo al revés no se bloquean una a la otra.
#[tokio::test]
async fn dos_subidas_con_los_mismos_nodos_al_reves() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    for ronda in 0..10 {
        // Con relleno, para que quepan los de cada fragmento.
        let relleno = "x ".repeat(30);
        let enlaces: Vec<String> = (0..600)
            .map(|i| {
                let siguiente = (i + 1) % 600;
                format!("[[dato:{ronda}-{i}|es|dato:{ronda}-{siguiente}]] {relleno}\n")
            })
            .collect();
        let al_reves: Vec<String> = enlaces.iter().rev().cloned().collect();
        let [una, otra] = [enlaces.concat(), al_reves.concat()];

        let (una, otra) = tokio::join!(
            subir(&c, e.ana_ventas, None, &una),
            subir(&c, e.beto_compras, None, &otra)
        );

        assert_eq!([una.aviso, otra.aviso], [None, None]);
    }
    // Los de la empresa inventada, y 600 por ronda.
    assert_eq!(cuantos(&b, "nodo_identificadores").await, 6000);
    assert_eq!(cuantos(&b, "nodos").await, 6000 + 5);
    assert_eq!(cuantos(&b, "conexiones").await, 6000 + 5);
}

/// Más conexiones para escribir que las de las pruebas: las del servidor.
async fn con_varias_escrituras(b: &BasePrueba) -> Contexto {
    let mut config = b.config.clone();
    config.conexiones_por_reserva = 5;
    Contexto::nuevo(Bases::conectar(&config).await.unwrap(), &config)
}

/// Mientras alguien sube, lo que espera otra subida no debe decir si traen lo mismo.
#[tokio::test]
async fn una_subida_en_curso_no_dice_lo_que_trae() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = con_varias_escrituras(&b).await;
    let (documento, fragmento) = por_revisar(&b, e.beto_compras).await;
    let mut en_curso = c.bases.escribir_como(e.beto_compras).await.unwrap();
    guardar(&mut en_curso, documento, &un_nodo(fragmento))
        .await
        .unwrap();

    let mut coincide = std::pin::pin!(subir(&c, e.ana_ventas, None, "[[dato:x]]"));
    let mut distinta = std::pin::pin!(subir(&c, e.luis_ventas, None, "[[dato:otro]]"));
    let un_rato = Duration::from_millis(700);
    let (una, otra) = tokio::join!(
        tokio::time::timeout(un_rato, &mut coincide),
        tokio::time::timeout(un_rato, &mut distinta)
    );
    assert_eq!([una.is_err(), otra.is_err()], [true, true], "quién esperó");
    // La que no lleva nada al grafo no tiene por qué esperar.
    let sin_nodos = subir(&c, e.dueno, None, "nada");
    assert!(tokio::time::timeout(un_rato, sin_nodos).await.is_ok());

    en_curso.commit().await.unwrap();
    tokio::join!(coincide, distinta);
    assert_eq!(cuantos(&b, "nodo_identificadores").await, 2);
}

/// Si otra subida tarda demasiado, se avisa en vez de esperar sin fin.
#[tokio::test]
async fn esperar_al_grafo_tiene_un_limite() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = con_varias_escrituras(&b).await;
    let admin = Administracion::conectar(&b.config).await.unwrap();
    let ana = Cliente {
        contexto: c.clone(),
        token: admin
            .crear_token(e.ana_ventas, 1, true)
            .await
            .unwrap()
            .texto,
    };
    let (documento, fragmento) = por_revisar(&b, e.beto_compras).await;
    let mut en_curso = c.bases.escribir_como(e.beto_compras).await.unwrap();
    // El límite es solo para esa espera: el resto de la subida sigue como estaba.
    sqlx::query("SET LOCAL lock_timeout = '7s'")
        .execute(&mut *en_curso)
        .await
        .unwrap();
    guardar(&mut en_curso, documento, &un_nodo(fragmento))
        .await
        .unwrap();
    let limite: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(&mut *en_curso)
        .await
        .unwrap();
    assert_eq!(limite, "7s");

    let tablas = [
        "documentos",
        "versiones",
        "fragmentos",
        "nodos",
        "menciones",
    ];
    let guardado = async || {
        let mut filas = Vec::new();
        for tabla in tablas {
            filas.push(cuantos(&b, tabla).await);
        }
        filas
    };
    let antes = guardado().await;
    let ruta = "/api/documentos?titulo=Nota";
    let inicio = Instant::now();
    let respuesta = ana
        .enviar(Request::post(ruta), "[[dato:otro]]".into())
        .await;
    let tardo = inicio.elapsed();
    let limite = Duration::from_secs(10)..Duration::from_secs(12);
    assert!(limite.contains(&tardo), "{tardo:?}");
    assert_eq!(respuesta.headers()[header::RETRY_AFTER], "5");
    let lleno = (
        StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":"Otra subida está tardando más de lo normal y la tuya no se guardó. Intenta de nuevo en unos segundos."}"#
            .to_owned(),
    );
    assert_eq!(leer(respuesta).await, lleno);
    assert_eq!(guardado().await, antes);

    en_curso.commit().await.unwrap();
    let (codigo, _) = ana.post(ruta, "[[dato:otro]]").await;
    assert_eq!(codigo, StatusCode::CREATED);
}

/// Los cambios de estado y de área no se cruzan con el turno de las subidas.
#[tokio::test]
async fn las_acciones_no_esperan_a_una_subida() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = con_varias_escrituras(&b).await;
    let (pendiente, _) = por_revisar(&b, e.ana_ventas).await;
    let (documento, fragmento) = por_revisar(&b, e.beto_compras).await;
    let mut en_curso = c.bases.escribir_como(e.beto_compras).await.unwrap();
    guardar(&mut en_curso, documento, &un_nodo(fragmento))
        .await
        .unwrap();

    let [ana, dueno] = [sesion(e.ana_ventas), sesion(e.dueno)];
    let acciones = async {
        confirmar(&c, &ana, pendiente, &[e.ventas]).await.unwrap();
        cambiar_areas(&c, &dueno, pendiente, &[e.compras])
            .await
            .unwrap();
        a_papelera(&c, &dueno, pendiente).await.unwrap();
        restaurar(&c, &dueno, pendiente).await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(3), acciones)
        .await
        .expect("esperaron");
}

/// Un documento por revisar, con un fragmento.
async fn por_revisar(b: &BasePrueba, sujeto: Uuid) -> (Uuid, Uuid) {
    let [documento, version, fragmento] = [(); 3].map(|()| Uuid::new_v4());
    sqlx::query(
        "WITH d AS (INSERT INTO documentos (id, titulo, clase, subido_por)
                    VALUES ($1, 'Nota', 'archivo', $4)),
         v AS (INSERT INTO versiones (id, documento_id, numero, huella, tipo_mime, tamano,
                                      ruta_relativa, lectura, vigente)
               VALUES ($2, $1, 1, '', 'text/plain', 1, 'x', 'lista', true))
         INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         VALUES ($3, $2, $1, 1, '{}', 'x')",
    )
    .bind(documento)
    .bind(version)
    .bind(fragmento)
    .bind(sujeto)
    .execute(&b.propietario)
    .await
    .unwrap();
    (documento, fragmento)
}

fn un_nodo(fragmento: Uuid) -> Value {
    let nodo = json!({ "clase": "nombre", "valor": "dato:x", "nombre": "X" });
    json!([{ "fragmento": fragmento, "nodos": [nodo], "conexiones": [] }])
}

async fn guardar(
    conexion: &mut PgConnection,
    documento: Uuid,
    extracciones: &Value,
) -> Result<(), String> {
    sqlx::query("SELECT guardar_extraccion($1, $2::jsonb)")
        .bind(documento)
        .bind(extracciones.to_string())
        .execute(conexion)
        .await
        .map(|_| ())
        .map_err(|error| error.as_database_error().unwrap().message().to_owned())
}

#[tokio::test]
async fn solo_se_agrega_al_grafo_desde_un_documento_propio_por_revisar() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let (propio, fragmento) = por_revisar(&b, e.ana_ventas).await;
    let (de_beto, de_beto_fragmento) = por_revisar(&b, e.beto_compras).await;
    let guardar_como = async |sujeto, documento, extracciones: &Value| {
        let mut tx = b.bases.escribir_como(sujeto).await.unwrap();
        let resultado = guardar(&mut tx, documento, extracciones).await;
        if resultado.is_ok() {
            tx.commit().await.unwrap();
        }
        resultado
    };
    let ajeno = guardar_como(e.ana_ventas, Uuid::new_v4(), &un_nodo(fragmento)).await;
    assert!(ajeno.is_err());

    for (sujeto, documento, fragmento) in [
        // Ajeno, publicado, y ni el dueño agrega a lo de otro.
        (e.ana_ventas, de_beto, de_beto_fragmento),
        (e.ana_ventas, e.cotizacion.id, e.cotizacion.fragmento),
        (e.dueno, propio, fragmento),
    ] {
        let resultado = guardar_como(sujeto, documento, &un_nodo(fragmento)).await;
        assert_eq!(resultado, ajeno, "mismo error que si no existiera");
    }
    // El fragmento de otro documento, y uno que no existe, junto a uno bueno.
    let mut errores = Vec::new();
    for otro in [de_beto_fragmento, e.cotizacion.fragmento, Uuid::new_v4()] {
        let mut varias = un_nodo(fragmento);
        varias
            .as_array_mut()
            .unwrap()
            .push(un_nodo(otro)[0].clone());
        errores.push(guardar_como(e.ana_ventas, propio, &varias).await);
    }
    assert!(errores[0].is_err());
    assert!(
        errores.iter().all(|error| *error == errores[0]),
        "{errores:?}"
    );
    assert_eq!(cuantos(&b, "nodo_identificadores").await, 0);

    assert_eq!(
        guardar_como(e.ana_ventas, propio, &un_nodo(fragmento)).await,
        Ok(())
    );
    assert_eq!(cuantos(&b, "nodo_identificadores").await, 1);
}

/// No depende de que el programa mande bien los datos.
#[tokio::test]
async fn la_base_revisa_lo_que_entra_al_grafo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let (documento, fragmento) = por_revisar(&b, e.ana_ventas).await;
    let con = |clase: &str, valor: &str| {
        let nodo = json!({ "clase": clase, "valor": valor, "nombre": "X" });
        json!([{ "fragmento": fragmento, "nodos": [nodo], "conexiones": [] }])
    };
    let mut sin_nodo = con("nombre", "dato:x");
    // Solo hay un nodo, el 0.
    sin_nodo[0]["conexiones"] = json!([{ "origen": 0, "destino": 1, "tipo": "es" }]);

    for malo in [
        con("otra", "x"),
        con("nombre", "otro:x"),
        con("nombre", "x"),
        sin_nodo,
    ] {
        let mut tx = b.bases.escribir_como(e.ana_ventas).await.unwrap();
        assert!(guardar(&mut tx, documento, &malo).await.is_err(), "{malo}");
    }

    // Lo que mande de más no cuenta: el tipo y el método los pone la base.
    let mut bueno = con("correo", "a@b.mx");
    bueno[0]["nodos"][0]["tipo"] = json!("secreto");
    bueno[0]["nodos"][0]["id"] = json!(e.nodo_comun);
    bueno[0]["conexiones"] = json!([{ "origen": 0, "destino": 0, "tipo": "es", "metodo": "ia" }]);
    let mut tx = b.bases.escribir_como(e.ana_ventas).await.unwrap();
    guardar(&mut tx, documento, &bueno).await.unwrap();
    tx.commit().await.unwrap();
    let guardado: (Uuid, String, String) = sqlx::query_as(
        "SELECT n.id, n.tipo, p.metodo
         FROM menciones m JOIN nodos n ON n.id = m.nodo_id
         JOIN pruebas p ON p.fragmento_id = m.fragmento_id
         WHERE m.fragmento_id = $1",
    )
    .bind(fragmento)
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert_ne!(guardado.0, e.nodo_comun);
    assert_eq!(
        (guardado.1.as_str(), guardado.2.as_str()),
        ("entidad", "regla")
    );
}

/// Una sola conexión para escribir, recién abierta: sus planes son los que ella misma preparó.
async fn con_una_escritura(b: &BasePrueba) -> Contexto {
    let mut config = b.config.clone();
    config.conexiones_por_reserva = 1;
    Contexto::nuevo(Bases::conectar(&config).await.unwrap(), &config)
}

/// Agrega nodos ajenos, cada uno conectado con el siguiente y con «dato:comun».
async fn sembrar_nodos(b: &BasePrueba, cuantos: i32) {
    let mut admin = b.administrador().await;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "SET session_replication_role = replica; SET track_counts = off;
         INSERT INTO nodos (id, tipo)
             SELECT md5('n' || i)::uuid, 'dato' FROM generate_series(1, {cuantos}) i;
         INSERT INTO nodo_identificadores (nodo_id, clase, valor)
             SELECT md5('n' || i)::uuid, 'nombre', 'dato:ajeno ' || i
             FROM generate_series(1, {cuantos}) i;
         INSERT INTO conexiones (id, origen, destino, tipo)
             SELECT gen_random_uuid(), md5('n' || i)::uuid, md5('n' || i + 1)::uuid, 'es'
                 FROM generate_series(1, {cuantos}) i
             UNION ALL
             SELECT gen_random_uuid(), md5('n' || i)::uuid, nodo_id, 'es'
                 FROM generate_series(1, {cuantos}) i, nodo_identificadores
                 WHERE valor = 'dato:comun';"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
}

/// Lo que hizo la base en el grafo al guardar esa nota: recorridos y filas de cada índice y
/// tabla. Los bloques no: dependen de dónde quedó cada fila.
async fn trabajo_al_subir(
    b: &BasePrueba,
    c: &Contexto,
    sujeto: Uuid,
    texto: &str,
) -> BTreeMap<String, (i64, i64)> {
    let subida = async {
        subir(c, sujeto, None, texto).await;
    };
    let trabajo = contar_trabajo(&mut b.administrador().await, &c.bases.app, subida).await;
    let mut del_grafo = BTreeMap::new();
    for (nombre, (recorridos, filas, _)) in trabajo {
        let nombre = match nombre.as_str() {
            // Tres índices llevan directo a un fragmento: da igual cuál se use.
            indice if indice.starts_with("fragmentos_") => "índices de fragmentos",
            otro => otro,
        };
        if [
            "nodo",
            "menciones",
            "conexiones",
            "pruebas",
            "fragmentos",
            "índices",
        ]
        .iter()
        .any(|tabla| nombre.starts_with(tabla))
        {
            let suma: &mut (i64, i64) = del_grafo.entry(nombre.to_owned()).or_default();
            suma.0 += recorridos;
            suma.1 += filas;
        }
    }
    del_grafo
}

/// Si guardar costara más con un grafo grande, el tiempo dejaría de depender solo de la nota.
#[tokio::test]
async fn guardar_cuesta_lo_mismo_con_muchos_nodos_ajenos() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    // Las estadísticas solo cambian cuando lo dice la prueba.
    sqlx::raw_sql(
        "ALTER TABLE nodos SET (autovacuum_enabled = false);
         ALTER TABLE nodo_identificadores SET (autovacuum_enabled = false);
         ALTER TABLE menciones SET (autovacuum_enabled = false);
         ALTER TABLE conexiones SET (autovacuum_enabled = false);
         ALTER TABLE pruebas SET (autovacuum_enabled = false);",
    )
    .execute(&b.propietario)
    .await
    .unwrap();
    // Una lista larga y una nota con un solo enlace, siempre con nodos que ya existen.
    let lista = |i: i32| -> String {
        (0..1000)
            .map(|j| format!("{i:03} [[dato:{j}|es|dato:{}]]\n", (j + 1) % 1000))
            .collect()
    };
    let corta = |i: i32| format!("{i:03} [[dato:1|es|dato:comun]]");
    let de_siempre = con_una_escritura(&b).await;
    // Las primeras veces, PostgreSQL además prepara los planes.
    for i in 0..8 {
        subir(&de_siempre, e.ana_ventas, None, &lista(i)).await;
        subir(&de_siempre, e.ana_ventas, None, &corta(i)).await;
    }
    let medir = async |c: &Contexto, i: i32| {
        [
            trabajo_al_subir(&b, c, e.ana_ventas, &lista(i)).await,
            trabajo_al_subir(&b, c, e.ana_ventas, &corta(i)).await,
        ]
    };
    let con_pocos = medir(&de_siempre, 100).await;
    // Dos recorridos de tablas pequeñas también serían iguales.
    for trabajo in &con_pocos {
        for tabla in ["nodos", "nodo_identificadores", "conexiones", "fragmentos"] {
            assert_eq!(trabajo[tabla].0, 0, "{tabla}");
        }
    }

    sembrar_nodos(&b, 100_000).await;

    for (i, estadisticas) in [(200, "VACUUM"), (300, "VACUUM ANALYZE")] {
        if i > 200 {
            sqlx::query(estadisticas)
                .execute(&b.propietario)
                .await
                .unwrap();
        }
        let recien_abierta = con_una_escritura(&b).await;
        for (j, c) in [&de_siempre, &recien_abierta].into_iter().enumerate() {
            let con_muchos = medir(c, i + j as i32).await;
            assert_eq!(con_muchos, con_pocos, "{estadisticas}, conexión {j}");
        }
    }
}

/// Lo que otras áreas conectaron entre los mismos dos nodos no debe notarse.
#[tokio::test]
async fn las_conexiones_ajenas_entre_dos_nodos_no_agregan_trabajo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = con_una_escritura(&b).await;
    // Son 2,000 entre «a» y «b», y una entre «c» y «d».
    for i in 0..40 {
        let ajenas: String = (0..50)
            .map(|j| format!("[[dato:a|r{i}-{j}|dato:b]] "))
            .collect();
        nota(&c, e.beto_compras, &ajenas).await;
    }
    nota(&c, e.beto_compras, "[[dato:c|es|dato:d]]").await;
    let mias = |origen: &str, destino: &str| -> String {
        (0..50)
            .map(|j| format!("[[dato:{origen}|mia {j}|dato:{destino}]] "))
            .collect()
    };

    for ordenes in ["VACUUM", "VACUUM ANALYZE"] {
        sqlx::query(ordenes).execute(&b.propietario).await.unwrap();
        let mut trabajos = Vec::new();
        for (origen, destino) in [("a", "b"), ("c", "d")] {
            let texto = format!("{ordenes} {}", mias(origen, destino));
            trabajos.push(trabajo_al_subir(&b, &c, e.ana_ventas, &texto).await);
        }
        assert_eq!(trabajos[0], trabajos[1], "{ordenes}");
    }
}

/// Comprobar el fragmento de cada mención no debe recorrer los demás del documento.
#[tokio::test]
async fn cada_fragmento_cuesta_lo_mismo_en_una_nota_larga() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = con_una_escritura(&b).await;
    let relleno = "palabra ".repeat(140);
    let texto = |i: i32, fragmentos: i32| -> String {
        (0..fragmentos)
            .map(|j| format!("[[dato:a|es|dato:b]] {i} {j} {relleno}\n\n"))
            .collect()
    };
    // Casi todos los documentos tienen un fragmento: es lo que dicen las estadísticas.
    for i in 0..60 {
        nota(&c, e.ana_ventas, &format!("nada {i}")).await;
    }
    sqlx::query("VACUUM ANALYZE")
        .execute(&b.propietario)
        .await
        .unwrap();

    let subida = trabajo_al_subir(&b, &c, e.ana_ventas, &texto(1, 300)).await;

    let fragmentos: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT fragmento_id) FROM pruebas WHERE documento_id =
             (SELECT documento_id FROM pruebas GROUP BY 1 ORDER BY count(*) DESC LIMIT 1)",
    )
    .fetch_one(&b.propietario)
    .await
    .unwrap();
    assert!(fragmentos >= 300, "{fragmentos}");
    // Uno por cada mención y uno por cada prueba.
    assert_eq!(
        subida["índices de fragmentos"],
        (fragmentos * 3, fragmentos * 3)
    );
}

/// Publicar lo que se acaba de subir ocurre con el turno del grafo: no debe recorrer todo lo que
/// ve quien sube.
#[tokio::test]
async fn publicar_lo_propio_no_recorre_lo_visible() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = con_una_escritura(&b).await;
    let mut admin = b.administrador().await;
    let mut trabajos = Vec::new();
    for vuelta in 0..2 {
        // Las primeras veces, PostgreSQL además prepara los planes.
        for _ in 0..7 {
            let (documento, _) = por_revisar(&b, e.ana_ventas).await;
            confirmar(&c, &sesion(e.ana_ventas), documento, &[e.ventas])
                .await
                .unwrap();
        }
        let (documento, _) = por_revisar(&b, e.ana_ventas).await;
        let publicar = async {
            confirmar(&c, &sesion(e.ana_ventas), documento, &[e.ventas])
                .await
                .unwrap();
        };
        let trabajo = contar_trabajo(&mut admin, &c.bases.app, publicar).await;
        let filas = |tabla: &str| -> i64 {
            let suyos = trabajo
                .iter()
                .filter(|(nombre, _)| nombre.starts_with(tabla));
            suyos.map(|(_, (_, filas, _))| filas).sum()
        };
        trabajos.push(filas("documento"));
        if vuelta == 0 {
            sqlx::query(
                "WITH d AS (INSERT INTO documentos (id, titulo, clase, estado, subido_por)
                            SELECT md5('muchos ' || i)::uuid, 'Otro', 'archivo', 'listo', $1
                            FROM generate_series(1, 2000) i)
                 INSERT INTO documento_areas (documento_id, area_id)
                 SELECT md5('muchos ' || i)::uuid, $2 FROM generate_series(1, 2000) i",
            )
            .bind(e.dueno)
            .bind(e.ventas)
            .execute(&b.propietario)
            .await
            .unwrap();
        }
    }
    assert!(trabajos[1] < trabajos[0] + 50, "{trabajos:?}");
}

/// Lo que llega mientras alguien confirma el documento no se publica sin revisar.
#[tokio::test]
async fn el_grafo_espera_a_quien_confirma() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let (documento, fragmento) = por_revisar(&b, e.ana_ventas).await;
    let mut confirmacion = b.propietario.begin().await.unwrap();
    sqlx::query("UPDATE documentos SET estado = 'listo' WHERE id = $1")
        .bind(documento)
        .execute(&mut *confirmacion)
        .await
        .unwrap();
    let mut tardia = b.bases.escribir_como(e.ana_ventas).await.unwrap();

    let extraccion = un_nodo(fragmento);
    let mut agregar = std::pin::pin!(guardar(&mut tardia, documento, &extraccion));
    let espera = tokio::time::timeout(Duration::from_millis(500), &mut agregar).await;
    assert!(espera.is_err(), "no esperó: {espera:?}");
    confirmacion.commit().await.unwrap();

    assert!(agregar.await.is_err());
}

#[tokio::test]
async fn si_el_grafo_falla_no_queda_la_nota() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    sqlx::query("ALTER TABLE pruebas ADD CHECK (metodo <> 'regla') NOT VALID")
        .execute(&b.propietario)
        .await
        .unwrap();
    let antes = cuantos(&b, "documentos").await;

    let enlace = b"[[dato:a|es|dato:b]]";
    let subida = subir_texto(&c, &sesion(e.ana_ventas), "Nota", enlace, None).await;

    assert!(matches!(subida, Err(ErrorSubida::Base(_))), "{subida:?}");
    assert_eq!(cuantos(&b, "documentos").await, antes);
    assert_eq!(cuantos(&b, "nodo_identificadores").await, 0);
}

// API

#[tokio::test]
async fn la_api_muestra_nodos_y_vecinos() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = b.contexto();
    let documento = nota(&c, e.ana_ventas, "[[proveedor:Aceros|vende|producto:Tubo]]").await;
    let fragmento = fragmento_de(&b, documento, 1).await;
    let [aceros, tubo] = [
        nodo(&b, "entidad:aceros").await,
        nodo(&b, "producto:tubo").await,
    ];
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let leer = async |ruta: String| -> Value {
        let (codigo, cuerpo) = ana.get(&ruta).await;
        assert_eq!(codigo, StatusCode::OK, "{ruta}");
        serde_json::from_str(&cuerpo).unwrap()
    };

    let ficha = leer(format!("/api/nodos/{aceros}")).await;
    let fecha = ficha["menciones"][0]["fecha"].clone();
    assert_eq!(fecha.as_str().unwrap().len(), 10);
    assert_eq!(
        ficha,
        json!({
            "id": aceros,
            "nombre": "Aceros",
            "tipo": "entidad",
            "otros_nombres": [],
            "menciones": [{ "fragmento": fragmento, "titulo": "Nota", "fecha": fecha }],
        })
    );
    let vecino = |nodo: Uuid, nombre: &str, tipo: &str, sentido: &str| {
        json!({ "vecinos": [{
            "nodo": nodo,
            "nombre": nombre,
            "tipo_nodo": tipo,
            "conexion": "vende",
            "sentido": sentido,
            "pruebas": [fragmento],
        }] })
    };
    for consulta in ["", "?tipo=vende", "?tipo="] {
        assert_eq!(
            leer(format!("/api/nodos/{aceros}/vecinos{consulta}")).await,
            vecino(tubo, "Tubo", "producto", "sale")
        );
    }
    assert_eq!(
        leer(format!("/api/nodos/{tubo}/vecinos")).await,
        vecino(aceros, "Aceros", "entidad", "entra")
    );
    assert_eq!(
        leer(format!("/api/nodos/{tubo}/vecinos?tipo=otra")).await,
        json!({ "vecinos": [] })
    );
}

#[tokio::test]
async fn ajeno_igual_a_inexistente() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let no_encontrado = (
        StatusCode::NOT_FOUND,
        r#"{"error":"No se encontró."}"#.to_owned(),
    );

    for id in [
        e.factura.nodo.to_string(),
        e.sueldos.nodo.to_string(),
        // Existe y es suyo, pero no es un nodo.
        e.cotizacion.id.to_string(),
        Uuid::new_v4().to_string(),
        "nada".to_owned(),
    ] {
        for ruta in ["", "/vecinos", "/vecinos?tipo=cita", "/vecinos?tipo=nada"] {
            let respuesta = ana.get(&format!("/api/nodos/{id}{ruta}")).await;
            assert_eq!(respuesta, no_encontrado, "{id}{ruta}");
        }
    }
    let sin_token = Cliente {
        token: "nada".to_owned(),
        ..ana
    };
    for ruta in ["", "/vecinos"] {
        let ruta = format!("/api/nodos/{}{ruta}", e.nodo_comun);
        assert_eq!(sin_token.get(&ruta).await.0, StatusCode::UNAUTHORIZED);
    }
}

/// Usar un nodo que ya existe y crearlo pueden tardar distinto.
#[tokio::test]
async fn subir_responde_en_pasos_de_tiempo() {
    // Con la máquina ocupada, una subida puede tardar más de un segundo.
    const PASO: Duration = Duration::from_secs(2);
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = Contexto {
        paso: PASO,
        ..b.contexto()
    };
    let admin = Administracion::conectar(&b.config).await.unwrap();
    let token = admin
        .crear_token(e.ana_ventas, 1, true)
        .await
        .unwrap()
        .texto;
    let ana = Cliente { contexto: c, token };

    let subir = async |texto: &'static str, codigo: StatusCode| {
        let inicio = Instant::now();
        let obtenido = ana.post("/api/documentos?titulo=Nota", texto).await.0;
        assert_eq!(obtenido, codigo);
        let tardo = inicio.elapsed();
        assert!((PASO..PASO * 2).contains(&tardo), "{texto}: {tardo:?}");
    };
    subir("[[dato:nuevo]]", StatusCode::CREATED).await;
    subir("[[dato:nuevo]] otra", StatusCode::CREATED).await;
    subir("sin nodos", StatusCode::CREATED).await;
    subir("[[dato:nuevo]]", StatusCode::OK).await;
    subir("", StatusCode::UNPROCESSABLE_ENTITY).await;
}

/// Un turno que se soltara antes de la respuesta diría cuánto tardó de verdad. El de todos
/// también: una persona puede tener dos tokens.
#[tokio::test]
async fn el_turno_de_subir_dura_hasta_la_respuesta() {
    const PASO: Duration = Duration::from_secs(2);
    const POCO: Duration = Duration::from_millis(500);
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = Contexto {
        paso: PASO,
        ..b.contexto()
    };
    let admin = Administracion::conectar(&b.config).await.unwrap();
    let mut clientes = Vec::new();
    for sujeto in [e.ana_ventas, e.beto_compras] {
        clientes.push(Cliente {
            contexto: c.clone(),
            token: admin.crear_token(sujeto, 1, true).await.unwrap().texto,
        });
    }
    let [ana, beto] = &clientes[..] else {
        unreachable!()
    };
    let ruta = "/api/documentos?titulo=Nota";

    for se_va in [false, true] {
        let inicio = Instant::now();
        // La de Ana responde a los dos pasos, por sus 150 nodos; la de Beto, a uno.
        let renglon = |i| format!("a{i}@empresa.mx tiene su lugar en la lista {se_va}\n");
        let nodos: String = (0..150).map(renglon).collect();
        let suben = async {
            let ambas = async {
                tokio::join!(
                    ana.post(ruta, nodos),
                    beto.post(ruta, format!("sin nodos {se_va}"))
                )
            };
            if se_va {
                assert!(tokio::time::timeout(PASO / 2, ambas).await.is_err());
            } else {
                let (una, otra) = ambas.await;
                assert_eq!([una.0, otra.0], [StatusCode::CREATED; 2]);
            }
        };
        let entran = async {
            tokio::time::sleep(PASO * 3 / 4).await;
            let (codigo, _) = ana.post(ruta, "").await;
            assert_eq!(codigo, StatusCode::TOO_MANY_REQUESTS, "se va: {se_va}");
            let cuando = async |sujeto| {
                while c.subidas.tomar(sujeto).await.is_none() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                inicio.elapsed()
            };
            let de_todos = cuando(e.luis_ventas).await;
            (de_todos, cuando(e.ana_ventas).await)
        };
        let ((), (de_todos, de_ana)) = tokio::join!(suben, entran);
        // Si el disco se detiene pueden ser más pasos, pero siempre completos.
        for (libre, pasos) in [(de_todos, 1), (de_ana, 2)] {
            let en_el_borde = libre.as_millis() % PASO.as_millis() < POCO.as_millis();
            assert!(
                libre >= PASO * pasos && en_el_borde,
                "se va: {se_va}: {libre:?}"
            );
        }
    }
}

/// Con este paso, guardar un nodo en el grafo dura 2 segundos y centésimas.
const PASO_LENTO: Duration = Duration::from_secs(10);
const UN_NODO: Duration = Duration::from_millis(2061);

/// Si nadie tiene el turno para guardar en el grafo.
async fn grafo_libre(b: &BasePrueba) -> bool {
    sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(x'CE4EB4000003'::bigint)")
        .fetch_one(&b.propietario)
        .await
        .unwrap()
}

/// Hasta que una subida tiene el turno y lo conserva mientras completa su tiempo. Con la
/// computadora ocupada puede tardar en llegar a tomarlo.
async fn con_el_turno_tomado(b: &BasePrueba) {
    let alguien_lo_toma = async {
        while grafo_libre(b).await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), alguien_lo_toma)
        .await
        .expect("nadie tomó el turno");
    tokio::time::sleep(UN_NODO / 4).await;
    assert!(!grafo_libre(b).await, "no esperó con el turno");
}

/// Crear nodos tarda más que usar los que otra área ya tenía. Cuándo aparece la nota, y cuándo
/// puede guardar la siguiente, dirían cuántos había.
#[tokio::test]
async fn la_nota_aparece_cuando_se_cumple_su_tiempo() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = Contexto {
        paso: PASO_LENTO,
        ..con_varias_escrituras(&b).await
    };

    for (sujeto, texto) in [
        (e.beto_compras, "[[dato:x]] nuevo"),
        (e.ana_ventas, "[[dato:x]] existente"),
    ] {
        let antes = cuantos(&b, "documentos").await;
        let inicio = Instant::now();
        let mira = async {
            while grafo_libre(&b).await {
                assert!(inicio.elapsed() < UN_NODO, "nunca lo ocupó");
            }
            while cuantos(&b, "documentos").await == antes {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let aparece = inicio.elapsed();
            while !grafo_libre(&b).await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            [aparece, inicio.elapsed()]
        };
        let (_, tiempos) = tokio::join!(subir(&c, sujeto, None, texto), mira);
        for tiempo in tiempos {
            // Con el disco ocupado puede ser después, pero nunca antes.
            assert!(tiempo >= UN_NODO, "{texto}: {tiempos:?}");
        }
    }
    // Se cuenta desde que le toca: lo que esperó a otra subida no lo acorta.
    let mut otra = b.propietario.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(x'CE4EB4000003'::bigint)")
        .execute(&mut *otra)
        .await
        .unwrap();
    let inicio = Instant::now();
    let espera = UN_NODO / 3;
    let suelta = async {
        tokio::time::sleep(espera).await;
        otra.rollback().await.unwrap();
    };
    tokio::join!(subir(&c, e.ana_ventas, None, "[[dato:x]] después"), suelta);
    let tardo = inicio.elapsed();
    assert!(tardo >= espera + UN_NODO, "{tardo:?}");
    // Sin nodos no hay nada que ocultar. Varias, por si el disco detiene alguna.
    let mut tardaron = Vec::new();
    for i in 0..3 {
        let inicio = Instant::now();
        subir(&c, e.ana_ventas, None, &format!("nada {i}")).await;
        tardaron.push(inicio.elapsed());
    }
    assert!(tardaron.iter().min() < Some(&UN_NODO), "{tardaron:?}");
}

/// Mientras se completa el tiempo no ha quedado nada guardado, y todo se suelta si algo pasa.
#[tokio::test]
async fn si_se_interrumpe_antes_de_su_tiempo_no_queda_nada() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = Contexto {
        paso: PASO_LENTO,
        ..con_varias_escrituras(&b).await
    };
    let admin = Administracion::conectar(&b.config).await.unwrap();
    let ana = Cliente {
        contexto: c.clone(),
        token: admin
            .crear_token(e.ana_ventas, 1, true)
            .await
            .unwrap()
            .texto,
    };
    let guardado = async || {
        let mut filas = Vec::new();
        for tabla in [
            "documentos",
            "versiones",
            "fragmentos",
            "nodos",
            "menciones",
        ] {
            filas.push(cuantos(&b, tabla).await);
        }
        filas
    };
    let antes = guardado().await;
    let quedo_libre = async || {
        let limpio = async {
            while !grafo_libre(&b).await || c.bases.app.num_idle() < c.bases.app.size() as usize {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let un_segundo = Duration::from_secs(1);
        tokio::time::timeout(un_segundo, limpio)
            .await
            .expect("algo siguió ocupado");
        assert_eq!(guardado().await, antes);
    };

    // La tarea se corta, como cuando el programa falla o se apaga.
    let (contexto, sujeto) = (c.clone(), e.ana_ventas);
    let tarea = tokio::spawn(async move { subir(&contexto, sujeto, None, "[[dato:x]]").await });
    con_el_turno_tomado(&b).await;
    tarea.abort();
    assert!(tarea.await.unwrap_err().is_cancelled());
    quedo_libre().await;

    // La base corta la conexión.
    let corta = async {
        con_el_turno_tomado(&b).await;
        sqlx::query(
            "SELECT pg_terminate_backend(pid) FROM pg_locks
             WHERE locktype = 'advisory' AND granted AND objid = 3019898883
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .execute(&mut b.administrador().await)
        .await
        .unwrap();
    };
    let (respuesta, ()) = tokio::join!(ana.post("/api/documentos?titulo=N", "[[dato:x]]"), corta);
    assert_eq!(respuesta.0, StatusCode::SERVICE_UNAVAILABLE);
    assert!(c.subidas.tomar(e.ana_ventas).await.is_some());
    quedo_libre().await;
}

/// Las subidas que esperan ocupan conexiones, pero quedan para lo demás.
#[tokio::test]
async fn dos_subidas_en_espera_dejan_trabajar() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let c = Contexto {
        paso: PASO_LENTO,
        ..con_varias_escrituras(&b).await
    };
    let [ana, dueno] = [sesion(e.ana_ventas), sesion(e.dueno)];
    let (pendiente, _) = por_revisar(&b, e.ana_ventas).await;

    let sube = async |quien, texto| {
        subir(&c, quien, None, texto).await;
        Instant::now()
    };
    let suben = async {
        tokio::join!(
            sube(e.luis_ventas, "[[dato:x]]"),
            sube(e.beto_compras, "[[dato:y]]")
        )
    };
    let trabajan = async {
        con_el_turno_tomado(&b).await;
        let (ventas, compras) = ([e.ventas], [e.compras]);
        // De tres en tres, tantas como conexiones quedan.
        let (a, b, d) = tokio::join!(
            confirmar(&c, &ana, pendiente, &ventas),
            cambiar_areas(&c, &dueno, e.plan.id, &compras),
            a_papelera(&c, &dueno, e.sueldos.id),
        );
        a.and(b).and(d).unwrap();
        restaurar(&c, &dueno, e.sueldos.id).await.unwrap();
        Instant::now()
    };
    let ((una, otra), acabaron) = tokio::join!(suben, trabajan);
    let primera = una.min(otra);
    assert!(acabaron < primera, "{:?} después", acabaron - primera);
}

// Reparto

/// Pedir los vecinos de ese nodo tarda, como con muchos documentos.
async fn vecinos_lentos(b: &BasePrueba, segundos: f64) {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE OR REPLACE FUNCTION vecinos_de_nodo(buscado uuid, relacion text, n integer)
             RETURNS TABLE (
                 vecino uuid, conexion uuid, tipo text, sale boolean, pruebas uuid[], lugar bigint
             )
             LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = public, pg_temp
             AS $$ BEGIN PERFORM pg_sleep({segundos}); END $$"
    )))
    .execute(&b.propietario)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn quien_explora_el_grafo_no_detiene_a_los_demas() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    let nora = persona(&b, "nora_nominas", e.nominas, "lector").await;
    let eva = persona(&b, "eva_ventas", e.ventas, "lector").await;
    vecinos_lentos(&b, 2.5).await;
    let [ana, luis, eva, nora] = clientes(&mut b, [e.ana_ventas, e.luis_ventas, eva, nora]).await;
    abrir_conexiones(&ana, e.ana_ventas).await;
    let ruta = format!("/api/nodos/{}/vecinos", e.nodo_comun);

    let exploran = join_all([&ana, &luis, &eva].map(async |quien| {
        let cuatro = || join_all((0..4).map(|_| quien.get(&ruta)));
        [cuatro().await, cuatro().await].concat()
    }));
    let trabaja = async {
        let mut tardaron = Vec::new();
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            for ruta in [
                format!("/api/fragmentos/{}", e.sueldos.fragmento),
                "/api/buscar?q=sueldos".to_owned(),
                "/salud".to_owned(),
            ] {
                let inicio = Instant::now();
                let (codigo, cuerpo) = nora.get(&ruta).await;
                assert_eq!(codigo, StatusCode::OK, "{ruta}: {cuerpo}");
                tardaron.push(inicio.elapsed());
            }
        }
        tardaron.into_iter().max().unwrap()
    };
    let (respuestas, tardo) = tokio::join!(exploran, trabaja);

    println!("lo más que esperó Nora: {tardo:.1?}");
    assert!(tardo < Duration::from_secs(1), "{tardo:?}");
    let lleno = (
        StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":"Hay demasiadas consultas a la vez. Intenta de nuevo en un segundo."}"#,
    );
    let respuestas = respuestas.concat();
    let (bien, rechazadas): (Vec<_>, Vec<_>) = respuestas
        .iter()
        .map(|(codigo, cuerpo)| (*codigo, cuerpo.as_str()))
        .partition(|(codigo, _)| *codigo == StatusCode::OK);
    assert!(bien.len() >= 3, "{}", bien.len());
    assert!(rechazadas.iter().all(|r| *r == lleno), "{rechazadas:?}");
}

/// Irse no sirve para saltarse el límite.
#[tokio::test]
async fn el_turno_se_libera_cuando_la_base_termina() {
    let mut b = base_de_prueba().await;
    let e = empresa(&b).await;
    // Más de lo que se espera abajo y menos de lo que se espera un turno.
    vecinos_lentos(&b, 0.7).await;
    let [ana] = clientes(&mut b, [e.ana_ventas]).await;
    let c = &ana.contexto;
    let suya = sesion(e.ana_ventas);
    let dos = async {
        tokio::join!(
            vecinos(c, &suya, e.nodo_comun, None),
            vecinos(c, &suya, e.nodo_comun, None)
        )
    };
    // Irse antes de que la base empiece sí deja libres los lugares.
    let mut administrador = b.administrador().await;
    let empiezan = async {
        loop {
            let en_curso: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event = 'PgSleep'",
            )
            .fetch_one(&mut administrador)
            .await
            .unwrap();
            if en_curso == 2 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        biased;
        () = empiezan => {}
        _ = dos => panic!("terminaron antes de irse"),
    }

    let un_poco = Duration::from_millis(300);
    let mut tercera = std::pin::pin!(c.lecturas.tomar(e.ana_ventas, Lectura::Grafo));
    let espera = tokio::time::timeout(un_poco, &mut tercera).await;
    assert!(espera.is_err(), "quedó libre antes de tiempo");
    assert!(tercera.await.is_some());
}

/// Quien no encuentra lugar sabe cuándo volver.
#[tokio::test]
async fn sin_lugar_para_leer_se_avisa() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ana = Cliente::nuevo(&b, e.ana_ventas).await;
    let otros = (0..7).map(|_| ana.contexto.lecturas.tomar(Uuid::new_v4(), Lectura::Otra));
    let turnos = join_all(otros).await;
    assert!(turnos.iter().all(Option::is_some));

    for ruta in [
        "/api/buscar?q=norte".to_owned(),
        "/api/buscar?q=".to_owned(),
        format!("/api/fragmentos/{}", e.cotizacion.fragmento),
        format!("/api/nodos/{}", e.nodo_comun),
        format!("/api/nodos/{}/vecinos", e.nodo_comun),
    ] {
        let inicio = Instant::now();
        let respuesta = ana.peticion(&ruta).await;
        assert_eq!(respuesta.status(), StatusCode::TOO_MANY_REQUESTS, "{ruta}");
        assert_eq!(respuesta.headers()[header::RETRY_AFTER], "1");
        let tardo = inicio.elapsed();
        let esperado = Duration::from_secs(1)..Duration::from_millis(1700);
        assert!(esperado.contains(&tardo), "{ruta}: {tardo:?}");
    }
    // La salud del servidor y los tokens no dependen de esos lugares.
    assert_eq!(ana.get("/salud").await.0, StatusCode::OK);
    drop(turnos);
    assert_eq!(ana.get("/api/buscar?q=norte").await.0, StatusCode::OK);
}
