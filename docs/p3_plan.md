# P3 单核内存子系统

本阶段先建立可信、可复现的配置与测量流程，再根据实验决定是否扩展模型。P2 正确性契约和冻结配置保持独立，见 [P2 契约](p2_contracts.md) 与 [冻结样本](../tests/baselines/p2/microbench-test.json)。

本阶段仅考虑单核：一个 CPU 实例、独立 I/D L1、统一 L2、互连、内存和必要 MMIO。I/D 路径及缓存内部流量的竞争属于单核范围。多核缓存一致性、跨核内存序、核间中断和核间互连不进入本阶段设计、实现或验收，也不为这些能力预先添加接口。

## 1. 最终生效配置

AM 性能参考配置与 Linux 默认内存参数共用[参数文件](../configs/performance.json)，装配和时间单位的对应关系见[Linux 内存层次](linux-memory.md)。

- 组件接口声明参数、单位、默认值及约束；Python 为组件赋值并装配，Rust 实现行为。
- Python 的 `Board.build().snapshot()` 导出已校验系统的配置。v1 以实例名索引组件，连接按端点名称和端口排序；地址窗口与请求端口顺序来自运行计划。缓存容量以字节计，组件延迟以 tick 计。见 [Rust 配置导出](../src/board/graph.rs) 与 [Python 接口](../python/gem5rs/_board.py)。
- AM 报告的 `configuration` 保存快照，`run_limit` 保存实际运行预算与 trace 选项，`platform` 保存工作负载平台输入；ELF 哈希与构建来源见 [报告入口](../tools/am_benchmark.py)。
- 明确配置格式版本、稳定实例名及规范化方式，以便比较、复现和标识实验；一次运行以自己的配置快照为准。
- 验收重点：修改组件默认值后报告同步变化；显式与默认配置的解析结果一致；非法单位和范围被拒绝；安装后的公开类型通过 strict mypy。

## 2. 内存与 cache 参数探索

以下仅为探索范围，不代表校准后的真实硬件参数，也不修改 P2 基线。

| 层次 | 初步方向 |
| --- | --- |
| 时间 | 固定 tick 的物理单位；CPU 周期与组件周期、绝对时间明确区分。初期缓存与 CPU 同域，周期参数显式转换为 tick。 |
| RAM 延迟 | 先扫描 4、10、40 个参考 CPU 周期；再选 20、50、100 ns 等物理时间点。改变 CPU 频率时保持 RAM 的物理延迟不变。 |
| RAM 并发 | 固定延迟实验先用容量 1，再独立比较 2、4；使用现有 DualBankRam 检查双 bank 并行。服务延迟、并发能力和带宽不视为同一个参数。 |
| I/D L1 容量 | 分别探索 4、16、32 KiB，行大小先固定，再扫描 32、64 B。组数由容量与行大小派生，避免互相矛盾的配置。 |
| L1 时序 | 查找先比较 1、2、3 个缓存周期；安装、响应和旁路延迟分别记录，不用单个总延迟掩盖路径差异。 |
| cache 机制 | 参数探索使用当前机制；本阶段实现组相联与 MSHR，按第 4、6 节验收，不能只增加未实现语义的配置项。 |
| 互连 | 先固定零附加延迟，再独立扫描前向/返回延迟和缓冲容量。 |

执行顺序：定向程序验证命中、缺失、脏替换、背压与并发；随后运行 Blocking/FiveStage × 无缓存/L1 的同 ELF、同输入矩阵。每轮只改变一个因素，之后再分析 CPU 周期与 RAM 延迟等少量交互因素。

主要指标为 ROI 周期、提交数、IPC/CPI、命中率、写回、下游流量和停顿分类。全程序时间与宿主运行时间分开报告；对读时钟和格式化输出造成的动态指令差异单独核查。先保持冷启动定义一致，预热作为后续显式实验选项。

性能扫描默认关闭 Spike 差分，保留程序自检；需要架构一致性验收时单独显式开启。FixedRam 不能代表完整 DRAM 的行缓冲、刷新和控制器调度行为。

## 3. 与 P4 的分工

P3 完成足以支撑后续高并发单核的核外基础，保持当前 BlockingCore 和 FiveStage 的执行模型稳定，只进行接入通用端口所必需的适配。CPU 发不出足够多的请求时，使用 Traffic 验证并发、合并与带宽，不以提前修改 CPU 作为验收前提。

[P4](p4_plan.md) 负责公共架构状态、流水控制、bypass、分支预测、取指队列、LSU 和 CPU store buffer。P3 的缓存 writeback buffer 负责脏行淘汰，不能替代 CPU store buffer。

P3 须先固定请求生命周期、顺序与副作用、故障分类以及观察/排空契约。特别要明确哪些访问错误能在发出前确定、哪些只能由响应报告，以及写确认保证什么；P4 据此决定 store 是否能够提前提交。契约用真实目标与故障注入验证，不添加只有声明而无行为的接口。

## 4. 初步实施顺序

- [x] P3.1：配置与测量闭环。组件参数定义、单位与校验有明确归属；构建后的配置快照进入报告，CLI 不重复拼装参数。具名性能配置默认开启 L1，回归配置显式固定参数。验收配置复现、默认值展开、非法单位和安装后静态类型。
- [x] P3.2：缓存通过请求输入与输出端口组合，I/D L1 可经互连接入共享 L2。相邻缓存使用相同行大小。构图、定向时序及错误路径的验收见 [构图测试](../src/board/tests.rs)、[故障与排空测试](../src/memory/cache.rs) 和 [CPU 装配示例](../tests/e2e/bare_metal.py)。
- [x] P3.3：最小可信内存层次。在可组合路径上增加组相联缓存、明确的替换策略，以及分别配置服务延迟、发起间隔与有限容量的内存服务模型。先验证串行路径，再在同一实现中完成有界 MSHR、请求合并、非阻塞命中和写回缓冲，不保留两套缓存逻辑；一致性与详细 DRAM 不在范围内。以同 set 冲突、脏替换、串行依赖读和独立流量验证容量、延迟与带宽。
- [x] P3.4：模型验收。定向探针先获得可手算时序，再用固定 ROI 工作负载检验参数变化的方向与边界；选择 gem5 中机制相近的配置对照事务和统计，明确不可比项。Spike 只验证架构语义，gem5 对照也不等于真实硬件校准。性能扫描仍默认关闭差分。

阶段完成标准是可组合、可复现、可解释的单核内存层次。长期范围沿用 [项目计划](PLAN.md)，本阶段不展开 MMU/全系统、checkpoint 或多核方向，也不以 MicroBench 加速比作为模型正确性的验收标准。

新增模型应通过组件配置、端口和生命周期接入。避免继续在中心调度器加入模型专用分支，也不预先搭建没有第二个实现需求的插件框架。稳定对象标识和事务责任必须明确，checkpoint 的格式与序列化机制待实际恢复需求出现时设计。

具体接口与实现方案在开发前细化；本文件先记录方向，不承诺上述探索点为最终默认值。

短轨迹中，`RunResult.cache_transfers` 保存已完成的缓存下游事务，`parent_source` 和 `parent_id` 指向直接父请求。预算停止时，未回收的事务可在 `RunResult.transactions` 中查询。关闭 trace 后只保留尚需处理的事务。观察共享层时沿唯一可写数据路径由上至下查找最新副本。

### P3.3 参数与时序

[下一行预取](../src/memory/system/cache_port.rs)默认关闭。启用 `Cache(next_line_prefetch=True)` 时参考 gem5 `fed0e07` 的 `src/mem/cache/prefetch/tagged.cc`，限制为同一 4 KiB 页内的一个候选，给需求保留一个 MSHR，跳过脏牺牲行。通常需至少三个 MSHR 才能与触发缺失并行。[预取与反压验收](../tests/e2e/traffic.py)覆盖合并、实际传输及发送层等待。[缓存定向测试](../src/board/tests.rs)覆盖边界与排空。

[预取统计](../python/gem5rs/_types.py)参考 [gem5 预取用途计数](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/prefetch/base.cc#L129-L163)。以当前缓存接收的请求为准，每次预取最多归入下列一类。

- `prefetch_hits` 记录填充后首次命中该预取行的请求。
- `prefetch_merges` 记录首次并入在途预取的请求。该请求仍需等待响应，合并时尚不能确定填充是否成功。
- `prefetch_unused` 记录成功填充后未被请求使用就被替换或失效的预取行。驻留到结束的行不算未使用。

[原生 DRAM 预取验收](../src/board/tests/native_dram.rs)覆盖合并列表已满时的重试。填充成功后，等待列表外的请求重新查找并命中。整行超过读缓冲容量时，已合并的请求分别收到 `RequestTooLarge`，列表外的请求重新发起下游读取并独立接收故障。两种情况均须排空。

预取发起与首次使用可能跨 ROI。功能访问和观测不消费预取标记，[恢复](../src/memory/cache.rs)保留该标记。多个层次分别计数，上层缓存发给下层的填充请求也可能命中下层预取行。

缓存容量为 `sets × ways × line_bytes` 字节。每组先用空路，再取未预留路中最近最少使用的一路。命中和安装更新 LRU，观察不更新。整行写缺失也走 write-allocate。实例字段与计数定义见 [Python 接口](../python/gem5rs/_types.py)，替换和填充见 [缓存模型](../src/memory/cache.rs)。

`demand_slots` 限制接收后尚未交付的需求数；`mshrs` 限制在途缺失行数；`targets_per_mshr` 包含该行的首个请求。填充按接收顺序处理各目标的读写。`merged_into` 记录首个请求的来源和 ID。命中率按实际处理时的 hits 和 misses 计算，合并的需求计入 misses；fill_bytes 只计实际安装的数据。资源满和替换路冲突的计数单位是查找或重试次数，occupied_ticks 统计至少一个需求槽被占用的时间。

被阻塞的请求在原阻塞条件解除后才重新申请标签端口。例如 MSHR 已满时，无关命中不会触发重试。同一行的后续请求须等前序请求通过查找。重试仍须重新检查资源，端口排队期间其他请求可能先取得空位。[阵列时序验收](../src/board/tests/arrays.rs)核对标签访问次数、完成时间和读写顺序。

[缓存重试](../src/memory/system/cache_port.rs)逐项移交已受理的阻塞请求。若标签端口预约或查找事件排程失败，已经排程的请求只保留一份事件，失败项和尚未处理的请求按原顺序保留等待原因。仿真报告错误并停止。

[数据端口](../src/memory/system/cache_port.rs)允许多个命中在同一 tick 完成。同一缓存行上的读写按访问顺序生效，即使较早的访问已经排队，较晚的访问可以立即取得空闲端口。

`writeback_slots` 限制待确认的脏行写回数。[回填和写回](../src/board/tests/arrays.rs)独立完成，共享下游容量。新行安装后即可命中，旧地址须等待写回确认，退出须排空两笔事务。普通 fill 故障逐请求返回，写回失败保留脏数据并报告系统错误。

FixedRam 的 `latency` 和 `issue_interval` 均以 tick 计。前者从接收计至完成，后者约束连续两次接收。间隔未到的请求留在发送方等待仲裁。间隔为 0 时仅由 `capacity` 限制并发。手算时序见 [构图与缓存探针](../src/board/tests.rs) 和 [依赖读实验](../tests/memory_transactions.rs)。[AM 冻结装配](../tools/am_benchmark.py) 显式固定单路、单需求槽和零 RAM 发起间隔。

### P3.4 模型验收

在仓库根目录运行 `devenv --profile gem5 shell -- bash tools/check-memory-resources.sh`。参考模拟器版本由 [gem5 派生](../tools/gem5.nix) 固定。逐次 MicroBench 报告、gem5 配置、内存事务轨迹和原始统计位于 `target/am-results/p3-memory/`。

[验收入口](../tests/e2e/memory_resources.py) 将同一串读写送入两种冷启动、两路 LRU 缓存。按读写方向分别核对下游地址顺序、事务大小和字节总数，并比较需求命中、缺失和脏写回。两端均有一次脏替换。两端在此探针中均先发起填充读，[仲裁策略](p3_gem5_alignment.md)仍有差异。gem5 的 clean eviction 通知不传输脏数据。参考端的交叉开关按宽度传输，gem5-rs 的当前互连在请求往返期间占槽，延迟按跳固定。32 B 与 64 B 行的探针用于区分流量和占槽时间。两端的统一比较限于事务和计数，绝对 tick 的手算断言针对 gem5-rs。[gem5 装配](../tools/gem5-memory.py)

固定 ROI 使用串行 BlockingCore。逐 ROI 核对缺失和写回的服务时间，分别计算写回与后续需求的排队时间，并用多槽 RAM 验证竞争消失时的周期数。报告保留每项 ROI 的提交数，覆盖读时钟与输出的全程序统计单列。并发缺失、同一行合并与依赖读的验收分别见[缓存探针](../src/board/tests.rs)和[内存事务测试](../tests/memory_transactions.rs)。

## 5. 经验配置实验

运行 `devenv shell -- bash tools/check-memory-profiles.sh` 可通过[验收脚本](../tools/check-memory-profiles.sh)重放参考配置，并与[冻结基线](../tests/baselines/p3/reference.json)逐项核对。

BlockingCore 保持取指等待、一个执行周期、数据等待的串行语义。实验采用 1 ps/tick、50 ns 固定 RAM 延迟、容量 1，以及独立的 16 KiB I/D L1（直接映射、32 B 行、1 ns 查找）；其余缓存和互连参数使用现有默认值。该配置只代表简单顺序核的数量级假设，未校准真实芯片，也不建模 DRAM 带宽、行缓冲或多级缓存。

先以 1 GHz 运行四组合，隔离流水线与缓存的影响；再补充 Blocking 200 MHz 的有缓存/无缓存实验。200 MHz 是频率敏感性实验，不能从流水级数推导出来，也不能把它与 1 GHz FiveStage 的时间比单独解释为流水线收益。

使用同一冻结 MicroBench test ELF、冷启动、十项程序自检，不启用 Spike。在安装当前 release wheel 的 Python 环境中运行：

```sh
direnv exec . python tools/am_benchmark.py --profile reference --elf tests/baselines/p2/microbench-test.elf --matrix --cpu-period 1000 --ram-latency 50000 --cache-latency 1000 --cache-sets 512 --output target/am-results/p3-reference/matrix.json
direnv exec . python tools/am_benchmark.py --profile reference --elf tests/baselines/p2/microbench-test.elf --cpu blocking --cache none --cpu-period 5000 --ram-latency 50000 --cache-latency 1000 --cache-sets 512 --output target/am-results/p3-reference/blocking-200mhz-none.json
direnv exec . python tools/am_benchmark.py --profile reference --elf tests/baselines/p2/microbench-test.elf --cpu blocking --cache l1 --cpu-period 5000 --ram-latency 50000 --cache-latency 1000 --cache-sets 512 --output target/am-results/p3-reference/blocking-200mhz-l1.json
```

逐次报告保存配置、ELF 哈希、测量与排空结束时间、ROI、统计和自检结果。性能以测量时间为准，排空另列；模拟周期和宿主执行时间不混用。

本轮数据见 [经验配置测量](p3_reference_results.md)。

## 6. 核外完成标准

本节为待实施设计，接口在对应阶段通过定向用例细化。实施顺序沿用第 4 节；验收用例随各阶段交付，不推迟到阶段末一次性补齐。

### 核外阶段终点

| 范围 | 必须完成 | 验收依据 |
| --- | --- | --- |
| 拓扑 | I/D L1 经互连连接统一 L2，再连接内存；缓存是普通请求接收方和发送方 | 更换缓存层数不修改 CPU 或事件内核；同一 L2 接受 I/D 两路竞争 |
| 缓存 | 容量、行大小、相联度、确定性替换；明确 write-back/write-allocate、旁路和整行覆盖规则 | 命中、冲突、脏替换、上下游行大小约束、写回失败；需求、fill、writeback 分开计数 |
| 多级语义 | 明确采用非包含且非排他的初版层次，不引入隐含的包含性承诺 | L2 淘汰不丢失 L1 脏数据；一致观察按层次查找最新副本；明确不支持运行期自修改代码与 DMA 一致性 |
| 有限资源 | 缓存需求槽、写回责任、互连缓冲和内存队列有明确容量与所有权 | 持续超额流量下拒收、重试、公平性和恢复可解释，无隐藏无限队列；独立流量产生真实竞争 |
| 互连与内存 | 前向/返回延迟、传输占用与仲裁明确；内存服务延迟、发起间隔、容量分别配置 | 依赖链测延迟，独立请求测吞吐，32/64 B 等不同事务大小测链路占用；不把 FixedRam 称为详细 DRAM |
| 时钟 | 统一物理时间、明确所属时钟域和边沿对齐；验证不同 CPU 周期 | 同一配置不存在重复对齐或重复收费；改变 CPU 周期不隐式改变内存物理延迟 |
| MMIO 与观察 | RAM 属性、cacheable 区域、设备旁路和无副作用观察语义统一 | MMIO 读写都旁路；观察不推进时间、不替换缓存、不改变统计 |
| 生命周期 | 正常停止、故障和硬预算各自有清晰事务责任；测量与排空分离 | 多级请求仍可定位；排空失败同时保存原始停止原因和结构化错误；重复运行结果一致 |

MSHR 是本阶段完成条件，不以当前顺序核能否用满为前提。L1/L2 使用同一缓存实现，分别配置 MSHR 数、每项合并请求上限和写回缓冲容量；支持同一行合并、不同缺失行并发、miss 期间无关行命中。明确合并读写顺序、在途行/替换路预留、写回地址冲突和填充失败的逐请求责任，不能仅用缺失地址表代替完整事务状态。MSHR 数为 1 不自动等于全阻塞缓存，需要分别定义命中通路和资源约束。

验收在其余资源和时序固定时，全命中与串行访问不引入额外延迟；下游允许重叠时独立 miss 缩短完成时间；同一行合并减少 fill。覆盖槽满、合并列表满、写回缓冲满、乱序响应、故障和排空。用 Traffic 产生当前 CPU 尚不能产生的并发，并验证单核 I/D 竞争统一 L2 的路径。复杂负载不要求性能随 MSHR 数单调增加，但争用、替换与投机流量导致的变化必须可解释。预取和一致性协议不作为本阶段完成条件。

### 测量与开发纪律

将需求请求、投机取指、fill、writeback、retry 的事务关系贯通到多级报告；统一各层接受/完成/占用和 ROI 口径，避免把流量放大误判为重复计数。保留短程序事务轨迹供定位，完整 MicroBench 默认不保存无限历史。

配置及缓存策略更换都必须有固定输入的重复运行验收。先使用可手算的探针，随后运行相同 ROI 的 MicroBench；不以某次加速比更好作为模型正确的证据。构建、静态检查和测试统一通过 devenv 环境执行。
