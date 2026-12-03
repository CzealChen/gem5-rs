#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
root=$(cd "$(dirname "$0")/.." && pwd -P)
out=$(realpath -m "${1:-$root/target/p6/reference}")
qemu=qemu-system-riscv64
"$qemu" --version | grep -F 'QEMU emulator version 8.2.2 '
mkdir -p "$out"
cd "$out"
exec 8>.boot.lock
flock 8
if ! bash "$root/workloads/p6/build.sh" "$out" >build.log 2>&1; then
    tail -50 build.log >&2
    exit 1
fi
sha256sum -c "$root/workloads/p6/reference.sha256"
read -r _ _ _ size < <(fdtget -tx platform.dtb ram reg)
machine=(-M virt -m "$((16#$size / 1048576))M" -smp 1)
cpu=rv64,c=false,d=false,f=false,h=false,v=false,debug=false,zfa=false,zba=false,zbb=false,zbc=false,zbs=false,zicbom=false,zicboz=false,sstc=false,zawrs=false,zihintntl=false,zihintpause=false,zihpm=false,sv48=false,sv57=false
common=(-cpu "$cpu" -nodefaults -display none -monitor none)
"$qemu" "${machine[@]}" "${common[@]}" -machine dumpdtb=hardware.dtb -serial none
isa=$(<"$root/workloads/p6/isa")
[[ $(fdtget hardware.dtb /cpus/cpu@0 riscv,isa) == "${isa}_svadu" ]]
[[ $(fdtget hardware.dtb /cpus/cpu@0 mmu-type) == "$(fdtget platform.dtb /cpus/cpu@0 mmu-type)" ]]
timeout --kill-after=2s 30s "$qemu" "${machine[@]}" "${common[@]}" \
    -serial stdio -no-reboot -icount shift=0,sleep=off -seed 1 \
    -dtb platform.dtb -bios fw_jump.bin -kernel Image -d int -D traps.log \
    </dev/null >boot.log 2>&1
tr -d '\r' <boot.log >serial.log
awk '
    /Kernel panic|P6-INIT: FAIL/ { failed = 1 }
    /^OpenSBI v1\.6$/ && step == 0 { step++ }
    /^Linux version 6\.12\.1 / && step == 1 { step++ }
    /^Run \/init as init process$/ && step == 2 { step++ }
    /^P6-INIT: START$/ && step == 3 { step++ }
    /^P6-INIT: BUSYBOX$/ && step == 4 { step++ }
    /^P6-INIT: PASS$/ && step == 5 { step++ }
    /^reboot: Power down$/ && step == 6 { step++ }
    END { exit (failed || step != 7) }
' serial.log
for trap in supervisor_ecall user_ecall exec_page_fault load_page_fault store_page_fault m_timer s_timer s_external; do
    grep -qw "$trap" traps.log
done
cat SHA256SUMS
tail -5 serial.log
