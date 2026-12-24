# AGENTS.md — Guía para Agentes de Código en `CEREBRO` (`EBRAIN`)

Este documento define la arquitectura, invariantes de seguridad, estructura del código y flujo de verificación que todo agente (`Claude Code`, `Antigravity`, `Codex`, `Gemini CLI`, `Cursor`) debe respetar al trabajar en este repositorio.

---

## 1. Visión General del Sistema

**Cerebro (`EBRAIN`)** es un grafo de conocimiento empresarial y servidor MCP *self-hosted* escrito en **Rust (edición 2024)** sobre **PostgreSQL 17** (`sqlx`, RLS, FTS en español con/sin acentos y `pgvector`).

El repositorio consta de **dos paquetes Cargo independientes** (separados a propósito para no recompilar ~383 dependencias de extracción documental en cada cambio del servidor):

1. **Paquete raíz (`cerebro`, `Cargo.toml`):**
   - Servidor HTTP (`axum` + `hyper`), servidor MCP sin estado (`rmcp` Streamable HTTP), CLI de preparación (`cerebro preparar`), CLI de administración (`cerebro iniciar | area | sujeto | token`) y sonda (`cerebro salud`).
   - No enlaza bibliotecas de lectura de PDFs, Office ni ZIPs.
2. **Subproyecto aislado (`lector/`, `lector/Cargo.toml` → binario `cerebro-lector`):**
   - Recibe los bytes crudos de un archivo por `stdin` con variables de entorno limpias, aplica auto-encierro (`setrlimit` + filtro `seccomp` de lista blanca en Linux; Job Objects en Windows) **antes** de interpretar formatos (`xberg`, `calamine`, `csv`, `roxmltree`, `zip`) y devuelve partes de texto ubicadas en JSON por `stdout`.

---

## 2. Mapa del Repositorio

| Ruta | Responsabilidad |
|---|---|
| `src/main.rs` | Punto de entrada CLI (`preparar`, `servir`, `salud` y subcomandos administrativos) |
| `src/config.rs` | Lectura y validación estricta de variables `CEREBRO_*` (sin `Debug` para no filtrar claves) |
| `src/preparar.rs` | Creación/actualización de roles PostgreSQL, extensiones (`vector`, `unaccent`) y migraciones |
| `src/administracion.rs` | Alta/baja de sujetos, áreas, ligas IA→persona y emisión/revocación de tokens (`cerebro_gestor`) |
| `src/servidor.rs` | Bucle TCP con semáforo de conexiones máximas y timeout de cabeceras HTTP/1.1 |
| `src/api.rs` | Rutas HTTP (`/api/*`, `/mcp`, `/salud`), extractor `EnTurno` y streaming de subidas a disco |
| `src/mcp.rs` | Servidor MCP (`buscar`, `abrir_fragmento`, `ver_ficha`, `vecinos`, `leer_contexto`, `agregar_al_contexto`) |
| `src/sesion.rs` | Validación de formato `crb_<43 chars base64url>` y búsqueda por huella `SHA-256` |
| `src/db.rs` | Pools segregados (`lector`, `app`, `auditor`, `obrero`), `set_config('cerebro.sujeto', ..., true)` y revalidación transaccional |
| `src/turnos.rs` | Semáforos justos por sujeto, por tipo de consulta (`Busqueda`, `Grafo`, `Otra`) y globales |
| `src/paso.rs` | Cuantización de tiempos de respuesta en múltiplos de `CEREBRO_PASO_MS` (`100 ms`) |
| `src/originales.rs` | Almacenamiento atómico de archivos originales en disco por hash `SHA-256` (`ab/<hash>`) |
| `src/documentos.rs` | Subida de notas/archivos, deduplicación visible, confirmación, cambio de áreas, papelera y restauración |
| `src/fragmentar.rs` | Fragmentación respetando párrafos, oraciones, palabras, enlaces `[[...]]` y acentos combinados |
| `src/busqueda.rs` | Parseo de consultas (`OR`, `"frase"`, `-excluir`), ranking dual con/sin acentos y ajuste a presupuesto de tokens |
| `src/grafo.rs` | Extracción determinista de RFCs (con dígito verificador SAT), correos y enlaces `[[...]]`; lectura de fichas y vecinos |
| `src/apuntes.rs` | Contexto por persona, herencia de permisos (*taint tracking*), generación segura de `contexto.md` e historial |
| `src/obrero.rs` | Trabajador asíncrono de cola que despacha archivos pendientes a `cerebro-lector` con candado en PostgreSQL |
| `src/lector.rs` | Invocación segura de `cerebro-lector`, timeout, corte de salida a 40 MB y sanitización del JSON recibido |
| `src/auditoria.rs` | Registro obligatorio por lotes en `auditoria` y rastreo de `entregas` a tokens de IA |
| `lector/src/` | `encierro.rs` (sandbox OS), `formatos.rs`, `hojas.rs` (Excel/CSV), `cfdi.rs` (CFDI 3.3/4.0), `comprimidos.rs` (ZIP) |
| `migrations/` | Esquema SQL (`0001` a `0010`), políticas RLS, funciones `SECURITY DEFINER` e índices |
| `skills/` | Skills distribuibles para clientes MCP (`cerebro-consultar`, `cerebro-contexto`) |
| `tests/` | Suite de integración, permisos comparados contra modelo de referencia, ataques, tiempos y memoria |

---

## 3. Reglas e Invariantes Inquebrantables

Cualquier modificación en Rust o SQL **debe** preservar estas garantías:

1. **Doble barrera de permisos y aislamiento de roles:**
   - El proceso `cerebro servir` **nunca** recibe `CEREBRO_CLAVE_ADMIN` ni `CEREBRO_CLAVE_GESTOR`.
   - Toda consulta de lectura corre en `cerebro_lector` con `BEGIN READ ONLY` y `statement_timeout = '3s'`.
   - Toda tabla tiene `ENABLE ROW LEVEL SECURITY`.
2. **Seguridad en funciones PostgreSQL (`migrations/`):**
   - `ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC` está activo: concede `EXECUTE` únicamente al rol mínimo que necesite cada función.
   - Toda función `SECURITY DEFINER` **debe** declarar `SET search_path = public, pg_temp`.
   - Nunca uses `RETURNING` directo sobre tablas con RLS cuando la política `SELECT` no cubra la fila recién insertada (genera los UUID v4 en Rust).
   - Nunca construyas SQL concatenando texto de entrada.
3. **Cero oráculos entre áreas (404 uniforme y resistencia a canales laterales):**
   - Un recurso existente en un área ajena y un recurso inexistente deben devolver **exactamente** el mismo error (`404 No se encontró`), mismo cuerpo JSON y pasar por cuantización temporal (`a_paso` / `hasta_el_paso`).
   - Las columnas con datos de negocio llevan `STATISTICS 0` para que `pg_statistic` / planes de ejecución no filtren frecuencias globales.
4. **Frontera `--solo-ia-local` y protección frente a IAs:**
   - Por `/mcp` solo se aceptan sesiones con `TipoSujeto::Ia` (jamás tokens de `persona`).
   - Ningún sujeto con `externo = true` puede recibir documentos, fragmentos, nodos, pruebas ni apuntes ligados a un área `solo_ia_local`.
   - No agregues herramientas MCP que borren, editen o sobrescriban documentos ni apuntes.
5. **Auditoría *fail-closed* y limpieza de secretos:**
   - Ninguna ruta que entregue o cambie información puede saltarse el middleware `con_registro`.
   - Nunca registres tokens (`crb_...` se redacta con `sin_tokens`), claves de entorno ni el cuerpo de documentos/apuntes en logs o errores.
6. **Licencias limpias para uso comercial:**
   - Toda dependencia nueva debe pasar `cargo deny check licenses` (y `--manifest-path lector/Cargo.toml` si toca `lector/`). No incorpores dependencias GPL/AGPL.

---

## 4. Comandos de Desarrollo y Verificación

Antes de dar por terminada una tarea de código, verifica con la base de pruebas efímera (`tmpfs` en puerto `5435`):

```bash
# 1. Levantar PostgreSQL de pruebas (nunca toca la base real del puerto 5434)
docker compose --profile pruebas up -d --wait db-pruebas

# 2. Compilación y pruebas del servidor
cargo test

# 3. Pruebas del lector aislado
cargo test --manifest-path lector/Cargo.toml

# 4. Revisión de licencias en ambos paquetes
cargo deny check licenses
cargo deny --manifest-path lector/Cargo.toml check licenses

# 5. Verificación completa en contenedor Ubuntu 24.04 (incluye filtro seccomp y presupuesto < 500 MB RAM)
bash scripts/probar-ubuntu.sh
bash scripts/probar-lector.sh
bash scripts/medir.sh
```

---

## 5. Convenciones de Trabajo y Skills del Proyecto

- **Idioma y estilo:** el código, tipos, funciones SQL, comentarios y mensajes al usuario están escritos en **español claro, directo y sin tecnicismos innecesarios**. Mantén esa consistencia.
- **Multiplataforma:** el código debe compilar y pasar pruebas tanto en **Ubuntu 24.04** como en **Windows**.
- **Archivos no versionables:** nunca hagas commit de `.env`, `/datos`, `*.dump`, `originales.tgz`, `target/` ni `graphify-out/`.
- **Skills activas del proyecto (`.agents/skills/` y `GEMINI.md`):**
  - **Proceso:** `brainstorming`, `writing-plans`, `executing-plans`, `subagent-driven-development`, `dispatching-parallel-agents`, `test-driven-development`, `systematic-debugging`, `verification-before-completion`, `requesting-code-review`, `receiving-code-review`, `finishing-a-development-branch`, `graphify`.
  - **MCP y futura interfaz web (Etapa 1):** `mcp-app-development`, `frontend-design`, `ui-review`, `webapp-testing`, `playwright-cli`.
  - No cargues skills globales ajenas al dominio de este repositorio (marketing, SEO, video/3D, n8n, etc.).
