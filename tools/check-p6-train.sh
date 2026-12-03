#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$root"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
py=$(command -v python)
bash tools/install-p6-wheel.sh "$work"
cp tools/{p5_experiments,p3_experiments,am_benchmark,check_p2_baseline}.py "$work/"
unset PYTHONPATH PYTHONHOME MYPYPATH
export GEM5RS_REPO_ROOT="$root"
"$py" tools/p6_system.py train --p5-runner "$work/p5_experiments.py"
