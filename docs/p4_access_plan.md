# P4 端口访问与指令同步

需求入口见 [P4](p4_plan.md)，gem5 对照见 [源码研究](research/gem5-store-retirement.md)。

## 模型选择

正常访问故障不因启用 store buffer 改变架构分类与故障前退休序列。静态访问资格查询不产生模拟延迟；资格不足的访问通过正常事务响应决定结果。接口与派生规则见 [端口访问契约](../src/memory/access.rs)，装配入口见 [graph.rs](../src/board/graph.rs)。

Blocking 和 FiveStage 支持 Zifencei。当前非一致性层次采用保守的全缓存同步，按真实拓扑从上游向下游写回并失效；维护扫描、数据读取、传输和响应使用现有资源时序。同步等待当前已登记事务收尾；写回发送至少跨一个 tick，完成确认在后续 CPU 边沿交付。硬预算保留同步责任，写回失败属于系统错误。

该选择会影响后续缓存命中率，不等同于 gem5 一致性缓存的 FENCE.I 代价。同步接口将 CPU 与缓存维护实现分离，后续精细化无需让 CPU 了解拓扑。实现见 [内存指令同步](../src/memory/system/instructions.rs)、[Blocking](../src/cpu.rs) 和 [FiveStage](../src/cpu/pipeline.rs)。

MMIO 取指在设备副作用前拒绝；错误路径故障不触发架构异常。验证见 [板级访问与同步测试](../src/board/tests/access.rs)。

## 性能与扩展

统计定义唯一入口为 [性能观测口径](pipeline_statistics.md)。静态访问资格与地址翻译独立，翻译实现见 [Sv39](../src/machine/sv39.rs)。

Store 查询采用 [gem5 源码研究](research/gem5-store-forwarding.md) 的单条完整覆盖规则，实现见 [Stores](../src/cpu/pipeline/stores.rs)。`PipelineConfig.store_lookup_cycles` 指定额外 CPU 查询周期，默认值由 [Rust 配置](../src/cpu/pipeline.rs) 派生；容量不自动决定延迟。当前顺序核只允许一个查询在途，查询结果在发起时捕获，期间 store 排空不改变已捕获的数据。无重叠时也须等待查询完成才能发出内存请求；空 buffer 不查询。逐周期契约见 [流水线探针](../src/cpu/pipeline/performance_tests.rs)，真实 RAM 与挂起等价性见 [板级测试](../src/board/tests/access.rs)。

未来投机 load 的副作用与排序属性归内存访问契约，指令失效和事务收尾归 LSU。读取转发资格不等于投机发出资格。当前保持顺序 EX，不实现越过未解决分支的 load。

## 验证入口

- [板级测试](../src/board/tests/access.rs)：访问路径、缓存旁路、边界、自修改代码、MMIO 取指、挂起等价性与硬预算。
- [同步失败测试](../src/memory/system/instructions.rs)：真实缓存层次中的写回失败。
- [真实 ELF](../workloads/fence_i.S) 与 [安装后 P4/Spike 验收](../tests/e2e/pipeline_timing.py)。
- `devenv shell -- bash tools/check-pipeline-timing.sh`、`devenv shell -- bash tools/check-spike.sh`。
