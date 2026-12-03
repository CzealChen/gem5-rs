#!/usr/bin/env bash
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/gem5rs-p5.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
cd "$root"
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
py=$(command -v python)
cargo fmt --all -- --check
cargo clippy --locked --offline --all-features --all-targets -- -D warnings
cargo test --locked --offline --lib cpu::
cargo test --locked --offline --lib board::tests::
cargo test --locked --offline --lib riscv::
ruff check python tools/{am_benchmark,p5_experiments,p5_search}.py tests/e2e/{p4,p5,pipeline}.py
ruff format --check python tools/{am_benchmark,p5_experiments,p5_search}.py tests/e2e/{p4,p5,pipeline}.py
maturin build --release --offline --locked --interpreter "$py" --out "$work/dist"
uv pip install --python "$py" --target "$work" --no-index --no-deps "$work"/dist/*.whl
bash workloads/build.sh "$work/elf"
cp tests/e2e/{p4,p5,pipeline,bare_metal}.py tools/{am_benchmark,spike_trace,check_p2_baseline,p3_experiments,p5_experiments,p5_search}.py "$work/"
cd "$work"
export GEM5RS_REPO_ROOT="$root"
mypy --strict -p gem5rs
mypy --strict p5.py pipeline.py p5_experiments.py p5_search.py
"$py" -E -s -c 'from pathlib import Path; from p4 import probes; probes(Path("elf"))'
"$py" -E -s p5.py "$work/elf"
"$py" -E -s pipeline.py
