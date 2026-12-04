#!/usr/bin/env bash
set -euo pipefail

src=$(cd "$(dirname "$0")" && pwd)
out=$(realpath -m "${1:?expected output directory}")
cpu=${2:?expected Zig CPU target}
build=${LINUX_USER_BUILD:-"${XDG_CACHE_HOME:-$HOME/.cache}/gem5rs/linux/user"}
zig=${ZIG:-zig}
prefix=${CROSS_COMPILE:-riscv64-linux-gnu-}
[[ $("$zig" version) == 0.14.1 ]]
export SOURCE_DATE_EPOCH=1732233600
version=1.36.1
archive=busybox-$version.tar.bz2
mkdir -p "$build" "$out/bin"
exec 7>"$build/build.lock"
flock 7
digest=b8cc24c9574d809e7279c3be349795c5d5ceb6fdf19ca709f80cde50e47de314
(
    cd "$build"
    if [[ ! -f $archive ]]; then
        curl --fail --location --retry 3 "https://sources.buildroot.net/busybox/$archive" -o "$archive.tmp"
        echo "$digest  $archive.tmp" | sha256sum -c -
        mv "$archive.tmp" "$archive"
    else
        echo "$digest  $archive" | sha256sum -c -
    fi
    if [[ ! -d busybox-$version ]]; then
        staging=$(mktemp -d "$build/.source.XXXXXXXX")
        tar -xf "$archive" --strip-components=1 -C "$staging"
        mv "$staging" "busybox-$version"
    fi
)
cc=("$zig" cc -target riscv64-linux-musl "-mcpu=$cpu" -mabi=lp64)
bb_make=(make -C "$build/busybox-$version" "O=$build/obj" ARCH=riscv "CROSS_COMPILE=$prefix" "CC=${cc[*]}" SKIP_STRIP=y)
mkdir -p "$build/obj"
"${bb_make[@]}" allnoconfig
while IFS='=' read -r name value; do
    sed -i "s/^# $name is not set$/$name=$value/" "$build/obj/.config"
done < "$src/busybox.config"
"${bb_make[@]}" oldconfig < <(yes '')
while IFS= read -r setting; do
    grep -Fxq "$setting" "$build/obj/.config"
done < "$src/busybox.config"
"${bb_make[@]}" -j"${JOBS:-$(nproc)}" busybox \
    'cmd_busybox__=$(CC) -static -Wl,--gc-sections -o $@ $(core-y) $(libs-y) && $(srctree)/scripts/generate_BUFSIZ.sh --post include/common_bufsiz.h'
"${prefix}strip" -o "$out/bin/busybox" "$build/obj/busybox"
"${cc[@]}" -std=c11 -Wall -Wextra -Werror -Os -static -s "$src/selftest.c" -o "$out/bin/linux-selftest"
