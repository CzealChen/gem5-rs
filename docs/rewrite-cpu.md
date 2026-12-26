# P9 单核 CPU

[重写路线](rust_rewrite.md) · [CPU 入口](../src/cpu.rs) · [乱序核](../src/cpu/ooo.rs)

## 执行和恢复

阻塞核与乱序核共享运行、暂停取指排空和停止状态。恢复前检查目标核的执行边界，拒绝用快照覆盖在途请求。阻塞核仍允许保存已锁存且尚待执行的指令。五级核保留原有生命周期实现。

[阶段通信](../src/cpu/ooo/stages.rs)按到期 tick 投递写回，同拍保持发送顺序。[动态指令](../src/cpu/ooo/rob.rs)区分等待写回、写回后等待通知和可提交，重复写回不能改变提交时间。[LSQ 请求](../src/cpu/ooo/data_request.rs)保留取消后的准入状态，停止时取消已接收的推测读，迟到响应只回收请求。页表遍历沿用原有翻译接口。

[功能单元池](../src/cpu/ooo/fu_pool.rs)的 `divide_units` 缺省或为 `null` 时乘除共享资源。正整数指定独立除法器数量，此时 `multiply_divide_units` 只供乘法使用。忙周期仍合计到 `multiply_divide_unit_cycles`。[预测接口](../src/cpu/ooo/branch.rs)将取指预测与历史标记配对，重定向时先回退再更新，退休时训练。方向算法沿用现有配置。

## 验证范围

```sh
devenv shell -- env CARGO_TARGET_DIR=target/p5-check cargo test --lib -- cpu:: board::tests::access::out_of_order --quiet
```

本次运行 319 项通过。覆盖[乘除并行发射](../src/cpu/ooo/tests/op_classes.rs)、[迟到读](../src/cpu/ooo/tests/memory_order.rs)、[预测回退](../src/cpu/ooo/tests/prediction.rs)及[板级排空与恢复](../src/board/tests/access.rs)。该结果仅验证 Rust 模型内部行为，gem5 配对的首差和聚合计数需另行记录。
