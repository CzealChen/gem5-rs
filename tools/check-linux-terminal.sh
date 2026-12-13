#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$root"
bash tools/run-linux.sh shell --live
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
bash tools/install-wheel.sh "$work" --release --offline
cp tests/e2e/linux_loader.py "$work"
mkdir "$work/tools"
cp tools/linux.py "$work/tools/"
py=$(command -v python)
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
"$py" -E -s "$work/linux_loader.py" "$root/target/linux/reference" "$@"
