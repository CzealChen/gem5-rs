# 宿主性能优化总结

详细内存、事件循环、PGO 复测和流水线选型见[详细内存性能评估](research/dram-host.md)。

范围为 `680ccbb` 后的快速哈希表、短读响应存储，以及后续保留的编译配置、队列和内部事件优化。实验数据与校验分别索引至[本机研究](research/local-host-performance.md)、[编译配置](research/roofline-guided-optimization.md)、[队列账本](research/event-cost-ledger.md)和[内部事件](research/owned-events.md)，不合并不同基线的收益百分比。

## 结果与测量口径

普通 release 组合在已测 MicroBench 上获得明确改善，PGO 作为额外可选构建保留。优化前、普通优化版和 PGO 的耗时、总收益、源码身份及样本规模统一见[同期三方对照](research/end-to-end-performance.md)。所有对照均使用 release 的默认 `opt-level=3`；收益不是由 debug 切换 release 得到。

目标是降低执行相同模拟工作的宿主成本。对照固定 ELF、输入和模型配置，核对完整输出、模拟 tick、事件、分层统计及排空；采样与插桩独立运行，不参与正式计时。实验覆盖小输入、完整大输入及窗口变化；具体覆盖与限制以各实验记录为准。

## 保留方案与代价

| 保留项 | 工程判断 | 后续模型增长时的复核条件 |
| --- | --- | --- |
| 生成 ID 的快速哈希表 | 无序查找与确定性输出分离；保留需要顺序的其他容器 | 追踪保留历史时的排序开销、峰值容量和稀疏扫描 |
| ReadData | 以领域类型封装成熟小向量；拥有数据而非借用易失效的缓存内容 | 大载荷比例、响应搬移成本、转换回 Vec 的分配成本 |
| 单 codegen unit | 可逆的发布构建策略，不构成模型架构 | 工具链、目标宿主和工程规模变化后的运行与编译耗时 |
| 最早事件槽位 | 正确性不依赖浅队列，但收益依赖事件分布；五项中应优先复核的通用性取舍 | 多核、深积压、低时间局部性和较大载荷 |
| 内部事件按值存储 | 子系统封闭事件集合的合理表示；解释仍留在所属模块 | 独立模型是否被迫接入该枚举、事件尺寸是否增长 |

实现入口：[事务状态](../src/memory/system.rs)、[缓存访问状态](../src/memory/cache.rs)、[ReadData](../src/memory/data.rs)、[发布配置](../Cargo.toml)、[事件队列](../src/sim.rs)。接口和算法以源码为准；短读响应的净收益见[独立消融](research/local-host-performance.md#可定位的候选)。

PGO 不进入默认 Cargo 配置。它根据训练执行频率帮助编译器优化，代价是额外的采集、匹配工具链与重新构建流程，并依赖训练分布。已测 wheel 与适用边界见[PGO 评测](research/pgo-evaluation.md)，操作入口见[PGO 备选构建](pgo.md)。

私有事件 trait 原先依赖具体 System，并不是独立插件边界；替换为子系统枚举没有取消原本存在的公开模型扩展能力。类型派发、事件生命周期和每次调度是否分配是三个独立决策，不以某一种存储表示统一所有模型。

## 验证与适用边界

当前源码与已有定向验证未显示事件排序、预算、所有权或确定性输出缺陷。性能结论仍限定于已测工作负载；完整 Linux 报告一致是功能证据。多核、追踪重负载及跨宿主的总体收益尚未建立；最终组合收益以同期端到端比较为准。

验证入口：[读数据所有权](../tests/memory_data.rs)、[真实事务交付](../tests/memory_transactions.rs)、[队列排序](../tests/queue_ordering.rs)、[队列载荷](../tests/queue_payloads.rs)。Linux 自动自检、串口交互与关机的完整报告校验归档于[普通版证据](observations/owned_events_2026-12-04.json)和[PGO 证据](observations/pgo_iteration_2026-12-05.json)，不据此推导 Linux 加速比。

## 未保留的方向

[Roofline 迭代](research/roofline-guided-optimization.md)记录动作缓冲区复用、调度键与载荷分离、预测器快速哈希、LTO 和每端口索引等候选：收益不足、方向不稳定或不足以抵消接口复杂度的方案均未保留。[额外内联提示](research/pgo-evaluation.md)同样没有获得支持。

内部事件按值化曾在早期基线上撤回，随后在队列与编译配置优化后的基线上重新评估并保留；两轮证据分别见[早期实验](research/local-host-performance.md#按值事件实验未采纳)与[保留实验](research/owned-events.md)。这表明组合效果需要重新测量，不能将单项结论或百分比机械叠加。

## 后续优化条件

[优化后 Profile](research/post-owned-profile.md)仍显示 CPU 推进、内存事务处理和部分分配成本，但热点占比不等于可删除工作量。[Roofline](research/host-roofline.md)缺少真实 DRAM 流量证据，尚不能据此宣布达到带宽上限或优化尽头。

扩大代表性工作负载覆盖应先于更复杂的事件池、批处理或专门化执行。新增机制需要独立证明事件可见性、取消、排空和预算边界，不以 MicroBench 输出一致替代这些契约。

部分早期哈希／ReadData 实验的脚本和补丁通过路径及摘要指向 target 快照。跨机器完整复现前应归档相应内容或提供可恢复的提交映射；摘要能够验证身份，不能恢复文件。
