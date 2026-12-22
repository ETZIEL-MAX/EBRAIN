-- Búsqueda por palabras.

-- Lee el texto sin cambiarlo, así que sirve para marcar «antigüedad» si se buscó «antiguedad».
CREATE TEXT SEARCH CONFIGURATION espanol_sin_acentos (COPY = pg_catalog.spanish);
ALTER TEXT SEARCH CONFIGURATION espanol_sin_acentos
    ALTER MAPPING FOR word, hword, hword_part WITH unaccent, spanish_stem;

-- Lo que hay que buscar. Recibe un término por renglón, como lo escribe el programa: empieza
-- con «+» si se busca o con «-» si se excluye, varias palabras juntas son una frase y un
-- renglón vacío separa alternativas. Cada término vale con acentos o sin ellos, también para
-- excluir. Lo repetido cuenta una vez, aunque cambie el plural o el orden.
--
-- Con más de 16 palabras distintas falla con el código CB001. No cuentan las vacías, como
-- «de», y se comparan por su raíz.
--
-- `con` y `sin` son lo mismo leído solo de una forma: con ellas se calcula la relevancia.
-- `marcas` son los términos sueltos, para señalarlos en el texto: con alternativas de varias
-- palabras, el trabajo de `ts_headline` se duplica con cada una hasta agotar la memoria.
CREATE FUNCTION interpretar_consulta(
    consulta text, OUT cualquiera tsquery, OUT con tsquery, OUT sin tsquery, OUT marcas tsquery
)
    LANGUAGE plpgsql STABLE SET search_path = public, pg_temp
    -- PostgreSQL avisa cada vez que una consulta queda vacía. Aquí es normal.
    SET client_min_messages = warning
    AS $$
    DECLARE
        termino text;
        signo text;
        t_con tsquery;
        t_sin tsquery;
        ambas tsquery;
        -- La alternativa que se está leyendo.
        a_cualquiera tsquery := '';
        a_con tsquery := '';
        a_sin tsquery := '';
        excluidas tsquery := '';
        -- Lo que ya se leyó: en la alternativa, en las anteriores y en toda la consulta.
        claves text[] := '{}';
        vistas text[] := '{}';
        marcadas text[] := '{}';
        palabras text[] := '{}';
    BEGIN
        cualquiera := '';
        con := '';
        sin := '';
        marcas := '';
        FOREACH termino IN ARRAY string_to_array(consulta || E'\n', E'\n') LOOP
            IF termino = '' THEN
                claves := ARRAY(SELECT c FROM unnest(claves) c ORDER BY c);
                -- Con solo exclusiones habría que recorrerlo todo: no cuenta.
                IF numnode(a_cualquiera) > 0 AND claves::text <> ALL (vistas) THEN
                    vistas := vistas || claves::text;
                    cualquiera := cualquiera || (a_cualquiera && excluidas);
                    con := con || a_con;
                    sin := sin || a_sin;
                END IF;
                a_cualquiera := '';
                a_con := '';
                a_sin := '';
                excluidas := '';
                claves := '{}';
                CONTINUE;
            END IF;
            signo := left(termino, 1);
            termino := substr(termino, 2);
            t_con := phraseto_tsquery('spanish', termino);
            -- Una palabra vacía lo es como se escribió: «más» lo es y «té» no.
            CONTINUE WHEN numnode(t_con) = 0;
            t_sin := phraseto_tsquery('spanish', sin_acentos(termino));
            ambas := CASE WHEN t_con = t_sin THEN t_con ELSE t_con || t_sin END;
            CONTINUE WHEN signo || ambas::text = ANY (claves);
            claves := claves || (signo || ambas::text);
            -- Las partes de «norte-sur» cuentan; la palabra completa, además, no.
            palabras := ARRAY(
                SELECT unnest(palabras)
                UNION
                SELECT unnest(tsvector_to_array(
                    to_tsvector('spanish', replace(termino, '-', ' '))
                ))
            );
            IF cardinality(palabras) > 16 THEN
                RAISE 'demasiadas palabras' USING ERRCODE = 'CB001';
            END IF;
            IF signo = '-' THEN
                excluidas := excluidas && !!ambas;
            ELSE
                IF ambas::text <> ALL (marcadas) THEN
                    marcadas := marcadas || ambas::text;
                    marcas := marcas || ambas;
                END IF;
                a_cualquiera := a_cualquiera && ambas;
                a_con := a_con && t_con;
                a_sin := a_sin && t_sin;
            END IF;
        END LOOP;
    END
    $$;

-- Los fragmentos que mejor responden, como mucho tres por documento, y su relevancia.
--
-- RLS no deja usar el índice de `tsv`, porque `@@` podría revelar lo que compara. Aquí no se
-- aplica RLS: el permiso es la lista de versiones que se arma antes de buscar. Solo entra lo
-- publicado y vigente, también para el dueño. Quien llama une el resultado a `fragmentos`,
-- donde RLS vuelve a comprobar.
--
-- El tiempo no debe decir si una palabra está en algo ajeno. PostgreSQL cruza siempre el
-- índice de `tsv` con el de versiones y solo lee las filas que están en los dos:
--   - El plan es el genérico, igual para cualquier consulta, y leer una fila cuenta como
--     carísimo (`cpu_tuple_cost`) para que el cruce convenga siempre.
--   - Si un índice no encuentra nada, PostgreSQL se salta el otro. Por eso se busca también
--     `testigo`, un fragmento que quien pregunta sí ve: así ninguno queda vacío. Si coincide
--     de verdad se revisa después, en otro paso, para que no cambie lo que se busca.
-- Quedan diferencias pequeñas: la lista de cada palabra en el índice, más larga si es muy común
-- en toda la empresa, y con menos de unos 200 fragmentos no hay cruce y se leen también las
-- filas ajenas. El programa responde en pasos de tiempo fijos para taparlas.
CREATE FUNCTION buscar_candidatos(consulta text, n integer)
    RETURNS TABLE (id uuid, rango real)
    LANGUAGE plpgsql STABLE SECURITY DEFINER ROWS 10
    SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    SET cpu_tuple_cost = 1000
    SET enable_seqscan = off
    SET max_parallel_workers_per_gather = 0
    SET jit = off
    SET work_mem = '32MB'
    AS $$
    DECLARE
        q record := interpretar_consulta(consulta);
        dueno boolean := soy_dueno();
        visibles uuid[] := ARRAY(
            SELECT v.id FROM versiones v
            WHERE v.vigente AND (dueno OR v.documento_id IN (SELECT docs_visibles()))
        );
        testigo uuid := (
            SELECT f.id FROM fragmentos f WHERE f.version_id = ANY (visibles) LIMIT 1
        );
    BEGIN
        IF numnode(q.cualquiera) = 0 OR testigo IS NULL THEN
            RETURN;
        END IF;
        RETURN QUERY
            WITH leidos AS MATERIALIZED (
                SELECT f.id, f.documento_id,
                       f.id <> testigo OR f.tsv @@ q.cualquiera AS coincide,
                       -- La mejor de las dos formas, para que dé igual escribir el acento.
                       CASE WHEN q.con = q.sin THEN ts_rank_cd(f.tsv, q.sin)
                            ELSE greatest(ts_rank_cd(f.tsv, q.con), ts_rank_cd(f.tsv, q.sin))
                       END AS rango
                FROM fragmentos f
                WHERE (f.tsv @@ q.cualquiera OR f.id = testigo) AND f.version_id = ANY (visibles)
            ),
            por_documento AS (
                SELECT l.*, row_number() OVER (
                    PARTITION BY l.documento_id ORDER BY l.rango DESC, l.id
                ) AS lugar
                FROM leidos l WHERE l.coincide
            )
            SELECT p.id, p.rango
            FROM por_documento p JOIN documentos d ON d.id = p.documento_id
            WHERE p.lugar <= 3 AND d.estado = 'listo'
            ORDER BY p.rango DESC, d.creado DESC, p.id
            LIMIT n;
    END
    $$;

-- El mismo identificador si ese fragmento se puede abrir, o NULL: también lo propio por
-- revisar, pero no lo de una versión anterior ni la papelera.
--
-- Primero calcula lo que se puede ver y después busca el fragmento. RLS lo hace al revés, solo
-- si encuentra la fila, y el tiempo diría que un identificador ajeno existe.
CREATE FUNCTION fragmento_para_abrir(fragmento uuid) RETURNS uuid
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    AS $$
    DECLARE
        dueno boolean := soy_dueno();
        visibles uuid[] := ARRAY(SELECT docs_visibles());
    BEGIN
        RETURN (
            SELECT f.id
            FROM fragmentos f
            JOIN versiones v ON v.id = f.version_id
            JOIN documentos d ON d.id = f.documento_id
            WHERE f.id = fragmento AND v.vigente AND d.estado <> 'papelera'
              AND (dueno OR f.documento_id = ANY (visibles))
        );
    END
    $$;

GRANT EXECUTE ON FUNCTION
    sin_acentos(text), interpretar_consulta(text), buscar_candidatos(text, integer), fragmento_para_abrir(uuid)
    TO cerebro_lector;
