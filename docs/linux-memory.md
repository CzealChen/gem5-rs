# Linux 默认性能配置

与固定版本 gem5 的内存可见性、缓存时序、互连及 DMA 建模比较见[源码对照](research/memory-model-gem5-reference.md)。

外部 DRAM 库、gem5 包装器及异步内存接口的适配边界见[Ramulator 集成评估](research/ramulator-integration.md)。FixedRam 与 Ramulator 的冷启动和串口实测见 [P7 交付记录](p7_plan.md#交付记录)。

Linux、AM 常规入口与 MicroBench 性能评测共用[CPU 与内存参数](../configs/performance.json)。AM 的常规入口是[运行器](../tools/am_benchmark.py)，MicroBench 的入口是[性能评测](../tools/benchmark.py)，Linux 的装配入口是[启动图](../src/board/graph/p6.rs)。缓存模型复用[统一实现](../src/memory/cache.rs)，RAM 覆盖范围由各自的平台决定，MMIO 走旁路。

流水线选型依据见[资源均衡测量](p5_balanced_results.md)；它是在已测候选中按边际收益选择的默认值，不保证所有工作负载最优。AM 的 `--profile reference` 用于显式复现历史回归，底层组件默认值不承担性能选型。Python 评测入口读取原生包编译时嵌入的配置；[一致性验收](../tests/e2e/performance_profile.py)核对源码、安装包、实测推荐和实际装配快照。

内存拓扑和后端映射见[启动图](../src/board/graph/p6.rs)。Rust [启动配置](../src/board/p6.rs)与 Python [P6Boot.memory](../python/gem5rs/_p6.py)共用具名后端选择。命令及各后端输出见[运行索引](workflows.md)。

时间单位为皮秒。定时器与 UART 使用参数文件中的每秒 tick 数换算；Linux JSON 报告中的 `ticks_per_second` 与 `configuration` 分别记录时间单位及实际装配。

Python 默认值通过[默认配置导出](../tools/config_defaults.py)同步。[默认值检查](../tests/e2e/configuration_defaults.py)核对安装后的 Python 包与 Rust；[内存对照检查](../tests/e2e/linux_memory.py)核对冻结 MicroBench 配置，再比较真实 Linux 报告和 AM 装配的缓存、RAM、互连、流水线参数及时间单位。

启动、自检、串口交互及关机入口见[全系统验收](p6_results.md)。最终成功必须同时满足客户机自检、正常关机和事务排空；客户机关机日志本身不能替代完整报告验证。

[本机验收记录](observations/linux_performance_profile_2026-12-05.json)保存普通 release 下自动启动与串口命令往返的完整报告、宿主耗时、镜像和源码身份。两条路径的具体配置以归档快照为准；自动启动配置省略 CPU 周期、RAM 延迟和流水线字段，以验证默认值生效。宿主耗时包含进程启动、镜像装载、仿真、串口和报告输出，不作为与旧无缓存平台的单变量加速对照。

Sv39 查询与 store buffer 前递组合的回归入口见[流水线翻译测试](../src/cpu/pipeline/translation.rs)。该测试使用真实 RAM，核对依赖分支取得的值及事务排空，并覆盖事件挂起开关。

[均衡默认值验收](observations/balanced_defaults_2026-12-05.json.gz)保存 Linux 自检、关机和配置一致性报告。TLB 默认值以 [Sv39Config](../src/machine/sv39.rs)为准。AM MicroBench 使用裸机物理地址，其选型不覆盖 TLB。

原生后端的验收范围和冷启动证据见[原生 DRAM 计划](native_dram_plan.md)。

[启动报告校验](../tools/linux.py)逐阶段核对原生 DRAM 和 RAM 端口的受理、拒收与完成数。读写突发总数须等于行命中、行缺失和行冲突次数之和，各计数不得回退。停止计量的快照可能仍有未完成请求，最终排空由 `drain_complete` 和 `outstanding` 单独验证。[反例](../tests/e2e/linux_acceptance.py)覆盖统计缺失、后端混用和计数不一致。

## P6 非一致性 DMA

[设备树约束](../src/board/p6/tree.rs)和[设备树生成器](../tools/dma_tree.py)定义可选的 `gem5rs,memory-mover`。共享缓冲区占用 RAM 尾部独立的 `no-map` 预留区。CPU 与设备按所有权交接访问，交接时使用屏障。普通缓存页不支持直接 DMA。

[终端验收](../tools/check-linux-terminal.sh)在临时设备树上运行 [S 态搬运与中断应答](../workloads/linux/dma.S)，并用相同布局检查 Linux 启动、自检和关机。该项仅验证预留区与设备共存。

在[参考构建环境](p6_reference.md)运行 `devenv --profile linux shell -- just linux-dma`。该入口使用独立镜像目录 `target/linux/dma`，由[内核测试驱动](../workloads/linux/gem5rs_dma.c)在设备探测时发起搬运。[验收](../tests/e2e/p6_dma.py)要求用户态启动前出现一次驱动成功标记，并完成 Linux 自检与关机。该驱动仅用于平台验收，未注册 Linux DMAengine 服务。
