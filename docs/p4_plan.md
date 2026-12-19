# P4 完整五级顺序核与性能优化

## 1. 范围与前置条件

在 [P3 单核内存子系统](p3_plan.md) 完成后，完善单发射、顺序执行、顺序提交的五级核。P3 提供稳定的端口、MSHR、背压、故障、观察和排空契约；P4 不复制缓存实现，也不以改变内存参数代替 CPU 改进。

目标包括公共架构状态、明确的流水阶段、完整 bypass、冒险检测、分支预测、取指恢复与有界队列、LSU 和 CPU store buffer。多核、乱序执行、允许年轻指令越过未完成 load、详细 DRAM、MMU/全系统和新增特权能力不属于本阶段。

## 2. 架构与预测

### CPU 公共职责

公共状态、退休、实验服务与架构报告见 [ArchState](../src/cpu/arch.rs)。两个核的组装入口见 [instantiate_core](../src/board/run.rs)。[BlockingCore](../src/cpu.rs) 管理阻塞阶段、机器态与定时器；[FiveStageCore](../src/cpu/pipeline.rs) 管理流水阶段、前递、停顿和重定向。

P4.1 的逐周期验收入口为 [Blocking 提交与访存轨迹](../src/cpu.rs) 和 [FiveStage 阶段推进及副作用优先级测试](../src/cpu/pipeline.rs)。两种核的真实 ELF 架构轨迹由 [bare_metal](../tests/e2e/bare_metal.py) 对照 Spike。

### 分支预测模块

- 预测器通过 `DirectionPredictor` trait 与共享 BTB/RAS 框架接入，`PipelineConfig` 用 `direction_predictor` 选择 `static`、`bimodal`、`gshare` 或 `tournament`；方向预测器实现自己的可序列化状态，BTB/RAS/历史由框架统一保存和恢复。默认保持 `gshare`，新增 TAGE/循环预测器等只在预测器模块内扩展。当前方向预测使用二位饱和计数器与带 tag 的 BTB，全局历史仅在 `gshare`/`tournament` 中参与索引；条件分支在 EX 解析时投机更新历史并压入恢复快照，陷入、特权重定向等冲刷未退休分支时回滚到最早未退休分支前的历史，BTB/RAS/方向表仍只在退休时训练。投机快照随预测器状态进入 checkpoint；FENCE.I 同时清空历史和快照。
- 预测输出下一 PC 和随指令携带的预测记录。IF 查找只能使用此刻已知信息，不能读取尚未返回的指令或真实分支结果；BTB 未命中先走顺序路径。
- 操作数在 ID 就绪时，条件分支可用真实后继提前重定向取指前端；操作数依赖未决或较老控制流尚未解析时仍在 EX 解析。ID 解析按与 EX 相同的生产者年龄读取边沿开始时已退休的寄存器、已就绪的 MEM/WB 结果；边沿开始时仍在 EX 或尚未在 MEM 就绪的生产者会阻塞解析。MEM 查询或翻译在本边沿完成的 load 结果仅在 `mem_load_bypass` 允许时通过显式 MEM→ID 旁路使用，其余未退休 load 结果同样受该配置约束。新取自取指前端的指令可在进入 ID 的同一边沿经显式取指→ID 旁路解析条件分支，该路径读取新取指及同边沿推进后的较老 EX/MEM/WB 状态，且仍受较老控制流与 `mem_load_bypass` 约束。EX 比较预测下一 PC 与真实下一 PC，记录预测统计和恢复样本，并在错误时由 CPU 冲刷流水线、更新取指代际并恢复正确路径；预测模块不操作流水寄存器或发送内存事务。提前启动的取指在 EX 核查，后续陷入或冲刷会丢弃对应状态。已预测正确的 taken 分支不应再触发重定向。
- 第一版在提交时训练计数器和 BTB，不使用需要回滚的投机历史。预测记录在冲刷时失效，错误路径和故障指令不训练；将来引入 RAS 或投机历史时再定义恢复接口，不能预先挂空方法。
- 查找延迟、CPU 边沿和恢复过程共同决定代价，不额外硬加一个重复的“分支罚周期”。分别报告预测次数、方向错误、目标错误、BTB 命中、冲刷及错误路径流量，定义分母与统计时点。
- 验收覆盖总跳转/总不跳转、交替方向、BTB 冲突、间接跳转目标变化、错误路径故障及迟到取指响应；比较两种预测器的提交结果，并手算短程序的恢复时序。

### 流水寄存器、冒险与 bypass

[执行阶段](../src/cpu/pipeline.rs)按[译码类别](../src/riscv/decode.rs)选择 `alu_cycles`、`multiply_cycles` 或 `divide_cycles`，均为占用 EX 的总周期数。分支和访存不占用额外整数算术周期。单发射顺序核的 EX 一次容纳一条指令，独立算术指令也需等待。与 [Minor 功能单元](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/BaseMinorCPU.py#L154-L169)比较时，不能将流水化单元的结果延迟直接用作连续发射间隔。

- 明确 IF/ID/EX/MEM/WB 的输入输出、有效位和下游接收条件；[阶段锁存器](../src/cpu/pipeline/stages.rs)以 current/next 成对保存并在边沿统一提交，[流水边沿](../src/cpu/pipeline.rs)基于边沿开始状态计算下一状态，避免函数调用顺序造成意外的跨级直通。允许的组合路径必须显式定义。
- 解码产生源/目的寄存器、立即数和操作类别，流水状态携带解码结果，不让预测器、冒险检测和 LSU 各自重复解释指令。
- bypass 根据生产者年龄与结果就绪状态选择最新的合法值，明确 EX/MEM、MEM/WB 到 EX 的路径。分支比较、地址计算复用操作数选择，store 地址与 store 数据依赖分别处理。
- x0 不产生依赖；未返回的 load、被冲刷或无效的指令不能提供结果。数据尚未就绪时停顿，load-use 代价由阶段时序决定，不能读取未来响应。
- 固定老指令异常/退出、冲刷、背压、正常推进的优先关系；年轻指令不得产生无法撤销的副作用。流水控制不直接修改缓存状态。
- store 查询完成的边沿与其他已就绪 MEM 结果一样移入 WB 并向 EX 前递，不为查询完成额外占用一个 MEM 周期。WFI 不等待非特权 WB 指令退休即可在 EX 准备，但仍按顺序退休并在进入中断等待前等待更老 store 完成；普通系统指令维持 WB 串行化。
- 允许的同边沿组合路径限于：WB 退休更新寄存器与已提交写后供 EX、ID 和前端读取；边沿开始时已就绪的 MEM 结果及边沿内完成的 store 查询/翻译前递结果向 WB 和 EX 推进；这些边沿内完成的 load 结果仅在 `mem_load_bypass` 允许时经显式 MEM→ID 旁路供 ID 使用；新取自前端的指令经显式取指→ID 旁路在进入 ID 的同一边沿解析条件分支；EX 结果只写入 MEM，不向 ID 提供操作数。服务指令未退休时不提前解析其后的分支。

### LSU 与 CPU store buffer

CPU store buffer 属于 P4；缓存 writeback buffer 属于 P3。两者容量、责任和统计独立。

- 第一版使用有限容量 FIFO，只接收已提交的普通内存 store；满时阻塞提交，通过 P3 端口按顺序排出，保留被拒收请求直到重试，不提前释放未完成责任。
- 在提交前完成可确定的地址、权限、对齐和目标属性检查。只有 P3 契约明确允许提交后处理写故障的目标才允许提前提交；不能保证时等待写响应后提交，不能把迟到的写失败伪装成已退休指令的精确异常。
- load 查询更老的 store，采用最新重叠优先、单条完整覆盖才前递的规则；部分覆盖等待，不合并多个条目。依据与查询时序见 [访问模型](p4_access_plan.md)。不得读取被 buffer 遮蔽的旧值。
- 不把 CPU store buffer 的前递当作寄存器 bypass；前者按地址和字节顺序，后者按寄存器依赖选择。
- 分支冲刷不能删除已提交 store。MMIO、内存屏障和正常退出按规定等待更老 store 完成；硬预算保留 buffer 中的未完成责任。观察必须包含尚未排出的最新写数据。
- 队列写故障按预定系统错误语义报告，保留地址、请求及原始测量结束原因。异常、停止、ROI 和 observer 对提交与实际写入完成的口径必须分别定义。

## 3. 装配与复验

访问资格、FENCE.I 和投机 load 扩展位置见 [端口访问与指令同步](p4_access_plan.md)。

Python 通过 `FiveStageCore(..., pipeline=PipelineConfig(...))` 装配五级核。默认配置保留 P3 的时序。参数类型见 [PipelineConfig](../python/gem5rs/_types.py)，顺序与动态预测、取指队列深度、store buffer 和挂起模式的可运行对照见 [P4 实验](../tests/e2e/pipeline_timing.py)。`fetch_depth` 以条目计，单发射宽度固定为一条。

[取指前端](../src/cpu/pipeline/frontend.rs)按 CPU 周期计时。预测查询与指令读取并行，`lookup_cycles` 为基本一周期之外的查询延迟，指令与预测都就绪才能进入 ID。`lookup_interval` 为相邻查询的最小发起间隔，至少一周期。顺序流可重叠查询，受取指槽位限制。预测跳转时，目标查询需等预测结果再加 `feedback_cycles`。等待期间不沿顺序路径增发请求。EX 重定向取消旧目标等待，仍遵守查询端口间隔。该模型不复刻 Minor 的整行取指。

提前提交资格由实际数据端口路径及目标契约派生，定义见 [端口访问契约](../src/memory/access.rs)。CPU 在退休时向 observer 提供地址和写入字节，队首保留到写响应。设备访问按响应提交。ROI 服务、同步故障、屏障和正常退出等待更老的写完成。指令预算可停在最后一条 store 退休之后；未发出的已提交写计入 `outstanding`。指定地址的缓存观察中，逻辑值优先包含已退休的缓冲字节，backing 值来自 RAM。下游迟到写失败通过 `failure` 报告，排空期间同时保留原始测量结束原因。启用 `suspend_idle` 时，等待写缓冲排空的 WFI 或满队列阻塞在写响应到达前跳过空闲边沿，并保留跳过边沿的状态、占用和阻塞计数。实现见 [LSU 与写回](../src/cpu/pipeline.rs)、[缓冲字节选择](../src/cpu/pipeline/stores.rs) 和[停止与排空](../src/memory/system.rs)。

在项目根目录运行 `devenv shell -- bash tools/check-pipeline-timing.sh`。冻结 ELF、P3 内存配置和 10 个 ROI 的同频实测见 [P4 测量记录](p4_reference_results.md)。

## 4. 实施顺序与验收

- [x] P4 性能观测：阶段推进/阻塞、稳态提交间隔、hazard/bypass 和控制恢复明细已有 [计数口径](pipeline_statistics.md)、定向探针与 [整套实测](five_stage_performance.md)。同频参考的原有时序与计数保持不变；队列占用及访存延迟分布的历史测量范围见该记录。
- [x] P4.1：提取公共架构状态与提交模块，明确阶段推进、异常和副作用规则；保持既有架构结果和迁移前时序。
- [x] P4.2：[RV64I 解码](../src/riscv/decode.rs)、[流水线冒险与前递](../src/cpu/pipeline.rs)、[逐周期验收探针](../src/cpu/pipeline/performance_tests.rs) 与[观测口径](pipeline_statistics.md)。
- [x] P4.3：预测器、取指恢复与有界前端。两种预测策略得到一致的架构结果；短程序的预测、恢复和迟到响应时序可手算。
- [x] P4.4：LSU 与 CPU store buffer。覆盖队列满、端口重试、字节前递、重叠读写、MMIO、屏障、写故障和退出排空。
- [x] P4.5：仅在流水线无法推进时挂起事件，区分宿主速度与模拟性能；固定指令/tick 预算下核对提交时刻和统计，单独验证事件预算的新边界。
- [x] P4.6：同频、同 P3 内存配置、同 ELF/ROI 比较。理想单周期取指和无等待条件下，独立 ALU 流在填满流水后达到每周期一条提交；依赖及访存探针满足既定阶段代价。MicroBench 验证整体行为，不用单次加速比代替正确性证据。

每一步完成定向测试再进入下一步。测试同时覆盖 cache miss、下游背压、预测错误和异常的交互。构建、安装后 strict mypy 与测试通过 devenv 执行；性能扫描默认关闭 Spike，架构差分单独显式运行。经验数据与当前模型限制见 [测量记录](p3_reference_results.md)。
