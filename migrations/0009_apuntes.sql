-- El contexto de cada persona: apuntes que agregan ella y las IA a su nombre. Las IA solo
-- agregan; corregir, retirar y restaurar son de la persona, y ninguna versión se borra.

CREATE TABLE apuntes (
    id            uuid PRIMARY KEY,
    persona       uuid NOT NULL REFERENCES sujetos,
    seccion       text NOT NULL
                  CHECK (seccion IN ('persona', 'preferencias', 'decisiones', 'pendientes', 'sesion')),
    texto         text NOT NULL,
    autor         uuid NOT NULL REFERENCES sujetos,
    -- La hora en que se agrega y no la de la transacción, que pudo esperar su turno.
    creado        timestamptz NOT NULL DEFAULT clock_timestamp(),
    solo_ia_local boolean NOT NULL DEFAULT false,
    -- La primera versión: ella misma si no corrige a otra.
    original      uuid NOT NULL REFERENCES apuntes,
    corrige       uuid REFERENCES apuntes,
    retirado_en   timestamptz,
    tsv           tsvector NOT NULL GENERATED ALWAYS AS (
                      to_tsvector('spanish', texto)
                      || to_tsvector('spanish', sin_acentos(texto))
                  ) STORED,
    CONSTRAINT largo CHECK (
        char_length(texto) BETWEEN 1 AND CASE seccion WHEN 'sesion' THEN 1500 ELSE 600 END
    )
);
CREATE INDEX ON apuntes (persona, creado);
CREATE UNIQUE INDEX una_version_activa ON apuntes (original) WHERE retirado_en IS NULL;

CREATE TABLE apunte_fuentes (
    apunte_id    uuid NOT NULL REFERENCES apuntes,
    documento_id uuid NOT NULL REFERENCES documentos,
    PRIMARY KEY (apunte_id, documento_id)
);
CREATE INDEX ON apunte_fuentes (documento_id);

-- Las que hereda cuando no se sabe de qué documento salió.
CREATE TABLE apunte_areas (
    apunte_id uuid NOT NULL REFERENCES apuntes,
    area_id   uuid NOT NULL REFERENCES areas,
    PRIMARY KEY (apunte_id, area_id)
);
CREATE INDEX ON apunte_areas (area_id);

-- Como en 0002: EXPLAIN estima con los valores de toda la tabla, sin aplicar RLS.
ALTER TABLE apuntes ALTER texto SET STATISTICS 0, ALTER tsv SET STATISTICS 0;

-- Visibilidad

-- De quién es el contexto: ella misma, o la persona a cuyo nombre va la IA. NULL si no hay.
CREATE FUNCTION mi_persona() RETURNS uuid
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT CASE tipo WHEN 'persona' THEN id ELSE a_nombre_de END
        FROM sujetos WHERE id = sujeto_actual()
    $$;

CREATE FUNCTION nombre_de_mi_persona() RETURNS text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$ SELECT nombre FROM sujetos WHERE id = mi_persona() $$;

-- De esos documentos, los que no existen o no puede ver.
CREATE FUNCTION fuera_de_mi_vista(docs uuid[]) RETURNS SETOF uuid
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    BEGIN
        -- Sin documentos no se reúne todo lo visible.
        IF cardinality(docs) = 0 THEN
            RETURN;
        ELSIF soy_dueno() THEN
            RETURN QUERY SELECT unnest(docs) EXCEPT SELECT id FROM documentos WHERE id = ANY (docs);
        ELSE
            RETURN QUERY SELECT unnest(docs) EXCEPT SELECT docs_visibles();
        END IF;
    END
    $$;

-- Los de su contexto que puede recibir ahora: ve todas las fuentes y tiene todas las áreas. Los
-- retirados, solo la persona.
CREATE FUNCTION apuntes_visibles() RETURNS SETOF uuid
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        WITH yo AS MATERIALIZED (
            SELECT mi_persona() AS persona, tipo = 'persona' AS es_persona, externo, es_dueno
            FROM sujetos WHERE id = sujeto_actual()
        ),
        suyos AS MATERIALIZED (
            SELECT a.id
            FROM yo JOIN apuntes a ON a.persona = yo.persona
            WHERE (a.retirado_en IS NULL OR yo.es_persona) AND NOT (yo.externo AND a.solo_ia_local)
        ),
        ajenos AS MATERIALIZED (
            SELECT fuera_de_mi_vista(ARRAY(
                SELECT DISTINCT documento_id
                FROM apunte_fuentes WHERE apunte_id IN (SELECT id FROM suyos)
            )) AS documento
        )
        SELECT id FROM suyos
        WHERE NOT EXISTS (
            SELECT FROM apunte_fuentes f JOIN ajenos ON ajenos.documento = f.documento_id
            WHERE f.apunte_id = suyos.id
        ) AND NOT EXISTS (
            SELECT FROM apunte_areas aa JOIN areas ON areas.id = aa.area_id CROSS JOIN yo
            WHERE aa.apunte_id = suyos.id
              AND (yo.externo AND areas.solo_ia_local
                   OR NOT yo.es_dueno AND aa.area_id NOT IN (SELECT mis_areas()))
        )
    $$;

-- Quien lee no puede ver la tabla de sujetos.
CREATE FUNCTION autores_de_mi_contexto() RETURNS TABLE (id uuid, nombre text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    ROWS 5
    AS $$
        SELECT s.id, s.nombre FROM sujetos s
        WHERE s.id IN (SELECT a.autor FROM apuntes a WHERE a.persona = mi_persona())
    $$;

GRANT SELECT ON apuntes, apunte_fuentes TO cerebro_lector;
ALTER TABLE apuntes ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON apuntes FOR SELECT TO cerebro_lector
    USING (id IN (SELECT apuntes_visibles()));
ALTER TABLE apunte_fuentes ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON apunte_fuentes FOR SELECT TO cerebro_lector
    USING (apunte_id IN (SELECT apuntes_visibles()));
ALTER TABLE apunte_areas ENABLE ROW LEVEL SECURITY;

GRANT EXECUTE ON FUNCTION apuntes_visibles(), autores_de_mi_contexto(), nombre_de_mi_persona()
    TO cerebro_lector;

-- Cambios. Los de una misma persona van uno por uno: así los topes se cumplen y no se repite un
-- apunte aunque dos IA agreguen a la vez.

CREATE FUNCTION turno_del_contexto(quien uuid) RETURNS void
    LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$ SELECT pg_advisory_xact_lock(x'CE4EB4'::integer, hashtext(quien::text)) $$;

CREATE FUNCTION contexto_lleno(quien uuid) RETURNS boolean
    LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$ SELECT count(*) >= 2000 FROM apuntes WHERE persona = quien AND retirado_en IS NULL $$;

-- `apunte` es el nuevo, o el que ya decía lo mismo.
CREATE FUNCTION agregar_apunte(
    nuevo uuid, en text, contenido text, basado_en uuid[], solo_local boolean,
    OUT resultado text, OUT apunte uuid
)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        quien uuid := mi_persona();
    BEGIN
        IF quien IS NULL THEN
            resultado := 'sin_persona';
            RETURN;
        ELSIF EXISTS (SELECT fuera_de_mi_vista(basado_en)) THEN
            resultado := 'no_encontrado';
            RETURN;
        END IF;
        PERFORM turno_del_contexto(quien);
        SELECT a.id INTO apunte
        FROM apuntes a
        WHERE a.persona = quien AND a.retirado_en IS NULL AND a.seccion = en
          AND a.texto = contenido AND (a.solo_ia_local OR NOT solo_local)
          AND a.id IN (SELECT apuntes_visibles())
        ORDER BY a.creado LIMIT 1;
        IF FOUND THEN
            resultado := 'repetido';
        ELSIF contexto_lleno(quien) THEN
            resultado := 'lleno';
        -- Corregir no cuenta: si una IA llena el día, la persona todavía puede arreglarlo.
        ELSIF 200 <= (
            SELECT count(*) FROM apuntes a
            WHERE a.persona = quien AND a.corrige IS NULL AND a.creado > now() - interval '1 day'
        ) THEN
            resultado := 'muchos_hoy';
        ELSE
            INSERT INTO apuntes (id, original, persona, seccion, texto, autor, solo_ia_local)
            VALUES (nuevo, nuevo, quien, en, contenido, sujeto_actual(), solo_local);
            INSERT INTO apunte_fuentes (apunte_id, documento_id)
            SELECT DISTINCT nuevo, unnest(basado_en);
            resultado := 'hecho';
            apunte := nuevo;
        END IF;
    END
    $$;

-- El apunte, si la persona puede cambiarlo. Con el turno ya tomado, nadie más lo cambia.
CREATE FUNCTION apunte_para_cambiar(cual uuid, OUT resultado text, OUT a apuntes)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    BEGIN
        PERFORM turno_del_contexto(mi_persona());
        SELECT * INTO a FROM apuntes WHERE id = cual AND id IN (SELECT apuntes_visibles());
        resultado := CASE
            WHEN NOT FOUND THEN 'no_encontrado'
            WHEN NOT soy_persona() THEN 'sin_permiso'
            ELSE 'hecho'
        END;
    END
    $$;

CREATE FUNCTION corregir_apunte(anterior uuid, nuevo uuid, contenido text) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        r record;
        a apuntes;
    BEGIN
        SELECT * INTO r FROM apunte_para_cambiar(anterior);
        IF r.resultado <> 'hecho' THEN
            RETURN r.resultado;
        END IF;
        a := r.a;
        IF a.retirado_en IS NOT NULL THEN
            RETURN 'retirado';
        ELSIF a.seccion <> 'sesion' AND char_length(contenido) > 600 THEN
            RETURN 'largo';
        END IF;
        UPDATE apuntes SET retirado_en = now() WHERE id = anterior;
        INSERT INTO apuntes
            (id, original, corrige, persona, seccion, texto, autor, solo_ia_local)
        VALUES
            (nuevo, a.original, a.id, a.persona, a.seccion, contenido, sujeto_actual(),
             a.solo_ia_local);
        INSERT INTO apunte_fuentes SELECT nuevo, documento_id FROM apunte_fuentes
            WHERE apunte_id = anterior;
        INSERT INTO apunte_areas SELECT nuevo, area_id FROM apunte_areas
            WHERE apunte_id = anterior;
        RETURN 'hecho';
    END
    $$;

CREATE FUNCTION retirar_apunte(cual uuid) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        r record;
    BEGIN
        SELECT * INTO r FROM apunte_para_cambiar(cual);
        IF r.resultado = 'hecho' THEN
            UPDATE apuntes SET retirado_en = now() WHERE id = cual AND retirado_en IS NULL;
        END IF;
        RETURN r.resultado;
    END
    $$;

-- Si otra versión del mismo apunte estaba activa, la sustituye.
CREATE FUNCTION restaurar_apunte(cual uuid) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        r record;
        a apuntes;
    BEGIN
        SELECT * INTO r FROM apunte_para_cambiar(cual);
        a := r.a;
        IF r.resultado <> 'hecho' OR a.retirado_en IS NULL THEN
            RETURN r.resultado;
        END IF;
        UPDATE apuntes SET retirado_en = now() WHERE original = a.original AND retirado_en IS NULL;
        IF NOT FOUND AND contexto_lleno(a.persona) THEN
            RETURN 'lleno';
        END IF;
        UPDATE apuntes SET retirado_en = NULL WHERE id = cual;
        RETURN 'hecho';
    END
    $$;

GRANT EXECUTE ON FUNCTION
    agregar_apunte(uuid, text, text, uuid[], boolean), corregir_apunte(uuid, uuid, text),
    retirar_apunte(uuid), restaurar_apunte(uuid)
    TO cerebro_app;
