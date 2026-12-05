#!/usr/bin/env bash
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/gem5rs-prediction.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
cd "$root"
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
py=$(command -v python)
cargo fmt --all -- --check
cargo clippy --locked --offline --all-features --all-targets -- -D warnings
cargo test --locked --offline --lib cpu::
cargo test --locked --offline --lib board::tests::
cargo test --locked --offline --lib riscv::
ruff check python tools/{am_benchmark,benchmark,pipeline_search}.py tests/e2e/{pipeline_timing,pipeline_prediction,pipeline}.py
ruff format --check python tools/{am_benchmark,benchmark,pipeline_search}.py tests/e2e/{pipeline_timing,pipeline_prediction,pipeline}.py
maturin build --release --offline --locked --interpreter "$py" --out "$work/dist"
uv pip install --python "$py" --target "$work" --no-index --no-deps "$work"/dist/*.whl
bash workloads/build.sh "$work/elf"
cp tests/e2e/{pipeline_timing,pipeline_prediction,pipeline,bare_metal}.py tools/{am_benchmark,spike_trace,check_am_baseline,memory_experiments,benchmark,pipeline_search}.py "$work/"
cd "$work"
export GEM5RS_REPO_ROOT="$root"
mypy --strict -p gem5rs
mypy --strict pipeline_prediction.py pipeline.py benchmark.py pipeline_search.py
"$py" -E -s -c 'from pathlib import Path; from pipeline_timing import probes; probes(Path("elf"))'
"$py" -E -s pipeline_prediction.py "$work/elf"
"$py" -E -s pipeline.py
