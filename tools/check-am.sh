#!/usr/bin/env bash
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/gem5rs-am.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
work=$(cd "$work" && pwd -P)
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
cd "$root"
bash tools/build-spike-adapter.sh
py="${VIRTUAL_ENV:?Run inside devenv shell}/bin/python"
maturin build --release --locked --interpreter "$py" --out "$work/dist"
wheels=("$work"/dist/*.whl)
[[ ${#wheels[@]} == 1 ]]
uv pip install --python "$py" --target "$work" --no-index --no-deps "${wheels[0]}"
cp tools/am_benchmark.py tools/memory_experiments.py tools/benchmark.py tools/check_am_baseline.py tests/e2e/am.py tests/e2e/frozen_am.py tests/e2e/experiments.py tests/e2e/performance_profile.py "$work/"
cd "$work"
printf '[mypy]\n' > mypy.ini
mypy --strict --python-executable "$py" -p gem5rs
mypy --strict --python-executable "$py" am_benchmark.py memory_experiments.py benchmark.py am.py frozen_am.py experiments.py performance_profile.py check_am_baseline.py
export GEM5RS_REPO_ROOT="$root"
"$py" -E -s am_benchmark.py --elf "$root/tests/baselines/p2/microbench-test.elf" --output "$work/default-am.json"
"$py" -E -s benchmark.py --input test --elf "$root/tests/baselines/p2/microbench-test.elf" --warmups 0 --repeats 1 --output "$work/default-microbench.json"
"$py" -E -s performance_profile.py --am "$work/default-am.json" --microbench "$work/default-microbench.json"
"$py" -E -s experiments.py
"$py" -E -s am_benchmark.py --profile reference --elf "$root/tests/baselines/p2/microbench-test.elf" --cpu blocking --cpu-period 1000 --ram-latency 1000 --cache none --difftest --output "$root/target/am-results/acceptance.json"
"$py" -E -s check_am_baseline.py "$root/tests/baselines/p2/microbench-test.json" "$root/target/am-results/acceptance.json"
