# P7：详细内存与 DMA

P7 通过固定版本的 Ramulator 模拟详细内存时序，CPU 与可编程 DMA 设备共用异步事务路径。本页统一维护阶段范围、接口契约、验收判据和交付记录。

依据：[项目目标](PLAN.md)、[当前内存配置与拓扑](linux-memory.md)、[gem5 内存语义](research/memory-model-gem5-reference.md)、[Ramulator 集成核验](research/ramulator-integration.md)。版本事实和上游限制以研究笔记及依赖锁定文件为准，不在本页复制。

后续原生 Rust 后端的范围和验收统一见[原生 DRAM 实施计划](native_dram_plan.md)，不属于本阶段的替换实现。

## 交付记录

[验收源码](https://github.com/CzealChen/gem5-rs/tree/c57ff64fbdaa4080bb2473e71f0b0dcffd820d7c) · [对应 CI](https://github.com/CzealChen/gem5-rs/actions/runs/48895411572) · [本机 release 实测归档](observations/p7_2026-12-12.json.gz) · [运行入口](workflows.md)

| 验收项 | 实现与可执行用例 | 证据 |
| --- | --- | --- |
| A 协议与正确性 | [依赖与桥接](#p71-定案契约与代码索引)、[异步协议](#p72-统一异步协议索引)、[后端](#p73-后端索引)、[安装包类型检查](../tests/typing/check.py) | CI 的 `check` 作业 |
| B 裸机 DMA | [设备与客户程序](#p74-dma-索引) | 归档的 `dma.functional`、`dma.samples`、`dma.error_injection` |
| C Linux 冷启动 | [装配与门禁](#p75-验收索引) | 归档的 `fixed` 和 `ramulator` 各含自检关机 `linux` 与实时交互 `shell`，保留输入、串口、摘要和完整报告 |

## 交付范围

- 一个统一的异步内存目标协议，覆盖 FixedRam、详细 DRAM 和现有 MMIO；复用事件内核、路由、统计与错误路径。
- 一个固定版本 Ramulator 库后端及受控 C++ 桥接层，Rust 持有功能数据和系统事务，Python 提供具名配置与有方向的接线。
- 一个可复用 DMA 引擎，以及使用该引擎的 MMIO 内存搬运设备；CPU 编程设备，设备通过真实事务搬运并经现有中断路径通知 CPU。
- 明确的非一致性 DMA 共享区、所有权交接和可见性契约；CPU 与 DMA 共用下层互连和内存控制器，实际产生竞争。
- 分层 CI、真实 DMA 客户程序及 Linux 冷启动报告。

FixedRam 保留为确定性基线。P7 不要求复刻 gem5 原生 MemCtrl 的全部策略，不实现 IOMMU、PCIe、缓存一致性协议或任意在途 checkpoint；virtio 块设备和网络设备不属于本阶段验收。Linux 冷启动验证详细内存平台，DMA 功能由真实裸机客户程序验证。[Linux 专用驱动自检](linux-memory.md#p6-非一致性-dma)单独验收。

## 架构与语义判据

### 统一事务与异步目标

从 [Source/MemoryTarget](../src/memory.rs)、[内存调度](../src/memory/system.rs)、[事件内核](../src/sim.rs)收敛接口。将通用请求方职责与 CPU 的提交、store buffer、ROI 等职责分离，DMA 不通过伪造 CPU 实例接入。

- 接受与完成分离；拒收保留请求且无功能副作用，已接受请求恰好终结一次。通过稳定事务 ID 匹配乱序完成，禁止按地址猜测请求身份。
- FixedRam 使用固定时间事件完成，Ramulator 由后端推进产生完成；两者向同一系统协议交付结果，不保留平行运行器。
- 桥接层吸收同步 callback，将完成通知交给事件内核处理，禁止在提交调用栈中递归修改 CPU/DMA 状态。提交前建立身份，拒收后正确撤销未接受状态。
- 队列、缓冲数据和完成通知均有明确边界；拒收唤醒无丢失，争用无饥饿。外部控制器拥有其排队和节流，不能再叠加 FixedRam 的容量、服务延迟和带宽模型；独立互连资源仍正常计费。
- 公开接口以领域类型区分时间、物理地址、事务身份和端口方向；配置快照记录实际后端及生效参数。

### 功能数据、时间和生命周期

- RAM 字节、原子性和 LR/SC reservation 复用宿主唯一实现；Ramulator 只决定控制器/DRAM 时序，不另建功能内存副本。DMA 写必须进入相同冲突失效规则。
- 设计中分别定义请求接受、读采样、写可见、上游响应和后端退休。不得把库 callback 一律当作物理传输结束，也不得悄悄改变已有 WriteAck 含义。
- CPU、互连、设备与 DRAM 共用整数仿真时间；DRAM 周期换算精确且检查溢出。不能无声舍入或按宿主时间推进，不能未经证明跳过空闲周期和刷新。
- 停止发新请求后仍处理已接受事务及后端收尾。成功结束须同时满足系统请求、响应、DMA 和后端工作排空；周期性刷新事件本身不应导致永远无法结束。
- 暂停恢复若实现，必须保留库实例和在途身份。checkpoint 独立立项，明确保存或规范化 bank/row/refresh 状态；请求排空不能替代状态恢复证明。

### DMA 设备与共享区

引擎负责分块、并发窗口、背压、完成聚合和错误；MMIO 设备只负责命令、状态和中断。寄存器 ABI、设备地址和中断配置各自只有一个定义源，客户程序和平台描述从其派生。

- 首版提供源地址、目标地址、长度、启动、状态与中断确认；每个设备命令使用有界并发子事务，不要求实现描述符环或 scatter/gather。
- 拆分遵守源/目标边界、路由及后端事务粒度；每个子事务拥有数据和稳定身份，禁止直接宿主 memcpy 搬运客户内存。
- 首版源和目标范围不重叠；零长度、溢出、未映射、MMIO、越界和不支持的对齐均有明确契约。提交前可检测的非法命令不得产生写副作用。
- 执行中故障停止发新子事务，排空已接受子事务，报告失败及实际已完成写入范围，不能假装整体回滚。设备复位同样必须处理旧响应，禁止污染下一条命令。
- 完成状态及中断在所有必要写入已达到约定可见点后发布；重复状态读取、拒收和中断确认不重复执行命令或完成通知。
- 默认采用专用非缓存物理共享区，所有缓存层与所有 CPU 映射均遵守同一属性，不存在可缓存别名。平台入口拒绝不受支持的 DMA 缓存区域，不通过全局 flush、直接改缓存或声明 dma-coherent 掩盖缺失的一致性。
- 软件在启动前发布缓冲区，在完成后收回所有权；CPU 与 DMA 不并发修改同一缓冲区。竞争实验使用不同地址，通过共享互连和控制器形成竞争。

## 实施顺序

每项先写能复现契约缺口的测试，再实现；测试涉及真实下一层依赖。已有功能先核验再复用，不重复建设已经通过的 CI、时钟和差分修正。

| 阶段 | 交付 | 阶段门禁 |
| --- | --- | --- |
| P7.1 依赖与接口定案 | 锁定 Ramulator 源码、构建依赖及最小配置；确定读写可见性、回调、事务粒度和时间规则 | devenv 中真实库编译运行；拒收、同步写 callback、读完成和重复运行可验证 |
| P7.2 统一异步协议 | 改造内存目标及通用请求方职责，迁移 FixedRam/MMIO，封装稳定身份和事件交付 | 两种 CPU、缓存/旁路、原子访问及 MMIO 副作用相关回归通过；拒收不丢请求、完成不重复、同 tick 顺序确定 |
| P7.3 详细 DRAM 后端 | 接入真实库、精确时钟、请求拆分/聚合、配置、统计和停止排空 | 行命中/冲突、bank 并行、读写切换、刷新、饱和和背压用例通过 |
| P7.4 DMA 引擎与设备 | 完成通用引擎、MMIO 搬运设备、中断及非缓存共享区接线 | FixedRam 与 Ramulator 均通过多块搬运、乱序完成、错误、复位和并发窗口测试；错误排空期间写入复位命令仍以 Reset 结束；功能数据与中断时机正确 |
| P7.5 全系统与门禁 | 固定客户程序、真实 Linux 镜像、验收报告和 CI 入口 | 下述最终验收全部通过，必需路径无 skip，失败日志与配置可复现 |

### P7.1 定案契约与代码索引

- 依赖锁定与构建：[Ramulator 及依赖版本](../configs/ramulator/identity.json)、[Nix 配方](../vendor/ramulator/default.nix)、[devenv 入口](../devenv.nix)、[Cargo 构建脚本](../build.rs)。
- 最小配置与桥接：[DDR4-2400R 单通道配置](../configs/ramulator/ddr4_2400r_1ch.json)、[C 桥接声明](../cpp/ramulator_bridge.h)、[C++ 桥接实现](../cpp/ramulator_bridge.cc)、[Rust 封装与领域类型](../src/memory/ramulator.rs)及[桥接验证测试](../tests/ramulator_bridge.rs)。
- 读写可见性与退休时点：功能读写、原子操作及 LR/SC 失效在目标接受（`try_send` 成功）时于宿主 `StorageDomain` 序列化，拒收无副作用；上游 `ReadData`/`WriteAck` 仅在 Ramulator callback 经事件内核交付后返回（写 callback 表示控制器退休，不代表含 `nCWL+nBL` 的物理数据总线结束）。
- 回调与身份：提交前登记 `RamulatorToken`，拒收立即撤销；桥接层吸收同步合并写与异步 callback，禁止重入调用栈；对 `External` 前端固定传入 `source_id = 0`，请求方区分通过 `ingress_id` 与 token 完成。
- 粒度与时间：桥接层要求 `1 <= size <= tx_bytes` 且不跨 `tx_bytes` 边界（超长或跨界访问由 P7.3 后端拆分聚合）；整数 `tCK_ps` 与系统 `ticks_per_second` 必须精确整除并检查溢出。

### P7.2 统一异步协议索引

[目标完成路径](../src/memory/system/targets.rs)在记录完成、锁存退出和投递响应前核对请求与结果。普通写成功返回写确认，取指、读、页表读取和原子操作成功返回请求宽度的数据。目标可显式报告访问故障。[响应错误注入](../tests/async_target_protocol/completion.rs)验证类型或长度错误会终止仿真，读请求也不能触发设备退出。

- 通用请求方与 CPU 分离：`Source` / `CpuSource`（[src/memory.rs](../src/memory.rs)）、`System::add_source` / `System::add_cpu_source`（[src/memory/system.rs](../src/memory/system.rs)）、[BlockingCore](../src/cpu.rs) 与 [FiveStageCore](../src/cpu/pipeline.rs)。
- 统一异步目标协议：`MemoryTarget`、`TargetRequestId`、`TargetSend`、`TargetContext`（[src/memory.rs](../src/memory.rs)）、事件调度与同 tick 排序/排空校验（[src/memory/system.rs](../src/memory/system.rs)）。
- [固定调度与 MMIO 适配器](../src/memory/fixed.rs)、[固定与分 bank RAM](../src/memory/ram.rs)、[功能存储](../src/memory/store.rs)和[统一挂载](../src/memory/mount.rs)。
- 协议验证测试：[tests/async_target_protocol.rs](../tests/async_target_protocol.rs)。

### P7.3 后端索引

- 后端及排空：[RamulatorTarget](../src/memory/ramulator/target.rs)、[事件内核接线](../src/memory/system.rs)、[DDR4 预设](../configs/ramulator/ddr4_2400r_1ch.json)。
- 装配及观测：[Rust 板级入口](../src/board/graph.rs)、[Python 配置及统计类型](../python/gem5rs/_types.py)、[安装包装配示例](../tests/e2e/traffic.py)。
- 验证：[真实库机制测试](../tests/async_target_protocol.rs)、[两种 CPU 模型裸机 Spike 对照](../tests/e2e/bare_metal.py)及[检查入口](workflows.md)。

### P7.4 DMA 索引

- [DMA 引擎](../src/devices/dma/engine.rs)、[MMIO 寄存器与中断输出](../src/devices/dma.rs)、[板级装配与共享区校验](../src/board/graph.rs)。
- [Rust 事务验收](../tests/dma.rs)、[裸机客户程序](../workloads/dma_copy.c)、[Python 装配与竞争观测](../tests/e2e/dma.py)及[检查入口](workflows.md)。

### P7.5 验收索引

- [双后端 Linux 装配](../src/board/graph/p6.rs)、[串口及冷启动门禁](../tools/linux.py)、[误判成功测试](../tests/e2e/linux_acceptance.py)。
- [DMA 对照工作负载及故障注入](../tests/e2e/dma.py)、[运行与归档入口](workflows.md)。

实现优先复用 [Board 装配](../src/board.rs)、[Linux 图](../src/board/graph/p6.rs)、[设备与中断](../src/devices.rs)、[现有内存验收](../tests/e2e/memory_resources.py)及[运行入口](workflows.md)。共享区属性和后端选择由具名平台配置派生，不在 Rust、Python、客户程序中分别硬编码。

## 最终验收

### A. 协议与正确性

- FixedRam 和 Ramulator 都运行实际请求方，覆盖并发、队列满、同地址请求、响应重排、同步 callback、拒收重试、时间边界和错误终结。
- 每个已接受请求有唯一终结记录；功能字节、原子操作、LR/SC 冲突及 MMIO 副作用满足所定契约。后端或 DMA 尚有未完成工作时不能报告成功排空。
- Rust 与安装后的 Python 包都能装配两种后端及 DMA；每种新接线提供类型检查应通过与应拒绝的示例，绑定和 `.pyi` 同步。

### B. 真实 DMA 客户程序

编译真实 RISC-V 程序，由 CPU 经 MMIO 发起搬运，使用真实 RAM、互连和中断控制器，不用宿主直接调用引擎代替客户程序。

- 对不同尺寸和跨边界数据逐字节或完整哈希校验，验证源数据及目标保护区；覆盖轮询和中断完成、多次命令、错误后恢复及复位期间在途请求。
- [裸机客户程序](../workloads/dma_copy.c)只连接机器外部中断时，WFI 仍须等待已局部使能的 DMA 中断。最后一笔响应交付后，CPU 在首个可用时钟边沿唤醒。若执行 WFI 时中断已挂起，等待时间和唤醒次数均不增加。[三后端验收](../tests/e2e/dma.py)用事务交付时间与提交轨迹核对这两项统计。
- CPU 在其他地址执行访存，与 DMA 同时竞争下层资源；分别运行 CPU 单独、DMA 单独和二者并发，保存延迟/吞吐曲线、排队和完成记录。
- 在两种内存后端上验证数据一致；在明确可推导的受限配置上验证背压及窗口效果，不假定所有工作负载都随并发度单调加速。
- 验证不支持的可缓存 DMA 地址被拒绝、共享区无缓存别名，并覆盖 DMA 写对 LR/SC reservation 的影响。

[裸机程序](../workloads/dma_copy.c)以 8 字节 LR.D 建立保留。按本模型的[字节范围规则](../src/memory/atomic.rs)，DMA 覆盖整段或仅写最后一个字节时，SC.D 均失败。写入同一缓存行的紧邻字节时，SC.D 成功且不改变相邻字节。[安装包验收](../tests/e2e/dma.py)对照共享缓存和直达内存两条路径，检查事务顺序、返回值及失效次数。该保留范围是本模型的选择，其他 RISC-V 实现可以采用更大的保留粒度。

### C. Linux 与完整交付

沿用 [P6 镜像与平台验收](p6_plan.md)、[Linux 运行入口](workflows.md)，分别以 FixedRam 和 Ramulator 冷启动 FiveStageCore，完成客户机自检、串口交互、正常关机及完整排空。Ramulator 路径从复位开始真实推进，不通过启动后 checkpoint、固定首 tick 延迟或切换回 FixedRam 绕过启动。

报告保存源码/外部库/镜像身份、实际配置、时间单位、客户程序结果、停止原因、排空状态、仿真时间和宿主耗时；不同统计层次分别命名，禁止重复计算字节或事务。实际运行命令只维护在 [workflows](workflows.md) 及其指向脚本，验收报告保存实测数据而非手写通过结论。

## CI 与完成条件

复用 [CI 编排](../.github/workflows/check.yml)，将快速协议/类型检查、真实库机制测试、DMA 客户程序及 Linux 验收分层。依赖按锁定身份缓存；必需后端缺失、构建失败、超时、跳过用例和未排空均使对应必需 job 失败。错误注入必须证明门禁能拒绝损坏数据、丢完成通知、错误时序及伪成功退出。

工程检查与提交要求见[开发规范](../AGENTS.md)。

[裸机 DMA 验收](../tests/e2e/dma.py)在 Python 普通模式和优化模式下均对照三种后端的分段运行和连续运行结果。FixedRam 与 NativeDram 还需在 DMA 进行中请求排空，核对恢复结果与同一排空点原地继续的结果。故障注入产生预期非零退出码时，仍须确认排空完成且没有未完成事务。

P7 完成必须同时满足 A–C、必需 CI 门禁和架构审查。交付记录链接到代码、可执行用例及归档报告；无法通过的必需项明确标为未完成，不降低验收范围或用模拟结果替代真实后端运行。

## 共享缓存与 DMA

[装配示例](../tests/typing/valid.py)和[真实客户程序](../tests/e2e/dma.py)覆盖 CPU 与设备经同一可写缓存访问共享区。交接仍需屏障。[板级测试](../src/board/tests/access.rs)验证脏行读取、部分写、CPU 重读、逐出与回填，并拒绝取指、数据或其他请求端口绕过共享缓存的接线。该拓扑没有私有缓存嗅探，不能据此推断 gem5 [CoherentXBar](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/coherent_xbar.cc#L215-L250) 的时序。[P6 默认接线](linux-memory.md#p6-非一致性-dma)仍使用专用预留区。
