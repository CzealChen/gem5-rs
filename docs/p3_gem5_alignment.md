# P3 与 gem5 的最小时序语义对齐

## 范围与来源

对照 gem5 提交 `9d368896ce119c17e1289dcbb18f33624724b843` 的 timing 路径。以下文件读取时无本地修改；不编译或运行 gem5。本文记录源码事实、实现映射与差异，不代表已经通过跨模拟器动态对照。

| 主题 | 固定版本源码 |
| --- | --- |
| 互连参数 | [XBar.py](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/XBar.py) |
| 时钟对齐、包延迟、仲裁层 | [xbar.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/xbar.cc) |
| 非一致性请求/响应路径 | [noncoherent_xbar.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/noncoherent_xbar.cc) |
| 一致性互连的头部占用 | [coherent_xbar.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/coherent_xbar.cc) |
| 简单内存延迟与带宽 | [simple_mem.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/simple_mem.cc)、[SimpleMemory.py](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/SimpleMemory.py) |
| 缓存资源和访问延迟 | [Cache.py](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/cache/Cache.py)、[base.cc](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/cache/base.cc) |

P3 借鉴非一致性传输路径与 Classic cache 的资源划分，不引入 snoop、Ruby 或详细 DRAM，也不宣称当前事务协议等同于 gem5 的完整缓存一致性协议。

## 互连

`BaseXBar::calcPacketTiming` 分别维护头部与数据延迟。令 P 为互连周期，W 为每端口每周期字节数，B 为包实际携带的数据字节数：

- 头部延迟累加到下一互连边沿的偏移及本跳路径延迟。请求路径为 `(frontend_latency + forward_latency) × P`，响应路径为 `response_latency × P`。
- 对携带数据的包，`payloadDelay = max(已有 payloadDelay, ceil(B / W) × P)`。相邻互连允许流水传输，不把每跳完整序列化时间重复相加；接收方在消费数据时处理并清除相应延迟。
- `NoncoherentXBar` 为每个 memory-side 目标端口建立请求层，为每个 cpu-side 返回目标端口建立响应层。同目标同方向竞争，同一互连内不同目标并非天然共享一个全局发送槽。
- 该版本 `NoncoherentXBar` 的占用结束为 `clockEdge(1) + payloadDelay`；`CoherentXBar` 使用 `clockEdge(headerLatency) + payloadDelay`。不能仅根据 Python 参数声明推断两条路径都使用可配 header_latency。
- 请求无数据时仍占头部发送时间。读取请求的访问长度不等于请求携带的数据量；读响应和写请求携带数据，普通写确认不携带数据。
- 通路释放时间与请求最终响应时间分离。下游拒收走 retry；响应方向也进行仲裁，不能只限制请求方向。响应缓存与排队策略需显式界定，不能照搬隐含无界队列。

[有限容量互连](../src/memory/fabric.rs)对每跳独立仲裁。同一输入按到达顺序服务，跨输入从配置的优先序起点开始，每次授权后轮转。

`capacity_wait_ticks` 在授权时累计请求进入本跳队列至获得事务槽的时间，包含排在同源队首之后的等待。多次拒收不会重复计时。未获授权、撤销的请求以及无独立事务槽的直连路由不计入。不同请求可以同时等待，故累计值可以超过总耗时。下游等待可能落在上游的 `round_trip_ticks` 内，不可跨跳直接相加估算延迟。

[发送层等待计数](../src/memory/fabric.rs)按请求与响应方向分开，累计获得事务槽后等待发送时钟边沿和端口空闲的 tick。容量拒绝发生在预留前，验收见[反压与带宽](../src/board/tests/bandwidth.rs)。对照 gem5 `fed0e07` 的 `BaseXBar::calcPacketTiming` 和 `NoncoherentXBar`。

实现索引：[公共参数](../python/gem5rs/_types.py)、[发送占用与取整](../src/memory/bandwidth.rs)、[仲裁和有限容量](../src/memory/fabric.rs)、[传输调度与数据就绪](../src/memory/system.rs)。

与 gem5 的边界：本模型实际调度每跳头部事件，按到达时刻预留后续发送层；gem5 的同步转发与累计 Packet headerDelay 在异频、拥塞时不保证同一仲裁顺序。本模型保留在途事务容量，且不模拟 gem5 的逐包端口拒收/重试握手。复用其发送层划分、头部占用和 payload 最大值规则，不宣称协议或所有时序动态等价。

[响应返回路径](../src/memory/system.rs)在本跳返回事件成功入队后才消耗路径记录、预约带宽并累计等待时间。事件执行时，[直连和有缓冲互连](../src/memory/fabric.rs)按同一规则更新响应数、往返时间与响应字节数。任一计数溢出时，这三项均保留原值。

## 内存与缓存

`SimpleMemory::recvTimingReq` 用 `packet_size × bandwidth` 决定接收端忙碌时间，其中 C++ 参数 bandwidth 是 tick/byte；读写共用此数据率限制。响应调度时间使用接收到的 header/payload 延迟与内存 latency。带宽占用不要求持续到响应返回。

FixedRam 使用离散 beat 数据率，与 gem5 的连续 tick/byte 速率在不足一个 beat 时存在取整差异。发起间隔和字节带宽的组合规则见[固定延迟调度器](../src/memory/fixed.rs)。

gem5 SimpleMemory 和本项目的 [FixedRam 与 DualBankRam](../src/memory/ram.rs) 都在内存目标接受请求时采样读数据或写入字节，随后延迟响应。拒收不改变数据。[RAM 单测](../src/memory/ram.rs)验证读快照不会被后续写入覆盖。两端的传输与仲裁时序可能不同，因此同一访问到达内存的 tick 也可能不同。

开启追踪时，[事务记录](../src/memory.rs)的 `attempts` 依次保留每跳互连仲裁、缓存入口和目标端的尝试时刻，包括下游成功接收。同一 tick 的不同尝试分别记录。`retries` 只列出因拒收而重试的时刻，包含成功的重试。缓存内部重查不算入口重试。`accepted_at` 仍表示首次受理。

[有缓冲互连的逐段验收](../src/memory/system.rs)区分首次接收、内存受理和写确认。写事务的 `accepted_at` 为互连分配槽的 tick 0。RAM 在 tick 1 和 10 拒收，直到 tick 20 接受后字节才改变，tick 30 交付写确认。

Classic cache 分别声明 `mshrs`、`tgts_per_mshr` 和 `write_buffers`；分别对应当前 MSHR 数、每项目标数与写回槽。它们不直接定义 tag/data 阵列的访问带宽。

`BaseCache::calculateAccessLatency` 区分 tag 与 data 延迟：命中串行访问采用两者之和，并行访问采用两者最大值；缺失使用 tag 查找代价，还需考虑块的可用时间。本项目采用串行 tag→data，`lookup_latency` 表示 tag 阶段。阵列发起约束由 [ArrayPorts](../src/memory/cache/arrays.rs) 表示；命中、fill 与 writeback 通过 [缓存端口](../src/memory/system/cache_port.rs) 调度。首版只模拟整体阵列端口，不模拟 bank、子行 beat 或 tag/data 并行访问；不宣称等同于 gem5 的全部 cache timing。

命中响应不附加 `response_latency`；缺失和下游返回路径附加该延迟，与 gem5 将 hit latency 与 miss return path 分开处理一致。没有更早数据访问时，`Write` 与 SC 命中只计 tag 延迟；存在更早访问时经数据阵列保持顺序。见[缓存延迟用例](../src/memory/cache.rs)与[缓存端口](../src/memory/system/cache_port.rs)。

gem5 的 [BaseCache::getNextQueueEntry](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/base.cc#L905) 在 MSHR 和写缓冲间仲裁。[本模型](../src/memory/system/cache_port.rs)在缺失时预留脏行，先调度回填读，写回占用数据阵列后参与下游竞争。两端不保证相同的发起顺序或完成时刻。

## 验收入口

- [带宽单测](../src/memory/bandwidth.rs)：源码推导的发送占用、时钟对齐与溢出。
- [板级逐事务测试](../src/board/tests/bandwidth.rs)：同目标串行、不同目标并行、双向独立、两跳请求/响应流水传输、有限容量重试、RAM 发起间隔、MSHR 吞吐饱和、故障/排空与配置快照。
- [AM 报告验收](../tests/e2e/reports.py)：两种 CPU 的十项 MicroBench 自检，统一 L2 的命中/缺失、MMIO 旁路、带宽装配与排空；不运行 Spike 或 gem5。

- [阵列时序验收](../src/board/tests/arrays.rs)：tag/data 并发限制、fill/命中竞争、way 保护、合并读写顺序、故障与排空。

## AM 实验入口

拓扑、CLI 参数与运行示例统一见 [AM README](../workloads/am/README.md#experiment)；配置装配与报告来源见 [实验入口](../tools/am_benchmark.py)。

带宽模型未校准真实芯片，不包含 DRAM 行缓冲、刷新、控制器调度。固定 ROI 的系统参数扫描与重复运行验收由 [P3 实验入口](../tools/memory_experiments.py) 执行；参考快照和计数见 [冻结基线](../tests/baselines/p3/reference.json)。这些检查不能替代真实硬件校准。
