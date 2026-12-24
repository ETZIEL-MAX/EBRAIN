# Cerebro (`EBRAIN`)

> **EN:** Self-hosted company knowledge graph & MCP server written in **Rust** + **PostgreSQL 17 (RLS)**. Connects documents, spreadsheets, invoices, and notes across people, vendors, and projects, serving humans and AI agents with strict per-area isolation, local-AI-only boundaries, per-person memory, and an isolated file reader (`seccomp` / Windows Job Objects). No AI can modify or delete anything.
>
> **ES:** El cerebro de una empresa, en su propia computadora. Guarda documentos y notas, los conecta en un grafo por personas, proveedores, proyectos y datos, mantiene el contexto de cada persona entre sesiones y responde por **API HTTP** y **MCP**. Cada quien ve solo sus áreas, lo marcado para IA local nunca sale a modelos de internet y ninguna IA puede cambiar ni borrar nada.

![Rust 2024](https://img.shields.io/badge/Rust-2024_Edition-000000?logo=rust)
![PostgreSQL 17](https://img.shields.io/badge/PostgreSQL-17_%2B_RLS_%2B_pgvector-336791?logo=postgresql&logoColor=white)
![MCP](https://img.shields.io/badge/MCP-Streamable_HTTP-4A154B)
![Sandbox](https://img.shields.io/badge/Reader_Sandbox-seccomp_%7C_Job_Objects-2E7D32)
![Docker Compose](https://img.shields.io/badge/Deploy-Docker_Compose-2496ED?logo=docker&logoColor=white)
![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)

---

## Qué hace

- **Un solo cerebro, vistas por área:** un documento puede pertenecer a una o varias áreas (Ventas, Compras, Nóminas). Los permisos se aplican tanto en Rust como con **Row-Level Security (RLS)** dentro de PostgreSQL.
- **Lo ajeno y lo inexistente responden igual:** misma respuesta, mismo código y tiempos redondeados en pasos fijos (`100 ms`) para no revelar si un documento, nodo o palabra existe en otra área.
- **Frontera `--solo-ia-local`:** impide que una IA externa lea áreas sensibles, incluso si el documento comparte otra área o si una IA intenta resumirlo en el contexto de la persona (*taint tracking*).
- **Contexto por persona entre sesiones e IAs:** cada persona conserva su perfil, preferencias, decisiones, pendientes y resumen de sesión. Lo comparten las IAs conectadas a su nombre; las IAs solo agregan y la persona corrige, retira o restaura versiones.
- **Grafo con pruebas verificables:** extrae automáticamente RFCs, correos y enlaces explícitos `[[tipo:Nombre]]` o `[[tipo:Origen|relación|tipo:Destino]]`. Cada nodo y conexión solo existe para quien puede ver el fragmento que lo prueba.
- **Lector de archivos aislado (`cerebro-lector`):** lee PDF, Word (`.docx`), Excel (`.xlsx`, `.xls`), CSV/TSV, PowerPoint (`.pptx`, incluidas notas del orador), correos (`.eml`), HTML, facturas electrónicas mexicanas (**CFDI 3.3 y 4.0**) y comprimidos (`.zip`) en un proceso aparte sin red, sin variables de entorno y con límites estrictos de memoria y CPU. Cualquier otro formato se guarda íntegro y se localiza por su ficha.
- **Auditoría obligatoria (*fail-closed*):** cada consulta o cambio deja registro en `auditoria` sin guardar tokens ni el contenido devuelto; si no se puede auditar, no se entrega respuesta.

---

## Arquitectura

```mermaid
flowchart TD
    P["Personas / Automatizaciones<br/>(HTTP API)"] --> C
    IA["Agentes de IA: Claude, locales, etc.<br/>(MCP /mcp)"] --> C

    subgraph Host["Servidor de la empresa (Docker Compose)"]
        C["cerebro (Rust · Axum · RMCP)<br/>Sesiones · Turnos · Paso 100 ms · Grafo · Obrero"]
        L["cerebro-lector (Proceso aislado)<br/>seccomp (Linux) / Job Object (Windows)<br/>Sin red · Sin entorno · Tope 1 GB / 120 s"]
        DB[("PostgreSQL 17 + RLS + pgvector<br/>Roles separados: lector · app · auditor · obrero")]
        FS[("Volumen originales<br/>Archivos por huella SHA-256")]

        C -->|"stdin (bytes)"| L
        L -->|"stdout (JSON validado)"| C
        C --> DB
        C --> FS
    end
```

| Rol de PostgreSQL | Quién lo usa | Qué puede hacer |
|---|---|---|
| `postgres` | Solo `cerebro preparar` (arranque) | Crear roles, extensiones y correr migraciones |
| `cerebro_gestor` | Solo CLI `admin` | Administrar áreas, sujetos y tokens (no lee documentos) |
| `cerebro_lector` | Consultas HTTP y MCP (`BEGIN READ ONLY`) | Solo lectura sujeta a RLS y `statement_timeout` de `3 s` |
| `cerebro_app` | Subidas y cambios de estado/contexto | Insertar por revisión y llamar funciones controladas (sin `UPDATE`/`DELETE` libre) |
| `cerebro_auditor` | Middleware de registro | Solo insertar en `auditoria` y registrar entregas a tokens de IA |
| `cerebro_obrero` | Cola de lectura de archivos | Tomar el siguiente archivo pendiente y guardar fragmentos/grafo (no ve áreas ni autores) |

---

## Instalar

Necesitas Docker con Compose: [Docker Engine](https://docs.docker.com/engine/install/ubuntu/) en Ubuntu 24.04 o [Docker Desktop](https://docs.docker.com/desktop/setup/install/windows-install/) en Windows. Los comandos se ejecutan en esta carpeta.

1. Copia `.env.example` como `.env` y genera una clave larga y distinta en cada renglón `CEREBRO_CLAVE_*`. **Se hace una sola vez**: la base conserva las claves del primer encendido.

   **En Ubuntu:**
   ```bash
   [ -e .env ] && echo "Ya hay un .env: no se cambió." || (umask 077; while IFS= read -r r; do case $r in CEREBRO_CLAVE_*=) echo "$r$(openssl rand -hex 24)";; *) echo "$r";; esac; done < .env.example > .env)
   ```

   **En Windows (PowerShell):**
   ```powershell
   if (Test-Path .env) { "Ya hay un .env: no se cambió." } else { Get-Content .env.example -Encoding UTF8 | ForEach-Object { if ($_ -match '^CEREBRO_CLAVE_\w+=$') { $b = New-Object byte[] 24; [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b); $_ + [BitConverter]::ToString($b).Replace('-', '').ToLower() } else { $_ } } | Set-Content .env -Encoding ASCII }
   ```

2. Levanta los servicios (la primera vez tarda varios minutos mientras compila):
   ```bash
   docker compose up -d --build --wait
   ```

El servidor escucha en `http://127.0.0.1:8090`, solo para esa máquina, y vuelve a encender con Docker. Nunca subas `.env` a un repositorio ni lo envíes por mensaje.

---

## Dueño, áreas y tokens

La administración se ejecuta con `docker compose run --rm admin <comando>`. Sin argumentos muestra toda la ayuda. Los comandos que crean recursos devuelven su UUID por `stdout`.

```bash
docker compose run --rm admin iniciar --dueno "Nombre"
docker compose run --rm admin area crear Ventas
docker compose run --rm admin area crear Nóminas --solo-ia-local
docker compose run --rm admin sujeto persona "Ana"
docker compose run --rm admin area asignar <sujeto> <área> --responsable
docker compose run --rm admin token crear <sujeto> --dias 90 --puede-subir
```

- **Responsable:** publica directo en su área y envía a la papelera documentos que pertenezcan únicamente a áreas donde es responsable. Sin `--responsable`, solo lee.
- **Dueño:** ve y administra todo; es el único que cambia las áreas de un documento ya publicado y restaura de la papelera.
- **`--solo-ia-local`:** impide que una IA externa lea esa área (incluso si el documento también está asignado a otra área normal).
- **Tokens:** se muestran **una sola vez** (`crb_...`, solo su hash SHA-256 vive en la base). Sin `--puede-subir` el token solo permite consultar y usar el contexto propio.
- **Bajas:** `sujeto baja <sujeto>` revoca todos sus tokens y los de las IAs a su nombre, y le retira sus áreas conservando lo que subió. Su contexto se cierra aparte.
- **Consultas:** `area lista`, `sujeto lista` y `token lista`.

---

## Subir notas y archivos

Si quien sube es responsable de una sola área, la nota o archivo se publica ahí; para elegir otra área se pasa `&area=<área>` (y `&nombre=archivo.pdf` cuando es un archivo). En cualquier otro caso —incluido todo lo que suba una IA— entra como **«Por revisar»**: solo lo ven quien lo subió y el dueño hasta que se confirme.

**En Ubuntu:**
```bash
read -rsp "Token: " TOKEN; echo
curl -X POST "http://127.0.0.1:8090/api/documentos?" \
     --url-query "titulo=Cotización Norte" \
     --url-query "nombre=cotizacion.md" \
     -H "Authorization: Bearer $TOKEN" --data-binary @cotizacion.md
```

**En Windows (PowerShell):**
```powershell
$token = Read-Host "Token"
$titulo = [uri]::EscapeDataString("Cotización Norte")
Invoke-RestMethod -Method Post "http://127.0.0.1:8090/api/documentos?titulo=$titulo&nombre=cotizacion.md" `
    -Headers @{ Authorization = "Bearer $token" } -InFile cotizacion.md
```

Para confirmar un documento «Por revisar»:

**Ubuntu:**
```bash
curl -X POST "http://127.0.0.1:8090/api/documentos/<documento>/confirmar" \
     -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
     -d '{"areas": ["<área>"]}'
```

**Windows (PowerShell):**
```powershell
Invoke-RestMethod -Method Post "http://127.0.0.1:8090/api/documentos/<documento>/confirmar" `
    -Headers @{ Authorization = "Bearer $token" } -ContentType "application/json" `
    -Body '{"areas": ["<área>"]}'
```

### Conectar entidades en el grafo

Además de detectar RFCs y correos electrónicos automáticamente, puedes enlazar entidades y relaciones dentro de cualquier texto:

- **Mención de nodo:** `[[proveedor:Aceros del Norte]]`, `[[proyecto:Planta 2]]`, `[[producto:Tubo 4 pulgadas]]`, `[[empleado:Mariana]]`, `[[dato:Meta 2027]]`.
- **Relación con prueba:** `[[proveedor:Aceros del Norte|surte|producto:Tubo 4 pulgadas]]`.

---

## Contexto por persona

Cada persona tiene un contexto persistente dividido en `persona`, `preferencias`, `decisiones`, `pendientes` y `sesion`. Lo leen y alimentan las IAs conectadas **a su nombre** para no perder continuidad al cambiar de sesión o de modelo.

- **Una IA solo agrega.** Corregir, retirar y restaurar lo hace únicamente la persona con su token; todas las versiones anteriores se conservan.
- **No salta permisos.** Un apunte basado en un documento deja de entregarse a quien pierda acceso a ese documento, y nada de un área `--solo-ia-local` llega a una IA externa.
- **Herencia de lectura:** si una IA leyó algo `--solo-ia-local` en las últimas 12 horas, lo que anote sin fuentes explícitas queda marcado con `"limitado": true` y no se entrega a IAs externas (la persona puede quitar el límite al corregirlo con `"sin_limites": true`).
- **Transparencia:** el dueño puede leer el contexto de cualquier persona y cada lectura queda registrada en `auditoria` (avísalo siempre a tu equipo; el encabezado de `contexto.md` también lo informa).

```bash
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8090/api/contexto.md -o contexto.md
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8090/api/contexto/historial
curl -X POST -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8090/api/contexto/apuntes/<apunte>/retirar
```

Para corregir un apunte:

**Ubuntu:**
```bash
curl -X POST "http://127.0.0.1:8090/api/contexto/apuntes/<apunte>/corregir" \
     -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
     -d '{"texto": "Prefiere las tablas con el total arriba", "sin_limites": true}'
```

**Windows (PowerShell):**
```powershell
$cuerpo = @{ texto = "Prefiere las tablas con el total arriba"; sin_limites = $true } | ConvertTo-Json
Invoke-RestMethod -Method Post "http://127.0.0.1:8090/api/contexto/apuntes/<apunte>/corregir" `
    -Headers @{ Authorization = "Bearer $token" } -ContentType "application/json; charset=utf-8" `
    -Body ([Text.Encoding]::UTF8.GetBytes($cuerpo))
```

Acciones exclusivas del dueño (con `--puede-subir` para cerrar/reabrir):

| Acción | Ruta |
|---|---|
| Leer el contexto de alguien | `GET /api/personas/<sujeto>/contexto` |
| Cerrar su contexto al dejar la empresa | `POST /api/personas/<sujeto>/contexto/cerrar` |
| Volver a abrirlo | `POST /api/personas/<sujeto>/contexto/reabrir` |

---

## Conectar una IA (MCP)

Cada IA lleva su propio sujeto y su propio token. **Nunca entregues el token de una persona a una IA**: `/mcp` rechaza tokens de persona y por `/api` la IA heredaría permisos humanos.

```bash
docker compose run --rm admin sujeto ia "Claude de Ana" --persona <sujeto_ana>
docker compose run --rm admin area asignar <sujeto_ia> <área_ventas>
docker compose run --rm admin token crear <sujeto_ia> --dias 90
```

- Con `--persona <persona>` (o `sujeto ligar <ia> <persona>`), la IA nunca ve más áreas que esa persona en ese instante y trabaja sobre su contexto.
- Por defecto toda IA se trata como **externa**. Agrega `--local` únicamente si el modelo corre en infraestructura propia de la empresa.

En **Claude Code**:
```bash
claude mcp add --transport http cerebro http://127.0.0.1:8090/mcp --header "Authorization: Bearer <token>"
```

### Herramientas MCP expuestas

| Herramienta | Función | Presupuesto |
|---|---|---|
| `buscar` | Hasta 10 fichas cortas y 5 nodos frecuentes (`"frase"`, `OR`, `-excluir`, insensible a acentos) | ≤ 1,500 tokens |
| `abrir_fragmento` | Texto completo de un fragmento con documento, ubicación exacta y fecha | ≤ 800 tokens |
| `ver_ficha` | Tipo, alias visibles y fragmentos donde se menciona un nodo | ≤ 800 tokens |
| `vecinos` | Relaciones entrantes/salientes de un nodo y los fragmentos que las prueban | ≤ 1,500 tokens |
| `leer_contexto` | `contexto.md` de la persona asociada o búsqueda focalizada dentro de sus apuntes | ≤ 800 / 1,500 tokens |
| `agregar_al_contexto` | Agrega un apunte nuevo con sus fuentes documentales (sin modificar ni borrar existentes) | Solo alta |

En `skills/` se incluyen dos skills opcionales listas para copiar a `.claude/skills/` o `.agents/skills/`:
- `cerebro-consultar`: búsqueda con sinónimos, navegación por grafo y citas obligatorias.
- `cerebro-contexto`: lectura al iniciar sesión y registro limpio de decisiones/pendientes al cerrar.

### Publicar `/mcp` hacia internet

Si conectas agentes en la nube, hazlo **siempre detrás de HTTPS** mediante un proxy inverso o túnel:

1. Publica **únicamente `/mcp`** — jamás expongas `/api` ni PostgreSQL.
2. Declara el dominio público en `.env` (`CEREBRO_HOSTS=cerebro.miempresa.mx`) y aplica `docker compose up -d --wait`.
3. Configura límites de tasa y conexiones por IP en el proxy.
4. Emite tokens de vigencia corta y revócalos en cuanto dejen de usarse.

---

## Respaldar y restaurar

### Respaldar

Respalda siempre **primero la base** y **después los originales**, para que la base nunca haga referencia a un archivo que aún no entró en la copia:

```bash
docker compose exec db pg_dump -U postgres -Fc -f /tmp/cerebro.dump cerebro
docker compose cp db:/tmp/cerebro.dump cerebro.dump
docker compose exec db rm /tmp/cerebro.dump
docker run --rm -v cerebro_originales:/datos:ro -v "${PWD}:/respaldo" ubuntu:24.04 tar -C /datos -czf /respaldo/originales.tgz .
```

Guarda `cerebro.dump`, `originales.tgz` y una copia separada de `.env` en almacenamiento cifrado con acceso restringido.

### Restaurar

1. Carga el respaldo en una base nueva sin tocar la actual:
   ```bash
   docker compose stop cerebro
   docker compose cp cerebro.dump db:/tmp/cerebro.dump
   docker compose exec db createdb -U postgres cerebro_nueva
   docker compose exec db pg_restore -U postgres -d cerebro_nueva --exit-on-error /tmp/cerebro.dump
   ```
   *(Si algo falla aquí, tu instalación sigue intacta: bórrala con `dropdb -U postgres cerebro_nueva` y arranca con `docker compose start cerebro`).*

2. Intercambia la base conservando la previa como `cerebro_anterior` y extrae los originales:
   ```bash
   docker compose exec db psql -U postgres -v ON_ERROR_STOP=1 -1 \
       -c "ALTER DATABASE cerebro RENAME TO cerebro_anterior" \
       -c "ALTER DATABASE cerebro_nueva RENAME TO cerebro"
   docker run --rm -v cerebro_originales:/datos -v "${PWD}:/respaldo:ro" ubuntu:24.04 tar -C /datos -xzpf /respaldo/originales.tgz
   docker compose up -d --wait
   ```

3. **Revisa `token lista` y `sujeto lista` antes de reabrir acceso externo:** un respaldo restaura los permisos, tokens no vencidos, asignaciones y contextos abiertos que existían en la fecha de esa copia.

4. Una vez verificado, elimina la base anterior y el archivo temporal:
   ```bash
   docker compose exec db dropdb -U postgres cerebro_anterior
   docker compose exec db rm /tmp/cerebro.dump
   ```

---

## Límites conocidos

- `--restringida` solo queda anotada en el área por ahora; aún no aplica reglas adicionales (el CLI avisa al usarla).
- Las respuestas se entregan en múltiplos de `100 ms`; con términos muy frecuentes y grandes volúmenes de documentos ajenos puede quedar una variación residual mínima.
- En Windows nativo (fuera de Docker), los Job Objects limitan memoria y procesos hijos de `cerebro-lector`, pero no aíslan la red como `seccomp` en Linux; en producción se recomienda correrlo en contenedores Linux / Docker.
- Quien administra físicamente el servidor puede leer el disco y la base: Cerebro aísla sujetos entre sí, no frente a `root` del equipo.

---

## Desarrollo y pruebas

```bash
docker compose --profile pruebas up -d --wait db-pruebas
cargo test
bash scripts/probar-ubuntu.sh
bash scripts/probar-lector.sh
bash scripts/medir.sh
```

- Las pruebas usan una instancia aislada en memoria (`db-pruebas`, puerto `5435`) y nunca tocan la base de producción (`5434`).
- Las licencias de todas las dependencias se validan con `cargo deny check licenses` en la raíz y en `lector/`.
- `scripts/medir.sh` verifica que el sistema encendido consuma menos de `500 MB` de RAM en reposo.
