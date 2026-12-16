#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
here=$(cd "$(dirname "$0")" && pwd -P)
out=$(python -c 'import os, sys; print(os.path.abspath(sys.argv[1]))' "${1:?expected an output directory}")
cache=$(python -c 'import os, sys; print(os.path.abspath(sys.argv[1]))' "${LINUX_BUILD:-${XDG_CACHE_HOME:-$HOME/.cache}/gem5rs/linux}")
mkdir -p "$cache/downloads" "$out"
exec 9>"$cache/build.lock"
flock 9

case ${2:-} in
    "") variant= ;;
    --dma) variant=-dma ;;
    --block) variant=-block ;;
    *) echo "usage: $0 output [--dma|--block]" >&2; exit 2 ;;
esac

packages=()
while read -r component digest url; do
    archive="$cache/downloads/$digest"
    if [[ ! -f $archive ]]; then
        curl -fLsS --retry 3 "$url" -o "$archive.part"
        echo "$digest  $archive.part" | sha256sum -c -
        mv "$archive.part" "$archive"
    else
        echo "$digest  $archive" | sha256sum -c -
    fi
    case "$component" in
        linux|opensbi|zig)
            source="$cache/$digest"
            if [[ $component == linux && $variant == -dma ]]; then
                source+="$variant"
            elif [[ $component == opensbi ]]; then
                source+="-$(sha256sum "$here/opensbi-carray.patch" | cut -c1-64)"
            fi
            if [[ ! -d $source ]]; then
                staging=$(mktemp -d "$cache/.source.XXXXXXXX")
                tar -xf "$archive" --strip-components=1 -C "$staging"
                if [[ $component == linux && $variant == -dma ]]; then
                    printf '\nobj-y += gem5rs_dma.o\n' >> "$staging/drivers/misc/Makefile"
                elif [[ $component == opensbi ]]; then
                    patch -d "$staging" -p1 < "$here/opensbi-carray.patch"
                fi
                mv "$staging" "$source"
            fi
            case "$component" in
                linux) linux="$source" ;;
                opensbi) opensbi="$source" ;;
                zig) export ZIG="$source/zig" ;;
            esac
            ;;
        *) packages+=("$archive") ;;
    esac
done < "$here/sources.lock"

toolchain="$cache/toolchain-$(sha256sum "$here/sources.lock" | cut -c1-16)"
if [[ ! -d $toolchain ]]; then
    staging=$(mktemp -d "$cache/.toolchain.XXXXXXXX")
    for package in "${packages[@]}"; do
        dpkg-deb -x "$package" "$staging"
    done
    ln -s riscv64-linux-gnu-gcc-13 "$staging/usr/bin/riscv64-linux-gnu-gcc"
    mv "$staging" "$toolchain"
fi
export PATH="$toolchain/usr/bin:$PATH"
export LD_LIBRARY_PATH="$toolchain/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export CROSS_COMPILE=riscv64-linux-gnu-
export SOURCE_DATE_EPOCH=0 KBUILD_BUILD_TIMESTAMP='1970-01-01 00:00:00 +0000'
export KBUILD_BUILD_USER=gem5rs KBUILD_BUILD_HOST=p6 KBUILD_BUILD_VERSION=1
jobs=${JOBS:-$(nproc)}
build="$cache/build$variant"
mkdir -p "$build/linux"
isa=$(<"$here/isa")
IFS=_ read -r -a parts <<< "$isa"
letters=${parts[0]#rv64}
extensions=()
for ((i = 0; i < ${#letters}; ++i)); do extensions+=("${letters:i:1}"); done
extensions+=("${parts[@]:1}")
zig_cpu=generic_rv64
declare -A allowed
for ext in "${extensions[@]}"; do
    allowed[$ext]=1
    case $ext in
        i|zicntr) ;;
        *) zig_cpu+="+$ext" ;;
    esac
done
if [[ -v allowed[m] ]]; then allowed[zmmul]=1; fi
if [[ -v allowed[a] ]]; then allowed[zaamo]=1; allowed[zalrsc]=1; fi

export LINUX_ROOTFS="$here/rootfs"
export LINUX_USER="$build/user" LINUX_USER_BUILD="${LINUX_USER_BUILD:-$cache/user}"
bash "$here/user/build.sh" "$LINUX_USER" "$zig_cpu"
cc -O2 "$linux/usr/gen_init_cpio.c" -o "$build/gen_init_cpio"
"$build/gen_init_cpio" -t "$SOURCE_DATE_EPOCH" "$here/initramfs.list" > "$build/linux/initramfs.cpio"
{
    printf 'riscv,isa-base = "rv64i";\n'
    printf 'riscv,isa-extensions = '
    printf '"%s", ' "${extensions[@]}"
    printf '"svadu";\n'
} > "$build/isa.dtsi"
dts=platform
config="$here/linux.config"
if [[ $variant == -block ]]; then
    dts=block
    config="$build/block.config"
    grep -vE '^CONFIG_(BLK_DEV_INITRD|INITRAMFS_)' "$here/linux.config" > "$config"
    cat "$here/block.config" >> "$config"
fi
dtc -i "$build" -I dts -O dtb -o "$out/platform.dtb" "$here/$dts.dts"
if [[ $variant == -dma ]]; then
    cp "$here/gem5rs_dma.c" "$linux/drivers/misc/"
    python "$here/../../tools/dma_tree.py" "$out/platform.dtb" "$linux/drivers/misc/gem5rs_dma_abi.h"
fi
kernel=(make -sC "$linux" ARCH=riscv "O=$build/linux")
KCONFIG_ALLCONFIG="$config" "${kernel[@]}" allnoconfig
"${kernel[@]}" -j"$jobs" Image

read -r _ firmware _ _ < <(fdtget -tx "$out/platform.dtb" ram reg)
image="$build/linux/arch/riscv/boot/Image"
offset=$(od -An -j8 -N8 -tu8 --endian=little "$image" | tr -d ' ')
make -sC "$opensbi" -j"$jobs" "O=$build/opensbi" PLATFORM=generic \
    PLATFORM_RISCV_XLEN=64 "PLATFORM_RISCV_ISA=$isa" PLATFORM_RISCV_ABI=lp64 \
    "FW_TEXT_START=0x$firmware" "FW_JUMP_OFFSET=$offset" FW_JUMP_FDT_OFFSET= FW_DYNAMIC= FW_PAYLOAD=
firmware_dir="$build/opensbi/platform/generic/firmware"
for elf in "$firmware_dir/fw_jump.elf" "$build/linux/vmlinux" "$LINUX_USER/bin/linux-selftest" "$LINUX_USER/bin/busybox"; do
    readelf -h "$elf" | grep -Eq 'Flags:[[:space:]]+0x0$'
    printf '%s\n' "${elf##*/}"
    if [[ $elf == */vmlinux ]]; then
        grep -oE -- '-march=[[:alnum:]_]+' "$build/linux/arch/riscv/kernel/.head.o.cmd" | sort -u
    else
        arch=$(readelf -A "$elf" | sed -nE 's/^[[:space:]]*Tag_RISCV_arch: "(.*)"$/\1/p')
        [[ $arch == rv64i* ]] || { echo "$elf lacks RV64I attributes" >&2; exit 1; }
        printf '  Tag_RISCV_arch: "%s"\n' "$arch"
        IFS=_ read -r -a required <<< "$(sed -E 's/[0-9]+p[0-9]+(_|$)/\1/g' <<< "${arch#rv64}")"
        for ext in "${required[@]}"; do
            [[ -v 'allowed[$ext]' ]] || { echo "$elf requires $ext outside $isa" >&2; exit 1; }
        done
    fi
done > "$out/elf-attributes.txt"

cp "$firmware_dir/fw_jump.bin" "$image" "$out/"
if [[ $variant == -block ]]; then
    while read -r setting; do
        grep -Fx "$setting" "$build/linux/.config" || { echo "missing $setting" >&2; exit 1; }
    done < "$here/block.config"
    root=$(mktemp -d "$build/root.XXXXXXXX")
    trap 'rm -rf "$root"' EXIT
    (cd "$root" && cpio -id --no-absolute-filenames --no-preserve-owner -f dev/console dev/null < "$build/linux/initramfs.cpio")
    mv "$root/sbin/check-linux" "$root/sbin/check-user"
    install -m 755 "$here/check-block" "$root/sbin/check-linux"
    "$ZIG" cc -target riscv64-linux-musl "-mcpu=$zig_cpu" -mabi=lp64 -std=c11 -Wall -Wextra -Werror -Os -static -s "$here/user/block.c" -o "$root/bin/block-proof"
    payload=root.ext4
    mke2fs -q -t ext4 -F -b 4096 -O ^has_journal -E root_owner=0:0 -d "$root" "$root.ext4" 4096
    find "$root" -mindepth 1 -printf 'set_inode_field /%P uid 0\nset_inode_field /%P gid 0\n' |
        debugfs -w -f - "$root.ext4"
    mv "$root.ext4" "$out/$payload"
else
    payload=initramfs.cpio
    cp "$build/linux/$payload" "$out/$payload"
fi
(cd "$out" && sha256sum fw_jump.bin Image "$payload" platform.dtb > SHA256SUMS)
