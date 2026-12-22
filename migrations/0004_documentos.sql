-- Subidas y cambios de estado y de área. La aplicación no tiene UPDATE ni ve las áreas:
-- solo puede pedir estas acciones, que deciden con lo que hay en la base y no con lo que
-- diga quien llama. Devuelven 'hecho' o el motivo por el que no cambiaron nada.
--
-- El orden de las comprobaciones importa. Lo que no se puede ver da 'no_encontrado', igual
-- que lo que no existe; solo después se dice si falta permiso o si el estado no lo permite.

-- El token se comprueba al recibir cada petición y otra vez en la transacción que la
-- ejecuta: entre las dos puede pasar el tiempo que tarde en llegar el cuerpo.

CREATE FUNCTION token_vigente(token uuid, sujeto uuid) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT EXISTS (
            SELECT FROM tokens t
            WHERE t.id = token AND t.sujeto_id = sujeto AND NOT t.revocado AND t.vence > now()
        )
    $$;

CREATE FUNCTION token_puede_subir(token uuid, sujeto uuid) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT EXISTS (
            SELECT FROM tokens t WHERE t.id = token AND t.sujeto_id = sujeto AND t.puede_subir
        )
    $$;

GRANT EXECUTE ON FUNCTION token_vigente(uuid, uuid) TO cerebro_lector, cerebro_app;
GRANT EXECUTE ON FUNCTION token_puede_subir(uuid, uuid) TO cerebro_app;

-- Internas: no se conceden a nadie.

CREATE FUNCTION puedo_ver(doc uuid) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$ SELECT soy_dueno() OR doc IN (SELECT docs_visibles()) $$;

-- Una IA puede figurar como responsable, pero nunca decide.
CREATE FUNCTION soy_persona() RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$ SELECT EXISTS (SELECT FROM sujetos WHERE id = sujeto_actual() AND tipo = 'persona') $$;

CREATE FUNCTION soy_responsable(area uuid) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT soy_persona() AND EXISTS (
            SELECT FROM sujeto_areas
            WHERE sujeto_id = sujeto_actual() AND area_id = area AND rol = 'responsable'
        )
    $$;

-- El documento, ya bloqueado, o NULL si no se puede ver. Comprueba antes de bloquear para
-- que uno ajeno no haga esperar, y otra vez después por si cambió durante la espera.
CREATE FUNCTION bloquear_documento(doc uuid) RETURNS documentos
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        d documentos;
    BEGIN
        IF NOT puedo_ver(doc) THEN
            RETURN NULL;
        END IF;
        SELECT * INTO d FROM documentos WHERE id = doc FOR UPDATE;
        IF NOT puedo_ver(doc) THEN
            RETURN NULL;
        END IF;
        RETURN d;
    END
    $$;

CREATE FUNCTION poner_areas(doc uuid, nuevas uuid[]) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    BEGIN
        DELETE FROM documento_areas WHERE documento_id = doc;
        INSERT INTO documento_areas (documento_id, area_id)
            SELECT DISTINCT doc, area FROM unnest(nuevas) area;
    END
    $$;

-- Las que pide la aplicación.

CREATE FUNCTION confirmar_documento(doc uuid, nuevas uuid[]) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        d documentos := bloquear_documento(doc);
    BEGIN
        IF d.id IS NULL THEN
            RETURN 'no_encontrado';
        END IF;
        -- Con la lista vacía basta ser persona para llegar al aviso de que falta un área.
        IF NOT soy_dueno() AND NOT (
            d.subido_por = sujeto_actual()
            AND soy_persona()
            AND NOT EXISTS (SELECT FROM unnest(nuevas) area WHERE NOT soy_responsable(area))
        ) THEN
            RETURN 'sin_permiso';
        END IF;
        IF d.estado <> 'por_revisar' THEN
            RETURN 'estado_incorrecto';
        END IF;
        IF coalesce(cardinality(nuevas), 0) = 0 THEN
            RETURN 'sin_areas';
        END IF;
        IF EXISTS (
            SELECT FROM unnest(nuevas) area WHERE NOT EXISTS (SELECT FROM areas WHERE id = area)
        ) THEN
            RETURN 'area_inexistente';
        END IF;
        PERFORM poner_areas(doc, nuevas);
        UPDATE documentos SET estado = 'listo' WHERE id = doc;
        RETURN 'hecho';
    END
    $$;

CREATE FUNCTION cambiar_areas_documento(doc uuid, nuevas uuid[]) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        d documentos := bloquear_documento(doc);
    BEGIN
        IF d.id IS NULL THEN
            RETURN 'no_encontrado';
        END IF;
        IF NOT soy_dueno() THEN
            RETURN 'sin_permiso';
        END IF;
        IF d.estado <> 'listo' THEN
            RETURN 'estado_incorrecto';
        END IF;
        IF coalesce(cardinality(nuevas), 0) = 0 THEN
            RETURN 'sin_areas';
        END IF;
        IF EXISTS (
            SELECT FROM unnest(nuevas) area WHERE NOT EXISTS (SELECT FROM areas WHERE id = area)
        ) THEN
            RETURN 'area_inexistente';
        END IF;
        PERFORM poner_areas(doc, nuevas);
        RETURN 'hecho';
    END
    $$;

CREATE FUNCTION a_papelera(doc uuid) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        d documentos := bloquear_documento(doc);
    BEGIN
        IF d.id IS NULL THEN
            RETURN 'no_encontrado';
        END IF;
        -- Lo que nunca se publicó no tiene áreas de las que ser responsable: aparte del
        -- dueño, solo lo descarta quien lo subió.
        IF NOT soy_dueno() AND NOT (
            soy_persona()
            AND (d.estado = 'por_revisar' AND d.subido_por = sujeto_actual()
                 OR EXISTS (SELECT FROM documento_areas WHERE documento_id = doc))
            AND NOT EXISTS (
                SELECT FROM documento_areas WHERE documento_id = doc AND NOT soy_responsable(area_id)
            )
        ) THEN
            RETURN 'sin_permiso';
        END IF;
        IF d.estado = 'papelera' THEN
            RETURN 'estado_incorrecto';
        END IF;
        UPDATE documentos SET estado = 'papelera', borrado_en = now() WHERE id = doc;
        RETURN 'hecho';
    END
    $$;

-- Queda como estaba. Si volviera a «por revisar», quien lo subió podría publicarlo en otra
-- área aunque el dueño lo hubiera movido a una más cerrada.
CREATE FUNCTION restaurar_documento(doc uuid) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
    DECLARE
        d documentos := bloquear_documento(doc);
    BEGIN
        IF d.id IS NULL THEN
            RETURN 'no_encontrado';
        END IF;
        IF NOT soy_dueno() THEN
            RETURN 'sin_permiso';
        END IF;
        IF d.estado <> 'papelera' THEN
            RETURN 'estado_incorrecto';
        END IF;
        UPDATE documentos SET
            estado = CASE WHEN EXISTS (SELECT FROM documento_areas WHERE documento_id = doc)
                          THEN 'listo' ELSE 'por_revisar' END,
            borrado_en = NULL
        WHERE id = doc;
        RETURN 'hecho';
    END
    $$;

-- El área en la que se publica al subir, o NULL si debe quedar por revisar: la pedida, si
-- quien sube es el dueño o responsable de ella, o la única de la que es responsable si no
-- pidió ninguna. No distingue un área ajena de una que no existe.
CREATE FUNCTION area_para_publicar(pedida uuid) RETURNS uuid
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT CASE WHEN pedida IS NOT NULL AND soy_dueno()
            THEN (SELECT id FROM areas WHERE id = pedida)
            ELSE (
                SELECT (array_agg(area_id))[1] FROM sujeto_areas
                WHERE sujeto_id = sujeto_actual() AND (pedida IS NULL OR area_id = pedida)
                  AND soy_responsable(area_id)
                HAVING count(*) = 1
            )
        END
    $$;

-- El documento que ya tiene ese contenido donde lo pondría esta subida, o nada si hay que
-- crear otro. Cuenta lo publicado en el área de destino o, si no se pidió ninguna y no hay
-- una sola posible, en cualquiera; y lo propio por revisar, si esta subida también quedaría
-- así. Un área pedida de la que no se es parte da lo mismo que una que no existe.
--
-- Primero calcula todo lo que se puede ver y después busca el contenido: así tarda lo mismo
-- haya o no una copia ajena. Con el plan genérico, el trabajo por copia encontrada es
-- recorrer una lista ya hecha.
CREATE FUNCTION documento_repetido(contenido bytea, pedida uuid)
    RETURNS TABLE (documento uuid, publicado boolean)
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    SET plan_cache_mode = force_generic_plan
    AS $$
    DECLARE
        dueno boolean := soy_dueno();
        visibles uuid[] := ARRAY(SELECT docs_visibles());
        destino uuid := area_para_publicar(pedida);
        propia uuid := coalesce(destino, (
            SELECT area_id FROM sujeto_areas
            WHERE sujeto_id = sujeto_actual() AND area_id = pedida
        ));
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

-- Para la ficha del archivo. La aplicación no puede leer la tabla de sujetos.
CREATE FUNCTION mi_nombre() RETURNS text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$ SELECT nombre FROM sujetos WHERE id = sujeto_actual() $$;

GRANT EXECUTE ON FUNCTION
    confirmar_documento(uuid, uuid[]), cambiar_areas_documento(uuid, uuid[]), a_papelera(uuid),
    restaurar_documento(uuid), area_para_publicar(uuid), documento_repetido(bytea, uuid),
    mi_nombre()
    TO cerebro_app;
