# 原生 Rust DRAM 实施计划

[独立命令时序](../src/memory/dram/controller/tests/lifecycle.rs) · [混合流量与统计守恒](../tests/native_dram_system.rs) · [三后端 CPU/DMA 争用](../tests/e2e/dma.py) · [实测报告](observations/dma_2026-12-12.json.gz) · [Linux 冷启动历史记录](observations/native_dram_linux_2026-12-11.json.gz)

[D4 与 D5](#实施阶段)分别核验机制与板级负载。冷启动证据限于归档版本，独立验收不证明与 gem5 整体时序等价。

本页维护原生 DRAM 的范围、决策和验收判据。外部 Ramulator 与 DMA 见 [P7 交付记录](p7_plan.md#交付记录)。

## 参照与能力边界

可选参考诊断的版本由 [gem5 Nix 配方](../tools/gem5.nix)固定。以下源码链接对应其当前固定提交；更新参考版本时必须重新生成对照配置及基准，不能只更新链接。

| 参照 | 本计划提取的行为 |
| --- | --- |
| [mem_ctrl.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/mem_ctrl.cc) | 接受/拒收、burst 拆分、读写队列、写合并、读前递、读写切换、请求调度、响应和排空 |
| [dram_interface.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/dram_interface.cc) | FR-FCFS 候选选择、bank/rank 状态、预充电与激活、列访问、总线约束和刷新 |
| [drain.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/sim/drain.cc)、[simulate.py](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/python/m5/simulate.py) | 系统排空、上下游继续产生工作时的重复确认；checkpoint 排空与普通停止的区别 |
| [MemCtrl.py](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/MemCtrl.py) | 控制器参数及其约束 |
| [DRAMInterface.py](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/DRAMInterface.py) | 设备组织、DDR4 预设、页策略和时序参数 |

已有内存层次行为核验见 [gem5 源码参照](research/memory-model-gem5-reference.md)。迁移行为和验证依据，不翻译 C++ 类层次，不引入 gem5 的 SimObject、端口或事件系统作为 Rust 运行依赖。

首版范围：

- 单通道与多通道均可配置；rank 数可配置且要求为非零 2 的幂（默认 1）；当前预设覆盖 `DDR4_2400_8x8`、`DDR5_4400_4x8`/`DDR5_6400_4x8`/`DDR5_8400_4x8` 以及 `HBM_1000_4H_1x128`/`HBM_1000_4H_1x64`/`HBM_2000_4H_1x64`/`HBM_6400_8H_1x64`/`HBM_9600_8H_1x64`；参考机与 Rust 配置的 rank 数均显式设为一，不能沿用预设继承的双 rank 默认值。
- 支持 `RoRaBaCoCh`/`RoRaBaChCo`/`RoCoRaBaCh` 地址映射；页面策略支持 `open`/`open_adaptive`/`close`/`close_adaptive`，调度策略支持 `frfcfs`/`fcfs`；参考对照显式使用 `open`、`frfcfs`、`RoRaBaCoCh` 与 `max_accesses_per_row = 0`，不依赖参考机隐式默认值。
- 包含 bank group 时序、读写总线竞争、写合并、读前递、部分 burst、跨 burst 聚合和周期性 all-bank refresh；两个请求方产生实际竞争。
- 用参考配置显式关闭低功耗和自刷新；原生实现已支持可配置的低功耗/自刷新、低功耗状态时间统计、多 rank/多通道、DDR5/HBM 预设、可插拔 QoS policy 和 DRAMPower 风格聚合能量统计。当前仍不含 bank-wise 与 IO/termination 能量分量、per-bank refresh、QoS turnaround/synchronized/priority-escalation 机制及 Ruby。原生 DRAM 支持[已排空边界的存档和恢复](checkpoint.md)。
- FixedRam 保留作快速基线；原生 DRAM 验收完成前不替换默认后端，也不删除 Ramulator。mapped aperture 可小于物理容量，允许高物理基址，解码使用相对 offset。

## 现有基础与设计约束

| 现有实现 | 复用方式 |
| --- | --- |
| [MemoryTarget、TargetContext](../src/memory.rs) | 唯一外部 Interface；启动与终止排空钩子沿用目标上下文，不改 `try_send/advance` 协议 |
| [System 事件集成](../src/memory/system.rs) | 复用目标唤醒、事务身份、同 tick 排序、响应交付和空闲判定；`StorageDomain` 由 System 注入 |
| [FixedTarget](../src/memory/fixed.rs) | 保留为 MMIO 适配器；抽出可复用固定调度状态，供 Fixed RAM 与 MMIO 共用 |
| [功能访问](../src/memory/access.rs)、[原子操作与 StorageDomain](../src/memory/atomic.rs) | 每个物理 RAM 区间一份字节，全部区间共用 System 注入的唯一 reservation 域；不按后端另建 |
| [RamulatorTarget](../src/memory/ramulator/target.rs) | 独立的异步目标，与原生后端共用 [RamStore](../src/memory/store.rs) 和 [MemoryTarget](../src/memory.rs) |
| [Board 装配](../src/board.rs)、[Python 包](../python/gem5rs) | 用具名配置、带方向的端口和类型化结果选择后端 |

配置位于 [config.rs](../src/memory/dram/config.rs)，设备时序位于 [timing.rs](../src/memory/dram/timing.rs)，由 [mod.rs](../src/memory/dram/mod.rs) 导出；[控制器](../src/memory/dram/controller.rs)已接入内部 [RamTarget](../src/memory/ram.rs)，其测试覆盖原子请求分类、拒收重试、受理快照与后台排空；周期刷新已覆盖空闲 rank、开行后再次访问、两来源读请求跨刷新，以及繁忙写跨刷新（[刷新生命周期用例](../src/memory/dram/controller/tests.rs)、[繁忙写跨刷新机制用例](../src/memory/dram/controller/tests/refresh.rs)）；写容量拒收与重试重武装见[容量用例](../src/memory/dram/controller/tests/capacity.rs)，读容量与重试由现有读缓冲和父槽用例覆盖；两来源 System 集成、跨 burst 片段、拒收重试、因果同址读写、混合原子与读写数据一致性、载荷与排空交付见[System 原生集成用例](../tests/native_dram_system.rs)；调度入口见 [scheduler.rs](../src/memory/dram/scheduler.rs)。固定版本 gem5 的探针、fixtures 与 provenance 保留在 [tools/reference](../tools/reference)，仅作可选诊断，不是 Rust 测试输入。

## 内部结构、所有权与挂载

```mermaid
flowchart LR
  S[System] -->|Box<dyn MemoryTarget>| R[RamTarget]
  S -->|Box<dyn MemoryTarget>| M[FixedTarget MMIO]
  R --> ST[RamStore 每区间字节+共享StorageDomain]
  R --> TB{TimingBackend}
  TB --> F[FixedScheduler]
  TB --> N[Native Controller+Timing]
  S --> RA[RamulatorTarget]
  RA --> ST
```

- **存储所有权**。每个物理 RAM 区间持有独立的字节，所有区间共享同一 reservation 域。后端类型和构造见[挂载描述](../src/memory/mount.rs)及 [System::mount](../src/memory/system.rs)。
- **共享调度与独立存储**：所有权与同步准入入口见 [RamTarget](../src/memory/ram.rs) 和 [FixedScheduler](../src/memory/fixed.rs)。MMIO 保留各设备既有 `on_accept`/`complete` 时点；RAM 的受理快照由调度载荷持有。原生后端复用 `RamStore`，不建立第二份功能字节。
- **挂载一致性**：[System::mount](../src/memory/system.rs) 是唯一挂载入口，接收[强类型挂载描述](../src/memory/mount.rs)。内存类型统一决定原子权限与[访问策略](../src/memory/access.rs)，[Board 装配](../src/board/graph.rs)复用该分类；验收见[System 原生挂载测试](../tests/native_dram_system.rs)。
- **挂载顺序与失败回滚**：以 [System::mount](../src/memory/system.rs) 为准。不变量：失败的挂载不留下路由或事件；原生控制器启动使用 System 当前 tick（`queue.now()`）。

内部 Interface 契约：

| 组件 | 契约 | 约束 |
| --- | --- | --- |
| `RamStore`（每物理 RAM 区间一个） | `apply`（受理时功能读写/原子）、`initialize`、`observe` | 本区间唯一字节；共用 System 注入的 `StorageDomain`；无第二功能入口 |
| `TimingBackend`（`RamTarget` 内部枚举） | `admission`、`advance`、`next_wake`、`pending` | 只服务本 `RamTarget`；不做 System 级准入 |
| `DramTiming`（Native） | `query`（只读候选/最早时刻）、`commit`（唯一时序状态写者） | 控制器与诊断不得复制合法性判断 |

准入提交前完成入口可判定的地址、容量和时间运算校验，再产生受理快照等下游可见副作用；拒绝/故障不得留下已提交子项。排队后才能确定的响应时刻在对应命令提交前校验，超出 tick 范围报告仿真错误；准入不承诺对无限 FR-FCFS 竞争预留最坏延迟。

## 功能数据与响应语义

- 功能读写/原子/LR-SC 在 `try_send` 返回 `Accepted` 时按仲裁顺序经 `RamStore::apply` 于宿主 `StorageDomain` 序列化；拒收零副作用。功能字节一律在受理时采样，前递与否不改变结果。
- **Native ReadData**：非全前递读在最后一个非前递 burst 的设备读就绪 tick 上加显式 `frontend_latency + backend_latency`；全前递读为受理 tick 加 `frontend_latency`。两个延迟是记录的显式宿主配置，不隐式取 gem5 默认值。
- **读队列**：前递判定在受理时完成。待调度项持有父槽索引、受理时间和 burst，父槽只需跟踪剩余完成数和响应。调度时按[队列逻辑顺序](../src/memory/dram/scheduler/tests.rs)遍历，底层环形缓冲区的跨尾部存放不改变平局顺序。
- **Native WriteAck**：写受理 tick 加显式 `frontend_latency`，对应固定版本 `MemCtrl::addToWriteQueue` 的 `accessAndRespond`。受理表示控制器承担写入责任，不表示已经发出 WR；物理数据结束另记为 WR 加 `tCWL + tBURST`。Ramulator callback 保留自己的含义，不冒充相同事件。
- **写进展**：保留参考配置的正低水位；正常运行按阈值和读写切换策略调度，系统进入排空后绕过启动写处理的低水位条件。有限工作负载通过显式排空完成，不用阈值零、请求老化或空闲强制写出替代生命周期。
- **写批次切换**：剩余写数与最小写批量之和严格低于低水位时，控制器可提前切回读方向。最小写批量达到或超过低水位时，这个条件恒为假，队列清空仍可切换。见[阈值边界验收](../src/memory/dram/controller/tests/capacity.rs)。
- **多 burst 写反压**：当父请求槽可用、写缓冲剩余容量不足时，等待写确认的来源可能无法继续发请求或声明输入结束。此时即使队列未超过低水位，也允许控制器在读队列为空时启动写调度。沿用已有仲裁事件；若没有，则在拒收后的下一 tick 仲裁。只有实际释放资源才通知重试。控制器在每个事件 tick 完成仲裁后更新重试资格，跨 tick 推进只合并通知。即使上游延迟重试，已解除的反压也不能在后续 tick 继续强制调度低水位写。见[延迟重试与排空对照](../src/memory/dram/controller/tests/capacity.rs)。该进展规则是本项目对可配置请求大小的处理，不作为 gem5 的逐 tick 对照结论。见[写合并与重试时序](../src/memory/dram/controller/tests.rs)和[写确认后再读取](../tests/native_dram_system.rs)。
- **写退休与响应分开**：写退休是最后一个组成 WR 的发出 tick。响应 payload 在交付时释放；后台写项独立持有仍需执行的 burst 和有界诊断身份，不能引用已释放或复用的父槽。写合并不能无限积累已确认父请求列表；诊断 sink 在受理时记录父请求与 burst 的关联，队列仅保留必要调度信息。
- **启动偏移**：初始 `nextBurstAt` 按固定版本由 `tRP + max(tRCD_RD, tRCD_WR)` 派生，不是用户可调的对齐偏移。

## 事务、接受与转发

- 复用 `Tick`、`PhysicalAddress`、`TargetRequestId`；内部用明确类型区分 bank、bank group、row、burst、column。父身份、来源与序号不可变；每个 burst 以对齐键与原始片段范围标识；读父项只聚合非前递子项，写响应与后台写项独立计数，各父项仅交付一次；已发出的 burst 不得吸收新合并；错误不得孤立已受理子项。Python 不持有运行时队列或设备状态。
- **保守的合并前容量检查**：受理前按 gem5 口径做全有或全无检查。读：`已有读条目 + 响应 burst + 本次 burst 数 > read_buffer` 即拒；写：`已有写条目 + 本次 burst 数 > write_buffer` 即拒，即使部分 burst 会合并也不削减该计数。读响应 burst 占用持续到设备 ready 出队，不延长到附加 `frontend/backend` 后的宿主交付，使容量口径与 gem5 响应队列一致。拒收发生在任何功能变更之前。
- **同步准备计划**：先离线计算经校验的 burst 拆分/地址范围计划，校验通过后同步提交；不暴露可投机的公共 reservation API。写合并沿用对齐 burst 键，合并事实不扩大任何既有写片段的原始范围。
- **有界父槽**：`max_parent_requests` 默认 `read_buffer + write_buffer`，必须为正并在挂载时校验；受理快照就是其 scheduled completion 的 payload，唯一所有权随 `ctx.complete` 交付释放，不建额外 id→快照表、不复制 payload；后台写队列不保存已确认的合并成员列表。独立验收必须覆盖合法的父槽背压并保持有界；只有可选 gem5 逐 tick 对照才要求该上限在该对照场景**绝不导致拒收**：记录 high water 与触发原因，一旦触界该次对照即判为不满足 gem5 等价资格。
- **资源拒收与重试**：容量拒绝只 arm retry；资源释放时通知 eligibility，不轮询。若某父请求的 burst 数永久超过任一缓冲可容纳上限，返回共享内存域静态 `Fault`（必要时新增共享 `Fault` 变体），禁止无限 `Rejected` 或用伪 `InvalidMmioAccess` 冒充。
- **原子请求分类**：按固定版本 [packet.cc](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/packet.cc)、`MemCtrl::recvTimingReq/addToWriteQueue/accessAndRespond` 和 [AbstractMemory::access](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/abstract_mem.cc)，到达控制器的 AMO/CAS（`SwapReq`）与 SC（`StoreCondReq`）采用写队列准入、受理时功能访问及前端延迟响应，返回载荷仍是原值或成功状态；LR（`LoadLockedReq`）走读路径。已到达控制器的失败 CAS/SC 也保留写时序义务，因为写入队发生在条件判断之前。CPU/cache 在上游拦截失败 SC 属于另一层行为，不据此省略已到达目标的请求；见 [TimingSimpleCPU::sendData](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/simple/timing.cc)。分类和响应路径已有源码依据，原子参考探针尚未实际运行；功能采样差异仍按宿主契约验收，不宣称整体原子时序等价。
- **前递精确性**：读片段仅当完全包含在**单个**既有写 MemPacket 的原始 `[addr, addr+size)` 内才算前递；合并写不扩宽该范围。不发明 union-byte-mask 前递并声称等价；部分 burst 被单个写片段覆盖即可前递，不要求整 burst。功能字节始终由受理存储保证正确。用例覆盖两个不相交合并写、部分重叠、父请求跨 burst 片段。

## 设备时序、调度与公平

- `DramTiming` 独占 rank/bank 状态与各 `*AllowedAt`，调度器只做非变异的候选查询，提交精确选中的命令序列，单线程下状态不变。控制器不复制一套合法性判断。读写与刷新复用 [Device 命令准备入口](../src/memory/dram/timing.rs)，持有设备独占借用的计划仅在全部时刻运算通过后提交；刷新后继期限也须在设备提交前校验。失败原子性验收见 [控制器测试](../src/memory/dram/controller/tests.rs) 与 [设备测试](../src/memory/dram/timing/tests.rs)。
- 显式 `PRE` 按固定版本 `prechargeBank` 更新所有 bank 的 precharge 可用时间到 `PRE + tPPD`；`PREA` 沿用它已有的银行约束，不额外施加本次 precharge 的 `tPPD`。见[显式 PRE 的 tPPD 用例](../src/memory/dram/timing/tests.rs)。
- [调度边界探针](../src/memory/dram/scheduler/tests.rs)覆盖首次列访问早于一个 tRCD 的候选查询，以及末尾 tick 可完成的开行读取。参考上表 `DRAMInterface::chooseNextFRFCFS` 和 `minBankPrep`。直接查询调度器时，若首次列窗口早于 tRCD，按实际准备时间判断，不复现参考实现无符号减法的回绕。[控制器初始化](../src/memory/dram/controller.rs)已为首次列访问预留准备时间。
- FR-FCFS 按固定版本：优先无缝行命中（`col_allowed_at <= min_col_at`，队列内先到先得）；否则 `minBankPrep` 处理可隐藏的 PRE/ACT 与闭合行；否则最早可执行。平局保持先遇到者。bank group、`tXAW`/`tRRD`、读写 turnaround、命令窗口均由设备负责。参考与原生均显式设置 `page_policy=open`、`max_accesses_per_row=0`，关闭自适应和访问次数触发的自动预充电；连续同行请求超过上游默认次数仍保持开行。依据见固定版本 `doBurstAccess` 的 `auto_precharge` 条件。
- **公平边界（已定的原生资格限定）**：有限工作负载保证排空；任意对抗性无限 FR-FCFS 流**不承诺有界延迟**。这是对 [P7 前进性](p7_plan.md)的显式限定，不是待定 aging；若未来需要更强保证应单独立项，不在本计划暗加。读写 high/low 阈值与 `minReadsPerSwitch`/`minWritesPerSwitch` 只抑制持续读下的写饥饿，并报告每请求方/每 bank 等待、最大等待与占用。

## 事件生命周期与刷新

- `MemoryTarget::start(&mut TargetContext) -> Result<(), String>` 已由 System 接入，由 System 在挂载可见注册前以当前 tick 调用，成功后提交首次刷新与派生 `nextBurstAt` 的唤醒；构造器不直接调用 `wake_at`。排空生命周期见下条。
- **终止排空**：`MemoryTarget::begin_drain(&mut TargetContext) -> Result<(), String>` 默认无操作，经现有上下文提交唤醒与完成；System 接入与回归入口见 [system.rs](../src/memory/system.rs) 和 [async_target_protocol.rs](../tests/async_target_protocol.rs)。System 在显式停止、或所有请求源与非维护事件均已结束时统一进入终止排空；后者不能以目标 `pending_work == 0` 为前提，否则低水位写会阻止进入排空。只有未来请求尚未到达时不进入排空。仍有义务时，通知通过下一 tick 的 COMPLETE 阶段事件交付，避免从 SOURCE/RESPOND 阶段倒退调度同 tick 完成；已完全清空时直接结束，不为无操作通知增加 tick。通知排队和已开始是不同生命周期状态，通知事件计入运行预算。参考差分显式记录并对齐 drain 通知输入 tick，不用任意偏移改写结果；该项为可选诊断，不阻塞原生独立验收。目标保持排空模式到本次运行结束；上游缓冲写、已承诺事务和重试仍可进入目标，并继续触发处理。每轮重新检查来源、路由等待者、在途请求与目标工作，全部为空才退出，不缓存某个目标曾经为空的结论。[暂停](workflows.md#暂停与继续)不触发终止排空。
- **有限输入结束信号**：增加 `SourceAction::FinishInput`，表示该来源不再产生新请求，已排定的未来到达、拒收等待和已受理请求全部保留；它不同于撤回未受理事务的 `Stop`。所有来源声明结束且未来输入事件已到达后，System 可以进入终止排空，不等待目标拒收队列先清空；排空完成仍要求所有已发请求、上游缓冲及目标工作归零。结束声明按来源 owner 计数，分离输出端口共享声明；重复声明幂等，结束后新增 `Send` 或 `SynchronizeInstructions` 为协议错误，响应处理仍继续。已安排的来源唤醒和私有组件事件也必须执行。验收入口见 [async_target_protocol.rs](../tests/async_target_protocol.rs) 的 `finish_input_*` 与 `finished_source_*` 用例；生产 [Traffic](../src/board/run.rs) 来源经真实 System/原生 DRAM 的有限输入终止与未来到达验收见 [board::run::tests](../src/board/run/tests.rs)。反应式来源的空闲条件见[事件循环](../src/memory/system.rs)和[挂载空闲 DMA 的回归](../src/board/run/tests.rs)。此项是有限负载进展门禁：例如写容量 2、低水位 1，已有一项后台写时，后续两 burst 写会被拒收；若同时等待拒收请求消失才通知 drain，则无法前进。不能靠无关 ACK 提前 retry、修改低水位或静默取消该请求解决。
- **刷新时序**：启动时首次准备安排在 `now + tREFI - tRP`，不是固定 `tREFI` 绝对纪元。准备义务递推为 `p_next = p_current + tREFI - tRP`；实际 `REF` 以 `refreshDueAt` 为准：`REF_IDLE` 置 `refreshDueAt = curTick`，`REF_START` 加上 `tREFI`，`REF_RUN` 再按 `refreshDueAt - tRP` 安排下一次准备。闭合且空闲的 rank 立即 `REF`；活动 rank 在 `PREA + tRP` 或未完成数据之后执行。实际 `REF` 因总线/排空延迟时不把到期点重置到完成时刻；若完成时刻超过下一次刷新到期点则拒绝继续，对应固定版本 `Refresh was delayed so long we cannot catch up` 检查（[刷新越界用例](../src/memory/dram/refresh.rs)）。`PREA`/`REF` 绕过上游命令窗口预算。原生机制用例覆盖空闲、开行重访、两来源读请求跨刷新与繁忙写跨刷新（[控制器测试](../src/memory/dram/controller/tests.rs)、[繁忙写跨刷新](../src/memory/dram/controller/tests/refresh.rs)）；跨多次刷新、空闲间隙与显式排空的跳跃/逐事件等价与 `REF` 命令观测见[生命周期等价用例](../src/memory/dram/controller/tests/lifecycle.rs)。固定版本 gem5 的历史探针与观测保留在 [tools/reference](../tools/reference) 作为可选诊断，不构成原生测试输入或逐 tick 契约；混合读写、原子与背压重试、刷新交错的确定性用例见[System 原生集成用例](../tests/native_dram_system.rs)；任意对抗性无限流量仍不承诺有界延迟，不据此宣称 JEDEC 违例。只要 System 仍在运行（包括只有未来请求、当前无在途访问），周期刷新继续；真正全局空闲才结束，纯未来周期期限不阻止排空。
- **同 tick 顺序**：在同一 tick 内先按确定的优先级/序号处理**全部到期工作**（包括同时到期的完成与总线/数据结束），再调度下一个真实状态转移；不得以“每 tick 只做一件事”为由阻塞可同时排空的完成。内部顺序为“完成到期总线/数据 → 处理刷新阻塞 → 计算下一条命令”，System 侧完成交付先于同 tick 仲裁；具体阶段常数以固定源与参考 trace 为准，未验证前不声称时序相等。
- **排空工作**：`pending_work` 覆盖未交付响应、尚未发出的读写项、在途 burst、已提交命令/数据结束和进行中刷新；已确认但尚未执行的写仍是工作；不计纯未来周期刷新期限。过期唤醒通过重算重评估，不能仅因 tick 在过去就丢弃未处理的到期工作。
- **受理后仲裁**：目标在 `try_send` 请求 `wake_at(now)` 时，System 将其作为本批受理后的仲裁阶段延续，待本轮请求全部受理后调用 `advance`；未来定时唤醒仍进入 COMPLETE。延续中返回的即时完成复用现有受理同步完成规则，下一 tick 交付目标完成事件；正常定时完成不增加延迟。阶段选择封装在 System 内，`MemoryTarget` 不暴露内核 phase。接入门禁是通过真实 System 测试验证批量受理、同 tick 延续与响应顺序，不能放宽 Queue 的阶段检查或静默移动命令 tick。
- **有界事件记录**：刷新期限、总线占用与每 bank `*AllowedAt` 是标量状态；待办命令/完成记录以已受理在途项为界，不按合并次数或历史事件累积日志。禁止用会改变 gem5 选择时序的“advance until blocked”代替逐事件语义。
- **跳跃等价**：先在相同输入下与逐事件参考推进对齐；任何未来算术跳批都必须先证明不跳过刷新、不改变同 tick 排序与 selected command，再启用。
- 时间使用整数 tick，`tCK_ps` 与 `ticks_per_second` 精确整除，各间隔从 ps 分别精确换算，不先舍入到周期，不可表示/溢出即拒绝（[clock.rs](../src/clock.rs)）。

## 配置、地址与诊断

- 强类型配置以 `Config::from_preset` 为唯一运行时预设入口（`DDR4_2400_8x8` 另保留专用构造），`snapshot()` 为唯一报告源，Python 通过 `DramPreset`、`NativeDram.ranks_per_channel` 与 `NativeDram.channels` 选择；DDR4 参考默认保持 `open`/`0`，DDR5 与 HBM2/HBM3 预设沿用 gem5 的 `close_adaptive`/`16`，HBM1 预设沿用 `open_adaptive`/`16`。几何（物理容量）与映射 aperture 分离：aperture 非空、对齐、`<= capacity`，允许高物理基址。预设的几何、时序、页面策略、访问次数上限和功耗由单一 `PresetSpec` 定义；控制器队列阈值与前后端延迟使用独立的 `ControllerSettings::gem5_defaults`，不再按 DDR4 预设命名。
- HBM1 的 `bank_groups_per_rank = 0` 走无 bank-group 时序；`two_cycle_activate = true` 的 HBM2/HBM3 激活按 `verifyMultiCmd` 消耗两个命令窗口槽位。HBM3 的 per-bank refresh 仅在所有 bank refresh 模型中保留 tRFC/tREFI 参数，控制器侧 REFpb 仍未实现。
- 多 rank 通过 Bank 全局编号和 `LocalRank`/`RankSlot` 区分：`LocalRank` 是 channel 内 rank，`RankSlot` 是设备展平的 rank 槽位；地址映射在 bank 位后插入 rank 位；tRRD/tXAW/显式预充电按 rank 隔离，跨 rank 列访问使用 `tBURST + tCS`；控制器为每个 rank 独立推进刷新并跳过正在刷新的 rank 选择请求。
- 多通道通过 `Config::with_channels` / `NativeDram.channels` 配置，地址映射在 row 位前加入 channel 位，Bank 全局编号包含 channel；每个 channel 独立拥有命令窗口、rank 刷新/低功耗状态、读写队列、总线方向、burst 窗口和请求事件，跨 channel 列访问不施加 rank-to-rank 延迟。
- `enable_dram_powerdown` 默认关闭；开启后控制器在排空时按 bank 是否开行进入 active/precharge powerdown，以 `tXP` 唤醒并更新 bank/refresh 可用时刻；precharge powerdown 在刷新到期点转入 self-refresh，跳过本次刷新，有新请求或 drain 时以 `tXS` 退出并恢复刷新。`active_powerdown_ticks`、`precharge_powerdown_ticks`、`self_refresh_ticks` 记录低功耗状态时间。
- `qos_priorities`（默认 1）在读写等待队列中筛选最高优先级的请求交给调度器，同优先级内仍使用配置的 FCFS/FR-FCFS。`qos_policy` 可选择：`request_priority`（默认，使用 `Traffic.priority`）、`fixed_priority`（按 requestor 名称映射优先级并提供默认值）和 `proportional_fair`（按 gem5 `QoSPropFairPolicy` 的历史分数排序与 `(1-w)*score + w*served_bytes` 更新）。`RequestorId` 与 `QosPriority` 是独立类型；不可变配置 `QosPolicyConfig` 与 checkpoint 运行时状态 `QosPolicyState` 分离。Python 提供 `FixedPriorityQosPolicy`/`ProportionalFairQosPolicy`，Board 将 requestor 名称解析为 source ID，策略状态随控制器 checkpoint 保存；`qos_priorities` 校验优先级范围和比例公平 requestor 数量。当前可插拔指选择 gem5 内置 policy，运行时 trait 不是外部扩展接口；仍不含 gem5 的 `qos_turnaround_policy`、`qos_syncro_scheduler`/priority escalation 和 `qos_q_policy`。
- 功耗统计按 gem5 预设的 `VDD`/`IDD` 电流（DDR4/DDR5 有值，HBM 默认 0）计算：Device 以命令签发时间为序维护各 rank 的 active/precharge 时间线，并在低功耗期间暂停计入；独立 `PowerModel` 按 DRAMPower 聚合公式计算激活、预充电、读、写、刷新和背景能量（整数 pJ），并给出 `average_power_uw`。不包含 bank-wise 或 IO/termination 分量。
- **调度策略**：`ControllerSettings.scheduler` 显式选择 `frfcfs`（默认）或 `fcfs`，对应固定版本 `MemCtrl.mem_sched_policy`；FCFS 按队列顺序选择首个可用候选，不按行命中重排。见[调度器用例](../src/memory/dram/scheduler/tests.rs)与[控制器用例](../src/memory/dram/controller/tests.rs)。
- **地址映射**：`Config` 显式选择 gem5 `AddrMap` 的 `RoRaBaCoCh`、`RoRaBaChCo` 或 `RoCoRaBaCh`，Python 通过 `DramAddressMapping` 与 `NativeDram.address_mapping` 配置；单通道单 rank 下 `RoRaBaCoCh`/`RoRaBaChCo` 的有效位为相对 offset 内的 burst offset、column、bank、row，`RoCoRaBaCh` 将 bank 位放在 column 位之前。映射只有一处实现，控制器调度与诊断复用解码结果；文档不复制数值时序表。
- **参考 aperture 约束**：固定版本 `DRAMInterface` 按映射长度向上取二次幂后推导有效 `rowsPerBank`，不直接使用设备物理容量。D0 参考负载使用双方相同的二次幂 aperture，至少覆盖每个 bank 的一行且不超过设备容量；分别报告物理行数和参考有效行数。逐地址验证该 aperture 内可达行的解码一致，不要求不可达行上界相等，也不修改设备大小来消除上游容量警告。极小或非二次幂 aperture 先作为宿主配置能力测试，不进入首版参考集合。
- 控制器策略、队列阈值等字段仅在真正实现时加入配置，不预建巨型配置类型。可选诊断可从固定 gem5 实际运行导出 `config.ini` fixture，并区分“运行生成 fixture”与“源码数值”；不一致或 scope 不同即硬失败。
- **页面策略**：`Config` 提供 `page_policy` 与 `max_accesses_per_row`；列访问后按 gem5 `pageMgmt` 与每行访问次数决定自动预充电，计划末尾追加 PRE 并关闭该行，自适应策略依据同方向队列中同 bank 行命中/冲突前瞻决定。Python 通过 `DramPagePolicy` 与 `NativeDram.page_policy`/`max_accesses_per_row` 配置。见[页面策略设备用例](../src/memory/dram/timing/tests.rs)与[控制器用例](../src/memory/dram/controller/tests.rs)。
- 诊断是只读、可选、有界 sink 加类型化计数；生产接口无 test-only 可变入口；测试验证 accepted/completed/pending、burst/字节守恒。

## D4 独立验收与可选参考差分

- 原生 DRAM 的规范验收由独立机制、性质与手算时序用例给出；gem5 只作可选诊断证据，不是强制 oracle、逐 bit 或逐 tick 契约。有效的 gem5 语义可在清晰归因与代码评审后采纳；差异必须逐项判断，不使用统一误差容忍或时间偏移掩盖。历史参考包、日志、配置与 instrument/replay 补丁摘要以各 fixture 的 `provenance` 为唯一来源，索引见 [tools/reference](../tools/reference)。
- 事实：参考机为 Linux x86_64；现有 `../gem5/build/RISCV/gem5.opt` 的 checkout `d22064c1` 既非固定 `fed0e07e…`，也**不能**由 checkout 证明二进制 revision，故不得作为等价 oracle。Nix 可用性是可选参考诊断的前置条件，不是改用未管理参考包的借口。
- **不覆盖现有 checkout**：在独立目录用固定 `fetchGit` 的 Nix derivation 构建参考 `gem5.opt` 与驱动；现有二进制仅可做冒烟。
- **可选重放器**：`MemCtrl` 只有一个端口，不能直接接两个端口。用一个 replay SimObject 确定性合并两条请求流并保留 requestor ID，输入仲裁 tie-break 与 retry 策略和 Rust 使用同一冻结序号；保持被阻塞包与 `recvReqRetry`，默认不接 cache/bus；若加 bus 必须显式建模。驱动/观测若无现有等价，则在 `vendor/gem5/` 放 Nix 声明的只读 instrument，不改变控制器逻辑。
- **两种排空语义**：固定版本 `allRanksDrained()` 调用 `inPwrIdleState()` 与 `inRefIdleState()`；[dram_interface.hh](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/dram_interface.hh) 的 `inPwrIdleState()` 在本配置关闭低功耗时直接返回 true。因此不能推断 checkpoint drain 等待关行，也不能以它替代物理写数据结束的观测。原生正常停止排完已承诺命令/数据和响应，允许保留开行；参考分别记录 source 完成、命令调度/设备 ready 与 checkpoint drain。可选 D4 对照比较相同义务集合，checkpoint drain 仅作独立诊断，不用时间偏移改写原生退出时刻。
- **已运行切片（可选诊断）**：固定 Nix 参考包、日志、配置与 instrument/replay 补丁摘要以各 fixture 的 `provenance` 为唯一来源，历史探针、fixtures 与来源身份索引见 [tools/reference](../tools/reference)；已覆盖冷读、刷新、单写、繁忙写跨刷新、读容量两种到达与写容量耗尽。Python [check_refresh.py](../tools/reference/check_refresh.py) 与 [check_capacity.py](../tools/reference/check_capacity.py) 保留为手工可用探针，校验地址、`host_ready` 与端口 `responses`。Rust 原生测试不再读取这些 fixtures；原生验收见[控制器测试](../src/memory/dram/controller/tests.rs)、[容量用例](../src/memory/dram/controller/tests/capacity.rs)与[繁忙写跨刷新用例](../src/memory/dram/controller/tests/refresh.rs)。单写日志确认 checkpoint drain 在 ACK 时返回，早于已调度 WR 及计划数据结束；`ready at` 是计划时刻，不是物理完成事件的实际观测。上述切片一致不构成 D4 整体等价或物理完成证明。完整配置导出仅用于可选诊断。
- **响应边界**：固定版本 [MemCtrl::accessAndRespond](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/mem_ctrl.cc) 计算响应就绪期限；[PacketQueue](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/packet_queue.cc) 对同 tick 就绪响应的串行送达使 Replay 收包时刻不能代表控制器完成时刻。只读 instrument [0002-response-ready.patch](../vendor/gem5/0002-response-ready.patch) 记录 `host_ready`，fixture 同时保留端口 `responses`；可选诊断对比 `host_ready`，Python [scenario.py](../tools/reference/scenario.py) 经 [check_capacity.py](../tools/reference/check_capacity.py) 同时校验两者，不做 tick 偏移。原生测试不读取这些 fixture。
- **流程（可选诊断）**：先导出并匹配配置，再重放。按请求身份与事件种类对齐，全部用原始 tick，不用任意时间偏移；输入流不一致时报告为输入不匹配而非时序差异。先手算机制，再冻结流逐项归因。未跑参考机不影响原生独立验收，但不能据此声称 gem5 等价。

| 比较项 | Native | gem5 参考 | 规则 |
| --- | --- | --- | --- |
| 到达/合格性 | 计划到达 + 实际合格受理 | 对应 tick | 原始 tick；输入不一致即失败 |
| 受理/retry | 接受、拒收、retry 序号 | 同输入仲裁 | tie-break/retry 用同一冻结序号 |
| 解码与命令发出 | 解码地址、选中命令与发出 tick | 对应命令 trace | 逐命令比较 |
| 读 ready/前递 | 各 burst 设备 ready、是否前递 | 读命令/前递事件 | 前递按单片段原始范围 |
| 读响应 | 按上文聚合 ready 与显式延迟产生 | `host_ready` 期限 | 比较 `host_ready`；全前递与部分前递分别覆盖 |
| 写退休 | 最后一个组成 WR 发出 tick | WRITE 命令/调度 trace | 对照原始命令时刻 |
| 宿主 WriteAck | 受理 + `frontend` | `host_ready` 期限 | 比较 `host_ready`；与 WR 发出分别记录 |
| 端口送达 | System/互连已交付端口；不参与 DRAM 控制器完成比较，不建模 gem5 PacketQueue 串行送达 | Replay `responses` | 仅记录，不与原生完成比较 |
| 数据总线结束 | 同一 WR + `tCWL + tBURST` | 单独数据结束 | 不作为 WriteAck |
| 必需工作排空 | 无未响应父项、在途数据/命令或进行中刷新 | 相同工作集合的完成事件 | 排除纯未来刷新期限；不把开行本身算在途工作 |
| gem5 checkpoint drain | 单独记录，不等同原生退出 | `m5.drain()` 返回 tick | 低功耗关闭时 power-idle 检查短路；不作为关行或物理数据结束的证明 |
| 重叠写功能数据 | 受理时采样 | 不同采样时点 | 仅宿主功能测试，不参与时序等价 |

## 实施阶段

每阶段 TDD：先以公开 Interface 驱动真实下一层依赖观察失败，再实现；只跑相关检查。阶段末审查职责、重复定义与无价值抽象，经人工允许和 Code Review 后提交。

| 阶段 | 交付 | 完成判据 |
| --- | --- | --- |
| D0：范围与语义定案 | 核验 P7 集成；定案上述语义并记录独立验收入口；固定版本重放器与配置导出保留为可选诊断 | 独立机制/性质/时序用例可重复运行；记录接受/拒收/调度/完成含义；明确一致项与刻意不同项；未跑参考机不影响原生验收，但不能据此声称 gem5 等价 |
| D1：配置与设备时序 | 强类型配置、RoRaBaCoCh 相对解码、bank/rank/bank-group 状态与合法性 | 行命中/冲突、ACT/PRE/RD/WR、激活窗口、同/异 bank group、读写切换、非法配置；边界前一 tick 拒绝、边界 tick 可执行 |
| D2：控制器闭环 | 有界读写队列、FR-FCFS、写排空、精确前递/合并、burst 拆分聚合；接入统一事务路径 | 两请求方无丢失/重复完成/丢 retry；拒收无副作用；容量不足不留部分请求；部分写与同地址读写 |
| D3：刷新与事件生命周期 | all-bank refresh、`start`、最早事件唤醒、停止与排空 | 长空闲、刷新边界、刷新与写排空竞争；跳跃与逐事件推进一致；无同 tick 自旋或假排空 |
| D4：独立验收与可选参考差分 | 独立机制/性质/时序测试；可选 gem5 对照与失败最小化 | 独立用例覆盖准入/拒收/重试、命令时序、刷新、排空与合法父槽背压；gem5 差异逐项判断并可采纳有效语义；差异不用宽泛误差容忍或时间偏移掩盖；仅可选 gem5 对照要求该场景父槽上限未触发 |
| D5：板级与交付 | Python 装配（Rust Board 已接入，见[原生测试](../src/board/tests/native_dram.rs)）、统计、可选 Ramulator、实际负载 | 两种 CPU、已有内存测试、Linux 冷启动（CPU 启动不依赖 DMA）通过；真实 CPU/DMA 争用须在原生后端单独验收；原生路径不建/链 Ramulator 可运行，启用后相关验收通过 |

D1、D2 可按纵向切片交错，但无刷新模型不得标记为详细 DRAM 完成，也不得静默用于正式实验。

## 验证与观测

- **机制用例**：顺序行命中、交替冲突、bank 并行、同/异 bank group、连续激活、读写切换、队列满、写合并、精确片段前递、跨 burst、刷新阻塞与排空。预期值来自独立机制/性质推导或声明配置计算，不从待测实现回算，也不依赖 gem5 fixture。
- **调度输入**：冻结到达时间、身份、地址、尺寸、方向、请求方；背压保留原请求仅按 retry 重试；同时保存计划到达与实际受理。gem5 现有 trace 仅作可选诊断；需要补充时仅加只读观测，补丁入 `vendor/gem5/` 并 Nix 声明。
- **配置来源**：运行时参数以 [Config::ddr4_2400_8x8](../src/memory/dram/config.rs) 为唯一预设源；固定 gem5 导出 fixture 仅记录 revision、覆盖项与摘要作可选诊断，不引入其 Python 运行时。DDR4-2400 8x8 的时序、几何、页面策略、访问次数上限与地址映射默认值另由[固定预设回归](../tests/native_dram.rs)逐项核对。
- **宿主功能**：复用原子、可见性与事务测试；功能采样与 gem5 的差异用明确负载和宿主契约测试隔离，不污染时序结论。
- **可选交叉检查**：Ramulator 与 gem5 均为可选交叉检查，仅作合法时序/趋势/功能诊断，不要求逐周期相等；独立原生机制/性质/时序用例才是验收依据，任一交叉检查都不替代它。
- [NativeDramStatistics](../python/gem5rs/_types.py) 以目标名索引。请求按受理和主机完成计数，拒收按尝试计数。burst 按计划提交计数，前递和合并单列。等待时间从受理到列命令，服务时间从列命令到数据就绪或写结束，刷新时间覆盖准备至完成。显式停止时分层快照冻结在测量边界，已确认的写可能仍需后台排空。
- 多个 burst 的计时区间可以重叠。[计数边界验收](../src/memory/dram/controller/tests.rs)要求等待或服务时间总和超过 `u64::MAX` 时[控制器](../src/memory/dram/controller.rs)返回错误，保留该 burst 的排队状态，且不提交对应的设备命令或统计增量。
- **性能**：同负载记录宿主耗时、事件数、峰值内存与结果，覆盖空闲/饱和；优化必须保留已验收轨迹，不预先承诺超越 gem5/Ramulator。

## 交付与扩展

[Cargo feature](../Cargo.toml) 与[构建脚本](../build.rs)控制外部 FFI。关闭 feature 时不得探测、编译或链接 Ramulator。启用但缺少锁定依赖时必须失败。装配和回归见[工作流索引](workflows.md)、[Rust Board](../src/board/tests/native_dram.rs)和 [Python 包](../tests/e2e/native_dram.py)。

后续扩展复用现有地址解码、时钟和功能内存。缓存一致性与双核范围以[后续路线](next_plan.md)为准。

## 执行切片 S1–S14

切片按依赖顺序组织，开发与审查流程见[开发规范](../AGENTS.md)。

| # | 允许路径 | 种子失败测试 | 覆盖与验收证据 / 停止条件 | 依赖 |
| --- | --- | --- | --- | --- |
| S1 | `src/memory/dram.rs`、`tests/native_dram.rs` | 新增 RoRaBaCoCh 已知向量失败；既有配置测试作回归 | 映射向量、aperture<=capacity、高基址；单轮后停 | 现有切片 |
| S2 | `tools/reference/`、`vendor/gem5/`、Nix | 可选诊断：冻结流重跑一致 | 导出 fixture 与事件定义表；未跑参考机不阻塞原生验收 | 无 |
| S3 | `src/memory/dram/{config,timing}.rs`、`tests/native_dram.rs` | ACT/PRE/RD/WR 边界、同/异 BG、tXAW | 设备合法性；不接调度 | S1 |
| S4 | `src/memory/store.rs`、`src/memory.rs` | 既有 RAM 字节/原子功能契约通过抽取后的真实存储 | 每区间一份存储，暂保持执行时点；新增后端接入时复用同一组契约测试 | 无 |
| S5 | `src/memory.rs`、`src/memory/{fixed,system}.rs`、新增 `RamTarget` 文件、回归 | 迟写不改已受理读、拒收零副作用 | 构造统一 `RamTarget`/backend 并注入 storage；删旧 `Ram` | S4 |
| S6 | `src/memory/dram/controller.rs`、配置+测试 | 合并前容量整拒 | 同步准备、`max_parent_requests`、包络 | S3,S5 |
| S7 | `src/memory/dram/scheduler.rs`+测试 | 无缝命中 vs 冲突、稳定平局 | FR-FCFS + high/low + `minReads/minWritesPerSwitch` 切换 | S3,S6 |
| S8 | 控制器/调度测试 | 原子请求分类、拒收无副作用、片段前递 | 两不相交合并写、部分重叠、跨 burst | S7 |
| S9 | `src/memory.rs`、`src/memory/system.rs`、`src/memory/dram/{controller,scheduler,refresh}.rs`、生命周期测试 | 长空闲、刷新/写排空竞争、无自旋 | `start` + 逐事件等价；跳跃需证明 | S7 |
| S10（可选诊断） | `tools/reference/`、`vendor/gem5/` | 可选：冻结流重放可归因；未跑参考机不阻塞原生验收 | 可选 replay 合并两流与配置导出；不作为原生验收门禁 | S2,S9 |
| S11（可选诊断） | 差分报告工具 | 可选：注入篡改被拒 | 失败归因与 scope 不匹配硬失败；非强制门禁 | S10 |
| S12 | `src/memory/system.rs`、`src/board.rs`、`src/board/*` | 两种 CPU 走 native、默认仍 Fixed | CPU/Linux 冷启动（不依赖 DMA）；CPU-DMA 争用另列 D5 | S9 |
| S13 | `src/native.rs`、`src/lib.rs`、`python/gem5rs/*`、`_native.pyi`、typing 测试 | 应过/应拒两例 | 实际原生绑定+`.pyi`；devenv 安装包跑 `ruff check`、`ruff format --check`、`mypy --strict` | S12 |
| S14 | `Cargo.toml`、`build.rs`、`ramulator.rs`（仅在需要时含 `Cargo.lock`/模块门控） | 关 feature 不探测/不编译；开则回归 | 构建门控已验收；运行时与 D5 状态见「交付与扩展」 | S12 |

## 实现不变式

[控制器恢复](../src/memory/dram/controller.rs)只接受已排空的存档。每个父请求产生一次主机响应，每次物理读突发还产生一次数据就绪事件，因此下一事件序号等于完成请求数加读突发数。完成数须等于受理的读写请求总数，行分类总数须等于物理突发总数，读写缓冲峰值分别不得超过配置容量和对应的累计突发数。各方向有物理突发时峰值必须为正。[跨突发读取用例](../src/memory/dram/controller/tests.rs)检查错误存档被拒绝后仍可恢复有效存档。

- 每个已受理父事务恰好终结一次；拒收在任何功能、预留或时序副作用之前发生；错误不得孤立已受理子项。
- 每个物理 RAM 区间恰好一份字节；所有区间共享唯一 reservation 域；任何后端都不得复制第二功能路径。
- 时序合法性只由设备层判定，控制器/调度器只查询并按选中序列提交。
- 同 tick 处理全部到期工作；过期唤醒只触发重评估，不静默丢弃未处理工作。
- 未进入声明等价集合的差异必须显式标注，不用误差容忍或时间偏移掩盖。
- D5 验收完成前默认后端保持 Fixed，原生或 Ramulator 不得被静默设为默认。

## 未决操作前提

- 可选参考诊断的 Nix 可用性与独立构建目录需监督确认；现有远程二进制 revision 未知，不能作 oracle。
- 原生 CPU/DMA 争用复用 [P7.4 设备和客户程序](p7_plan.md#p74-dma-索引)。Linux 冷启动独立验收。
- 现有 gem5 trace 是否足以覆盖可选事件表诊断、避免新增只读补丁，按需在显式诊断时确认。
- 固定版本兼容：`activateBank` 以 `actTicks.back()` 的真值判断窗口最旧项，tick 0 会被当作空哨兵而跳过 tXAW；原生激活窗口同步这一行为，以避免可选参考差分在零 tick 窗口上的来源偏差。见[零 tick 窗口用例](../src/memory/dram/timing/tests.rs)。
