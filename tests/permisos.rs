//! Cada quien ve solo su subcerebro y nadie escribe de más, comprobado en la base.

mod comun;

use std::collections::BTreeSet;
use std::time::Duration;

use cerebro::config::Usuario;
use cerebro::db::Bases;
use comun::{BasePrueba, Documento, base_de_prueba, dar_area, empresa, ia, ia_de};
use sqlx::{AssertSqlSafe, Connection as _, PgConnection, PgPool};
use uuid::Uuid;

/// Lo que da PostgreSQL cuando falta un permiso o una política rechaza la fila.
const SIN_PERMISO: &str = "42501";

async fn titulos(b: &BasePrueba, sujeto: Uuid) -> Vec<String> {
    let mut tx = b.bases.leer_como(sujeto).await.unwrap();
    sqlx::query_scalar("SELECT titulo FROM documentos ORDER BY titulo")
        .fetch_all(&mut *tx)
        .await
        .unwrap()
}

async fn titulos_sin_sujeto(b: &BasePrueba) -> Vec<String> {
    sqlx::query_scalar("SELECT titulo FROM documentos")
        .fetch_all(&b.bases.lector)
        .await
        .unwrap()
}

/// Los valores distintos de una columna, tal como los ve ese sujeto.
async fn ve(b: &BasePrueba, sujeto: Uuid, columna: &str, tabla: &str) -> BTreeSet<Uuid> {
    let mut tx = b.bases.leer_como(sujeto).await.unwrap();
    let consulta = format!("SELECT DISTINCT {columna} FROM {tabla}");
    sqlx::query_scalar(AssertSqlSafe(consulta))
        .fetch_all(&mut *tx)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

async fn cambiar_estado(b: &BasePrueba, documento: Uuid, estado: &str) {
    let cambio = sqlx::query("UPDATE documentos SET estado = $2 WHERE id = $1")
        .bind(documento)
        .bind(estado)
        .execute(&b.propietario)
        .await
        .unwrap();
    assert_eq!(cambio.rows_affected(), 1);
}

fn codigo<T>(resultado: sqlx::Result<T>) -> Option<String> {
    codigo_de(&resultado)
}

fn codigo_de<T>(resultado: &sqlx::Result<T>) -> Option<String> {
    let error = resultado.as_ref().err()?;
    Some(error.as_database_error()?.code()?.into_owned())
}

#[tokio::test]
async fn cada_quien_ve_solo_su_subcerebro() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    assert_eq!(
        titulos(&b, e.ana_ventas).await,
        ["Cotización Norte", "Plan de comisiones"]
    );
    assert_eq!(
        titulos(&b, e.luis_ventas).await,
        ["Cotización Norte", "Plan de comisiones"]
    );
    assert_eq!(titulos(&b, e.ia_ventas).await, ["Cotización Norte"]);
    assert_eq!(titulos(&b, e.beto_compras).await, ["Factura Acero"]);
    assert_eq!(titulos(&b, e.dueno).await.len(), 4);
    assert!(titulos(&b, Uuid::new_v4()).await.is_empty());
    assert!(titulos_sin_sujeto(&b).await.is_empty());
}

#[tokio::test]
async fn solo_una_ia_local_ve_areas_de_solo_ia_local() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let externa = ia(&b, "externa", true, &[e.ventas, e.nominas]).await;
    let local = ia(&b, "local", false, &[e.ventas, e.nominas]).await;

    assert_eq!(titulos(&b, externa).await, ["Cotización Norte"]);
    assert_eq!(
        titulos(&b, local).await,
        ["Cotización Norte", "Plan de comisiones", "Sueldos"]
    );
}

#[tokio::test]
async fn una_ia_externa_no_ve_ni_lo_suyo_si_es_solo_ia_local() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let nota = subir_nota(&b.bases, e.ia_ventas).await.unwrap();
    assert!(
        ve(&b, e.ia_ventas, "id", "documentos")
            .await
            .contains(&nota)
    );

    sqlx::query("INSERT INTO documento_areas (documento_id, area_id) VALUES ($1, $2)")
        .bind(nota)
        .bind(e.nominas)
        .execute(&b.propietario)
        .await
        .unwrap();

    assert_eq!(titulos(&b, e.ia_ventas).await, ["Cotización Norte"]);
    let mut tx = b.bases.escribir_como(e.ia_ventas).await.unwrap();
    let agregar = insertar_version(&mut tx, nota).await;
    assert_eq!(codigo(agregar).as_deref(), Some(SIN_PERMISO));
}

/// El contenido y el grafo no muestran nada de un documento que no se puede ver.
#[tokio::test]
async fn todo_hereda_el_permiso_del_documento() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let casos: [(Uuid, &[&Documento]); 5] = [
        (e.ana_ventas, &[&e.cotizacion, &e.plan]),
        (e.ia_ventas, &[&e.cotizacion]),
        (e.beto_compras, &[&e.factura]),
        (e.dueno, &[&e.cotizacion, &e.factura, &e.sueldos, &e.plan]),
        (Uuid::new_v4(), &[]),
    ];

    for (sujeto, visibles) in casos {
        let ids: BTreeSet<Uuid> = visibles.iter().map(|d| d.id).collect();
        for tabla in ["versiones", "fragmentos", "menciones", "pruebas"] {
            assert_eq!(ve(&b, sujeto, "documento_id", tabla).await, ids, "{tabla}");
        }
        assert_eq!(ve(&b, sujeto, "id", "documentos").await, ids);

        // El nodo y la conexión comunes están en los cuatro documentos.
        let comunes = |comun| (!visibles.is_empty()).then_some(comun);
        let nodos = visibles.iter().map(|d| d.nodo).chain(comunes(e.nodo_comun));
        assert_eq!(ve(&b, sujeto, "id", "nodos").await, nodos.collect());
        let conexiones = visibles
            .iter()
            .map(|d| d.conexion)
            .chain(comunes(e.conexion_comun));
        assert_eq!(
            ve(&b, sujeto, "id", "conexiones").await,
            conexiones.collect()
        );
    }
}

#[tokio::test]
async fn por_revisar_solo_autor_y_dueno() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    cambiar_estado(&b, e.cotizacion.id, "por_revisar").await;

    for (sujeto, lo_ve) in [
        (e.ana_ventas, true),
        (e.dueno, true),
        (e.luis_ventas, false),
        (e.ia_ventas, false),
        (e.beto_compras, false),
    ] {
        let documentos = ve(&b, sujeto, "id", "documentos").await;
        assert_eq!(documentos.contains(&e.cotizacion.id), lo_ve);
        let fragmentos = ve(&b, sujeto, "id", "fragmentos").await;
        assert_eq!(fragmentos.contains(&e.cotizacion.fragmento), lo_ve);
    }
}

#[tokio::test]
async fn papelera_solo_dueno() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    cambiar_estado(&b, e.cotizacion.id, "papelera").await;

    assert_eq!(titulos(&b, e.ana_ventas).await, ["Plan de comisiones"]);
    assert!(titulos(&b, e.ia_ventas).await.is_empty());
    assert_eq!(titulos(&b, e.dueno).await.len(), 4);
    assert!(ve(&b, e.ia_ventas, "id", "nodos").await.is_empty());
}

#[tokio::test]
async fn lector_no_puede_escribir() {
    let b = base_de_prueba().await;

    rechaza_en_todas_las_tablas(
        &b,
        &b.bases.lector,
        &["INSERT", "UPDATE", "DELETE", "TRUNCATE"],
    )
    .await;
}

#[tokio::test]
async fn app_no_borra_ni_actualiza() {
    let b = base_de_prueba().await;

    rechaza_en_todas_las_tablas(&b, &b.bases.app, &["UPDATE", "DELETE", "TRUNCATE"]).await;
}

/// Toma las tablas del catálogo para cubrir también las que se agreguen después.
async fn rechaza_en_todas_las_tablas(b: &BasePrueba, reserva: &PgPool, acciones: &[&str]) {
    let tablas: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.relname::text, a.attname::text
         FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = 1
         WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p')",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap();
    assert!(tablas.len() >= 13, "solo se encontraron {tablas:?}");

    for (tabla, columna) in &tablas {
        for accion in acciones {
            let orden = match *accion {
                "INSERT" => format!("INSERT INTO {tabla} DEFAULT VALUES"),
                "UPDATE" => format!("UPDATE {tabla} SET {columna} = NULL"),
                "DELETE" => format!("DELETE FROM {tabla}"),
                "TRUNCATE" => format!("TRUNCATE {tabla}"),
                otra => panic!("acción desconocida: {otra}"),
            };
            let resultado = sqlx::query(AssertSqlSafe(orden.clone()))
                .execute(reserva)
                .await;
            assert_eq!(codigo(resultado).as_deref(), Some(SIN_PERMISO), "{orden}");
        }
    }
}

#[tokio::test]
async fn app_no_se_da_permisos() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    for sujeto in [e.ana_ventas, e.ia_ventas, e.dueno] {
        for tabla in [
            "sujetos",
            "sujeto_areas",
            "tokens",
            "areas",
            "documento_areas",
            "nodos",
            "conexiones",
            "menciones",
            "pruebas",
            "nodo_identificadores",
            "auditoria",
        ] {
            let mut tx = b.bases.escribir_como(sujeto).await.unwrap();
            let orden = format!("INSERT INTO {tabla} DEFAULT VALUES");
            let resultado = sqlx::query(AssertSqlSafe(orden)).execute(&mut *tx).await;
            assert_eq!(codigo(resultado).as_deref(), Some(SIN_PERMISO), "{tabla}");
        }
    }
}

/// Los permisos de cada usuario son exactamente los del plan, también por columna.
#[tokio::test]
async fn cada_usuario_tiene_solo_sus_concesiones() {
    let b = base_de_prueba().await;

    let concesiones: Vec<String> = sqlx::query_scalar(
        "SELECT format('%s %s %s', rol, c.relname, string_agg(
                    CASE WHEN has_table_privilege(rol, c.oid, p) THEN p
                         ELSE format('%s(%s)', p, (
                             SELECT string_agg(a.attname, ',' ORDER BY a.attnum) FROM pg_attribute a
                             WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
                               AND has_column_privilege(rol, c.oid, a.attnum, p)))
                    END, ' ' ORDER BY p))
         FROM unnest(ARRAY['cerebro_app', 'cerebro_auditor', 'cerebro_gestor', 'cerebro_lector',
                           'cerebro_obrero'])
                  AS rol,
              pg_class c,
              unnest(ARRAY['DELETE', 'INSERT', 'MAINTAIN', 'REFERENCES', 'SELECT', 'TRIGGER',
                           'TRUNCATE', 'UPDATE']) AS p
         WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
           AND (has_table_privilege(rol, c.oid, p)
                OR p IN ('INSERT', 'REFERENCES', 'SELECT', 'UPDATE')
                   AND has_any_column_privilege(rol, c.oid, p))
         GROUP BY rol, c.relname
         ORDER BY rol COLLATE \"C\", c.relname COLLATE \"C\"",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap();

    assert_eq!(
        concesiones,
        [
            "cerebro_app conexiones SELECT",
            "cerebro_app documentos INSERT SELECT",
            "cerebro_app fragmentos INSERT SELECT",
            "cerebro_app menciones SELECT",
            "cerebro_app nodos SELECT(id,tipo)",
            "cerebro_app pruebas SELECT",
            "cerebro_app versiones INSERT SELECT",
            "cerebro_auditor auditoria INSERT(id,sujeto_id,accion,resultado,detalle)",
            "cerebro_gestor areas DELETE INSERT SELECT UPDATE",
            "cerebro_gestor sujeto_areas DELETE INSERT SELECT UPDATE",
            "cerebro_gestor sujetos DELETE INSERT SELECT UPDATE",
            "cerebro_gestor tokens DELETE INSERT SELECT UPDATE",
            "cerebro_lector apunte_fuentes SELECT",
            "cerebro_lector apuntes SELECT",
            "cerebro_lector conexiones SELECT",
            "cerebro_lector documentos SELECT",
            "cerebro_lector fragmentos SELECT",
            "cerebro_lector menciones SELECT",
            "cerebro_lector nodos SELECT(id,tipo)",
            "cerebro_lector pruebas SELECT",
            "cerebro_lector versiones SELECT",
        ]
    );
}

/// Sube una nota completa, como lo hará el servidor.
async fn subir_nota(bases: &Bases, sujeto: Uuid) -> sqlx::Result<Uuid> {
    let id = Uuid::new_v4();
    let mut tx = bases.escribir_como(sujeto).await?;
    insertar_documento(&mut tx, id, sujeto, "por_revisar").await?;
    let version = insertar_version(&mut tx, id).await?;
    insertar_fragmento(&mut tx, id, version, 0).await?;
    tx.commit().await?;
    Ok(id)
}

async fn insertar_documento(
    conexion: &mut PgConnection,
    id: Uuid,
    subido_por: Uuid,
    estado: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO documentos (id, titulo, clase, estado, subido_por)
         VALUES ($1, 'Nota', 'archivo', $2, $3)",
    )
    .bind(id)
    .bind(estado)
    .bind(subido_por)
    .execute(conexion)
    .await?;
    Ok(())
}

async fn insertar_version(conexion: &mut PgConnection, documento: Uuid) -> sqlx::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO versiones
             (id, documento_id, numero, huella, tipo_mime, tamano, ruta_relativa, vigente)
         VALUES ($1, $2, 1, '', 'text/plain', 1, 'x', true)",
    )
    .bind(id)
    .bind(documento)
    .execute(conexion)
    .await?;
    Ok(id)
}

async fn insertar_fragmento(
    conexion: &mut PgConnection,
    documento: Uuid,
    version: Uuid,
    orden: i32,
) -> sqlx::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
         VALUES ($1, $2, $3, $4, '{}', 'Nómina de comisión')",
    )
    .bind(id)
    .bind(version)
    .bind(documento)
    .bind(orden)
    .execute(conexion)
    .await?;
    Ok(id)
}

#[tokio::test]
async fn app_agrega_a_un_documento_propio_por_revisar() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    for sujeto in [e.luis_ventas, e.ia_ventas] {
        let documento = Uuid::new_v4();
        let mut tx = b.bases.escribir_como(sujeto).await.unwrap();
        insertar_documento(&mut tx, documento, sujeto, "por_revisar")
            .await
            .unwrap();
        let version = insertar_version(&mut tx, documento).await.unwrap();
        let fragmento = insertar_fragmento(&mut tx, documento, version, 0)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert!(
            ve(&b, sujeto, "id", "fragmentos")
                .await
                .contains(&fragmento)
        );
        assert!(
            !ve(&b, e.ana_ventas, "id", "fragmentos")
                .await
                .contains(&fragmento)
        );
    }
}

#[tokio::test]
async fn app_solo_da_de_alta_a_su_nombre_y_por_revisar() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    for sujeto in [e.ana_ventas, e.ia_ventas, e.dueno] {
        for (autor, estado) in [
            (e.beto_compras, "por_revisar"),
            (sujeto, "listo"),
            (sujeto, "papelera"),
        ] {
            let mut tx = b.bases.escribir_como(sujeto).await.unwrap();
            let resultado = insertar_documento(&mut tx, Uuid::new_v4(), autor, estado).await;
            assert_eq!(codigo(resultado).as_deref(), Some(SIN_PERMISO), "{estado}");
        }
    }

    let mut suelta = b.bases.app.acquire().await.unwrap();
    let sin_sujeto =
        insertar_documento(&mut suelta, Uuid::new_v4(), e.ana_ventas, "por_revisar").await;
    assert_eq!(codigo(sin_sujeto).as_deref(), Some(SIN_PERMISO));
}

/// Vale para lo ajeno, lo propio ya publicado y lo que no existe, con el mismo error:
/// una diferencia revelaría que el documento ajeno existe.
#[tokio::test]
async fn app_no_inserta_en_documento_ajeno() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let nota_de_luis = subir_nota(&b.bases, e.luis_ventas).await.unwrap();
    let documentos = [
        (e.factura.id, e.factura.version),
        (e.sueldos.id, e.sueldos.version),
        (e.cotizacion.id, e.cotizacion.version),
        (e.plan.id, e.plan.version),
        (nota_de_luis, Uuid::new_v4()),
        (Uuid::new_v4(), Uuid::new_v4()),
    ];

    for tabla in ["versiones", "fragmentos"] {
        let mut errores = BTreeSet::new();
        for sujeto in [e.ana_ventas, e.ia_ventas, e.dueno] {
            for (documento, version) in documentos {
                let mut tx = b.bases.escribir_como(sujeto).await.unwrap();
                let resultado = match tabla {
                    "versiones" => insertar_version(&mut tx, documento).await,
                    _ => insertar_fragmento(&mut tx, documento, version, 0).await,
                };
                assert_eq!(codigo_de(&resultado).as_deref(), Some(SIN_PERMISO));
                errores.insert(resultado.unwrap_err().to_string());
            }
        }
        assert_eq!(errores.len(), 1, "{tabla}: {errores:?}");
    }
}

/// Una versión ajena no revela cuántos fragmentos tiene.
#[tokio::test]
async fn una_version_ajena_da_el_mismo_error_exista_o_no_el_lugar() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let nota = subir_nota(&b.bases, e.ana_ventas).await.unwrap();

    let mut errores = Vec::new();
    for (version, orden) in [
        (e.sueldos.version, 0),
        (e.sueldos.version, 1),
        (Uuid::new_v4(), 0),
    ] {
        let mut tx = b.bases.escribir_como(e.ana_ventas).await.unwrap();
        errores.push(codigo(
            insertar_fragmento(&mut tx, nota, version, orden).await,
        ));
    }

    let llave_foranea = Some("23503".to_owned());
    assert_eq!(errores, [&llave_foranea; 3].map(Clone::clone));
}

/// `documento_id` está en las llaves del grafo solo para no filtrar datos ajenos:
/// una fila válida sigue sin poder repetirse.
#[tokio::test]
async fn el_grafo_no_acepta_filas_repetidas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    for (documento, esperado) in [(e.sueldos.id, "23505"), (e.factura.id, "23503")] {
        let mencion = sqlx::query(
            "INSERT INTO menciones (nodo_id, fragmento_id, documento_id, nombre_visto)
             VALUES ($1, $2, $3, 'común')",
        )
        .bind(e.nodo_comun)
        .bind(e.sueldos.fragmento)
        .bind(documento)
        .execute(&b.propietario)
        .await;
        assert_eq!(codigo(mencion).as_deref(), Some(esperado));

        let prueba = sqlx::query(
            "INSERT INTO pruebas (conexion_id, fragmento_id, documento_id, metodo)
             VALUES ($1, $2, $3, 'regla')",
        )
        .bind(e.conexion_comun)
        .bind(e.sueldos.fragmento)
        .bind(documento)
        .execute(&b.propietario)
        .await;
        assert_eq!(codigo(prueba).as_deref(), Some(esperado));
    }
}

/// Lo que llega mientras alguien confirma el documento no se publica sin revisar.
#[tokio::test]
async fn nada_se_agrega_mientras_se_confirma() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    for tabla in ["versiones", "fragmentos"] {
        let nota = Uuid::new_v4();
        let mut tx = b.bases.escribir_como(e.ia_ventas).await.unwrap();
        insertar_documento(&mut tx, nota, e.ia_ventas, "por_revisar")
            .await
            .unwrap();
        let version = if tabla == "fragmentos" {
            insertar_version(&mut tx, nota).await.unwrap()
        } else {
            Uuid::nil()
        };
        tx.commit().await.unwrap();

        let mut confirmacion = b.propietario.begin().await.unwrap();
        sqlx::query("UPDATE documentos SET estado = 'listo' WHERE id = $1")
            .bind(nota)
            .execute(&mut *confirmacion)
            .await
            .unwrap();
        let mut tardia = b.bases.escribir_como(e.ia_ventas).await.unwrap();
        let conexion: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tardia)
            .await
            .unwrap();

        let agregar = async {
            match tabla {
                "versiones" => insertar_version(&mut tardia, nota).await,
                _ => insertar_fragmento(&mut tardia, nota, version, 0).await,
            }
        };
        let confirmar = async {
            esperar_bloqueo(&b.propietario, conexion).await;
            confirmacion.commit().await.unwrap();
        };
        let (resultado, ()) = tokio::join!(agregar, confirmar);

        assert_eq!(codigo(resultado).as_deref(), Some(SIN_PERMISO), "{tabla}");
    }
}

/// Vuelve cuando esa conexión espera a otra o, si nunca espera, a los 2 segundos.
async fn esperar_bloqueo(reserva: &PgPool, conexion: i32) {
    for _ in 0..100 {
        let espera: bool = sqlx::query_scalar("SELECT cardinality(pg_blocking_pids($1)) > 0")
            .bind(conexion)
            .fetch_one(reserva)
            .await
            .unwrap();
        if espera {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `unido_a` revelaría el id de un nodo que quizá solo aparece en otra área.
#[tokio::test]
async fn nadie_lee_a_que_nodo_se_unio_otro() {
    let b = base_de_prueba().await;

    for reserva in [&b.bases.lector, &b.bases.app] {
        let resultado = sqlx::query("SELECT unido_a FROM nodos")
            .execute(reserva)
            .await;
        assert_eq!(codigo(resultado).as_deref(), Some(SIN_PERMISO));
    }
}

/// `EXPLAIN` estima con los valores frecuentes de toda la tabla, también los ajenos.
#[tokio::test]
async fn las_estadisticas_no_guardan_contenido() {
    let b = base_de_prueba().await;
    empresa(&b).await;
    sqlx::query("ANALYZE")
        .execute(&b.propietario)
        .await
        .unwrap();

    let con_estadisticas: Vec<String> = sqlx::query_scalar(
        "SELECT a.attrelid::regclass || '.' || a.attname
         FROM pg_statistic s
         JOIN pg_attribute a ON a.attrelid = s.starelid AND a.attnum = s.staattnum
         WHERE a.attrelid::regclass::text || '.' || a.attname = ANY ($1)",
    )
    .bind([
        "conexiones.tipo",
        "documentos.titulo",
        "menciones.nombre_visto",
        "nodo_identificadores.valor",
        "nodos.tipo",
        "versiones.huella",
    ])
    .fetch_all(&mut b.administrador().await)
    .await
    .unwrap();

    assert_eq!(con_estadisticas, [""; 0]);
}

/// PostgreSQL deja a todos crear objetos grandes, que no pasan por ninguna tabla.
#[tokio::test]
async fn nadie_crea_objetos_grandes() {
    let b = base_de_prueba().await;

    for reserva in [&b.bases.lector, &b.bases.app] {
        for orden in [
            "SELECT lo_create(0)",
            "SELECT lo_creat(-1)",
            "SELECT lo_from_bytea(0, 'x')",
        ] {
            let resultado = sqlx::query(orden).execute(reserva).await;
            assert_eq!(codigo(resultado).as_deref(), Some(SIN_PERMISO), "{orden}");
        }
    }
}

#[tokio::test]
async fn gestor_administra_y_auditor_solo_agrega() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    let entrar = async |usuario| {
        PgConnection::connect_with(&b.config.conexion(usuario).unwrap())
            .await
            .unwrap()
    };
    let mut gestor = entrar(Usuario::Gestor).await;
    sqlx::query("INSERT INTO tokens (id, sujeto_id, hash, vence) VALUES ($1, $2, '', now())")
        .bind(Uuid::new_v4())
        .bind(e.ia_ventas)
        .execute(&mut gestor)
        .await
        .unwrap();
    for (orden, filas) in [
        ("SELECT FROM sujetos", 5),
        ("UPDATE areas SET restringida = true", 3),
        ("UPDATE tokens SET revocado = true", 1),
        ("DELETE FROM tokens", 1),
        ("DELETE FROM sujeto_areas", 4),
    ] {
        let resultado = sqlx::query(orden).execute(&mut gestor).await.unwrap();
        assert_eq!(resultado.rows_affected(), filas, "{orden}");
    }

    let mut auditor = entrar(Usuario::Auditor).await;
    sqlx::query(
        "INSERT INTO auditoria (id, sujeto_id, accion, resultado) VALUES ($1, $2, 'buscar', 'ok')",
    )
    .bind(Uuid::new_v4())
    .bind(e.ia_ventas)
    .execute(&mut auditor)
    .await
    .unwrap();

    // La hora la pone la base: así el registro no se puede fechar a conveniencia.
    let con_hora = sqlx::query(
        "INSERT INTO auditoria (id, accion, resultado, momento) VALUES ($1, 'a', 'b', now())",
    )
    .bind(Uuid::new_v4())
    .execute(&mut auditor)
    .await;
    assert_eq!(codigo(con_hora).as_deref(), Some(SIN_PERMISO));
}

/// Sin RLS, una concesión mostraría la tabla entera. Una vista tampoco la aplica
/// a quien consulta, así que no se concede ninguna.
#[tokio::test]
async fn toda_tabla_tiene_rls() {
    let b = base_de_prueba().await;

    let todas: Vec<(String, bool)> = sqlx::query_as(
        "SELECT relname::text, relrowsecurity FROM pg_class
         WHERE relnamespace = 'public'::regnamespace AND relkind IN ('r', 'p')
           AND relname <> '_sqlx_migrations'",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap();
    assert!(todas.len() >= 14, "solo se encontraron {todas:?}");
    for (tabla, protegida) in todas {
        assert!(protegida, "{tabla} no tiene RLS");
    }

    // Lo que se concede, en cualquier esquema y también si es una vista.
    let tablas: Vec<(String, bool)> = sqlx::query_as(
        "SELECT c.oid::regclass::text, c.relrowsecurity AND c.relkind IN ('r', 'p')
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
           AND n.nspname NOT IN ('pg_catalog', 'information_schema')
           AND EXISTS (
               SELECT FROM unnest(ARRAY['cerebro_lector', 'cerebro_app']) rol
               WHERE has_table_privilege(rol, c.oid, 'DELETE, TRUNCATE')
                  OR has_any_column_privilege(rol, c.oid, 'SELECT, INSERT, UPDATE'))",
    )
    .fetch_all(&b.propietario)
    .await
    .unwrap();

    assert!(tablas.len() >= 7, "solo se encontraron {tablas:?}");
    for (tabla, protegida) in tablas {
        assert!(protegida, "{tabla} se concede sin RLS");
    }
}

/// Las funciones del cerebro. Las de extensiones conservan sus permisos, salvo que
/// corran con los de su dueño.
const FUNCIONES: &str = "FROM pg_proc p
    WHERE p.pronamespace <> 'pg_catalog'::regnamespace
      AND (p.proowner = 'cerebro_propietario'::regrole
           OR p.prosecdef AND p.pronamespace = 'public'::regnamespace)";

async fn funciones_que(b: &BasePrueba, condicion: &str) -> Vec<String> {
    let consulta = format!("SELECT p.oid::regprocedure::text {FUNCIONES} AND ({condicion})");
    sqlx::query_scalar(AssertSqlSafe(consulta))
        .fetch_all(&b.propietario)
        .await
        .unwrap()
}

#[tokio::test]
async fn public_no_ejecuta_funciones() {
    let b = base_de_prueba().await;
    assert!(funciones_que(&b, "true").await.len() >= 4);

    let abiertas = funciones_que(&b, "has_function_privilege('public', p.oid, 'EXECUTE')").await;

    assert_eq!(abiertas, [""; 0]);
}

#[tokio::test]
async fn una_funcion_nueva_nace_cerrada() {
    let b = base_de_prueba().await;

    sqlx::query("CREATE FUNCTION nueva() RETURNS int LANGUAGE sql RETURN 1")
        .execute(&b.propietario)
        .await
        .unwrap();

    let resultado = sqlx::query("SELECT nueva()").execute(&b.bases.app).await;
    assert_eq!(codigo(resultado).as_deref(), Some(SIN_PERMISO));
}

/// Solo se le conceden funciones `STABLE` o `IMMUTABLE`, que PostgreSQL no deja
/// escribir por sí mismas. `BEGIN READ ONLY` cubre lo que pudieran llamar.
#[tokio::test]
async fn lector_no_ejecuta_funciones_de_escritura() {
    let b = base_de_prueba().await;
    let del_lector = "has_function_privilege('cerebro_lector', p.oid, 'EXECUTE')";
    assert!(!funciones_que(&b, del_lector).await.is_empty());

    let escriben = funciones_que(&b, &format!("{del_lector} AND p.provolatile = 'v'")).await;

    assert_eq!(escriben, [""; 0]);
}

/// Los cambios de estado y de área solo pasan por estas funciones.
#[tokio::test]
async fn cada_usuario_ejecuta_solo_sus_funciones() {
    let b = base_de_prueba().await;

    for (usuario, esperadas) in [
        (
            "cerebro_app",
            &[
                "a_papelera(uuid)",
                "agregar_apunte(uuid,text,text,uuid[],boolean,uuid)",
                "area_para_publicar(uuid)",
                "cambiar_areas_documento(uuid,uuid[])",
                "cerrar_contexto(uuid,boolean)",
                "confirmar_documento(uuid,uuid[])",
                "corregir_apunte(uuid,uuid,text,boolean)",
                "docs_visibles()",
                "documento_repetido(bytea,uuid)",
                "guardar_extraccion(uuid,jsonb)",
                "mi_nombre()",
                "restaurar_apunte(uuid)",
                "restaurar_documento(uuid)",
                "retirar_apunte(uuid)",
                "sin_acentos(text)",
                "soy_dueno()",
                "sujeto_actual()",
                "token_puede_subir(uuid,uuid)",
                "token_vigente(uuid,uuid)",
            ][..],
        ),
        (
            "cerebro_lector",
            &[
                "apuntes_de(uuid)",
                "apuntes_visibles()",
                "autores_de_mi_contexto()",
                "buscar_candidatos(text,integer)",
                "contexto_de(uuid)",
                "docs_visibles()",
                "ficha_de_nodo(uuid)",
                "fragmento_para_abrir(uuid)",
                "interpretar_consulta(text)",
                "mi_contexto()",
                "mi_persona()",
                "nodos_de_fragmentos(uuid[],integer)",
                "nombres_de_nodos(uuid[])",
                "sesion_de_token(bytea)",
                "sin_acentos(text)",
                "soy_dueno()",
                "token_vigente(uuid,uuid)",
                "vecinos_de_nodo(uuid,text,integer)",
            ],
        ),
        ("cerebro_auditor", &["anotar_entregas(uuid[],uuid[])"]),
        ("cerebro_gestor", &[]),
        (
            "cerebro_obrero",
            &[
                "aplazar_lectura(uuid,boolean)",
                "devolver_lecturas(integer)",
                "guardar_extraccion(uuid,jsonb)",
                "guardar_fragmentos(uuid,uuid[],integer[],text[],text[])",
                "terminar_lectura(uuid,text,text,text,boolean,integer)",
                "tomar_lectura()",
            ],
        ),
    ] {
        let condicion = format!("has_function_privilege('{usuario}', p.oid, 'EXECUTE')");
        let mut funciones = funciones_que(&b, &condicion).await;
        funciones.sort();
        assert_eq!(funciones, esperadas, "{usuario}");
    }
}

/// Sin sujeto no hay documento que cambiar, exista o no.
#[tokio::test]
async fn sin_sujeto_no_se_cambia_ningun_documento() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    for documento in [e.cotizacion.id, Uuid::new_v4()] {
        for orden in [
            "SELECT a_papelera($1)",
            "SELECT restaurar_documento($1)",
            "SELECT confirmar_documento($1, '{}')",
            "SELECT cambiar_areas_documento($1, '{}')",
        ] {
            let resultado: String = sqlx::query_scalar(orden)
                .bind(documento)
                .fetch_one(&b.bases.app)
                .await
                .unwrap();
            assert_eq!(resultado, "no_encontrado", "{orden}");
        }
    }
    assert_eq!(titulos(&b, e.dueno).await.len(), 4);
}

// IA a nombre de una persona

/// Las siete tablas con contenido y la columna que dice de qué documento viene cada fila.
const CONTENIDO: [(&str, &str); 7] = [
    ("documentos", "id"),
    ("versiones", "documento_id"),
    ("fragmentos", "documento_id"),
    ("menciones", "documento_id"),
    ("pruebas", "documento_id"),
    ("nodos", "id"),
    ("conexiones", "id"),
];

async fn todo_lo_que_ve(b: &BasePrueba, sujeto: Uuid) -> Vec<BTreeSet<Uuid>> {
    let mut todo = Vec::new();
    for (tabla, columna) in CONTENIDO {
        todo.push(ve(b, sujeto, columna, tabla).await);
    }
    todo
}

#[tokio::test]
async fn ia_ligada_no_ve_mas_que_su_persona() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let suya = ia_de(&b, "suya", false, e.luis_ventas, &[e.ventas, e.nominas]).await;
    // Al revés tampoco: lo que tiene la persona y la IA no, la IA no lo ve.
    let corta = ia_de(&b, "corta", false, e.luis_ventas, &[e.compras]).await;

    let de_luis = todo_lo_que_ve(&b, e.luis_ventas).await;
    assert!(de_luis.iter().all(|vistos| !vistos.is_empty()));
    assert_eq!(todo_lo_que_ve(&b, suya).await, de_luis);
    assert!(!de_luis[0].contains(&e.sueldos.id));
    let nada = todo_lo_que_ve(&b, corta).await;
    assert!(nada.iter().all(BTreeSet::is_empty), "{nada:?}");
}

#[tokio::test]
async fn quitar_area_a_la_persona_se_la_quita_a_su_ia() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let suya = ia_de(&b, "suya", true, e.luis_ventas, &[e.ventas]).await;
    assert_eq!(titulos(&b, suya).await, ["Cotización Norte"]);

    sqlx::query("DELETE FROM sujeto_areas WHERE sujeto_id = $1")
        .bind(e.luis_ventas)
        .execute(&b.propietario)
        .await
        .unwrap();
    assert!(titulos(&b, suya).await.is_empty());

    dar_area(&b, e.luis_ventas, e.ventas, "lector").await;
    assert_eq!(titulos(&b, suya).await, ["Cotización Norte"]);
}

/// El dueño no tiene áreas asignadas porque ve todo; su IA ve solo las que se le den a ella.
#[tokio::test]
async fn ia_del_dueno_ve_solo_las_areas_de_la_ia() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let suya = ia_de(&b, "suya", false, e.dueno, &[e.compras]).await;
    let sin_areas = ia_de(&b, "sin_areas", false, e.dueno, &[]).await;

    assert_eq!(titulos(&b, suya).await, ["Factura Acero"]);
    assert!(titulos(&b, sin_areas).await.is_empty());
}

#[tokio::test]
async fn ia_ligada_externa_no_ve_solo_ia_local() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    dar_area(&b, e.luis_ventas, e.nominas, "lector").await;
    let areas = [e.ventas, e.nominas];
    let externa = ia_de(&b, "externa", true, e.luis_ventas, &areas).await;
    let local = ia_de(&b, "local", false, e.luis_ventas, &areas).await;
    let del_dueno = ia_de(&b, "del_dueno", true, e.dueno, &areas).await;

    assert_eq!(titulos(&b, externa).await, ["Cotización Norte"]);
    assert_eq!(titulos(&b, del_dueno).await, ["Cotización Norte"]);
    assert_eq!(
        titulos(&b, local).await,
        ["Cotización Norte", "Plan de comisiones", "Sueldos"]
    );
}

#[tokio::test]
async fn ia_sin_persona_no_cambia() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let libre = ia(&b, "libre", false, &[e.compras, e.nominas]).await;
    assert_eq!(
        titulos(&b, libre).await,
        ["Factura Acero", "Plan de comisiones", "Sueldos"]
    );
}

/// Lo comprueba la base, no solo el comando.
#[tokio::test]
async fn solo_una_ia_va_a_nombre_y_solo_de_una_persona() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let otra = ia(&b, "otra", false, &[]).await;
    for (quien, de, esperado) in [
        (e.ana_ventas, e.luis_ventas, "23514"),
        (e.dueno, e.luis_ventas, "23514"),
        (e.ia_ventas, otra, "23514"),
        (e.ia_ventas, e.ia_ventas, "23514"),
        (e.ia_ventas, Uuid::new_v4(), "23503"),
    ] {
        let resultado = sqlx::query("UPDATE sujetos SET a_nombre_de = $2 WHERE id = $1")
            .bind(quien)
            .bind(de)
            .execute(&b.propietario)
            .await;
        assert_eq!(codigo(resultado).as_deref(), Some(esperado));
    }
}

/// Una función con los permisos de su dueño no debe obedecer al `search_path` ajeno.
#[tokio::test]
async fn las_funciones_con_permisos_de_su_dueno_estan_acotadas() {
    let b = base_de_prueba().await;
    assert!(funciones_que(&b, "p.prosecdef").await.len() >= 2);

    let sueltas = funciones_que(
        &b,
        "p.prosecdef AND (p.proowner <> 'cerebro_propietario'::regrole
             OR NOT coalesce(p.proconfig, '{}') @> ARRAY['search_path=public, pg_temp'])",
    )
    .await;

    assert_eq!(sueltas, [""; 0]);
}

/// Reservas de una sola conexión, para que cada transacción reutilice la anterior.
async fn bases_de_una_conexion(b: &BasePrueba) -> Bases {
    let mut config = b.config.clone();
    config.conexiones_de_lectura = 1;
    config.conexiones_por_reserva = 1;
    Bases::conectar(&config).await.unwrap()
}

const VISIBLES_Y_CONEXION: &str = "SELECT count(*), pg_backend_pid() FROM documentos";

#[tokio::test]
async fn el_sujeto_no_pasa_a_otra_transaccion() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let bases = bases_de_una_conexion(&b).await;

    let mut conexiones = BTreeSet::new();
    for (sujeto, esperados) in [(e.dueno, 4), (e.beto_compras, 1), (Uuid::new_v4(), 0)] {
        let mut tx = bases.leer_como(sujeto).await.unwrap();
        let (vistos, conexion): (i64, i32) = sqlx::query_as(VISIBLES_Y_CONEXION)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(vistos, esperados);
        conexiones.insert(conexion);

        let restante: String =
            sqlx::query_scalar("SELECT coalesce(current_setting('cerebro.sujeto', true), '')")
                .fetch_one(&bases.lector)
                .await
                .unwrap();
        assert_eq!(restante, "");
    }
    assert_eq!(conexiones.len(), 1);
}

#[tokio::test]
async fn sin_sujeto_en_conexion_reutilizada_da_cero_filas() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let bases = bases_de_una_conexion(&b).await;

    for (reserva, confirmar) in [
        (&bases.lector, true),
        (&bases.lector, false),
        (&bases.app, true),
        (&bases.app, false),
    ] {
        let mut tx = if std::ptr::eq(reserva, &bases.lector) {
            bases.leer_como(e.dueno).await.unwrap()
        } else {
            bases.escribir_como(e.dueno).await.unwrap()
        };
        let (antes, conexion): (i64, i32) = sqlx::query_as(VISIBLES_Y_CONEXION)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(antes, 4);
        if confirmar {
            tx.commit().await.unwrap();
        } else {
            // Como cuando una petición se interrumpe a medias.
            drop(tx);
        }

        let despues: (i64, i32) = sqlx::query_as(VISIBLES_Y_CONEXION)
            .fetch_one(reserva)
            .await
            .unwrap();
        assert_eq!(despues, (0, conexion));
    }
}

#[tokio::test]
async fn leer_como_abre_en_solo_lectura() {
    let b = base_de_prueba().await;

    let mut tx = b.bases.leer_como(Uuid::new_v4()).await.unwrap();

    let solo_lectura: String = sqlx::query_scalar("SHOW transaction_read_only")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(solo_lectura, "on");
}

/// Si la visibilidad se calculara por fila, buscar entre miles sería lentísimo.
#[tokio::test]
async fn la_visibilidad_se_calcula_una_vez_por_consulta() {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;

    for tabla in [
        "documentos",
        "versiones",
        "fragmentos",
        "menciones",
        "pruebas",
        "nodos",
        "conexiones",
    ] {
        // Solo un administrador puede activar la cuenta de llamadas, que se acumula
        // en la sesión: por eso cada tabla usa su propia conexión.
        let mut conexion = b.administrador().await;
        sqlx::raw_sql("SET track_functions = 'all'; SET ROLE cerebro_lector; BEGIN;")
            .execute(&mut conexion)
            .await
            .unwrap();
        sqlx::query("SELECT set_config('cerebro.sujeto', $1, true)")
            .bind(e.ana_ventas.to_string())
            .execute(&mut conexion)
            .await
            .unwrap();
        let filas: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {tabla}")))
            .fetch_one(&mut conexion)
            .await
            .unwrap();
        assert!(filas > 1, "{tabla}");
        let llamadas: Vec<(String, i64)> = sqlx::query_as(
            "SELECT funcname::text, calls FROM pg_stat_xact_user_functions
             WHERE funcname IN ('docs_visibles', 'soy_dueno') ORDER BY funcname",
        )
        .fetch_all(&mut conexion)
        .await
        .unwrap();
        let una_vez = [("docs_visibles".to_owned(), 1), ("soy_dueno".to_owned(), 1)];
        assert_eq!(llamadas, una_vez, "{tabla}");
    }
}
