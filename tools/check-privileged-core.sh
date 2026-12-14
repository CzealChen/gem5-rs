#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$root"
case "${1:-}" in
    ma|privilege|sv39) probe=$1 ;;
    *) echo "usage: $0 ma|privilege|sv39" >&2; exit 2 ;;
esac
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cargo run --quiet --offline --locked --bin m5-stubs > "$work/m5.S"
link_options=()
if [[ $probe == sv39 ]]; then link_options+=(-Wl,--defsym,probe_ram_bytes=65536); fi
riscv64-none-elf-gcc -march="$(< workloads/linux/isa)" -mabi=lp64 -mno-relax \
    -nostdlib -nostartfiles -static -Wl,--no-relax,--build-id=none "${link_options[@]}" -T workloads/link.ld \
    "workloads/p6_$probe.S" "$work/m5.S" -o "$work/probe.elf"
bash tools/build-spike-adapter.sh
py=$(command -v python)
bash tools/install-wheel.sh "$work" --release --offline
cp tools/am_benchmark.py tests/e2e/{privileged_core,checkpoint_steps}.py "$work/"
cd "$work"
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
export GEM5RS_REPO_ROOT="$root"
mypy --strict --python-executable "$py" -p gem5rs
mypy --strict --python-executable "$py" privileged_core.py
"$py" -E -s privileged_core.py probe.elf "$probe"
