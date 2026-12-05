#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in supervisor|linux|shell) ;; *) exit 2 ;; esac
images=target/linux/reference
out=target/linux/system
mkdir -p "$out"
if [[ ! -f $images/SHA256SUMS ]]; then bash tools/check-linux-reference.sh; fi
(cd "$images" && sha256sum -c ../../../workloads/linux/reference.sha256)
cargo build --release --locked --offline --bin linux-boot
if [[ $1 == supervisor ]]; then
    bash tools/build-supervisor.sh "$images" "$out/supervisor.elf"
fi
python -m tests.e2e.linux_acceptance
case_name=$1
shift
python tools/linux.py "$case_name" --images "$images" --out "$out" "$@"
