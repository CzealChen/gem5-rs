#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
images=${1:?expected frozen image directory}
output=${2:?expected ELF path}
read -r base_hi base_lo _ _ < <(fdtget -tx "$images/platform.dtb" ram reg)
offset=$(od -An -j8 -N8 -tu8 --endian=little "$images/Image")
entry=$(( (16#$base_hi << 32 | 16#$base_lo) + offset ))
riscv64-none-elf-gcc -march="$(<"$root/workloads/linux/isa")" -mabi=lp64 -mno-relax \
    -nostdlib -nostartfiles -static -Wl,--no-relax,--build-id=none,--defsym,payload_entry="$entry" \
    -T "$root/workloads/linux/supervisor.ld" "${3:-$root/workloads/linux/supervisor.S}" "${@:4}" -o "$output"
