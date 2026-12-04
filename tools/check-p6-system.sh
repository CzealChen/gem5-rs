#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in supervisor|linux|performance) ;; *) exit 2 ;; esac
images=target/linux/reference
out=target/linux/system
mkdir -p "$out"
if [[ ! -f $images/SHA256SUMS ]]; then bash tools/check-p6-boot.sh; fi
(cd "$images" && sha256sum -c ../../../workloads/linux/reference.sha256)
cargo build --release --locked --offline --bin p6-boot
if [[ $1 == supervisor ]]; then
    bash tools/build-p6-supervisor.sh "$images" "$out/supervisor.elf"
fi
python -m tests.e2e.p6_acceptance
python tools/p6_system.py "$1" --images "$images" --out "$out"
