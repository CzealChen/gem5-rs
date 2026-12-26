# 乱序执行（OOO）模型计划

[P2 至 P4 交接](ooo_p21_handover.md) · [P5 请求契约](timing_port_plan.md) · [P7 收尾与验收](p7_plan.md) · [项目范围](PLAN.md) · [文档索引](README.md) · [运行与验证](workflows.md) · [检查点契约](checkpoint.md)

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
| `fetchBufferSize` | 64 B | `fetch_buffer_bytes` | 默认 64 B，`minimal()` 为 16 B，实际请求按映射、行宽和权限裁剪 | 取指 |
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
| `commitToIEWDelay` | 1 拍 | `commit_to_iew_delay` | 读队列回收、写回、强序读重放、原子与屏障授权 | 访存 |
| `iewToFetchDelay` | 1 拍 | `iew_to_fetch_delay` | 保留配置，分支与重放由 Commit 转发 | 时序 |
| `commitToFetchDelay` | 1 拍 | `commit_to_fetch_delay` | 重定向反馈，回收可能重叠 | 时序 |
| `commitToDecodeDelay` | 1 拍 | `commit_to_decode_delay` | 清空解码队列，单宽预设为 0 | 时序 |
| `renameToDecodeDelay` | 1 拍 | `rename_to_decode_delay` | 解码阻塞与解除 | 时序 |
| `decodeToFetchDelay` | 1 拍 | `decode_to_fetch_delay` | 取指阻塞、解除与目标纠偏 | 时序 |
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
| `LSQDepCheckShift` | 4 位 | `lsq_dep_check_shift` | 0–63 位，仅用于有效地址违例检测，`minimal()` 取 0 | 访存 |
| `LFSTSize` | 1024 项 | `lfst_entries` | 本地按表项计，索引及违例检测有别 | 访存 |
| `SSITSize` | 1024（MemorySize） | `ssit_entries` | 本地按表项计，索引及违例检测有别 | 访存 |
| `SSITAssoc` | 1 路 | `ssit_assoc` | 本地按表项计，索引及违例检测有别 | 访存 |
| `store_set_clear_period` | 250000 | `store_set_clear_period` | [写和原子派发](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/mem_dep_unit.cc#L295-L324)次数超过周期后清空预测表 | 访存 |
| `branchPred.conditionalBranchPred` | TournamentBP | `direction_predictor` | 本地 [Tournament](../src/cpu/predictor/tournament.rs) 用局部历史与全局历史投票，按全局历史选择 | 预测 |
| `globalPredictorSize`、`choicePredictorSize` | 各 8192 项 | `direction_entries` | 全局方向表和选择表各 8192 项 | 预测 |
| 全局历史 | 全局表索引宽度 | `history_bits` | 取 13 位，对应 8192 项 | 预测 |
| `localPredictorSize`、`localHistoryTableSize` | 各 2048 项 | 由 `direction_entries` 派生 | 各取 `min(2048, direction_entries)` | 预测 |
| `SimpleBTB.numEntries` | 4096 项 | `btb_entries` | 同容量 | 预测 |
| `ReturnAddrStack.numEntries` | 16 项 | `return_stack_entries` | 同容量 | 预测 |

本地按固定策略检查读读越序，未单独暴露 `LSQCheckLoads`。反向阻塞通过到期队列传递，设备写仍保留应答后退休的约定。

[构图校验](../src/board/graph.rs) · [接线与类型检查](../tests/typing/check.py) · [检查点契约](checkpoint.md)

## 模型结构

[共用架构状态](../src/cpu/arch.rs)、[预测器](../src/cpu/predictor/mod.rs)、[前递](../src/cpu/stores.rs)和[指令执行](../src/riscv.rs)由顺序核与乱序核共用。两种流水线各自管理前端和翻译请求的生命周期。

| 责任 | 实现与验收 |
| --- | --- |
| 取指、解码、寄存器重命名、ROB | [ROB 与动态指令](../src/cpu/ooo/rob.rs) · [重命名](../src/cpu/ooo/rename.rs) · [核心事件](../src/cpu/ooo.rs) · [块取指](../src/cpu/ooo/fetch.rs) · [前端](../src/cpu/ooo/frontend.rs) · [到期队列](../src/cpu/ooo/stages.rs) · [逐拍测试](../src/cpu/ooo/tests/timing.rs) |
| 派发、发射与功能单元 | [IEW](../src/cpu/ooo/iew.rs) · [功能单元池](../src/cpu/ooo/fu_pool.rs) · [IQ](../src/cpu/ooo/iq.rs) |
| 访存、重放与排序 | [访存依赖](../src/cpu/ooo/mem_dep.rs) · [数据请求](../src/cpu/ooo/data_request.rs) · [LSQ](../src/cpu/ooo/lsq.rs) · [Store Set](../src/cpu/ooo/store_set.rs) · [板级访存](../src/board/tests/access.rs) |
| 提交、陷入和重定向 | [提交阶段](../src/cpu/ooo/commit.rs) · [回收](../src/cpu/ooo/recovery.rs) · [异常与中断](../src/cpu/ooo/tests/traps.rs) |

### 非推测执行与设备写回

[Commit](../src/cpu/ooo/commit.rs) 在指令已派发、位于 ROB 队头、本拍尚未退休指令且旧写排空时授权。授权保存在 ROB 项中，冲刷时一起撤销。若 `commit_to_iew_delay` 为正数 d，第 N 拍授权，[IEW](../src/cpu/ooo/iew.rs) 最早 N+d+1 拍发射或发送。零延迟沿用队头检查和同拍发射。参见 [gem5 Commit](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/commit.cc#L1120-L1161) 与 [IEW](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/iew.cc#L1535-L1568)。

| 类型 | 本地行为 |
| --- | --- |
| [原子操作](../src/cpu/ooo/tests/memory_order.rs) | 均在 LSQ 等待授权。LR 占 LQ 和读口，退休反馈到 IEW 后回收。SC 和 AMO 占 SQ 和写口，应答后释放 SQ。原子指令保留 IQ 到写回。 |
| [强序读](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1411-L1430) | 首次执行识别地址策略，经过 `iew_to_commit_delay` 通知提交阶段。正反馈延迟下，授权后重新发射并支付执行延迟。 |
| 应答型设备写 | 正反馈延迟下，首次执行把请求留在 [SQ](../src/cpu/ooo/lsq.rs) 并释放 IQ。提交阶段收到执行通知并授权后，写请求直接占用写端口，无须再次算址。为保留设备故障和退出码，ROB 等应答后才退休。 |
| [屏障](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/iew.cc#L1093-L1097) | 使用独立的 IQ 操作类。普通 FENCE 阻止后续访存越过，独立计算可以先执行。FENCE.I 和 SFENCE.VMA 经授权与执行后，在提交阶段完成同步或特权操作。 |

参见[逐拍用例](../src/cpu/ooo/tests/timing.rs)，包括同拍退休限制、设备故障、错误路径写撤销和访存单元争用。

[指令分类测试](../src/cpu/ooo/tests/op_classes.rs)按 [RISC-V 解码](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/arch/riscv/isa/decoder.isa#L1337-L1342)区分资源。常见 `nop` 是 `ADDI x0,x0,0`，和 MRET、SRET、m5 操作一样计整数 ALU。屏障及 CSR、ECALL、EBREAK、WFI 进入独立 IQ 类，消耗发射宽度，不占整数 ALU。当前支持的编码没有单独的 `IprAccess` 单元需求。

### 前端反压

[块取指](../src/cpu/ooo/fetch.rs)参考 [gem5 取指缓冲](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/fetch.cc#L547-L565)。翻译当前 PC 后按块对齐，限制在 4 KiB 页内，整块无法通过 PMP 或映射检查时缩小请求。响应按 PC 偏移读出指令，块内剩余字节跨拍保留，同块跳转可复用。每拍交付受 `fetch_width`、方向预测与可用槽位限制。

参照 [Rename 的阻塞和解除](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rename.cc#L887-L936)、[Decode 的反馈](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/decode.cc#L505-L551)和 [Fetch 交付](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/fetch.cc#L877-L930)。[核心事件](../src/cpu/ooo.rs)按 Fetch、Decode、Rename 顺序执行，阻塞与解除按 `rename_to_decode_delay` 和 `decode_to_fetch_delay` 传递。默认每级一拍。第 N 拍 Rename 留下已到期的积压，N+1 拍 Decode 暂停，N+2 拍 Fetch 暂停向 Decode 交付。尚未到期的指令不触发阻塞。积压按序消费完后，解除信号按相同延迟返回。

阻塞期间仍可接收取指返回，发起新请求受前端容量和端口限制。[逐拍用例](../src/cpu/ooo/tests/timing.rs)覆盖单槽 IQ、不同前端容量和阻塞前后返回的取指块。[冲刷](../src/cpu/ooo/recovery.rs)清除积压及阻塞状态。

[重定向与重放](../src/cpu/ooo/recovery.rs)经 [Commit 仲裁](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/commit.cc#L786-L854)选择到期的最老请求，同序号优先重放。正延迟下，执行拍 N 加 `iew_to_commit_delay` 得到接受拍 C，该拍不退休。Fetch 在 C 加 `commit_to_fetch_delay` 时撤销旧请求，正反馈延迟下再下一拍重取，默认最早 N+3。陷入从 Commit 开始反馈。两段延迟都为零时保留直接处理。Decode 在 C 加 `commit_to_decode_delay` 时清空，等待 Decode 或 Fetch 冲刷期间暂停解码。见[嵌套重定向和迟到应答](../src/cpu/ooo/tests/squash_pipeline.rs)。

### 直接跳转与取指撤回

[Decode](../src/cpu/ooo.rs) 用 [ISA 目标计算](../src/riscv.rs)检查 JAL 和预测跳转的条件分支。目标不符且对齐时，保留该指令和所有较老的解码结果，修正预测目标并丢弃年轻取指。第 N 拍纠偏，按 `decode_to_fetch_delay` 加一拍冲刷计，默认 N+2 最早取目标。条件方向仍由执行判定，异常由原指令报告。参照 [gem5 Decode](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/decode.cc#L729-L753)。

[请求生命周期](../src/memory/system/requests.rs)按输出端口和请求 ID 撤回尚未受理的旧取指。已受理的请求占用窗口直至响应，旧数据不会进入新路径。[取指页表遍历](../src/cpu/ooo/fetch.rs)随前端代际一起请求条件撤回，未受理时由撤回回调释放遍历器，已受理时由迟到响应释放。[板级测试](../src/board/tests/access.rs)覆盖仲裁失败后的单次重试、冲刷前后受理、在途取指排空、慢读反压和原子授权期间的分段排空、重存与恢复。

同一拍提交并到达的请求先参加首跳仲裁。若已获准，冲刷只取消架构结果。若被拒，[Commit](../src/cpu/ooo/recovery.rs) 确定失效后禁止再次尝试，数据请求等到 `commit_to_iew_delay` 对应的清理时刻才交还窗口。外部写触发即时重放时，[内存系统](../src/memory/system.rs)在处理该通知的事件内收取撤回动作。

### 发射、执行与退休

参考 [IEW 的执行与写回](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/iew.cc#L1511-L1526)和 [Commit 的阶段顺序](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/commit.cc#L608-L631)。[本地发射](../src/cpu/ooo/iew.rs)先分配功能单元，运算保存操作数，访存保留 LSQ 源标签。执行到期后才能解析分支、翻译地址或发送请求。访存受阻后重新参加仲裁，缓存端口按实际执行拍计。零执行延迟下也先预留访存单元，受阻且未发射时当拍归还。启动 [Sv39 数据遍历](../src/cpu/ooo/tests/squash_pipeline.rs)与翻译后重新发射各计一次访存单元占用，中途续走页表不另占 CPU 发射名额。Commit 接受冲刷时取消受影响的待执行项和完成通知。

第 N 拍发射，执行延迟 d 大于零时，延迟 L 拍的运算在 N+d+L−1 拍完成执行并争用写回端口。分支也在完成时解析。参见 [单拍操作与多拍完成事件](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc#L1016-L1051)。d 为零时沿用原先先写回再发射的顺序，最早在 N+L 拍写回。第 W 拍写回的结果可唤醒依赖指令。若 `iew_to_commit_delay` 为 c 且 c 大于零，[提交阶段](../src/cpu/ooo/commit.rs)在 W+c 拍选择退休项之后接收完成通知，最早 W+c+1 拍退休。显式零延迟保留当拍可见性。`minimal()` 将两个延迟均设为零。见[逐拍验证](../src/cpu/ooo/tests/timing.rs)和[板级请求与排空](../src/board/tests/access.rs)。

同拍单拍结果按发射顺序进入执行队列，其后是多拍功能单元完成事件。后者按同拍同优先级事件的逆调度顺序处理，依据 [FUCompletion](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc#L902-L922) 和 [gem5 事件队列](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/sim/eventq.hh#L259-L264)。[IEW](../src/cpu/ooo/iew.rs)按结果到达顺序分配同拍写回槽，等待中的旧结果先行。冲刷取消执行和写回资格，非流水功能单元仍占用至原定释放拍。串行退休也保留这段占用。WFI 将进入休眠时先等待功能单元释放，避免停钟后无法[保存检查点](../src/board/tests/checkpoint.rs)。

### 重命名与资源反馈

[访存派发](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/iew.cc#L1057-L1135)同时需要 IQ 和相应的 LQ 或 SQ。`issue_queue_occupancy` 包括派发队列中的预留、待发射的运算和未完成的访存。普通运算发射时归还 IQ，缓冲写在地址与数据就绪时归还。前递读、异步读、应答型写和原子操作保留到写回。参见 [gem5 的访存完成处理](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc#L1220-L1228)和[本地状态](../src/cpu/ooo/lsq.rs)。

[ROB 到达](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/commit.cc#L1298-L1326)与派发到 IEW 分别计时。Rename 立即预留 ROB 槽位，只有到达项计入 `rob_occupancy` 并可作为提交或有序访问的队头。到达前被撤销的项在回收期间也不计驻留。

[资源反馈](../src/cpu/ooo/feedback.rs)用当前占用加已释放但尚未反馈的数量实现 [Rename 的在途扣减](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rename.cc#L1212-L1255)。每项预留只扣一次。若第 N 拍释放，延迟 d 拍，最早在 N+d 拍的 Rename 复用。零延迟仍受本拍阶段顺序约束。`load_queue_occupancy` 包括预留和已退休但仍等候 IEW 授权的读。所有队列的占用统计均排除空槽反馈。

[旧映射回收](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rename.cc#L446-L490)在收到提交反馈的当拍 Rename 之后进行。默认第 N 拍提交，N+2 拍可重用旧物理寄存器。[冲刷](../src/cpu/ooo/recovery.rs)在 Rename 收到反馈时逆序恢复映射，零延迟时随 ROB 标记回滚。目的寄存器另按回收进度释放。`minimal()` 将 ROB 到达和资源反馈延迟均设为零，映射随提交或逐批回滚同步释放。见[逐拍测试](../src/cpu/ooo/tests/feedback.rs)。

### ROB 冲刷与移除

参照 [从队尾分批标记](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/rob.cc#L307-L381)和 [从队头跳过失效项](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/commit.cc#L940-L970)。[重定向](../src/cpu/ooo/recovery.rs)被接受后停止失效指令的执行与写回。派发预留、IQ 和 LSQ 保留到 IEW 收到冲刷反馈。每拍从新到旧标记至多 `squash_width` 项，期间暂停退休。标记后的驻留项仍占 ROB。取指重启独立于标记进度。

标记完成后，[提交阶段](../src/cpu/ooo/commit.rs)按序号合并有效队头和已标记项。移除失效项不消耗有效退休宽度，不提交架构状态。只有槽位真正腾出后才向 Rename 反馈。见[不同提交宽度下的逐拍容量测试](../src/cpu/ooo/tests/timing.rs)。

### 存储队列与写回

对照 gem5 26.0 的 [commitStores](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L832-L854)、[writebackStores](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L868-L886) 和 [completeStore](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1218-L1244)。普通 RAM 写入在重命名时预留 SQ，提交后等待授权。已提交的数据转入[写缓冲](../src/cpu/stores.rs)，仍占原来的 SQ 槽位。应答按请求 ID 匹配，队首连续完成的项一起回收。错误路径的未提交项随冲刷撤销。

[IEW 先尝试写回，再接收提交序号](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/iew.cc#L1535-L1589)。第 N 拍退休的写立即可供前递，延迟 d 大于零时最早在 N+d+1 拍发送，默认是 N+2。显式设置为零时可在退休当拍发送。[停机排空](../src/memory/system.rs)也遵守最早发送时间。

本地模型在[执行阶段](../src/cpu/ooo/iew.rs)计访存单元，在[写回阶段](../src/cpu/ooo.rs)计缓存写端口。独立写可以同时在途。字节范围重叠时，较新的写等待旧写应答，后续写不能越过它。拒绝后保留原请求 ID，由[发送端口](../src/memory/system/targets.rs)重试。后续写在相同端口恢复前等待。设备与原子操作遵循[非推测执行与设备写回](#非推测执行与设备写回)的约束。五级核仍只允许一笔缓冲写在途。

`store_queue_occupancy` 包含已预留、执行中和已提交但尚未回收的项。`store_buffer_occupancy` 是其中已提交的子集，包括已收到应答但等待队首回收的项。两者不能相加。全程同一观测点的 `stores_committed - store_writes_completed` 给出尚未收到应答的写入数。单个 ROI 可以确认先前区间提交的写入。

### 访存依赖与就绪仲裁

[违例检测](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L549-L615)对读写有效地址的首尾字节分别右移 `lsq_dep_check_shift` 后比较闭区间。默认同一 16 字节块内的不同字节也可能引起重放和 [Store Set 训练](../src/cpu/ooo/store_set.rs)。前递与部分覆盖等待只比较物理地址的实际字节范围。见[板级重放对照](../src/board/tests/access.rs)和[原子派发清空周期](../src/cpu/ooo/tests.rs)。 [Store Set](../src/cpu/ooo/store_set.rs) 用派发时记录的 SSID 清理发射或冲刷的写，只有 LFST 仍指向该序号时才清除对应项。[依赖单元](../src/cpu/ooo/mem_dep.rs)仅允许更老且仍在等待发射的写作为生产者。

[前递判定](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1464-L1482)从较新的旧写开始查找。全覆盖可前递，[部分覆盖](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1608-L1647)需要重试。本地[加载队列](../src/cpu/ooo/lsq.rs)区分地址未知、等待部分覆盖解除、已执行访问和无访存结果。等待中的读允许地址不重叠的普通读先行。只有已经发出内存请求或完成前递的读参与[违规重放](../src/cpu/ooo/recovery.rs)，由最老的重叠读开始撤销。未完成的请求计取消，已经返回的请求保留完成计数。

[普通读](../src/cpu/ooo/tests/memory_order.rs)可越过地址未知的读和写。执行时复查屏障、强序访问、Store Set 依赖和部分覆盖。有效地址检查之外还检查物理字节别名。读读重排和外部失效均命中时，按最老冲突读重放，两种通知顺序均可。失效来自[存储域](../src/memory/atomic.rs)中的其他发起方写入及 DMA，[缓存路径](../src/memory/access.rs)按首级缓存行比较，直连路径按物理字节比较。冲刷后，[事务系统](../src/memory/system.rs)依据发起者及请求 ID 在其绑定端口中定位在途事务。`WithdrawIfPending` 可撤回仍待到达或等待受理的请求，已受理请求等待应答后释放。同一发起者跨端口重复使用在途 ID 会使条件撤回失败，显式 `Withdraw` 仍按指定端口处理。见[多端口回归](../tests/memory_transactions.rs)。此处未模拟完整缓存一致性。

[数据页表遍历](../src/machine/sv39.rs)需要更新 A/D 位时，若指令尚未到队头或旧写未排空，则撤销本次遍历，等待授权重试。比较交换成功后，重放已读到旧页表项的年轻读。

本地请求发出后可能等待目标受理，因此写入在收到应答前继续参与前递。已应答的非队首写入仅保留容量，不再遮挡内存数据。[真实 RAM 和缓存测试](../src/board/tests/access.rs)覆盖延迟算址、反序应答、单项 MSHR 重试及单次退休。

[发射队列](../src/cpu/ooo/iq.rs)参考 [scheduleReadyInsts](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc#L949-L1096) 和 [wakeDependents](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/inst_queue.cc#L1169-L1197)。派发时按物理寄存器登记未就绪的源操作数。写回沿依赖边唤醒消费者，最后一个源就绪时进入候选队列，同拍各操作类选出最老就绪项，与 LSQ 候选按序号仲裁。运算类功能单元忙时本拍跳过该类。访存候选可以继续尝试其他端口，阻塞项不消耗发射宽度。`fu_wait_events` 按运算类计失败申请，访存按共享访存单元、读端口和写端口分别计数，每种资源每拍最多一次。见[逐拍验证](../src/cpu/ooo/tests/timing.rs)。

### Tournament 方向预测

参照 [gem5 的查询](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/tournament.cc#L133-L191)和[计数器训练](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/tournament.cc#L254-L298)。OOO 用未移位的 PC 索引局部历史，五级核仍用 `PC >> 2`，局部历史索引局部方向表。全局历史分别索引全局方向表与选择表。三组两位饱和计数器从 0 开始。提交时沿用查询时的索引和两票，只有两票不同时更新选择表。

OOO 按[预测方向](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/fetch.cc#L1286-L1299)截断取指块。即使目标等于下一条顺序地址，预测跳转也结束当前块。所有控制指令投机推进全局历史，只有条件分支推进 [Tournament 局部历史](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/tournament.cc#L198-L222)。预测跳转的调用和返回同时更新[返回地址栈](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/bpred_unit.cc#L243-L269)。

[目标预测](../src/cpu/ooo/tests/prediction.rs)使用直接映射 BTB 和 16 位标签。返回可在 BTB 未命中时使用返回栈。[间接预测器](../src/cpu/predictor/indirect.rs)使用 256 组、每组两路、16 位标签、13 位历史和最近三个目标。替换使用可随检查点恢复的 SplitMix64，序列可能与 [gem5 的随机替换](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/simple_indirect.cc)不同。

[撤销记录](../src/cpu/predictor/speculation.rs)保存控制指令的预测动作、先前全局历史、被修改的局部表项和栈操作，包括满栈时被挤出的地址。Decode 纠偏、执行重定向和访存重放都先逆序恢复到边界指令之前。保留的控制指令再应用修正方向，[纠偏时更新目标](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/bpred_unit.cc#L647-L680)，退休时丢弃记录并训练方向计数器。见[别名恢复测试](../src/cpu/predictor/mod.rs)与[满栈和等目标跳转测试](../src/cpu/ooo/tests/timing.rs)。

[gem5 误预测判断](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/dyn_inst.hh#L539-L545)比较下一 PC 状态。本地下一地址正确但方向错误时，只从该指令起重算投机历史与返回栈。年轻指令保留原查询结果和训练索引，后续撤销按位置读取更新后的历史，不重复取指或增加重定向计数。

### 统计与观察

P5 起，`loads_sent` 和 `store_writes_sent` 在[首跳受理](../src/cpu/ooo.rs)时分别计普通读和已退休缓冲写，包含转入故障应答的请求。首跳拒绝和受理前撤回均不计发送。`loads_cancelled` 只计受理后因冲刷失效的读，迟到应答不计 `loads_completed`。读前递单计 `load_forwarded`。P4 及更早报告按提交动作计发送。

访存单元与本拍读写端口名额按[发射和执行](../src/cpu/ooo/iew.rs)计，已提交的请求重试不会重新执行地址计算或重复释放源寄存器。局部名额耗尽仍计 `fu_wait_events`，下游拒绝由事务系统计。等待端口的年轻访存保留 [LSQ](../src/cpu/ooo/lsq.rs) 槽位，由 [IQ](../src/cpu/ooo/iq.rs) 在端口恢复后重新纳入候选。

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
