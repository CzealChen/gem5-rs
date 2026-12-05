#!/usr/bin/env bash
set -euo pipefail
work=${1:?expected an isolated package directory}
py=$(command -v python)
maturin build --release --locked --offline --interpreter "$py" --out "$work/dist"
uv pip install --python "$py" --target "$work" --no-index --no-deps "$work"/dist/*.whl
