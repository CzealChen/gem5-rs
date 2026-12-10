# Linux 默认性能配置

与固定版本 gem5 的内存可见性、缓存时序、互连及 DMA 建模比较见[源码对照](research/memory-model-gem5-reference.md)。

外部 DRAM 库、gem5 包装器及异步内存接口的适配边界见[Ramulator 集成评估](research/ramulator-integration.md)。FixedRam 与 Ramulator 的冷启动和串口实测见 [P7 交付记录](p7_plan.md#交付记录)。

Linux、AM 常规入口与 MicroBench 性能评测共用[CPU 与内存参数](../configs/performance.json)。AM 的常规入口是[运行器](../tools/am_benchmark.py)，MicroBench 的入口是[性能评测](../tools/benchmark.py)，Linux 的装配入口是[启动图](../src/board/graph/p6.rs)。缓存模型复用[统一实现](../src/memory/cache.rs)，RAM 覆盖范围由各自的平台决定，MMIO 走旁路。

流水线选型依据见[资源均衡测量](p5_balanced_results.md)；它是在已测候选中按边际收益选择的默认值，不保证所有工作负载最优。AM 的 `--profile reference` 用于显式复现历史回归，底层组件默认值不承担性能选型。Python 评测入口读取原生包编译时嵌入的配置；[一致性验收](../tests/e2e/performance_profile.py)核对源码、安装包、实测推荐和实际装配快照。

拓扑为独立 I/D L1 → 系统互连 → 统一 L2 → 内存互连 → RAM；设备挂在系统互连。CPU 周期、RAM 延迟及带宽的默认值来自同一参数文件。流水线默认值同样来自该文件，经 PipelineConfig.performance() 提供给 Python。Linux 的 PIO 默认延迟由[启动配置](../src/board/p6.rs)定义；该配置的 `memory` 选择 Fixed 或 NativeDram RAM 后端，映射见[启动图](../src/board/graph/p6.rs)。Python 端用 [P6Boot.memory](../python/gem5rs/_p6.py) 的 `P6FixedMemory`/`P6NativeMemory` 具名类型选择同一后端。特权态、Sv39、镜像和设备属于工作负载平台配置。

时间单位为皮秒。定时器与 UART 使用参数文件中的每秒 tick 数换算；Linux JSON 报告中的 `ticks_per_second` 与 `configuration` 分别记录时间单位及实际装配。已有纳秒单位的启动配置应重新生成，不能直接沿用其中的 tick 数值。

Python 默认值通过[默认配置导出](../tools/config_defaults.py)同步。[默认值检查](../tests/e2e/configuration_defaults.py)核对安装后的 Python 包与 Rust；[内存对照检查](../tests/e2e/linux_memory.py)核对冻结 MicroBench 配置，再比较真实 Linux 报告和 AM 装配的缓存、RAM、互连、流水线参数及时间单位。

启动、自检、串口交互及关机入口见[全系统验收](p6_results.md)。最终成功必须同时满足客户机自检、正常关机和事务排空；客户机关机日志本身不能替代完整报告验证。

[本机验收记录](observations/linux_performance_profile_2026-12-05.json)保存普通 release 下自动启动与串口命令往返的完整报告、宿主耗时、镜像和源码身份。两条路径的具体配置以归档快照为准；自动启动配置省略 CPU 周期、RAM 延迟和流水线字段，以验证默认值生效。宿主耗时包含进程启动、镜像装载、仿真、串口和报告输出，不作为与旧无缓存平台的单变量加速对照。

Sv39 查询与 store buffer 前递组合的回归入口见[流水线翻译测试](../src/cpu/pipeline/translation.rs)。该测试使用真实 RAM，核对依赖分支取得的值及事务排空，并覆盖事件挂起开关。

[均衡默认值验收](observations/balanced_defaults_2026-12-05.json.gz)保存 Linux 完整自检、关机与 AM/MicroBench 配置一致性的报告；[串口日志](../target/linux/balanced/linux.serial.log)可直接查看。TLB 配置的唯一定义见 [Sv39Config](../src/machine/sv39.rs)，Linux 实际值与命中统计见该验收记录的 `linux.report.configuration` 和 `linux.report.layers`。AM MicroBench 使用裸机物理地址，其选型不覆盖 TLB；无需重复流水线搜索来判断 TLB 容量。

原生 Linux 冷启动的实际配置、源码与镜像身份见[验收记录](observations/native_dram_linux_2026-12-11.json.gz)，运行命令见[工作流索引](workflows.md)。
