-- La cola para leer archivos. Es la propia tabla de versiones: lo que está «pendiente».
--
-- La vacía el obrero, que entra con su propio usuario. No tiene permisos sobre ninguna tabla: solo
-- puede tomar el siguiente, guardar lo leído y decir cómo terminó. No ve títulos, áreas ni textos.

ALTER TABLE versiones
    DROP CONSTRAINT versiones_lectura_check,
    ADD CONSTRAINT versiones_lectura_check
        CHECK (lectura IN ('pendiente', 'leyendo', 'lista', 'sin_lector', 'error')),
    -- El motivo, de una lista fija: lo que dice una biblioteca puede traer contenido.
    ADD CONSTRAINT versiones_error_check
        CHECK (error IN ('danado', 'con_clave', 'escaneado', 'demasiado_grande', 'sin_lector',
                         'tardo', 'se_cayo')),
    -- La que traía el archivo, sin punto. Ayuda a reconocer los formatos que son texto.
    ADD COLUMN extension text CHECK (extension ~ '^[a-z0-9]{1,10}$'),
    ADD COLUMN en_cola timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN intentos integer NOT NULL DEFAULT 0,
    -- La versión del lector que contestó.
    ADD COLUMN lector integer,
    -- Hay algo en el archivo que no se pudo leer.
    ADD COLUMN incompleto boolean NOT NULL DEFAULT false;
CREATE INDEX ON versiones (en_cola) WHERE lectura = 'pendiente';
CREATE INDEX ON versiones (documento_id) WHERE lectura = 'leyendo';

-- Cuándo se leyó por última vez algo de cada quien, para que nadie acapare la cola.
CREATE TABLE turnos_de_lectura (
    sujeto_id uuid PRIMARY KEY REFERENCES sujetos,
    ultimo    timestamptz NOT NULL
);
ALTER TABLE turnos_de_lectura ENABLE ROW LEVEL SECURITY;

-- Primero, de quien lleva más tiempo sin que se le lea nada; de esa persona, lo más antiguo.
CREATE FUNCTION tomar_lectura()
    RETURNS TABLE (version uuid, documento uuid, ruta text, extension text, intentos integer)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        tomada uuid;
        de_quien uuid;
    BEGIN
        SELECT v.id, d.subido_por INTO tomada, de_quien
        FROM versiones v
        JOIN documentos d ON d.id = v.documento_id
        LEFT JOIN turnos_de_lectura t ON t.sujeto_id = d.subido_por
        WHERE v.lectura = 'pendiente' AND v.vigente AND d.estado <> 'papelera'
        ORDER BY t.ultimo NULLS FIRST, v.en_cola, v.id
        LIMIT 1
        FOR UPDATE OF v SKIP LOCKED;
        IF tomada IS NULL THEN
            RETURN;
        END IF;
        INSERT INTO turnos_de_lectura VALUES (de_quien, clock_timestamp())
            ON CONFLICT (sujeto_id) DO UPDATE SET ultimo = excluded.ultimo;
        RETURN QUERY
            UPDATE versiones v SET lectura = 'leyendo', intentos = v.intentos + 1
            WHERE v.id = tomada
            RETURNING v.id, v.documento_id, v.ruta_relativa, v.extension, v.intentos;
    END
    $$;

-- Agrega lo leído. Falso si ya no la tiene tomada: no se guarda nada. No toca las áreas ni el
-- estado del documento, así que el texto queda con los permisos que tenga en ese momento.
CREATE FUNCTION guardar_fragmentos(
    tomada uuid, ids uuid[], ordenes integer[], ubicaciones text[], textos text[]
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        doc uuid;
    BEGIN
        SELECT documento_id INTO doc FROM versiones
        WHERE id = tomada AND lectura = 'leyendo'
        FOR UPDATE;
        IF doc IS NULL THEN
            RETURN false;
        END IF;
        INSERT INTO fragmentos (id, version_id, documento_id, orden, ubicacion, texto)
            SELECT f.id, tomada, doc, f.orden, f.ubicacion::jsonb, f.texto
            FROM unnest(ids, ordenes, ubicaciones, textos) f (id, orden, ubicacion, texto);
        RETURN true;
    END
    $$;

-- Va al final, en la misma transacción que lo leído.
CREATE FUNCTION terminar_lectura(
    tomada uuid, tipo text, resultado text, motivo text, falto_algo boolean, version_lector integer
) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    BEGIN
        IF resultado NOT IN ('lista', 'sin_lector', 'error')
           OR (resultado = 'lista') <> (motivo IS NULL) THEN
            RAISE invalid_parameter_value USING MESSAGE = 'así no termina una lectura';
        END IF;
        UPDATE versiones
        SET lectura = resultado, error = motivo, tipo_mime = coalesce(tipo, tipo_mime),
            incompleto = falto_algo, lector = version_lector
        WHERE id = tomada AND lectura = 'leyendo';
        RETURN FOUND;
    END
    $$;

-- Para intentarlo más tarde, después de lo que ya espera. No cuenta como intento si lo que falló
-- no es el archivo, como la base o el disco.
CREATE FUNCTION aplazar_lectura(tomada uuid, cuenta boolean) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    BEGIN
        UPDATE versiones
        SET lectura = 'pendiente', en_cola = now(),
            intentos = intentos - CASE WHEN cuenta THEN 0 ELSE 1 END
        WHERE id = tomada AND lectura = 'leyendo';
        RETURN FOUND;
    END
    $$;

-- Al arrancar, con el turno del obrero ya tomado: lo que quedó a medias es de uno que se apagó.
-- A la segunda, puede que haya sido ese archivo lo que lo apagó.
CREATE FUNCTION devolver_lecturas(version_lector integer) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    UPDATE versiones
    SET lectura = CASE WHEN intentos < 2 THEN 'pendiente' ELSE 'error' END,
        error = CASE WHEN intentos < 2 THEN NULL ELSE 'se_cayo' END
    WHERE lectura = 'leyendo';
    UPDATE versiones SET lectura = 'pendiente', error = NULL, intentos = 0, en_cola = now()
    WHERE lectura = 'sin_lector' AND lector < version_lector;
    $$;

-- La de 0006, que ahora también usa el obrero con lo que tiene tomado. Solo cambia esa revisión.
CREATE OR REPLACE FUNCTION guardar_extraccion(documento uuid, extracciones jsonb) RETURNS double precision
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
        -- Dentro de esta función `current_user` es su dueño; quien entró es `session_user`.
        IF session_user = 'cerebro_obrero' THEN
            PERFORM FROM versiones
            WHERE documento_id = documento AND lectura = 'leyendo'
            FOR UPDATE;
        ELSE
            PERFORM FROM documentos
            WHERE id = documento AND estado = 'por_revisar' AND subido_por = sujeto_actual()
            FOR SHARE;
        END IF;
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

GRANT EXECUTE ON FUNCTION
    tomar_lectura(), guardar_fragmentos(uuid, uuid[], integer[], text[], text[]),
    terminar_lectura(uuid, text, text, text, boolean, integer), aplazar_lectura(uuid, boolean),
    devolver_lecturas(integer), guardar_extraccion(uuid, jsonb)
    TO cerebro_obrero;
