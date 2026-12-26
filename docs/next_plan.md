# 下一阶段：可信、可恢复、可扩展的仿真平台

单核框架、内存协议与 CPU 模型的实施和验收记录见 [Rust 重写 P6 至 P9](rust_rewrite.md)。

目标沿用[项目范围](PLAN.md)。后续计划以[运行验证索引](workflows.md)、[原生 DRAM 计划](native_dram_plan.md)和 [checkpoint 契约](checkpoint.md)为基础。

## 原生 Rust DRAM

[原生 DRAM 验收](native_dram_plan.md)覆盖命令时序、重试、统计守恒和 DMA 争用。相关路径按[运行索引](workflows.md)在匹配环境复验。

## 运行生命周期与 checkpoint

进程内继续执行见[暂停与继续](workflows.md#暂停与继续)。

整机恢复的状态归属、参考实现与验收范围见 [checkpoint 契约](checkpoint.md)。

## 基础验证契约

时间契约覆盖 [CPU 时钟](../src/clock.rs)与[计时器配置](../src/timer.rs)。零周期、零频率和不能精确表示的模拟时基必须在执行前拒绝。两种时钟源的客户机 `mtime` 均按 64 位无符号整数回绕，宿主时钟按经过时间折算并向下取整。仿真事件完成时间溢出必须失败，边界通过[流水线](../src/cpu/pipeline.rs)、[计时器中断](../tests/machine_timer.rs)与[平台设备](../tests/virt_devices.rs)验证。

差分契约以[驱动](../src/difftest.rs)、[参考适配器](../tools/spike/adapter.cc)及[故障注入](../tests/spike_difftest.rs)为入口。MMIO、时钟与中断输入同步保留参考机独立执行和中断资格判断；M5 只注入[服务 ABI](../src/m5.rs)约定结果，不能覆盖完整 DUT 寄存器状态掩盖错误。[协议](../tools/spike/README.md)逐步比较计数抑制和环境配置寄存器。中断输入仅同步机器级软件、定时器和外部中断线。Spike 独立维护客户程序写入的待处理位，判断中断优先级和陷入目标。设备返回值和时间来源另由板级验收负责。

## 单核范围与验收

当前已实现单核顺序与乱序执行，[Board](../src/board/graph.rs) 只接受一个 RV64 核；乱序核的验收范围与测量结果见 [P7 验收记录](p7_plan.md#验收记录)。[原生 DRAM 压测](../tests/native_dram_system.rs)直接向内存系统注册两个阻塞核作为并发请求源，不能据此推断 Board 支持多核、缓存一致性或 SMP Linux。多核和宿主多线程仿真不在本阶段范围内。

按工作负载判断剩余问题。先核对[特权态与翻译](../src/machine.rs)的提交和陷入现场，再核对[分段执行和独立进程恢复](checkpoint.md)。历史报告只覆盖归档版本。出现差异时，先定位能复现它的最小配置。性能改动另用[同配置配对测量](research/dram-host.md)验证。

## 单核模型对照

以[构建配置](../tools/gem5.nix)固定的 gem5 26.0 为源码参照。对照时区分架构结果、模型时序和宿主运行时间。下表的差异会影响实验解释，不能据此要求两个模拟器逐周期一致。

| 范围 | 可验证的能力与差异 |
| --- | --- |
| RISC-V | [ISA 配置](../workloads/isa) 限定 RV64IMA 和选定的 Z 扩展。[特权态与 Sv39 探针](../tests/e2e/privileged_core.py)用 Spike 核对架构行为。 |
| 顺序 CPU | [TimingSimple](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/simple/timing.cc#L821-L896) 可在取指完成路径执行指令，[Blocking](../src/cpu.rs) 另等一个周期。[Minor](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/pipeline.cc#L128-L146) 分 Fetch1、Fetch2、Decode、Execute 四级。[FiveStage](../src/cpu/pipeline.rs) 采用自己的单发射五级模型。比较周期前应先核对[提交区间、取指粒度与缓存配置](research/single-core.md)。 |
| 缓存、互连与 RAM | 非一致性互连与缓存覆盖反压、重试和有限资源。[原生 DRAM](native_dram_plan.md) 对照 MemCtrl 和 DRAMInterface 的单通道单 rank 配置。固定延迟和双 bank 实验不能替代 DRAM 命令时序。 |
| DMA 与第三方库 | gem5 有 [DmaPort](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/dma_device.hh#L62) 和 [PCI CopyEngine](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/pci/copy_engine.hh#L61)。本项目的 [MemoryMover](../src/devices/dma.rs) 使用自定义 MMIO 寄存器验证争用，不能复用该 PCI 设备的驱动。[Ramulator](research/ramulator-integration.md) 是外接库，固定版本 gem5 主仓库未内置该后端。 |
| checkpoint | gem5 [先排空并写回](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/python/m5/simulate.py#L479-L490)，[Classic Cache](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/base.cc#L2057-L2076) 不保存缓存数据。[Ruby 保存缓存轨迹](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/ruby/system/RubySystem.cc#L349-L357)，[恢复时重放请求预热缓存](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/ruby/system/RubySystem.cc#L438-L469)。本项目直接保存[缓存行和替换状态](../src/memory/cache.rs)及[阵列端口状态](../src/memory/system/cache_port.rs)。恢复后的缓存热度可能不同，比较性能需统一预热和测量起点。[恢复范围](checkpoint.md)不含 Ramulator。 |

## CPU 与内存请求契约

[P5 Timing Port](timing_port_plan.md)已完成单核首跳受理、端口背压、发送方重试及冲刷。[冻结验收](timing_port_plan.md#p58-首次差异与冻结负载)给出 P4 对照和适用范围。

## 独立远期路线：双核与缓存一致性

先完成双核裸机共享内存闭环，再推进 SMP Linux。

- 将 CPU 身份、局部中断和计数归属推广为逐 hart 状态；复用两种现有 CPU。
- 设计并确认最小一致性协议及其排序契约，覆盖私有 L1 与共享下层；请求、响应、失效及确认均有明确的有界资源和重试责任。
- 用共享计数器、锁、跨核读写、LR/SC 冲突、脏行转移及同一行争用验证数据正确性与前进性；采用所选内存模型的 litmus 判据，不能仅比较一个固定调度结果。
- 以双核真实工作负载验收，再实现启动与中断拓扑所需的 SMP 平台能力。ISA 原子操作不能替代缓存一致性。

双核不作为单核工作的前置条件。乱序核的范围与配置见 [OOO 计划](ooo_plan.md)。

设计确认、检查和提交遵循[开发规范](../AGENTS.md)。
