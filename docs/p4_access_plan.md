# P4 端口访问与指令同步

需求入口见 [P4](p4_plan.md)，gem5 对照见 [源码研究](research/gem5-store-retirement.md)。

## 模型选择

正常访问故障不因启用 store buffer 改变架构分类与故障前退休序列。静态访问资格查询不产生模拟延迟；资格不足的访问通过正常事务响应决定结果。接口与派生规则见 [端口访问契约](../src/memory/access.rs)，装配入口见 [graph.rs](../src/board/graph.rs)。

Blocking 和 FiveStage 支持 Zifencei。当前非一致性层次采用保守的全缓存同步，按真实拓扑从上游向下游写回并失效；维护扫描、数据读取、传输和响应使用现有资源时序。同步等待当前已登记事务收尾；写回发送至少跨一个 tick，完成确认在后续 CPU 边沿交付。硬预算保留同步责任，写回失败属于系统错误。

该选择会影响后续缓存命中率，不等同于 gem5 一致性缓存的 FENCE.I 代价。同步接口将 CPU 与缓存维护实现分离，后续精细化无需让 CPU 了解拓扑。实现见 [内存指令同步](../src/memory/system/instructions.rs)、[Blocking](../src/cpu.rs) 和 [FiveStage](../src/cpu/pipeline.rs)。

MMIO 取指在设备副作用前拒绝；错误路径故障不触发架构异常。验证见 [板级访问与同步测试](../src/board/tests/access.rs)。

## 性能与扩展

统计定义唯一入口为 [性能观测口径](pipeline_statistics.md)。静态资格查询不代表已模拟 TLB/PMP/PMA 的硬件延迟；当前不增加这些硬件模块。普通 load 的 FIFO 查询与全覆盖前递在 EX 内完成，部分覆盖等待写入完成后重试，不额外叠加查找周期。

未来投机 load 的副作用与排序属性归内存访问契约，指令失效和事务收尾归 LSU。读取转发资格不等于投机发出资格。当前保持顺序 EX，不实现越过未解决分支的 load。

## 验证入口

- [板级测试](../src/board/tests/access.rs)：访问路径、缓存旁路、边界、自修改代码、MMIO 取指、挂起等价性与硬预算。
- [同步失败测试](../src/memory/system/instructions.rs)：真实缓存层次中的写回失败。
- [真实 ELF](../workloads/fence_i.S) 与 [安装后 P4/Spike 验收](../tests/e2e/p4.py)。
- `devenv shell -- just check-p4`、`devenv shell -- just check-spike`。
