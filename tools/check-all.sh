#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/gem5rs-mvp.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
work=$(cd -- "$work" && pwd -P)
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH

cd "$root"
cargo fmt --all -- --check
cargo clippy --locked --all-features --all-targets -- -D warnings
cargo nextest run --locked --all-features --all-targets
cargo test --locked --all-features --doc
ruff check python tests tools workloads
ruff format --check python tests tools workloads
mypy --strict -m tools.spike_trace -m workloads.test_spike_trace
mypy --strict -m tools.linux -m tests.e2e.linux_acceptance -m tests.e2e.workflows
python -m tests.e2e.linux_acceptance
py="${VIRTUAL_ENV:?Run inside devenv shell}/bin/python"
bash tools/install-wheel.sh "$work"

cd "$work"
# The scripts and mypy resolve the wheel from their own working directory.
cp -- "$root"/tests/typing/{check.py,valid.py,connections.py.case} .
cp -- "$root"/tests/e2e/*.py "$root/tools/spike_trace.py" "$root/tools/am_benchmark.py" "$root/tools/check_am_baseline.py" .
cp -- "$root/tools/config_defaults.py" .
mkdir tools
cp -- "$root"/tools/{linux,dma_tree}.py tools/
printf '[mypy]\n' > mypy.ini
mypy --strict --python-executable "$py" -p gem5rs
mypy --strict --python-executable "$py" check.py installed.py concurrency.py configuration_defaults.py config_defaults.py native_dram.py traffic.py pipeline.py bare_metal.py dma.py p6_dma.py linux_loader.py platform_config.py spike_trace.py reports.py am_benchmark.py check_am_baseline.py
export GEM5RS_REPO_ROOT="$root"
"$py" -E -s reports.py
"$py" -E -s concurrency.py
"$py" -E -s configuration_defaults.py
"$py" -E -s config_defaults.py --check "$root/python/gem5rs/_defaults.py"
"$py" -E -s pipeline.py
"$py" -E -s installed.py
"$py" -E -s check.py --python-executable "$py"
"$py" -E -s native_dram.py
"$py" -E -s traffic.py
"$py" -E -s platform_config.py

bash "$root/workloads/build.sh" "$work/elf"
(cd "$root" && GEM5RS_ELF_DIR="$work/elf" "$py" -E -s -m unittest workloads.test_spike_trace)
"$py" -E -s bare_metal.py "$work/elf"
"$py" -E -s dma.py "$root/target/am-results/dma/bare-metal.json"
