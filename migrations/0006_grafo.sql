-- Grafo: guardar lo que se sacó de cada documento y leerlo desde lo que se puede ver.

ALTER TABLE nodo_identificadores ALTER valor SET STATISTICS 0;

-- Empieza por el documento y no por el nodo: así toda lectura parte de los documentos que se
-- pueden ver y cuesta lo mismo si el nodo es ajeno que si no existe. Un índice por nodo haría
-- lo contrario.
ALTER TABLE menciones
    DROP CONSTRAINT menciones_pkey,
    ADD PRIMARY KEY (documento_id, nodo_id, fragmento_id, nombre_visto);

-- Igual: se llega a una prueba por su fragmento, y con la conexión incluida no hace falta leer la
-- tabla. Además, las pruebas de una nota quedan juntas y guardarlas toca pocas páginas.
DROP INDEX pruebas_fragmento_id_idx;
ALTER TABLE pruebas
    DROP CONSTRAINT pruebas_pkey,
    ADD PRIMARY KEY (fragmento_id, conexion_id, metodo, documento_id);

-- Al buscar un fragmento con su documento o una conexión con sus tres datos, PostgreSQL podía
-- elegir un índice de una sola parte y recorrer lo demás: todos los fragmentos de un documento
-- largo, o todas las conexiones de un nodo popular, también las ajenas. Así, cualquiera que elija
-- llega directo. Nada busca conexiones por su destino.
DROP INDEX fragmentos_documento_id_idx;
CREATE INDEX ON fragmentos (documento_id, id);
DROP INDEX conexiones_destino_idx;

-- Casi ningún documento tiene versiones anteriores. Con esto se sabe rápido cuáles sí.
CREATE INDEX ON versiones (documento_id) WHERE NOT vigente;

-- Lo mismo que en 0004, pero sin reunir todo lo visible para saber que alguien ve lo que acaba de
-- subir. Se publica con el turno del grafo, y con 100,000 documentos visibles eso ocupaba medio
-- segundo. Una IA externa sigue por el camino largo, que revisa además las áreas del documento.
CREATE OR REPLACE FUNCTION puedo_ver(doc uuid) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT CASE
            WHEN soy_dueno() THEN true
            WHEN EXISTS (
                SELECT FROM documentos d JOIN sujetos s ON s.id = d.subido_por
                WHERE d.id = doc AND d.estado = 'por_revisar'
                  AND d.subido_por = sujeto_actual() AND NOT s.externo
            ) THEN true
            ELSE doc IN (SELECT docs_visibles())
        END
    $$;

-- Guardar

-- Recibe [{fragmento, nodos: [{clase, valor, nombre}], conexiones: [{origen, destino, tipo}]}],
-- donde origen y destino son lugares en esos `nodos`, desde 0: los dos nodos de una conexión
-- siempre se mencionan en el fragmento que la prueba, y por ahí la encuentra quien lee. Crea los
-- nodos y conexiones que falten y usa los demás. No recibe ni devuelve identificadores de nodos,
-- y si algo no cuadra falla, con toda la subida.
--
-- Guarda una subida a la vez. Sin ese turno, PostgreSQL hace esperar a la que trae un nodo que
-- otra está creando, y esa espera diría qué está subiendo otra área en ese momento. Con él,
-- solo dice que alguien está subiendo algo. Antes de pedirlo no se bloquea nada, y quien lo tiene
-- solo bloquea su propio documento; las demás acciones nunca lo piden, así que no pueden cruzarse.
-- Quien espera más de 10 segundos recibe `lock_not_available` y no se guarda nada de su subida.
--
-- Devuelve los segundos que lleva con el turno. Crear nodos tarda más que usarlos, así que quien
-- llama debe completar el tiempo antes de confirmar la transacción: al confirmarla se ve la nota
-- y se suelta el turno.
--
-- Ese tiempo solo alcanza si el trabajo depende de la nota y no de cuánto hay en el grafo. Por
-- eso cada nodo y cada conexión se busca por separado, con su identificador completo: LATERAL con
-- OFFSET 0 no deja que PostgreSQL junte las búsquedas en un recorrido de toda la tabla, sin
-- importar qué estadísticas tenga ni cuándo preparó el plan. Lo que se fija abajo no puede hacer
-- más lento nada de aquí: sin recorridos completos queda el único índice que sirve, que llega
-- directo a la fila; con pocas filas por orden, compilar (JIT) tarda más que hacerlas; y como
-- solo hay una forma de hacer cada orden, basta un plan para todas las notas.
CREATE FUNCTION guardar_extraccion(documento uuid, extracciones jsonb) RETURNS double precision
    LANGUAGE plpgsql SECURITY DEFINER
    SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    SET enable_seqscan = off
    SET jit = off
    SET work_mem = '32MB'
    AS $$
    DECLARE
        -- Los nodos distintos, en orden. Lo demás se refiere a ellos por su lugar, desde 1.
        clases text[];
        valores text[];
        mencionados integer[];
        mencionados_en uuid[];
        nombres text[];
        -- Las conexiones distintas, y qué fragmento prueba cada una.
        origenes integer[];
        destinos integer[];
        tipos text[];
        probadas integer[];
        probadas_en uuid[];
        nodos_id uuid[];
        conexiones_id uuid[];
        limite_anterior text := current_setting('lock_timeout');
        inicio timestamptz;
    BEGIN
        -- Leer lo que llega no necesita el turno.
        WITH partes AS MATERIALIZED (
            SELECT parte, (e ->> 'fragmento')::uuid AS fragmento, e -> 'nodos' AS nodos,
                   e -> 'conexiones' AS conexiones
            FROM jsonb_array_elements(extracciones) WITH ORDINALITY x (e, parte)
        ),
        menciones AS MATERIALIZED (
            SELECT parte, lugar - 1 AS lugar, fragmento, n ->> 'clase' AS clase,
                   n ->> 'valor' AS valor, n ->> 'nombre' AS nombre,
                   dense_rank() OVER (ORDER BY n ->> 'clase', n ->> 'valor')::integer AS nodo
            FROM partes
            CROSS JOIN LATERAL jsonb_array_elements(nodos) WITH ORDINALITY x (n, lugar)
        ),
        distintos AS (
            SELECT DISTINCT ON (nodo) nodo, clase, valor FROM menciones ORDER BY nodo
        ),
        pruebas AS MATERIALIZED (
            -- Un lugar que no está en la lista queda en NULL, que la tabla no admite.
            SELECT p.fragmento, o.nodo AS origen, d.nodo AS destino, p.tipo,
                   dense_rank() OVER (ORDER BY o.nodo, d.nodo, p.tipo)::integer AS conexion
            FROM (
                SELECT parte, fragmento, (c ->> 'origen')::integer AS origen,
                       (c ->> 'destino')::integer AS destino, c ->> 'tipo' AS tipo
                FROM partes CROSS JOIN LATERAL jsonb_array_elements(conexiones) c
            ) p
            LEFT JOIN menciones o ON o.parte = p.parte AND o.lugar = p.origen
            LEFT JOIN menciones d ON d.parte = p.parte AND d.lugar = p.destino
        ),
        distintas AS (
            SELECT DISTINCT ON (conexion) conexion, origen, destino, tipo
            FROM pruebas ORDER BY conexion
        )
        SELECT n.clases, n.valores, m.nodos, m.fragmentos, m.nombres,
               c.origenes, c.destinos, c.tipos, p.conexiones, p.fragmentos
        INTO clases, valores, mencionados, mencionados_en, nombres,
             origenes, destinos, tipos, probadas, probadas_en
        FROM (SELECT array_agg(clase ORDER BY nodo) AS clases,
                     array_agg(valor ORDER BY nodo) AS valores FROM distintos) n,
             (SELECT array_agg(nodo) AS nodos, array_agg(fragmento) AS fragmentos,
                     array_agg(nombre) AS nombres FROM menciones) m,
             (SELECT array_agg(origen ORDER BY conexion) AS origenes,
                     array_agg(destino ORDER BY conexion) AS destinos,
                     array_agg(tipo ORDER BY conexion) AS tipos FROM distintas) c,
             (SELECT array_agg(conexion) AS conexiones,
                     array_agg(fragmento) AS fragmentos FROM pruebas) p;

        -- El límite es solo para este turno.
        PERFORM set_config('lock_timeout', '10s', true);
        PERFORM pg_advisory_xact_lock(x'CE4EB4000003'::bigint);
        inicio := clock_timestamp();
        PERFORM set_config('lock_timeout', limite_anterior, true);
        PERFORM FROM documentos
        WHERE id = documento AND estado = 'por_revisar' AND subido_por = sujeto_actual()
        FOR SHARE;
        IF NOT FOUND THEN
            RAISE insufficient_privilege
                USING MESSAGE = 'solo se agrega a un documento propio por revisar';
        END IF;

        -- El identificador va antes que su nodo para no crear nodos de más si otra subida gana.
        -- La referencia se comprueba al final de la orden.
        -- Se agregan en orden, por si algún día otra función lo hace sin pedir ese turno.
        WITH nuevos AS (
            INSERT INTO nodo_identificadores (nodo_id, clase, valor)
                SELECT gen_random_uuid(), p.clase, p.valor
                FROM unnest(clases, valores) p (clase, valor)
                ON CONFLICT DO NOTHING
                RETURNING nodo_id, clase, valor
        )
        INSERT INTO nodos (id, tipo)
            -- Solo depende del identificador: si lo eligiera quien llega primero, revelaría lo
            -- que escribió otra área. Uno desconocido queda en NULL, que la tabla no admite.
            SELECT nodo_id, CASE
                WHEN clase IN ('rfc', 'correo') THEN 'entidad'
                WHEN clase = 'nombre'
                    THEN substring(valor FROM '^(entidad|producto|empleado|proyecto|dato):.')
            END
            FROM nuevos;
        nodos_id := ARRAY(
            SELECT i.nodo_id
            FROM unnest(clases, valores) WITH ORDINALITY p (clase, valor, lugar)
            CROSS JOIN LATERAL (
                SELECT nodo_id FROM nodo_identificadores
                WHERE clase = p.clase AND valor = p.valor
                OFFSET 0
            ) i
            ORDER BY p.lugar
        );

        -- La referencia comprueba también que el fragmento sea de ese documento.
        INSERT INTO menciones (nodo_id, fragmento_id, documento_id, nombre_visto)
            SELECT nodos_id[p.nodo], p.fragmento, documento, p.nombre
            FROM unnest(mencionados, mencionados_en, nombres) p (nodo, fragmento, nombre)
            ON CONFLICT DO NOTHING;

        -- El identificador desempata el orden de los vecinos: si no fuera todo al azar, ese orden
        -- diría cuáles ya había conectado otra área.
        INSERT INTO conexiones (id, origen, destino, tipo)
            SELECT gen_random_uuid(), nodos_id[p.origen], nodos_id[p.destino], p.tipo
            FROM unnest(origenes, destinos, tipos) p (origen, destino, tipo)
            ON CONFLICT DO NOTHING;
        conexiones_id := ARRAY(
            SELECT c.id
            FROM unnest(origenes, destinos, tipos) WITH ORDINALITY p (origen, destino, tipo, lugar)
            CROSS JOIN LATERAL (
                SELECT id FROM conexiones
                WHERE origen = nodos_id[p.origen] AND destino = nodos_id[p.destino]
                  AND tipo = p.tipo
                OFFSET 0
            ) c
            ORDER BY p.lugar
        );
        INSERT INTO pruebas (conexion_id, fragmento_id, documento_id, metodo)
            SELECT conexiones_id[p.conexion], p.fragmento, documento, 'regla'
            FROM unnest(probadas, probadas_en) p (conexion, fragmento)
            ON CONFLICT DO NOTHING;
        RETURN extract(epoch FROM clock_timestamp() - inicio);
    END
    $$;

GRANT EXECUTE ON FUNCTION guardar_extraccion(uuid, jsonb) TO cerebro_app;

-- Leer
--
-- Aquí no se aplica RLS: el permiso es la lista de documentos que se arma antes de buscar. Quien
-- llama une el resultado a `menciones` o a `pruebas`, donde RLS vuelve a comprobar.
--
-- El tiempo no debe decir si un nodo está en algo ajeno. Todo parte de los documentos que se
-- pueden ver y avanza por índices, de uno en uno: de cada documento a sus menciones de ese nodo,
-- de ahí a su fragmento, y del fragmento a sus conexiones. Así, un nodo ajeno hace el mismo
-- trabajo que uno inexistente, y lo ajeno no agrega trabajo a uno conocido. Por eso las
-- funciones no dejan que PostgreSQL elija otro orden ni recorra tablas completas.
--
-- Sin JIT: al prohibir recorridos completos, el costo estimado sube tanto que PostgreSQL
-- compilaría cada consulta, y eso tarda más que leer.

-- Interna: no se concede a nadie. Puede incluir lo propio por revisar, que después se quita.
CREATE FUNCTION publicados_visibles() RETURNS uuid[]
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT CASE WHEN soy_dueno()
            THEN ARRAY(SELECT id FROM documentos WHERE estado = 'listo')
            ELSE ARRAY(SELECT docs_visibles())
        END
    $$;

-- Interna. Las menciones de esos nodos en lo publicado y vigente, también para el dueño. La de
-- lugar 1 es la más reciente; las de un mismo documento van juntas y siempre en el mismo orden.
CREATE FUNCTION menciones_visibles(buscados uuid[])
    RETURNS TABLE (nodo uuid, documento uuid, fragmento uuid, nombre text, lugar bigint)
    LANGUAGE plpgsql STABLE SECURITY DEFINER
    SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    SET join_collapse_limit = 1
    SET enable_seqscan = off
    SET enable_hashjoin = off
    SET enable_mergejoin = off
    SET max_parallel_workers_per_gather = 0
    SET jit = off
    SET work_mem = '32MB'
    AS $$
    DECLARE
        visibles uuid[] := publicados_visibles();
    BEGIN
        RETURN QUERY
            SELECT m.nodo_id, m.documento_id, m.fragmento_id, m.nombre_visto,
                   row_number() OVER (
                       ORDER BY d.creado DESC, d.id, m.fragmento_id, m.nombre_visto COLLATE "C"
                   )
            FROM unnest(visibles) visible (id)
            -- OFFSET 0 obliga a buscar documento por documento. Sin él, con pocas menciones,
            -- PostgreSQL las busca por nodo en todo el índice y encuentra las ajenas, o repite
            -- todo por cada documento de la empresa.
            CROSS JOIN LATERAL (
                SELECT * FROM menciones
                WHERE documento_id = visible.id AND nodo_id = ANY (buscados)
                OFFSET 0
            ) m
            CROSS JOIN LATERAL (
                SELECT * FROM documentos
                WHERE documentos.id = m.documento_id AND estado = 'listo'
                OFFSET 0
            ) d
            -- Solo se busca el fragmento, que cuesta más, si puede ser de una versión anterior.
            WHERE NOT EXISTS (
                      SELECT FROM versiones v WHERE v.documento_id = d.id AND NOT v.vigente
                  )
               OR EXISTS (
                      SELECT FROM fragmentos f JOIN versiones v ON v.id = f.version_id
                      WHERE f.id = m.fragmento_id AND v.vigente
                  );
    END
    $$;

-- El tipo de cada nodo visible y la mención de la que sale su nombre.
CREATE FUNCTION nombres_de_nodos(buscados uuid[])
    RETURNS TABLE (nodo uuid, tipo text, documento uuid, fragmento uuid, nombre text)
    LANGUAGE plpgsql STABLE SECURITY DEFINER ROWS 20
    SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    SET enable_seqscan = off
    SET enable_hashjoin = off
    SET enable_mergejoin = off
    SET jit = off
    AS $$
    BEGIN
        IF cardinality(buscados) = 0 THEN
            RETURN;
        END IF;
        RETURN QUERY
            WITH recientes AS MATERIALIZED (
                SELECT DISTINCT ON (m.nodo) m.*
                FROM menciones_visibles(buscados) m
                ORDER BY m.nodo, m.lugar
            )
            SELECT r.nodo, n.tipo, r.documento, r.fragmento, r.nombre
            FROM recientes r JOIN nodos n ON n.id = r.nodo;
    END
    $$;

-- Las menciones que forman la ficha de un nodo: una por cada forma de escribir su nombre, hasta
-- seis, y una por cada uno de sus últimos cinco fragmentos. Vacía si no se puede ver.
CREATE FUNCTION ficha_de_nodo(buscado uuid)
    RETURNS TABLE (
        tipo text, es_nombre boolean, lugar bigint, documento uuid, fragmento uuid, nombre text
    )
    LANGUAGE plpgsql STABLE SECURITY DEFINER ROWS 11
    SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    SET enable_seqscan = off
    SET enable_hashjoin = off
    SET enable_mergejoin = off
    SET jit = off
    AS $$
    BEGIN
        RETURN QUERY
            WITH todas AS MATERIALIZED (
                SELECT * FROM menciones_visibles(ARRAY[buscado])
            ),
            elegidas AS MATERIALIZED (
                (SELECT true AS es_nombre, por_nombre.*
                 FROM (SELECT DISTINCT ON (t.nombre) t.* FROM todas t
                       ORDER BY t.nombre, t.lugar) por_nombre
                 ORDER BY por_nombre.lugar LIMIT 6)
                UNION ALL
                (SELECT false, por_fragmento.*
                 FROM (SELECT DISTINCT ON (t.fragmento) t.* FROM todas t
                       ORDER BY t.fragmento, t.lugar) por_fragmento
                 ORDER BY por_fragmento.lugar LIMIT 5)
            )
            SELECT n.tipo, e.es_nombre, e.lugar, e.documento, e.fragmento, e.nombre
            FROM elegidas e JOIN nodos n ON n.id = e.nodo;
    END
    $$;

-- Las primeras n conexiones de un nodo que tienen alguna prueba visible, con las tres pruebas
-- más recientes de cada una. `relacion` en NULL las pide todas.
CREATE FUNCTION vecinos_de_nodo(buscado uuid, relacion text, n integer)
    RETURNS TABLE (
        vecino uuid, conexion uuid, tipo text, sale boolean, pruebas uuid[], lugar bigint
    )
    LANGUAGE plpgsql STABLE SECURITY DEFINER ROWS 20
    SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    SET join_collapse_limit = 1
    SET enable_seqscan = off
    SET enable_hashjoin = off
    SET enable_mergejoin = off
    SET max_parallel_workers_per_gather = 0
    SET jit = off
    SET work_mem = '32MB'
    AS $$
    BEGIN
        RETURN QUERY
            WITH probadas AS MATERIALIZED (
                SELECT DISTINCT p.conexion_id, m.fragmento, m.lugar
                FROM (SELECT v.fragmento, min(v.lugar) AS lugar
                      FROM menciones_visibles(ARRAY[buscado]) v GROUP BY v.fragmento) m
                CROSS JOIN LATERAL (
                    SELECT conexion_id FROM pruebas WHERE fragmento_id = m.fragmento OFFSET 0
                ) p
            ),
            -- Todas las de esos fragmentos. Pedir aquí solo las del nodo permitiría empezar por
            -- sus conexiones, también las ajenas.
            cercanas AS MATERIALIZED (
                SELECT c.*, p.pruebas, p.cuantas, p.reciente
                FROM (SELECT conexion_id, count(*) AS cuantas, min(probadas.lugar) AS reciente,
                             (array_agg(fragmento ORDER BY probadas.lugar))[1:3] AS pruebas
                      FROM probadas GROUP BY conexion_id) p
                CROSS JOIN LATERAL (
                    SELECT * FROM conexiones WHERE conexiones.id = p.conexion_id OFFSET 0
                ) c
            )
            SELECT CASE WHEN c.origen = buscado THEN c.destino ELSE c.origen END,
                   c.id, c.tipo, c.origen = buscado, c.pruebas,
                   row_number() OVER (ORDER BY c.cuantas DESC, c.reciente, c.id)
            FROM cercanas c
            WHERE buscado IN (c.origen, c.destino) AND (relacion IS NULL OR c.tipo = relacion)
            ORDER BY 6
            LIMIT n;
    END
    $$;

-- Los n nodos que están en más de esos fragmentos; a igual número, los del primero de la lista.
-- El nombre sale del más reciente de ellos: buscar uno más nuevo en todo lo visible costaría más
-- que la propia búsqueda. Solo cuentan los fragmentos publicados que se pueden ver.
CREATE FUNCTION nodos_de_fragmentos(fragmentos uuid[], n integer)
    RETURNS TABLE (
        nodo uuid, tipo text, documento uuid, fragmento uuid, nombre text, lugar bigint
    )
    LANGUAGE plpgsql STABLE SECURITY DEFINER ROWS 5
    SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    SET enable_seqscan = off
    SET jit = off
    AS $$
    DECLARE
        visibles uuid[] := publicados_visibles();
    BEGIN
        RETURN QUERY
            WITH vistas AS MATERIALIZED (
                SELECT m.nodo_id, m.documento_id, m.fragmento_id, m.nombre_visto, u.lugar, d.creado
                FROM unnest(fragmentos) WITH ORDINALITY u (id, lugar)
                JOIN fragmentos f ON f.id = u.id
                JOIN versiones v ON v.id = f.version_id AND v.vigente
                JOIN documentos d ON d.id = f.documento_id AND d.estado = 'listo'
                JOIN menciones m ON m.fragmento_id = f.id
                WHERE d.id = ANY (visibles)
            ),
            elegidos AS MATERIALIZED (
                SELECT v.nodo_id, row_number() OVER (
                    ORDER BY count(DISTINCT v.fragmento_id) DESC, min(v.lugar), v.nodo_id
                ) AS lugar
                FROM vistas v GROUP BY v.nodo_id ORDER BY 2 LIMIT n
            )
            SELECT e.nodo_id, nodos.tipo, r.documento_id, r.fragmento_id, r.nombre_visto, e.lugar
            FROM elegidos e
            JOIN nodos ON nodos.id = e.nodo_id
            CROSS JOIN LATERAL (
                SELECT * FROM vistas v WHERE v.nodo_id = e.nodo_id
                ORDER BY v.creado DESC, v.documento_id, v.fragmento_id, v.nombre_visto COLLATE "C"
                LIMIT 1
            ) r;
    END
    $$;

GRANT EXECUTE ON FUNCTION
    nombres_de_nodos(uuid[]), ficha_de_nodo(uuid), vecinos_de_nodo(uuid, text, integer),
    nodos_de_fragmentos(uuid[], integer)
    TO cerebro_lector;
