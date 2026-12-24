#!/usr/bin/env bash
# Corre las pruebas en Ubuntu 24.04, desde Linux o Git Bash.
#
#   bash scripts/probar-ubuntu.sh [argumentos de cargo test]
#
# La primera vez tarda porque compila todo. Lo compilado queda en los volúmenes
# cerebro_pruebas_*; para recuperar ese espacio, bórralos con «docker volume rm».
set -euo pipefail

# Git Bash convertiría rutas del contenedor como /codigo en rutas de Windows.
export MSYS_NO_PATHCONV=1
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# Docker para Windows necesita la ruta con unidad; «pwd -W» solo existe en Git Bash.
raiz=$(pwd -W 2>/dev/null || pwd)

base=$(docker compose ps --quiet --status running db-pruebas)
if [[ -z $base ]]; then
    echo "La base no está encendida. Ejecuta: docker compose up -d --wait db-pruebas" >&2
    exit 1
fi
red=$(docker inspect --format '{{range $red, $_ := .NetworkSettings.Networks}}{{println $red}}{{end}}' "$base" | head -n 1)

docker build --quiet --tag cerebro-pruebas:ubuntu-24.04 - >/dev/null <<'IMAGEN'
FROM ubuntu:24.04
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*
IMAGEN

docker run --rm --init --cpus 4 --network "$red" \
    --volume "$raiz:/codigo:ro" \
    --volume cerebro_pruebas_target:/target \
    --volume cerebro_pruebas_cargo:/cargo \
    --volume cerebro_pruebas_rustup:/rustup \
    --env CARGO_TARGET_DIR=/target \
    --env CARGO_HOME=/cargo \
    --env RUSTUP_HOME=/rustup \
    --env CARGO_BUILD_JOBS=4 \
    --env CEREBRO_PRUEBAS_SERVIDOR=db-pruebas \
    --env CEREBRO_PRUEBAS_PUERTO=5432 \
    --workdir /codigo \
    cerebro-pruebas:ubuntu-24.04 \
    bash -euo pipefail -c '
        export PATH="$CARGO_HOME/bin:$PATH"
        if ! command -v cargo >/dev/null; then
            curl --proto "=https" --tlsv1.2 -fsSL https://sh.rustup.rs -o /tmp/rustup.sh
            sh /tmp/rustup.sh -y --quiet --no-modify-path --default-toolchain none
        fi
        # Instala, si falta, la versión de rust-toolchain.toml.
        exec cargo test --locked "$@"
    ' cargo-test "$@"
