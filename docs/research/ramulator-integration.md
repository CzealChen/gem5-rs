# Ramulator 与 gem5 集成核验

核验日期：2026-12-05。仅阅读第一方 README、源码及 GitHub 目录，未构建或运行外部模拟器。Ramulator2 仓库本次固定提交为 `7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da`，当前文档已称 **Ramulator 2.1**；不能继续将当前 API 当成 2.0。

## 是否已经接入 gem5

- 本项目固定 gem5 的版本入口是 [tools/gem5.nix](../../tools/gem5.nix)。其 `src/mem`、`ext`、`configs` 未检出 Ramulator，存在 DRAMsim3；原生模型对照见 [gem5 源码参照](memory-model-gem5-reference.md)。
- 当前 gem5 `develop` 固定为 `875309851b330e62bdddcb7086ea86c012f921d6`；已读取 [src/mem 目录](https://github.com/gem5/gem5/tree/875309851b330e62bdddcb7086ea86c012f921d6/src/mem)，其中无 Ramulator wrapper，有 DRAMsim2/3。本次完整递归 tree 下载截断，未据此宣称检查了当前分支所有文件。
- **Ramulator 项目官方提供外接 gem5 wrapper；这不等于 gem5 主仓库自带支持。** [2.1 集成说明](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/README.md#6-gem5-integration)要求复制 `resources/gem5_wrappers` 到 gem5 `src/mem/ramulator2`、设置库路径并重新构建，配有 stdlib Board 装配示例。README 声明测试 gem5 **v25.1**、SE 与 FS；FS 限定为 post-boot checkpoint。本次未验证本项目固定版本的兼容性。
- Ramulator 1 的[官方说明](https://github.com/CMU-SAFARI/ramulator/blob/214f635845214adf030367939655d172ef0fed5f/README.md#usage)提供针对 **2014-05-31 gem5 revision 10231 / 0e86fac7254c** 的 patch；这是历史外部集成证据，不能证明现代 gem5 可直接使用。该 README 建议转向 Ramulator2。

## 库边界与时序契约

| 问题 | 源码核验与集成含义 |
| --- | --- |
| 集成的是什么 | [External frontend](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/src/ramulator/frontend/impl/external.cpp)把请求交给 memory system；[ControllerBase](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/src/ramulator/controller/controller_base.cpp)实现读写缓冲、写合并、读前递和请求退休，README 展示调度器、刷新器、行策略与 DRAM 配置。它提供控制器与 DRAM 时序，不能在外层再套一套固定 RAM 带宽/队列模型。 |
| 提交与拒收 | [C++ library API](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/README.md#7-using-ramulator-as-a-pure-c-library)使用 `receive_external_requests(type, addr, source_id, callback, size_bytes)`；另有带 `ingress_id` 重载。返回 `false` 时调用者保留请求、推进时钟后重试，不能把拒收计为接受。请求尺寸须显式设置且不超过 `get_tx_bytes()`。`External` 前端继承 `get_num_cores() == 1`，而 [ControllerBase](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/src/ramulator/controller/controller_base.cpp#L90-L94) 按 `source_id` 索引逐核统计数组，因此 `source_id` 必须固定为 `0`（或 `-1`），请求方区分改用 `ingress_id` 与宿主事务 ID。 |
| 时钟 | 主模拟器按 DRAM `tCK` 调用 memory-system `tick()`，External frontend 的 `tick()` 为空。[gem5 wrapper](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/resources/gem5_wrappers/ramulator2_base.cc)每个 DRAM 周期推进一次，并给等待端口发送 retry。不能未经证明跳过空闲周期，因为刷新和设备状态也推进。 |
| callback 不保证异步 | [ControllerBase::send](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/src/ramulator/controller/controller_base.cpp#L134-L192)遇到已缓冲的同地址写时合并请求，**在 send 调用栈中同步执行写 callback**。桥接层必须允许这一行为，尤其不能接受后才创建回调要查询的记录。 |
| 读完成 | [ControllerBase](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/src/ramulator/controller/controller_base.cpp#L229-L252)在最终读命令后增加 read latency，并在后续 tick 调 callback；同地址写缓冲前递读在下一周期完成。不能在接受请求时准确确定全程完成 tick。 |
| 写完成 | 普通写在最终写命令 issue 时 callback；源码明确尚未追加 `nCWL+nBL` 等写延迟。合并写甚至立即 callback。因此 callback 不是统一的物理数据传输完成或架构可见性时刻。 |
| 数据归属 | [Request](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/src/ramulator/base/request.h)携带地址、尺寸、类型、来源、时间与 callback，不携带实际字节 payload。真实 RAM 字节及功能访问由宿主维护；队列保存请求副本，宿主不能保存 callback 的 `Request&` 供回调结束后使用。 |
| gem5 的功能访问时机 | [wrapper recvTimingReq/accessAndRespond](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/resources/gem5_wrappers/ramulator2_base.cc)在成功接受写时立即调用 `AbstractMemory::access` 并安排响应；读在 Ramulator callback 才读取并响应。写 callback 只维护 outstanding/drain。响应还要处理 gem5 response backpressure。 |

## 已识别的维护边界

[wrapper startup](https://github.com/CMU-SAFARI/ramulator2/blob/7bead6cb7c4b03e095c6d4769ae3181a8e0bf6da/resources/gem5_wrappers/ramulator2_base.cc)对 FullSystem 使用硬编码 `fsBootWorkaroundTick = 13121004000177` 推迟首个 tick。这与 README 的 post-boot checkpoint 测试边界一致，不能把它当作任意 FS 冷启动已验证，也不应原样移植到本项目。

同文件 `drain()` 只检查 outstanding 请求和响应队列；未实现 Ramulator bank/row/refresh 等内部时序状态的序列化。**从引导后 checkpoint 启动，不等于能精确保存/恢复详细 DRAM 状态**；排空请求也不等于重置或重建这些状态。

当前版本源码应固定后再接入，且验证拒收重试、同步写回调、同地址并发、部分尺寸请求、跨时钟域及排空；README 的库使用示例不能替代这些边界验收。wrapper 的写计数在 `receive_external_requests` 返回成功后增加，而合并写 callback 可在调用内部减少计数，该组合尤其需要真实运行验证，不能仅凭示例宣称稳定。

## 对本项目的接入方向

[MemoryTarget](../../src/memory.rs)要求 `service_latency` 在接受时返回确定延迟，[accept](../../src/memory/system.rs)立即预排完成事件；接入应将统一内存目标协议改为接受/拒收与稍后完成，不能用一个平均延迟包裹动态 DRAM 控制器。功能字节仍只有一个宿主存储源，并显式定义写接受、可见性和控制器退休之间的关系。

实施范围、接口设计判据和验收要求统一见 [P7 计划](../p7_plan.md)。当前原生 gem5/本项目对照边界见 [已有核验笔记](memory-model-gem5-reference.md)。
