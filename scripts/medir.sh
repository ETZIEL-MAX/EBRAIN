#!/usr/bin/env bash
# Memoria del cerebro y de su base tras 30 segundos en reposo. La meta es menos de 500 MB.
#
#   bash scripts/medir.sh
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

contenedores=$(docker compose ps --quiet --status running db cerebro)
if [[ $(wc -w <<<"$contenedores") -ne 2 ]]; then
    echo "Falta encender el cerebro. Ejecuta: docker compose up -d --wait" >&2
    exit 1
fi
sleep 30
# shellcheck disable=SC2086
docker stats --no-stream --format '{{.Name}} {{.MemUsage}}' $contenedores | awk '
    {
        valor = $2 + 0
        if ($2 ~ /GiB/) valor *= 1024
        if ($2 ~ /KiB/) valor /= 1024
        valor *= 1.048576
        printf "%-28s %6.0f MB\n", $1, valor
        total += valor
    }
    END {
        printf "%-28s %6.0f MB\n", "Total", total
        exit total >= 500
    }'
