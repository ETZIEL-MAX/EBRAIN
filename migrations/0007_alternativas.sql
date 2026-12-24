-- `interpretar_consulta` como en 0005, pero con más de 8 alternativas distintas falla con el
-- código CB002: cada una cuesta otra pasada por el índice. No cuentan las repetidas ni las que
-- no buscan nada. Conserva sus concesiones.
CREATE OR REPLACE FUNCTION interpretar_consulta(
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
                    IF cardinality(vistas) > 8 THEN
                        RAISE 'demasiadas alternativas' USING ERRCODE = 'CB002';
                    END IF;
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
