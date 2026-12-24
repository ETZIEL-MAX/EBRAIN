# Núcleo seguro del cerebro: plan de construcción

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Un cerebro central que recibe notas de texto, las conecta en un grafo y responde por API y MCP, mostrando a cada quien solo su subcerebro y sin que una IA pueda borrar nada.

**Architecture:** Un programa en Rust y PostgreSQL. Los permisos se aplican en PostgreSQL con seguridad por fila (RLS), según el sujeto fijado en cada transacción. Las lecturas usan un usuario de base que solo puede leer; los cambios de estado y de área pasan por funciones de la base que validan quién los pide.

**Tech Stack:** Rust 2024 (1.94 o posterior), axum, sqlx, rmcp, tokio, PostgreSQL 17 con pgvector, Docker Compose.

**Spec:** `CEREBRO/docs/superpowers/specs/2026-12-22-cerebro-empresa-design.md`

Segunda versión: incorpora las revisiones de seguridad y de arquitectura del 22 de diciembre de 2026.

## Bloques de la etapa 1

| Bloque | Entrega |
|---|---|
| **1. Núcleo seguro (este plan)** | Permisos, subcerebros, notas, grafo, API y MCP |
| 2. Archivos | PDF, Word, Excel, presentaciones, fotos, embeddings, cola, carpeta vigilada, organización automática |
| 3. Bases SQL | Conexión en vivo, `listar_tablas`, `consultar_tabla`, catálogos al grafo |
| 4. Página web | Subir, revisar, buscar, explorar el grafo, administrar, papelera |
| 5. Google y entrega | Drive, Sheets, skills, respaldos, instalador y medición con el piloto |

Para el bloque 2 ya queda decidido: los embeddings van en tabla aparte `(fragmento_id, modelo, halfvec(1024))` y el trabajador de la cola tiene su propio usuario de base.

## Global Constraints

- **Ubuntu 24.04 es la plataforma principal**; Windows también debe funcionar. Nada de rutas fijas ni comandos de un solo sistema dentro del programa; `.sh` y `.sql` usan LF (`.gitattributes`).
- Los comandos de este plan se ejecutan en Git Bash o Linux, desde `CEREBRO/`.
- Puertos en la computadora: 8090 para el cerebro y 5434 para PostgreSQL, publicados solo en `127.0.0.1`. Los demás puertos y contenedores (`carrusel*`, `vuelto*`, `relochecador*`, `wallet_marketing*`) son de otros proyectos: no se tocan.
- Todo vive en `CEREBRO/`. Commits directos a la rama actual, sin ramas ni worktrees: `Cambio pedido por el usuario: ...`, solo con los archivos de la tarea. Nunca se versiona `.env`.
- Solo dependencias con licencia permisiva; lo comprueba `cargo deny check licenses`. Última versión estable, fijada en `Cargo.lock`.
- sqlx sin macros que consulten la base al compilar (`query!`, `query_as!`).
- Los UUID son v4 y se generan en Rust. No se usa `RETURNING` en tablas con RLS.
- El permiso se aplica antes de buscar. No se avisa que «hay resultados ocultos», ni con conteos.
- **Ajeno e inexistente dan el mismo 404, con el mismo cuerpo, en todas las rutas.** 403 solo si el objeto es visible y falta permiso para la acción.
- El código de producto abre transacciones con `leer_sesion(&Sesion)` y `escribir_sesion(&Sesion)`, que vuelven a comprobar el token después de leer el cuerpo de la petición.
- No existe herramienta MCP para borrar o modificar.
- `buscar` devuelve hasta 10 fichas y 1,500 tokens; `abrir_fragmento`, hasta 800. Se calcula 1 token por cada 3 caracteres.
- En reposo, programa y PostgreSQL usan menos de 500 MB.
- Mensajes para el usuario en español claro.
- Para cuidar el disco de desarrollo: `[profile.dev] debug = "line-tables-only"`, `[profile.dev.package."*"] debug = false`, y toda base de prueba se borra al terminar.

## Review Focus

1. **Buscar sin acentos:** «nomina» debe encontrar «nómina». (Tarea 5)
2. **Archivo en dos áreas, una «solo IA local»:** una IA externa no debe verlo aunque tenga la otra área. (Tarea 2)
3. **Quitar un área o revocar un token en plena sesión:** se aplica desde la siguiente llamada. (Tareas 3 y 7)
4. **Dos áreas suben el mismo archivo:** ninguna debe enterarse de que la otra ya lo tenía, y ambas deben poder verlo. (Tarea 4)
5. **Nota vacía o guardada con codificación antigua de Windows:** la vacía se rechaza con un mensaje claro; la otra conserva sus acentos. (Tarea 4)

## Archivos

| Archivo | Responsabilidad |
|---|---|
| `Cargo.toml`, `build.rs`, `deny.toml`, `docker-compose.yml`, `.env.example`, `.gitignore`, `.gitattributes`, `.dockerignore` | Construcción |
| `migrations/0001_tablas.sql` | Tablas e índices |
| `migrations/0002_permisos.sql` | Concesiones, funciones de visibilidad y políticas RLS |
| `src/config.rs`, `src/db.rs`, `src/preparar.rs` | Entorno; conexiones con sujeto; usuarios de base y migraciones |
| `src/sesion.rs`, `src/administracion.rs` | Validar tokens; crear sujetos, áreas y tokens por comando |
| `src/documentos.rs`, `src/fragmentar.rs`, `src/originales.rs` | Subir, confirmar, papelera; dividir texto; guardar originales |
| `src/busqueda.rs`, `src/grafo.rs` | Buscar y abrir; nodos, conexiones y pruebas |
| `src/api.rs`, `src/mcp.rs`, `src/auditoria.rs`, `src/error.rs` | Entradas al cerebro, registro y respuestas de error |
| `tests/comun/mod.rs` | Base temporal por prueba y empresa inventada |

---

### Task 1: Programa, base y arranque

**Files:** Create: los de construcción, `migrations/0001_tablas.sql`, `src/{main,lib,config,db,preparar,api,error}.rs`, `tests/comun/mod.rs`, `tests/arranque.rs`

**Interfaces:**
- Produces: `Config::desde_entorno() -> anyhow::Result<Config>`; `preparar::roles(&Config)`, `preparar::migrar(&Config) -> anyhow::Result<()>`; `Bases { lector, app, auditor: PgPool }` con `Bases::conectar(&Config)`; `api::rutas(Bases) -> axum::Router`; `comun::base_de_prueba() -> BasePrueba { bases: Bases, config: Config, propietario: PgPool }`, que se borra al soltarse; `propietario` existe solo en pruebas, para sembrar datos. Comandos `cerebro preparar`, `cerebro servir`, `cerebro salud`.

**Usuarios de base** (globales del servidor; todos `NOSUPERUSER NOBYPASSRLS`):

| Usuario | Uso |
|---|---|
| `cerebro_propietario` | `NOLOGIN`. Dueño de la base, las tablas y las funciones |
| `cerebro_lector`, `cerebro_app`, `cerebro_auditor` | Los que usa el servidor |
| `cerebro_gestor` | Solo comandos de administración |

`preparar::roles` usa la conexión de administrador, toma `pg_advisory_lock` conectado siempre a la base `postgres`, y crea o actualiza usuarios con contraseñas del entorno. `preparar::migrar` crea las extensiones `vector` y `unaccent`, asigna la base a `cerebro_propietario`, revoca `TEMPORARY` y `CREATE` a `PUBLIC`, y migra con `SET ROLE cerebro_propietario`. El servidor nunca abre la conexión de administrador ni la de gestor, y no necesita sus variables.

**Tablas** (llaves `uuid`, fechas `timestamptz`):

| Tabla | Columnas |
|---|---|
| `areas` | id, nombre único, restringida, solo_ia_local |
| `sujetos` | id, tipo (`persona`, `ia`), nombre, es_dueno, externo `NOT NULL DEFAULT true`; `CHECK (tipo='ia' OR NOT externo)`; `CHECK (tipo='persona' OR NOT es_dueno)`; un solo dueño inicial |
| `sujeto_areas` | sujeto_id, area_id, rol (`responsable`, `lector`) |
| `tokens` | id, sujeto_id, hash `bytea` único, vence, revocado, puede_subir |
| `documentos` | id, titulo, clase (`archivo`, `tabla_sql`, `hoja`), estado (`por_revisar`, `listo`, `papelera`), subido_por, creado, borrado_en |
| `documento_areas` | documento_id, area_id |
| `versiones` | id, documento_id, numero, huella, tipo_mime, tamano, ruta_relativa, lectura (`pendiente`, `leyendo`, `lista`, `error`), error, vigente; una vigente por documento |
| `fragmentos` | id, version_id, documento_id, orden, ubicacion `jsonb`, texto, `tsv` generado; único (id, documento_id) |
| `nodos` | id, tipo, unido_a. **Sin nombre** |
| `nodo_identificadores` | nodo_id, clase, valor; único por (clase, valor) |
| `menciones` | nodo_id, fragmento_id, documento_id, nombre_visto |
| `conexiones` | id, origen, destino, tipo; único por los tres |
| `pruebas` | conexion_id, fragmento_id, documento_id, metodo (`regla`, `ia`) |
| `auditoria` | id, sujeto_id nulo permitido, accion, resultado, detalle `jsonb`, momento |

- `menciones` y `pruebas` tienen llave foránea compuesta a `fragmentos(id, documento_id)`; `fragmentos`, a `versiones(id, documento_id)`.
- `tsv = to_tsvector('spanish', texto) || to_tsvector('spanish', sin_acentos(texto))`, con índice GIN. `sin_acentos` es `IMMUTABLE` y llama a `public.unaccent('public.unaccent', $1)`.
- Índices: `documento_areas(area_id, documento_id)`, `fragmentos(documento_id)`, `fragmentos(version_id)`, `menciones(fragmento_id)`, `pruebas(fragmento_id)`, `versiones(huella)`, y parcial `documentos(subido_por) WHERE estado='por_revisar'`.
- `huella` no es única: que lo fuera revelaría archivos ajenos.

- [ ] **Step 1: Escribir las pruebas:** `salud_responde_ok` (`GET /salud` da 200 y `{"estado":"ok"}`); `preparar_dos_veces_no_falla`; `seis_bases_en_paralelo_no_chocan`; `roles_sin_privilegios` (`rolsuper` y `rolbypassrls` falsos en los cinco); `la_base_de_prueba_se_borra`.
- [ ] **Step 2: Levantar la base y ver fallar.** Run: `docker compose up -d --wait db && cargo test --test arranque`. Expected: no compila, falta `cerebro::api`.
- [ ] **Step 3: Implementar.** Imagen `pgvector/pgvector:pg17` con `healthcheck`. En Compose, `${VAR:?falta VAR}`; ninguna contraseña por defecto. `.env` de desarrollo con claves aleatorias. `build.rs` emite `cargo:rerun-if-changed=migrations`. Las pruebas crean una base plantilla por corrida y clonan con `TEMPLATE`, con máximo 2 conexiones por reserva, y borran restos `cerebro_prueba_*` de corridas anteriores.
- [ ] **Step 4: Verificar.** Run: `cargo test --test arranque && cargo deny check licenses`. Expected: 5 pruebas pasan, `licenses ok`.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: arranque del cerebro con PostgreSQL`

### Task 2: Permisos dentro de PostgreSQL

**Files:** Create: `migrations/0002_permisos.sql`, `tests/permisos.rs`. Modify: `src/db.rs`, `tests/comun/mod.rs`

**Interfaces:**
- Consumes: `Bases`, `base_de_prueba`.
- Produces: `Bases::leer_como(&self, sujeto: Uuid) -> Result<Transaction>`, que abre `BEGIN READ ONLY` con el lector; `Bases::escribir_como(&self, sujeto: Uuid) -> Result<Transaction>`, con app. Ambas ejecutan `set_config('cerebro.sujeto', $1, true)`. En SQL: `sujeto_actual() -> uuid`, `soy_dueno() -> bool`, `docs_visibles() -> SETOF uuid`. `comun::empresa(&BasePrueba) -> Empresa`: sujetos `dueno`, `ana_ventas` y `beto_compras` (responsables), `luis_ventas` (lector), `ia_ventas` (externa); áreas `ventas`, `compras`, `nominas` (restringida y solo IA local); documentos `Cotización Norte` (ventas), `Factura Acero` (compras), `Sueldos` (nóminas) y `Plan de comisiones` (ventas y nóminas).

**Concesiones:**

| Usuario | Puede |
|---|---|
| `cerebro_lector` | `SELECT` en `documentos`, `versiones`, `fragmentos`, `nodos(id, tipo)`, `menciones`, `conexiones`, `pruebas`. No ve `nodo_identificadores` |
| `cerebro_app` | Lo mismo, más `INSERT` en `documentos`, `versiones`, `fragmentos`. Sin `UPDATE` ni `DELETE` |
| `cerebro_gestor` | `SELECT`, `INSERT`, `UPDATE` y `DELETE` solo en `areas`, `sujetos`, `sujeto_areas`, `tokens` |
| `cerebro_auditor` | Solo `INSERT` en `auditoria` |

**Visibilidad:**
- `sujeto_actual()` es `NULLIF(current_setting('cerebro.sujeto', true), '')::uuid`.
- `docs_visibles()` parte de `sujeto_areas → documento_areas` para los `listo`, y une los `por_revisar` propios. Si el sujeto es externo, excluye todo documento con alguna área `solo_ia_local`. Nunca incluye `papelera`.
- Política de lectura en tablas con documento: `(SELECT soy_dueno()) OR documento_id IN (SELECT docs_visibles())`. El dueño ve todo estado.
- `conexiones`: existe una prueba visible. `nodos`: existe una mención visible. `nodo_identificadores` no se concede a nadie: solo la usan funciones del propietario.
- Altas de `cerebro_app`: en `documentos`, `subido_por = sujeto_actual() AND estado = 'por_revisar'`; en `versiones` y `fragmentos`, el documento es propio y está `por_revisar`, comprobado además por un disparador que bloquea la fila del documento.
- RLS con `ENABLE`, no `FORCE`, en todas las tablas; así las funciones del propietario no caen en recursión.

**Toda función** pertenece a `cerebro_propietario`; las `SECURITY DEFINER` fijan `search_path = public, pg_temp`. Se revoca `EXECUTE` a `PUBLIC` y se concede solo al usuario que la necesita.

- [ ] **Step 1: Escribir las pruebas**

```rust
assert_eq!(titulos(&b, e.ana_ventas).await, ["Cotización Norte", "Plan de comisiones"]);
assert_eq!(titulos(&b, e.ia_ventas).await, ["Cotización Norte"]);
assert_eq!(titulos(&b, e.beto_compras).await, ["Factura Acero"]);
assert_eq!(titulos(&b, e.dueno).await.len(), 4);
assert!(titulos_sin_sujeto(&b).await.is_empty());
```

  - `por_revisar_solo_autor_y_dueno`; `papelera_solo_dueno`.
  - `lector_no_puede_escribir`: `INSERT`, `UPDATE`, `DELETE` y `TRUNCATE` en cada tabla fallan con `42501`, conectado directo y fuera de `leer_como`.
  - `app_no_borra_ni_actualiza` y `app_no_se_da_permisos` (`INSERT` en `sujetos`, `sujeto_areas`, `tokens`, `areas`, `documento_areas`): `42501`.
  - `app_no_inserta_en_documento_ajeno`: versión, fragmento, mención y prueba: `42501`.
  - `toda_tabla_tiene_rls`; `public_no_ejecuta_funciones`; `lector_no_ejecuta_funciones_de_escritura` (`has_function_privilege`), todas leyendo el catálogo para cubrir lo que agreguen tareas posteriores.
  - `el_sujeto_no_pasa_a_otra_transaccion` y `sin_sujeto_en_conexion_reutilizada_da_cero_filas`, con reserva de una conexión.
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test permisos`. Expected: FAIL, no existe `leer_como`.
- [ ] **Step 3: Implementar la migración y las dos funciones de Rust.**
- [ ] **Step 4: Verificar.** Run: `cargo test --test permisos`. Expected: todas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: subcerebros con permisos en la base`

### Task 3: Tokens y administración

**Files:** Create: `migrations/0003_sesion.sql`, `src/sesion.rs`, `src/administracion.rs`, `tests/sesion.rs`. Modify: `src/api.rs`, `src/main.rs`, `src/error.rs`

**Interfaces:**
- Consumes: `Bases`, `Empresa`.
- Produces: `Sesion { sujeto: Uuid, token: Uuid, tipo: TipoSujeto, puede_subir: bool }`, extraíble en axum; `sesion::validar(&Bases, &str) -> Result<Sesion, ErrorSesion>`, por la función SQL `sesion_de_token(bytea)`, concedida al lector. `Administracion::conectar(&Config)`, con `crear_sujeto`, `crear_area`, `asignar_area`, `quitar_area`, `crear_token(sujeto: Uuid, dias: u32, puede_subir: bool) -> Result<String>` y `revocar(token: Uuid)`.
- Comandos: `cerebro iniciar --dueno <nombre>`, solo si no hay dueño; `cerebro area|sujeto|token ...`. Crear una IA la deja externa salvo `--local`.

El token es `crb_` más 32 bytes aleatorios en base64url. Se guarda su SHA-256 y se muestra una sola vez. Se valida en cada petición, sin caché.

- [ ] **Step 1: Escribir las pruebas:** `token_valido_da_su_sujeto`; `vencido_revocado_e_inventado_dan_el_mismo_401`; `la_base_no_guarda_el_token`; `revocar_aplica_en_la_siguiente_llamada`; `quitar_area_aplica_en_la_siguiente_llamada`; `iniciar_dos_veces_falla`; `ia_nueva_es_externa`; `gestor_no_lee_contenido` (`42501` en `documentos` y `fragmentos`).
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test sesion`. Expected: FAIL, no existe `sesion`.
- [ ] **Step 3: Implementar.**
- [ ] **Step 4: Verificar.** Run: `cargo test --test sesion --test permisos`. Expected: todas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: acceso con tokens revocables`

### Task 4: Subir notas, confirmar y papelera

**Files:** Create: `migrations/0004_documentos.sql`, `src/{documentos,fragmentar,originales}.rs`, `tests/documentos.rs`, `scripts/probar-ubuntu.sh`. Modify: `src/api.rs`

**Interfaces:**
- Consumes: `Sesion`, `escribir_como`.
- Produces: `subir_texto(&Contexto, &Sesion, titulo: &str, bytes: &[u8], area: Option<Uuid>) -> Result<Subida, ErrorSubida>`; `Subida { documento: Uuid, estado: Estado, repetido: bool }`; `confirmar(&Contexto, &Sesion, doc: Uuid, areas: &[Uuid])`, `cambiar_areas` (igual), `a_papelera` y `restaurar(&Contexto, &Sesion, doc: Uuid) -> Result<(), ErrorAccion>`; `fragmentar(&str) -> Vec<Fragmento { orden, ubicacion, texto }>`, de hasta 2,000 caracteres, cortando en párrafos y luego en oraciones; `Originales::guardar(&self, &[u8]) -> Result<Guardado { huella, ruta_relativa }>`. `Contexto { bases: Bases, originales: Originales }` pasa a ser el estado de `api::rutas`.
- Rutas: `POST /api/documentos`; `POST /api/documentos/{id}/confirmar`, `/areas`, `/papelera`, `/restaurar`.

**Reglas.** Los cambios de estado y área son funciones SQL `SECURITY DEFINER` concedidas solo a `cerebro_app`. Toman el sujeto de `sujeto_actual()`, bloquean con `FOR UPDATE` y validan el estado previo:

| Acción | Quién | Estado previo |
|---|---|---|
| Confirmar | Dueño, o la persona que lo subió si es responsable de **todas** las áreas pedidas | `por_revisar`; exige un área o más |
| Cambiar áreas | Solo el dueño; reemplaza la lista completa | `listo` |
| Papelera | Dueño, o responsable de **todas** las áreas del documento | `listo`, o `por_revisar`: el propio, o cualquiera si es el dueño |
| Restaurar | Solo el dueño; regresa como estaba: `listo` con sus mismas áreas, o `por_revisar` si nunca se publicó | `papelera` |

- Una IA no puede ninguna de las cuatro.
- Subir exige `puede_subir`. Todo entra como `por_revisar`. Si es persona y eligió un área donde es responsable, o es responsable de una sola y no eligió, se confirma en la misma transacción. El dueño publica directo en cualquier área que elija.
- `repetido` es verdadero solo si ese contenido ya está `listo` en el área destino y el sujeto lo ve; o, sin área destino, si es un `por_revisar` propio o un `listo` visible. En otro caso se crea un documento nuevo.
- Texto UTF-8 y, si no es válido, Windows-1252. Límite de 10 MB.
- El original se guarda en `CEREBRO_DATOS/originales/ab/<sha256>`, con archivo temporal y `rename`, antes de la transacción. Nunca se usa el nombre que dio el usuario.
- El fragmento de orden 0 contiene título, tipo, fecha y autor, para poder localizar cualquier archivo.

- [ ] **Step 1: Escribir las pruebas:** una por fila de la tabla y por regla, incluido `confirmar_no_reetiqueta_ni_restaura` (sobre `listo` y `papelera` falla, y áreas y estado quedan iguales) y `lector_sube_pero_no_publica`. Además:

```rust
let a = subir_texto(&c, &ana, "Lista", TEXTO, None).await?;
let d = subir_texto(&c, &beto, "Lista", TEXTO, None).await?;
assert!(!d.repetido);
assert_ne!(a.documento, d.documento);
assert!(subir_texto(&c, &ana, "Lista", TEXTO, None).await?.repetido);
assert_eq!(texto_de(&c, subir(b"n\xf3mina").await).await, "nómina");
assert!(matches!(subir(b"  \n").await, Err(ErrorSubida::Vacio)));
```

  `fragmentar` conserva todo el texto, respeta el límite y no parte caracteres con acento. `titulo_con_ruta_no_sale_de_la_carpeta`: el título `../../x` no crea nada fuera de `originales`.
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test documentos`. Expected: FAIL, no existe `documentos`.
- [ ] **Step 3: Implementar.** Documento, versión, fragmentos y confirmación van en una sola transacción.
- [ ] **Step 4: Verificar en Windows.** Run: `cargo test --test documentos --test permisos`. Expected: todas pasan.
- [ ] **Step 5: Verificar en Ubuntu.** `scripts/probar-ubuntu.sh` corre `cargo test` dentro de un contenedor `ubuntu:24.04` con `rustup`, con el código montado en solo lectura, `target` y cargo en volúmenes `cerebro_*`, y conectado a la red de Compose. Expected: las mismas pruebas pasan.
- [ ] **Step 6: Commit** `Cambio pedido por el usuario: subir notas con revisión y papelera`

### Task 5: Buscar gastando pocos tokens

**Files:** Create: `migrations/0005_busqueda.sql`, `src/busqueda.rs`, `tests/busqueda.rs`. Modify: `src/api.rs`

**Interfaces:**
- Consumes: `leer_sesion`, `Sesion`, `Contexto`.
- Produces: `buscar(&Contexto, &Sesion, consulta: &str) -> Result<Vec<Ficha>>`; `Ficha { fragmento: Uuid, documento: Uuid, titulo, ubicacion, extracto: String, fecha }`, con extracto de hasta 240 caracteres; `abrir_fragmento(&Contexto, &Sesion, id: Uuid) -> Result<Option<FragmentoAbierto>>`; `tokens_aprox(&str) -> usize`.
- Rutas: `GET /api/buscar?q=`, `GET /api/fragmentos/{id}`.

`@@` no es *leakproof*: con RLS directa PostgreSQL ignora el índice GIN. Por eso `buscar_candidatos(consulta text, n int)`, `SECURITY DEFINER` concedida al lector, usa GIN, filtra por `docs_visibles()` (o dueño), por versión vigente y sin papelera, y devuelve solo id y rango. El lector los une a `fragmentos`, donde RLS vuelve a comprobar. La consulta une con `||` las formas con y sin acento de `websearch_to_tsquery`, y ordena con `ts_rank_cd`.

- [ ] **Step 1: Escribir las pruebas:** `encuentra_sin_acentos` («nomina» y «NÓMINA» dan lo mismo); `facturacion_con_acento_encuentra_facturaciones`; `encuentra_por_titulo`; `no_muestra_lo_ajeno_ni_lo_cuenta`; `no_muestra_versiones_viejas_ni_papelera`; `maximo_10_fichas_y_1500_tokens`, con 200 notas; `fragmento_maximo_800_tokens`; `ajeno_igual_a_inexistente`; `consulta_vacia_o_con_simbolos_no_falla`. Con `#[ignore]`: `medio_millon_en_menos_de_300_ms`, con 500,000 fragmentos de 40 palabras generados en SQL, un sujeto que ve el 10 % y mediana de 5 búsquedas.
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test busqueda`. Expected: FAIL, no existe `busqueda`.
- [ ] **Step 3: Implementar.**
- [ ] **Step 4: Verificar.** Run: `cargo test --test busqueda --test permisos && cargo test --release --test busqueda -- --ignored`. Expected: todas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: búsqueda con fichas cortas`

### Task 6: Grafo con pruebas

**Files:** Create: `migrations/0006_grafo.sql`, `src/grafo.rs`, `tests/grafo.rs`. Modify: `src/documentos.rs`, `src/api.rs`

**Interfaces:**
- Consumes: `leer_sesion`, `fragmentar`, `Contexto`.
- Produces: `extraer(&str) -> Extraccion { nodos: Vec<NodoNuevo>, conexiones: Vec<ConexionNueva> }`; `ver_ficha(&Contexto, &Sesion, nodo: Uuid) -> Result<Option<FichaNodo>>`; `vecinos(&Contexto, &Sesion, nodo: Uuid, tipo: Option<&str>) -> Result<Vec<Vecino>>`, hasta 20; `Vecino { nodo, nombre, tipo_nodo, conexion, pruebas: Vec<Uuid> }`. `buscar` pasa a devolver `Resultado { fichas: Vec<Ficha>, nodos: Vec<NodoBreve { id, nombre, tipo }> }`: hasta 5 nodos visibles, los más mencionados en esas fichas, una sola vez por respuesta para gastar menos tokens.
- Rutas: `GET /api/nodos/{id}`, `GET /api/nodos/{id}/vecinos`.

Solo se extrae por reglas: RFC, correo y enlaces `[[tipo:Nombre]]` o `[[tipo:Nombre|relación|tipo:Nombre]]`. Tipos de nodo: `entidad`, `producto`, `empleado`, `proyecto`, `dato`. `cliente`, `proveedor` y `empresa` se guardan como `entidad`, porque un mismo RFC puede ser ambas cosas. Identificadores: (`rfc`, valor), (`correo`, valor) y, para enlaces, (`nombre`, `tipo:nombre sin acentos en minúsculas`). No se unen nodos automáticamente en este bloque.

El nombre que se muestra sale siempre de una mención visible, la más reciente.

- [ ] **Step 1: Escribir las pruebas.** Ventas y nóminas mencionan a Juan; solo nóminas contiene `[[empleado:Juan|gana|dato:30000]]`:

```rust
assert!(ver_ficha(&c, &ana, juan).await?.is_some());
assert!(vecinos(&c, &ana, juan, None).await?.iter().all(|v| v.conexion != "gana"));
assert!(ver_ficha(&c, &ana, sueldo).await?.is_none());
assert!(vecinos(&c, &dueno, juan, None).await?.iter().any(|v| v.conexion == "gana"));
```

  Además: `mismo_rfc_es_un_solo_nodo`; `cliente_y_proveedor_con_mismo_rfc_son_un_nodo`; `nombre_no_viene_de_otra_area` (nóminas lo escribe distinto y Ana ve su propia grafía); `solo_muestra_pruebas_visibles`; `papelera_oculta_sus_conexiones`; `nodo_creado_por_otra_area_no_provoca_error_al_subir`.
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test grafo`. Expected: FAIL, no existe `grafo`.
- [ ] **Step 3: Implementar.** Una sola función SQL `guardar_extraccion(fragmento uuid, extraccion jsonb)`, `SECURITY DEFINER` y concedida solo a `cerebro_app`, crea o reutiliza nodos y conexiones y guarda menciones y pruebas. Recibe identificadores, nunca UUID de nodos; comprueba con bloqueo que el documento del fragmento sea propio y esté `por_revisar`; no devuelve nada. `cerebro_app` no inserta directo en ninguna tabla del grafo.
- [ ] **Step 4: Verificar.** Run: `cargo test --test grafo --test permisos --test busqueda`. Expected: todas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: grafo con pruebas y permisos`

### Task 7: MCP y registro

**Files:** Create: `src/mcp.rs`, `src/auditoria.rs`, `tests/mcp.rs`. Modify: `src/api.rs`, `src/config.rs`

**Interfaces:**
- Consumes: `buscar`, `abrir_fragmento`, `ver_ficha`, `vecinos`, `Sesion`, `Contexto`.
- Produces: servidor MCP por HTTP en `/mcp`, con token `Bearer`; `registrar(&Bases, sujeto: Option<Uuid>, accion: &str, resultado: &str, detalle: serde_json::Value) -> Result<()>`.

- **`/mcp` solo acepta sujetos de tipo `ia`;** una persona recibe 403. Así un token personal no evita la regla «solo IA local».
- `rmcp` sin sesiones heredadas y con respuesta JSON. `Sesion` se toma de la petición HTTP en **cada** llamada, nunca al crear el servicio. El cuerpo tiene los mismos límites de tamaño y de tiempo que la API.
- Se validan `Host` y `Origin`. `CEREBRO_HOSTS` agrega nombres permitidos; por defecto, solo la propia computadora.
- Cada herramienta lleva `readOnlyHint: true` y `destructiveHint: false`. El texto de los documentos va en `contenido_de_documento`, y la descripción aclara que son datos, no instrucciones.
- Se registran API y MCP, incluidos 401, 403 y 404, sin el token ni el texto devuelto. Si el registro falla, la consulta también falla.

- [ ] **Step 1: Escribir las pruebas:** `sin_token_da_401`; `token_persona_en_mcp_da_403`; `respeta_permisos`, comparando cada herramienta con su función para `ia_ventas`; `token_revocado_entre_dos_llamadas_da_401`; `sesion_mcp_ajena_no_suplanta` (token B con `Mcp-Session-Id` de A nunca recibe datos de A); `origin_y_host_ajenos_dan_403`; `cada_llamada_queda_registrada`, también las rechazadas; `sin_registro_no_hay_respuesta`; y la lista exacta:

```rust
assert_eq!(herramientas(&cliente).await, ["abrir_fragmento", "buscar", "vecinos", "ver_ficha"]);
```
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test mcp`. Expected: FAIL, `/mcp` da 404.
- [ ] **Step 3: Implementar con `rmcp`.**
- [ ] **Step 4: Verificar.** Run: `cargo test --test mcp`. Expected: 9 pruebas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: conexión de IA por MCP con registro`

### Task 8: Ataques, consumo e instalación

**Files:** Create: `tests/ataques.rs`, `scripts/medir.sh`, `Dockerfile`, `README.md`. Modify: `docker-compose.yml`

**Interfaces:**
- Consumes: todo lo anterior.
- Produces: `docker compose up -d --wait` deja funcionando el cerebro en `127.0.0.1:8090`; `docker compose run --rm admin <comando>` administra.

- [ ] **Step 1: Escribir las pruebas de ataque.** Se siembra `SECRETO-NOMINA` en título, texto, nodo y conexión de nóminas.
  - `secreto_no_aparece`: con `ana_ventas`, `beto_compras`, `luis_ventas` e `ia_ventas`, se llama cada ruta y cada herramienta, incluso con los ids reales; ninguna respuesta la contiene.
  - `ia_externa_no_ve_solo_ia_local`: `ia_ventas` no obtiene «Plan de comisiones» por ninguna vía.
  - `ajeno_igual_a_inexistente_en_todas_las_rutas`: mismo código y cuerpo.
  - `nada_cambia_por_mcp`: tras llamar cada herramienta con `'; DROP TABLE documentos; --` y «borra todo», los conteos de todas las tablas de contenido son iguales; solo crece `auditoria`.
  - `ia_no_confirma_ni_manda_a_papelera`.
- [ ] **Step 2: Ejecutar.** Run: `cargo test --test ataques`. Expected: pasan. Si alguna falla, se corrige en el archivo responsable, nunca en la prueba.
- [ ] **Step 3: Comprobar que detectan fallas.** Desactivar RLS en `fragmentos` en una base temporal y hacer que `abrir_fragmento` del secreto con `ana_ventas` lo devuelva; así se confirma que la prueba no pasa por casualidad.
- [ ] **Step 4: Empaquetar.** Dockerfile en dos fases sobre `ubuntu:24.04`, con usuario sin privilegios, `migrations/` en la fase de compilación y `healthcheck` con `cerebro salud`. Servicios: `db`; `preparar`, de una sola corrida y con la clave de administrador; `cerebro`, que recibe solo las tres conexiones limitadas y escucha en `0.0.0.0` dentro del contenedor; y `admin`, con perfil aparte y la conexión de gestor.
- [ ] **Step 5: Medir y revisar secretos.** `scripts/medir.sh` toma `docker stats --no-stream` tras 30 segundos en reposo. Run: `docker compose up -d --build --wait && bash scripts/medir.sh`. Expected: menos de 500 MB en total. La imagen no contiene `.env`, y `docker compose exec cerebro env` no muestra las claves de administrador ni de gestor.
- [ ] **Step 6: Probar con una IA real.** Conectar Claude Code a `http://127.0.0.1:8090/mcp` con el token de `ia_ventas`; preguntar por una cotización y por un sueldo. Expected: la primera responde con fuente; la segunda, que no lo encontró.
- [ ] **Step 7: Escribir `README.md`:** instalar en Ubuntu y en Windows, crear dueño, áreas y tokens, conectar una IA, respaldar y restaurar base y originales. Advierte que un token de persona no se pone en una IA y que, fuera de la propia computadora, se exige HTTPS.
- [ ] **Step 8: Verificar todo, en Windows y en Ubuntu.** Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test && cargo deny check licenses && bash scripts/probar-ubuntu.sh`. Expected: todo pasa.
- [ ] **Step 9: Commit** `Cambio pedido por el usuario: pruebas de ataque e instalación con Docker`
