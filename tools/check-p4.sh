#!/usr/bin/env bash
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/gem5rs-p4.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
cd "$root"
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
py=$(command -v python)
cargo fmt --all -- --check
cargo clippy --locked --all-features --all-targets -- -D warnings
cargo test --locked --lib board::tests::
cargo test --locked --lib memory::system::instructions
cargo test --locked --lib cpu::
cargo test --locked --lib riscv::
cargo test --locked --test memory_transactions
ruff check python tools/am_benchmark.py tools/spike_trace.py tests/e2e/{p4,bare_metal}.py
ruff format --check python tools/am_benchmark.py tools/spike_trace.py tests/e2e/{p4,bare_metal}.py
maturin build --release --locked --interpreter "$py" --out "$work/dist"
uv pip install --python "$py" --target "$work" --no-index --no-deps "$work"/dist/*.whl
bash workloads/build.sh "$work/elf"
cp tests/e2e/{p4,bare_metal}.py tools/{am_benchmark,spike_trace,check_p2_baseline,p3_experiments}.py "$work/"
cd "$work"
export GEM5RS_REPO_ROOT="$root"
mypy --strict -p gem5rs
mypy --strict p4.py bare_metal.py am_benchmark.py spike_trace.py
"$py" -E -s bare_metal.py "$work/elf"
"$py" -E -s p4.py "$work/elf"
