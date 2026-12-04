# 本机宿主性能研究：MicroBench

研究范围：固定模型语义下减少宿主执行成本。研究包含测量、源码审查和单变量实现实验，全部在本机进行；发布编译配置的独立实验见 [Roofline 引导的迭代](roofline-guided-optimization.md)。分支为 `research/local-host-performance`；源码身份以各实验的冻结记录为准，分支起点不能代替具体实验版本。

最初保留实现为生成 ID 的快速哈希表与拥有所有权的读响应数据；后续队列改动见[每事件成本账本](event-cost-ledger.md)。[最终评测记录](../observations/microbench_inline_data_2026-12-04.json)绑定该次实验的冻结源码、原生包、全部样本和验证结果：默认小输入六组顺序均有明确收益，窄/宽窗口各四组对照同向改善；大输入保持结果等价，但提升幅度受宿主波动影响。Linux 自动启动和串口交互的完整报告与优化前一致。该结论限定于本机和已测配置，不外推为所有工作负载或追踪模式的保证。

## 证据入口

- [整轮优化同期对照](end-to-end-performance.md)：优化前 release、当前普通 release 与 PGO 的直接比较。

- [Profile 引导的可选构建](pgo-evaluation.md)：PGO 与内部派发内联候选的独立评测。
- [工程适用边界](optimization-assessment.md)：五项保留优化的长期取舍与后续验收条件。
- [内部事件优化后的 Profile](post-owned-profile.md)：当前版本热点与继续优化条件。
- [队列优化后的 Profile](post-queue-profile.md)：按值事件改动前的分窗采样与离线调用图。
- [宿主 Roofline 与执行瓶颈](host-roofline.md)：实测计数、带宽参考与尚缺的 DRAM 流量边界。
- [通用成本模型与验证边界](general-simulator-cost-model.md)：候选的适用条件、额外成本与通用性要求。
- [大输入分窗采样](../observations/microbench_train_profile_2026-12-04.json)：基线 `train` 的五个采样窗口、搬移调用路径与产物身份；采样耗时不参与 A/B。
- [本机测量与采样摘要](../observations/microbench_host_2026-12-04.json)：机器、源码/ELF/native 摘要、全部样本、生效配置、模拟结果及原始文件身份的唯一记录。
- [一手来源与限制](host-performance-primary-sources.md)：Verilator、QEMU、gem5 和代际 arena；外部机制不是本项目的加速证明。
- [执行脚本](../../tools/p5_experiments.py)、[内存配置](../../tools/p3_experiments.py)、[客户机自检](../../tools/am_benchmark.py)。
- 原始采样：[microbench.sample.txt](../../target/host-performance-research/microbench.sample.txt)；原始报告：[microbench-test.json](../../target/host-performance-research/microbench-test.json)。

本次采用冻结 MicroBench `test` ELF，2 次预热、9 次正式测量；每次从新装配的机器启动，整套十个 ROI 按客户机顺序运行。正式样本的宿主中位数约 **0.6731 s**，中位绝对偏差约 **0.00644 s**，范围 **0.6618–0.7853 s**。计时范围是 `machine.run`，包含原生结果序列化和 Python 解码，不含装配、自检及报告文件写入；不是纯 Rust 内核计时。

预热和正式运行全部通过十项自检及确定性投影比较。另一个进程运行相同配置做 12 s / 1 ms 栈采样，采样运行的结果与基线相同；其耗时不参与基线。采样覆盖整个 Python 评测进程，含计时区间外的准备与校验，因此采样比例不能直接乘以基线秒数来计算可节省时间。

该初始基线没有运行 `train` 或 gem5；后续实现实验单独记录。旧 Linux 启动探针及 ThinLTO 试验不是本轮 MicroBench 的优化证据。不能根据 ROI 的模拟 tick 给客户机子项分配宿主耗时，也不能把 ROI 指令数除以全程序宿主时间当成全程序 MIPS。

## 按值事件实验：未采纳

[实验记录](../observations/microbench_event_value_2026-12-04.json)绑定旧/新 wheel 与源码身份、交替顺序、布局和完整测量样本。候选将缓存与指令同步事件改为按值载荷，处理逻辑仍在各自模块；该轮实验已撤回。在队列与编译配置优化后的基线上重新验证的结论见[内部事件按值存储](owned-events.md)。外部 Source/MemoryTarget 接口、模拟事件和时序参数保持相同。

5 组交替 A/B，每次子进程预热 1 次、正式执行 3 次，两版各 15 个正式样本。无并行编译或 profiler 的比较中，宿主中位数为旧版 **0.7952 s**、新版 **0.7253 s**，耗时减少约 **8.8%**，吞吐比约 **1.096×**；所有运行的配置及自检/ROI/分层计数投影一致。不能用前述非同期 0.6731 s 基线计算此改动收益。

基线与候选的事件均为 40 字节、队列条目均为 64 字节；这是本机 Rust/arm64 布局观测，不是跨平台 ABI 保证。采样中的所有分配与搬移并未因此消失，该实验也没有证明它们全部来自缓存事件。布局诊断使用临时 `RUSTC_BOOTSTRAP=1 ... -Zprint-type-sizes`，没有写入项目编译配置。

大输入 `train` 的两个顺序均未支持收益，完整样本与身份见[实验记录](../observations/microbench_event_value_2026-12-04.json)。所有配置和模拟结果一致；两组均未预热，宿主漂移明显，不能将其作为精确的减速估计，但足以否定当前的通用加速结论。反向组同时记录了整个评测子进程的 CPU 时间，其范围不同于 `machine.run`，不能直接混算。

该轮候选已撤回，撤回时所有 Rust 源码摘要与实验前快照一致，保留实验 patch 和测量证据。减速根因尚未确定：队列条目没有变大，符号尺寸观测也不能单独证明指令缓存问题。后续事务表实验独立记录。

## 事务表实验

[实验记录](../observations/microbench_transaction_map_2026-12-04.json)保存标准库哈希表候选的全部对照、身份、顺序回归和配置扩展结果；机制与盈亏条件见[通用成本模型](general-simulator-cost-model.md)。实现位于[事务生命周期](../../src/memory/system.rs)，不按工作负载或配置选择数据结构。

默认小输入的交替比较未显示收益；两种顺序的大输入比较均偏向候选，但幅度差异大。窄窗口配置的同版样本发生明显漂移，配置扩展结果只用于功能等价证据。标准哈希候选没有确认通用加速幅度；后续快速哈希实验单独记录。追踪开启时的排序成本尚未完成性能评估。

导出和启动诊断使用同一确定性排序，覆盖稀疏 source ID、逆序 request ID、追踪开关与停止时前 16 个请求的[回归测试](../../tests/memory_transactions.rs)。正确性验证范围与性能结论分别记录，不能相互替代。

## 生成 ID 的快速哈希实验

[单独替换哈希函数](../observations/microbench_fast_hash_2026-12-04.json)与[事务表及缓存访问表候选](../observations/microbench_generated_id_maps_2026-12-04.json)分别保存三方对照。两轮都轮换全部六种版本顺序，每个子进程预热两次、测量五次；不能跨轮相除计算增量收益。缓存表实验只替换不依赖迭代顺序的待访问记录，不改变 MSHR 或替换策略。

候选的默认、窄窗口和宽窗口对照均显示同向改善；大输入与系统验证状态以实验记录为准。版本身份绑定冻结源码和 native 文件，主程序、输入、模型参数与完整模拟结果在每个配置内比较。

[评测入口](../../tools/p5_experiments.py)同时记录 `machine.run` 的墙钟与进程 CPU 时间。CPU 时间减少了进程被抢占等待的影响，但不能消除宿主频率、缓存和随机种子的影响。哈希表保留峰值容量，稀疏时的存在性扫描与追踪导出仍有成本；本机样本不能证明所有平台、容量与追踪模式都更快。

## 可定位的候选

短读响应的实验见[拥有的数据载荷记录](../observations/microbench_inline_data_2026-12-04.json)。[ReadData](../../src/memory/data.rs)封装可扩展存储，[所有权测试](../../tests/memory_data.rs)验证任意长度、复制独立性和大缓冲区转移。布局观测显示响应枚举增大，因此不能只以分配次数判定收益；记录分别比较原始版、哈希表版和载荷版，并覆盖不同窗口配置。

[短读响应独立消融](../observations/read_data_ablation_2026-12-04.json)固定两类哈希表优化，直接比较 Vec 与内联载荷：小输入六组交替配对、大输入两组正反顺序对照，均记录墙钟和进程 CPU 时间。所有配对的两种计时均偏向内联载荷；大输入组间幅度差异明显，不能承诺固定收益。该实验测量的是包括布局变化与接口适配在内的净效果，不能将总版收益全部归因于短读响应，也不推导 Linux 性能。

| 候选 | 本地证据 | 假设与可证伪条件 |
| --- | --- | --- |
| 活动事务与缓存请求的存储 | 采样中的事务 BTree 插入、缓存 Demand 删除栈调用 `memmove`；[事务生命周期](../../src/memory/system.rs)、[缓存](../../src/memory/cache.rs) | 紧凑稳定槽位可减少对象搬移/树管理；若分配、搬移样本下降但端到端不改善，应降低优先级 |
| 缓存事件载荷 | [CacheEvent 转换](../../src/memory/system/cache_port.rs) 与 [InstructionEvent](../../src/memory/system/instructions.rs) 该轮基线使用 `Box<dyn ModelEvent>`；采样出现分配/释放热点 | 有界载荷存储可能减少逐事件分配；不能把所有分配样本归因于此。内联 enum 若增大队列条目，可能加重复制 |
| 事件队列 | `BinaryHeap::pop`、`schedule_phase` 出现在自采样热点；[队列](../../src/sim.rs) | 相同顺序键下优化条目布局或调度批次；需先测实际队列长度、同 tick 密度和事件变体分布，不能直接认定 calendar queue 更快 |
| 短命容器 | [目标仲裁](../../src/memory/system.rs) 创建临时 ready/blocked/accepted 容器；[Source 接口](../../src/memory.rs) 每次回调返回动作 Vec | 容量复用或成熟小向量可能减少分配；需要测动作长度、重入和峰值，不能无证据地设固定上限 |
| 固定结构查找 | [装配图](../../src/board/graph.rs)、[端口装配](../../src/board/run.rs) 已完成部分静态工作；运行时仍有 owner/port/route 查找 | 将剩余不可变关系预解析可能降低运行时成本；先识别已预计算项，禁止重复维护同一拓扑 |
| 预测器表 | [Predictor](../../src/cpu/pipeline/predictor.rs) 使用 BTree 存储有界索引，查找出现在样本中 | 稠密布局可能改善局部性；配置上界、未初始化默认值、容量为零和重置行为必须保留 |

这些是源码支持的候选，不是各自可回收的时间份额。`memmove` 包含容器移动和合法数据传输；总分配栈也跨越多个模块。应按调用路径归因，不能把栈的 inclusive 与 self 样本相加。

## 设计取舍

### 活动对象生命周期模块

优先研究将事务生命周期封装为一个深模块：外部只持有具名句柄，内部管理申请、完成、取消、迟到事件和回收；调用者不分别维护若干不同步的索引。公开请求 ID、确定性顺序号和内部存储句柄承担不同职责，不能混为一个整数。

代际 arena 只解决一部分身份问题。当前取消请求后仍可能有未来 arrival，已有[ID 重用与迟到事件测试](../../tests/memory_transactions.rs)；必须明确旧事件何时失效、句柄何时可重用、代际回绕如何约束。追踪历史与活动对象也有不同生命周期，不能为槽位复用删除应导出的历史。成熟库选型及限制见一手来源，不自建通用 arena。

### 载荷与排序键分开研究

队列只需要排序键和派发所需信息。可比较内联小载荷、事件载荷池加句柄两种形式，但不同时引入两套事件语义。小载荷省间接访问，池化省堆条目的搬移；胜负取决于真实尺寸和分布。该轮 arm64 基线与按值事件实现的事件/队列条目尺寸分别同为 40/64 字节；载荷分布与池化方案仍需另行测量。

### 配置专门化与编译执行

长线目标是让同一模型描述产生专用执行计划，把固定连线、模型种类和参数提前确定。首先研究装配期可消除的动态查找，再评估生成宿主代码的收益；不维护手写的“通用 CPU”与“快速 CPU”两套行为。

阶段边沿、响应、仲裁、异常与设备副作用是可观察行为，不能把整个 guest basic block 执行完再补周期。时序感知 JIT 的研究对象应是模型状态转移和纯计算，退出与恢复点必须由模型约束确定。译码缓存也必须与取指可见性、翻译上下文及 FENCE.I 一致。

### 事件批处理与并行

事件融合可以减少宿主派发，但必须保留逻辑事件数以及每个可能触发硬预算停止的位置；维护“总计数相同”仍不足以保证停在相同状态。不可越过的边界包括同 tick 的其他事件、新插入的更早事件、响应、MMIO、中断、ROI 和失败。

并行推进需要从实际通信路径证明安全前视；当前单核与缓存交互紧密，线程调度或回滚未必有收益。不能通过增加链路模拟延迟制造并行窗口。独立实验并行属于实验吞吐，不等于单次 MicroBench 提速；并行实验的 wall time 也不能混入单进程对比。

## 验证门槛

| 改动对象 | 必须不变的观测 | 已有验证入口 |
| --- | --- | --- |
| 容器、句柄、缓存事件 | 请求身份、FIFO/轮询顺序、取消、背压、迟到响应、历史输出 | [事务测试](../../tests/memory_transactions.rs)、[缓存数组测试](../../src/board/tests/arrays.rs) |
| 队列、批处理 | tick/phase/插入序、包含端点的 tick 限额、事件限额停止位置 | [Queue 测试](../../src/sim.rs)、[板级预算测试](../../src/board/tests.rs) |
| 专门化、译码缓存、JIT | 提交时刻、错误路径流量、异常、MMIO、FENCE.I、翻译失效 | [流水线探针](../../src/cpu/pipeline/performance_tests.rs)、[访问测试](../../src/board/tests/access.rs)、[翻译](../../src/cpu/pipeline/translation.rs) |
| 所有方案 | 客户机自检、全程序/ROI tick、逐层统计、配置、排空和确定性 | [MicroBench 评测](../../tools/p5_experiments.py)、[统计契约](../pipeline_statistics.md) |

MicroBench 不能覆盖所有并发、中断和代码失效场景；整体报告相同也不能替代针对事件顺序的定向测试。采用相同 ELF、输入、trace、频率、缓存/内存参数、编译与计时范围做交替 A/B，先报告全部样本和离散度，再讨论收益。`test` 用于快速反馈；候选冻结后再以 `train` 作为较大输入的验证，避免只优化小输入。

## 本机复现

在仓库根目录执行，使用隔离安装包。原始报告保存实际配置与脚本内容。

```sh
mkdir -p target/host-performance-research/eval
devenv shell -- bash tools/install-p6-wheel.sh target/host-performance-research/eval
cp tools/{p5_experiments,p3_experiments,am_benchmark,check_p2_baseline,spike_trace}.py target/host-performance-research/eval/
devenv shell -- env GEM5RS_REPO_ROOT="$PWD" python target/host-performance-research/eval/p5_experiments.py --input test --elf tests/baselines/p2/microbench-test.elf --warmups 2 --repeats 9 --output target/host-performance-research/microbench-test.json --label host-baseline
```

macOS 采样独立启动同一命令、增加重复次数覆盖采样窗口，再对该 Python PID 执行 `sample PID 12 1 -file OUTPUT`。计时测量时不附加采样器。若要重现历史未提交状态，需保留对应源码快照；报告中的摘要只能验证身份，不能恢复源码。

## 优先级与停止条件

先对活动事务、事件载荷和短命容器建立分配/峰值在途数证据；它们已有具体热点和现成正确性测试。其次评估固定结构专门化与队列布局。精确批处理、JIT 和确定性并行作为长期研究，先写出等价性条件和反例。

当前没有“十倍”或“超过 gem5”的证据。即使假设某热点占 40%，将它加速十倍，Amdahl 上限也只有 `1 / (0.6 + 0.4 / 10) ≈ 1.56`；这是假设示例，不是本次实测份额。若端到端收益不稳定、内存占用显著增加或语义证明成本超过可验证收益，应停止该候选，而不是堆叠多个不可归因的优化。
