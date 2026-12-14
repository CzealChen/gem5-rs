# 模拟器工程研究

[文档索引](../README.md) · [运行与验证](../workflows.md) · [测量归档](../observations/)

## 参考模型

- [单核时序与 AM MicroBench 对照](single-core.md)
- [gem5 内存模型](memory-model-gem5-reference.md)、[store 提交与物理路由故障](gem5-store-retirement.md)、[store 前递](gem5-store-forwarding.md)
- [Ramulator 集成核验](ramulator-integration.md)、[NativeDram 与 Ramulator 实验选择](dram-comparison.md)、[gem5 PGO](gem5-pgo.md)

## 宿主性能

- [详细内存性能、PGO 与 NativeDram 流水线选型](dram-host.md)

- 测量范围与依据见[本机性能](local-host-performance.md)、[一手来源](host-performance-primary-sources.md)和[通用成本模型](general-simulator-cost-model.md)。
- 事件路径见[成本账本](event-cost-ledger.md)、[队列采样](post-queue-profile.md)、[事件所有权](owned-events.md)和[后续采样](post-owned-profile.md)。
- 瓶颈分析见[Roofline](host-roofline.md)、[数据来源](host-roofline-sources.md)和[优化实验](roofline-guided-optimization.md)。
- 整体收益见[端到端对照](end-to-end-performance.md)和[PGO 评测](pgo-evaluation.md)。
