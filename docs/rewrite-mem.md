# P8 原生 DRAM 与 XBar

[控制器](../src/memory/dram/controller.rs)管理请求队列、合并、仲裁和主机响应。[介质](../src/memory/dram/medium.rs)维护设备时序、逐 rank 刷新和低功耗转换，刷新完成后通知控制器重新仲裁对应通道。恢复沿用原快照字段，在写入 RAM 内容前拒绝未排空的刷新状态及与常开配置冲突的休眠状态。字节数据仍由 [RAM 目标](../src/memory/ram.rs)持有。

[XBar 传输层](../src/memory/fabric/layer.rs)按请求出口和响应返回端口分别预留带宽。预留计算溢出不创建空层，响应事件调度失败不消耗时隙。[逐跳容量与 Sender 重试](../src/memory/fabric.rs)仍独立于带宽，容量上限由同一跳的各出口共享。请求预留成功后发生的转发调度错误不在层内回滚。

[控制器测试](../src/memory/dram/controller/tests/power.rs)覆盖不兼容快照的拒绝与内容隔离。传输层单测核对同端口串行、不同端口并行、双向独立和调度失败后的再次预留。

在 `devenv` 中使用 `CARGO_TARGET_DIR=target/p5-check` 和 `cargo test --locked --no-default-features`。`--lib -- memory::dram:: memory::fabric:: response_overflow_preserves memory::ram::` 通过 127 项，[内存事务](../tests/memory_transactions.rs)、[原生配置](../tests/native_dram.rs)和[原生系统](../tests/native_dram_system.rs)分别通过 32、20、12 项。验证范围不含 Ramulator。
