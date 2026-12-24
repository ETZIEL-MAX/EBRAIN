# La primera fase compila; la segunda solo lleva el programa.
FROM ubuntu:24.04 AS compilar
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*
ENV PATH="/root/.cargo/bin:$PATH"
WORKDIR /codigo
# La versión de Rust es la de rust-toolchain.toml.
COPY rust-toolchain.toml ./
RUN curl --proto "=https" --tlsv1.2 -fsSL https://sh.rustup.rs -o /tmp/rustup.sh \
    && sh /tmp/rustup.sh -y --quiet --no-modify-path --default-toolchain none \
    && rustup toolchain install
COPY Cargo.toml Cargo.lock build.rs ./
COPY migrations ./migrations
COPY src ./src
RUN --mount=type=cache,target=/root/.cargo/registry \
    --mount=type=cache,target=/codigo/target \
    cargo build --locked --release && cp target/release/cerebro /cerebro

FROM ubuntu:24.04
RUN useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin cerebro \
    && install --directory --owner cerebro --mode 700 /datos
COPY --from=compilar /cerebro /usr/local/bin/cerebro
USER cerebro
# Escucha en toda la red del contenedor; hacia fuera, solo lo que publique Compose.
ENV CEREBRO_ESCUCHA=0.0.0.0:8090 CEREBRO_DATOS=/datos
VOLUME /datos
EXPOSE 8090
CMD ["cerebro", "servir"]
