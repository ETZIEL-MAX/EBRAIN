# Núcleo seguro del cerebro: plan de construcción

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Un cerebro central que recibe notas de texto, las conecta en un grafo y responde por API y MCP, mostrando a cada quien solo su subcerebro y sin que una IA pueda borrar nada.

**Architecture:** Un programa en Rust y PostgreSQL. Los permisos se aplican en PostgreSQL con seguridad por fila (RLS), según el sujeto fijado en cada transacción. Las lecturas usan un usuario de base que solo puede leer.

**Tech Stack:** Rust 2024, axum, sqlx, rmcp, tokio, PostgreSQL 17 con pgvector, Docker Compose.

**Spec:** `CEREBRO/docs/superpowers/specs/2026-12-22-cerebro-empresa-design.md`

## Bloques de la etapa 1

Cada bloque tiene su propio plan y termina en algo que funciona.

| Bloque | Entrega |
|---|---|
| **1. Núcleo seguro (este plan)** | Permisos, subcerebros, notas, grafo, API y MCP |
| 2. Archivos | PDF, Word, Excel, presentaciones, fotos, embeddings, carpeta vigilada, organización automática |
| 3. Bases SQL | Conexión en vivo, `listar_tablas`, `consultar_tabla`, catálogos al grafo |
| 4. Página web | Subir, revisar, buscar, explorar el grafo, administrar, papelera |
| 5. Google y entrega | Drive, Sheets, skills, respaldos, instalador y medición con el piloto |

## Global Constraints

- **Ubuntu 24.04 es la plataforma principal**; Windows también debe funcionar. Las pruebas pasan en ambos y la imagen de Docker es Linux. Nada de rutas fijas ni comandos de un solo sistema dentro del programa; los `.sh` y `.sql` usan saltos de línea LF (`.gitattributes`).
- Puertos en la computadora: 8090 para el cerebro y 5433 para PostgreSQL. El 8080 y el 6379 ya están ocupados por otro proyecto que no se debe tocar.
- Todo vive en `CEREBRO/`. Las rutas de este plan parten de ahí.
- Commits directos a la rama actual, sin ramas ni worktrees: `Cambio pedido por el usuario: ...`, solo con los archivos de la tarea. Nunca se versiona `.env`.
- Solo dependencias con licencia permisiva; lo comprueba `cargo deny check licenses`. Se usa la última versión estable, fijada en `Cargo.lock`.
- El permiso se aplica antes de buscar. No se avisa que «hay resultados ocultos», ni con conteos.
- No existe herramienta MCP para borrar o modificar.
- `buscar` devuelve hasta 10 fichas y 1,500 tokens; `abrir_fragmento`, hasta 800. Se calcula 1 token por cada 3 caracteres.
- En reposo, programa y PostgreSQL usan menos de 500 MB.
- Mensajes para el usuario en español claro.
- En desarrollo se usa `debug = "line-tables-only"`, porque el equipo tiene poco disco libre.

## Review Focus

1. **Buscar sin acentos:** «nomina» debe encontrar «nómina». (Tarea 5)
2. **Archivo en dos áreas, una «solo IA local»:** una IA externa no debe verlo aunque tenga la otra área. (Tarea 2)
3. **Quitar un área o revocar un token en plena sesión:** se aplica desde la siguiente llamada. (Tarea 3)
4. **Dos áreas suben el mismo archivo:** ninguna debe enterarse de que la otra ya lo tenía, y ambas deben poder verlo. (Tarea 4)
5. **Nota vacía o guardada con codificación antigua de Windows:** la vacía se rechaza con un mensaje claro; la otra conserva sus acentos. (Tarea 4)

## Archivos

| Archivo | Responsabilidad |
|---|---|
| `Cargo.toml`, `deny.toml`, `Dockerfile`, `docker-compose.yml`, `.env.example`, `.gitignore`, `.gitattributes` | Construcción e instalación |
| `migrations/0001_tablas.sql` | Tablas e índices |
| `migrations/0002_permisos.sql` | Usuarios de base, funciones y políticas RLS |
| `src/config.rs`, `src/db.rs` | Variables de entorno; conexiones y transacciones con sujeto |
| `src/sesion.rs` | Tokens y sujetos |
| `src/documentos.rs`, `src/fragmentar.rs` | Subir, confirmar, papelera; dividir texto |
| `src/busqueda.rs`, `src/grafo.rs` | Buscar y abrir; nodos, conexiones y pruebas |
| `src/api.rs`, `src/mcp.rs`, `src/auditoria.rs` | Entradas al cerebro y registro |
| `tests/comun/mod.rs` | Base temporal por prueba y empresa inventada |

---

### Task 1: Programa, base y arranque

**Files:** Create: archivos de construcción, `migrations/0001_tablas.sql`, `src/{main,lib,config,db,api}.rs`, `tests/comun/mod.rs`, `tests/arranque.rs`

**Interfaces:**
- Produces: `Config::desde_entorno() -> anyhow::Result<Config>`; `Bases { admin, app, lector, auditor: PgPool }`; `Bases::conectar(&Config) -> anyhow::Result<Bases>`; `api::rutas(Bases) -> axum::Router`; `comun::base_de_prueba() -> Bases`, que crea una base con nombre único y aplica las migraciones.

Tablas (llaves `uuid`, fechas `timestamptz`):

| Tabla | Columnas |
|---|---|
| `areas` | id, nombre único, restringida, solo_ia_local |
| `sujetos` | id, tipo (`persona`, `ia`), nombre, es_dueno, externo; una `ia` nunca es dueña |
| `sujeto_areas` | sujeto_id, area_id, rol (`responsable`, `lector`) |
| `tokens` | id, sujeto_id, hash único, vence, revocado, puede_subir |
| `documentos` | id, titulo, huella, estado (`por_revisar`, `listo`, `papelera`), subido_por, creado, borrado_en |
| `documento_areas` | documento_id, area_id |
| `fragmentos` | id, documento_id, orden, ubicacion, texto, `tsv` generado |
| `nodos` | id, tipo, nombre, identificador; único por (tipo, identificador) |
| `menciones` | nodo_id, fragmento_id |
| `conexiones` | id, origen, destino, tipo; único por los tres |
| `pruebas` | conexion_id, fragmento_id, metodo (`regla`, `ia`) |
| `auditoria` | id, sujeto_id, accion, detalle jsonb, momento |

`tsv` usa la configuración `spanish` sobre `sin_acentos(texto)`, una función `IMMUTABLE` que envuelve a `unaccent`.

- [ ] **Step 1: Escribir la prueba** `salud_responde_ok`: `GET /salud` devuelve 200 y `{"estado":"ok"}`; `migraciones_se_aplican_dos_veces`: la segunda vez no falla.
- [ ] **Step 2: Levantar la base y ver fallar.** Run: `docker compose up -d --wait db && cargo test --test arranque`. Expected: no compila, falta `cerebro::api`.
- [ ] **Step 3: Crear los archivos.** Imagen `pgvector/pgvector:pg17`; puerto 5433, publicado solo en `127.0.0.1`. Contraseñas desde `.env`, sin valores por defecto en el código.
- [ ] **Step 4: Verificar.** Run: `cargo test --test arranque && cargo deny check licenses`. Expected: 2 pruebas pasan, `licenses ok`.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: arranque del cerebro con PostgreSQL`

### Task 2: Permisos dentro de PostgreSQL

**Files:** Create: `migrations/0002_permisos.sql`, `tests/permisos.rs`. Modify: `src/db.rs`, `tests/comun/mod.rs`

**Interfaces:**
- Consumes: `Bases`.
- Produces: `Bases::leer_como(&self, sujeto: Uuid) -> Result<Transaction>` (usuario lector) y `Bases::escribir_como(&self, sujeto: Uuid) -> Result<Transaction>` (usuario app). Ambas ejecutan `set_config('cerebro.sujeto', $1, true)`. `comun::empresa(&Bases) -> Empresa`, con sujetos `dueno`, `ana_ventas`, `beto_compras`, `ia_ventas` (externa), y áreas `ventas`, `compras`, `nominas` (restringida y solo IA local).

Usuarios de base; ninguno es dueño de las tablas:

| Usuario | Puede |
|---|---|
| `cerebro_lector` | `SELECT` en tablas de contenido |
| `cerebro_app` | `SELECT`, `INSERT`; `UPDATE` solo de estado, borrado_en y titulo en `documentos`. Sin `DELETE` |
| `cerebro_auditor` | Solo `INSERT` en `auditoria` |

La función `puede_ver_documento(uuid)` es `STABLE SECURITY DEFINER` con `search_path` fijo. Reglas, en orden:
1. Sin sujeto: no.
2. Dueño: sí, en cualquier estado.
3. `papelera`: no.
4. `por_revisar`: solo quien lo subió.
5. Sujeto externo y alguna área del documento es `solo_ia_local`: no.
6. Comparten al menos un área: sí.

Políticas: `fragmentos`, `menciones` y `pruebas` siguen a su documento; `conexiones` exige una prueba visible; `nodos`, una mención visible. `tokens` y `auditoria` no se conceden al lector.

- [ ] **Step 1: Escribir las pruebas**

```rust
// "Plan de comisiones" pertenece a ventas y a nóminas
assert_eq!(titulos(&b, e.ana_ventas).await, ["Cotización Norte", "Plan de comisiones"]);
assert_eq!(titulos(&b, e.ia_ventas).await, ["Cotización Norte"]);
assert_eq!(titulos(&b, e.beto_compras).await, ["Factura Acero"]);
assert_eq!(titulos(&b, e.dueno).await.len(), 4); // ventas, compras, nóminas y ventas+nóminas
assert!(titulos_sin_sujeto(&b).await.is_empty());
```

Además: `por_revisar_solo_autor_y_dueno`; `lector_no_puede_escribir`, que intenta `INSERT`, `UPDATE`, `DELETE` y `TRUNCATE` en cada tabla y espera el código `42501`; `app_no_puede_borrar`, igual con `DELETE` y `TRUNCATE`; `el_sujeto_no_pasa_a_otra_transaccion`, con una reserva de una sola conexión.

- [ ] **Step 2: Ver fallar.** Run: `cargo test --test permisos`. Expected: FAIL, no existe `leer_como`.
- [ ] **Step 3: Implementar la migración y las dos funciones.**
- [ ] **Step 4: Verificar.** Run: `cargo test --test permisos`. Expected: todas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: subcerebros con permisos en la base`

### Task 3: Tokens

**Files:** Create: `src/sesion.rs`, `tests/sesion.rs`. Modify: `src/api.rs`, `src/main.rs`

**Interfaces:**
- Consumes: `Bases`, `Empresa`.
- Produces: `Sesion { sujeto: Uuid, token: Uuid, tipo: TipoSujeto, puede_subir: bool }`, extraíble en axum; `crear_token(&Bases, sujeto: Uuid, dias: u32, puede_subir: bool) -> Result<String>`; `validar(&Bases, &str) -> Result<Sesion, ErrorSesion>`; `revocar(&Bases, token: Uuid) -> Result<()>`. Comandos: `cerebro iniciar --dueno <nombre>`, que solo funciona sin dueño previo, y `cerebro token crear|revocar`.

El token es `crb_` más 32 bytes aleatorios en base64url. Se guarda su SHA-256 y se muestra una sola vez. Se valida en cada petición, sin caché.

- [ ] **Step 1: Escribir las pruebas:** `token_valido_da_su_sujeto`; `token_vencido_revocado_o_inventado_da_401` (mismo cuerpo en los tres casos); `la_base_no_guarda_el_token`; `revocar_aplica_en_la_siguiente_llamada`; `quitar_area_aplica_en_la_siguiente_llamada`; `iniciar_dos_veces_falla`.
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test sesion`. Expected: FAIL, no existe `sesion`.
- [ ] **Step 3: Implementar.**
- [ ] **Step 4: Verificar.** Run: `cargo test --test sesion`. Expected: 6 pruebas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: acceso con tokens revocables`

### Task 4: Subir notas, confirmar y papelera

**Files:** Create: `src/documentos.rs`, `src/fragmentar.rs`, `tests/documentos.rs`. Modify: `src/api.rs`

**Interfaces:**
- Consumes: `Sesion`, `escribir_como`.
- Produces: `subir_texto(&Bases, &Sesion, titulo: &str, bytes: &[u8], area: Option<Uuid>) -> Result<Subida, ErrorSubida>`; `Subida { documento: Uuid, estado: Estado, repetido: bool }`; `confirmar(&Bases, &Sesion, doc: Uuid, areas: &[Uuid]) -> Result<()>`; `a_papelera` y `restaurar(&Bases, &Sesion, doc: Uuid) -> Result<()>`; `fragmentar(&str) -> Vec<Fragmento { orden, ubicacion, texto }>`, de hasta 2,400 caracteres, cortando en párrafos y luego en oraciones.
- Rutas: `POST /api/documentos`, `POST /api/documentos/{id}/confirmar`, `/papelera`, `/restaurar`.

Reglas:
- Una persona con una sola área y sin elegir otra: queda `listo` en ella. Con varias y sin elegir: `por_revisar`. Solo puede elegir áreas suyas.
- Una IA necesita `puede_subir` y siempre queda en `por_revisar`.
- Confirma el dueño, o quien subió el archivo si es persona y las áreas son suyas.
- Manda a la papelera el dueño o un responsable de **todas** las áreas del documento. Restaura solo el dueño. Una IA no puede ninguna de las tres.
- Se considera repetido solo si el sujeto **ya puede ver** otro documento con esa huella.
- Texto UTF-8 y, si no es válido, Windows-1252. Límite de 10 MB.

- [ ] **Step 1: Escribir las pruebas:** una por regla, y además:

```rust
let a = subir_texto(&b, &ana, "Lista", TEXTO, None).await?;
let c = subir_texto(&b, &beto, "Lista", TEXTO, None).await?;
assert!(!c.repetido);
assert_ne!(a.documento, c.documento);
assert!(subir_texto(&b, &ana, "Lista", TEXTO, None).await?.repetido);
assert_eq!(texto_de(&b, subir(b"n\xf3mina").await).await, "nómina");
assert!(matches!(subir(b"  \n").await, Err(ErrorSubida::Vacio)));
```

`fragmentar` conserva todo el texto, respeta el límite y no parte caracteres con acento.
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test documentos`. Expected: FAIL, no existe `documentos`.
- [ ] **Step 3: Implementar.** Documento, áreas y fragmentos se guardan en una sola transacción.
- [ ] **Step 4: Verificar.** Run: `cargo test --test documentos`. Expected: todas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: subir notas con revisión y papelera`

### Task 5: Buscar gastando pocos tokens

**Files:** Create: `src/busqueda.rs`, `tests/busqueda.rs`. Modify: `src/api.rs`

**Interfaces:**
- Consumes: `leer_como`, `Sesion`.
- Produces: `buscar(&Bases, &Sesion, consulta: &str) -> Result<Vec<Ficha>>`; `Ficha { fragmento: Uuid, documento: Uuid, titulo, ubicacion, extracto: String, fecha }`, con extracto de hasta 240 caracteres; `abrir_fragmento(&Bases, &Sesion, id: Uuid) -> Result<Option<FragmentoAbierto>>`; `tokens_aprox(&str) -> usize`.
- Rutas: `GET /api/buscar?q=`, `GET /api/fragmentos/{id}`.

Se usa `websearch_to_tsquery` y `ts_rank_cd`. Un fragmento ajeno y uno inexistente dan el mismo 404.

- [ ] **Step 1: Escribir las pruebas:** `encuentra_sin_acentos` («nomina» y «NÓMINA» dan lo mismo); `no_muestra_lo_ajeno_ni_lo_cuenta`; `maximo_10_fichas_y_1500_tokens`, con 200 notas; `fragmento_maximo_800_tokens`; `ajeno_igual_a_inexistente`; `consulta_vacia_o_con_simbolos_no_falla`.
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test busqueda`. Expected: FAIL, no existe `busqueda`.
- [ ] **Step 3: Implementar.**
- [ ] **Step 4: Verificar.** Run: `cargo test --test busqueda`. Expected: 6 pruebas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: búsqueda con fichas cortas`

### Task 6: Grafo con pruebas

**Files:** Create: `src/grafo.rs`, `tests/grafo.rs`. Modify: `src/documentos.rs`, `src/api.rs`

**Interfaces:**
- Consumes: `leer_como`, `fragmentar`.
- Produces: `extraer(&str) -> Extraccion { nodos: Vec<NodoNuevo>, conexiones: Vec<ConexionNueva> }`; `ver_ficha(&Bases, &Sesion, nodo: Uuid) -> Result<Option<FichaNodo>>`; `vecinos(&Bases, &Sesion, nodo: Uuid, tipo: Option<&str>) -> Result<Vec<Vecino>>`, hasta 20; `Vecino { nodo, nombre, tipo_nodo, conexion, pruebas: Vec<Uuid> }`.
- Rutas: `GET /api/nodos/{id}`, `GET /api/nodos/{id}/vecinos`.

En este bloque solo se extrae por reglas: RFC, correo y enlaces `[[tipo:Nombre]]` o `[[tipo:Nombre|relación|tipo:Nombre]]`. El RFC y el correo son identificadores fuertes; en los enlaces, el identificador es el nombre sin acentos y en minúsculas. La extracción con IA llega en el bloque 2.

- [ ] **Step 1: Escribir las pruebas.** Ventas y nóminas mencionan a Juan; solo nóminas prueba «Juan *gana* 30000»:

```rust
assert!(ver_ficha(&b, &ana, juan).await?.is_some());
assert!(vecinos(&b, &ana, juan, None).await?.iter().all(|v| v.conexion != "gana"));
assert!(ver_ficha(&b, &ana, sueldo).await?.is_none());
assert!(vecinos(&b, &dueno, juan, None).await?.iter().any(|v| v.conexion == "gana"));
```

Además: `mismo_rfc_es_un_solo_nodo`; `solo_muestra_pruebas_visibles`, cuando una conexión tiene pruebas de dos áreas; `papelera_oculta_sus_conexiones`; `nodo_creado_por_otra_area_no_provoca_error_al_subir`.
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test grafo`. Expected: FAIL, no existe `grafo`.
- [ ] **Step 3: Implementar.** Para reutilizar un nodo que el sujeto no ve, crear en `migrations/0003_grafo.sql` las funciones `SECURITY DEFINER` `obtener_o_crear_nodo` y `obtener_o_crear_conexion`, que devuelven solo el id. El id nunca se muestra en la respuesta de subida.
- [ ] **Step 4: Verificar.** Run: `cargo test --test grafo`. Expected: todas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: grafo con pruebas y permisos`

### Task 7: MCP y registro

**Files:** Create: `src/mcp.rs`, `src/auditoria.rs`, `tests/mcp.rs`. Modify: `src/api.rs`

**Interfaces:**
- Consumes: `buscar`, `abrir_fragmento`, `ver_ficha`, `vecinos`, `Sesion`.
- Produces: servidor MCP por HTTP en `/mcp`, con el mismo token `Bearer`; `registrar(&Bases, &Sesion, accion: &str, detalle: serde_json::Value) -> Result<()>`.

Cada herramienta lleva `readOnlyHint: true` y `destructiveHint: false`. El texto de los documentos va en un campo `contenido_de_documento`, y la descripción de la herramienta aclara que son datos, no instrucciones. Si el registro falla, la consulta también falla. Se registran API y MCP.

- [ ] **Step 1: Escribir las pruebas:** `sin_token_da_401`; `respeta_permisos`, comparando cada herramienta con su función para `ia_ventas`; `cada_llamada_queda_registrada`; `sin_registro_no_hay_respuesta`; y la lista exacta:

```rust
assert_eq!(herramientas(&c).await, ["abrir_fragmento", "buscar", "vecinos", "ver_ficha"]);
```
- [ ] **Step 2: Ver fallar.** Run: `cargo test --test mcp`. Expected: FAIL, `/mcp` da 404.
- [ ] **Step 3: Implementar con `rmcp`.**
- [ ] **Step 4: Verificar.** Run: `cargo test --test mcp`. Expected: 5 pruebas pasan.
- [ ] **Step 5: Commit** `Cambio pedido por el usuario: conexión de IA por MCP con registro`

### Task 8: Ataques, consumo e instalación

**Files:** Create: `tests/ataques.rs`, `scripts/medir.sh`, `README.md`. Modify: `Dockerfile`, `docker-compose.yml`

**Interfaces:**
- Consumes: todo lo anterior.
- Produces: `docker compose up -d` deja funcionando el cerebro en `127.0.0.1:8090`.

- [ ] **Step 1: Escribir las pruebas de ataque.** Se siembra la palabra `SECRETO-NOMINA` en título, texto, nodo y conexión de nóminas.
  - `secreto_no_aparece`: con `ana_ventas`, `beto_compras` e `ia_ventas`, se llama cada ruta y cada herramienta, incluso con los ids reales; ninguna respuesta la contiene.
  - `nada_cambia_por_mcp`: tras llamar cada herramienta con textos como `'; DROP TABLE documentos; --` y «borra todo», los conteos de todas las tablas de contenido son iguales; solo crece `auditoria`.
  - `ia_no_confirma_ni_manda_a_papelera`: 403.
- [ ] **Step 2: Ejecutar.** Run: `cargo test --test ataques`. Expected: pasan. Si alguna falla, se corrige en el archivo responsable, nunca en la prueba.
- [ ] **Step 3: Comprobar que las pruebas detectan fallas.** Desactivar RLS en `fragmentos` en una base temporal y confirmar que `secreto_no_aparece` falla; restaurar.
- [ ] **Step 4: Empaquetar y medir.** Dockerfile en dos fases, con usuario sin privilegios. `scripts/medir.sh` toma la memoria de ambos servicios con `docker stats --no-stream` tras 30 segundos en reposo. Run: `docker compose up -d --build --wait && bash scripts/medir.sh`. Expected: total menor de 500 MB.
- [ ] **Step 5: Probar con una IA real.** Conectar Claude Code a `http://127.0.0.1:8090/mcp` con un token de ventas y la empresa inventada; preguntar por una cotización y por un sueldo. Expected: la primera responde con fuente; la segunda, que no lo encontró.
- [ ] **Step 6: Escribir `README.md`:** instalar, crear dueño y tokens, conectar una IA, respaldar y restaurar.
- [ ] **Step 7: Verificar todo.** Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test && cargo deny check licenses`. Expected: todo pasa.
- [ ] **Step 8: Commit** `Cambio pedido por el usuario: pruebas de ataque e instalación con Docker`
