# P4 端口访问与指令同步

需求入口见 [P4](p4_plan.md)，gem5 对照见 [源码研究](research/gem5-store-retirement.md)。

## 模型选择

正常访问故障不因启用 store buffer 改变架构分类与故障前退休序列。静态访问资格查询不产生模拟延迟；资格不足的访问通过正常事务响应决定结果。接口与派生规则见 [端口访问契约](../src/memory/access.rs)，装配入口见 [graph.rs](../src/board/graph.rs)。

FiveStage 的[端口请求窗口](../src/cpu/pipeline.rs)必须能容纳 Sv39 页表遍历请求。即使下游总线容量有限，装配时也要拒绝窗口总数溢出的配置。可表示上限的执行与排空见[板级验收](../src/board/tests/access.rs)。

Blocking 和 FiveStage 支持 Zifencei。当前非一致性层次采用保守的全缓存同步，按真实拓扑从上游向下游写回并失效；维护扫描、数据读取、传输和响应使用现有资源时序。同步等待当前已登记事务收尾；写回发送至少跨一个 tick，完成确认在后续 CPU 边沿交付。硬预算保留同步责任，写回失败属于系统错误。

每级缓存独立记录[脏行扫描位置](../src/memory/cache.rs)。没有新访问或填充时，按组和路顺序遍历一次即可找到全部脏行。若扫描期间缓存访问序号变化，下一次查找从头开始，以免漏掉已扫描位置的新写入。这项优化只减少宿主查找开销，模拟标签端口仍逐行计时。

FENCE.I 同步或外部退出开始后，[下一行预取](../src/memory/system/cache_port.rs)停止生成候选。已预约标签端口的候选仍计入标签访问，但在查找完成时放弃申请 MSHR，不再发出下游读取。已分配 MSHR 的填充继续排空。边界见[阻塞核与五级核同步验收](../src/board/tests/access.rs)和[外部退出验收](../src/board/tests.rs)。

整级标签扫描没有端口限制时等待为零。若各端口首次可发起时刻的最大差值小于发起间隔，最早的端口再次可用前，每个端口恰好发起一次。完整轮次按各端口的初始等待和共同发起间隔累计，末轮剩余访问逐行仲裁。不满足轮次条件或批量计算溢出时，保留逐行仲裁。末次完成时间、下一次可发起时间、访问数、累计等待和溢出时已发生的访问均须与[逐行预约](../src/memory/cache/arrays.rs)一致。

单次阵列访问在完成时间、访问数与等待计数均可表示时才占用端口。扫描中途溢出时，统计保留此前成功预约的访问。[缓存入口](../src/memory/system/cache_port.rs)在查找事件排程成功后受理请求。等待槽位的请求若在重试时遇到标签端口计时溢出，仍留在队首，仿真向调用方报告错误。

外部退出在测量结束时关闭新需求，已经启动的 FENCE.I 继续排空，包括尚未被下游接收的写回。同步完成后不再唤醒已停止的 CPU 或退休该指令。测量结束和最终写回分别见[两级缓存退出验收](../src/board/tests/access.rs)和[同步阶段验收](../src/memory/system/instructions.rs)。

同步写回确认只覆盖已发送的数据。若等待确认时同一行又被修改，缓存保留新数据的脏状态，完成同步前再次写回。对照见[写回期间的存储与失败测试](../src/memory/system/instructions.rs)。

启用 `suspend_idle` 时，FiveStage 在 FENCE.I 等待同步响应期间，以及在 WFI 或满写缓冲阻塞等待写响应期间可以跳过空闲边沿。扫描仍占用标签端口，等待时间和流水线计数按模拟时钟累计；写响应或取指响应在时钟边沿唤醒。扫描途中可以暂停继续，完成前不能保存整机快照。不同扫描长度与逐周期执行的对照见[板级同步验收](../src/board/tests/access.rs)和[流水线写等待验收](../src/cpu/pipeline/performance_tests.rs)。

该选择会影响后续缓存命中率，不等同于 gem5 一致性缓存的 FENCE.I 代价。同步接口将 CPU 与缓存维护实现分离，后续精细化无需让 CPU 了解拓扑。实现见 [内存指令同步](../src/memory/system/instructions.rs)、[Blocking](../src/cpu.rs) 和 [FiveStage](../src/cpu/pipeline.rs)。

MMIO 取指在设备副作用前拒绝；错误路径故障不触发架构异常。验证见 [板级访问与同步测试](../src/board/tests/access.rs)。

## 性能与扩展

统计定义唯一入口为 [性能观测口径](pipeline_statistics.md)。静态访问资格与地址翻译独立，翻译实现见 [Sv39](../src/machine/sv39.rs)。

Store 查询采用 [gem5 源码研究](research/gem5-store-forwarding.md) 的单条完整覆盖规则，实现见 [Stores](../src/cpu/pipeline/stores.rs)。`PipelineConfig.store_lookup_cycles` 指定额外 CPU 查询周期，默认值由 [Rust 配置](../src/cpu/pipeline.rs) 派生；容量不自动决定延迟。当前顺序核只允许一个查询在途，查询结果在发起时捕获，期间 store 排空不改变已捕获的数据。查询完成的边沿即可将已就绪 load 移入 WB 并向 EX 前递，不额外增加一个 MEM 周期；同一边沿的 ID 分支解析可在 `mem_load_bypass` 允许时通过显式 MEM→ID 旁路使用该结果，否则不能提前解析。无重叠时也须等待查询完成才能发出内存请求；空 buffer 不查询。逐周期契约见 [流水线探针](../src/cpu/pipeline/performance_tests.rs)，真实 RAM 与挂起等价性见 [板级测试](../src/board/tests/access.rs)。

LR、SC 与 AMO 复用同一数据端口。更老的 buffered store 尚未排空时，原子访问等待其完成后再发往内存，等待计入 `store_order_wait_cycles`；首版顺序核不并行发出原子访问，所有原子操作按数据端口串行执行。见[流水线探针](../src/cpu/pipeline/performance_tests.rs)。

进入异常或中断处理程序时，清除该来源的 LR/SC 保留；该清除不计入写失效统计。对照 gem5 `fed0e07` 的 [Fault::invoke](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/arch/riscv/faults.cc#L243-L244)。来源保留的清除接口见[原子存储域](../src/memory/atomic.rs)，参考 CPU 的异常动作和系统处理见[阻塞核测试](../src/cpu.rs)与[事务测试](../tests/memory_transactions/atomic.rs)。

未来投机 load 的副作用与排序属性归内存访问契约，指令失效和事务收尾归 LSU。读取转发资格不等于投机发出资格。当前保持顺序 EX，不实现越过未解决分支的 load。

## FENCE.I 等待期间的宿主开销

[测量归档](observations/fence-i-host.json.gz)保存了两个版本的原生库和 ELF 哈希、装配快照及逐批耗时。Apple M4，CPython 3.13.18，devenv 普通 Release，未使用 PGO。对比 `0adb191` 和 `8f0ef7c`，两版均启用 `suspend_idle`。单核 FiveStage 执行[自修改代码](../workloads/fence_i.S)，每次运行只执行一次 FENCE.I。CPU 周期为 2 tick，L2 的单个标签端口每 2 tick 发起一次访问。

| L2 组数 | 最终 tick | 调度事件数变化 | 原版每次耗时 | 优化后每次耗时 | 耗时降幅 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 16 | 348 | 485 → 458 | 278.5 µs | 276.5 µs | 0.7% |
| 256 | 828 | 725 → 458 | 301.2 µs | 286.3 µs | 4.9% |
| 4096 | 8508 | 4565 → 458 | 554.8 µs | 307.1 µs | 44.6% |

版本按 ABBA 顺序在独立进程中串行执行。每进程按表中顺序测量，每种配置预热 2 批、计时 9 批，每批连续调用 80 次 `Machine.run`。表中取每版 18 批的中位数除以 80，包含每次启动机器和 Python 结果解码，关闭轨迹，不含编译、装配和 Spike。计时前开启轨迹核对 Spike 提交序列，两版完整运行结果仅调度事件数不同，均正常退出并排空。

16 组的差异小于进程间波动。4096 组用 128 KiB L2 覆盖 4 KiB RAM，刻意拉长标签扫描时间。该结果仅说明长时间同步等待的调度成本，不能据此推算 Linux 或 AM MicroBench 的加速比。

### 密集脏行写回

[脏行扫描测量](observations/dirty-scan.json)比较 `8f0ef7c` 与 `ce3eae7`，两版均已启用同步等待挂起。测量包含写回确认修复和扫描位置复用的合计效果。单核 ELF 顺序写入 8192 条不同的 32 字节缓存行，执行一次 FENCE.I，再读回最后一次存储。数据缓存为 256 KiB 直接映射，使用 512 KiB FixedRam，无 L2。该压力用例集中放大脏行查找成本。

沿用上面的主机、普通 Release 和 ABBA 顺序。每个进程预热两次，再计时七次，取每版 14 次 `Machine.run` 的中位数。关闭轨迹后宿主耗时从 52.06 ms 降至 23.97 ms，降幅 54.0%。两版均在 tick 295114 完成，处理 287012 个事件、写回 8192 行，运行结果一致。每版首个进程另开轨迹对照 Spike，归档的 `trace_sha256` 为 CPython 3.13.18 序列化完整运行结果的 pickle 字节摘要。

归档包含汇编源码、构建命令、配置、程序与原生库哈希和全部计时样本。在 devenv 内用 `bash workloads/build.sh target/sync-elf` 生成启动对象，将 `program` 写入 `target/dirty.S` 后按顺序执行 `rebuild`，以 `rebuild_sha256` 校验。原始测量使用 `build`，其临时对象名进入符号表，因此 `elf_sha256` 只标识当时的输入。固定对象名重建后，两版均复现原轨迹摘要。计时使用 `RunLimit(3000000, trace=False)`。

## 验证入口

- [板级测试](../src/board/tests/access.rs)：访问路径、缓存旁路、边界、自修改代码、MMIO 取指、挂起等价性与硬预算。
- [同步失败测试](../src/memory/system/instructions.rs)：真实缓存层次中的写回失败。
- [真实 ELF](../workloads/fence_i.S) 与 [安装后 P4/Spike 验收](../tests/e2e/pipeline_timing.py)。
- `devenv shell -- bash tools/check-pipeline-timing.sh`、`devenv shell -- bash tools/check-spike.sh`。

## 标签扫描的宿主开销

[配对测量](observations/tag-scan.json.gz)沿用上面的单核自修改 ELF 和单端口 L2，开启 `suspend_idle`，对比普通 Release 的 `5ea42a1` 和 `897dc25`。按旧、新、新、旧的进程顺序重复两轮。每进程每种配置先开启跟踪核对 Spike 和完整运行结果，再关闭跟踪，计时 11 批，每批 24 次运行。丢弃前两批，对每进程的批次中位数再取进程间中位数。

| L2 组数 | 最终 tick | 逐行预约 µs/次 | 批量预约 µs/次 | 宿主耗时变化 |
| ---: | ---: | ---: | ---: | ---: |
| 16 | 348 | 299.71 | 309.40 | +3.2% |
| 4096 | 8508 | 347.36 | 318.58 | −8.3% |
| 65536 | 131388 | 728.60 | 478.65 | −34.3% |

三档配置各自的运行结果在两个版本间完全一致，每次均执行 458 个事件。16 组的差异小于进程间波动。65536 组表示 2 MiB L2，远大于该程序的 4 KiB RAM，用于放大标签预约成本。这里测得的收益不能外推到 Linux。

## 双端口标签扫描的宿主开销

[配对测量](observations/multiport-tag-scan.json.gz)对比 `9aa15c1` 与 `43ababc`。使用同一单核自修改 ELF，L2 改为两个标签端口，每个端口的发起间隔为 2 tick，开启 `suspend_idle`。运行环境为 Apple M4、CPython 3.13.18 和普通 Release，关闭 PGO。

每版使用一个常驻进程，两个进程串行交替执行。每种配置测量 32 对，每对轮换新旧版本的先后顺序，前 4 对预热。每批连续执行 24 次关闭跟踪的 `Machine.run`。耗时列为各版本批次中位数折算的单次耗时，变化列取每对新旧耗时比的中位数。

| L2 组数 | 最终 tick | 逐行预约 µs/次 | 整轮预约 µs/次 | 配对耗时变化 | 整轮预约更快的样本对 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 16 | 332 | 409.64 | 407.65 | −0.2% | 15/28 |
| 4096 | 4412 | 456.91 | 428.11 | −6.4% | 28/28 |
| 65536 | 65852 | 1312.16 | 762.34 | −42.9% | 28/28 |

计时前开启跟踪，两版完整结果一致，提交序列均通过 [Spike 对照](../tools/spike_trace.py)。归档另存同一批原生库复验的提交序列、Spike 参考记录和完整结果的 pickle 字节摘要。每次执行 458 个事件。16 组无稳定收益，大缓存配置放大了一次 FENCE.I 的扫描成本，不能用来估计 Linux 整体加速比。
