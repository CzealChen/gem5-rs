# gem5-rs 文档索引

[项目目标](PLAN.md#项目目标) · [运行与验证](workflows.md) · [开发规范](../AGENTS.md) · [后续路线](next_plan.md)

## 按任务查找

| 任务 | 入口 | 验证依据 |
| --- | --- | --- |
| 装配机器与运行工作负载 | [Python 包](../python/gem5rs)、[工作负载](../workloads/README.md)、[AM 实验](../workloads/am/README.md) | [接线示例](../tests/typing/valid.py)、[类型验收](../tests/typing/check.py) |
| 暂停、排空与恢复 | [运行实例](workflows.md#暂停与继续)、[checkpoint 契约](checkpoint.md) | [板级对照](../src/board/tests/checkpoint.rs)、[安装包验收](../tests/e2e/bare_metal.py) |
| 核查事件、时钟和事务 | [事件队列](../src/sim.rs)、[时钟](../src/clock.rs)、[事务协议](../src/memory.rs)、[目标调度](../src/memory/system/targets.rs) | [异步协议](../tests/async_target_protocol.rs)、[内存事务](../tests/memory_transactions.rs) |
| 完善 CPU 与内存请求契约 | [P5 Timing Port 计划](timing_port_plan.md) | [验收矩阵](timing_port_plan.md#验收矩阵) |
| Rust 重写与单核模型 | [P6 至 P9](rust_rewrite.md) | [组件调度](../tests/components.rs) · [冻结基线](rust_rewrite.md#p61-冻结基线) |
| 核查 CPU 与 ISA | [架构状态](../src/cpu/arch.rs)、[阻塞核](../src/cpu.rs)、[五级核](../src/cpu/pipeline.rs)、[特权态](../src/machine.rs) | [流水线统计](pipeline_statistics.md)、[Spike 差分](../tests/spike_difftest.rs) |
| 验收单核乱序执行 | [P2 至 P4 交接](ooo_p21_handover.md)、[P7 验收记录](p7_plan.md#验收记录)、[OOO 设计](ooo_plan.md)、[历史交接](ooo_handover.md) | [评审与退出条件](p7_plan.md#评审基线) · [配对测量](observations/p7-ooo.md) |
| 比较内存后端与 DMA | [后端挂载](../src/memory/mount.rs)、[Ramulator 集成](research/ramulator-integration.md)、[原生 DRAM](native_dram_plan.md) | [后端实测](research/dram-comparison.md)、[原生集成](../tests/native_dram_system.rs) |
| 复现实验 | [性能配置](../configs/performance.json)、[微基准](microbenchmarks.md)、[优化评估](optimization-assessment.md)、[PGO](pgo.md) | [实测归档](observations/)、[工程研究](research/README.md) |

## 阶段设计与证据

早期计划记录当时的目标和约束。当前命令以[运行索引](workflows.md)为准，已实现能力以对应代码和验收为准。跨版本比较先核对配置、时间单位、镜像与观测区间。

| 范围 | 设计 | 对照与测量 |
| --- | --- | --- |
| 首个纵向闭环 | [M0–M3](m0_m3.md)、[MVP](MVP_PLAN.md) | [AM 计划](am_benchmark_plan.md)、[AM 进度](am_progress.md) |
| 五级流水线 | [时序](five_stage_performance.md)、[队列诊断](five_stage_queue_diagnosis.md) | [流水线统计](pipeline_statistics.md) |
| 原生 DRAM | [原生计划](native_dram_plan.md) | [原生集成](../tests/native_dram_system.rs) |

原生 DRAM 的独立验收范围由[原生计划](native_dram_plan.md)维护。外部 Ramulator 与原生控制器的时序需分别验证。

[历史审阅快照](archive/)仅适用于记录时的工作区。
