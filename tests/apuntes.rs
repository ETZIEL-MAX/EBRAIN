//! El contexto de cada persona: lo que anota una IA lo leen las demás a su nombre, y nadie más.

mod comun;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cerebro::apuntes::{
    self, Agregado, Apunte, ErrorApunte, NuevoApunte, Seccion, agregar, buscar_apuntes,
    contexto_md, corregir, historial, restaurar, retirar,
};
use cerebro::busqueda::tokens_aprox;
use cerebro::contexto::Contexto;
use cerebro::sesion::ErrorSesion;
use comun::{
    BasePrueba, Cliente, Empresa, base_de_prueba, dar_area, dar_tokens, empresa, ia, ia_de, leer,
    sesion,
};
use futures_util::future::join_all;
use serde_json::{Value, json};
use uuid::Uuid;

/// Ana, con dos IA externas a su nombre que también tienen ventas.
struct Caso {
    b: BasePrueba,
    e: Empresa,
    c: Contexto,
    una: Uuid,
    otra: Uuid,
}

async fn caso() -> Caso {
    let b = base_de_prueba().await;
    let e = empresa(&b).await;
    let una = ia_de(&b, "claude de ana", true, e.ana_ventas, &[e.ventas]).await;
    let otra = ia_de(&b, "gemini de ana", true, e.ana_ventas, &[e.ventas]).await;
    dar_tokens(&b).await;
    let c = b.contexto();
    Caso { b, e, c, una, otra }
}

fn nuevo(seccion: Seccion, texto: &str) -> NuevoApunte {
    NuevoApunte {
        seccion,
        texto: texto.to_owned(),
        fuentes: Vec::new(),
        solo_ia_local: false,
    }
}

fn decision(texto: &str) -> NuevoApunte {
    nuevo(Seccion::Decisiones, texto)
}

fn con_fuentes(texto: &str, fuentes: &[Uuid]) -> NuevoApunte {
    NuevoApunte {
        fuentes: fuentes.to_vec(),
        ..decision(texto)
    }
}

impl Caso {
    async fn anotar(&self, quien: Uuid, apunte: NuevoApunte) -> Result<Agregado, ErrorApunte> {
        agregar(&self.c, &sesion(quien), apunte).await
    }

    async fn activos(&self, quien: Uuid) -> Vec<Apunte> {
        let contexto = apuntes::activos(&self.c, &sesion(quien)).await;
        contexto.unwrap().apuntes
    }

    async fn textos(&self, quien: Uuid) -> Vec<String> {
        let apuntes = self.activos(quien).await;
        apuntes.into_iter().map(|apunte| apunte.texto).collect()
    }

    async fn md(&self, quien: Uuid) -> String {
        contexto_md(&self.c, &sesion(quien)).await.unwrap().texto
    }

    /// Apuntes de Ana hechos hace esos días, con textos distintos de ese largo.
    async fn llenar(&self, cuantos: i32, dias: i32, largo: i32) {
        sqlx::query(
            "INSERT INTO apuntes (id, original, persona, seccion, texto, autor, creado)
             SELECT id, id, $1,
                    (ARRAY['persona', 'preferencias', 'decisiones', 'pendientes', 'sesion'])
                        [1 + n % 5],
                    rpad('apunte ' || n || ' ', $4, 'texto '), $1,
                    now() - $3 * interval '1 day' + n * interval '1 millisecond'
             FROM (SELECT n, gen_random_uuid() AS id FROM generate_series(1, $2) n) nuevos",
        )
        .bind(self.e.ana_ventas)
        .bind(cuantos)
        .bind(dias)
        .bind(largo)
        .execute(&self.b.propietario)
        .await
        .unwrap();
    }

    async fn quitar_areas(&self, sujeto: Uuid) {
        sqlx::query("DELETE FROM sujeto_areas WHERE sujeto_id = $1")
            .bind(sujeto)
            .execute(&self.b.propietario)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn lo_que_anota_una_ia_lo_lee_otra() {
    let k = caso().await;
    let apunte = con_fuentes("Se eligió a Norte.", &[k.e.cotizacion.id]);
    k.anotar(k.una, apunte).await.unwrap();

    for quien in [k.una, k.otra, k.e.ana_ventas] {
        let [apunte] = &k.activos(quien).await[..] else {
            panic!("se esperaba uno");
        };
        assert_eq!(apunte.texto, "Se eligió a Norte.");
        assert_eq!(apunte.autor, "claude de ana");
        assert_eq!(apunte.fuentes, [k.e.cotizacion.id]);
        let md = k.md(quien).await;
        assert!(
            md.starts_with(
                "# Contexto de ana_ventas\n\n> Quien es dueño del cerebro puede leer este \
                 contexto, y cada lectura queda registrada.\n"
            ),
            "{md}"
        );
        let renglon = format!(
            "## Decisiones\n\n- Se eligió a Norte. ({}, claude de ana)\n",
            apunte.creado
        );
        assert!(md.ends_with(&renglon), "{md}");
        assert!(!md.contains("Hay más apuntes"), "{md}");
    }
}

#[tokio::test]
async fn nadie_mas_ve_el_contexto() {
    let k = caso().await;
    let de_luis = ia_de(&k.b, "ia de luis", false, k.e.luis_ventas, &[k.e.ventas]).await;
    let suelta = ia(&k.b, "suelta", false, &[k.e.ventas]).await;
    dar_tokens(&k.b).await;
    let agregado = k.anotar(k.una, decision("Privado de Ana")).await.unwrap();

    // Tampoco el dueño por aquí: lo suyo es otro contexto.
    for quien in [k.e.luis_ventas, de_luis, k.e.dueno] {
        assert_eq!(k.textos(quien).await, [""; 0]);
        let hallados = buscar_apuntes(&k.c, &sesion(quien), "privado").await;
        assert_eq!(hallados.unwrap(), []);
        for resultado in [
            retirar(&k.c, &sesion(quien), agregado.apunte).await,
            restaurar(&k.c, &sesion(quien), agregado.apunte).await,
            corregir(&k.c, &sesion(quien), agregado.apunte, "x")
                .await
                .map(drop),
        ] {
            assert!(matches!(resultado, Err(ErrorApunte::NoEncontrado)));
        }
    }
    let s = sesion(suelta);
    for resultado in [
        k.anotar(suelta, decision("x")).await.map(drop),
        contexto_md(&k.c, &s).await.map(drop),
        apuntes::activos(&k.c, &s).await.map(drop),
        buscar_apuntes(&k.c, &s, "privado").await.map(drop),
        historial(&k.c, &s).await.map(drop),
    ] {
        assert!(matches!(resultado, Err(ErrorApunte::SinPersona)));
    }
}

#[tokio::test]
async fn perder_el_area_oculta_el_apunte() {
    let k = caso().await;
    let fuentes = [k.e.cotizacion.id];
    let id = k
        .anotar(k.una, con_fuentes("Del documento", &fuentes))
        .await
        .unwrap()
        .apunte;
    k.anotar(k.una, decision("Sin documento")).await.unwrap();

    // La IA pierde el área: solo ella deja de verlo.
    k.quitar_areas(k.una).await;
    assert_eq!(k.textos(k.una).await, ["Sin documento"]);
    assert_eq!(k.textos(k.otra).await, ["Sin documento", "Del documento"]);
    dar_area(&k.b, k.una, k.e.ventas, "lector").await;

    k.quitar_areas(k.e.ana_ventas).await;
    for quien in [k.e.ana_ventas, k.una, k.otra] {
        assert_eq!(k.textos(quien).await, ["Sin documento"]);
        assert!(!k.md(quien).await.contains("Del documento"));
        let s = sesion(quien);
        assert_eq!(historial(&k.c, &s).await.unwrap().len(), 1);
        let hallados = buscar_apuntes(&k.c, &s, "documento").await.unwrap();
        assert_eq!(hallados.len(), 1);
        let resultado = retirar(&k.c, &s, id).await;
        assert!(matches!(resultado, Err(ErrorApunte::NoEncontrado)));
    }

    dar_area(&k.b, k.e.ana_ventas, k.e.ventas, "lector").await;
    for quien in [k.e.ana_ventas, k.una, k.otra] {
        assert_eq!(k.textos(quien).await.len(), 2);
    }
}

/// Basta un área «solo IA local» o pedirlo al anotar para que una IA externa no lo reciba.
#[tokio::test]
async fn lo_local_no_llega_a_una_ia_externa() {
    let k = caso().await;
    dar_area(&k.b, k.e.ana_ventas, k.e.nominas, "lector").await;
    let areas = [k.e.ventas, k.e.nominas];
    let local = ia_de(&k.b, "local", false, k.e.ana_ventas, &areas).await;
    let externa = ia_de(&k.b, "externa", true, k.e.ana_ventas, &areas).await;
    dar_tokens(&k.b).await;
    let plan = con_fuentes("Del plan de comisiones", &[k.e.plan.id]);
    k.anotar(local, plan).await.unwrap();
    let pedido = NuevoApunte {
        solo_ia_local: true,
        ..decision("Pedido así")
    };
    k.anotar(local, pedido).await.unwrap();

    assert_eq!(k.textos(externa).await, [""; 0]);
    for quien in [local, k.e.ana_ventas] {
        assert_eq!(k.textos(quien).await.len(), 2);
    }
}

/// Un apunte sin fuentes puede llevar áreas. Quien lo recibe las tiene todas.
#[tokio::test]
async fn las_areas_heredadas_deciden_quien_lo_ve() {
    let k = caso().await;
    dar_area(&k.b, k.e.ana_ventas, k.e.nominas, "lector").await;
    let areas = [k.e.ventas, k.e.nominas];
    let local = ia_de(&k.b, "local", false, k.e.ana_ventas, &areas).await;
    let externa = ia_de(&k.b, "externa", true, k.e.ana_ventas, &areas).await;
    let sin_areas = ia_de(&k.b, "sin áreas", false, k.e.ana_ventas, &[]).await;
    dar_tokens(&k.b).await;
    let mut ids = Vec::new();
    for (texto, area) in [("de ventas", k.e.ventas), ("de nóminas", k.e.nominas)] {
        let id = k.anotar(local, decision(texto)).await.unwrap().apunte;
        sqlx::query("INSERT INTO apunte_areas (apunte_id, area_id) VALUES ($1, $2)")
            .bind(id)
            .bind(area)
            .execute(&k.b.propietario)
            .await
            .unwrap();
        ids.push(id);
    }

    for (quien, esperados) in [
        (k.e.ana_ventas, &["de nóminas", "de ventas"][..]),
        (local, &["de nóminas", "de ventas"]),
        (externa, &["de ventas"]),
        (sin_areas, &[]),
    ] {
        assert_eq!(k.textos(quien).await, esperados);
    }

    // Corregirlo no lo abre.
    let ana = sesion(k.e.ana_ventas);
    corregir(&k.c, &ana, ids[1], "corregido").await.unwrap();
    assert_eq!(k.textos(externa).await, ["de ventas"]);
    assert_eq!(k.textos(local).await, ["corregido", "de ventas"]);
}

#[tokio::test]
async fn los_autores_de_otro_contexto_no_se_dicen() {
    let k = caso().await;
    k.anotar(k.una, decision("De Ana")).await.unwrap();
    for (quien, esperados) in [
        (k.e.ana_ventas, &["claude de ana"][..]),
        (k.e.luis_ventas, &[]),
        (k.e.ia_ventas, &[]),
    ] {
        let mut tx = k.b.bases.leer_como(quien).await.unwrap();
        let autores: Vec<String> =
            sqlx::query_scalar("SELECT nombre FROM autores_de_mi_contexto()")
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        assert_eq!(autores, esperados);
    }
}

#[tokio::test]
async fn fuente_ajena_igual_a_inexistente() {
    let k = caso().await;
    for fuente in [k.e.factura.id, k.e.sueldos.id, Uuid::new_v4()] {
        for quien in [k.una, k.e.ana_ventas] {
            let fuentes = [k.e.cotizacion.id, fuente];
            let resultado = k.anotar(quien, con_fuentes("x", &fuentes)).await;
            assert!(matches!(resultado, Err(ErrorApunte::NoEncontrado)));
        }
    }
    let inexistente = con_fuentes("x", &[Uuid::new_v4()]);
    let resultado = k.anotar(k.e.dueno, inexistente).await;
    assert!(matches!(resultado, Err(ErrorApunte::NoEncontrado)));
    assert_eq!(k.textos(k.e.ana_ventas).await, [""; 0]);

    let repetida = con_fuentes("Dos veces la misma", &[k.e.cotizacion.id; 2]);
    k.anotar(k.una, repetida).await.unwrap();
    let demasiadas = con_fuentes("x", &[k.e.cotizacion.id; 21]);
    let resultado = k.anotar(k.una, demasiadas).await;
    assert!(matches!(resultado, Err(ErrorApunte::NoValido(_))));
}

#[tokio::test]
async fn apunte_repetido_devuelve_el_mismo() {
    let k = caso().await;
    let primero = k.anotar(k.una, decision("Pagar a 30 días")).await.unwrap();
    assert!(!primero.repetido);

    for quien in [k.una, k.otra, k.e.ana_ventas] {
        let otro = k.anotar(quien, decision(" Pagar  a 30\ndías ")).await;
        let esperado = Agregado {
            repetido: true,
            ..primero
        };
        assert_eq!(otro.unwrap(), esperado);
    }

    // En otra sección, de otra persona o ya retirado, es otro.
    let pendiente = nuevo(Seccion::Pendientes, "Pagar a 30 días");
    assert!(!k.anotar(k.una, pendiente).await.unwrap().repetido);
    let de_luis = k.anotar(k.e.luis_ventas, decision("Pagar a 30 días")).await;
    assert!(!de_luis.unwrap().repetido);
    let ana = sesion(k.e.ana_ventas);
    retirar(&k.c, &ana, primero.apunte).await.unwrap();
    let otra_vez = k.anotar(k.una, decision("Pagar a 30 días")).await;
    assert!(!otra_vez.unwrap().repetido);

    // Uno que no puede ver no se le revela.
    let fuente = con_fuentes("Con fuente", &[k.e.cotizacion.id]);
    k.anotar(k.una, fuente).await.unwrap();
    k.quitar_areas(k.otra).await;
    let a_ciegas = k.anotar(k.otra, decision("Con fuente")).await;
    assert!(!a_ciegas.unwrap().repetido);

    // Pedir que no salga de lo local no se ignora porque ya exista uno abierto.
    let local = NuevoApunte {
        solo_ia_local: true,
        ..decision("Pagar a 30 días")
    };
    assert!(!k.anotar(k.e.ana_ventas, local).await.unwrap().repetido);
}

#[tokio::test]
async fn veinte_a_la_vez_no_se_pierden() {
    let k = caso().await;
    let distintos = join_all((0..20).map(|n| {
        let quien = [k.una, k.otra][n % 2];
        k.anotar(quien, decision(&format!("número {n}")))
    }))
    .await;
    assert!(distintos.iter().all(Result::is_ok));
    assert_eq!(k.textos(k.e.ana_ventas).await.len(), 20);

    let iguales = join_all((0..20).map(|n| {
        let quien = [k.una, k.otra][n % 2];
        k.anotar(quien, decision("el mismo"))
    }))
    .await;
    let nuevos = iguales.iter().filter(|a| !a.as_ref().unwrap().repetido);
    assert_eq!(nuevos.count(), 1);
    assert_eq!(k.textos(k.e.ana_ventas).await.len(), 21);
}

/// Los que entraron de diez a la vez, y que los demás chocaron con ese tope.
async fn cuantos_entran(k: &Caso, tope: fn(&ErrorApunte) -> bool) -> usize {
    let intentos = join_all((0..10).map(|n| {
        let quien = [k.una, k.otra][n % 2];
        k.anotar(quien, decision(&format!("intento {n}")))
    }))
    .await;
    let (bien, mal): (Vec<_>, Vec<_>) = intentos.into_iter().partition(Result::is_ok);
    assert!(mal.iter().all(|r| r.as_ref().is_err_and(tope)), "{mal:?}");
    bien.len()
}

#[tokio::test]
async fn los_topes_se_cumplen_con_dos_ia_a_la_vez() {
    let k = caso().await;
    k.llenar(199, 0, 20).await;
    // Corregir no gasta el tope del día.
    let alguno = k.activos(k.e.ana_ventas).await[5].id;
    corregir(&k.c, &sesion(k.e.ana_ventas), alguno, "Corregido")
        .await
        .unwrap();
    let tope = |error: &ErrorApunte| matches!(error, ErrorApunte::TopeDiario);
    assert_eq!(cuantos_entran(&k, tope).await, 1);
    // Es de cada persona.
    k.anotar(k.e.luis_ventas, decision("x")).await.unwrap();

    let k = caso().await;
    let ana = sesion(k.e.ana_ventas);
    let retirado = k.anotar(k.una, decision("Retirado")).await.unwrap().apunte;
    retirar(&k.c, &ana, retirado).await.unwrap();
    k.llenar(1_999, 2, 20).await;
    let tope = |error: &ErrorApunte| matches!(error, ErrorApunte::TopeActivos);
    assert_eq!(cuantos_entran(&k, tope).await, 1);
    let resultado = restaurar(&k.c, &ana, retirado).await;
    assert!(matches!(resultado, Err(ErrorApunte::TopeActivos)));

    // Lleno, todavía se corrige y se hace lugar.
    let alguno = k.activos(k.e.ana_ventas).await[5].id;
    let corregido = corregir(&k.c, &ana, alguno, "Corregido").await.unwrap();
    retirar(&k.c, &ana, corregido).await.unwrap();
    restaurar(&k.c, &ana, retirado).await.unwrap();
}

#[tokio::test]
async fn corregir_conserva_la_version_anterior() {
    let k = caso().await;
    let ana = sesion(k.e.ana_ventas);
    let original = NuevoApunte {
        solo_ia_local: true,
        ..con_fuentes("Pagar a 30 días", &[k.e.cotizacion.id])
    };
    let primera = k.anotar(k.e.ana_ventas, original).await.unwrap().apunte;

    let segunda = corregir(&k.c, &ana, primera, "Pagar a\n45 días")
        .await
        .unwrap();

    let [apunte] = &k.activos(k.e.ana_ventas).await[..] else {
        panic!("se esperaba uno");
    };
    assert_eq!(apunte.texto, "Pagar a 45 días");
    assert_eq!((apunte.id, apunte.corrige), (segunda, Some(primera)));
    // Hereda todo lo que decide quién lo ve.
    assert_eq!(apunte.fuentes, [k.e.cotizacion.id]);
    assert!(apunte.solo_ia_local);
    assert_eq!(k.textos(k.una).await, [""; 0]);

    let versiones = historial(&k.c, &ana).await.unwrap();
    let como_quedo: Vec<(&str, bool)> = versiones
        .iter()
        .map(|v| (v.texto.as_str(), v.retirado.is_some()))
        .collect();
    assert_eq!(
        como_quedo,
        [("Pagar a 45 días", false), ("Pagar a 30 días", true)]
    );
    let resultado = corregir(&k.c, &ana, primera, "x").await;
    assert!(matches!(resultado, Err(ErrorApunte::Retirado)));

    // Volver a la anterior quita la que la sustituyó.
    for _ in 0..2 {
        restaurar(&k.c, &ana, primera).await.unwrap();
        assert_eq!(k.textos(k.e.ana_ventas).await, ["Pagar a 30 días"]);
    }
    for _ in 0..2 {
        retirar(&k.c, &ana, primera).await.unwrap();
        assert_eq!(k.textos(k.e.ana_ventas).await, [""; 0]);
    }
}

#[tokio::test]
async fn una_ia_no_corrige_ni_retira() {
    let k = caso().await;
    let suyo = k.anotar(k.una, decision("Suyo")).await.unwrap().apunte;
    let ia = sesion(k.una);
    for resultado in [
        corregir(&k.c, &ia, suyo, "Otro").await.map(drop),
        retirar(&k.c, &ia, suyo).await,
        restaurar(&k.c, &ia, suyo).await,
    ] {
        assert!(matches!(resultado, Err(ErrorApunte::SinPermiso)));
    }
    assert_eq!(k.textos(k.e.ana_ventas).await, ["Suyo"]);

    // Lo retirado ya no le es visible.
    retirar(&k.c, &sesion(k.e.ana_ventas), suyo).await.unwrap();
    let resultado = restaurar(&k.c, &ia, suyo).await;
    assert!(matches!(resultado, Err(ErrorApunte::NoEncontrado)));
    assert_eq!(historial(&k.c, &ia).await.unwrap(), []);
}

#[tokio::test]
async fn vacio_largo_e_invisible_se_rechazan() {
    let k = caso().await;
    let ana = sesion(k.e.ana_ventas);
    let id = k.anotar(k.una, decision("Bueno")).await.unwrap().apunte;
    let largo = "ñ".repeat(601);
    for texto in [
        "",
        " \n ",
        "con\u{200b}invisible",
        "con\u{7}control",
        &largo,
    ] {
        let agregado = k.anotar(k.una, decision(texto)).await;
        assert!(matches!(agregado, Err(ErrorApunte::NoValido(_))), "{texto}");
        let corregido = corregir(&k.c, &ana, id, texto).await;
        assert!(
            matches!(corregido, Err(ErrorApunte::NoValido(_))),
            "{texto}"
        );
    }
    k.anotar(k.una, decision(&largo[2..])).await.unwrap();

    let resumen = "ñ".repeat(1_501);
    let sesion_de = |texto| nuevo(Seccion::Sesion, texto);
    let resultado = k.anotar(k.una, sesion_de(&resumen)).await;
    assert!(matches!(resultado, Err(ErrorApunte::NoValido(_))));
    k.anotar(k.una, sesion_de(&resumen[2..])).await.unwrap();
    k.anotar(k.una, decision("En\r\n\tuna sola\u{2028}línea"))
        .await
        .unwrap();
    assert_eq!(k.textos(k.una).await[0], "En una sola línea");
}

#[tokio::test]
async fn contexto_md_cabe_en_800_tokens() {
    let k = caso().await;
    k.llenar(2_000, 2, 600).await;
    for quien in [k.e.ana_ventas, k.una] {
        let md = k.md(quien).await;
        let tokens = tokens_aprox(&md);
        assert!((700..=800).contains(&tokens), "{tokens}\n{md}");
        let titulos: Vec<&str> = md.lines().filter(|l| l.starts_with("## ")).collect();
        assert_eq!(
            titulos,
            [
                "## Quién es",
                "## Preferencias",
                "## Pendientes",
                "## Decisiones",
                "## Última sesión"
            ]
        );
        // De cada una, lo más nuevo.
        for numero in 1996..=2000 {
            assert!(md.contains(&format!("- apunte {numero} ")), "{md}");
        }
        assert!(
            md.ends_with("\nHay más apuntes: búscalos en el contexto.\n"),
            "{md}"
        );
    }
}

#[tokio::test]
async fn buscar_encuentra_sin_acentos() {
    let k = caso().await;
    let id = k
        .anotar(k.una, decision("La facturación se hace los lunes"))
        .await
        .unwrap()
        .apunte;
    k.anotar(k.una, nuevo(Seccion::Sesion, "Se revisó el almacén"))
        .await
        .unwrap();

    for consulta in ["facturacion", "FACTURACIÓN lunes", "\"los lunes\" OR nada"] {
        let hallados = buscar_apuntes(&k.c, &sesion(k.otra), consulta).await;
        let ids: Vec<Uuid> = hallados.unwrap().iter().map(|a| a.id).collect();
        assert_eq!(ids, [id], "{consulta}");
    }
    for consulta in ["", "-lunes", "inexistente"] {
        let hallados = buscar_apuntes(&k.c, &sesion(k.una), consulta).await;
        assert_eq!(hallados.unwrap(), [], "{consulta}");
    }

    retirar(&k.c, &sesion(k.e.ana_ventas), id).await.unwrap();
    for quien in [k.e.ana_ventas, k.una] {
        let hallados = buscar_apuntes(&k.c, &sesion(quien), "facturacion").await;
        assert_eq!(hallados.unwrap(), []);
    }

    k.llenar(300, 2, 600).await;
    let hallados = buscar_apuntes(&k.c, &sesion(k.una), "apunte").await;
    let hallados = hallados.unwrap();
    let tokens = tokens_aprox(&serde_json::to_string(&hallados).unwrap());
    assert!(hallados.len() >= 3 && tokens <= 1_500, "{tokens}");
}

#[tokio::test]
async fn token_revocado_no_anota() {
    let k = caso().await;
    let ana = sesion(k.e.ana_ventas);
    let id = k.anotar(k.una, decision("Antes")).await.unwrap().apunte;
    sqlx::query("UPDATE tokens SET revocado = true")
        .execute(&k.b.propietario)
        .await
        .unwrap();

    for resultado in [
        k.anotar(k.una, decision("Después")).await.map(drop),
        corregir(&k.c, &ana, id, "Después").await.map(drop),
        retirar(&k.c, &ana, id).await,
        restaurar(&k.c, &ana, id).await,
        contexto_md(&k.c, &ana).await.map(drop),
        apuntes::activos(&k.c, &ana).await.map(drop),
        historial(&k.c, &ana).await.map(drop),
        buscar_apuntes(&k.c, &ana, "antes").await.map(drop),
        buscar_apuntes(&k.c, &ana, "").await.map(drop),
    ] {
        assert!(matches!(
            resultado,
            Err(ErrorApunte::Sesion(ErrorSesion::Invalido))
        ));
    }
}

async fn mandar(c: &Cliente, ruta: &str, cuerpo: Value) -> (StatusCode, Value) {
    let peticion = Request::post(ruta).header(header::CONTENT_TYPE, "application/json");
    let respuesta = c.enviar(peticion, Body::from(cuerpo.to_string())).await;
    let (codigo, cuerpo) = leer(respuesta).await;
    (codigo, serde_json::from_str(&cuerpo).unwrap_or(Value::Null))
}

/// Por las rutas, con tokens de solo lectura: anotar no pide permiso de subir.
#[tokio::test]
async fn las_rutas_hacen_lo_mismo() {
    let k = caso().await;
    let ana = Cliente::nuevo(&k.b, k.e.ana_ventas).await;
    let ia = Cliente::nuevo(&k.b, k.una).await;
    let suelta = Cliente::nuevo(&k.b, k.e.ia_ventas).await;
    const APUNTES: &str = "/api/contexto/apuntes";
    let cuerpo = json!({
        "seccion": "decisiones", "texto": "Texto delicado", "fuentes": [k.e.cotizacion.id],
    });

    let (codigo, agregado) = mandar(&ia, APUNTES, cuerpo.clone()).await;
    assert_eq!(
        (codigo, &agregado["repetido"]),
        (StatusCode::CREATED, &json!(false))
    );
    let (codigo, otra_vez) = mandar(&ia, APUNTES, cuerpo.clone()).await;
    assert_eq!(
        (codigo, &otra_vez["repetido"]),
        (StatusCode::OK, &json!(true))
    );
    let id = agregado["apunte"].as_str().unwrap();
    assert_eq!(otra_vez["apunte"], id);

    let (codigo, error) = mandar(&suelta, APUNTES, cuerpo).await;
    assert_eq!(codigo, StatusCode::CONFLICT);
    assert_eq!(
        error["error"],
        "Esta IA no está conectada a nombre de una persona."
    );
    for (malo, esperado) in [
        (
            json!({ "seccion": "otra", "texto": "x" }),
            StatusCode::BAD_REQUEST,
        ),
        (json!({ "seccion": "persona" }), StatusCode::BAD_REQUEST),
        (
            json!({ "seccion": "persona", "texto": "" }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({ "seccion": "persona", "texto": "x", "fuentes": [k.e.factura.id] }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "seccion": "persona", "texto": "x".repeat(40_000) }),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        assert_eq!(mandar(&ia, APUNTES, malo).await.0, esperado);
    }

    let respuesta = ana.peticion("/api/contexto.md").await;
    let cabecera = |nombre| respuesta.headers()[nombre].to_str().unwrap().to_owned();
    assert_eq!(
        cabecera(header::CONTENT_TYPE),
        "text/markdown; charset=utf-8"
    );
    assert_eq!(
        cabecera(header::CONTENT_DISPOSITION),
        "attachment; filename=\"contexto.md\""
    );
    assert!(leer(respuesta).await.1.contains("- Texto delicado ("));
    for ruta in [
        "/api/contexto",
        "/api/contexto/historial",
        "/api/contexto/buscar?q=delicado",
    ] {
        let (codigo, cuerpo) = ia.get(ruta).await;
        assert_eq!(codigo, StatusCode::OK, "{ruta}");
        assert!(cuerpo.contains("Texto delicado"), "{ruta}: {cuerpo}");
    }

    let accion = |id: &str, accion: &str| format!("{APUNTES}/{id}/{accion}");
    let nuevo_texto = json!({ "texto": "Corregido y delicado" });
    for (que, cuerpo) in [
        ("corregir", nuevo_texto.clone()),
        ("retirar", Value::Null),
        ("restaurar", Value::Null),
    ] {
        let (codigo, _) = mandar(&ia, &accion(id, que), cuerpo.clone()).await;
        assert_eq!(codigo, StatusCode::FORBIDDEN, "{que}");
        for otro in [Uuid::new_v4().to_string(), "nada".to_owned()] {
            let (codigo, _) = mandar(&ana, &accion(&otro, que), cuerpo.clone()).await;
            assert_eq!(codigo, StatusCode::NOT_FOUND, "{que}");
        }
    }
    let (codigo, corregido) = mandar(&ana, &accion(id, "corregir"), nuevo_texto.clone()).await;
    assert_eq!(codigo, StatusCode::CREATED);
    let (codigo, _) = mandar(&ana, &accion(id, "corregir"), nuevo_texto).await;
    assert_eq!(codigo, StatusCode::CONFLICT);
    let corregido = corregido["apunte"].as_str().unwrap();
    for (id, que) in [(corregido, "retirar"), (id, "restaurar")] {
        let (codigo, _) = mandar(&ana, &accion(id, que), Value::Null).await;
        assert_eq!(codigo, StatusCode::NO_CONTENT, "{que}");
    }
    k.llenar(200, 0, 20).await;
    let otro = json!({ "seccion": "persona", "texto": "uno de más" });
    let (codigo, _) = mandar(&ia, APUNTES, otro).await;
    assert_eq!(codigo, StatusCode::TOO_MANY_REQUESTS);

    // Queda quién y qué apunte, no lo que dice.
    let registro: String = sqlx::query_scalar(
        "SELECT string_agg(accion || ' ' || detalle, E'\n') FROM auditoria WHERE accion LIKE 'POST%'",
    )
    .fetch_one(&k.b.propietario)
    .await
    .unwrap();
    assert!(
        registro.contains(id) && registro.contains(corregido),
        "{registro}"
    );
    assert!(!registro.contains("delicado"), "{registro}");
}
