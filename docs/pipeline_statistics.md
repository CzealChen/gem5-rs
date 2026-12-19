# FiveStage 观测口径

公开入口是 `result.layers.cpus[name].pipeline`；ROI 对应 `result.region_layers`。类型定义见 [PipelineStatistics](../python/gem5rs/_types.py)，采集见 [pipeline.rs](../src/cpu/pipeline.rs)，计数与分桶见 [metrics.rs](../src/cpu/pipeline/metrics.rs)。Blocking 的 `pipeline` 为 `None`。AM 报告版本见 [报告入口](../tools/am_benchmark.py)；原生绑定仍使用既有 JSON 返回签名。

## 阶段边沿采样

每个尚未停止的 CPU 边沿采样一次，空闲挂起时按跨过的边沿数累计，包含启动与终止边沿；`edges` 是样本数，不等于 elapsed ticks / period，完整执行通常多出启动样本。非边沿响应和排空不补样本。边沿数使用 `u64`，含起始边沿的样本数超过上限时，[实时采样和空闲补计](../src/cpu/pipeline/metrics.rs)均报错。周期为 1 时，截止到倒数第二个 tick 可记录 `u64::MAX` 个样本，推进到最后一个 tick 会超限，见 [WFI 恢复对照](../src/board/tests/checkpoint.rs)。利用率分母统一使用 `edges`。

WFI 等待期间仍按 CPU 周期计入边沿、各级状态和占用直方图。唤醒边沿只采样一次。等待时间 `wfi_wait_ticks` 按 tick 计，观测截止在两个边沿之间时只统计已到达的边沿。跨刷新与恢复的统计对照见[板级测试](../src/board/tests/checkpoint.rs)。WFI 或满写缓冲等待写响应时，`suspend_idle` 的空闲挂起按静止状态补计阶段、提交槽、存储占用与对应边沿计数，开关挂起不改变分层结果。

空闲挂起不得推迟中断采样。取指等待期间的定时器边界与无中断源时的跳周期计数见[流水线对照测试](../src/cpu/pipeline/performance_tests.rs)，WFI 唤醒另见[设备测试](../src/devices/tests.rs)。

| 字段 | 含义 |
| --- | --- |
| valid | 边沿推进前该级有指令或在途工作 |
| idle | 推进前无工作，即使该边沿后来接入新工作仍记 idle |
| advanced | 边沿开始时的工作成功交给下一级；WB 为成功提交 |
| waiting | IF 等待取指响应或[队首预测结果](p4_plan.md#分支预测模块)，或 MEM 等待数据响应、地址翻译或 store 查询；仅当工作未推进/冲刷时计入 |
| blocked | 有工作但既未推进/冲刷，也非本级响应等待；包括下游占用、服务序列化与预算边界阻塞 |
| flushed | 缓冲中的指令被重定向丢弃，或终止边沿未推进的工作被结束 |

每级满足 `valid + idle = edges`、`valid = advanced + blocked + waiting + flushed`。互斥归类优先级是 advanced → flushed → waiting → blocked；不同阶段可以同时有效或阻塞，不能跨阶段累加为执行时间。IF 包含取指请求与返回缓冲，ID/EX/MEM/WB 对应当前模型的状态槽；这些是模型状态采样，不是 RTL 单元占空比。

重定向后尚未返回的旧代取指继续计等待，其响应被消耗时更新旧的 `discarded_fetches`；不虚构一次边沿级 flushed。终止后的统计保持不再采样，但迟到响应仍可增加 discarded_fetches。

停止通知清空前端缓冲和[尚未发出总线请求的翻译查询](../src/cpu/pipeline/translation.rs)。已发出的取指在撤回或交付时[释放请求额度](../src/cpu/pipeline/performance_tests.rs)，每次丢弃只计一次。排空期间的变化不回写计量结束时保存的分层统计。

[精确陷入测试](../src/cpu/pipeline/performance_tests.rs)核对处理程序读出的 `mepc`、`mcause` 和冲刷计数。陷入时已返回且被丢弃的取指包括 IF 缓冲、ID 和尚未完成的 EX 指令。同步异常在 WB 记一次 flushed，故障指令不计入丢弃的年轻取指。同一边沿上的特权返回和中断重定向保留各级冲刷记录，每级最多计一次。

ROI 在 WorkBegin/WorkEnd 提交时保存快照，先于同边沿年轻指令的 EX 活动。阶段采样在边沿末完成，因此 ROI 阶段样本包含 begin 边沿、排除 end 边沿；事件计数则精确以标记提交为边界。

## 提交间隔与前递

`commit_gap` 记录相邻普通提交的周期间隔，包含全程序填充后的首对提交，但没有第一条指令之前或最后一条之后的间隔。WorkBegin/WorkEnd 不产生间隔样本，并重置前一提交时刻，避免跨 ROI 的间隔污染；单个 ROI 有 N 条提交时共有 N−1 个间隔。

所有直方图使用固定区间 1、2、3、4、5–8、9–16、17–32、33–64、≥65 周期，另保留精确 `total_cycles`。分桶有界，不能从桶推导精确 p99；平均值使用 total_cycles / 样本数。稳态吞吐探针排除填充/排空，使用中间连续提交的间隔验证 IPC=1；全程序直方图本身不代表纯稳态 ALU 吞吐。

`bypass` 按源路径和消费者操作数累计，每使用一个寄存器操作数计一次。一个指令可能计两次，不能把总和当作指令数。

| 来源 | 含义 |
| --- | --- |
| mem_alu / mem_load | 本边沿离开 MEM、尚未写回寄存器文件的 ALU/load 结果，由显式前递送到 EX |
| wb_alu / wb_load | 本边沿 WB 已更新寄存器文件、随后 EX 读到该结果；是同边沿寄存器文件路径，不代表额外实现的 mux |

消费者区分 ALU rs1/rs2、load 地址、store 地址/数据、条件分支 rs1/rs2 和 JALR 目标。MEM 结果优先于 WB 的同名目的寄存器；x0 不产生前递，在 EX 判为故障的指令不记录成功的操作数消费；稍后收到访存故障的请求仍保留已经发生的消费计数。

[前递配置](../python/gem5rs/_types.py)的 `mem_load_bypass` 控制 MEM 阶段的加载结果能否供同一边沿的 EX 使用。关闭时，直接消费者等到 WB；独立指令不增加等待，写入 x0 不产生依赖。该配置同样适用于从 store buffer 转发的加载结果、LR 和 AMO 返回值以及 [SC 成败码](../tests/e2e/privileged_core.py)。见[地址翻译与分支验收](../src/cpu/pipeline/translation.rs)和[稳态用例](../tests/e2e/pipeline_timing.py)。

`load_dependency_wait` 是边沿开始时 load 数据响应或 store 查询未完成且 EX 依赖该 load 的样本数。`load_ready_blocked` 是 load 已在 MEM 就绪、相关 EX 仍未推进的非终止边沿数，以当边沿 MEM 提供给 EX 的结果为准。地址翻译完成后同一边沿从写缓冲取得的数据也计入就绪判定。它不涵盖将来所有可能的气泡原因，也不与旧的 `load_use_stall_ticks` 等同：后者累计边沿之间的时间，响应在下一边沿前到达时，两种口径不同。固定数据延迟 7 周期的探针可以有 7 周期旧等待时间、6 次未就绪样本、0 次就绪后阻塞。

## 控制流与恢复

`conditional_branches`、`jal`、`jalr` 在 EX 成功执行时分开计数。`conditional_redirects` 计条件分支实际 next PC 与预测 next PC 不同的次数。现有 `branches` 是上述三种指令的总和。

五级核的 `redirects` 记录 EX 发现预测后继与实际后继不符时的重定向。操作数在 ID 就绪的条件分支可以提前启动正确路径取指，但仍由 EX 记录预测统计、恢复样本和重定向；ID 解析使用与 EX 相同的生产者年龄和 `mem_load_bypass` 约束，读取边沿开始时已退休的寄存器与已就绪的 MEM/WB 结果，不读取边沿开始时仍在 EX 的生产者；边沿内才在 MEM 完成并成为就绪的 load 结果仅在 `mem_load_bypass` 允许时通过显式 MEM→ID 旁路使用。新取自前端的指令可在进入 ID 的同一边沿经显式取指→ID 旁路解析条件分支，使用新取指与同边沿推进后的较老 EX/MEM/WB 状态。较老控制流未决时不提前解析，提前取指在 EX 核查，陷入或后续冲刷会清除对应状态。代码页改映射后，旧 BTB 表项可能把普通指令预测为跳转。纠正该预测也计入重定向，普通指令不计入 `branches` 或 `predictions`。见[代码页改映射验收](p6_plan.md#翻译原子访问与内存时序)。

每次预测纠正创建一个恢复样本，起点为 EX 解决时刻，终点为第一条正确路径指令的成功提交。按退休序号关联，支持嵌套的连续跳转和重复 PC。若首条指令发生同步异常，或提交前因中断进入处理程序，保留 `recovery_started`，取消待匹配的样本。陷入后停止累计原分支的 `control_stall_ticks`，处理程序的提交不会补记原分支的完成次数或恢复直方图。见[陷入与恢复验收](../src/cpu/pipeline/performance_tests.rs)。

直方图按完成时刻归属 ROI，起点可能在 ROI 之外。全程序的 `recovery_started - recovery_completed` 包含被陷入取消和测量结束时仍在途的样本，ROI 内还需考虑跨区间完成。未完成的样本不补零。恢复时间包含正确路径直到 WB 的流水深度与访存等待，可能互相重叠，不能把累计恢复周期当作独占停顿时间或预期优化收益。

[特权探针](../workloads/p6_privilege.S)跳转到 `user_path` 后，首条指令在用户态读取 `mstatus`，触发非法指令异常。[安装包验收](../tests/e2e/privileged_core.py)核对无缓存和 L1 配置下五级核各有一次未完成的恢复，并用 Spike 对照架构状态。

## 验证入口

- [内存参考配置的统计基线](../tests/baselines/p3/reference.json)由[内存回归入口](../tools/check-memory-profiles.sh)验证全程序与 ROI 输出。
- [Rust 定向探针](../src/cpu/pipeline/performance_tests.rs)：独立/相关 ALU、连续同 rd、x0、load→store 地址/数据、MEM/WB 来源、分支操作数、全跳/全不跳/交替、JAL/JALR、迟到取指和 ROI 边界。
- [安装后公开统计测试](../tests/e2e/pipeline.py)：真实 MicroBench 的阶段分区恒等式、ROI 提交间隔样本数、类型可见性；接入 [check-all.sh](../tools/check-all.sh)。
- [整套性能数据](five_stage_performance.md)：不按 MicroBench 子项分别展示。


## 地址翻译

Sv39 启动配置的 I/D TLB 分别统计命中、未命中和失效条目。遍历完成后按 4 KiB、2 MiB、1 GiB 叶项分别计数，另记录实际 PTE 读取、A/D 更新、比较交换重试和被丢弃的迟到响应。[遍历计时](../src/machine/sv39.rs)将每次已结束或已取消遍历的持续时间累加到 `ptw_ticks`。并行遍历的区间可以重叠，因此总和可能超过最终 tick。[边界验收](../src/cpu/pipeline/translation.rs)覆盖正常完成和取消两条路径。总和等于 `u64::MAX` 时可以导出和恢复，超过该值时统计导出报错并拒绝保存检查点。

## 预测与已提交写

[目标表训练](../src/cpu/pipeline/predictor/mod.rs)参考 gem5 `fed0e07` 的 `src/cpu/pred/bpred_unit.cc`，仅实际跳转分配目标。数据相关参考同版本 `src/cpu/minor/scoreboard.cc` 的生产者就绪约束，用[加载后分支和连续写者探针](../src/cpu/pipeline/performance_tests.rs)验证本项目五级核的停顿、前递与冲刷。

每条在 EX 成功解析的控制流指令给 `predictions` 加一。方向错误率和 BTB 命中率以此为分母。`target_errors` 统计预测与实际都跳转而目标不同的次数；方向与目标错误互斥。冲刷由实际与预测 next PC 的比较决定，跳转到顺序地址时仍可出现方向错误。`wrong_path_fetches` 在 EX 重定向时累计失效的年轻取指请求，包含已返回和仍在途的请求；ID 提前重定向时按提前重定向时记录的请求数计入。迟到响应的回收口径见阶段边沿采样。

`store_retired` 计进入 CPU FIFO 的已退休写，`store_completed` 计收到写确认的条目，`store_forwarded` 计由单条更老 store 完整前递的 load。`store_full_cycles` 计 WB 的 store 因 FIFO 已满而等待的边沿。来源见 [FiveStage 统计](../src/cpu/pipeline/metrics.rs)。


## Store buffer 等待与指令同步

`store_lookup_started` 计查询发起次数，包含部分覆盖后的重试；`store_lookup_wait_cycles` 计边沿开始时查询在途的 CPU 边沿，包含完成边沿，不含发起边沿，零周期查询不增加该值。配置与时序契约见 [访问模型](p4_access_plan.md)。

`store_partial_wait_cycles` 计 load 因最新重叠 store 未完整覆盖而等待的 CPU 边沿，包含判定边沿、延迟查询与重试等待，每个边沿至多计一次；`store_order_wait_cycles` 计访存、屏障或退休因更老 buffered store 未完成而等待的边沿。它们与其他阶段阻塞计数可以重叠，不能相加为总执行时间。

`store_occupancy` 在 CPU 边沿推进前采样 FIFO 条目数，桶为 0、1、2、3、4、≥5；桶总和等于 `edges`，挂起补样本按等待写响应期间保留的占用计入。它是边沿样本，不是按 tick 加权的时间分布。

`store_completion_ticks` 为收到确认的 buffered store 从退休到确认的延迟总和；`store_completion` 按完成时刻累计同一延迟的周期直方图，非整数周期向上取整。尚未确认的写不进入完成分布，ROI 归属按完成时刻，起点可能在 ROI 之外。

两种核的 `CpuStatistics` 均提供 `instruction_syncs`、`instruction_sync_completed` 和 `instruction_sync_ticks`，分别计同步发起、CPU 收到完成确认及等待确认的 tick。FiveStage 的确认先于 FENCE.I 退休，二者不能等同；发起前等待 store buffer 排空由上述顺序等待计数描述。维护写流量见 `cache_transfers` 与缓存 writeback 计数，消耗的资源计入相应层，不额外硬加固定分支或同步罚周期。


## 前端资源与提交槽

`fetch_requests`、`fetch_slots`、`fetch_stale` 使用与 store_occupancy 相同的 0、1、2、3、4、≥5 桶，分别采样全部在途取指、当前路径预留/已返回槽位、旧代在途取指。每个直方图之和均为 edges；采样在边沿推进前，挂起按静止状态补样本。

`fetch_request_full_cycles` 和 `fetch_buffer_full_cycles` 表示对应资源达到配置上限的边沿数，不表示该边沿一定需要发新请求。`fetch_stale_cycles` 表示有旧代请求未回收；`fetch_empty_cycles` 表示队首无可交付指令，包含请求等待和空队列，不等于独占 CPU 停顿。`execution_serialized_cycles` 记录 EX 有指令但被 WB 的服务、特权操作、故障或退出序列化的边沿。

`result.layers.cpus[name].csr_serialization_ticks` 记录 CSR 串行化等待。五级核在 MEM 可推进且 EX 有指令时，若 WB 的 CSR 阻止 EX 发射，或 EX 的 CSR 等待 WB 清空，该边沿记一个 CPU 周期。两个条件同时成立只记一次。该指标与 `execution_serialized_cycles` 有重叠，不能相加。阻塞核始终为零。ROI 取起止标记提交时的计数差，见[相邻 CSR 与区间验收](../src/board/tests.rs)。

取指发起时，先排除同步、暂停和请求或缓冲槽位不足的边沿。其余边沿若未满足查询发起间隔，计入 `fetch_interval_wait_cycles`。间隔已满足但预测跳转目标尚未就绪时，计入 `fetch_target_wait_cycles`，包含预测查询和额外反馈延迟。两者互斥，均可与后端执行或等待重叠，不能直接换算成减少延迟后的周期收益。单槽被未完成查询占用时不重复计入目标等待。见[稳态验收](../tests/e2e/pipeline_timing.py)。

`commit_slots` 将每个活动或补偿边沿互斥归类：实际 retired 优先，其次 terminal；其他按边沿初始状态依次判定 store_full、data_wait、synchronizing、frontend，剩余为 pipeline。frontend 要求 ID/EX 都空且前端无可交付指令。桶之和为 edges，retired 等于 WB advanced。它是提交槽的状态分区，不是各因素可独立消除的 CPI 损失；同一流水线阻塞可影响多个边沿。

## Load 与预测补充

`load_completed`、`load_completion_ticks`、`load_completion` 记录真正发出数据请求的 load 从 CPU 发出到收到响应的次数、累计 tick 和周期直方图；包括故障响应，包含接收前排队与重试，不包含发出前依赖等待。完全由 store 前递的 load 不进入该分布。非整周期向上取整，按完成时刻归属 ROI。

`store_forwarded` 包含来自已提交 FIFO 或 WB 老 store 的单条完整覆盖；`store_pending_forwarded` 是来源为 WB 老 store 的子集。部分覆盖等待，不合并多个 store 或缓存旧数据。

`ras_predictions` 是成功到 EX 解析的控制流指令中，预测目标来自 RAS 的次数；`ras_errors` 记录其中预测 next PC 不同于实际 next PC 的次数。方向表的索引随取指记录传递，使用取指时的历史；条件分支在 EX 解析时投机更新方向历史并记录恢复快照，陷入、特权重定向等冲刷未退休分支时回滚，BTB、RAS 和方向表在退休时训练，FENCE.I 同时重置历史和快照。RAS 查找不投机 push/pop，因此无错误路径栈修改，但短调用或连续返回可能看到尚未更新的退休栈。参数与实现见 [PipelineConfig](../python/gem5rs/_types.py) 和 [预测器](../src/cpu/pipeline/predictor/mod.rs)。
