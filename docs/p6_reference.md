# P6.0 参考启动

## 复现

宿主为 x86_64 Ubuntu 24.04，WSL2 和同发行版的 Linux CI 可使用同一入口。宿主需装有 `qemu-system-misc`（参考版本 8.2.2）及 GNU 交叉工具链所需的动态库 `libgmp10 libisl23 libjansson4 libmpc3 libmpfr6 libsframe1 libzstd1 zlib1g`。其余构建工具来自项目 [devenv 的 P6 profile](../devenv.nix) 和[带摘要的上游输入](../workloads/linux/sources.lock)。首次运行下载源码与编译器。

```sh
devenv --profile linux shell -- bash tools/check-linux-reference.sh
```

[检查入口](../tools/check-linux-reference.sh)将生成物写到 `target/linux/reference/`，可用其第一个参数指定输出目录。WSL 建议在 Linux 文件系统保留构建缓存，默认位置为 `~/.cache/gem5rs/linux/`。该目录的 `build/linux/vmlinux` 和 `build/opensbi/platform/generic/firmware/fw_jump.elf` 提供可查符号的镜像。

| 输入 | 依据 |
| --- | --- |
| 固件、Linux、RV64 GNU 工具链、Zig SDK | [来源和 SHA-256](../workloads/linux/sources.lock) |
| OpenSBI 数组生成顺序 | [按输入序号生成的修正](../workloads/linux/opensbi-carray.patch)，由[镜像构建入口](../workloads/linux/build.sh)应用并纳入源码缓存身份 |
| ISA、平台、Linux 配置 | [ISA](../workloads/linux/isa)、[平台 DTS](../workloads/linux/platform.dts)、[内核配置](../workloads/linux/linux.config) |
| LP64 用户态及内置 initramfs | [用户态构建](../workloads/linux/user/build.sh)、[BusyBox 配置](../workloads/linux/user/busybox.config)、[启动配置](../workloads/linux/rootfs/etc/inittab)、[自检](../workloads/linux/user/selftest.c)、[归档清单](../workloads/linux/initramfs.list) |
| 固件入口、内核偏移和 DTB 生成 | [镜像构建](../workloads/linux/build.sh) |
| 验收镜像身份 | [四个发布文件的 SHA-256](../workloads/linux/reference.sha256) |

## 历史参考运行（自定义 PID 1 镜像）

2026-12-03，在 Ubuntu 24.04.2 / WSL2 上使用 QEMU 8.2.2（Ubuntu `1:8.2.2+ds-0ubuntu1.16`）从两个独立构建目录运行上述检查。两次镜像摘要、串口输出及异常/中断轨迹相同。完整串口和陷入记录分别写入 `serial.log` 与 `traps.log`；`elf-attributes.txt` 记录固件、用户 ELF 的 ISA 属性以及 Linux 入口的实际编译参数。

- OpenSBI v1.6 以 hart 0 从 `0x80000000` 运行，通过 FW_JUMP 进入 `0x80200000` 的 S 态 Linux 6.12.1，DTB 物理地址为 `0x87e00000`。Linux 识别 SBI 2.0、TIME 和 SRST，串口使用 16550A。Linux 的关机回调进入 SBI，OpenSBI 识别的关机设备为 `syscon-poweroff`。
- 固件实测特权版本为 1.12，16 个 PMP 条目、4 字节粒度，`mideleg=0x222`、`medeleg=0xb109`。计时需要 Zicntr（含 `time`）；受限 CPU 宣告 Sv39 和 Svadu，使用硬件页表 A/D 位更新。标准固件会探测可选 CSR；本次有 37 次非法指令陷入后继续启动。Linux 分配 16 位 ASID，识别 10 MHz 时基和 95 源的 PLIC。
- 参考启动的已翻译指令块包含 M/S 的 `status`、`tvec`、`scratch`、`epc`、`cause`、`tval`、`ie` 和 `ip`，以及 `misa`、委托寄存器、`satp`、PMP、`menvcfg`、`mcounteren`、`scounteren` 和 `rdtime`。对 `pmpaddr16`、`mhpmcounter3..31`、`stimecmp`、`tselect` 等可选 CSR 的探测在参考轨迹中触发非法指令异常，固件捕获后继续运行。具体 PC 和指令分别由 `traps.log` 的 `epc` 和 `tval` 给出。
- 两次均进入 `/init`、完成 BusyBox 子进程与内存自检后关机，QEMU 自行退出，退出码为 0。观测到 39 次用户态 ECALL、40 次 S 态 ECALL、6 次取指缺页、3 次读缺页、18 次写缺页、11 次 M 态定时器中断、11 次 S 态定时器中断和 6 次 S 态外部中断。计数来自 QEMU 的异常轨迹，只用于绑定该次参考运行。

五级核上的装载、Linux 启动和终端验收见[五级核启动与交互终端](p6_results.md)。

## VirtIO 磁盘启动输入

在上述 Linux 构建环境运行 `devenv --profile linux shell -- bash tools/check-linux-block.sh`。输出目录默认为 `target/linux/block`。使用[独立设备树](../workloads/linux/block.dts)与[内核选项](../workloads/linux/block.config)，根文件系统来自 ext4 镜像。[输入检查](../tools/check-linux-block.sh)完成后可对已安装的包运行 [P6 验收](../tests/e2e/p6_block.py)。[用户态探针](../workloads/linux/user/block.c)通过直接 I/O 在根目录写入、同步并读回数据。验收要求基础镜像摘要不变，设备时序范围见[模型边界](next_plan.md#virtio-块设备)。
