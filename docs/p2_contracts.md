# P2 M0 时序与事务契约

## 接口与校验入口

- 领域类型：[时间](../src/clock.rs)、[虚拟与物理地址](../src/address.rs)、[读响应数据](../src/memory/data.rs)。
- 数据所有权验证：[字节序列与缓冲区转移](../tests/memory_data.rs)、[真实事务交付](../tests/memory_transactions.rs)。
- 执行接口：[事件队列](../src/sim.rs)、[内存事务](../src/memory.rs)。
- 绑定验证：[Python 线程推进](../tests/e2e/concurrency.py)、[跨语言默认配置](../tests/e2e/configuration_defaults.py)。
- Python 配置默认值由 [Rust 默认配置导出](../src/native.rs)生成；安装当前原生包后运行 `python tools/config_defaults.py python/gem5rs/_defaults.py`，使用 `--check` 校验生成物。[检查入口](../tools/check-all.sh)同时核验安装包和生成物。

本记录约束新模型。现有阻塞核和内存路径的可执行参考分别在
tests/e2e/bare_metal.py::check_timing 和 tests/e2e/traffic.py::check_traffic。
参考实现包含 c7fbb74 引入的机器态 CSR、trap 比较和外部 MTIP 注入。

## 时钟与兼容性

CPU 边沿从 tick 0 起，每 P 个 tick 一次，P 必须为正。
响应抵达 t 时，若 t % P 为零则可在该边沿消费，否则在
t + (P - t % P) 消费；加法溢出报错。取指消费后一个周期执行，
数据响应在消费边沿提交。周期 2、取指延迟 3、tick 0 发出的首个取指，
旧模型在 5 执行，新规则在 6 执行。旧裸机总 tick 继续由原测试核对；
新模型须独立按边沿递推，不能覆盖旧期望值。周期 1 的无附加延迟
BlockingCore 路径要求逐事务和提交时间等价。

同 tick 依次处理服务完成、响应交付、retry、CPU/Traffic 推进、请求仲裁。
零延迟响应沿保存的返回路径按拓扑逆序交付，零延迟转发按拓扑正序处理。
同级仲裁使用具名端口优先序，持续竞争使用轮转。build 拒绝环；
同 tick 禁止调度已结束相位，模型的私有循环定时事件必须使用正延迟。
M1 用能自行续约的测试组件验证私有事件，在注册顺序互换后比较事件轨迹。

## 接收、返回与故障

[目标端完成处理](../src/memory/system/targets.rs)先核对请求 ID 和目标归属，再决定是否等待 RAM 空闲。响应类型或宽度错误、完成计数或累计时间溢出均终止仿真。失败时保留在途登记，完成数、服务时间和端到端延迟均不计入本次响应。

容量零的兼容互连仅在下游接受时向上游返回 Accepted，当场预留返回路由。
有缓冲互连接收时占一个槽并保存上游端口、事务 ID 和拥有的数据；
下游拒收时保留请求直到唤醒，终结响应转发后释放槽。拒收与等待登记是
同一调度动作。槽释放才唤醒相邻等待者，按端口去重，retry 后仍需重新仲裁。
撤回等待通过请求代际忽略迟到的唤醒。所有成功接收包括地址故障都按 ID
恰好返回一次。响应带宽或多核出现时重新设计预留责任。
M2 在同一端口并发发往快慢目标，检查后发先回；两级转发各增加 2 tick
返回延迟时，对无竞争单请求断言总耗时恰增 4。

## 地址、缓存与可见性

build 沿每条请求路径求窗口交集。整行的每个字节须属于同一可读写
cacheable RAM 区域；拒绝跨边界的行及可写缓存/旁路别名。MMIO 仅走
旁路。P2 初版采用单需求槽，脏替换先等写回确认再填充。当前模型的
[需求槽和合并顺序](p3_plan.md)与[填充和写回仲裁](p3_gem5_alignment.md#内存与缓存)见 P3。
fill fault 释放槽，writeback fault 记录原脏行与事务并终止。M3 检查一行
内连续 store/load、同 set 的脏替换、跨属性边界、旁路 UART 和故障释放。
当引入 DMA 或自修改代码时重新定义唯一最新副本规则。

## 停止、观察与计数

退出或架构故障在提交边界关闭新需求，记录运行结束 tick，再使用独立
预算排空已接收的请求及必要子事务。硬预算到期直接记录未完成责任。
[外部退出](../src/board/tests/access.rs)后，已接受的加载和存储仍记录响应交付时间，阻塞核不再因这些响应退休指令。
排空期间才交付的 MMIO 退出响应不能改写已经确定的停止原因或退出码。
排空无需回写空闲脏行；成功排空后按数据路径读脏行或 RAM，观察不改变
时间、替换状态或统计。M3 用同一地址分别读取原始 RAM 和一致视图。
排空失败须保留测量结束原因与排空错误。排空预算耗尽时，已退出且没有在途请求也可能仍有未完成的[缓存同步](../src/board/tests/access.rs)，此时不发布最终内存观察。存在未排出的 CPU 存储时保留[缓冲数据观察](p4_plan.md)供诊断。

ROI 在 begin 提交之后取起始快照，在 end 提交之前取结束快照。周期使用
边沿计数，接受和完成分别按各自事件归属区间。busy tick 对占用区间取交集。
零分母 IPC/CPI 返回空值。每周期主停顿原因按较老指令优先，依次为
数据等待、load-use、控制冲刷、取指等待；各模型资源占用单列，可重叠。
M4 检查 D 等待时老 WB 排空，错误代际 IF 响应释放资源且留下 cache 污染；
M5 对跨 begin/end 的同一事务核对接受、完成和占用的三个计数。

## Python 接线草案

沿用 Board.connect(RequestOut, TargetIn) 和独立 IRQ 接线。下表的 handle
字段为 M1–M3 的已实现接口。签名落地时扩展 tests/typing 的正反例；
多余连接、跨 Board、窗口和别名属于 build 时的实例检查。

| 用途 | 类型检查通过 | 类型检查拒绝 |
| --- | --- | --- |
| 取指 | board.connect(cpu.ifetch, icache.input) | board.connect(icache.input, cpu.ifetch) |
| 数据 | board.connect(cpu.daccess, dcache.input) | board.connect(cpu.daccess, dcache.requests) |
| 多跳 | board.connect(bus.outputs[0], next_bus.inputs[0]) | board.connect(bus.outputs[0], next_bus.outputs[0]) |
| 缓存下游 | board.connect(dcache.requests, ram.input) | board.connect(dcache.requests, cpu.daccess) |
| IRQ | board.connect_interrupt(timer.interrupt, cpu.timer_interrupt) | board.connect_interrupt(cpu.ifetch, cpu.timer_interrupt) |

## 旧无缓存路径回归样本

在 c7fbb74 加上 6e9643a 的 timer 除法等价改写后，执行 devenv shell --
bash tools/check-all.sh。Rust nextest 65 项通过、8 项跳过。安装后的 Python 包、
类型接线、裸机对照通过。以下四次运行均成功退出，退出码 0，Spike 提交匹配。
配置取自 tests/e2e/bare_metal.py，CPU 周期 2、Exit 延迟 1、RAM 容量 1。

| ELF | SHA-256 | commits | RAM 延迟 3 时结束 tick | RAM 延迟 7 时结束 tick |
| --- | --- | ---: | ---: | ---: |
| rv64i.elf | 3ae782c78c4794db58fc062e5ba3b0f64e6c0712310440e6c1fbe65452505a60 | 74 | 416 | 772 |
| loop.elf | 736173f6f7028716b6158a702c3982ed5bae953b605021a210b9a2c9062a0ca7 | 123 | 742 | 1402 |

Traffic 的单写在 tick 10 完成；双源同地址竞争分别在 tick 10、20 完成，
一次拒收、一次 retry。不同 bank 的两批工作在单槽 RAM 上最后完成于 tick 41，
在 DualBankRam 上为 31。两种注册顺序的逐事务断言保留在 tests/e2e/traffic.py。

### MicroBench test

tests/baselines/p2 保存两份裸机 ELF、十项 MicroBench ELF 和未裁剪的
MicroBench JSON。使用 devenv shell -- python -m tools.am_benchmark --difftest
生成报告。采集时 HEAD 为 61e3d42，工作区中的未提交文件是报告比较脚本。
报告保留 ELF 哈希、工具版本、完整配置、十项 ROI、console 和 Spike 计数。
对应 1,131,242 次架构提交、2,371,203,000 tick。当前 AM 配置所有服务延迟
均为整 CPU 周期，因而 M1 边沿对齐迁移须保留该时间基线。

复核同一配置的重跑结果：

    devenv shell -- python tools/check_am_baseline.py tests/baselines/p2/microbench-test.json target/am-results/acceptance.json

比较器检查全部十项、ELF、配置、事务统计、ROI、console、终止状态和 Spike
比较记录。冻结 ELF 的报告保留生成时的协议号。[比较器](../tools/check_am_baseline.py)报告两端协议号并逐项核对其余差分字段，包括 Spike 参考提交、比较次数与成功标记。协议扩展见 [Spike 对照](../tools/spike/README.md)。宿主用时仅作溯源。wall 定时器只验进展。

### 机器态与定时器

同目录的 yield-os 和 thread-os ELF/JSON 固定模拟时间运行的前缀。分别用
--workload yield-os --instruction-budget 3000000 与
--workload thread-os --instruction-budget 6000000 --timer-clock simulated
调用 tools.am_benchmark。两者均经 CLI 验证并按指令预算停止，结束时间分别为
7,799,551,000 和 15,572,171,000 tick。JSON 记录完整 console 和中断计数。
这两个样本关闭 difftest；开启差分的等价性由 tests/e2e/am.py 另行检查。

## M2 多跳互连

Python 的 `RunResult.transactions` 和 `cache_transfers` 均返回[事务记录](../python/gem5rs/_types.py)。`arrived_at` 表示该请求的计划发出时刻，缓存子请求单独计时。`attempts` 和 `retries` 按[逐跳规则](p3_gem5_alignment.md#内存与缓存)记录为 Tick 元组。关闭追踪后，预算耗尽时仍可从未完成事务读取到达时刻，两个历史元组为空。见[多跳与缓存验收](../tests/e2e/traffic.py)。

在 Board 中添加具名 Interconnect，以 inputs 接上游请求端口、outputs 接下游输入。每一项地址窗口对应同序号输出。多个实例可串联、分流或汇聚；构建时检查环路及下游对窗口的覆盖。旧的单 Router 配置仍可重放 M0 工作负载。多跳图的路由节点统一使用 Interconnect。

capacity 是该实例可同时持有的事务数。请求获准进入后占一个槽，下游拒收时由发送方持有原请求，直至获得重试机会。目标产生响应后，响应沿本次请求经过的节点逆序返回，各跳计入各自的 response_latency 并释放槽。forward_latency 和 response_latency 均以 Tick 表示，默认值均为零。事务记录中的 completed_at 是目标完成时间，源收到响应的时间还包括返回延迟。

RunResult.interconnects 按实例名提供计数。accepted、forwarded 和 responses 记录本跳接收、转发和返回的事务数；rejected 和 retries 记录背压及重试，peak_occupied 可与 capacity 核对。request_bytes 与 response_bytes 统计请求及响应实际携带的数据字节。

直连与有限容量互连按相同的路由边界统计 [forwarded](../src/board/tests/bandwidth.rs)。未映射或跨越本跳输出窗口的请求在本跳返回故障，计入接收与响应。成功选中输出后，即使下游目标因未对齐等原因返回故障，也计入转发。直连路径上因下游反压而重试的请求只在最终接收时计一次转发。

运行 bash tools/check-all.sh 可复核 Traffic 争用、乱序返回、逐跳延迟、端口类型和裸机 Spike 差分。bash tools/check-am.sh 重放冻结的 ELF，同时以零延迟的双跳内存路径核对模拟时间、架构计数、ROI 和串口输出。互连仲裁和传输各自产生事件，因此事件数按拓扑分别核对。

## M3 独立阻塞式 L1

BlockingCore 的 ifetch 和 daccess 各接一个 L1Cache 的 input。缓存的 requests 端口接 RAM 或通往 RAM 与设备的路由器。I 路设置 read_only=True。Traffic 可单独驱动任一实例。当前装配支持一个数据所有者；I/D 可共享只读代码，guest 应避免自修改代码。

构建时为每个缓存检查 coverage、下游可达性和整行 RAM 属性。默认每行 32 字节、32 个直接映射的 set。lookup_latency 默认为 1 tick；install_latency、response_latency 和 bypass_latency 默认为零。这些参数均为绝对 Tick。单槽从接收需求保持到上游收到响应。写缺失先读整行，再合并写入；替换脏行要先得到整行写回确认。覆盖范围外的访问按原地址和宽度旁路。

RunResult.caches 按实例名统计需求接收、拒收、命中、缺失、旁路、写分配、成功写回、传输字节和占用 tick。重试与下游传输单独计数。详细事务列表保留源端的需求响应。可以在数据缓存的 observe 中登记待观察的字节地址。正常退出或空闲且排空后，RunResult.observations 给出每个地址的 backing（RAM）和 coherent（沿数据路径的最新值）。硬预算截断时不发布最终观察；排空中失败的写回报告原停止原因、缓存实例、需求 ID 和脏行地址。

bash tools/check-all.sh 运行 Traffic、故障注入及三个裸机探针。dcache_reuse 对同一字节连续读三次，dcache_conflict 在相差 1 KiB 的两个地址之间切换，dirty_evict 依次写这两个地址并在退出时核对 RAM 与一致视图。bash tools/check-am.sh 以同一冻结 ELF 对照无缓存与 I/D L1，包含完整十项 MicroBench 和有界 OS 前缀的 Spike 差分。

## M4 五级核

两种核的端口由 [CoreHandle](../python/gem5rs/_types.py) 定义。五级核的取指、数据与定时器接线示例见[类型检查](../tests/typing/valid.py)。

每个 CPU 边沿先提交 WB，再将已就绪的 MEM 结果移入 WB，最后推进 EX 和前端。
EX 同时使用当拍写回的寄存器值及从 MEM 前递的值，包括 store 的数据。
load 的应答决定相关 EX 的最早执行边沿。MEM 等待时允许较老 WB 排空，
IF 至多保留一个返回的指令字。定向测试中，周期为 1，load 在 tick 4 发出，
较老的 addi 在 5 提交；数据在 11 返回，load 与依赖它的 add 分别在 12、13 提交。

IF 从顺序地址取指。EX 发现实际后继不同，就在该边沿切换代际。已经交给内存系统
的取指仍按原 ID 完成重试和返回。错误代际的结果与取指故障均丢弃。
ifetch_squash 探针把向后跳转放在 A 行最后一个字，一组直接映射 I-cache
中的错误路径 B 行在跳转提交后完成填充。事务轨迹检查回到 A 时再次支付
填充延迟；提交轨迹检查 B 从未执行。无缓存版本用竞争请求占住 RAM，
使错误路径取指在跳转提交后才获准进入。两条轨迹均与 Spike 对齐。

m5 在 WB 执行，Exit MMIO 写的应答随对应 store 到达 WB 后产生退出。
架构故障和指令预算在提交边界生效。达到预算的指令退休时结束计量，
同一条指令触发 M5 或 MMIO 退出时优先报告退出。
[阻塞核](../src/board/tests/access.rs)不再发起下一次取指。
[五级核](../src/cpu/pipeline.rs)的年轻 store 不得发出数据请求，
已发出的取指可以在排空阶段完成。

### 冻结 MicroBench test 验收

[现行 AM 时序](../tests/baselines/am.json)由当前模型与 Spike 协议 v7 在冻结输入上重放生成，最近一次随五级核分支解析与写等待优化刷新；沿用 [P2 冻结 ELF 和历史报告](../tests/baselines/p2/)的输入。下表保留 P2 当时的结果。用 `devenv shell -- bash tools/check-am.sh` 复验当前模型，[四组合验收](../tests/e2e/experiments.py)逐段核对原始 ROI 的编号与提交数，同时检查当前结束 tick、总提交数和 Spike 比较次数。

- 用同一 ELF 在 `68adab8` 和 `481fbe8` 上重放，两个无缓存组合不变。[脏行写回与回填独立推进](p3_plan.md)后，Blocking 和 FiveStage 的 L1 组合分别减少 5,755 和 5,724 个周期。两者均有 5,723 次脏写回，各自的十段 ROI 合计提交 711,905 条指令。Blocking 全程少提交 16 条，差异在 ROI 之外，客户程序打印的耗时也随之变化。
- [OS 重放](../tests/e2e/frozen_am.py)沿用原始平台、预算、退出原因、串口内容和 ROI。从 `3e6de47` 到 `1667229`，阻塞核改为[达到指令预算时停止](../src/board/tests/access.rs)，yield-os 和 thread-os 各省去一次取指。`d10bf16` 到 `c96e07f` 的[中断采样调整](../tests/machine_timer.rs)又让 thread-os 省去四次取指。此配置下每次减少 5 个事件和 2,000 tick。thread-os 仍触发 15 次定时器中断，其中 11 次需要丢弃已发出的取指。

### P2 历史测量

四种组合均使用[冻结程序](../tests/baselines/p2/microbench-test.elf)，CPU 周期和 RAM
服务延迟均为 1,000 tick。每次完整运行十项自检，通过 Spike 差分并以
退出码 0 停止。普通比较次数之外，各配置还同步了 43 条 m5 和 734 条串口写。

| CPU | 内存路径 | 结束 tick | 架构提交 | Spike 普通比较 |
| --- | --- | ---: | ---: | ---: |
| BlockingCore | 无缓存 | 2,371,203,000 | 1,131,242 | 1,130,465 |
| BlockingCore | I/D L1 | 2,390,940,000 | 1,131,258 | 1,130,481 |
| FiveStageCore | 无缓存 | 1,536,943,000 | 1,131,239 | 1,130,462 |
| FiveStageCore | I/D L1 | 1,479,626,000 | 1,131,203 | 1,130,426 |

`devenv shell -- bash tools/check-all.sh` 运行五个汇编探针和安装后类型检查。

## M5 实验报告与接口迁移

`bash tools/check-am.sh` 运行 MVP、Spike 和 AM 验收。AM 验收用冻结 ELF 对四种组合执行十项 test，核对每一配置的提交差分，并对 hello 执行五次单变量扫描。矩阵设置 200 万条指令、1,600 万个事件、50 亿 tick 的上限；十项自检、退出码与 Spike 结果均参与验收。普通 CLI 仍可省略预算。

| 原接口 | 当前接口 |
| --- | --- |
| Python `Rv64Core`、`CoreHandle.requests` | `BlockingCore` 或 `FiveStageCore`，将 `ifetch` 和 `daccess` 分别接入两个输入 |
| Python `Router`、`RouterHandle` | `Interconnect`、`InterconnectHandle`；`capacity=None` 表示无缓冲单跳，正容量支持逐跳仲裁及前向延迟 |
| Rust `cpu::Cpu`、`memory::Machine` | `cpu::BlockingCore`、`memory::System` |

旧的无对齐裸机时间基线继续用原 ELF 在 Rust System 上回放。公开双端口 BlockingCore 在 CPU 边沿消费应答，Python 测试逐事务核对对齐时间。I/D 端口与 timer IRQ 的正反类型示例在 tests/typing 下。

`RunResult.layers` 和每个 `region_layers` 元素都是 LayerStatistics。CPU 和缓存按实例名取值，目标按输入端口名取值。完整运行从 tick 0 到 `measurement_end`。程序停止后，已接收的传输可以继续到 `final_tick`。独立的 `RunLimit.drain_events` 默认允许 100 万个排空事件；事件与 tick 硬上限继续生效。`drain_complete` 和 `outstanding` 报告排空结果和未完成责任。最终一致视图在成功退出或空闲并完成排空后发布。

ROI 从 work_begin 提交后持续到 work_end 提交前；同 tick 按事件相位及交付顺序归属，两个标记本身不计入提交。边界只取累计值快照。缓存的接收与响应各按自身发生的事件归属，独占需求槽的 busy tick 取占用区间与 ROI 的交集。互连的往返 tick 在响应时累计；有缓冲互连从本跳获准进入算起，无缓冲路径从下游请求抵达算起。目标服务时间和完成延迟均在完成时累计，分别从目标接收和请求发出时起算。峰值占用属于全程互连统计。

缓存发往下游的请求从实际发送 tick 开始计时。旁路延迟、预取标签查找和脏行写回前的数据读取属于缓存内部耗时。发出后等待目标重试的时间仍计入目标完成延迟和直连互连的往返时间，见[分层计时验收](../src/board/tests/bandwidth.rs)。

五级核每个时钟区间只计一个等待原因。MEM 等待期间，EX 消费未返回 load 的寄存器时计 load-use，其余计 data；随后按分支重定向等待、前端缺指令的顺序计 control、fetch。阻塞核按实际等待 IF/D 应答的时间累计。branches 包含条件分支和直接、间接跳转，阻塞核的 redirects 记录实际后继偏离顺序地址的次数，五级核按[预测纠正](pipeline_statistics.md#控制流与恢复)计数。IPC/CPI 以区间内 CPU 边沿数计算，零分母输出 null。每个 ROI 保留之前的打印、准备和前序子项留下的状态。

### M5 本地验收记录

实现提交 `5bfc315` 在干净工作区通过 `bash tools/check-am.sh`。Rust 常规测试通过 81 项；独立 Spike 协议套件通过 10 项。安装后的 wheel 通过严格类型检查和 13 条预期接线诊断。两条 OS 前缀、定时器抢占及重放检查通过。

P2 当时的四份 MicroBench 报告各包含十段 ROI，结束 tick 和普通 Spike 比较次数与 M4 表格逐项相同。以首项 qsort 为例，BlockingCore 无缓存和 L1 的 ROI 分别为 17,933、17,996 个周期，FiveStageCore 对应为 13,066、10,525 个周期。

hello 扫描使用 FiveStageCore、1,000 tick 周期、1,000 tick RAM、1 tick L1 查找以及每路 32 组。基线为 11,715,000 tick。仅将 CPU 周期、RAM 延迟、查找延迟或组数加倍，四次结果依次为 27,572,000、11,830,000、11,715,000 和 11,690,000 tick。报告索引为 `target/am-results/m5/matrix.json` 和 `target/am-results/m5/sweep.json`。
