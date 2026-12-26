# P8 缓存控制器

[端口控制器](../src/memory/system/cache_port.rs)负责准入、同一行与旁路请求的排序、资源重试、预取决策、安装时序和传输完成。系统保留路由、全局事务记账与事件投递。替换策略和预取器不依赖事件队列。

[缓存模型](../src/memory/cache.rs)通过[有界队列](../src/memory/cache/queues.rs)保留填充目标和脏行。合法故障会通知合并目标，长度错误的填充响应不会释放 MSHR。脏行在写回确认前保持可观察，写回失败时保留数据并报告原始地址。

## 策略与限制

[策略](../src/memory/cache/policy.rs)按缓存实例配置。`replacement` 默认 `lru`，可选 `fifo`。FIFO 按安装顺序淘汰，命中不改变顺序。恢复时应使用相同配置和已排空的检查点。

`prefetcher` 默认 `disabled`，可选 `next_line` 或 `previous_line`。旧布尔字段 `next_line_prefetch` 与新字段共用同一配置项，不能同时指定。预取只对读或取指缺失产生一个同一 4 KiB 页内的相邻行候选。必须命中缓存覆盖范围和 RAM 路由，每个缓存最多一个在途预取，保留一个需求 MSHR，且不驱逐脏行。策略由 Rust 枚举选择，不提供运行时加载外部策略的接口。

## 验证

以下定向回归通过 44 项。替换用例在命中后保存和恢复，再核对实际淘汰地址。预取用例通过固定延迟 RAM 检查下游传输地址、页面边界和地址下溢。板级用例覆盖共享缓存合并、保留路冲突、写回背压和指令同步。

```sh
devenv shell -- env CARGO_TARGET_DIR=target/p5-check cargo test --locked --lib -- memory::cache:: memory::system::cache_port:: board::tests::cache_ board::tests::shared_cache board::tests::shared_l2 board::tests::writeback_capacity board::tests::a_reserved_way board::tests::rejected_fill prefetch
```
