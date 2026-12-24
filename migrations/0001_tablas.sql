-- Tablas e índices. Los permisos van en 0002.

CREATE FUNCTION sin_acentos(text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    AS $$ SELECT public.unaccent('public.unaccent', $1) $$;

-- Quién es quién

CREATE TABLE areas (
    id            uuid PRIMARY KEY,
    nombre        text NOT NULL UNIQUE,
    restringida   boolean NOT NULL DEFAULT false,
    solo_ia_local boolean NOT NULL DEFAULT false
);

CREATE TABLE sujetos (
    id       uuid PRIMARY KEY,
    tipo     text NOT NULL CHECK (tipo IN ('persona', 'ia')),
    nombre   text NOT NULL,
    es_dueno boolean NOT NULL DEFAULT false,
    externo  boolean NOT NULL DEFAULT true,
    CHECK (tipo = 'ia' OR NOT externo),
    CHECK (tipo = 'persona' OR NOT es_dueno)
);

CREATE TABLE sujeto_areas (
    sujeto_id uuid NOT NULL REFERENCES sujetos,
    area_id   uuid NOT NULL REFERENCES areas,
    rol       text NOT NULL CHECK (rol IN ('responsable', 'lector')),
    PRIMARY KEY (sujeto_id, area_id)
);

CREATE TABLE tokens (
    id          uuid PRIMARY KEY,
    sujeto_id   uuid NOT NULL REFERENCES sujetos,
    hash        bytea NOT NULL UNIQUE,
    vence       timestamptz NOT NULL,
    revocado    boolean NOT NULL DEFAULT false,
    puede_subir boolean NOT NULL DEFAULT false
);

-- Contenido

CREATE TABLE documentos (
    id         uuid PRIMARY KEY,
    titulo     text NOT NULL,
    clase      text NOT NULL CHECK (clase IN ('archivo', 'tabla_sql', 'hoja')),
    estado     text NOT NULL DEFAULT 'por_revisar'
               CHECK (estado IN ('por_revisar', 'listo', 'papelera')),
    subido_por uuid NOT NULL REFERENCES sujetos,
    creado     timestamptz NOT NULL DEFAULT now(),
    borrado_en timestamptz
);
CREATE INDEX ON documentos (subido_por) WHERE estado = 'por_revisar';

CREATE TABLE documento_areas (
    documento_id uuid NOT NULL REFERENCES documentos,
    area_id      uuid NOT NULL REFERENCES areas,
    PRIMARY KEY (documento_id, area_id)
);
CREATE INDEX ON documento_areas (area_id, documento_id);

CREATE TABLE versiones (
    id            uuid PRIMARY KEY,
    documento_id  uuid NOT NULL REFERENCES documentos,
    numero        integer NOT NULL,
    huella        bytea NOT NULL,
    tipo_mime     text NOT NULL,
    tamano        bigint NOT NULL,
    ruta_relativa text NOT NULL,
    lectura       text NOT NULL DEFAULT 'pendiente'
                  CHECK (lectura IN ('pendiente', 'leyendo', 'lista', 'error')),
    error         text,
    vigente       boolean NOT NULL,
    UNIQUE (documento_id, numero),
    UNIQUE (id, documento_id)
);
CREATE UNIQUE INDEX ON versiones (documento_id) WHERE vigente;
-- No es única: el error de duplicado revelaría que otra área ya tiene el archivo.
CREATE INDEX ON versiones (huella);

CREATE TABLE fragmentos (
    id           uuid PRIMARY KEY,
    version_id   uuid NOT NULL,
    documento_id uuid NOT NULL,
    orden        integer NOT NULL,
    ubicacion    jsonb NOT NULL,
    texto        text NOT NULL,
    tsv          tsvector NOT NULL GENERATED ALWAYS AS (
                     to_tsvector('spanish', texto)
                     || to_tsvector('spanish', sin_acentos(texto))
                 ) STORED,
    UNIQUE (id, documento_id),
    -- documento_id no cambia qué se repite, porque la versión ya lo determina. Sin él,
    -- el error de duplicado revelaría qué tiene una versión ajena.
    UNIQUE (version_id, orden, documento_id),
    FOREIGN KEY (version_id, documento_id) REFERENCES versiones (id, documento_id)
);
CREATE INDEX ON fragmentos (documento_id);
CREATE INDEX ON fragmentos USING gin (tsv);

-- Grafo

-- Sin nombre: se toma de una mención que quien pregunta pueda ver.
CREATE TABLE nodos (
    id      uuid PRIMARY KEY,
    tipo    text NOT NULL,
    unido_a uuid REFERENCES nodos
);

CREATE TABLE nodo_identificadores (
    nodo_id uuid NOT NULL REFERENCES nodos,
    clase   text NOT NULL,
    valor   text NOT NULL,
    PRIMARY KEY (clase, valor)
);

CREATE TABLE menciones (
    nodo_id      uuid NOT NULL REFERENCES nodos,
    fragmento_id uuid NOT NULL,
    documento_id uuid NOT NULL,
    nombre_visto text NOT NULL,
    -- documento_id, por lo mismo que en fragmentos. Igual en pruebas.
    PRIMARY KEY (nodo_id, fragmento_id, nombre_visto, documento_id),
    FOREIGN KEY (fragmento_id, documento_id) REFERENCES fragmentos (id, documento_id)
);
CREATE INDEX ON menciones (fragmento_id);

CREATE TABLE conexiones (
    id      uuid PRIMARY KEY,
    origen  uuid NOT NULL REFERENCES nodos,
    destino uuid NOT NULL REFERENCES nodos,
    tipo    text NOT NULL,
    UNIQUE (origen, destino, tipo)
);
CREATE INDEX ON conexiones (destino);

CREATE TABLE pruebas (
    conexion_id  uuid NOT NULL REFERENCES conexiones,
    fragmento_id uuid NOT NULL,
    documento_id uuid NOT NULL,
    metodo       text NOT NULL CHECK (metodo IN ('regla', 'ia')),
    PRIMARY KEY (conexion_id, fragmento_id, metodo, documento_id),
    FOREIGN KEY (fragmento_id, documento_id) REFERENCES fragmentos (id, documento_id)
);
CREATE INDEX ON pruebas (fragmento_id);

-- Registro

CREATE TABLE auditoria (
    id        uuid PRIMARY KEY,
    sujeto_id uuid REFERENCES sujetos,
    accion    text NOT NULL,
    resultado text NOT NULL,
    detalle   jsonb,
    momento   timestamptz NOT NULL DEFAULT now()
);
