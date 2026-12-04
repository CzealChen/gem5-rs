#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$root"
config="$root/target/linux/system/shell.config.json"
if [[ ! -s $config ]]; then just check-p6-linux; fi
cargo build --release --locked --offline --bin p6-boot
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
bash tools/install-p6-wheel.sh "$work"
cp tests/e2e/{p6_loader,p6_stdio}.py "$work"
py=$(command -v python)
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
"$py" -E -s "$work/p6_loader.py" "$root/target/linux/reference"
"$py" -E -s "$work/p6_stdio.py" "$root/target/release/p6-boot" "$config" "$root/target/linux/system/terminal.json"
