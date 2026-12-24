# Leer cualquier archivo: plan de construcción

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Que se pueda subir cualquier archivo y que el cerebro lea por su cuenta PDF, Word, Excel, presentaciones, correos, páginas web, facturas XML y comprimidos, sin que uno dañado o malicioso lo tumbe.

**Architecture:** Subir solo guarda el original, crea su ficha y lo deja en una cola de PostgreSQL. Un obrero dentro de `cerebro servir` toma los archivos de uno en uno y se los pasa a `cerebro-lector`, un programa aparte que se encierra solo: sin red, sin poder abrir archivos y con topes de memoria y tiempo. El obrero entra a la base con su propio usuario, que solo puede llamar a sus funciones.

**Tech Stack:** Lo del bloque 1. En `lector/`: `xberg` 1.5.5 (MIT), `roxmltree`, `csv`, `seccompiler` y `rustix` en Linux, `win32job` en Windows. En `cerebro` no entra ninguna biblioteca para leer formatos.

**Spec:** `CEREBRO/docs/superpowers/specs/2026-12-22-cerebro-empresa-design.md`, secciones 4, 5 y 11.

El bloque 2 queda en cuatro planes: **2a, este**; 2b, OCR de fotos y escaneados; 2c, búsqueda por significado; 2d, carpeta vigilada, limpieza de originales sueltos y skill `cerebro-subir`.

## Lo que se midió antes de escribirlo

- `xberg` con PDF, Office, Excel, HTML, correo, XML y comprimidos trae 383 paquetes; ninguno de red. Compila en 28 minutos con la computadora ocupada. Por eso `lector/` tiene su propio `Cargo.lock` y las pruebas de `cerebro` no lo compilan.
- Leyó bien, con acentos, `.docx`, `.xlsx`, `.pptx`, `.pdf`, `.html`, `.xml` y `.zip` de muestra, en 0.4 a 1 s cada uno (2.5 s el primero). Al PDF dañado y al formato desconocido les dio error, sin caerse.
- Las notas del orador vienen en `pages[].speaker_notes`, no en el texto. Un `.eml` se confunde con texto si no se dice su tipo. Un PDF escaneado sale vacío, con `scanned_pages`.
- Licencias que se agregan solo en `lector/deny.toml`: `BSD-2-Clause`, `bzip2-1.0.6`, `CC0-1.0`, `Unicode-DFS-2016` y, solo para `option-ext`, `MPL-2.0`. Permiten vender el producto mientras no se modifique ese paquete.

## Global Constraints

- Valen las del bloque 1 y las del contexto por persona: Ubuntu y Windows, commits directos a la rama actual con `Cambio pedido por el usuario: ...`, sin `git add -A`, sin `RETURNING` en tablas con RLS, UUID v4 creados en Rust, y ajeno e inexistente con la misma respuesta.
- La migración nueva es `0010_lectura.sql`. Toda función nace cerrada, y si es `SECURITY DEFINER` lleva `SET search_path = public, pg_temp`.
- **Ningún tipo de archivo se rechaza.** Solo se rechazan el vacío y el que pasa del máximo.
- Tamaño máximo: `CEREBRO_TAMANO_MAXIMO_MB`, 100 si no se dice. Un archivo nunca se carga completo en la memoria de `cerebro` al recibirlo.
- El lector: 1 GB de memoria, 120 s, un archivo a la vez, hasta 10 MB de texto y 5,000 partes. Comprimidos: 3 niveles, 1,000 archivos, 500 MB abiertos y razón de 100 a 1.
- Un motivo de error sale de una lista fija en español. Nunca se guarda ni se muestra lo que dijo la biblioteca, porque puede traer contenido.
- El lector recibe el archivo por la entrada normal y las variables de entorno vacías. No recibe rutas, claves ni el título.
- Las notas de texto se siguen publicando al momento, con la misma respuesta de hoy.

## Review Focus

1. **Un archivo hace que el lector se cuelgue o se coma la memoria:** se marca con error, los demás siguen y el cerebro no se reinicia. (Tareas 2, 3 y 6)
2. **El cerebro se apaga a media lectura:** al volver se lee de nuevo, sin fragmentos repetidos; si el mismo archivo lo tumba dos veces, queda con error. (Tarea 6)
3. **Alguien sube 5,000 archivos y otra persona uno:** el de la otra persona no espera a los 5,000. (Tarea 4)
4. **Cambian el área, confirman o tiran un archivo mientras se lee:** el contenido queda con los permisos de ese momento, nunca con los de antes. (Tareas 4 y 6)
5. **Una IA encuentra un archivo que aún no se lee o que falló:** se le dice, para que no conteste que el archivo está vacío. (Tarea 7)

## Archivos

| Archivo | Responsabilidad |
|---|---|
| `lector/` (`Cargo.toml`, `deny.toml`, `src/main.rs`) | Programa `cerebro-lector`: lee la entrada, se encierra y contesta |
| `lector/src/encierro.rs` | Quitarse permisos en Linux y Windows |
| `lector/src/formatos.rs`, `lector/src/cfdi.rs` | De bytes a partes con su ubicación |
| `src/lector.rs` | Lanzar el lector y desconfiar de lo que conteste |
| `examples/lector_de_prueba.rs` | Lector falso para las pruebas de `cerebro` |
| `migrations/0010_lectura.sql` | Cola, usuario `cerebro_obrero` y sus funciones |
| `src/obrero.rs` | Tomar, leer, guardar y reintentar |
| `src/originales.rs`, `src/documentos.rs`, `src/api.rs` | Recibir por partes, estado, reintento y descarga |
| `tests/lectura.rs` | Pruebas |

---

### Task 1: El programa que lee

**Files:** Create: `lector/Cargo.toml`, `lector/deny.toml`, `lector/src/main.rs`, `lector/src/formatos.rs`, `lector/src/cfdi.rs`, `lector/tests/formatos.rs`, `lector/tests/muestras/`

**Interfaces:**
- Produces: `cerebro-lector [extensión]`. Lee el archivo por la entrada y contesta un JSON por la salida, con código 0:

```rust
struct Respuesta { version: u32, tipo: String, partes: Vec<Parte>, incompleto: bool, falla: Option<Falla> }
struct Parte { ubicacion: serde_json::Map<String, Value>, texto: String }
// en JSON: "danado" | "con_clave" | "sin_lector" | "escaneado" | "demasiado_grande"
enum Falla { Danado, ConClave, SinLector, Escaneado, DemasiadoGrande }
```

- `version` empieza en 1 y sube cuando el lector aprende un formato.
- `ubicacion`: PDF `{"pagina": 2}`; presentación `{"diapositiva": 2}`; Excel y CSV `{"hoja": "Nóminas", "fila": 2}`, sin hoja en CSV; lo demás `{}`. Dentro de un comprimido se agrega `"archivo": "carpeta/x.docx"`.
- Excel y CSV: cada fila es «Encabezado: valor | …» con la primera fila como encabezado. Las filas se juntan en partes de hasta 1,800 caracteres; `fila` es la primera de la parte, contada como en Excel.
- Las notas del orador van al final de su diapositiva, en un renglón que empieza con «Notas: ».
- CFDI (raíz `Comprobante` en `http://www.sat.gob.mx/cfd/4` o `/3`): una parte con serie, folio, fecha, emisor y receptor con su RFC, subtotal, total y moneda, y un renglón por concepto. Otro XML se lee como lo da `xberg`.
- La extensión solo decide cuando el contenido parece texto (`eml`, `csv`, `html`, `md`); nunca contradice a un tipo reconocido por sus bytes.
- Se quitan los caracteres nulos. Al pasar de 10 MB o de 5,000 partes se corta y queda `incompleto`.

- [ ] **Step 1: Muestras.** Generar una vez, con datos inventados, `contrato.docx`, `compras.xlsx`, `junta.pptx`, `cotizacion.pdf`, `escaneado.pdf`, `con_clave.pdf`, `correo.eml`, `pagina.html`, `factura.xml`, `ventas.csv`, `varios.zip` y `roto.pdf`, y guardarlas en `lector/tests/muestras/`.
- [ ] **Step 2: Pruebas que fallan** en `lector/tests/formatos.rs`, corriendo el programa de verdad:

```rust
assert_eq!(leer("cotizacion.pdf").partes[1].ubicacion, json!({"pagina": 2}));
assert!(leer("cotizacion.pdf").partes[1].texto.contains("señalización y pingüinos"));
assert!(leer("junta.pptx").partes[0].texto.ends_with("Notas: Nota del orador 1"));
assert_eq!(leer("compras.xlsx").partes.last().ubicacion, json!({"hoja": "Nóminas", "fila": 2}));
assert_eq!(leer("compras.xlsx").partes.last().texto, "Empleado: Mariana Quiroz | Sueldo: 48250");
assert!(leer("factura.xml").partes[0].texto.contains("Emisor: ACEROS DEL NORTE (RFC ANO010203AB1)"));
assert_eq!(leer("varios.zip").partes[0].ubicacion["archivo"], "carpeta/contrato.docx");
assert_eq!(leer("correo.eml").tipo, "message/rfc822");
assert!(!leer("pagina.html").texto().contains("malo()"));
assert_eq!(leer("roto.pdf").falla, Some(Danado));
assert_eq!(leer("con_clave.pdf").falla, Some(ConClave));
assert_eq!(leer("escaneado.pdf").falla, Some(Escaneado));
assert_eq!(leer_bytes(b"AC1032\x01\x02").falla, Some(SinLector));
```

- [ ] **Step 3:** `cargo test --manifest-path lector/Cargo.toml` → falla porque no hay programa.
- [ ] **Step 4:** Implementar `formatos::leer(bytes: &[u8], extension: Option<&str>) -> Respuesta` y `cfdi::leer(xml: &str) -> Option<String>`.
- [ ] **Step 5:** La misma orden pasa, y `cargo deny --manifest-path lector/Cargo.toml check licenses` también.
- [ ] **Step 6:** Commit.

### Task 2: El encierro

**Files:** Create: `lector/src/encierro.rs`, `lector/tests/encierro.rs`. Modify: `lector/src/main.rs`

**Interfaces:**
- Produces: `encierro::encerrar() -> Result<(), String>`. Se llama después de leer toda la entrada y antes de interpretar el primer byte. Si falla, el programa termina con código 3 sin leer el archivo.

- **Linux:** `setrlimit` de memoria (1 GB), CPU (120 s) y archivos nuevos (0), y un filtro seccomp en todos los hilos con **lista de lo permitido**: memoria, hilos, reloj, `futex`, `getrandom`, leer y escribir en lo ya abierto, y salir. Todo lo demás da `EPERM`: abrir archivos, sockets, ejecutar, `ptrace`, `io_uring`.
- **Windows:** un Job Object con 1 GB, un solo proceso y cierre junto con el trabajo. No quita la red; el README lo dice y recomienda Docker.
- Solo con la variable `CEREBRO_LECTOR_ENSAYO` y compilado con la función `ensayo`, el programa intenta una acción prohibida y contesta qué pasó.

- [ ] **Step 1: Pruebas que fallan.** Linux: `no_abre_archivos` (`/etc/passwd`, `/proc/self/environ`), `no_abre_red` (TCP, UDP y socket Unix), `no_ejecuta_nada`. Ambos: `pedir_dos_gigas_lo_termina`, y `las_muestras_se_leen_encerrado`, que repite la Tarea 1.
- [ ] **Step 2:** Correrlas y ver que lo prohibido funciona.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Pasan en Windows y en Ubuntu.
- [ ] **Step 5:** Commit.

### Task 3: Lanzarlo y desconfiar

**Files:** Create: `src/lector.rs`, `examples/lector_de_prueba.rs`. Modify: `src/config.rs`, `src/lib.rs`. Test: `tests/lectura.rs`

**Interfaces:**
- Produces: `Lector::nuevo(programa: PathBuf, limite: Duration) -> Lector`; `async fn leer(&self, original: File, extension: Option<&str>) -> Result<Leido, NoSeLeyo>`; `async fn version(&self) -> anyhow::Result<u32>` (`cerebro-lector --version`).
- `Leido { tipo: String, partes: Vec<Parte>, incompleto: bool, falla: Option<Falla> }`; `enum NoSeLeyo { Tardo, SeCayo, RespuestaInvalida, NoArranca(io::Error) }`.
- Configuración: `CEREBRO_LECTOR`; si falta, `cerebro-lector` junto al propio programa.

- Entorno vacío; en Windows solo `SystemRoot`. `kill_on_drop`. La salida se corta a 40 MB y la de errores se descarta.
- Lo que contesta es dato no confiable: se vuelven a limitar cantidad, largo y claves de `ubicacion` (`pagina`, `diapositiva`, `hoja`, `fila`, `archivo`), los nombres pasan por `nombres::limpiar`, y `tipo` debe parecer un tipo MIME de hasta 100 caracteres.

- [ ] **Step 1: Pruebas que fallan** con el lector de prueba, que obedece a lo que diga el archivo: `el_que_se_cuelga_se_corta_a_tiempo` (y el proceso ya no existe), `el_que_se_cae_no_tumba_nada`, `la_salida_sin_fin_se_corta`, `no_recibe_las_claves`, `una_respuesta_rara_no_se_acepta`, `las_ubicaciones_desconocidas_se_quitan`.
- [ ] **Step 2:** Correrlas: no compila, falta `lector`.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** `cargo test --test lectura` pasa.
- [ ] **Step 5:** Commit.

### Task 4: La cola y su usuario

**Files:** Create: `migrations/0010_lectura.sql`. Modify: `src/config.rs`, `src/preparar.rs`, `src/db.rs`, `.env.example`, `docker-compose.yml`, `tests/comun/mod.rs`. Test: `tests/lectura.rs`, `tests/permisos.rs`

**Interfaces:**
- Produces: `Usuario::Obrero` (`cerebro_obrero`, `CEREBRO_CLAVE_OBRERO`), `Bases::obrero: PgPool` y estas funciones, las únicas que ese usuario puede llamar:

```sql
tomar_lectura() RETURNS TABLE (version uuid, documento uuid, ruta text, extension text, intentos int)
guardar_lectura(version uuid, tipo text, estado text, motivo text, incompleto boolean, lector int, fragmentos jsonb) RETURNS boolean
devolver_lecturas(lector int) RETURNS int   -- al arrancar
guardar_extraccion(uuid, jsonb)             -- la de 0006, ahora también para el obrero
```

- `versiones.lectura` acepta además `sin_lector`. Columnas nuevas: `intentos`, `incompleto`, `lector`, `extension`, `puesta_en_cola`.
- `cerebro_obrero` no tiene ningún permiso sobre tablas. Para él, `guardar_extraccion` pide que la versión esté en `leyendo`; se le reconoce por `session_user`, porque `current_user` es el dueño de la función.
- **Turno justo:** `tomar_lectura` escoge primero a la persona atendida hace más tiempo y, de ella, su archivo más antiguo. Lo que está en la papelera no se lee hasta que se restaure.
- `guardar_lectura` devuelve `false` y no guarda nada si la versión ya no está en `leyendo`. No toca áreas ni estado del documento.
- `devolver_lecturas` regresa a la cola lo que quedó en `leyendo`, y lo `sin_lector` que leyó una versión anterior. Con dos intentos, pasa a `error`.

- [ ] **Step 1: Pruebas que fallan:** `una_persona_no_acapara_la_cola` (A sube 50, B 1: B sale entre los dos primeros), `el_obrero_no_lee_tablas`, `el_obrero_no_guarda_en_lo_que_no_tomo`, `la_app_no_llama_a_las_del_obrero`, `lo_leido_hereda_las_areas_de_ahora`, `dos_intentos_y_queda_con_error`, `lo_sin_lector_vuelve_con_un_lector_nuevo`.
- [ ] **Step 2:** Correrlas y ver que fallan.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Pasan, junto con `permisos` y `permisos_modelo`.
- [ ] **Step 5:** Commit.

### Task 5: Subir cualquier archivo

**Files:** Modify: `src/originales.rs`, `src/documentos.rs`, `src/api.rs`, `src/contexto.rs`, `src/config.rs`. Test: `tests/documentos.rs`, `tests/lectura.rs`

**Interfaces:**
- Produces: `Originales::recibir(&self) -> io::Result<Recepcion>`; `Recepcion::{escribir(&mut self, &[u8]), terminar(self) -> io::Result<Guardado>}`; `documentos::subir(contexto, sesion, titulo, nombre: Option<&str>, recibido, area) -> Result<Subida, ErrorSubida>`.
- `POST /api/documentos?titulo=&nombre=&area=`. `nombre` es el del archivo y es opcional. `Subida` gana `lectura`: `"lista"` o `"pendiente"`.

- Es nota, y sigue el camino de hoy, lo que `leer_texto` acepta, mide hasta 10 MB y no parece correo, HTML, XML ni CSV. Lo demás va a la cola.
- Recibir y procesar tienen turnos separados: 8 recepciones en total y 1 por persona; 2 procesos en total. Se corta tras 30 s sin recibir nada o 10 minutos en total.
- La ficha dice «Archivo <nombre>, subido el <fecha> por <quien>». Así se encuentra por nombre antes de leerse.

- [ ] **Step 1: Pruebas que fallan:** `un_pdf_ya_no_se_rechaza`, `se_encuentra_por_nombre_antes_de_leerse`, `lo_grande_no_pasa_por_la_memoria` (90 MB sin que el proceso crezca 30 MB), `pasarse_del_maximo_da_413_y_no_deja_nada`, `una_nota_sigue_igual`, `quien_envia_lento_no_detiene_a_otros`.
- [ ] **Step 2:** Correrlas y ver que fallan. La prueba actual que espera el rechazo de un PDF se cambia por la primera.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Pasan, junto con `documentos` completo.
- [ ] **Step 5:** Commit.

### Task 6: El obrero

**Files:** Create: `src/obrero.rs`. Modify: `src/main.rs`, `src/documentos.rs`, `src/fragmentar.rs`. Test: `tests/lectura.rs`

**Interfaces:**
- Produces: `Obrero::nuevo(contexto: Contexto, lector: Lector) -> Obrero`; `async fn uno(&self) -> anyhow::Result<bool>` (`false` si no había nada); `async fn siempre(self)`; `fragmentar_partes(partes: &[Parte]) -> Vec<Fragmento>`.

- Despierta al subir algo y cada 30 s. Un candado de sesión en la base evita que trabajen dos a la vez.
- `fragmentar_partes` nunca junta dos páginas, diapositivas, hojas o archivos en un fragmento, y agrega `renglon` solo cuando una parte ocupa varios.
- Una transacción guarda fragmentos, grafo y estado. Antes de confirmar se completa el tiempo con `tiempo_en_el_grafo`, igual que al subir una nota.
- Un error de la base o del disco deja el archivo en la cola y espera 30 s; no cuenta como intento. Si `cerebro-lector` no arranca, el servidor sigue y lo dice en su registro.
- La auditoría guarda documento y resultado, nunca el nombre ni el texto.

- [ ] **Step 1: Pruebas que fallan:** `sube_se_lee_y_se_encuentra`, `cada_fragmento_dice_su_pagina`, `los_rfc_de_un_archivo_llegan_al_grafo`, `si_se_cae_a_media_lectura_no_repite`, `uno_malo_no_detiene_a_los_demas`, `cambiar_de_area_mientras_se_lee`, `a_la_papelera_mientras_se_lee`, `el_grafo_no_dice_por_su_tiempo_lo_que_ya_habia`.
- [ ] **Step 2:** Correrlas y ver que fallan.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Pasan, junto con `grafo`.
- [ ] **Step 5:** Commit.

### Task 7: Saber qué pasó, reintentar y descargar

**Files:** Modify: `migrations/0010_lectura.sql`, `src/api.rs`, `src/documentos.rs`, `src/busqueda.rs`, `src/mcp.rs`. Test: `tests/lectura.rs`, `tests/mcp.rs`, `tests/ataques.rs`

**Interfaces:**
- `GET /api/lecturas`: lo propio, o todo para el dueño, que no esté `lista`; hasta 100, con `documento`, `titulo`, `lectura`, `motivo` y `desde`.
- `POST /api/documentos/{id}/releer`: quien lo subió, un responsable de su área o el dueño, si está en `error` o `sin_lector`. Pone los intentos en cero.
- `GET /api/documentos/{id}/original`: quien puede ver el documento. Siempre `application/octet-stream`, `attachment`, `nosniff`, y lo ajeno da el mismo 404 que lo inexistente.
- Al abrir un fragmento y en cada resultado de búsqueda aparece `lectura` cuando no es `lista`, o `incompleto`. Vale también por MCP, y la descripción de la herramienta explica que ese archivo no está vacío, sino sin leer.

| Motivo | Texto |
|---|---|
| `danado` | El archivo está dañado o incompleto. |
| `con_clave` | El archivo tiene contraseña. Súbelo sin ella. |
| `escaneado` | Es una imagen o un escaneado; todavía no se puede leer su texto. |
| `sin_lector` | Todavía no se sabe leer este tipo de archivo. Se guardó y se encuentra por su nombre. |
| `demasiado_grande` | El archivo es demasiado grande para leerlo. |
| `tardo` | Leerlo tardó demasiado. |
| `se_cayo` | No se pudo leer. |

- [ ] **Step 1: Pruebas que fallan:** `cada_quien_ve_sus_lecturas`, `releer_vuelve_a_la_cola`, `una_ia_no_puede_releer`, `el_original_baja_identico_y_como_adjunto`, `lo_ajeno_no_se_descarga`, `la_ia_sabe_que_falta_leerlo`.
- [ ] **Step 2:** Correrlas y ver que fallan.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Pasan, junto con `mcp` y `ataques`.
- [ ] **Step 5:** Commit.

### Task 8: Instalarlo y probarlo completo

**Files:** Modify: `Dockerfile`, `docker-compose.yml`, `.env.example`, `README.md`, `scripts/probar-ubuntu.sh`, `scripts/medir.sh`. Create: `scripts/probar-lector.sh`

- El `Dockerfile` compila el lector en su propia fase, antes de copiar `src`, para no repetirla con cada cambio. El servicio `cerebro` lleva `mem_limit: 2g` y `pids_limit: 200`.
- `scripts/probar-lector.sh` corre las pruebas de `lector/` en Ubuntu, con sus propios volúmenes.
- El README explica qué se lee y qué no, el tamaño máximo, `CEREBRO_CLAVE_OBRERO` para quien ya tenía `.env`, cómo ver errores y reintentar, y que en Windows sin Docker el lector no tiene la red cerrada.

- [ ] **Step 1:** Instalación desde cero en Docker con claves de prueba y otro nombre de proyecto; subir las 12 muestras con `curl`.
- [ ] **Step 2:** Comprobar que cada una se encuentra por un dato de su contenido, o que muestra su motivo.
- [ ] **Step 3:** Medir la memoria: menos de 500 MB en reposo.
- [ ] **Step 4:** Suite completa en Windows y Ubuntu, y la prueba de medio millón.
- [ ] **Step 5:** Commit.
