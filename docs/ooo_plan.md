# 乱序执行（OOO）模型计划

[项目范围](PLAN.md) · [文档索引](README.md) · [运行与验证](workflows.md) · [检查点契约](checkpoint.md)

## 目标与边界

在现有单核 RV64 平台上增加可配置的乱序执行 CPU 模型，沿用 [ArchState](../src/cpu/arch.rs)、[Machine](../src/machine.rs)、[事务协议](../src/memory.rs)、[缓存](../src/memory/cache.rs)和[分支预测框架](../src/cpu/pipeline/predictor/mod.rs)。先保证精确提交与可验证的架构行为，再追求微架构吞吐。

首版非目标：多核与缓存一致性、SMP、宿主多线程仿真、新的 ISA 扩展、投机访问设备或 MMIO、保存未排空的投机微架构状态。

## gem5 源码参照

本地 gem5 checkout 为 commit `9d368896ce`（`v26.0.0.0-3-g9d368896ce`）；项目 [gem5.nix](../tools/gem5.nix) 固定对照版本为 gem5 26.0（`fed0e07e`）。设计以 O3 源码为参照，参数对照时以固定版本复核，不要求逐周期等价。

| gem5 源码 | 参照内容 |
| --- | --- |
| [BaseO3CPU.py](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/BaseO3CPU.py) | 流水宽度、阶段传递延迟、ROB/IQ/LQ/SQ、物理寄存器、预测器、store set 与缓存端口参数 |
| [RiscvCPU.py](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/arch/riscv/RiscvCPU.py) | `RiscvO3CPU` 在 `BaseO3CPU` 上只绑定 RISC-V 解码器、MMU 和中断 |
| [FUPool.py](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/FUPool.py)、[FuncUnitConfig.py](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/FuncUnitConfig.py) | 功能单元池与运算类的数量、延迟、是否流水 |
| [cpu.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/cpu.cc)、[cpu.hh](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/cpu.hh) | `bac → fetch → decode → rename → iew → commit` 执行顺序、时间缓冲、`tryDrain` 和排空条件 |
| [rename.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/rename.cc)、[rename_map.hh](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/rename_map.hh)、[free_list.hh](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/free_list.hh)、[rob.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/rob.cc) | 物理寄存器映射、空闲表、ROB 分配与按 `squashWidth` 冲刷 |
| [inst_queue.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/inst_queue.cc)、[iew.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/iew.cc) | 发射队列唤醒/选择、功能单元分派、写回宽度和内存指令派发 |
| [lsq_unit.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/lsq_unit.cc)、[mem_dep_unit.hh](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/mem_dep_unit.hh)、[store_set.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/store_set.cc) | LSQ 翻译/请求/响应状态、store 前递、load 越序违规检测与重放、store-set 访存依赖预测 |
| [commit.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/commit.cc)、[bac.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/bac.cc)、[ftq.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/cpu/o3/ftq.cc) | 精确提交、陷入/中断冲刷、提交时训练预测器、可选解耦取指目标队列 |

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

配置按职责分组，字段命名使用项目 Python 风格，并在注释和测试中对应到 gem5 参数；公开字段必须对应已经实现的模型行为，尚未实现的取值在校验阶段拒绝，不能静默忽略。

| 组 | 字段 | gem5 对应与说明 |
| --- | --- | --- |
| 宽度 | `fetch_width`、`decode_width`、`rename_width`、`dispatch_width`、`issue_width`、`wb_width`、`commit_width`、`squash_width` | `fetchWidth`/`decodeWidth`/`renameWidth`/`dispatchWidth`/`issueWidth`/`wbWidth`/`commitWidth`，可选 `squashWidth`；`squash_width` 未设置时按一次冲刷处理 |
| 缓冲 | `rob_entries`、`issue_queue_entries`、`load_queue_entries`、`store_queue_entries`、`physical_registers`、`fetch_buffer_bytes`、`fetch_queue_entries` | `numROBEntries`、`IQUnit.numEntries`、`LQEntries`/`SQEntries`、`numPhysIntRegs`、`fetchBufferSize`/`fetchQueueSize` |
| 阶段时序 | 各阶段正向/反向延迟、`trap_latency`、`fetch_trap_latency`、`back_com_size`、`forward_com_size` | 对应 `BaseO3CPU.py` 的 `*To*Delay`、`trapLatency`、`fetchTrapLatency`、`backComSize`/`forwardComSize`；首版只实现实际使用的延迟，未实现字段拒绝 |
| 前端与预测 | `fetch_depth`、`fetch_buffer_entries`、`lookup_cycles`、`lookup_interval`、`feedback_cycles`、`btb_entries`、`direction_entries`、`direction_predictor`、`return_stack_entries`、`history_bits` | 复用五级核预测器接口；gem5 默认 `TournamentBP`，项目默认不照搬，参考预设显式指定 |
| 执行 | 各运算类的 `count`、`latency`、`pipelined` | 对应 `FUPool`/`FuncUnitConfig`；RISC-V 整数子集参照 `DefaultFUPool` 的 `IntALU`、`IntMultDiv`、`System` 单元 |
| 访存依赖 | `lsq_dep_check_shift`、`lsq_check_loads`、store-set 表容量/相联度/清理周期、`cache_load_ports`、`cache_store_ports` | 对应 `LSQDepCheckShift`、`LSQCheckLoads`、`LFSTSize`/`SSITSize`/`SSITAssoc`/`store_set_clear_period`、`cacheLoadPorts`/`cacheStorePorts`；M3 先验证保守排序，再在模型语义和统计齐全后公开预测器参数 |

命名预设：默认配置保持当前可执行的最小配置；另提供与 gem5 `BaseO3CPU.py` 对齐的参考预设，记录固定源码版本（本地检查为 `9d368896ce`，项目对照版本为 `fed0e07e`）。参考预设的参照值包括：宽度 8、`fetchBufferSize=64`、`fetchQueueSize=32`、ROB 192、IQ 64、LQ/SQ 32、物理整数寄存器 256、整数功能单元 `IntALU×6`/`IntMultDiv×2`（乘法 3 周期、除法 20 周期且不流水）/`System×1`、默认 `TournamentBP`、`trapLatency=13`、`fetchTrapLatency=1`。不复制 SMT、浮点/向量、解耦 FTQ 参数。

校验覆盖：各容量和宽度必须为正；物理寄存器必须覆盖架构寄存器和在途目的寄存器需求；请求窗口必须由 ROB、LSQ、取指和 Sv39 walker 推导出有限上界；`request_window` 必须在图构建阶段能够算出。配置进入 Board 快照和 checkpoint 身份，恢复时配置不一致必须拒绝。

类型与配置验收沿用现有方式：在 [valid.py](../tests/typing/valid.py) 增加构造与连线用例，在 [check.py](../tests/typing/check.py) 增加应拒绝的类型用例；Rust 图测试覆盖非法组合和请求窗口上界。

## 模型结构

### 阶段与前端

按 gem5 的 `bac → fetch → decode → rename → iew → commit` 阶段组织单线程流水线，阶段之间使用显式时间缓冲（time buffer）和 skid buffer 保存延迟与背压。首版关闭解耦前端（gem5 `decoupledFrontEnd=false`），预测在取指阶段驱动，BAC/BPU 更新接口保留为独立组件；后续再评估 FTQ。取指返回经现有预测器得到后继 PC 的指令流。

### 重命名、ROB 与派发

译码后按程序顺序为每条指令分配 ROB 项：记录 PC、指令字、目的物理寄存器、旧映射、操作数标签、故障/异常候选和访存槽位。寄存器重命名维护映射表、空闲表和提交时的旧映射恢复点；分支、异常、中断和 `FENCE.I` 触发按 ROB 年龄的冲刷，年轻指令不修改架构状态。冲刷一次可处理全部年轻项，或按 `squash_width` 分批；年轻项标记为已冲刷并继续排空到提交端。

### 发射、执行与写回

发射队列保存操作数标签，标签就绪后按配置宽度选择可发射指令；功能单元池按运算类给出数量、延迟和流水属性，结果写回并同时唤醒 ROB 和发射队列。整数执行直接使用 `Decoded::execute` 的操作数接口；地址计算、load 值、分支结果都通过统一的唤醒广播。分支只在解决时重定向前端，预测器表在退休点训练，条件分支的投机历史在派发时推进并在解决或冲刷时回滚到对应快照。

### 访存与排序

load/store 队列按程序顺序分配、按年龄跟踪别名。首版 load 在更老 store 的地址全部确定且不重叠时发出，重叠时等待完整覆盖的前递或重放；store 的数据和地址早算但写回发生在提交之后。随后按 gem5 `LSQUnit`/`MemDepUnit` 的语义加入 load 越序违规检测、重放和 store-set 访存依赖预测，确保违规的年轻 load 被冲刷并重新执行。设备与 MMIO 访问、`FENCE`、`FENCE.I`、原子操作、CSR 和系统指令只在提交边界执行或作为串行化指令排空后执行；`Pending` 的故障先记入 ROB，到退休时才进入 `ArchState::handle_fault`。

### 提交与精确异常

提交阶段按 ROB 顺序退休至多 `commit_width` 条指令，逐条调用 `ArchState::retire` 与必要的 `Machine::commit`，同时维护 `CoreReport`、ROI、trace、observer 和退休预算。中断在提交边界且 ROB 无更老未决异常时采样；WFI 只在排空且满足现有时钟/中断契约时生效。同步异常、访存故障和中断都在此处触发一次陷入并恢复前端；`trap_latency`/`fetch_trap_latency` 若进入配置，作为时序参数与架构结果测试分开验证。

### Checkpoint

首版采用完全排空边界：`checkpoint_ready` 要求 ROB、发射队列、LSQ、store buffer 和翻译 walker 均无在途工作且无未完成访存；保存 `ArchState`、`Machine`、预测器和翻译缓存状态。系统排空期间暂停新取指并让 OOO 继续退休。该边界与 gem5 O3 `tryDrain` 要求流水线与 LSQ 排空的契约一致；投机中的 ROB、物理寄存器和队列不进入快照，若以后需要不排空保存，再单独扩展序列化范围并更新契约。

### 统计与观察

不把 OOO 行为塞进五级核的 `PipelineStatistics`。`CpuStatistics.out_of_order` 暴露独立类型 `OutOfOrderStatistics`，实现见 [ooo.rs](../src/cpu/ooo.rs)，Python 解码见 [_wire.py](../python/gem5rs/_wire.py)。当前字段来自每个有效 `Wake` 边沿的真实状态：`cycles`、已派发/已提交指令、取指等待与 walk 等待、ROB/发射队列/物理寄存器满停顿、取指队列空/满与串行停顿、发射空闲/停顿、访存排序/store buffer 等待事件、load 越序违规重放、功能单元等待事件、写回停顿周期、store-set 预测/等待事件、load 前递/发送/完成、store 提交与写回、分支重定向，以及 ROB、发射队列、store buffer、取指缓冲的占用直方图。ROI 分层统计沿用现有 `region_layers`；OOO 的 `pipeline` 保持 `None`。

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

初始实现已包含可配置的 `OutOfOrderCore`、`OutOfOrderConfig`、ROB/物理寄存器重命名、发射队列、按宽度发射与提交、提交时预测器训练、派发时推进的条件分支投机历史及冲刷/陷入回滚、提交边界冲刷、串行化特权/停顿指令处理以及真实 Board 接入。当前支持可配置的前端宽度与执行资源：`fetch_width` 取指按对齐的多指令块请求（最多 16 字节，按预测路径拆分指令并按序入队），`decode_width` 将取指队列转成已译码队列，`rename_width` 与 `dispatch_width` 限制每周期重命名/派发条数，`issue_width`、`wb_width`、`commit_width` 分别限制发射、写回和提交；执行按 `alu_units`/`alu_latency`、共享 `multiply_divide_units` 与 `multiply_latency`/`divide_latency`、`memory_units` 建模功能单元占用与操作延迟，除 store 外的结果通过写回队列按宽度写回。所有宽度与资源字段默认值保持最小配置，参考预设可覆盖为 gem5 默认值；多个 RAM load 可以越过未决分支和彼此并行发出。物理模式下 store 可以提前计算地址与数据并暂存在 ROB，load 只等待地址未解析或地址真实重叠的更老 store；未提交 store 在完整覆盖 load 时可直接前递，部分覆盖仍等待。load 可越过地址尚未解析的更老 store；store 地址解析后按 gem5 `LSQUnit::checkViolations`/`IEW::squashDueToMemOrder` 的语义检测重叠，冲刷并重放最老的违规 load。违规 store/load PC 会更新 gem5 [store_set.rs](../src/cpu/ooo/store_set.rs) 风格的 SSIT/LFST 预测表，后续同 PC 的 load 在预测 store 尚未解析时等待，减少重复重放；默认表参数采用 gem5 的 1024 项 LFST、1024 项 SSIT（默认相联度 1）和 250000 次 store 清理周期，现已通过 `lfst_entries`、`ssit_entries`、`ssit_assoc`、`store_set_clear_period` 公开并校验。带地址翻译或机器模式的 store 仍在 ROB 队头执行，load 也不越过更老未解析 store，避免投机页表 A/D 更新破坏精确可见性；机器模式下串行化指令提交前等待 store buffer 排空，保证页表写入对翻译可见。RAM store 提交后进入 store buffer 异步写回，load 也可从已提交 store buffer 前递或等待部分覆盖的 store 排空；设备/MMIO 访问仍在队头同步执行。已支持 Sv39 取指/数据页表遍历、异常与中断、排空边界 Checkpoint 保存/恢复；Sv39 与特权探针通过 Spike 差分（无缓存和 L1）。已暴露 OOO 停顿/占用/访存/前递/违规、功能单元等待、写回停顿及 store-set 预测统计；`lfst_entries`、`ssit_entries`、`ssit_assoc`、`store_set_clear_period`、各整数运算类的 `pipelined` 开关以及 `cache_load_ports`/`cache_store_ports` 均已公开并校验，当前 OOO 核心建模差距已补齐；`squash_width` 和具名 gem5 参考预设作为后续可选扩展。

## 已定决策与后续选择

- 首版 checkpoint 以完全排空为保存边界，不序列化投机状态。
- 预测器在提交时训练；条件分支在派发时保存投机历史快照并按预测方向推进，冲刷或陷入时按最老受影响分支或已提交历史回滚。
- 未实现和未验证的配置值在图构建阶段拒绝，不预留空开关。
- 默认配置先保持最小可执行语义，gem5 对照使用具名参考预设；测量确认后再定义性能预设。
- gem5 参数映射必须注明源码 commit；本地 checkout 与固定对照版本不同时，以对照版本复核数值。

待实现期间确认的问题：多宽度是否与首版同批交付、阶段延迟参数的首版覆盖范围、哪些资源默认值进入参考配置，以及分支预测配置与五级核共享后的序列化兼容范围。
