# Cerebro

El cerebro de una empresa, en su propia computadora. Guarda notas, las conecta por personas,
proveedores, proyectos y datos, y responde a personas y a IA. Cada quien ve solo sus áreas, y
ninguna IA puede cambiar ni borrar nada.

Por ahora recibe texto (por ejemplo `.txt` y `.md`) y se usa por API y por MCP. Todavía no tiene página web.

## Instalar

Necesitas Docker con Compose: [Docker Engine](https://docs.docker.com/engine/install/ubuntu/) en
Ubuntu 24.04 o [Docker Desktop](https://docs.docker.com/desktop/setup/install/windows-install/) en
Windows. Los comandos se escriben en esta carpeta y son iguales en los dos, salvo donde se indica.

1. Copia `.env.example` como `.env` y pon una clave larga y distinta en cada renglón. **Se hace una
   sola vez**: la base se queda con las claves del primer encendido, y con otras no deja entrar.

   En Ubuntu, esto lo hace solo, y no toca un `.env` que ya exista:

   ```bash
   [ -e .env ] && echo "Ya hay un .env: no se cambió." || (umask 077; while IFS= read -r r; do case $r in CEREBRO_CLAVE_*=) echo "$r$(openssl rand -hex 24)";; *) echo "$r";; esac; done < .env.example > .env)
   ```

   En Windows, con PowerShell:

   ```powershell
   if (Test-Path .env) { "Ya hay un .env: no se cambió." } else { Get-Content .env.example -Encoding UTF8 | ForEach-Object { if ($_ -match '^CEREBRO_CLAVE_\w+=$') { $b = New-Object byte[] 24; [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b); $_ + [BitConverter]::ToString($b).Replace('-', '').ToLower() } else { $_ } } | Set-Content .env -Encoding ASCII }
   ```

2. Enciéndelo. La primera vez tarda varios minutos porque lo compila:

   ```
   docker compose up -d --build --wait
   ```

Queda en `http://127.0.0.1:8090`, solo para esta computadora, y vuelve a encender con Docker. No
subas `.env` a ningún repositorio ni lo mandes por mensaje.

## Dueño, áreas y tokens

La administración se hace con `docker compose run --rm admin <comando>`. Sin comando muestra la
ayuda completa. Los comandos que crean algo devuelven su identificador; con ese se indica después.

```
docker compose run --rm admin iniciar --dueno "Nombre"
docker compose run --rm admin area crear Ventas
docker compose run --rm admin area crear Nóminas --solo-ia-local
docker compose run --rm admin sujeto persona "Ana"
docker compose run --rm admin area asignar <sujeto> <área> --responsable
docker compose run --rm admin token crear <sujeto> --dias 90 --puede-subir
```

- **Responsable** publica en su área y manda a la papelera lo que es solo de sus áreas. Sin
  `--responsable`, solo lee. El dueño ve y hace todo; solo esa persona cambia las áreas de un
  documento ya publicado y restaura de la papelera.
- **`--solo-ia-local`** impide que una IA de internet lea esa área. Un documento que esté en esa
  área y en otra tampoco se le muestra.
- **El token se muestra una sola vez.** Sin `--puede-subir` solo sirve para leer y para el
  contexto propio.
- **Alguien se va:** `sujeto baja <sujeto>` revoca sus tokens y los de las IA a su nombre, y le
  quita sus áreas. Lo que subió se conserva. Su contexto se cierra aparte.
- `area lista`, `sujeto lista` y `token lista` muestran lo que hay.

## El contexto de cada persona

Cada persona tiene un contexto: quién es, sus preferencias, decisiones, pendientes y un resumen de
cada sesión. Lo llenan y lo leen las IA conectadas **a su nombre**, así que no se pierde al cambiar de
sesión, de programa o de proveedor. Cómo ponerlas a su nombre está en
[Conectar una IA](#conectar-una-ia).

- **Una IA solo agrega.** Corregir, retirar y restaurar lo hace la persona, con su token, y las
  versiones anteriores se conservan.
- **No salta permisos.** Un apunte que salió de un documento deja de entregarse a quien ya no puede
  ver ese documento, y nada de un área «solo IA local» llega a una IA de internet.
- **Lo que lee una IA limita lo que anota.** Si leyó algo de un área «solo IA local», incluso en el
  contexto, su apunte no llega a las IA de internet. La respuesta lo dice con `"limitado": true`, y la
  persona puede quitar el límite al corregirlo.
- **Quien es dueño puede leerlo**, y cada lectura queda registrada. **Avísalo a tu equipo antes de
  empezar.** El archivo también lo dice arriba. Nadie más lo lee.

Guarda antes tu token en la variable, como en [Subir una nota](#subir-una-nota). En PowerShell escribe
`curl.exe` en lugar de `curl`.

```
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8090/api/contexto.md -o contexto.md
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8090/api/contexto/historial
curl -X POST -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8090/api/contexto/apuntes/<apunte>/retirar
```

La primera descarga el tuyo; la segunda da los apuntes con su identificador. Para deshacer lo último,
`/restaurar`. Para corregir, en Ubuntu:

```bash
curl -X POST "http://127.0.0.1:8090/api/contexto/apuntes/<apunte>/corregir" \
     -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
     -d '{"texto": "Prefiere las tablas con el total arriba", "sin_limites": true}'
```

En Windows, con PowerShell:

```powershell
$cuerpo = @{ texto = "Prefiere las tablas con el total arriba"; sin_limites = $true } | ConvertTo-Json
Invoke-RestMethod -Method Post "http://127.0.0.1:8090/api/contexto/apuntes/<apunte>/corregir" -Headers @{ Authorization = "Bearer $token" } -ContentType "application/json; charset=utf-8" -Body ([Text.Encoding]::UTF8.GetBytes($cuerpo))
```

Sin `sin_limites`, conserva los que tenía.

Con el token del dueño, que para cerrar y reabrir necesita `--puede-subir`:

| Qué | Cómo |
|---|---|
| Leer el de alguien | `GET /api/personas/<sujeto>/contexto` |
| Cerrarlo cuando deja la empresa | `POST /api/personas/<sujeto>/contexto/cerrar` |
| Volver a abrirlo | `POST /api/personas/<sujeto>/contexto/reabrir` |

Cerrado, ni la persona ni sus IA lo leen ni le agregan. No se borra nada.

## Subir una nota

Si quien sube es responsable de una sola área, la nota se publica ahí; para elegir otra se agrega
`&area=<área>` a la dirección. En los demás casos queda «Por revisar»: solo la ven quien la subió y el dueño, hasta
que alguien con permiso la confirma con sus áreas. Lo que sube una IA siempre queda así.

En Ubuntu:

```bash
read -rsp "Token: " TOKEN; echo
curl -X POST "http://127.0.0.1:8090/api/documentos?" --url-query "titulo=Cotización Norte" \
     -H "Authorization: Bearer $TOKEN" --data-binary @cotizacion.md
```

En Windows, con PowerShell:

```powershell
$token = Read-Host "Token"
$titulo = [uri]::EscapeDataString("Cotización Norte")
Invoke-RestMethod -Method Post "http://127.0.0.1:8090/api/documentos?titulo=$titulo" -Headers @{ Authorization = "Bearer $token" } -InFile cotizacion.md
```

Responde con el identificador del documento y su estado. Para confirmar uno «Por revisar», en la
misma ventana:

```bash
curl -X POST "http://127.0.0.1:8090/api/documentos/<documento>/confirmar" \
     -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
     -d '{"areas": ["<área>"]}'
```

```powershell
Invoke-RestMethod -Method Post "http://127.0.0.1:8090/api/documentos/<documento>/confirmar" -Headers @{ Authorization = "Bearer $token" } -ContentType "application/json" -Body '{"areas": ["<área>"]}'
```

Para conectar cosas, escribe `[[tipo:nombre]]` dentro de la nota: `[[proveedor:Aceros del Norte]]`.

## Conectar una IA

Cada IA lleva su propio sujeto y su propio token. **Nunca le pongas el token de una persona**:
`/mcp` lo rechaza, y por la API la IA podría hacer todo lo que esa persona puede.

```
docker compose run --rm admin sujeto ia "Claude de ventas"
docker compose run --rm admin area asignar <sujeto> <área de ventas>
docker compose run --rm admin token crear <sujeto> --dias 90
```

Si la usa una sola persona, ponla a su nombre con `--persona <persona>` al crearla, o después con
`sujeto ligar <ia> <persona>`: así nunca ve más que esa persona, aunque se le quite un área.

Se considera externa. Usa `--local` solo si el modelo corre en una computadora de la empresa.

En Claude Code:

```
claude mcp add --transport http cerebro http://127.0.0.1:8090/mcp --header "Authorization: Bearer <token>"
```

En `skills/` hay dos carpetas: `cerebro-consultar` le enseña a buscar con sinónimos y a citar, y
`cerebro-contexto`, a recordar entre sesiones. Cópialas a `.claude/skills/` de tu proyecto o de tu
usuario. Son opcionales: lo esencial llega por MCP.

### Fuera de esta computadora

Una IA que trabaja en internet necesita una dirección pública. **Siempre con HTTPS**: sin él, el
token viaja a la vista. Con un proxy o un túnel:

1. Publica **solo `/mcp`**, nunca `/api` ni PostgreSQL.
2. Pon el nombre público en `.env`, por ejemplo `CEREBRO_HOSTS=cerebro.miempresa.mx`, y repite
   `docker compose up -d --wait`. Cualquier otro nombre se rechaza.
3. Limita las peticiones y las conexiones por cliente en el proxy. El cerebro reparte su trabajo
   entre sujetos, pero no distingue a los desconocidos, y cada intento sin permiso se registra.
4. Usa tokens que venzan pronto y revócalos cuando ya no hagan falta.

Una llave fija es la misma para todos los que usan ese conector. Si lo comparte un equipo, dale solo
áreas que todo el equipo pueda ver.

## Respaldar

Son dos cosas y van juntas: la base y los archivos originales. **Primero la base**, para que no
mencione un original que no quedó en la copia.

```
docker compose exec db pg_dump -U postgres -Fc -f /tmp/cerebro.dump cerebro
docker compose cp db:/tmp/cerebro.dump cerebro.dump
docker compose exec db rm /tmp/cerebro.dump
docker run --rm -v cerebro_originales:/datos:ro -v "${PWD}:/respaldo" ubuntu:24.04 tar -C /datos -czf /respaldo/originales.tgz .
```

Los dos archivos contienen todo lo de la empresa, sin cifrar: guárdalos en otro disco, con acceso
limitado. Respalda también `.env`, aparte.

## Restaurar

Reemplaza lo que haya en el cerebro. En una computadora nueva, instala primero. Pon los dos archivos
del respaldo en esta carpeta.

1. Carga el respaldo aparte, sin tocar lo que hay:

   ```
   docker compose stop cerebro
   docker compose cp cerebro.dump db:/tmp/cerebro.dump
   docker compose exec db createdb -U postgres cerebro_nueva
   docker compose exec db pg_restore -U postgres -d cerebro_nueva --exit-on-error /tmp/cerebro.dump
   ```

   **Si algo falla, detente aquí.** Tu cerebro sigue igual: enciéndelo con
   `docker compose start cerebro`, y antes de volver a intentar borra la copia a medias con
   `docker compose exec db dropdb -U postgres cerebro_nueva`.

2. Si no hubo errores, cámbiala por la actual, que se conserva como `cerebro_anterior`:

   ```
   docker compose exec db psql -U postgres -v ON_ERROR_STOP=1 -1 -c "ALTER DATABASE cerebro RENAME TO cerebro_anterior" -c "ALTER DATABASE cerebro_nueva RENAME TO cerebro"
   docker run --rm -v cerebro_originales:/datos -v "${PWD}:/respaldo:ro" ubuntu:24.04 tar -C /datos -xzpf /respaldo/originales.tgz
   docker compose up -d --wait
   ```

3. **Revisa `token lista` y `sujeto lista` antes de volver a publicarlo.** Un respaldo trae los
   permisos de ese día: vuelven los tokens revocados después, si no han vencido, las áreas que ya
   habías quitado y la persona a cuyo nombre iba cada IA. También se reabren los contextos que
   cerraste después.

4. Cuando compruebes que todo está bien, borra lo que sobra:

   ```
   docker compose exec db dropdb -U postgres cerebro_anterior
   docker compose exec db rm /tmp/cerebro.dump
   ```

## Qué se registra

Cada petición deja un renglón en la tabla `auditoria`: quién, qué, cuándo y con qué resultado. Si no
se puede registrar, no se entrega la respuesta. Se guarda lo que se buscó (hasta 500 caracteres),
sin tokens. Un cambio puede quedar hecho aunque falle su registro; en ese caso se responde con error.

## Límites conocidos

- «Restringida» solo se anota en el área: todavía no protege nada.
- Las respuestas salen en pasos de 100 ms para que lo que tardan no revele lo que alguien no puede
  ver. Con palabras muy comunes y muchos documentos ajenos puede quedar una diferencia pequeña.
- Quien administra la computadora puede leer la base. El cerebro protege entre sujetos, no contra
  quien controla el equipo.

## Desarrollo

```
docker compose up -d --wait db-pruebas
cargo test
bash scripts/probar-ubuntu.sh
bash scripts/medir.sh
```

Las pruebas usan su propia base, en el puerto 5435 y con claves fijas. Nunca tocan la instalación.
Varias miden tiempos: si la computadora está ocupada, pueden fallar sin que haya un error.
`medir.sh` revisa que el cerebro encendido use menos de 500 MB en reposo.
