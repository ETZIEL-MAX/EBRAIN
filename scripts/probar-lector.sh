#!/usr/bin/env bash
# Corre las pruebas del lector de archivos en Ubuntu 24.04, desde Linux o Git Bash.
#
#   bash scripts/probar-lector.sh [argumentos de cargo test]
#
# Van aparte porque la primera vez tarda varios minutos. Lo compilado queda en el volumen
# cerebro_pruebas_lector.
set -euo pipefail

export MSYS_NO_PATHCONV=1
cd "$(dirname "${BASH_SOURCE[0]}")/.."
raiz=$(pwd -W 2>/dev/null || pwd)

docker build --quiet --tag cerebro-pruebas:ubuntu-24.04 - >/dev/null <<'IMAGEN'
FROM ubuntu:24.04
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*
IMAGEN

docker run --rm --init --cpus 4 \
    --volume "$raiz:/codigo:ro" \
    --volume cerebro_pruebas_lector:/target \
    --volume cerebro_pruebas_cargo:/cargo \
    --volume cerebro_pruebas_rustup:/rustup \
    --env CARGO_TARGET_DIR=/target \
    --env CARGO_HOME=/cargo \
    --env RUSTUP_HOME=/rustup \
    --env CARGO_BUILD_JOBS=4 \
    --workdir /codigo/lector \
    cerebro-pruebas:ubuntu-24.04 \
    bash -euo pipefail -c '
        export PATH="$CARGO_HOME/bin:$PATH"
        if ! command -v cargo >/dev/null; then
            curl --proto "=https" --tlsv1.2 -fsSL https://sh.rustup.rs -o /tmp/rustup.sh
            sh /tmp/rustup.sh -y --quiet --no-modify-path --default-toolchain none
        fi
        rustup toolchain install
        cargo test --locked --features ensayo "$@"
    ' -- "$@"
