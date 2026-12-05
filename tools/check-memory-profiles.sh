#!/usr/bin/env bash
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/gem5rs-memory.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
work=$(cd "$work" && pwd -P)
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
cd "$root"
ruff check tools/memory_experiments.py tests/e2e/memory_profiles.py
ruff format --check tools/memory_experiments.py tests/e2e/memory_profiles.py
py="${VIRTUAL_ENV:?Run inside devenv shell}/bin/python"
maturin build --release --locked --interpreter "$py" --out "$work/dist"
wheels=("$work"/dist/*.whl)
[[ ${#wheels[@]} == 1 ]]
uv pip install --python "$py" --target "$work" --no-index --no-deps "${wheels[0]}"
cp tools/am_benchmark.py tools/check_am_baseline.py tools/memory_experiments.py tests/e2e/memory_profiles.py "$work/"
cd "$work"
printf '[mypy]\n' > mypy.ini
mypy --strict --python-executable "$py" -p gem5rs
mypy --strict --python-executable "$py" am_benchmark.py memory_experiments.py memory_profiles.py
export GEM5RS_REPO_ROOT="$root"
"$py" -E -s memory_profiles.py
"$py" -E -s memory_experiments.py "$@"
