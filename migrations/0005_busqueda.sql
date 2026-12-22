-- Búsqueda por palabras.

-- Lee el texto sin cambiarlo, así que sirve para marcar «antigüedad» si se buscó «antiguedad».
CREATE TEXT SEARCH CONFIGURATION espanol_sin_acentos (COPY = pg_catalog.spanish);
ALTER TEXT SEARCH CONFIGURATION espanol_sin_acentos
    ALTER MAPPING FOR word, hword, hword_part WITH unaccent, spanish_stem;

-- Los fragmentos que mejor responden, como mucho tres por documento, y su relevancia.
--
-- RLS no deja usar el índice de `tsv`, porque `@@` podría revelar lo que compara. Aquí no se
-- aplica RLS: el permiso es la lista de versiones que se arma antes de buscar. Solo entra lo
-- publicado y vigente, también para el dueño. Quien llama une el resultado a `fragmentos`,
-- donde RLS vuelve a comprobar.
--
-- La lista va como arreglo para que PostgreSQL la cruce con el índice de `tsv` antes de leer
-- ninguna fila: así, las coincidencias ajenas casi no cuestan y el tiempo no las revela. Para
-- que elija ese camino, leer una fila cuenta como muy caro (`cpu_tuple_cost`), y cada llamada
-- tiene su propio plan, porque el genérico no sabe cuántas versiones trae la lista.
CREATE FUNCTION buscar_candidatos(consulta text, n integer)
    RETURNS TABLE (id uuid, rango real)
    LANGUAGE plpgsql STABLE SECURITY DEFINER ROWS 10
    SET search_path = public, pg_temp
    SET plan_cache_mode = force_custom_plan
    SET cpu_tuple_cost = 10
    SET max_parallel_workers_per_gather = 0
    SET jit = off
    SET work_mem = '32MB'
    AS $$
    DECLARE
        con tsquery := websearch_to_tsquery('spanish', consulta);
        sin tsquery := websearch_to_tsquery('spanish', sin_acentos(consulta));
        cualquiera tsquery := CASE WHEN con = sin THEN sin ELSE con || sin END;
        dueno boolean := soy_dueno();
        visibles uuid[];
    BEGIN
        -- Sin nada que buscar, o solo con palabras excluidas, habría que recorrerlo todo.
        IF querytree(cualquiera) IN ('', 'T') THEN
            RETURN;
        END IF;
        visibles := ARRAY(
            SELECT v.id FROM versiones v
            WHERE v.vigente AND (dueno OR v.documento_id IN (SELECT docs_visibles()))
        );
        RETURN QUERY
            WITH encontrados AS (
                SELECT f.id, f.documento_id,
                       -- La mejor de las dos formas, para que dé igual escribir el acento.
                       CASE WHEN con = sin THEN ts_rank_cd(f.tsv, sin)
                            ELSE greatest(ts_rank_cd(f.tsv, con), ts_rank_cd(f.tsv, sin))
                       END AS rango
                FROM fragmentos f
                WHERE f.tsv @@ cualquiera AND f.version_id = ANY (visibles)
            ),
            por_documento AS (
                SELECT e.*, row_number() OVER (
                    PARTITION BY e.documento_id ORDER BY e.rango DESC, e.id
                ) AS lugar
                FROM encontrados e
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

GRANT EXECUTE ON FUNCTION buscar_candidatos(text, integer), fragmento_para_abrir(uuid)
    TO cerebro_lector;
