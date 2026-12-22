# Cerebro de empresa: diseño

Fecha: 22 de diciembre de 2026. Estado: **aprobado por el usuario el 22 de diciembre de 2026**, con más fuentes pedidas en ese mismo mensaje (sección 4.1).
Lo marcado con (P) es propuesta de Claude, no algo que haya pedido el usuario.

## 1. Qué es y para qué

Un solo cerebro por empresa que reúne archivos, imágenes, notas y bases de datos, los conecta en un grafo y los pone al alcance de cualquier IA. De él salen subcerebros por área (ventas, compras, nóminas).

La meta es que una IA proactiva encuentre **problemas que la empresa no sabía que tenía**. El grafo es el medio: conecta los datos y evita gastar tokens leyendo archivos completos.

### Objetivos
- Se instala en la empresa (self-hosted) y puede funcionar sin que ningún dato salga de ahí.
- Gasta pocos recursos y pocos tokens.
- Cada persona y cada IA ve solo lo que le toca.
- Los archivos entran a mano o de forma automática, y **se acepta cualquier tipo de archivo**.
- Funciona en Linux, con Ubuntu 24.04 como sistema principal, y también en Windows.
- Cualquier IA se conecta por MCP o por API, con skills que le enseñan a usarlo.

### Fuera de alcance
- No ejecuta acciones: no paga, borra ni envía nada en los sistemas de la empresa.
- No reemplaza al ERP ni al sistema contable.
- No es un servicio en la nube para varias empresas: cada empresa tiene su instalación.

### Sería un fracaso si
- Alguien ve un dato de un área ajena, aunque sea en un resumen, un conteo o el nombre de un nodo.
- Da cifras sin fuente o calculadas «a ojo» por la IA.
- Manda tantas falsas alarmas que dejan de leerlo.

## 2. Etapas

| Etapa | Contenido |
|---|---|
| **1. Base** | PDF, Word, Excel, presentaciones, fotos, notas, una base SQL, Google Drive y Sheets, grafo, permisos, web, API, MCP y skills |
| **2. Vigilante** | Revisión programada, revisión al llegar información nueva y 3 a 5 tipos de hallazgos que valgan dinero |
| **3. Expansión** | Video y audio, NoSQL, bases vectoriales, OneDrive, Dropbox, S3, nóminas reales, OAuth y más áreas |

Este documento detalla la etapa 1. Las etapas 2 y 3 tendrán su propio diseño; aquí solo se deja listo lo que necesitan. Durante la etapa 1 se busca a mano algún problema real con los datos del piloto, para saber pronto si el vigilante vale la pena.

## 3. Formas de construirlo

| Opción | A favor | En contra |
|---|---|---|
| **A. Rust + PostgreSQL (elegida)** | Ligera; la base también aplica los permisos; grafo, textos y vectores juntos | Dos servicios que instalar |
| B. Solo Rust con base incluida | La instalación más simple | Los permisos dependen solo de nuestro código |
| C. Adaptar RAGFlow | Demo rápida | Recomienda 16 GB de RAM y 4 núcleos; permisos por adaptar |

El usuario eligió la A el 22 de diciembre de 2026.

## 4. Arquitectura

```
 Personas          IAs (Claude, ChatGPT, local)      Carpetas / n8n
    │ web                   │ MCP o API                    │ API
    └───────────────┬───────┴──────────────────────────────┘
                    ▼
      ┌──────────────────────────────┐
      │  CEREBRO (un programa Rust)  │
      │  web · API · MCP · permisos  │
      │  cola de trabajo · embeddings│
      │  lector de archivos aislado  │
      └───┬──────────┬───────────┬───┘
          ▼          ▼           ▼
     PostgreSQL   Originales   Base SQL de la empresa
     + pgvector   en disco     (solo lectura)
          
      Opcional: modelo de lenguaje local o externo
```

- **Un programa y una base**, con Docker Compose. La preparación de la base y la administración corren aparte: el servidor nunca tiene la clave de administrador. El modelo de lenguaje local es un tercer servicio opcional.
- **La cola de trabajo vive en PostgreSQL**; no se necesita Redis.
- **El grafo vive en tablas de PostgreSQL** (nodos, conexiones y pruebas). No se usa una base de grafos aparte (P).
- **Los embeddings se calculan localmente** dentro del programa (P).
- **El lector de archivos corre en un proceso separado**, con límite de memoria y tiempo y sin acceso a la red ni a la base. Un PDF dañado o malicioso no debe tumbar el cerebro (P).

### Tecnologías
Licencias revisadas el 22 de diciembre de 2026.

| Función | Tecnología | Licencia |
|---|---|---|
| Web y API | `axum` | MIT |
| MCP | `rmcp`, SDK oficial de Rust | Apache 2.0 / MIT |
| Base, grafo y permisos | PostgreSQL con `sqlx` | PostgreSQL / Apache 2.0 o MIT |
| Vectores | `pgvector` | PostgreSQL |
| Leer documentos, OCR y audio | `xberg` | MIT |
| Tablas de Excel | `calamine` | MIT |
| Embeddings | `Qwen3-Embedding-0.6B` con `ort` o `fastembed` | Apache 2.0 |
| Drive, OneDrive, Dropbox, S3 | `opendal` | Apache 2.0 |
| SQL Server | `tiberius` | Apache 2.0 o MIT |
| MongoDB y Qdrant | sus clientes oficiales de Rust | Apache 2.0 |
| Página web y grafo visual | Svelte y Sigma.js | MIT |
| IA local (opcional) | Ollama con un modelo Apache 2.0, como Qwen3.5 | MIT / Apache 2.0 |

**No se incluyen en el producto:**
- **n8n:** su licencia limita el uso comercial. La empresa puede conectar el suyo por la API.
- **MinIO:** AGPL y archivado. Los originales van en disco.
- **FFmpeg:** su licencia depende de cómo se compile (LGPL o GPL). Si hace falta para sacar imágenes de un video, será un componente opcional aparte.

La construcción revisa las licencias de todas las dependencias con `cargo deny` y falla si aparece una no permitida.

## 4.1 Fuentes

Todo llega al **mismo cerebro central**; los subcerebros salen de él como vistas (sección 8). Cada fuente se agrega con la misma interfaz, sin cambiar el resto.

| Fuente | Cómo entra | Etapa |
|---|---|---|
| PDF, Word, notas, fotos, presentaciones | Texto y OCR; las presentaciones incluyen notas del orador | 1 |
| Excel y CSV | Tablas consultables | 1 |
| Una base SQL | En vivo, solo lectura | 1 |
| Google Drive | Carpetas elegidas; cada una con su área | 1 |
| Google Sheets | Como tablas, igual que Excel | 1 |
| Video y audio | Transcripción con minuto exacto; las imágenes del video requieren un modelo con visión | 3 |
| MongoDB y otras NoSQL | En vivo, solo lectura; se infieren los campos | 3 |
| Bases vectoriales, como Qdrant | Se lee el texto guardado y se recalculan los vectores | 3 |
| OneDrive, Dropbox, S3 | Igual que Drive | 3 |

- **Google:** acceso de solo lectura con la cuenta o aplicación de cada empresa. Se revisan cambios cada 5 minutos (P), porque los avisos instantáneos requieren una dirección pública. Los permisos de Drive no se copian: manda el área asignada a la carpeta.
- **Vectores ajenos:** no se mezclan con los nuestros, porque cada modelo genera vectores incompatibles. Si solo hay vectores sin texto, no se pueden aprovechar.

## 5. Cómo entra la información

1. **Llega** por la web (arrastrar archivos o carpetas completas, o tomar una foto desde el celular), por una carpeta vigilada o por la API.
2. **Se organiza solo.** El sistema detecta tipo, fecha, tema, clientes, proveedores y productos. El área sigue las reglas de abajo.
3. **Se guarda el original** y se calcula su huella. Si es idéntico a otro, no se procesa de nuevo. Si cambió, se crea una versión nueva y la anterior deja de usarse en respuestas.
4. **Se lee** según su tipo.
5. **Se conecta** al grafo.

| Tipo | Tratamiento |
|---|---|
| PDF, Word, TXT, notas, presentaciones | Texto en fragmentos, con página, sección o diapositiva |
| Imágenes y escaneados | OCR; descripción de la foto solo si hay un modelo con visión |
| Excel y CSV | Tablas consultables, con hoja y fila |
| Factura XML (CFDI) (P) | Lectura por reglas: RFC, conceptos, importes |
| Base SQL | Conexión en vivo; ver sección 6 |

**Ningún tipo de archivo se rechaza.** Si el cerebro no sabe leerlo, guarda el original y lo hace localizable por nombre, tipo, fecha, área y quien lo subió; cuando se agregue un lector para ese formato, se procesa sin volver a subirlo. Los comprimidos se abren con límite de tamaño y de niveles. Ningún archivo subido se ejecuta, y siempre se descarga como adjunto. El tamaño máximo lo configura cada empresa.

Si un archivo falla, aparece en la web con el motivo y un botón para reintentar. El OCR con baja confianza se marca como dudoso.

### Cómo se asigna el área
El área decide quién ve el archivo, así que un error aquí es una filtración.

1. Si viene de una carpeta o conexión con área fija, usa esa.
2. Si quien lo sube tiene una sola área, usa esa.
3. En otro caso, el sistema sugiere y la persona confirma con un clic, uno por uno o en grupo.
4. Si parece delicado (sueldos, datos bancarios, expedientes) y su área no es restringida, se detiene en «Por revisar».

«Por revisar» solo lo ven quien subió el archivo y el dueño. El sistema nunca amplía por su cuenta quién puede ver algo. Las correcciones se pueden guardar como regla, por ejemplo «lo de este proveedor va a compras».

### Actualización
| Origen | Cuándo se refleja |
|---|---|
| Base SQL, movimientos | Al momento: se consulta en vivo |
| Base SQL, catálogos del grafo | Cada 5 minutos, configurable (P) |
| Carpeta vigilada, web y API | Se detecta en segundos; queda listo al terminar de leerse |

Además de los avisos de la carpeta, una revisión periódica recoge lo que se haya escapado. Cada respuesta indica la fecha de su dato. Capturar cada cambio de la base al instante (CDC) queda para la etapa 3, si el piloto lo necesita.

### Borrado
Solo una persona con permiso borra, desde la web. El archivo deja de aparecer de inmediato y pasa 30 días en la papelera (P); después se eliminan el original, sus fragmentos, sus vectores y las conexiones que solo dependían de él. Si desaparece de una carpeta vigilada, no se borra del cerebro: se marca para que una persona decida.

## 6. Bases de datos de la empresa

- Se conectan con un usuario **de solo lectura**. Los datos se quedan donde están. Al conectar, el cerebro revisa los permisos de ese usuario y **rechaza la conexión si puede escribir o borrar**.
- El cerebro lee tablas, columnas y llaves. Una persona confirma qué significa cada tabla y a qué área pertenece. Una columna puede ser más restringida que su tabla.
- Al grafo solo entran catálogos elegidos, como clientes, productos y proveedores. Los movimientos se consultan en vivo.
- **La IA no escribe SQL libre.** Pide tabla, columnas, filtros, agrupación y sumas; el servidor revisa permisos y arma la consulta, con límite de filas y de tiempo (P).
- El primer motor (SQL Server, MySQL, PostgreSQL u otro) se decide según la empresa piloto. La conexión queda detrás de una interfaz común para sumar los demás.

## 7. El grafo

- **Nodos:** cliente, proveedor, producto, empleado, documento, proyecto y tabla.
- **Conexiones:** por ejemplo «Proveedor X *factura* Producto Y».
- **Toda conexión guarda su prueba:** archivo, página o fila, fecha y si salió por regla o por IA.
- **Reglas primero.** Excel, SQL y XML se conectan sin IA. La IA lee solo texto libre, una vez por versión.
- **Sin modelo configurado el cerebro sigue funcionando** con reglas, palabras clave y embeddings.
- **Identidad:** un nodo puede tener varios identificadores. Cliente y proveedor comparten el tipo «entidad», porque un mismo RFC puede ser ambos; el papel va en la conexión.
- **Nombres:** el nombre de un nodo sale de una mención visible para quien pregunta, no de quien lo creó primero.
- **Duplicados:** se unen solos cuando coincide un identificador fuerte (RFC, SKU, correo). Los parecidos por nombre los confirma una persona. Toda unión se puede deshacer.

## 8. Permisos y subcerebros

Un **subcerebro es una vista** del mismo cerebro, no una copia.

- **Dueño:** ve todo y administra. **Responsable de área:** sube y corrige en su área. **Lector:** consulta.
- Una persona puede tener varias áreas. Un archivo puede pertenecer a varias y lo ve quien tenga cualquiera de ellas.
- Cada IA usa un token propio, ligado a áreas concretas, con vencimiento y revocable.

### Reglas que no se rompen
1. El permiso se aplica **antes** de buscar y antes de que la IA lea.
2. Un fragmento hereda el permiso de su archivo.
3. Una conexión se ve solo si se puede ver al menos una de sus pruebas, y solo se muestran esas pruebas.
4. Un nodo se ve solo si aparece en algo visible. Su ficha se arma con datos visibles; no hay un resumen global.
5. Un hallazgo se ve solo si se pueden ver **todas** sus pruebas.
6. No se avisa que «hay resultados ocultos», ni con conteos.

7. Lo ajeno y lo inexistente responden igual.
8. Solo el dueño cambia el área de un archivo ya publicado.
9. Por MCP solo entran tokens de IA, y toda IA es externa salvo que el administrador la declare local. Un token de persona no debe ponerse en una IA: por la API no se puede distinguir.

Se aplican dos veces: en el programa y con seguridad por fila (RLS) en PostgreSQL. El programa consulta con un usuario de base que no puede saltarse RLS. En la base externa los aplica el servidor al armar cada consulta. RLS no protege si un atacante logra ejecutar SQL arbitrario, porque podría cambiar el sujeto; por eso ninguna consulta se arma pegando texto.

### IA local y externa
Cada área puede marcarse **«solo IA local»**. Sus datos no se entregan a tokens externos ni a modelos externos al procesar archivos. El administrador declara si un token es local; el sistema no puede comprobarlo por sí mismo.

### Nada se borra por una IA
1. No existe herramienta MCP para borrar o modificar.
2. Las consultas de MCP usan un usuario de PostgreSQL que solo puede leer. El registro de consultas se escribe por otra vía.
3. El vigilante lee con las mismas restricciones y solo puede agregar hallazgos en su propia tabla.
4. Una IA con permiso de subir solo agrega a «Por revisar»; no reemplaza ni borra.
5. Respaldo diario automático, guardado aparte (P).

Límite: esto protege lo que pasa por el cerebro. Si la empresa le da a su IA acceso directo a la carpeta o a la base, el cerebro no puede impedir lo que haga por ahí.

### Seguridad
- Todo contenido se entrega a la IA marcado como datos, no como instrucciones. Esto reduce el riesgo de instrucciones ocultas, pero no lo elimina; la protección real es que las herramientas solo leen y respetan permisos.
- Queda registro de quién consultó qué y cuándo.
- Quien administra el servidor físico puede llegar a los datos. Se recomienda disco y respaldos cifrados.

## 9. Conexión con las IA

| Herramienta MCP | Qué devuelve |
|---|---|
| `buscar` | Hasta 10 fichas cortas |
| `ver_ficha` | Datos y conexiones principales de un nodo |
| `vecinos` | Conexiones de un nodo, filtradas por tipo |
| `abrir_fragmento` | Un fragmento con su fuente |
| `listar_tablas` | Tablas y columnas permitidas |
| `consultar_tabla` | Filas o sumas exactas, con su origen |

Todas son de solo lectura; la única excepción será la de agregar al contexto de la persona, que solo agrega. La API ofrece lo mismo, además de subir archivos con un token que tenga ese permiso; lo que sube una IA queda en «Por revisar».

**Ahorro de tokens:** la IA avanza de fichas a conexiones y luego a fragmentos. Límites iniciales (P): 1,500 tokens por búsqueda y 800 por fragmento.

**Skills:** enseñan el orden de uso y a citar fuentes; nunca otorgan permisos. Las IA que no usan skills reciben lo esencial en las instrucciones del servidor MCP.

| Skill | Para qué | Cuándo |
|---|---|---|
| `cerebro-consultar` | Preguntar, buscar con sinónimos, citar y decir «no lo encontré» | Al cerrar el bloque 1 |
| `cerebro-contexto` | Leer el contexto al empezar y agregar lo nuevo al terminar | Con el contexto por persona |
| `cerebro-subir` | Subir y ordenar archivos | Bloque 2 |
| `cerebro-gastos` | Totales por periodo, área o proveedor, y comparaciones | Bloque 3 |
| `cerebro-buscar-problemas` | Revisar por iniciativa propia dónde se pierde dinero | Etapa 2 |

**Preguntas de dinero:** «cuánto gastamos en nómina» se responde con una suma hecha por la base (`consultar_tabla`), nunca calculada por la IA a partir de textos. La respuesta dice periodo, tabla y qué quedó fuera. Un Excel se consulta igual, como tabla.

**Búsqueda proactiva del dueño:** el dueño conecta la IA que elija y esta revisa pagos duplicados, alzas de precio por proveedor, cargos recurrentes sin uso, facturas vencidas y gastos fuera de lo normal. Cada hallazgo lleva monto, prueba y qué revisar; es una sospecha hasta que una persona la confirme. Si la IA es externa, no recibe las áreas «solo IA local».

**Agentes proactivos que se conectan:** Claude Duet y Muse, de Meta (elegidos por el usuario). Trabajan en la nube de su proveedor, así que cuentan como IA externas y necesitan llegar al cerebro por internet.

**Cómo entra cada IA** (documentación de Anthropic consultada el 22 de diciembre de 2026; lo de Muse viene de terceros y falta confirmarlo):

| IA | Qué necesita | Cuándo |
|---|---|---|
| Claude Code en la misma red | Token | Etapa 1 |
| Claude (web, escritorio y Cowork) | Dirección HTTPS pública y token en `Authorization`; no exige OAuth | Etapa 1, bloque 5 |
| Claude Duet | Lo mismo: usa los conectores que la cuenta ya tiene en Claude. Falta probar uno propio en una conversación y en una tarea programada | Etapa 1, bloque 5 |
| Muse, de Meta | Sin confirmar: conector propio sobre la API, o MCP enviado a revisión de Meta | Etapa 2 |
| ChatGPT | Por confirmar; se prevé OAuth | Etapa 3 |

- En planes de equipo de Claude, una llave fija es la misma para todos los que usan el conector: el cerebro no sabría quién pregunta. Ahí la llave se liga solo a áreas comunes, y el contexto por persona necesita OAuth.
- El cerebro sigue cerrado al exterior por defecto. Publicarlo es decisión de cada empresa: solo `/mcp`, por un proxy o túnel con HTTPS, con llaves que vencen y límite de peticiones. La página web y la administración no se publican.
- Si un agente no puede revisar por su cuenta, el vigilante de la etapa 2 cubre esa parte.

### Encontrar lo más probable, rápido

Pedido por el usuario: que funcione como un buscador, con una descripción por archivo, y que siga siendo rápido con 10 TB de archivos.

- **Descripción por documento:** de qué trata, tipo, fechas, personas, empresas y palabras clave. Se arma al subirlo: con reglas siempre, y con el modelo que elija la empresa si lo hay. Tiene los mismos permisos que su documento, y una persona puede corregirla. Si el área es «solo IA local», no la escribe una IA externa.
- **Se busca a la vez en las descripciones y en los fragmentos.** La descripción sola no basta: puede omitir un dato que está en la página 87.
- **Tres señales que se combinan en un solo orden:** palabras exactas, significado y conexiones del grafo. Influyen también la fecha y el tipo de documento. Un RFC, folio o nombre exacto va primero.
- **Palabras parecidas:** «sueldos» también encuentra «salarios», «nómina» o «percepciones», por tres vías: el significado, un diccionario de sinónimos de negocio que cada empresa puede ampliar con sus propias palabras, y la IA conectada, que busca con varias formas a la vez. Lo exacto va antes que lo parecido.
- **Se apunta al lugar exacto:** página, hoja y fila, diapositiva o minuto del video, para que la IA lea solo esa parte.
- **De qué trata un video:** se transcribe su audio con el minuto de cada frase, se lee el texto que aparece en pantalla y, si hay un modelo con visión, se describen algunas imágenes. De ahí sale su descripción. Un video sin voz ni texto y sin modelo con visión solo se encuentra por su nombre, fecha y lo que escriba una persona; se marca para que alguien lo complete.
- **Resultado:** los documentos más probables con el fragmento que lo prueba. Si nada se parece lo suficiente, se dice que no se encontró.
- **Los archivos originales no se recorren al buscar.** Solo se consultan el texto extraído y sus índices, que pesan mucho menos.
- **Crecimiento (P):** vectores por documento para todo; vectores por fragmento solo donde quepan en el equipo. Índices divididos si una sola tabla deja de cumplir la meta.
- **Metas (P):** la mitad de las búsquedas de una persona de un área en menos de 0.3 s y 95 de cada 100 en menos de 1 s. Se mide por escalones de 500 mil, 5 millones y 50 millones de fragmentos, y no se promete un tamaño que no se haya medido.
- Toda señal nueva pasa las mismas pruebas de permisos y de pistas por tiempo que la búsqueda por palabras.

### Contexto de cada persona, con cualquier IA

Pedido por el usuario: que el contexto no se pierda entre sesiones ni al cambiar de proveedor o usar varias IA. Se construye al terminar el bloque 1, antes del bloque 2.

- **Vive en el cerebro, no en la IA.** Cada persona tiene un `contexto.md` que puede leer, corregir y descargar. Toda IA conectada a su nombre lo recibe al empezar.
- **Dos partes:** el archivo, corto (P: hasta 800 tokens), con quién es, en qué trabaja, preferencias, decisiones y pendientes; y un resumen fechado de cada sesión, que se busca solo cuando hace falta. No se cargan conversaciones completas: gastaría tokens y confundiría.
- **La IA agrega, nunca borra ni reemplaza.** Cada apunte guarda fecha, IA que lo escribió y documentos en que se basa. La persona corrige o borra, y se conservan versiones.
- **Cada IA se conecta a nombre de una persona,** con su propia llave y nunca con más permisos que ella.
- **El contexto no salta permisos.** Un apunte basado en un documento se entrega solo si la persona todavía ve ese documento y la IA puede recibirlo: nada de un área «solo IA local» llega a una IA externa. Si la IA no indica la fuente, el apunte hereda las áreas de lo que abrió en esa sesión.
- **Un apunte es un dato, no una orden.** Así un documento malicioso no puede dejar instrucciones para las sesiones siguientes.
- **El dueño puede leerlo** (decidido por el usuario) y cerrarlo cuando alguien deja la empresa. Cada persona lo sabe: su contexto lo dice arriba, y queda registro de cada lectura del dueño. Nadie más lo lee.
- Depende de que la IA acepte MCP y llame a las herramientas de contexto. El cerebro no puede leer conversaciones que ocurrieron fuera de él.

### Cada empresa elige su IA
Decisión del usuario: la IA es opción de cada empresa y puede combinar las tres formas.

| Forma | Quién llama a quién | Sirve para |
|---|---|---|
| **MCP** | La IA de la empresa consulta al cerebro | Preguntar y analizar |
| **API externa** | El cerebro llama a un proveedor con la clave de la empresa | Leer texto libre y vigilante |
| **Local** | El cerebro llama a un modelo en la empresa | Lo mismo, sin que los datos salgan |

Con solo MCP, el cerebro no puede llamar a la IA por su cuenta: el texto libre se busca, pero no genera conexiones por IA, y el vigilante usa solo reglas o depende de que la empresa programe su propio agente.

## 10. Página web

Entrar · Subir y ver estado · Por revisar · Buscar con fuentes · Explorar el grafo · Personas, áreas y tokens · Conexiones · Registro de consultas.

El grafo abre con un nodo y sus vecinos, no con todo a la vez. El chat dentro de la web queda fuera de la etapa 1 (P): se conversa desde la IA conectada.

## 11. Equipo necesario

Son **estimaciones de partida**. Se corrigen midiendo con archivos reales.

### Memoria de Docker, sin IA local
Metas para un negocio chico, de hasta unos 5,000 documentos (P):

| Momento | Cerebro + PostgreSQL |
|---|---|
| En reposo | Menos de 500 MB |
| Consultando | Cerca de 1 a 1.5 GB |
| Procesando archivos con OCR | Hasta 2.5 GB, con tope configurado |

Para lograrlo, el modelo de embeddings se carga al usarse y se descarga tras un rato sin uso, y los archivos se leen de uno en uno. Con esto bastaría una computadora de 4 GB dedicada al cerebro.

### Computadora completa

| Nivel | Para qué | Equipo |
|---|---|---|
| **Chico** | Hasta unos 5,000 documentos, sin modelo de lenguaje local | 2 a 4 núcleos, 4 GB de RAM, SSD de 50 GB |
| **Básico** | Hasta unos 50,000 documentos, sin modelo de lenguaje local | 4 núcleos, 8 GB de RAM, SSD de 100 GB; sin tarjeta gráfica |
| **Todo local** | Agrega un modelo de 9 a 12 mil millones de parámetros (unos 8 GB) | 8 núcleos, 32 GB de RAM, gráfica de 12 a 16 GB, SSD de 500 GB |
| **Local avanzado** | Modelo de 26 a 35 mil millones (19 a 22 GB), para el vigilante | 12 núcleos, 64 GB de RAM, gráfica de 24 a 32 GB, SSD de 1 TB |

- El nivel básico se calcula para unos 50,000 documentos de 10 fragmentos. Son 500,000 vectores de 1,024 dimensiones: cerca de 1 GB en media precisión, más el índice.
- Lo que más pesa es el modelo de lenguaje, no el cerebro. El OCR es lo más pesado del nivel básico; va en cola y con límite de núcleos.
- El disco depende sobre todo de los archivos originales.

## 12. Cómo sabremos que funciona

Metas iniciales (P), con unas 30 preguntas reales de la empresa piloto:

- Al menos 85 % correctas, y todas con fuente o con «no lo encontré».
- Al menos 80 % menos tokens que dar los documentos completos, sin perder aciertos.
- **Cero filtraciones** en pruebas automáticas que intentan leer un área ajena por cada herramienta, la API, la web y directamente en la base.
- **Cero borrados o cambios** en pruebas automáticas que intentan escribir por cada herramienta MCP, con el usuario de lectura y en la base conectada.
- Memoria de Docker dentro de las metas de la sección 11, medida en los niveles chico y básico.
- Un respaldo restaurado con éxito en una instalación limpia.

El piloto usa ventas y compras. Nóminas se prueba con datos inventados hasta la etapa 3.

## 13. Pendiente

- **Empresa piloto** (la busca el usuario). Define el motor SQL, los archivos y las preguntas. Mientras tanto se avanza con una empresa inventada.
- **Nombre del producto.** «Cerebro» es provisional.
- **Queda a criterio de quien construya:** la tecnología de la web, el modelo de embeddings, el tamaño de fragmento y la organización interna del código.
