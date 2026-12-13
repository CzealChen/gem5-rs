#!/usr/bin/env bash
set -euo pipefail
out=${1:-target/linux/block}
bash workloads/linux/build.sh "$out" --block
(cd "$out" && sha256sum -c SHA256SUMS)
test "$(fdtget "$out/platform.dtb" /soc/virtio@10001000 compatible)" = virtio,mmio
e2fsck -fn "$out/root.ext4"
debugfs -R 'cat /etc/inittab' "$out/root.ext4" | cmp - workloads/linux/rootfs/etc/inittab
debugfs -R 'cat /sbin/check-linux' "$out/root.ext4" | cmp - workloads/linux/check-block
