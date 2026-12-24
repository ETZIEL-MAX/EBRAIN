-- Una IA puede ir a nombre de una persona. Desde entonces solo cuenta con las áreas que esa
-- persona también tiene en ese momento: nunca ve más que ella.

ALTER TABLE sujetos
    ADD COLUMN a_nombre_de uuid REFERENCES sujetos,
    ADD CONSTRAINT solo_ia_a_nombre_de CHECK (a_nombre_de IS NULL OR tipo = 'ia');
CREATE INDEX ON sujetos (a_nombre_de);

-- Si la persona no existe, el error es el de la llave foránea.
CREATE FUNCTION exigir_persona() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    BEGIN
        IF EXISTS (SELECT FROM sujetos WHERE id = NEW.a_nombre_de AND tipo <> 'persona') THEN
            RAISE check_violation USING
                MESSAGE = 'solo se puede ir a nombre de una persona',
                CONSTRAINT = 'a_nombre_de_persona';
        END IF;
        RETURN NEW;
    END
    $$;
CREATE TRIGGER exigir_persona BEFORE INSERT OR UPDATE ON sujetos
    FOR EACH ROW WHEN (NEW.a_nombre_de IS NOT NULL) EXECUTE FUNCTION exigir_persona();

-- Las áreas con las que cuenta el sujeto. El dueño no las tiene asignadas porque ve todo: su IA
-- se queda con las de ella.
CREATE FUNCTION mis_areas() RETURNS SETOF uuid
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    -- Sin esto se calcula para mil áreas. Con más de una, PostgreSQL recorre todos los documentos
    -- en lugar de ir por los de cada área, que es más rápido aunque se tengan ocho.
    ROWS 1
    AS $$
        SELECT sa.area_id
        FROM sujeto_areas sa
        JOIN sujetos yo ON yo.id = sa.sujeto_id
        LEFT JOIN sujetos persona ON persona.id = yo.a_nombre_de
        WHERE sa.sujeto_id = sujeto_actual()
          AND (persona.id IS NULL OR persona.es_dueno OR EXISTS (
              SELECT FROM sujeto_areas suya
              WHERE suya.sujeto_id = persona.id AND suya.area_id = sa.area_id
          ))
    $$;

-- Las siguientes quedan como estaban, pero con `mis_areas` en lugar de `sujeto_areas`. Conservan
-- sus concesiones. `soy_responsable` no cambia: solo vale para personas.

CREATE OR REPLACE FUNCTION docs_visibles() RETURNS SETOF uuid
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        WITH alcanzables AS (
            SELECT d.id
            FROM mis_areas() mia
            JOIN documento_areas da ON da.area_id = mia
            JOIN documentos d ON d.id = da.documento_id
            WHERE d.estado = 'listo'
            UNION
            SELECT id FROM documentos
            WHERE subido_por = sujeto_actual() AND estado = 'por_revisar'
        )
        SELECT id FROM alcanzables
        -- Basta un área «solo IA local» para que una IA externa no vea el documento.
        WHERE (SELECT NOT externo FROM sujetos WHERE id = sujeto_actual())
           OR NOT EXISTS (
               SELECT FROM documento_areas da JOIN areas a ON a.id = da.area_id
               WHERE da.documento_id = alcanzables.id AND a.solo_ia_local
           )
    $$;

CREATE OR REPLACE FUNCTION area_para_publicar(pedida uuid) RETURNS uuid
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT CASE WHEN pedida IS NOT NULL AND soy_dueno()
            THEN (SELECT id FROM areas WHERE id = pedida)
            ELSE (
                SELECT (array_agg(mia))[1] FROM mis_areas() mia
                WHERE (pedida IS NULL OR mia = pedida) AND soy_responsable(mia)
                HAVING count(*) = 1
            )
        END
    $$;

CREATE OR REPLACE FUNCTION documento_repetido(contenido bytea, pedida uuid)
    RETURNS TABLE (documento uuid, publicado boolean)
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    AS $$
    DECLARE
        dueno boolean := soy_dueno();
        visibles uuid[] := ARRAY(SELECT docs_visibles());
        destino uuid := area_para_publicar(pedida);
        propia uuid := coalesce(destino, (SELECT mia FROM mis_areas() mia WHERE mia = pedida));
    BEGIN
        RETURN QUERY
            SELECT d.id, d.estado = 'listo'
            FROM versiones v JOIN documentos d ON d.id = v.documento_id
            WHERE v.huella = contenido AND v.vigente AND (dueno OR d.id = ANY (visibles))
              AND CASE d.estado
                  WHEN 'listo' THEN
                      pedida IS NULL AND destino IS NULL
                      OR EXISTS (
                          SELECT FROM documento_areas da
                          WHERE da.documento_id = d.id AND da.area_id = propia
                      )
                  WHEN 'por_revisar' THEN destino IS NULL AND d.subido_por = sujeto_actual()
                  ELSE false
              END
            ORDER BY d.estado = 'listo' DESC, d.creado, d.id
            LIMIT 1;
    END
    $$;
