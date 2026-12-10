#!/usr/bin/env bash
set -euo pipefail

work=$(cd -- "${1:?expected an isolated package directory}" && pwd -P)
shift
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
py="${VIRTUAL_ENV:?Run inside devenv shell}/bin/python"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/wheel"
if [[ $(uname -s) == Linux ]]; then
    maturin build --locked --interpreter "$py" --auditwheel skip --out "$work/raw-wheel" "$@"
    auditwheel repair --wheel-dir "$work/dist" "$work"/raw-wheel/*.whl
else
    maturin build --locked --interpreter "$py" --out "$work/dist" "$@"
fi

wheels=("$work"/dist/*.whl)
if ! [[ ${#wheels[@]} == 1 && -f ${wheels[0]} ]]; then
    printf 'Expected one gem5rs wheel in %s/dist
' "$work" >&2
    exit 1
fi
uv pip install --python "$py" --target "$work" --no-index --no-deps "${wheels[0]}"
