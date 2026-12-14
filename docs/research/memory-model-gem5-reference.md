# 内存模型的 gem5 源码参照

## 版本与证据边界

构建版本唯一入口为 [tools/gem5.nix](../../tools/gem5.nix)，固定提交 `fed0e07e930fecf1e73dce94dd44e69a5bf70c46`。本地 checkout 为 `9d368896ce119c17e1289dcbb18f33624724b843`；两提交间下文引用的 gem5 文件内容相同，链接统一固定到构建提交。结论来自源码检查，未运行 gem5，也不代表所有 gem5 版本、Ruby 或任意配置。

已有时序公式及本项目实现映射统一见 [P3 对齐说明](../p3_gem5_alignment.md)。本文补充影响性能解释的源码边界，不维护第二份参数表。

## 核验结果

| 对象 | gem5 timing 路径的事实与证据 |
| --- | --- |
| SimpleMemory 接收与可见性 | 接收端 busy 时拒收并等待 retry；接受后立即调用 `recvAtomic → access`。真实数据读写发生在调用期间，不等到响应事件：[simple_mem.cc:135–190](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/simple_mem.cc#L135-L190)、[recvAtomic:90–96](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/simple_mem.cc#L90-L96)。 |
| SimpleMemory 带宽与响应 | busy 持续 `size × bandwidth` tick，读请求也按访问大小收费。响应目标时间为接收调用时刻加 header/payload delay 和内存 latency；带宽释放与响应分离。响应队列与下游拒收还可能延后实际发送，且没有由 latency 自动推导的固定在途槽数：[simple_mem.cc:160–247](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/simple_mem.cc#L160-L247)。 |
| Classic cache tag/data | 命中串行累加 tag/data，或并行取最大值；缺失只收 tag。块尚未 ready 时另处理等待。不能由这些延迟直接推导阵列端口数量或发起间隔：[base.cc:1247–1286](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/base.cc#L1247-L1286)。 |
| Classic fill 与 miss 返回 | `fillLatency` 取 `data_latency`，填充时更新数据并设置块 `whenReady`。普通可服务 MSHR target 的返回路径使用 `responseLatency`，并按相对首个 target 的块内偏移决定是否追加 payload delay；不能把整个 miss 固定解释成 fill 后再执行一次普通 data hit：[base.cc:100–106](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/base.cc#L100-L106)、[base.cc:1648–1661](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/base.cc#L1648-L1661)、[cache.cc:796–813](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/cache.cc#L796-L813)。 |
| MSHR 与 writeback | MSHR、每项 target、write buffer 是不同资源；target 满可阻塞入口。writeback 使用独立队列，仲裁考虑队列满和地址冲突；`WritebackDirty` 不要求响应，不能解释为每次替换必须等内存写确认后才发读：[base.cc:87–88](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/base.cc#L87-L88)、[base.cc:400–404](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/base.cc#L400-L404)、[base.cc:905–946](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/cache/base.cc#L905-L946)、[packet.cc:92–94](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/packet.cc#L92-L94)。 |
| NoncoherentXBar | 头部累加边沿偏移与路径延迟，payload 对携带数据的包取已有延迟与本跳序列化时间的最大值；请求/响应层占用结束均为 `clockEdge(1) + payloadDelay`。请求层按 memory-side 目标、响应层按 cpu-side 目标划分，非全局单槽：[xbar.cc:111–140](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/xbar.cc#L111-L140)、[noncoherent_xbar.cc:55–92](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/noncoherent_xbar.cc#L55-L92)、[请求:130–139](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/noncoherent_xbar.cc#L130-L139)、[响应:208–227](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/noncoherent_xbar.cc#L208-L227)。 |
| 详细 DRAM | `MemCtrl + DRAMInterface` 有读写队列、调度策略、bank/rank 状态、行命中、ACT/PRE/列命令约束与刷新。固定 latency/bandwidth 无法表达这些访问历史依赖：[mem_ctrl.cc:564–620](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/mem_ctrl.cc#L564-L620)、[dram_interface.cc:61–145](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/dram_interface.cc#L61-L145)、[时序约束:214–219](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/dram_interface.cc#L214-L219)、[刷新参数:641–648](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/dram_interface.cc#L641-L648)。 |
| DMA | `DmaPort` 按 cache line 边界分块，timing 端口发请求、拒收后 retry、聚合响应再完成；连续成功发送之间按设备周期调度。它是会产生争用的请求方，不能由一次直接内存复制等价替代：[dma_device.cc:194–207](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/dma_device.cc#L194-L207)、[分块状态](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/dma_device.hh#L110-L133)、[发送:260–298](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/dma_device.cc#L260-L298)、[完成:84–120](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/dev/dma_device.cc#L84-L120)。 |

## 当前实现的对照入口

| 评估问题 | 本项目唯一实现/验收入口 |
| --- | --- |
| 互连已接收的写入何时对 RAM 读取可见？ | [FixedRam 受理与可见性](../p3_gem5_alignment.md#内存与缓存)区分互连分配槽、目标受理和响应交付。 |
| refill 与 demand data access 是否分别争用阵列？ | [receive_transfer 与 Access 调度](../../src/memory/system/cache_port.rs)、[complete_for](../../src/memory/cache.rs)。与上表 Classic miss 返回路径分别解释。 |
| dirty victim 是否使 refill 等待写回完成？ | [缓存事务状态机](../../src/memory/cache.rs)，与 gem5 无响应 writeback 和独立发送队列分别解释。 |
| 已有 gem5 对照证明了什么？ | [memory_resources 验收](../../tests/e2e/memory_resources.py)比较传输地址/大小和命中、缺失、字节计数；不比较跨模拟器 tick，不构成性能校准。 |

对齐这些结构并不自动证明 Linux IPC、DRAM 吞吐或 DMA 延迟的真实性；相应结论需要针对相同拓扑、负载、资源约束的动态测量。
