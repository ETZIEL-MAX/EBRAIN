-- Quién puede tocar cada tabla y qué filas ve.
--
-- El dueño de las tablas no pasa por RLS (se usa ENABLE, no FORCE). Por eso las
-- funciones SECURITY DEFINER pueden calcular la visibilidad sin caer en recursión.

-- PostgreSQL permite a todos ejecutar cada función nueva. Aquí nacen cerradas,
-- también las de migraciones posteriores. Debe ser global: con IN SCHEMA no surte efecto.
ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION sin_acentos(text) FROM PUBLIC;
-- La usa la columna generada fragmentos.tsv, con los permisos de quien inserta.
GRANT EXECUTE ON FUNCTION sin_acentos(text) TO cerebro_app;

-- Concesiones

GRANT SELECT ON documentos, versiones, fragmentos, menciones, conexiones, pruebas
    TO cerebro_lector, cerebro_app;
-- Sin unido_a: revelaría el id de un nodo que quizá solo aparece en otra área.
GRANT SELECT (id, tipo) ON nodos TO cerebro_lector, cerebro_app;
-- El grafo no: con el UUID de una conexión ajena bastaría agregarle una prueba para verla.
GRANT INSERT ON documentos, versiones, fragmentos TO cerebro_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON areas, sujetos, sujeto_areas, tokens TO cerebro_gestor;
-- Sin momento: la hora la pone la base.
GRANT INSERT (id, sujeto_id, accion, resultado, detalle) ON auditoria TO cerebro_auditor;

-- EXPLAIN estima con los valores más frecuentes de toda la tabla, sin aplicar RLS.
ALTER TABLE documentos ALTER titulo SET STATISTICS 0;
ALTER TABLE versiones ALTER huella SET STATISTICS 0;
ALTER TABLE nodos ALTER tipo SET STATISTICS 0;
ALTER TABLE menciones ALTER nombre_visto SET STATISTICS 0;
ALTER TABLE conexiones ALTER tipo SET STATISTICS 0;

-- Visibilidad

-- NULL si nadie fijó el sujeto. Al terminar la transacción queda en '', no en NULL.
CREATE FUNCTION sujeto_actual() RETURNS uuid
    LANGUAGE sql STABLE
    RETURN NULLIF(current_setting('cerebro.sujeto', true), '')::uuid;

CREATE FUNCTION soy_dueno() RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$ SELECT EXISTS (SELECT FROM sujetos WHERE id = sujeto_actual() AND es_dueno) $$;

-- Lo que ve quien no es dueño. Nunca incluye la papelera.
CREATE FUNCTION docs_visibles() RETURNS SETOF uuid
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        WITH alcanzables AS (
            SELECT d.id
            FROM sujeto_areas sa
            JOIN documento_areas da USING (area_id)
            JOIN documentos d ON d.id = da.documento_id
            WHERE sa.sujeto_id = sujeto_actual() AND d.estado = 'listo'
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

GRANT EXECUTE ON FUNCTION soy_dueno(), docs_visibles() TO cerebro_lector, cerebro_app;
GRANT EXECUTE ON FUNCTION sujeto_actual() TO cerebro_app;

-- Lectura. Con (SELECT …) la visibilidad se calcula una vez por consulta, no por fila.

ALTER TABLE documentos ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON documentos FOR SELECT TO cerebro_lector, cerebro_app
    USING ((SELECT soy_dueno()) OR id IN (SELECT docs_visibles()));

ALTER TABLE versiones ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON versiones FOR SELECT TO cerebro_lector, cerebro_app
    USING ((SELECT soy_dueno()) OR documento_id IN (SELECT docs_visibles()));

ALTER TABLE fragmentos ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON fragmentos FOR SELECT TO cerebro_lector, cerebro_app
    USING ((SELECT soy_dueno()) OR documento_id IN (SELECT docs_visibles()));

ALTER TABLE menciones ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON menciones FOR SELECT TO cerebro_lector, cerebro_app
    USING ((SELECT soy_dueno()) OR documento_id IN (SELECT docs_visibles()));

ALTER TABLE pruebas ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON pruebas FOR SELECT TO cerebro_lector, cerebro_app
    USING ((SELECT soy_dueno()) OR documento_id IN (SELECT docs_visibles()));

-- Las subconsultas también pasan por RLS: solo cuentan menciones y pruebas visibles.

ALTER TABLE nodos ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON nodos FOR SELECT TO cerebro_lector, cerebro_app
    USING (EXISTS (SELECT FROM menciones m WHERE m.nodo_id = nodos.id));

ALTER TABLE conexiones ENABLE ROW LEVEL SECURITY;
CREATE POLICY leer ON conexiones FOR SELECT TO cerebro_lector, cerebro_app
    USING (EXISTS (SELECT FROM pruebas p WHERE p.conexion_id = conexiones.id));

-- Altas: todo entra a nombre propio y «por revisar».

CREATE POLICY agregar ON documentos FOR INSERT TO cerebro_app
    WITH CHECK (subido_por = (SELECT sujeto_actual()) AND estado = 'por_revisar');

CREATE POLICY agregar ON versiones FOR INSERT TO cerebro_app
    WITH CHECK (EXISTS (
        SELECT FROM documentos d
        WHERE d.id = versiones.documento_id
          AND d.subido_por = (SELECT sujeto_actual()) AND d.estado = 'por_revisar'
    ));

CREATE POLICY agregar ON fragmentos FOR INSERT TO cerebro_app
    WITH CHECK (EXISTS (
        SELECT FROM documentos d
        WHERE d.id = fragmentos.documento_id
          AND d.subido_por = (SELECT sujeto_actual()) AND d.estado = 'por_revisar'
    ));

-- La política lee el estado sin bloquearlo: si alguien confirma el documento en ese
-- momento, lo agregado se publicaría sin revisar. El disparador espera a que termine
-- y vuelve a comprobar. Incluye al autor para que lo ajeno y lo inexistente den el
-- mismo error, y para no esperar por un documento ajeno.
CREATE FUNCTION exigir_por_revisar() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    BEGIN
        PERFORM FROM documentos
        WHERE id = NEW.documento_id AND estado = 'por_revisar' AND subido_por = sujeto_actual()
        FOR SHARE;
        IF NOT FOUND THEN
            RAISE insufficient_privilege
                USING MESSAGE = 'solo se agrega a un documento propio por revisar';
        END IF;
        RETURN NEW;
    END
    $$;

CREATE TRIGGER exigir_por_revisar BEFORE INSERT ON versiones
    FOR EACH ROW WHEN (current_user = 'cerebro_app') EXECUTE FUNCTION exigir_por_revisar();
CREATE TRIGGER exigir_por_revisar BEFORE INSERT ON fragmentos
    FOR EACH ROW WHEN (current_user = 'cerebro_app') EXECUTE FUNCTION exigir_por_revisar();

-- Administración y registro: sin acceso para el lector ni la aplicación.

ALTER TABLE areas ENABLE ROW LEVEL SECURITY;
CREATE POLICY administrar ON areas TO cerebro_gestor USING (true);

ALTER TABLE sujetos ENABLE ROW LEVEL SECURITY;
CREATE POLICY administrar ON sujetos TO cerebro_gestor USING (true);

ALTER TABLE sujeto_areas ENABLE ROW LEVEL SECURITY;
CREATE POLICY administrar ON sujeto_areas TO cerebro_gestor USING (true);

ALTER TABLE tokens ENABLE ROW LEVEL SECURITY;
CREATE POLICY administrar ON tokens TO cerebro_gestor USING (true);

ALTER TABLE auditoria ENABLE ROW LEVEL SECURITY;
CREATE POLICY registrar ON auditoria FOR INSERT TO cerebro_auditor WITH CHECK (true);

-- Solo las usan funciones del propietario.
ALTER TABLE documento_areas ENABLE ROW LEVEL SECURITY;
ALTER TABLE nodo_identificadores ENABLE ROW LEVEL SECURITY;
