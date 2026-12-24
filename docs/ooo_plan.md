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

## 配置设计

### 核选择

[公开类型](../python/gem5rs/_types.py)中的 `BlockingCore`、`FiveStageCore` 和 `OutOfOrderCore` 共享平台与实验配置。[图快照](../src/board/graph.rs)使用 `five_stage` 与 `out_of_order` 区分核。有效配置见[基准工作流](../tests/e2e/workflows.py)。[Rust 默认值](../src/cpu/ooo.rs)经[生成器](../tools/config_defaults.py)导出到 [Python](../python/gem5rs/_defaults.py)，由[安装包验收](../tests/e2e/configuration_defaults.py)核对。

### OutOfOrderConfig

[默认值](../src/cpu/ooo.rs)由 [OutOfOrderConfig()](../python/gem5rs/_types.py) 和 `--core out-of-order` 共享。原单宽前端通过 `OutOfOrderConfig.minimal()` 选择。对照固定版本 [BaseO3CPU](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/BaseO3CPU.py)、[IQUnit](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/IQUnit.py)、[功能单元](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/FuncUnitConfig.py)、[操作默认值](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/FuncUnit.py)、[预测器](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/BranchPredictor.py)及[取指约束](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/fetch.cc#L149-L154)。下表中相同数值沿用原单位，差异列仅说明可比范围。本地默认启用动态预测。取指请求在翻译完成后受[指令端口](../src/memory/access.rs)的缓存行及映射范围限制。普通指令忽略旧映射留下的跳转目标。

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
| `IQUnit.numEntries` | 64 项 | `issue_queue_entries` | 运算和访存共用，含派发预留 | 时序 |
| `LQEntries` | 32 项 | `load_queue_entries` | 提交授权到达 IEW 或冲刷时释放 | 访存 |
| `SQEntries` | 32 项 | `store_queue_entries` | 预留、执行和提交后等待回收共用容量 | 访存 |
| `numPhysIntRegs` | 256 个 | `physical_registers` | 仅整数，含架构映射 | 时序 |
| `fetchToDecodeDelay` | 1 拍 | `fetch_to_decode_delay` | 同延迟，使用到期队列 | 时序 |
| `decodeToRenameDelay` | 1 拍 | `decode_to_rename_delay` | 同延迟，使用到期队列 | 时序 |
| `iewToCommitDelay` | 1 拍 | `iew_to_commit_delay` | 到达拍末标记完成，下拍开始可退休 | 时序 |
| `issueToExecuteDelay` | 1 拍 | `issue_to_execute_delay` | 发射后到执行阶段的独立延迟 | 时序 |
| `renameToIEWDelay` | 2 拍 | `rename_to_iew_delay` | 同延迟，按目的队列预留 | 时序 |
| `renameToROBDelay` | 1 拍 | `rename_to_rob_delay` | 从预留到 ROB 驻留 | 时序 |
| `iewToRenameDelay` | 1 拍 | `iew_to_rename_delay` | IQ、LQ、SQ 空槽反馈 | 时序 |
| `commitToRenameDelay` | 1 拍 | `commit_to_rename_delay` | ROB 空槽反馈和映射回收 | 时序 |
| `commitToIEWDelay` | 1 拍 | `commit_to_iew_delay` | 读队列回收和缓冲写授权 | 访存 |
| `iewToFetchDelay` | 1 拍 | `iew_to_fetch_delay` | 重定向反馈，回收可能重叠 | 时序 |
| `commitToFetchDelay` | 1 拍 | `commit_to_fetch_delay` | 重定向反馈，回收可能重叠 | 时序 |
| `squashWidth` | 未指定 | `squash_width` | 默认一拍完成标记，队头按序移除 | 时序 |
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
| `cacheLoadPorts` | 200 次/拍 | `cache_load_ports` | 限制缓存读取，全覆盖前递只占访存单元 | 执行 |
| `cacheStorePorts` | 200 次/拍 | `cache_store_ports` | 限制普通写回及有序写请求，缓存自行仲裁 | 执行 |
| `LFSTSize` | 1024 项 | `lfst_entries` | 本地按表项计，索引及违例检测有别 | 访存 |
| `SSITSize` | 1024（MemorySize） | `ssit_entries` | 本地按表项计，索引及违例检测有别 | 访存 |
| `SSITAssoc` | 1 路 | `ssit_assoc` | 本地按表项计，索引及违例检测有别 | 访存 |
| `store_set_clear_period` | 250000 次访存 | `store_set_clear_period` | 本地按表项计，索引及违例检测有别 | 访存 |
| `branchPred.conditionalBranchPred` | TournamentBP | `direction_predictor` | 本地 [Tournament](../src/cpu/predictor/tournament.rs) 用局部历史与全局历史投票，按全局历史选择 | 预测 |
| `globalPredictorSize`、`choicePredictorSize` | 各 8192 项 | `direction_entries` | 全局方向表和选择表各 8192 项 | 预测 |
| 全局历史 | 全局表索引宽度 | `history_bits` | 取 13 位，对应 8192 项 | 预测 |
| `localPredictorSize`、`localHistoryTableSize` | 各 2048 项 | 由 `direction_entries` 派生 | 各取 `min(2048, direction_entries)` | 预测 |
| `SimpleBTB.numEntries` | 4096 项 | `btb_entries` | 同容量 | 预测 |
| `ReturnAddrStack.numEntries` | 16 项 | `return_stack_entries` | 同容量 | 预测 |

gem5 的双向时间缓冲、独立 System 单元、`LSQDepCheckShift`、`LSQCheckLoads` 均无一对一配置。本地对地址区间查重叠，串行操作在提交边界执行。

[构图校验](../src/board/graph.rs) · [接线与类型检查](../tests/typing/check.py) · [检查点契约](checkpoint.md)

## 模型结构

[共用架构状态](../src/cpu/arch.rs)、[预测器](../src/cpu/predictor/mod.rs)、[前递](../src/cpu/stores.rs)和[指令执行](../src/riscv.rs)由顺序核与乱序核共用。两种流水线各自管理前端和翻译请求的生命周期。

| 责任 | 实现与验收 |
| --- | --- |
| 取指、解码、寄存器重命名、ROB | [核心事件](../src/cpu/ooo.rs) · [前端](../src/cpu/ooo/frontend.rs) · [到期队列](../src/cpu/ooo/stages.rs) · [逐拍测试](../src/cpu/ooo/tests/timing.rs) |
| 派发、发射与功能单元 | [IEW](../src/cpu/ooo/iew.rs) · [IQ](../src/cpu/ooo/iq.rs) |
| 访存、重放与排序 | [LSQ](../src/cpu/ooo/lsq.rs) · [Store Set](../src/cpu/ooo/store_set.rs) · [板级访存](../src/board/tests/access.rs) |
| 提交、陷入和重定向 | [提交阶段](../src/cpu/ooo/commit.rs) · [回收](../src/cpu/ooo/recovery.rs) · [异常与中断](../src/cpu/ooo/tests/traps.rs) |

### 发射、执行与退休

参考 [IEW 的执行与写回](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/iew.cc#L1511-L1526)和 [Commit 的阶段顺序](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/commit.cc#L608-L631)。[本地发射](../src/cpu/ooo/iew.rs)先分配功能单元，运算保存操作数，访存保留 LSQ 源标签。执行到期后才能解析分支、翻译地址或发送请求。访存受阻后重新参加仲裁，缓存端口按实际执行拍计。冲刷立即取消受影响的待执行项和完成通知。

第 N 拍发射、执行延迟 d 大于零的 ALU 在 N+d 拍执行。执行拍计入功能单元延迟 L，最早在 N+d+L−1 拍争用写回端口，参见 [单拍操作与多拍完成事件](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc#L1016-L1051)。d 为零时沿用原先先写回再发射的顺序，最早在 N+L 拍写回。第 W 拍写回的结果可唤醒依赖指令。若 `iew_to_commit_delay` 为 c 且 c 大于零，[提交阶段](../src/cpu/ooo/commit.rs)在 W+c 拍选择退休项之后接收完成通知，最早 W+c+1 拍退休。显式零延迟保留当拍可见性。`minimal()` 将两个延迟均设为零。见[逐拍验证](../src/cpu/ooo/tests/timing.rs)和[板级请求与排空](../src/board/tests/access.rs)。

### 重命名与资源反馈

[访存派发](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/iew.cc#L1057-L1135)同时需要 IQ 和相应的 LQ 或 SQ。`issue_queue_occupancy` 包括派发队列中的预留、待发射的运算和未完成的访存。普通运算发射时归还 IQ，缓冲写在地址与数据就绪时归还。前递读、异步读、应答型写和原子操作保留到写回。参见 [gem5 的访存完成处理](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc#L1220-L1228)和[本地状态](../src/cpu/ooo/lsq.rs)。

[ROB 到达](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/commit.cc#L1298-L1326)与派发到 IEW 分别计时。Rename 立即预留 ROB 槽位，只有到达项计入 `rob_occupancy` 并可作为提交或有序访问的队头。到达前被撤销的项在回收期间也不计驻留。

[资源反馈](../src/cpu/ooo/feedback.rs)用当前占用加已释放但尚未反馈的数量实现 [Rename 的在途扣减](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rename.cc#L1212-L1255)。每项预留只扣一次。若第 N 拍释放，延迟 d 拍，最早在 N+d 拍的 Rename 复用。零延迟仍受本拍阶段顺序约束。`load_queue_occupancy` 包括预留和已退休但仍等候 IEW 授权的读。所有队列的占用统计均排除空槽反馈。

[旧映射回收](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rename.cc#L446-L490)在收到提交反馈的当拍 Rename 之后进行。默认第 N 拍提交，N+2 拍可重用旧物理寄存器。[冲刷](../src/cpu/ooo/recovery.rs)按宽度逆序恢复映射，最后一批完成后再经同一延迟归还错误路径的目的寄存器。`minimal()` 将 ROB 到达和资源反馈延迟均设为零，映射随提交或逐批回滚同步释放。见[逐拍测试](../src/cpu/ooo/tests/feedback.rs)。

### ROB 冲刷与移除

参照 [从队尾分批标记](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rob.cc#L307-L381)和 [从队头跳过失效项](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/commit.cc#L940-L970)。[重定向](../src/cpu/ooo/recovery.rs)立即撤销错误路径的执行、写回、完成通知与访存请求资格。每拍按 `squash_width` 从新到旧恢复映射，标记期间暂停退休。未到达的预留在处理时撤销，已驻留项仅保留序号，仍占 ROB。更老的重定向可以扩大撤销范围。

标记完成后，[提交阶段](../src/cpu/ooo/commit.rs)按序号合并有效队头和已标记项。移除失效项不消耗有效退休宽度，不提交架构状态。只有槽位真正腾出后才向 Rename 反馈。见[不同提交宽度下的逐拍容量测试](../src/cpu/ooo/tests/timing.rs)。

### 存储队列与写回

对照 gem5 26.0 的 [commitStores](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L832-L854)、[writebackStores](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L868-L886) 和 [completeStore](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1218-L1244)。普通 RAM 写入在重命名时预留 SQ，提交后等待授权。已提交的数据转入[写缓冲](../src/cpu/stores.rs)，仍占原来的 SQ 槽位。应答按请求 ID 匹配，队首连续完成的项一起回收。错误路径的未提交项随冲刷撤销。

[IEW 先尝试写回，再接收提交序号](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/iew.cc#L1535-L1589)。第 N 拍退休的写立即可供前递，延迟 d 大于零时最早在 N+d+1 拍发送，默认是 N+2。显式设置为零时可在退休当拍发送。[停机排空](../src/memory/system.rs)也遵守最早发送时间。

本地模型在[执行阶段](../src/cpu/ooo/iew.rs)计访存单元，在[写回阶段](../src/cpu/ooo.rs)计缓存写端口。独立写可以同时在途。字节范围重叠时，较新的写等待旧写应答，后续写不能越过它。受理和重试仍由[内存系统](../src/memory/system.rs)负责。设备与原子操作维持原有串行化规则。五级核仍只允许一笔缓冲写在途。

`store_queue_occupancy` 包含已预留、执行中和已提交但尚未回收的项。`store_buffer_occupancy` 是其中已提交的子集，包括已收到应答但等待队首回收的项。两者不能相加。全程同一观测点的 `stores_committed - store_writes_completed` 给出尚未收到应答的写入数。单个 ROI 可以确认先前区间提交的写入。

### 访存依赖与就绪仲裁

[前递判定](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1464-L1482)从较新的旧写开始查找。全覆盖可前递，[部分覆盖](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1608-L1647)需要重试。本地[加载队列](../src/cpu/ooo/lsq.rs)区分地址未知、等待部分覆盖解除、已执行访问和无访存结果。等待中的读允许地址不重叠的普通读先行。只有已经发出内存请求或完成前递的读参与[违规重放](../src/cpu/ooo/recovery.rs)，由最老的重叠读开始撤销。未完成的请求计取消，已经返回的请求保留完成计数。

本地请求发出后可能等待目标受理，因此写入在收到应答前继续参与前递。已应答的非队首写入仅保留容量，不再遮挡内存数据。[真实 RAM 和缓存测试](../src/board/tests/access.rs)覆盖延迟算址、反序应答、单项 MSHR 重试及单次退休。

[发射队列](../src/cpu/ooo/iq.rs)参考 [scheduleReadyInsts](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc#L949-L1096) 和 [wakeDependents](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc#L1169-L1197)。写回更新物理寄存器就绪位，同拍各操作类选出最老就绪项，与 LSQ 候选按序号仲裁。功能单元忙时本拍跳过该类，阻塞项不消耗发射宽度。`fu_wait_events` 计实际失败的资源申请，同拍不再反复计入同一忙类。见[逐拍验证](../src/cpu/ooo/tests/timing.rs)。

### Tournament 方向预测

参照 [gem5 的查询](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/tournament.cc#L133-L191)和[计数器训练](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/tournament.cc#L254-L298)。`PC >> 2` 索引局部历史，局部历史索引局部方向表。全局历史分别索引全局方向表与选择表。三组两位饱和计数器从 0 开始。提交时沿用查询时的索引和两票，只有两票不同时更新选择表。当前 OOO 对条件分支投机推进全局历史，局部历史在提交时推进。旧版 Tournament 存档缺少独立局部历史，需从新构建重新生成，参见[恢复契约](checkpoint.md)。

### 统计与观察

`fetch_trap_wait_cycles` 从取指故障已知后的首个可计费 CPU 边沿起算，包含同步故障的发现边沿，到期边沿不计。`fetch_walk_wait_cycles` 是 `fetch_wait_cycles` 中因取指页表遍历未完成而阻塞的部分，统计时不能重复相加。见[同步与异步故障](../src/cpu/ooo/tests/traps.rs)及[真实页表读取](../src/board/tests/access.rs)。

[统计定义与桶名](../src/cpu/ooo/metrics.rs) · [逐拍采样](../src/cpu/ooo.rs) · [发射及单元占用](../src/cpu/ooo/iew.rs) · [公开类型](../python/gem5rs/_types.py) · [全程与 ROI 验收](../tests/e2e/pipeline.py)

`dispatched` 计 ROB 分配，`iew_dispatched` 计进入 IQ 或 LSQ。`invalidated` 在冲刷边界计数，`squashed` 在分批标记和回滚时计数，已标记的驻留项在移除前继续计入 `rob_occupancy`。`*_unit_cycles` 按不可再次启动的单元累计，流水化单元一次启动计一拍。WFI 睡眠沿用[架构层](../src/cpu/arch.rs)的 tick 统计，不计入活动采样。

## 实施顺序与验收

| 里程碑 | 内容 | 通过条件 |
| --- | --- | --- |
| M0 配置与接口 | 显式核模型配置、共享前端/预测器/翻译组件抽取、Python 类型与默认值、图校验与快照；记录 gem5 参数映射和版本 | 现有 Blocking/FiveStage 行为与时序不变；类型验收、默认值检查和定向回归通过 |
| M1 精确提交流水线 | BAC/Fetch/Decode/Rename/IEW/Commit 骨架与阶段缓冲；重命名、ROB、发射队列；先以单宽度或最小宽度运行；串行化特权/CSR/FENCE/原子/设备访问；精确异常与中断 | 定向时序测试、真实 RAM 的 Board 测试、与 Spike 的架构结果一致；checkpoint 排空与恢复通过 |
| M2 分支投机与恢复 | 预测器接入、投机历史保存与回滚、提交时训练、错误路径故障抑制、WFI/中断/陷入恢复 | 分支、嵌套重定向、自修改代码与特权探针通过；恢复统计守恒 |
| M3 乱序访存 | LSQ、store→load 前递、保守地址排序、store 应答后按序释放、翻译与页故障、原子与屏障排序；随后加入违规检测、重放和 store-set 预测 | 无缓存与带缓存真实内存、并发响应、故障/重试、LR/SC 与 checkpoint 用例通过；违规重放计数与统计守恒 |
| M4 宽度与性能 | 启用多宽度、多功能单元、`squash_width` 与资源/延迟参数校验、完整 OOO 统计；用 gem5 参考预设固定 ELF/频率/内存做配对测量并归档 | 安装包 strict mypy、类型/默认值验收、完整定向回归和对照测量完成；不宣称未测参数最优 |

每个里程碑先用失败测试证明缺口，再实现并运行定向回归。架构正确性优先使用相同 ELF 对照 Blocking、FiveStage 和 Spike 的提交轨迹、写回与内存效果；性能比较固定 ELF、时钟、内存层次和 ROI，原始结果与配置留档。不自动提交，改动按可独立回滚的行为拆分。

## 验收范围

[逐项验收记录](p7_plan.md#验收记录) · [正式配对与模型差异](observations/p7-ooo.md) · [跨进程差分与恢复](../tests/e2e/privileged_core.py)
