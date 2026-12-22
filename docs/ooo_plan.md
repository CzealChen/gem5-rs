# 乱序执行（OOO）模型计划

[P7 收尾与验收](p7_plan.md) · [项目范围](PLAN.md) · [文档索引](README.md) · [运行与验证](workflows.md) · [检查点契约](checkpoint.md)

## 目标与边界

在现有单核 RV64 平台上增加可配置的乱序执行 CPU 模型，沿用 [ArchState](../src/cpu/arch.rs)、[Machine](../src/machine.rs)、[事务协议](../src/memory.rs)、[缓存](../src/memory/cache.rs)和[分支预测框架](../src/cpu/predictor/mod.rs)。先保证精确提交与可验证的架构行为，再追求微架构吞吐。

首版非目标：多核与缓存一致性、SMP、宿主多线程仿真、新的 ISA 扩展、投机访问设备或 MMIO、保存未排空的投机微架构状态。

## gem5 源码参照

项目 [gem5.nix](../tools/gem5.nix) 固定对照版本为 gem5 26.0（`fed0e07e`）。设计以 O3 源码为参照，参数对照时以固定版本复核，不要求逐周期等价。

| gem5 源码 | 参照内容 |
| --- | --- |
| [BaseO3CPU.py](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/BaseO3CPU.py) | 流水宽度、阶段传递延迟、ROB/IQ/LQ/SQ、物理寄存器、预测器、store set 与缓存端口参数 |
| [RiscvCPU.py](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/arch/riscv/RiscvCPU.py) | `RiscvO3CPU` 在 `BaseO3CPU` 上只绑定 RISC-V 解码器、MMU 和中断 |
| [FUPool.py](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/FUPool.py)、[FuncUnitConfig.py](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/FuncUnitConfig.py) | 功能单元池与运算类的数量、延迟、是否流水 |
| [cpu.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/cpu.cc)、[cpu.hh](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/cpu.hh) | `bac → fetch → decode → rename → iew → commit` 执行顺序、时间缓冲、`tryDrain` 和排空条件 |
| [rename.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rename.cc)、[rename_map.hh](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rename_map.hh)、[free_list.hh](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/free_list.hh)、[rob.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rob.cc) | 物理寄存器映射、空闲表、ROB 分配与按 `squashWidth` 冲刷 |
| [inst_queue.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc)、[iew.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/iew.cc) | 发射队列唤醒/选择、功能单元分派、写回宽度和内存指令派发 |
| [lsq_unit.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc)、[mem_dep_unit.hh](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/mem_dep_unit.hh)、[store_set.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/store_set.cc) | LSQ 翻译/请求/响应状态、store 前递、load 越序违规检测与重放、store-set 访存依赖预测 |
| [commit.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/commit.cc)、[bac.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/bac.cc)、[ftq.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/ftq.cc) | 精确提交、陷入/中断冲刷、提交时训练预测器、可选解耦取指目标队列 |

实现时只借用模型结构、参数语义和状态责任划分，不复制 gem5 的 C++ 类层次。每个对照参数在配置和测试中注明对应的 gem5 字段；未实现的 SMT、浮点/向量、解耦前端等参数不出现在公开配置中。

## 当前基础与前置整理

事务层已经支持多个在途请求、稳定请求 ID 和乱序响应，缓存有 `demand_slots` 与 `mshr`，CPU 只需提供有界的 `request_window`。[riscv.rs](../src/riscv.rs) 的 `Decoded::execute`/`Pending::complete` 提供纯执行结果，[arch.rs](../src/cpu/arch.rs) 的 `retire` 和 `Machine` 的 `prepare`/`commit` 已把提交与其他状态分开。

写 OOO 前先完成三项整理，避免复制五级核的实现：

- 把 [前端取指与返回缓冲](../src/cpu/pipeline/frontend.rs)、[取指/数据翻译与 walker 跟踪](../src/cpu/pipeline/translation.rs) 从 `FiveStageCore` 中抽出，形成可被两种核复用的组件；地址翻译仍由 `Machine` 拥有 TLB 和页表状态。
- 抽出分支预测配置和训练接口；OOO 在提交时通过预测器更新接口训练，并为未决分支保存投机历史快照与冲刷点（对应 gem5 `BPredUnit::update/squash` 的调用位置）。
- 把核类型与配置从 `five_stage: bool` 改为显式核模型枚举，见下节。

## 配置设计

### 核选择

Python 侧继续用冻结 dataclass 作为公开入口：保留 `BlockingCore`、`FiveStageCore`，新增 `OutOfOrderCore`，三者共享 `_CoreConfig` 的 ELF、栈、时钟、机器模式、Sv39、实验配置和差分配置。Board 图中 Core 节点序列化显式模型类型与对应配置，不再使用布尔开关。

前端与预测器中两种核共用的参数抽成共享配置结构，序列化保持现有字段名，避免无意义的配置快照变化。默认值仍只由 Rust 定义，经 `configuration_defaults()` 和 [config_defaults.py](../tools/config_defaults.py) 生成 [_defaults.py](../python/gem5rs/_defaults.py)，由[默认值验收](../tests/e2e/configuration_defaults.py)核对。

### OutOfOrderConfig

[默认值](../src/cpu/ooo.rs)与[具名预设 OutOfOrderConfig.gem5_o3()](../python/gem5rs/_types.py)分离。对照固定版本 [BaseO3CPU](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/BaseO3CPU.py)、[IQUnit](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/IQUnit.py)、[功能单元](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/FuncUnitConfig.py)、[操作默认值](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/FuncUnit.py)、[预测器](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/BranchPredictor.py)及[取指约束](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/fetch.cc#L149-L154)。下表中相同数值沿用原单位，差异列仅说明可比范围。预设与默认均不启用本地预测表。gem5 支路保留 TournamentBP。

[装配快照](../tests/e2e/workflows.py)覆盖全部本地字段。行为验证入口为[时序](../src/cpu/ooo/tests/timing.rs)、[取指、预测与执行](../src/cpu/ooo/tests.rs)、[访存](../src/board/tests/access.rs)、[陷入](../src/cpu/ooo/tests/traps.rs)。表内数值不代表各资源均已达到饱和。

| gem5 字段 | 原值 | 预设字段 | 范围与差异 | 验证 |
| --- | --- | --- | --- | --- |
| `fetchWidth` | 8 条/拍 | `fetch_width` | 同上限，动态 RV64 指令与微操作粒度有别 | 时序 |
| `decodeWidth` | 8 条/拍 | `decode_width` | 同上限，动态 RV64 指令与微操作粒度有别 | 时序 |
| `renameWidth` | 8 条/拍 | `rename_width` | 同上限，动态 RV64 指令与微操作粒度有别 | 时序 |
| `dispatchWidth` | 8 条/拍 | `dispatch_width` | 同上限，动态 RV64 指令与微操作粒度有别 | 时序 |
| `issueWidth` | 8 条/拍 | `issue_width` | 同上限，动态 RV64 指令与微操作粒度有别 | 时序 |
| `wbWidth` | 8 条/拍 | `wb_width` | 同上限，动态 RV64 指令与微操作粒度有别 | 时序 |
| `commitWidth` | 8 条/拍 | `commit_width` | 同上限，动态 RV64 指令与微操作粒度有别 | 时序 |
| `fetchBufferSize` | 64 B | `fetch_buffer_bytes` | 32 B，受平台缓存行限制 | 取指 |
| `fetchQueueSize` | 32 项 | `fetch_queue_entries` | 相同容量，单线程 | 取指 |
| `无` | 无 | `fetch_depth` | 32 条，前端合计上限，非 gem5 FTQ | 取指 |
| `numROBEntries` | 192 项 | `rob_entries` | 同容量，单 ROB | 时序 |
| `IQUnit.numEntries` | 64 项 | `issue_queue_entries` | 相同数值，本地访存直接进 LSQ | 时序 |
| `LQEntries` | 32 项 | `load_queue_entries` | 同容量，写缓冲另计 | 访存 |
| `SQEntries` | 32 项 | `store_queue_entries` | 同容量，写缓冲另计 | 访存 |
| `numPhysIntRegs` | 256 个 | `physical_registers` | 仅整数，含架构映射 | 时序 |
| `fetchToDecodeDelay` | 1 拍 | `fetch_to_decode_delay` | 同延迟，使用到期队列 | 时序 |
| `decodeToRenameDelay` | 1 拍 | `decode_to_rename_delay` | 同延迟，使用到期队列 | 时序 |
| `iewToCommitDelay` | 1 拍 | `iew_to_commit_delay` | 同延迟，使用到期队列 | 时序 |
| `renameToIEWDelay` | 2 拍 | `rename_to_iew_delay` | 同延迟，按目的队列预留 | 时序 |
| `iewToFetchDelay` | 1 拍 | `iew_to_fetch_delay` | 重定向反馈，回收可能重叠 | 时序 |
| `commitToFetchDelay` | 1 拍 | `commit_to_fetch_delay` | 重定向反馈，回收可能重叠 | 时序 |
| `squashWidth` | 未指定 | `squash_width` | 默认一拍全回收 | 时序 |
| `trapLatency` | 13 拍 | `trap_latency` | 相同数值，起算边沿见 E1 | 陷入 |
| `fetchTrapLatency` | 1 拍 | `fetch_trap_latency` | 相同数值，起算边沿见 E1 | 陷入 |
| `IntALU.count` | 6 个 | `alu_units` | 同启动间隔，控制流共享 | 执行 |
| `IntALU.opLat` | 1 拍 | `alu_latency` | 同启动间隔，控制流共享 | 执行 |
| `IntALU.pipelined` | 是 | `alu_pipelined` | 同启动间隔，控制流共享 | 执行 |
| `IntMultDiv.count` | 2 个 | `multiply_divide_units` | 乘除共享 | 时序 |
| `IntMult.opLat` | 3 拍 | `multiply_latency` | 同延迟及启动间隔 | 执行 |
| `IntMult.pipelined` | 是 | `multiply_pipelined` | 同延迟及启动间隔 | 执行 |
| `IntDiv.opLat` | 20 拍 | `divide_latency` | 占用至完成 | 时序 |
| `IntDiv.pipelined` | 否 | `divide_pipelined` | 占用至完成 | 时序 |
| `RdWrPort.count` | 4 个 | `memory_units` | 共享发射名额，未含外部背压 | 执行 |
| `cacheLoadPorts` | 200 次/拍 | `cache_load_ports` | 本地约束发射，缓存自行仲裁 | 执行 |
| `cacheStorePorts` | 200 次/拍 | `cache_store_ports` | 本地约束发射，缓存自行仲裁 | 执行 |
| `LFSTSize` | 1024 项 | `lfst_entries` | 本地按表项计，索引及违例检测有别 | 访存 |
| `SSITSize` | 1024（MemorySize） | `ssit_entries` | 本地按表项计，索引及违例检测有别 | 访存 |
| `SSITAssoc` | 1 路 | `ssit_assoc` | 本地按表项计，索引及违例检测有别 | 访存 |
| `store_set_clear_period` | 250000 次访存 | `store_set_clear_period` | 本地按表项计，索引及违例检测有别 | 访存 |
| `branchPred.conditionalBranchPred` | TournamentBP | `direction_predictor` | 不等价，配对双方关闭动态预测 | 预测 |
| `TournamentBP.localPredictorSize` | 2048 项 | `direction_entries` | 不等价，配对双方关闭动态预测 | 预测 |
| `TournamentBP.localHistoryTableSize` | 2048 项 | `history_bits` | 不等价，配对双方关闭动态预测 | 预测 |
| `SimpleBTB.numEntries` | 4096 项 | `btb_entries` | 不等价，配对双方关闭动态预测 | 预测 |
| `ReturnAddrStack.numEntries` | 16 项 | `return_stack_entries` | 不等价，配对双方关闭动态预测 | 预测 |

gem5 的 `issueToExecuteDelay`、`renameToROBDelay`、双向时间缓冲、独立 System 单元、`LSQDepCheckShift`、`LSQCheckLoads` 均无一对一配置。本地对地址区间查重叠，串行操作在提交边界执行。

校验覆盖：各容量和宽度必须为正；物理寄存器必须覆盖架构寄存器和在途目的寄存器需求；请求窗口必须由 ROB、LSQ、取指和 Sv39 walker 推导出有限上界；`request_window` 必须在图构建阶段能够算出。配置进入 Board 快照和 checkpoint 身份，恢复时配置不一致必须拒绝。

类型与配置验收沿用现有方式：在 [valid.py](../tests/typing/valid.py) 增加构造与连线用例，在 [check.py](../tests/typing/check.py) 增加应拒绝的类型用例；Rust 图测试覆盖非法组合和请求窗口上界。

## 模型结构

### 阶段与前端

按 gem5 的 `bac → fetch → decode → rename → iew → commit` 阶段组织单线程流水线，阶段之间使用显式时间缓冲（`StageQueue` 的延迟队列）和 skid buffer 保存延迟与背压；当前已为 fetch/decode/dispatch(rename)/issue/commit 之间的正向边界和两条重定向退路提供可配置延迟，阶段方法仍在同一 Wake 内顺序调用。非解耦前端使用按字节 `FetchBuffer`、取指块队列 `FetchTargetQueue`（FTQ）和按指令 fetch queue：BAC/BPU 在取指阶段完成预测并推进投机历史，每条已取指令携带取指历史快照供分支/访存违规/陷入冲刷回滚；取指块按预测路径拆分，字节缓冲与队列容量分别由配置限制。

### 重命名、ROB 与派发

译码后按程序顺序为每条指令分配 ROB 项：记录 PC、指令字、目的物理寄存器、旧映射、操作数标签、故障/异常候选和访存槽位。寄存器重命名维护映射表、空闲表和提交时的旧映射恢复点；分支、异常、中断和 `FENCE.I` 触发按 ROB 年龄的冲刷，年轻指令不修改架构状态。冲刷一次可处理全部年轻项，或按 `squash_width` 分批；年轻项标记为已冲刷并继续排空到提交端。

### 发射、执行与写回

IEW 通过显式 dispatch queue 接收 rename 结果，并按指令类别路由到 IQ 或 LSQ：IQ 按运算类/FU 分组保存非访存指令，LSQ 独立保存 load/store/有序原子指令及其操作数、翻译 walk 与访存生命周期；每周期在 IQ 各分组和 LSQ 间按程序顺序仲裁最老的就绪候选，受 `issue_width` 限制。功能单元池按运算类给出数量、延迟和流水属性，结果写回通过共享物理寄存器 ready/value 数组同时向 ROB、IQ 与 LSQ 广播唤醒。整数执行直接使用 `Decoded::execute` 的操作数接口；地址计算、load 值、分支结果都通过统一的唤醒广播。分支只在解决时重定向前端，预测器表在退休点训练，条件分支的投机历史在取指阶段推进并在解决、访存违规或陷入冲刷时回滚到对应快照，提交时推进 committed_history。

### 访存与排序

load/store 队列按程序顺序分配、按年龄跟踪别名。首版 load 在更老 store 的地址全部确定且不重叠时发出，重叠时等待完整覆盖的前递或重放；store 的数据和地址早算但写回发生在提交之后。随后按 gem5 `LSQUnit`/`MemDepUnit` 的语义加入 load 越序违规检测、重放和 store-set 访存依赖预测，确保违规的年轻 load 被冲刷并重新执行。设备与 MMIO 访问、`FENCE`、`FENCE.I`、原子操作、CSR 和系统指令只在提交边界执行或作为串行化指令排空后执行；`Pending` 的故障先记入 ROB，到退休时才进入 `ArchState::handle_fault`。

### 提交与精确异常

提交阶段按 ROB 顺序退休至多 `commit_width` 条指令，逐条调用 `ArchState::retire` 与必要的 `Machine::commit`，同时维护 `CoreReport`、ROI、trace、observer 和退休预算。中断在提交边界且 ROB 无更老未决异常时采样；WFI 只在排空且满足现有时钟/中断契约时生效。同步异常、访存故障和中断都在此处触发一次陷入并恢复前端；`trap_latency`/`fetch_trap_latency` 若进入配置，作为时序参数与架构结果测试分开验证。

### Checkpoint

首版采用完全排空边界：`checkpoint_ready` 要求 ROB、发射队列、LSQ、store buffer 和翻译 walker 均无在途工作且无未完成访存；保存 `ArchState`、`Machine`、预测器和翻译缓存状态。系统排空期间暂停新取指并让 OOO 继续退休。该边界与 gem5 O3 `tryDrain` 要求流水线与 LSQ 排空的契约一致；投机中的 ROB、物理寄存器和队列不进入快照，若以后需要不排空保存，再单独扩展序列化范围并更新契约。

### 统计与观察

[统计定义与桶名](../src/cpu/ooo/metrics.rs) · [逐拍采样](../src/cpu/ooo.rs) · [发射及单元占用](../src/cpu/ooo/iew.rs) · [公开类型](../python/gem5rs/_types.py) · [全程与 ROI 验收](../tests/e2e/pipeline.py)

`dispatched` 计 ROB 分配，`iew_dispatched` 计进入 IQ 或 LSQ。`invalidated` 在冲刷边界计数，`squashed` 在实际回收时计数。`*_unit_cycles` 按不可再次启动的单元累计，流水化单元一次启动计一拍。WFI 睡眠沿用[架构层](../src/cpu/arch.rs)的 tick 统计，不计入活动采样。

## 实施顺序与验收

| 里程碑 | 内容 | 通过条件 |
| --- | --- | --- |
| M0 配置与接口 | 显式核模型配置、共享前端/预测器/翻译组件抽取、Python 类型与默认值、图校验与快照；记录 gem5 参数映射和版本 | 现有 Blocking/FiveStage 行为与时序不变；类型验收、默认值检查和定向回归通过 |
| M1 精确提交流水线 | BAC/Fetch/Decode/Rename/IEW/Commit 骨架与阶段缓冲；重命名、ROB、发射队列；先以单宽度或最小宽度运行；串行化特权/CSR/FENCE/原子/设备访问；精确异常与中断 | 定向时序测试、真实 RAM 的 Board 测试、与 Spike 的架构结果一致；checkpoint 排空与恢复通过 |
| M2 分支投机与恢复 | 预测器接入、投机历史保存与回滚、提交时训练、错误路径故障抑制、WFI/中断/陷入恢复 | 分支、嵌套重定向、自修改代码与特权探针通过；恢复统计守恒 |
| M3 乱序访存 | LSQ、store→load 前递、保守地址排序、提交后 store 释放、翻译与页故障、原子与屏障排序；随后加入违规检测、重放和 store-set 预测 | 无缓存与带缓存真实内存、并发响应、故障/重试、LR/SC 与 checkpoint 用例通过；违规重放计数与统计守恒 |
| M4 宽度与性能 | 启用多宽度、多功能单元、`squash_width` 与资源/延迟参数校验、完整 OOO 统计；用 gem5 参考预设固定 ELF/频率/内存做配对测量并归档 | 安装包 strict mypy、类型/默认值验收、完整定向回归和对照测量完成；不宣称未测参数最优 |

每个里程碑先用失败测试证明缺口，再实现并运行定向回归。架构正确性优先使用相同 ELF 对照 Blocking、FiveStage 和 Spike 的提交轨迹、写回与内存效果；性能比较固定 ELF、时钟、内存层次和 ROI，原始结果与配置留档。不自动提交，改动按可独立回滚的行为拆分。

## 当前实现进度

以 [P7 验收记录](p7_plan.md#验收记录)为准。按任务查阅[核与配置](../src/cpu/ooo.rs)、[提交与陷入](../src/cpu/ooo/commit.rs)、[冲刷回收](../src/cpu/ooo/recovery.rs)、[核内用例](../src/cpu/ooo/tests.rs)、[时序测试](../src/cpu/ooo/tests/timing.rs)和[安装包差分](../tests/e2e/privileged_core.py)。

## 已定决策与后续选择

- 首版 checkpoint 以完全排空为保存边界，不序列化投机状态。
- 预测器在提交时训练；条件分支在取指时保存投机历史快照并按预测方向推进，冲刷或陷入时按最老受影响分支或已提交历史回滚。
- 未实现和未验证的配置值在图构建阶段拒绝，不预留空开关。
- 默认配置先保持最小可执行语义，gem5 对照使用具名参考预设；测量确认后再定义性能预设。
- gem5 参数映射必须注明源码 commit；本地 checkout 与固定对照版本不同时，以对照版本复核数值。

多宽度与六条阶段延迟已落地。其余时序、参考配置和兼容性验收见 [P7 计划](p7_plan.md)。
