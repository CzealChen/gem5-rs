#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$root"
config="$root/target/linux/system/shell.config.json"
if [[ ! -s $config ]]; then bash tools/run-linux.sh shell; fi
cargo build --release --locked --offline --bin linux-boot
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
bash tools/install-wheel.sh "$work" --release --offline
cp tests/e2e/{linux_loader,linux_terminal}.py "$work"
py=$(command -v python)
unset PYTHONPATH PYTHONHOME PYTHONOPTIMIZE MYPYPATH
"$py" -E -s "$work/linux_loader.py" "$root/target/linux/reference"
"$py" -E -s "$work/linux_terminal.py" "$root/target/release/linux-boot" "$config" "$root/target/linux/system/terminal.json"
