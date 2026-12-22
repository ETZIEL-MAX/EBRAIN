# Cerebro de empresa: diseño

Fecha: 22 de diciembre de 2026. Estado: **por aprobar**.
Lo marcado con (P) es propuesta de Claude, no algo que haya pedido el usuario.

## 1. Qué es y para qué

Un solo cerebro por empresa que reúne archivos, imágenes, notas y bases de datos, los conecta en un grafo y los pone al alcance de cualquier IA. De él salen subcerebros por área (ventas, compras, nóminas).

La meta es que una IA proactiva encuentre **problemas que la empresa no sabía que tenía**. El grafo es el medio: conecta los datos y evita gastar tokens leyendo archivos completos.

### Objetivos
- Se instala en la empresa (self-hosted) y puede funcionar sin que ningún dato salga de ahí.
- Gasta pocos recursos y pocos tokens.
- Cada persona y cada IA ve solo lo que le toca.
- Los archivos entran a mano o de forma automática.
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
| **1. Base** | Archivos, imágenes, una base SQL, grafo, permisos, web, API, MCP y skills |
| **2. Vigilante** | Revisión programada y 3 a 5 tipos de hallazgos que valgan dinero |
| **3. Expansión** | NoSQL, más conectores, nóminas reales, OAuth y más áreas |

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

- **Un programa y una base**, con Docker Compose. El modelo de lenguaje local es un tercer servicio opcional.
- **La cola de trabajo vive en PostgreSQL**; no se necesita Redis.
- **El grafo vive en tablas de PostgreSQL** (nodos, conexiones y pruebas). No se usa una base de grafos aparte (P).
- **Los embeddings se calculan localmente** dentro del programa (P).
- **El lector de archivos corre en un proceso separado**, con límite de memoria y tiempo y sin acceso a la red ni a la base. Un PDF dañado o malicioso no debe tumbar el cerebro (P).

### Piezas candidatas
Se confirman con una prueba corta al empezar.

| Función | Pieza |
|---|---|
| MCP | SDK oficial de Rust (`modelcontextprotocol/rust-sdk`) |
| Leer PDF, Office e imágenes | `xberg` (MIT, incluye OCR) |
| Tablas de Excel | `calamine` (MIT) |
| PostgreSQL | `sqlx` y `pgvector` |

## 5. Cómo entra la información

1. **Llega** por la web (arrastrar), por una carpeta vigilada o por la API.
2. **Se le asigna área.** Cada carpeta vigilada tiene un área fija. En la web la elige la persona, con sugerencia del sistema. Sin área queda en «Por revisar», visible solo para quien lo subió y el dueño.
3. **Se guarda el original** y se calcula su huella. Si es idéntico a otro, no se procesa de nuevo. Si cambió, se crea una versión nueva y la anterior deja de usarse en respuestas.
4. **Se lee** según su tipo.
5. **Se conecta** al grafo.

| Tipo | Tratamiento |
|---|---|
| PDF, Word, TXT, notas | Texto en fragmentos, con página o sección |
| Imágenes y escaneados | OCR; descripción de la foto solo si hay un modelo con visión |
| Excel y CSV | Tablas consultables, con hoja y fila |
| Factura XML (CFDI) (P) | Lectura por reglas: RFC, conceptos, importes |
| Base SQL | Conexión en vivo; ver sección 6 |

Si un archivo falla, aparece en la web con el motivo y un botón para reintentar. El OCR con baja confianza se marca como dudoso.

**Borrar** un archivo quita también sus fragmentos, vectores y las conexiones que solo dependían de él.

## 6. Bases de datos de la empresa

- Se conectan con un usuario **de solo lectura**. Los datos se quedan donde están.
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

Se aplican dos veces: en el programa y con seguridad por fila (RLS) en PostgreSQL. El programa consulta con un usuario de base que no puede saltarse RLS. En la base externa los aplica el servidor al armar cada consulta.

### IA local y externa
Cada área puede marcarse **«solo IA local»**. Sus datos no se entregan a tokens externos ni a modelos externos al procesar archivos. El administrador declara si un token es local; el sistema no puede comprobarlo por sí mismo.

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

Todas son de solo lectura. La API ofrece lo mismo, además de subir archivos con un token que tenga ese permiso; lo que sube una IA queda en «Por revisar».

**Ahorro de tokens:** la IA avanza de fichas a conexiones y luego a fragmentos. Límites iniciales (P): 1,500 tokens por búsqueda y 800 por fragmento.

**Skills:** `cerebro-consultar`, `cerebro-subir` y `cerebro-buscar-problemas`. Enseñan el orden de uso y a citar fuentes; nunca otorgan permisos.

**Límite de la etapa 1:** acceso por token, para clientes que permiten configurarlo, como Claude Code. ChatGPT y Claude web se conectan desde internet y normalmente necesitan OAuth y una dirección HTTPS pública; eso queda para la etapa 3.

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
- Memoria de Docker dentro de las metas de la sección 11, medida en los niveles chico y básico.
- Un respaldo restaurado con éxito en una instalación limpia.

El piloto usa ventas y compras. Nóminas se prueba con datos inventados hasta la etapa 3.

## 13. Pendiente

- **Empresa piloto** (la busca el usuario). Define el motor SQL, los archivos y las preguntas. Mientras tanto se avanza con una empresa inventada.
- **Nombre del producto.** «Cerebro» es provisional.
- **Queda a criterio de quien construya:** la tecnología de la web, el modelo de embeddings, el tamaño de fragmento y la organización interna del código.
