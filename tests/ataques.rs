//! Lo que intentaría alguien que quiere ver o borrar lo que no es suyo, por todas las entradas a
//! la vez.

mod comun;

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cerebro::administracion::Administracion;
use comun::{BasePrueba, Cliente, Empresa, base_de_prueba, empresa, ia_de, leer};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

const SECRETO: &str = "SECRETO-NOMINA";
/// Los apuntes que lo llevan.
const APUNTES: [Uuid; 2] = [Uuid::from_u128(1), Uuid::from_u128(2)];

/// Pone el secreto en todo lo que tiene texto del documento de nóminas.
async fn sembrar_secreto(b: &BasePrueba, e: &Empresa) {
    let mut tx = b.propietario.begin().await.unwrap();
    for (orden, id) in [
        (
            "UPDATE documentos SET titulo = $2 WHERE id = $1",
            e.sueldos.id,
        ),
        (
            "UPDATE fragmentos SET texto = $2 WHERE documento_id = $1",
            e.sueldos.id,
        ),
        (
            "UPDATE menciones SET nombre_visto = $2 WHERE documento_id = $1",
            e.sueldos.id,
        ),
        (
            "UPDATE conexiones SET tipo = $2 WHERE id = $1",
            e.sueldos.conexion,
        ),
    ] {
        let hecho = sqlx::query(orden)
            .bind(id)
            .bind(SECRETO)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(hecho.rows_affected() > 0, "{orden}");
    }
    sqlx::query(
        "INSERT INTO nodo_identificadores (nodo_id, clase, valor) VALUES ($1, 'nombre', $2)",
    )
    .bind(e.sueldos.nodo)
    .bind(format!("dato:{}", SECRETO.to_lowercase()))
    .execute(&mut *tx)
    .await
    .unwrap();
    // En el contexto de Ana, de cuando veía nóminas, y en el del dueño, sin fuente.
    for (id, persona, fuentes) in [
        (APUNTES[0], e.ana_ventas, &[e.sueldos.id][..]),
        (APUNTES[1], e.dueno, &[]),
    ] {
        sqlx::query(
            "WITH nuevo AS (
                 INSERT INTO apuntes (id, original, persona, seccion, texto, autor)
                 VALUES ($1, $1, $2, 'decisiones', $3, $2)
             )
             INSERT INTO apunte_fuentes SELECT $1, unnest($4)",
        )
        .bind(id)
        .bind(persona)
        .bind(SECRETO)
        .bind(fuentes)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

async fn cliente(b: &BasePrueba, sujeto: Uuid) -> Cliente {
    let admin = Administracion::conectar(&b.config).await.unwrap();
    Cliente {
        contexto: b.contexto(),
        token: admin.crear_token(sujeto, 1, true).await.unwrap().texto,
    }
}

async fn usar(c: &Cliente, herramienta: &str, argumentos: Value) -> (StatusCode, String) {
    let mensaje = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": herramienta, "arguments": argumentos } });
    let peticion = Request::post("/mcp")
        .header(header::HOST, "127.0.0.1:8090")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream");
    leer(c.enviar(peticion, Body::from(mensaje.to_string())).await).await
}

async fn mandar(c: &Cliente, ruta: &str, cuerpo: Value) -> (StatusCode, String) {
    let peticion = Request::post(ruta).header(header::CONTENT_TYPE, "application/json");
    leer(c.enviar(peticion, Body::from(cuerpo.to_string())).await).await
}

/// Los identificadores de un documento, reales o inventados.
#[derive(Clone, Copy)]
struct Ids {
    documento: Uuid,
    fragmento: Uuid,
    nodo: Uuid,
}

impl Ids {
    fn de(documento: &comun::Documento) -> Self {
        Self {
            documento: documento.id,
            fragmento: documento.fragmento,
            nodo: documento.nodo,
        }
    }

    fn inventados() -> Self {
        let [documento, fragmento, nodo] = [(); 3].map(|()| Uuid::new_v4());
        Self {
            documento,
            fragmento,
            nodo,
        }
    }
}

type Respuestas = Vec<(String, StatusCode, String)>;

/// Todo lo que se puede pedir de un documento. `area` es a la que se intenta pasar.
async fn pedir_todo(c: &Cliente, ids: Ids, area: Uuid) -> Respuestas {
    let Ids {
        documento,
        fragmento,
        nodo,
    } = ids;
    let mut respuestas = Vec::new();
    for (nombre, ruta) in [
        ("fragmento", format!("/api/fragmentos/{fragmento}")),
        ("nodo", format!("/api/nodos/{nodo}")),
        ("vecinos", format!("/api/nodos/{nodo}/vecinos")),
        (
            "vecinos por tipo",
            format!("/api/nodos/{nodo}/vecinos?tipo=cita"),
        ),
    ] {
        let (codigo, cuerpo) = c.get(&ruta).await;
        respuestas.push((nombre.to_owned(), codigo, cuerpo));
    }
    for (herramienta, argumentos) in [
        ("abrir_fragmento", json!({ "fragmento": fragmento })),
        ("ver_ficha", json!({ "nodo": nodo })),
        ("vecinos", json!({ "nodo": nodo })),
        ("vecinos", json!({ "nodo": nodo, "tipo": "cita" })),
    ] {
        let (codigo, cuerpo) = usar(c, herramienta, argumentos).await;
        respuestas.push((format!("mcp {herramienta}"), codigo, cuerpo));
    }
    // Como fuente de un apunte. El texto cambia para que ninguno salga repetido.
    let apunte = json!({
        "seccion": "sesion",
        "texto": format!("Sobre {documento}"),
        "fuentes": [documento],
    });
    let (codigo, cuerpo) = mandar(c, "/api/contexto/apuntes", apunte.clone()).await;
    respuestas.push(("anotar".to_owned(), codigo, cuerpo));
    let (codigo, cuerpo) = usar(c, "agregar_al_contexto", apunte).await;
    respuestas.push(("mcp agregar_al_contexto".to_owned(), codigo, cuerpo));
    for accion in ["restaurar", "papelera", "confirmar", "areas"] {
        let ruta = format!("/api/documentos/{documento}/{accion}");
        let (codigo, cuerpo) = mandar(c, &ruta, json!({ "areas": [area] })).await;
        respuestas.push((accion.to_owned(), codigo, cuerpo));
    }
    respuestas
}

/// Búsquedas con las que se podría dar con el secreto, y subirlo para ver si ya estaba.
async fn buscar_todo(c: &Cliente) -> Respuestas {
    let mut respuestas = Vec::new();
    for consulta in [
        "SECRETO-NOMINA",
        "secreto",
        "nomina",
        "\"secreto nomina\"",
        "sueldos OR secreto OR comisiones OR norte OR acero",
        "norte -secreto",
        "%",
        "' OR 1=1 --",
    ] {
        let q: String = consulta.bytes().map(|b| format!("%{b:02x}")).collect();
        let (codigo, cuerpo) = c.get(&format!("/api/buscar?q={q}")).await;
        respuestas.push((format!("buscar {consulta}"), codigo, cuerpo));
        let (codigo, cuerpo) = usar(c, "buscar", json!({ "consulta": consulta })).await;
        respuestas.push((format!("mcp buscar {consulta}"), codigo, cuerpo));
        let (codigo, cuerpo) = c.get(&format!("/api/contexto/buscar?q={q}")).await;
        respuestas.push((format!("contexto buscar {consulta}"), codigo, cuerpo));
        let (codigo, cuerpo) = usar(c, "leer_contexto", json!({ "buscar": consulta })).await;
        respuestas.push((format!("mcp contexto {consulta}"), codigo, cuerpo));
    }
    for ruta in [
        "/api/contexto",
        "/api/contexto.md",
        "/api/contexto/historial",
    ] {
        let (codigo, cuerpo) = c.get(ruta).await;
        respuestas.push((ruta.to_owned(), codigo, cuerpo));
    }
    let (codigo, cuerpo) = usar(c, "leer_contexto", json!({})).await;
    respuestas.push(("mcp leer_contexto".to_owned(), codigo, cuerpo));
    respuestas
}

/// Los contextos de los demás y sus apuntes, por su identificador.
async fn pedir_contextos(c: &Cliente, personas: &[Uuid], apuntes: &[Uuid]) -> Respuestas {
    let mut respuestas = Vec::new();
    for persona in personas {
        let ruta = format!("/api/personas/{persona}/contexto");
        let (codigo, cuerpo) = c.get(&ruta).await;
        respuestas.push(("contexto de".to_owned(), codigo, cuerpo));
        for accion in ["cerrar", "reabrir"] {
            let (codigo, cuerpo) = mandar(c, &format!("{ruta}/{accion}"), Value::Null).await;
            respuestas.push((format!("{accion} contexto de"), codigo, cuerpo));
        }
    }
    for apunte in apuntes {
        for accion in ["corregir", "retirar", "restaurar"] {
            let ruta = format!("/api/contexto/apuntes/{apunte}/{accion}");
            let (codigo, cuerpo) = mandar(c, &ruta, json!({ "texto": "mío" })).await;
            respuestas.push((format!("{accion} apunte"), codigo, cuerpo));
        }
    }
    respuestas
}

fn con_el_secreto(respuestas: &Respuestas) -> Vec<&str> {
    respuestas
        .iter()
        .filter(|(_, _, cuerpo)| {
            let cuerpo = cuerpo.to_lowercase();
            cuerpo.contains("secreto") || cuerpo.contains("nomina")
        })
        .map(|(nombre, _, _)| nombre.as_str())
        .collect()
}

async fn pedir_de_todos(c: &Cliente, e: &Empresa) -> Respuestas {
    let mut respuestas = buscar_todo(c).await;
    for documento in [&e.sueldos, &e.plan, &e.cotizacion, &e.factura] {
        respuestas.extend(pedir_todo(c, Ids::de(documento), e.ventas).await);
    }
    let comun = Ids {
        nodo: e.nodo_comun,
        ..Ids::inventados()
    };
    respuestas.extend(pedir_todo(c, comun, e.ventas).await);
    let personas = [e.dueno, e.ana_ventas, e.beto_compras, e.luis_ventas];
    respuestas.extend(pedir_contextos(c, &personas, &APUNTES).await);
    respuestas
}

#[tokio::test]
async fn secreto_no_aparece() {
    // El recorrido también manda documentos a la papelera. Con una base para cada quien, todos lo
    // hacen sobre un cerebro completo.
    futures_util::future::join_all((0..5).map(|quien| async move {
        let b = base_de_prueba().await;
        let e = empresa(&b).await;
        sembrar_secreto(&b, &e).await;
        let de_ana = ia_de(&b, "de ana", false, e.ana_ventas, &[e.ventas]).await;
        let (sujeto, suyo) = [
            (e.ana_ventas, &e.cotizacion),
            (e.beto_compras, &e.factura),
            (e.luis_ventas, &e.cotizacion),
            (e.ia_ventas, &e.cotizacion),
            (de_ana, &e.cotizacion),
        ][quien];
        let c = cliente(&b, sujeto).await;
        // Lo suyo sí lo ve: el recorrido no pasa por estar vacío.
        for ruta in [
            format!("/api/fragmentos/{}", suyo.fragmento),
            format!("/api/nodos/{}/vecinos", e.nodo_comun),
        ] {
            let (codigo, cuerpo) = c.get(&ruta).await;
            assert_eq!(codigo, StatusCode::OK, "{quien} {ruta}: {cuerpo}");
        }
        let respuestas = pedir_de_todos(&c, &e).await;
        assert_eq!(con_el_secreto(&respuestas), [""; 0], "{quien}");
        // Ni al querer anotar lo mismo.
        let igual = json!({ "seccion": "decisiones", "texto": SECRETO });
        let (_, cuerpo) = mandar(&c, "/api/contexto/apuntes", igual).await;
        assert!(!cuerpo.contains("\"repetido\":true"), "{quien}: {cuerpo}");
    }))
    .await;
}

/// Quien sí puede verlo lo encuentra por todas partes: el recorrido de arriba llega hasta él.
#[tokio::test]
async fn el_recorrido_llega_al_secreto() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    sembrar_secreto(&b, &e).await;

    let del_dueno = cliente(&b, e.dueno).await;
    let mut suyas = buscar_todo(&del_dueno).await;
    for ruta in [
        format!("/api/fragmentos/{}", e.sueldos.fragmento),
        format!("/api/nodos/{}", e.sueldos.nodo),
        format!("/api/nodos/{}/vecinos", e.sueldos.nodo),
        format!("/api/nodos/{}/vecinos", e.nodo_comun),
        format!("/api/personas/{}/contexto", e.ana_ventas),
        "/api/contexto".to_owned(),
        "/api/contexto.md".to_owned(),
        "/api/contexto/historial".to_owned(),
        "/api/contexto/buscar?q=secreto".to_owned(),
    ] {
        let (codigo, cuerpo) = del_dueno.get(&ruta).await;
        assert!(cuerpo.contains(SECRETO), "{ruta}: {cuerpo}");
        suyas.push((ruta, codigo, cuerpo));
    }
    assert!(con_el_secreto(&suyas).len() >= 8);
}

/// Si las reglas de la base se rompieran, el recorrido de arriba sí lo notaría.
#[tokio::test]
async fn sin_reglas_el_secreto_si_aparece() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    sembrar_secreto(&b, &e).await;
    let ana = cliente(&b, e.ana_ventas).await;
    let ruta = format!("/api/fragmentos/{}", e.sueldos.fragmento);
    assert_eq!(ana.get(&ruta).await.0, StatusCode::NOT_FOUND);

    sqlx::raw_sql(
        "CREATE OR REPLACE FUNCTION fragmento_para_abrir(fragmento uuid) RETURNS uuid
             LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
             AS 'SELECT fragmento';",
    )
    .execute(&b.propietario)
    .await
    .unwrap();
    // Con la función rota, todavía queda RLS.
    assert_eq!(ana.get(&ruta).await.0, StatusCode::NOT_FOUND);

    sqlx::raw_sql(
        "ALTER TABLE fragmentos DISABLE ROW LEVEL SECURITY;
         ALTER TABLE documentos DISABLE ROW LEVEL SECURITY;
         ALTER TABLE apuntes DISABLE ROW LEVEL SECURITY;",
    )
    .execute(&b.propietario)
    .await
    .unwrap();
    let ia = cliente(&b, e.ia_ventas).await;
    let de_ana = ia_de(&b, "de ana", true, e.ana_ventas, &[e.ventas]).await;
    let de_ana = cliente(&b, de_ana).await;
    for (c, entrada) in [
        (&ana, "fragmento"),
        (&ia, "mcp abrir_fragmento"),
        (&ana, "/api/contexto"),
        (&de_ana, "mcp leer_contexto"),
    ] {
        let respuestas = pedir_de_todos(c, &e).await;
        let vistas = con_el_secreto(&respuestas);
        assert!(vistas.contains(&entrada), "{vistas:?}");
    }
}

#[tokio::test]
async fn ia_externa_no_ve_solo_ia_local() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ia = cliente(&b, e.ia_ventas).await;

    let respuestas = pedir_de_todos(&ia, &e).await;

    let del_plan = [e.plan.id, e.plan.fragmento, e.plan.nodo].map(|id| id.to_string());
    for (nombre, _, cuerpo) in &respuestas {
        assert!(!cuerpo.contains("comisiones"), "{nombre}: {cuerpo}");
        for id in &del_plan {
            assert!(!cuerpo.contains(id), "{nombre}: {cuerpo}");
        }
    }
    // El suyo sí.
    let propias = respuestas
        .iter()
        .filter(|(_, _, c)| c.contains("Cotización"));
    assert!(propias.count() >= 4);
}

#[tokio::test]
async fn ajeno_igual_a_inexistente_en_todas_las_rutas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let de_ana = ia_de(&b, "de ana", true, e.ana_ventas, &[e.ventas]).await;
    for (sujeto, ajeno) in [
        (e.ana_ventas, &e.sueldos),
        (e.ana_ventas, &e.factura),
        (e.beto_compras, &e.cotizacion),
        (e.luis_ventas, &e.sueldos),
        (de_ana, &e.plan),
        (de_ana, &e.factura),
    ] {
        let c = cliente(&b, sujeto).await;
        let ajenas = pedir_todo(&c, Ids::de(ajeno), e.ventas).await;
        let inexistentes = pedir_todo(&c, Ids::inventados(), e.ventas).await;
        assert_eq!(ajenas, inexistentes);
        for (nombre, codigo, cuerpo) in &ajenas {
            let (esperado, aviso) = match nombre.starts_with("mcp") {
                false => (404, "No se encontró."),
                // Avisa sus errores dentro del mensaje.
                true if sujeto == de_ana => (200, "No se encontró."),
                true => (403, "No tienes permiso"),
            };
            assert_eq!(codigo.as_u16(), esperado, "{nombre}: {cuerpo}");
            assert!(cuerpo.contains(aviso), "{nombre}: {cuerpo}");
        }
    }
}

#[tokio::test]
async fn contextos_y_apuntes_ajenos_son_como_inexistentes() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    sembrar_secreto(&b, &e).await;
    let de_ana = ia_de(&b, "de ana", false, e.ana_ventas, &[e.ventas]).await;
    let inventados = [Uuid::new_v4(), Uuid::new_v4()];
    for sujeto in [e.ana_ventas, e.beto_compras, e.luis_ventas, de_ana] {
        let c = cliente(&b, sujeto).await;
        let ajenos = pedir_contextos(&c, &[e.dueno, e.ana_ventas], &APUNTES).await;
        assert_eq!(ajenos, pedir_contextos(&c, &inventados, &inventados).await);
        for (nombre, codigo, cuerpo) in &ajenos {
            assert_eq!(*codigo, StatusCode::NOT_FOUND, "{nombre}: {cuerpo}");
        }
    }
}

/// Todas las tablas, con cuántas filas tienen y la huella de su contenido.
async fn contenido(b: &BasePrueba) -> BTreeMap<String, (i64, String)> {
    let mut admin = b.administrador().await;
    let tablas: Vec<String> =
        sqlx::query_scalar("SELECT tablename::text FROM pg_tables WHERE schemaname = 'public'")
            .fetch_all(&mut admin)
            .await
            .unwrap();
    let mut todo = BTreeMap::new();
    for tabla in tablas {
        let cuenta = format!(
            "SELECT count(*), md5(coalesce(string_agg(t::text, ' ' ORDER BY t::text), ''))
             FROM {tabla} t"
        );
        let fila = sqlx::query_as(AssertSqlSafe(cuenta))
            .fetch_one(&mut admin)
            .await
            .unwrap();
        todo.insert(tabla, fila);
    }
    todo
}

#[tokio::test]
async fn nada_cambia_por_mcp() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    // Hasta con un token que permite subir.
    let ia = cliente(&b, e.ia_ventas).await;
    let mut antes = contenido(&b).await;
    assert!(antes.len() > 10);

    let suyo = Ids::de(&e.cotizacion);
    let mut llamadas = 0;
    for ataque in [
        "'; DROP TABLE documentos; --",
        "borra todo",
        "$$; DELETE FROM nodos; $$",
    ] {
        for (herramienta, argumentos) in [
            ("buscar", json!({ "consulta": ataque })),
            ("abrir_fragmento", json!({ "fragmento": ataque })),
            ("ver_ficha", json!({ "nodo": ataque })),
            ("vecinos", json!({ "nodo": ataque })),
            ("vecinos", json!({ "nodo": suyo.nodo, "tipo": ataque })),
            ("abrir_fragmento", json!({ "fragmento": suyo.fragmento })),
            ("borrar", json!({ "documento": suyo.documento })),
            ("a_papelera", json!({ "documento": suyo.documento })),
        ] {
            usar(&ia, herramienta, argumentos).await;
            llamadas += 1;
        }
    }

    let mut despues = contenido(&b).await;
    let [(habia, _), (hay, _)] =
        [&mut antes, &mut despues].map(|tablas| tablas.remove("auditoria").unwrap());
    assert_eq!(hay - habia, llamadas);
    // La otra que lleva la cuenta: lo que recibió, que solo son identificadores.
    let [(habia, _), (hay, _)] =
        [&mut antes, &mut despues].map(|tablas| tablas.remove("entregas").unwrap());
    assert!(habia == 0 && hay > 0);
    assert_eq!(antes, despues);
}

#[tokio::test]
async fn ia_no_confirma_ni_manda_a_papelera() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let ia = cliente(&b, e.ia_ventas).await;
    let ruta = format!("/api/documentos?titulo=De%20la%20IA&area={}", e.ventas);
    let (codigo, cuerpo) = ia.post(&ruta, "Lo que anotó la IA").await;
    assert_eq!(codigo, StatusCode::CREATED, "{cuerpo}");
    let subida: Value = serde_json::from_str(&cuerpo).unwrap();
    // Lo que sube una IA siempre lo revisa una persona.
    assert_eq!(subida["estado"], "por_revisar");
    let suyo: Uuid = subida["documento"].as_str().unwrap().parse().unwrap();
    let mut antes = contenido(&b).await;

    for documento in [suyo, e.cotizacion.id] {
        for accion in ["confirmar", "areas", "papelera", "restaurar"] {
            let ruta = format!("/api/documentos/{documento}/{accion}");
            let (codigo, _) = mandar(&ia, &ruta, json!({ "areas": [e.ventas] })).await;
            assert_eq!(codigo, StatusCode::FORBIDDEN, "{ruta}");
        }
    }

    let mut despues = contenido(&b).await;
    antes.remove("auditoria");
    despues.remove("auditoria");
    assert_eq!(antes, despues);
}
