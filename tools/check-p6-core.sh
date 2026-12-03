#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$root"
case "${1:-}" in
    ma|privilege) probe=$1 ;;
    *) echo "usage: $0 ma|privilege" >&2; exit 2 ;;
esac
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cargo run --quiet --offline --locked --bin m5-stubs > "$work/m5.S"
riscv64-none-elf-gcc -march="$(< workloads/p6/isa)" -mabi=lp64 -mno-relax \
    -nostdlib -nostartfiles -static -Wl,--no-relax,--build-id=none -T workloads/link.ld \
    "workloads/p6_$probe.S" "$work/m5.S" -o "$work/probe.elf"
bash tools/build-spike-adapter.sh
py=$(command -v python)
maturin build --release --locked --offline --interpreter "$py" --out "$work/dist"
uv pip install --python "$py" --target "$work" --no-index --no-deps "$work"/dist/*.whl
cp tools/am_benchmark.py tests/e2e/p6_core.py "$work/"
cd "$work"
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
export GEM5RS_REPO_ROOT="$root"
mypy --strict --python-executable "$py" -p gem5rs
mypy --strict --python-executable "$py" p6_core.py
"$py" -E -s p6_core.py probe.elf "$probe"
