# P4 端口访问与指令同步

需求入口见 [P4](p4_plan.md)，gem5 对照见 [源码研究](research/gem5-store-retirement.md)。

## 模型选择

正常访问故障不因启用 store buffer 改变架构分类与故障前退休序列。静态访问资格查询不产生模拟延迟；资格不足的访问通过正常事务响应决定结果。接口与派生规则见 [端口访问契约](../src/memory/access.rs)，装配入口见 [graph.rs](../src/board/graph.rs)。

FiveStage 的[端口请求窗口](../src/cpu/pipeline.rs)必须能容纳 Sv39 页表遍历请求。即使下游总线容量有限，装配时也要拒绝窗口总数溢出的配置。可表示上限的执行与排空见[板级验收](../src/board/tests/access.rs)。

Blocking 和 FiveStage 支持 Zifencei。当前非一致性层次采用保守的全缓存同步，按真实拓扑从上游向下游写回并失效；维护扫描、数据读取、传输和响应使用现有资源时序。同步等待当前已登记事务收尾；写回发送至少跨一个 tick，完成确认在后续 CPU 边沿交付。硬预算保留同步责任，写回失败属于系统错误。

每级缓存独立记录[脏行扫描位置](../src/memory/cache.rs)。没有新访问或填充时，按组和路顺序遍历一次即可找到全部脏行。若扫描期间缓存访问序号变化，下一次查找从头开始，以免漏掉已扫描位置的新写入。这项优化只减少宿主查找开销，模拟标签端口仍逐行计时。

同步写回确认只覆盖已发送的数据。若等待确认时同一行又被修改，缓存保留新数据的脏状态，完成同步前再次写回。对照见[写回期间的存储与失败测试](../src/memory/system/instructions.rs)。

启用 `suspend_idle` 时，FiveStage 在 FENCE.I 等待同步响应期间可以跳过空闲边沿。扫描仍占用标签端口，等待时间和流水线计数按模拟时钟累计。扫描途中可以暂停继续，完成前不能保存整机快照。不同扫描长度与逐周期执行的对照见[板级同步验收](../src/board/tests/access.rs)。

该选择会影响后续缓存命中率，不等同于 gem5 一致性缓存的 FENCE.I 代价。同步接口将 CPU 与缓存维护实现分离，后续精细化无需让 CPU 了解拓扑。实现见 [内存指令同步](../src/memory/system/instructions.rs)、[Blocking](../src/cpu.rs) 和 [FiveStage](../src/cpu/pipeline.rs)。

MMIO 取指在设备副作用前拒绝；错误路径故障不触发架构异常。验证见 [板级访问与同步测试](../src/board/tests/access.rs)。

## 性能与扩展

统计定义唯一入口为 [性能观测口径](pipeline_statistics.md)。静态访问资格与地址翻译独立，翻译实现见 [Sv39](../src/machine/sv39.rs)。

Store 查询采用 [gem5 源码研究](research/gem5-store-forwarding.md) 的单条完整覆盖规则，实现见 [Stores](../src/cpu/pipeline/stores.rs)。`PipelineConfig.store_lookup_cycles` 指定额外 CPU 查询周期，默认值由 [Rust 配置](../src/cpu/pipeline.rs) 派生；容量不自动决定延迟。当前顺序核只允许一个查询在途，查询结果在发起时捕获，期间 store 排空不改变已捕获的数据。无重叠时也须等待查询完成才能发出内存请求；空 buffer 不查询。逐周期契约见 [流水线探针](../src/cpu/pipeline/performance_tests.rs)，真实 RAM 与挂起等价性见 [板级测试](../src/board/tests/access.rs)。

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
