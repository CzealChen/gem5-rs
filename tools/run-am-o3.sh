#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(uname -s) != Linux ]]; then
    printf '%s\n' "当前平台不运行 Linux 专用的官方 gem5 O3 对照。"
    exit 0
fi

devenv --profile gem5 shell -- bash -eu <<'O3'
for input in test train; do
    out="target/am-reference/o3-50-$input"
    mkdir -p "$out"
    gem5 -d "$out" tools/reference/am_core.py o3 50 --input "$input" >"$out/log" 2>&1
done
O3
