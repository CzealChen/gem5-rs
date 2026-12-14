# gem5-rs 文档索引

[项目目标](PLAN.md#项目目标) · [运行与验证](workflows.md) · [开发规范](../AGENTS.md) · [后续路线](next_plan.md)

## 按任务查找

| 任务 | 入口 | 验证依据 |
| --- | --- | --- |
| 装配机器与运行工作负载 | [Python 包](../python/gem5rs)、[工作负载](../workloads/README.md)、[AM 实验](../workloads/am/README.md) | [接线示例](../tests/typing/valid.py)、[类型验收](../tests/typing/check.py) |
| 暂停、排空与恢复 | [运行实例](workflows.md#暂停与继续)、[checkpoint 契约](checkpoint.md) | [板级对照](../src/board/tests/checkpoint.rs)、[安装包验收](../tests/e2e/bare_metal.py) |
| 核查事件、时钟和事务 | [事件队列](../src/sim.rs)、[时钟](../src/clock.rs)、[事务协议](../src/memory.rs)、[目标调度](../src/memory/system/targets.rs) | [异步协议](../tests/async_target_protocol.rs)、[内存事务](../tests/memory_transactions.rs) |
| 核查 CPU 与 ISA | [架构状态](../src/cpu/arch.rs)、[阻塞核](../src/cpu.rs)、[五级核](../src/cpu/pipeline.rs)、[特权态](../src/machine.rs) | [流水线统计](pipeline_statistics.md)、[Spike 差分](../tests/spike_difftest.rs) |
| 启动 Linux | [镜像与环境](p6_reference.md)、[内存层次](linux-memory.md)、[启动图](../src/board/graph/p6.rs) | [启动与交互](p6_results.md)、[验收入口](../tests/e2e/linux_acceptance.py) |
| 比较内存后端与 DMA | [后端挂载](../src/memory/mount.rs)、[Ramulator 与 DMA](p7_plan.md)、[原生 DRAM](native_dram_plan.md) | [后端实测](research/dram-comparison.md)、[P7 交付记录](p7_plan.md#交付记录)、[原生集成](../tests/native_dram_system.rs) |
| 复现实验 | [性能配置](../configs/performance.json)、[微基准](microbenchmarks.md)、[优化评估](optimization-assessment.md)、[PGO](pgo.md) | [均衡选型](p5_balanced_results.md)、[实测归档](observations/)、[工程研究](research/README.md) |

## 阶段设计与证据

早期计划记录当时的目标和约束。当前命令以[运行索引](workflows.md)为准，已实现能力以对应代码和验收为准。跨版本比较先核对配置、时间单位、镜像与观测区间。

| 范围 | 设计 | 对照与测量 |
| --- | --- | --- |
| 首个纵向闭环 | [M0–M3](m0_m3.md)、[MVP](MVP_PLAN.md) | [AM 计划](am_benchmark_plan.md)、[AM 进度](am_progress.md) |
| P2 事务与装配 | [计划](p2_plan.md) | [契约](p2_contracts.md) |
| P3 内存层次 | [计划](p3_plan.md)、[gem5 对齐](p3_gem5_alignment.md) | [参考结果](p3_reference_results.md) |
| P4 访问与同步 | [计划](p4_plan.md)、[访问语义](p4_access_plan.md) | [参考结果](p4_reference_results.md) |
| P5 流水线 | [计划](p5_plan.md)、[时序](five_stage_performance.md)、[队列诊断](five_stage_queue_diagnosis.md) | [测量](p5_results.md)、[搜索](p5_search_results.md)、[均衡配置](p5_balanced_results.md) |
| P6 全系统 | [阶段验收](p6_plan.md) | [Linux 记录](p6_results.md) |
| P7 详细内存与 DMA | [协议与范围](p7_plan.md) | [交付记录](p7_plan.md#交付记录) |

原生 DRAM 的独立验收范围由[原生计划](native_dram_plan.md)维护。P7 的 Ramulator 结果不能证明原生控制器的时序等价性。

[历史审阅快照](archive/)仅适用于记录时的工作区。
