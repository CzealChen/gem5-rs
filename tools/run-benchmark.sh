#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
maturin develop --release --locked
python tools/benchmark.py "$@"
