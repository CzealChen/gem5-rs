#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in supervisor|linux|shell) ;; *) exit 2 ;; esac
images=target/linux/reference
if [[ ! -f $images/SHA256SUMS ]]; then bash tools/check-linux-reference.sh; fi
(cd "$images" && sha256sum -c ../../../workloads/linux/reference.sha256)
cargo build --release --locked --offline --bin linux-boot
python -m tests.e2e.linux_acceptance
python tools/linux.py --images "$images" "$@"
