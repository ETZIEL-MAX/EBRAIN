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

-- El de quien no tiene renglón está abierto.
CREATE TABLE contextos (
    persona    uuid PRIMARY KEY REFERENCES sujetos,
    cerrado_en timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE contextos ENABLE ROW LEVEL SECURITY;

-- Lo que recibió cada IA con cada token: documentos, fragmentos y apuntes. MCP no tiene sesiones,
-- así que hacen sus veces las últimas 12 horas.
CREATE TABLE entregas (
    token_id  uuid NOT NULL REFERENCES tokens ON DELETE CASCADE,
    entregado uuid NOT NULL,
    momento   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (token_id, entregado)
);
ALTER TABLE entregas ENABLE ROW LEVEL SECURITY;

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

-- Vacío si no hay persona.
CREATE FUNCTION mi_contexto() RETURNS TABLE (persona text, cerrado boolean)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT nombre, EXISTS (SELECT FROM contextos c WHERE c.persona = s.id)
        FROM sujetos s WHERE id = mi_persona()
    $$;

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
-- retirados, solo la persona. Cerrado, ninguno.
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
              AND NOT EXISTS (SELECT FROM contextos c WHERE c.persona = yo.persona)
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

-- Lo que lee el dueño, aunque esté cerrado. Para los demás no existe nadie: tampoco para su IA, que
-- es otro sujeto.
CREATE FUNCTION contexto_de(quien uuid) RETURNS TABLE (persona text, cerrado_en timestamptz)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT s.nombre, c.cerrado_en
        FROM sujetos s LEFT JOIN contextos c ON c.persona = s.id
        WHERE s.id = quien AND s.tipo = 'persona' AND soy_dueno()
    $$;

CREATE FUNCTION apuntes_de(quien uuid)
    RETURNS TABLE (
        id uuid, seccion text, texto text, autor text, creado timestamptz, fuentes uuid[],
        solo_ia_local boolean, corrige uuid, retirado_en timestamptz
    )
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT a.id, a.seccion, a.texto, s.nombre, a.creado,
               ARRAY(SELECT documento_id FROM apunte_fuentes f WHERE f.apunte_id = a.id ORDER BY 1),
               a.solo_ia_local, a.corrige, a.retirado_en
        FROM apuntes a JOIN sujetos s ON s.id = a.autor
        WHERE a.persona = quien AND soy_dueno()
    $$;

GRANT SELECT ON apuntes, apunte_fuentes TO cerebro_lector;
ALTER TABLE apuntes ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON apuntes FOR SELECT TO cerebro_lector
    -- Lo primero no cambia el resultado: evita recorrer los de toda la empresa.
    USING (persona = (SELECT mi_persona()) AND id IN (SELECT apuntes_visibles()));
ALTER TABLE apunte_fuentes ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON apunte_fuentes FOR SELECT TO cerebro_lector
    USING (apunte_id IN (SELECT apuntes_visibles()));
ALTER TABLE apunte_areas ENABLE ROW LEVEL SECURITY;

GRANT EXECUTE ON FUNCTION
    mi_persona(), apuntes_visibles(), autores_de_mi_contexto(), mi_contexto(), contexto_de(uuid),
    apuntes_de(uuid)
    TO cerebro_lector;

-- Herencia

-- El renglón n de cada lista va con el n de la otra. En orden, para que dos escrituras a la vez no
-- se bloqueen entre sí; por lo mismo, al limpiar no se espera por nada.
CREATE FUNCTION anotar_entregas(tokens uuid[], cosas uuid[]) RETURNS void
    LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        INSERT INTO entregas (token_id, entregado)
        SELECT DISTINCT * FROM unnest(tokens, cosas) ORDER BY 1, 2
        ON CONFLICT (token_id, entregado) DO UPDATE SET momento = now();

        DELETE FROM entregas e
        USING (
            SELECT token_id, entregado FROM entregas
            WHERE token_id = ANY (tokens) AND momento <= now() - interval '12 hours'
            FOR UPDATE SKIP LOCKED
        ) viejas
        WHERE (e.token_id, e.entregado) = (viejas.token_id, viejas.entregado)
    $$;
GRANT EXECUTE ON FUNCTION anotar_entregas(uuid[], uuid[]) TO cerebro_auditor;

-- Lo que hereda un apunte de lo que se recibió con ese token. De un apunte recibido cuentan sus
-- fuentes y sus áreas: si no, bastaría leerlo y volver a anotarlo.
CREATE FUNCTION herencia(con_token uuid, OUT heredadas uuid[], OUT solo_local boolean)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        WITH recibido AS MATERIALIZED (
            SELECT entregado AS id FROM entregas
            WHERE token_id = con_token AND momento > now() - interval '12 hours'
        ),
        documentos_recibidos AS (
            SELECT id FROM documentos WHERE id IN (SELECT id FROM recibido)
            UNION
            SELECT documento_id FROM fragmentos WHERE id IN (SELECT id FROM recibido)
            UNION
            SELECT documento_id FROM apunte_fuentes WHERE apunte_id IN (SELECT id FROM recibido)
        ),
        sus_areas AS MATERIALIZED (
            SELECT da.documento_id, da.area_id, da.area_id IN (SELECT mis_areas()) AS mia
            FROM documentos_recibidos d JOIN documento_areas da ON da.documento_id = d.id
        ),
        de_apuntes AS MATERIALIZED (
            SELECT area_id FROM apunte_areas WHERE apunte_id IN (SELECT id FROM recibido)
        )
        SELECT ARRAY(
                   -- Del documento, las áreas por las que se ve. Si ya no se ve, todas.
                   SELECT area_id FROM sus_areas s
                   WHERE mia OR NOT EXISTS (
                       SELECT FROM sus_areas otra WHERE otra.documento_id = s.documento_id AND otra.mia
                   )
                   UNION
                   SELECT area_id FROM de_apuntes
               ),
               EXISTS (
                   SELECT FROM areas a WHERE a.solo_ia_local
                     AND (a.id IN (SELECT area_id FROM sus_areas)
                          OR a.id IN (SELECT area_id FROM de_apuntes))
               ) OR EXISTS (
                   SELECT FROM apuntes WHERE id IN (SELECT id FROM recibido) AND apuntes.solo_ia_local
               )
    $$;

-- Cambios. Los de una misma persona van uno por uno: así los topes se cumplen y no se repite un
-- apunte aunque dos IA agreguen a la vez.

CREATE FUNCTION turno_del_contexto(quien uuid) RETURNS void
    LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$ SELECT pg_advisory_xact_lock(x'CE4EB4'::integer, hashtext(quien::text)) $$;

CREATE FUNCTION contexto_cerrado(quien uuid) RETURNS boolean
    LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$ SELECT EXISTS (SELECT FROM contextos WHERE persona = quien) $$;

-- Cuenta lo que ve la persona, aunque agregue su IA. Lo que salió de un área que ya no tiene no lo
-- puede retirar, así que no debe quitarle lugar.
CREATE FUNCTION contexto_lleno(quien uuid) RETURNS boolean
    LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        WITH sus_areas AS MATERIALIZED (
            SELECT area_id FROM sujeto_areas WHERE sujeto_id = quien
        )
        SELECT count(*) >= 2000 FROM apuntes a
        WHERE a.persona = quien AND a.retirado_en IS NULL AND (
            (SELECT es_dueno FROM sujetos WHERE id = quien)
            OR NOT EXISTS (
                SELECT FROM apunte_areas aa
                WHERE aa.apunte_id = a.id AND aa.area_id NOT IN (SELECT area_id FROM sus_areas)
            ) AND NOT EXISTS (
                SELECT FROM apunte_fuentes f
                WHERE f.apunte_id = a.id AND NOT EXISTS (
                    SELECT FROM documento_areas da
                    WHERE da.documento_id = f.documento_id
                      AND da.area_id IN (SELECT area_id FROM sus_areas)
                )
            )
        )
    $$;

-- `apunte` es el nuevo, o el que ya decía lo mismo. `limitado`, si por algo que se leyó no lo
-- recibirán todas las IA de la persona.
CREATE FUNCTION agregar_apunte(
    nuevo uuid, en text, contenido text, basado_en uuid[], solo_local boolean, con_token uuid,
    OUT resultado text, OUT apunte uuid, OUT limitado boolean
)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        quien uuid := mi_persona();
        hereda record;
    BEGIN
        IF quien IS NULL THEN
            resultado := 'sin_persona';
            RETURN;
        ELSIF EXISTS (SELECT fuera_de_mi_vista(basado_en)) THEN
            resultado := 'no_encontrado';
            RETURN;
        END IF;
        SELECT * INTO hereda FROM herencia(con_token);
        -- Aunque diga la fuente: pudo mezclar lo que leyó en otra parte.
        solo_local := solo_local OR hereda.solo_local;
        PERFORM turno_del_contexto(quien);
        IF contexto_cerrado(quien) THEN
            resultado := 'cerrado';
            RETURN;
        END IF;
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
            IF cardinality(basado_en) = 0 THEN
                INSERT INTO apunte_areas (apunte_id, area_id)
                SELECT nuevo, unnest(hereda.heredadas);
            END IF;
            resultado := 'hecho';
            apunte := nuevo;
        END IF;
        SELECT a.solo_ia_local OR EXISTS (SELECT FROM apunte_areas aa WHERE aa.apunte_id = a.id)
        INTO limitado FROM apuntes a WHERE a.id = apunte;
    END
    $$;

-- El apunte, si la persona puede cambiarlo. Con el turno ya tomado, nadie más lo cambia.
CREATE FUNCTION apunte_para_cambiar(cual uuid, OUT resultado text, OUT a apuntes)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    BEGIN
        PERFORM turno_del_contexto(mi_persona());
        IF contexto_cerrado(mi_persona()) THEN
            resultado := 'cerrado';
            RETURN;
        END IF;
        SELECT * INTO a FROM apuntes WHERE id = cual AND id IN (SELECT apuntes_visibles());
        resultado := CASE
            WHEN NOT FOUND THEN 'no_encontrado'
            WHEN NOT soy_persona() THEN 'sin_permiso'
            ELSE 'hecho'
        END;
    END
    $$;

-- Conserva los límites salvo que la persona pida quitarlos: podría anotar lo mismo a mano. Las
-- fuentes se quedan siempre, y con ellas los permisos de esos documentos.
CREATE FUNCTION corregir_apunte(
    anterior uuid, nuevo uuid, contenido text, sin_limites boolean
) RETURNS text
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
             a.solo_ia_local AND NOT sin_limites);
        INSERT INTO apunte_fuentes SELECT nuevo, documento_id FROM apunte_fuentes
            WHERE apunte_id = anterior;
        INSERT INTO apunte_areas SELECT nuevo, area_id FROM apunte_areas
            WHERE apunte_id = anterior AND NOT sin_limites;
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

-- Solo el dueño. No borra nada: al reabrirlo queda como estaba.
CREATE FUNCTION cerrar_contexto(quien uuid, cerrar boolean) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    BEGIN
        IF NOT EXISTS (SELECT FROM contexto_de(quien)) THEN
            RETURN 'no_encontrado';
        END IF;
        PERFORM turno_del_contexto(quien);
        IF cerrar THEN
            INSERT INTO contextos (persona) VALUES (quien) ON CONFLICT DO NOTHING;
        ELSE
            DELETE FROM contextos WHERE persona = quien;
        END IF;
        RETURN 'hecho';
    END
    $$;

GRANT EXECUTE ON FUNCTION
    cerrar_contexto(uuid, boolean), agregar_apunte(uuid, text, text, uuid[], boolean, uuid),
    corregir_apunte(uuid, uuid, text, boolean), retirar_apunte(uuid), restaurar_apunte(uuid)
    TO cerebro_app;
