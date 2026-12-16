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

## 单核范围与验收

当前聚焦单核顺序执行。[Board](../src/board/graph.rs) 只接受一个 RV64 核。[原生 DRAM 压测](../tests/native_dram_system.rs)直接向内存系统注册两个阻塞核作为并发请求源，不能据此推断 Board 支持多核、缓存一致性或 SMP Linux。多核、宿主多线程仿真和乱序执行均不在本阶段范围内。

按工作负载判断剩余问题。先核对[特权态与翻译](p6_plan.md#阶段验收入口)的提交和陷入现场，再核对[Linux 自检、关机与排空](p6_results.md)及[分段执行和独立进程恢复](checkpoint.md)。历史报告只覆盖归档版本。出现差异时，先定位能复现它的最小配置。性能改动另用[同配置配对测量](research/dram-host.md)验证。

## virtio 块设备

[设备接口](../src/devices/virtio.rs)采用现代 MMIO v2，不保留[参考实现的 v1 寄存器布局](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/riscv/vio_mmio.hh#L66-L101)。[设备验收](../tests/virtio_block.rs)通过 MMIO 操作[分离式队列](../src/devices/virtio/queue.rs)与[块镜像](../src/devices/virtio/block.rs)；关闭并重新启用队列会从可用环索引重新开始处理。[写时复制镜像](../src/devices/virtio/image.rs)以机器实例为写入边界。镜像验收以宿主可读回为界，不保证断电持久性。[板级接线](../src/board/graph/p6.rs)通过 PLIC 通知 Linux，见[磁盘启动验收](p6_reference.md#virtio-磁盘启动输入)。

[Linux 队列分配与映射](https://github.com/torvalds/linux/blob/v6.12/drivers/virtio/virtio_ring.c#L280-L349)可能使用普通缓存页。[共享缓存验收](p7_plan.md#共享缓存与-dma)覆盖数据可见性。[功能访存](../src/memory/system/functional.rs)要求唯一可写缓存路径。设备通过[完成事件](../src/memory/system/targets.rs)等待在途 RAM 请求结束，见[并发验收](../tests/async_target_protocol.rs)。

参考 gem5 的 [RISC-V MMIO](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/riscv/RiscvVirtIOMMIO.py)、[描述符](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/virtio/base.cc#L80-L169)和[块请求完成](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/virtio/block.cc#L100-L170)，先验证队列、返回状态与中断顺序，再由 Linux 原生驱动读写并核对块镜像。该版本 gem5 通过内存代理访问描述符与数据，[寄存器读写](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/riscv/vio_mmio.cc#L65-L181)不附加设备延迟。此模型不用于预测磁盘吞吐或介质延迟。

## 单核模型对照

以[构建配置](../tools/gem5.nix)固定的 gem5 26.0 为源码参照。对照时区分架构结果、模型时序和宿主运行时间。下表的差异会影响实验解释，不能据此要求两个模拟器逐周期一致。

| 范围 | 可验证的能力与差异 |
| --- | --- |
| RISC-V 与 Linux | [冻结 ISA](../workloads/linux/isa) 限定 RV64IMA 和选定的 Z 扩展。[特权态与 Sv39 探针](../tests/e2e/privileged_core.py)用 Spike 核对架构行为。运行自编译 Linux 的证据不覆盖依赖压缩或浮点指令的通用发行版。 |
| 顺序 CPU | [TimingSimple](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/simple/timing.cc#L821-L896) 可在取指完成路径执行指令，[Blocking](../src/cpu.rs) 另等一个周期。[Minor](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/pipeline.cc#L128-L146) 分 Fetch1、Fetch2、Decode、Execute 四级。[FiveStage](../src/cpu/pipeline.rs) 采用自己的单发射五级模型。比较周期前应先核对[提交区间、取指粒度与缓存配置](research/single-core.md)。 |
| 缓存、互连与 RAM | [非一致性互连与缓存](p3_gem5_alignment.md)覆盖反压、重试和有限资源。[原生 DRAM](native_dram_plan.md) 对照 MemCtrl 和 DRAMInterface 的单通道单 rank 配置。固定延迟和[双 bank 实验](p3_plan.md)不能替代 DRAM 命令时序。 |
| DMA 与第三方库 | gem5 有 [DmaPort](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/dma_device.hh#L62) 和 [PCI CopyEngine](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/pci/copy_engine.hh#L61)。本项目的 [MemoryMover](../src/devices/dma.rs) 使用自定义 MMIO 寄存器验证争用，不能复用该 PCI 设备的驱动。[Ramulator](research/ramulator-integration.md) 是外接库，固定版本 gem5 主仓库未内置该后端。 |
| checkpoint | gem5 [先排空并写回](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/python/m5/simulate.py#L479-L490)，[Classic Cache](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/base.cc#L2057-L2076) 不保存缓存数据。[Ruby 保存缓存轨迹](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/ruby/system/RubySystem.cc#L349-L357)，[恢复时重放请求预热缓存](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/ruby/system/RubySystem.cc#L438-L469)。本项目直接保存[缓存行和替换状态](../src/memory/cache.rs)及[阵列端口状态](../src/memory/system/cache_port.rs)。恢复后的缓存热度可能不同，比较性能需统一预热和测量起点。[恢复范围](checkpoint.md)不含 Ramulator。 |

## 独立远期路线：双核与缓存一致性

先完成双核裸机共享内存闭环，再推进 SMP Linux。

- 将 CPU 身份、局部中断和计数归属推广为逐 hart 状态；复用两种现有 CPU。
- 设计并确认最小一致性协议及其排序契约，覆盖私有 L1 与共享下层；请求、响应、失效及确认均有明确的有界资源和重试责任。
- 用共享计数器、锁、跨核读写、LR/SC 冲突、脏行转移及同一行争用验证数据正确性与前进性；采用所选内存模型的 litmus 判据，不能仅比较一个固定调度结果。
- 以双核真实工作负载验收，再实现启动与中断拓扑所需的 SMP 平台能力。ISA 原子操作不能替代缓存一致性。

双核和 O3 不作为单核工作的前置条件。远期 O3 复用现有 ISA、特权态和事务接口。

设计确认、检查和提交遵循[开发规范](../AGENTS.md)。
