#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
maturin develop --release --locked
PYTHONPATH=tools python tests/e2e/memory_resources.py
