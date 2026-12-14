# 下一阶段：可信、可恢复、可扩展的仿真平台

目标沿用[项目范围](PLAN.md)。后续计划以 [P7 交付记录](p7_plan.md#交付记录)、[运行验证索引](workflows.md)、[P6 验收](p6_plan.md)和[内存参考对照](p3_plan.md#p34-模型验收)为基础。

## 原生 Rust DRAM

[原生 DRAM 验收](native_dram_plan.md)覆盖命令时序、重试、统计守恒和 DMA 争用。涉及全系统路径时按[运行索引](workflows.md)在匹配的参考环境复验冷启动。

## 运行生命周期与 checkpoint

进程内继续执行见[暂停与继续](workflows.md#暂停与继续)。

整机恢复的状态归属、参考实现与验收范围见 [checkpoint 契约](checkpoint.md)。

## 基础验证契约

时间契约覆盖 [CPU 时钟](../src/clock.rs)、[计时器配置](../src/timer.rs)与[设备树时基](../src/board/p6/tree.rs)。零周期、零频率和不能精确表示的模拟时基必须在执行前拒绝。两种时钟源的客户机 `mtime` 均按 64 位无符号整数回绕，宿主时钟按经过时间折算并向下取整。仿真事件完成时间溢出必须失败，边界通过[流水线](../src/cpu/pipeline.rs)、[计时器中断](../tests/machine_timer.rs)与[平台设备](../tests/virt_devices.rs)验证。

差分契约以[驱动](../src/difftest.rs)、[参考适配器](../tools/spike/adapter.cc)及[故障注入](../tests/spike_difftest.rs)为入口。MMIO、时钟与中断输入同步保留参考机独立执行和中断资格判断；M5 只注入[服务 ABI](../src/m5.rs)约定结果，不能覆盖完整 DUT 寄存器状态掩盖错误。[协议](../tools/spike/README.md)逐步比较计数抑制和环境配置寄存器。中断输入仅同步机器级软件、定时器和外部中断线。Spike 独立维护客户程序写入的待处理位，判断中断优先级和陷入目标。设备返回值和时间来源另由板级验收负责。

## 单核开发顺序

当前只完善单核顺序执行模型。多核、宿主多线程仿真和乱序执行均不在本阶段范围内。

1. 补齐[时间与中断契约](#基础验证契约)、设备事件和错误传播。
2. 验证[排空边界的 checkpoint](#运行生命周期与-checkpoint)，包括独立进程恢复。
3. 按工作负载推进 ISA、调试与统计，复用[差分验收](#基础验证契约)。各阶段持续进行[宿主性能回归](research/dram-host.md)。

## virtio 块设备

[设备接口](../src/devices/virtio.rs)采用现代 MMIO v2，不保留[参考实现的 v1 寄存器布局](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/riscv/vio_mmio.hh#L66-L101)。[设备验收](../tests/virtio_block.rs)通过 MMIO 操作[分离式队列](../src/devices/virtio/queue.rs)与[块镜像](../src/devices/virtio/block.rs)。[写时复制镜像](../src/devices/virtio/image.rs)以机器实例为写入边界。镜像验收以宿主可读回为界，不保证断电持久性。[板级接线](../src/board/graph/p6.rs)通过 PLIC 通知 Linux，见[磁盘启动验收](p6_reference.md#virtio-磁盘启动输入)。

[Linux 队列分配与映射](https://github.com/torvalds/linux/blob/v6.12/drivers/virtio/virtio_ring.c#L280-L349)可能使用普通缓存页。[共享缓存验收](p7_plan.md#共享缓存与-dma)覆盖数据可见性。[功能访存](../src/memory/system/functional.rs)要求唯一可写缓存路径。设备通过[完成事件](../src/memory/system/targets.rs)等待在途 RAM 请求结束，见[并发验收](../tests/async_target_protocol.rs)。

参考 gem5 的 [RISC-V MMIO](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/riscv/RiscvVirtIOMMIO.py)、[描述符](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/virtio/base.cc#L80-L169)和[块请求完成](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/virtio/block.cc#L100-L170)，先验证队列、返回状态与中断顺序，再由 Linux 原生驱动读写并核对块镜像。该版本 gem5 通过内存代理访问描述符与数据，[寄存器读写](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/riscv/vio_mmio.cc#L65-L181)不附加设备延迟。此模型不用于预测磁盘吞吐或介质延迟。

## 单核模型对照

沿用上文固定的 gem5 提交，在相同工作负载和参数下核对源码语义，通过定向微基准验证可观察结果。

| 顺序 | 模型与验收 |
| --- | --- |
| 1 | [RISC-V](p6_plan.md#共享架构语义与精确提交) 指令、[CSR 权限与异常现场](../tests/machine_mode.rs) |
| 2 | [地址翻译](p6_plan.md#翻译原子访问与内存时序) TLB 命中、失效与[页表遍历时序](../tests/e2e/privileged_core.py) |
| 3 | [Classic Cache](p3_plan.md) MSHR 合并与饱和、替换和预取 |
| 4 | [互连](p3_gem5_alignment.md) 带宽占用、反压与重试 |
| 5 | [顺序流水线](pipeline_statistics.md) 预测恢复与数据相关停顿 |
| 6 | [原生 DRAM](native_dram_plan.md) 命令约束、队列与排空 |

## 独立远期路线：双核与缓存一致性

先完成双核裸机共享内存闭环，再推进 SMP Linux。

- 将 CPU 身份、局部中断和计数归属推广为逐 hart 状态；复用两种现有 CPU。
- 设计并确认最小一致性协议及其排序契约，覆盖私有 L1 与共享下层；请求、响应、失效及确认均有明确的有界资源和重试责任。
- 用共享计数器、锁、跨核读写、LR/SC 冲突、脏行转移及同一行争用验证数据正确性与前进性；采用所选内存模型的 litmus 判据，不能仅比较一个固定调度结果。
- 以双核真实工作负载验收，再实现启动与中断拓扑所需的 SMP 平台能力。ISA 原子操作不能替代缓存一致性。

双核和 O3 不作为单核工作的前置条件。远期 O3 复用现有 ISA、特权态和事务接口。

设计确认、检查和提交遵循[开发规范](../AGENTS.md)。
