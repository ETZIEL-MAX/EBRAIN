-- De quién es un token. El lector no puede leer la tabla: solo preguntar por una
-- huella que ya conoce, y no recibe nada si el token venció o fue revocado.

CREATE FUNCTION sesion_de_token(huella bytea)
    RETURNS TABLE (sujeto uuid, token uuid, tipo text, puede_subir boolean)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
        SELECT s.id, t.id, s.tipo, t.puede_subir
        FROM tokens t JOIN sujetos s ON s.id = t.sujeto_id
        WHERE t.hash = huella AND NOT t.revocado AND t.vence > now()
    $$;

GRANT EXECUTE ON FUNCTION sesion_de_token(bytea) TO cerebro_lector;
