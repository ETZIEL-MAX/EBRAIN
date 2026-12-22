-- Grafo: guardar lo que se sacó de cada documento y leerlo desde lo que se puede ver.

ALTER TABLE nodo_identificadores ALTER valor SET STATISTICS 0;

-- Empieza por el documento y no por el nodo: así toda lectura parte de los documentos que se
-- pueden ver y cuesta lo mismo si el nodo es ajeno que si no existe. Un índice por nodo haría
-- lo contrario.
ALTER TABLE menciones
    DROP CONSTRAINT menciones_pkey,
    ADD PRIMARY KEY (documento_id, nodo_id, fragmento_id, nombre_visto);

-- Con la conexión incluida no hace falta leer la tabla.
DROP INDEX pruebas_fragmento_id_idx;
CREATE INDEX ON pruebas (fragmento_id, conexion_id);

-- Casi ningún documento tiene versiones anteriores. Con esto se sabe rápido cuáles sí.
CREATE INDEX ON versiones (documento_id) WHERE NOT vigente;

-- Guardar

-- Recibe [{fragmento, nodos: [{clase, valor, nombre}], conexiones: [{origen, destino, tipo}]}],
-- donde origen y destino son lugares en esos `nodos`, desde 0: los dos nodos de una conexión
-- siempre se mencionan en el fragmento que la prueba, y por ahí la encuentra quien lee. Crea los
-- nodos y conexiones que falten y usa los demás. No recibe ni devuelve identificadores de nodos,
-- y si algo no cuadra falla, con toda la subida.
--
-- Guarda una subida a la vez. Sin ese turno, PostgreSQL hace esperar a la que trae un nodo que
-- otra está creando, y esa espera diría qué está subiendo otra área en ese momento. Con él,
-- solo dice que alguien está subiendo algo. Es lo primero que se pide y quien lo tiene solo
-- bloquea su propio documento; las demás acciones nunca lo piden, así que no pueden cruzarse.
-- Quien espera más de 10 segundos recibe `lock_not_available` y no se guarda nada de su subida.
--
-- Devuelve los segundos que lleva con el turno. Crear nodos tarda más que usarlos, así que quien
-- llama debe completar el tiempo antes de confirmar la transacción: al confirmarla se ve la nota
-- y se suelta el turno.
CREATE FUNCTION guardar_extraccion(documento uuid, extracciones jsonb) RETURNS double precision
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        fragmentos uuid[];
        origenes uuid[];
        destinos uuid[];
        tipos text[];
        limite_anterior text := current_setting('lock_timeout');
        inicio timestamptz;
    BEGIN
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
        IF EXISTS (
            SELECT FROM jsonb_array_elements(extracciones) e
            WHERE NOT EXISTS (
                SELECT FROM fragmentos f
                WHERE f.id = (e ->> 'fragmento')::uuid AND f.documento_id = documento
            )
        ) THEN
            RAISE insufficient_privilege USING MESSAGE = 'el fragmento no es de ese documento';
        END IF;

        -- El identificador va antes que su nodo para no crear nodos de más si otra subida gana.
        -- La referencia se comprueba al final de la orden.
        -- Se agregan en orden, por si algún día otra función lo hace sin pedir ese turno.
        WITH nuevos AS (
            INSERT INTO nodo_identificadores (nodo_id, clase, valor)
                SELECT gen_random_uuid(), p.clase, p.valor
                FROM (
                    SELECT DISTINCT n ->> 'clase' AS clase, n ->> 'valor' AS valor
                    FROM jsonb_array_elements(extracciones) e
                    CROSS JOIN LATERAL jsonb_array_elements(e -> 'nodos') n
                ) p
                ORDER BY p.clase, p.valor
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

        INSERT INTO menciones (nodo_id, fragmento_id, documento_id, nombre_visto)
            SELECT i.nodo_id, (e ->> 'fragmento')::uuid, documento, n ->> 'nombre'
            FROM jsonb_array_elements(extracciones) e
            CROSS JOIN LATERAL jsonb_array_elements(e -> 'nodos') n
            JOIN nodo_identificadores i ON i.clase = n ->> 'clase' AND i.valor = n ->> 'valor'
            ON CONFLICT DO NOTHING;

        SELECT array_agg((e ->> 'fragmento')::uuid), array_agg(o.nodo_id), array_agg(d.nodo_id),
               array_agg(c ->> 'tipo')
        INTO fragmentos, origenes, destinos, tipos
        FROM jsonb_array_elements(extracciones) e
        CROSS JOIN LATERAL jsonb_array_elements(e -> 'conexiones') c
        -- Un lugar que no está en la lista queda en NULL, que la tabla no admite.
        CROSS JOIN LATERAL (
            SELECT e -> 'nodos' -> (c ->> 'origen')::integer AS origen,
                   e -> 'nodos' -> (c ->> 'destino')::integer AS destino
        ) n
        LEFT JOIN nodo_identificadores o
            ON o.clase = n.origen ->> 'clase' AND o.valor = n.origen ->> 'valor'
        LEFT JOIN nodo_identificadores d
            ON d.clase = n.destino ->> 'clase' AND d.valor = n.destino ->> 'valor';

        INSERT INTO conexiones (id, origen, destino, tipo)
            SELECT gen_random_uuid(), p.origen, p.destino, p.tipo
            FROM (
                SELECT DISTINCT * FROM unnest(origenes, destinos, tipos) c (origen, destino, tipo)
            ) p
            ORDER BY p.origen, p.destino, p.tipo
            ON CONFLICT DO NOTHING;
        INSERT INTO pruebas (conexion_id, fragmento_id, documento_id, metodo)
            SELECT c.id, p.fragmento, documento, 'regla'
            FROM unnest(fragmentos, origenes, destinos, tipos) p (fragmento, origen, destino, tipo)
            JOIN conexiones c USING (origen, destino, tipo)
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
