# NativeDram 与 Ramulator 的实验选择

[测量归档](../observations/dram_2026-12-12.json.gz) · [原生模型范围](../native_dram_plan.md) · [外部库边界](ramulator-integration.md) · [DMA 实测](../observations/dma_2026-12-12.json.gz)

## 实验范围

Apple M4，源码 `0862af4`，同一 release 扩展，1 ps/tick。归档的 `test` 和 `train` 分别保存两种后端的装配、ELF 与扩展摘要、宿主样本、控制台和分区统计。时间取 [MicroBench](../../tools/benchmark.py) 的完整 `machine.run` 含结果解码，模拟时间取十个计量区间之和。短测预热一次取五次中位数，长测各一次且未预热，不能据此估计稳定加速比。

复测入口见[详细内存基准](../workflows.md)，指定归档对应的 `--input`、`--warmups` 和 `--repeats`。两种配置均为单通道单 rank DDR4-2400。读写队列、切换阈值、响应时机和时序参数有差异，具体值见归档的 `configuration.instances.ram`。

| 输入 | NativeDram 宿主秒 | Ramulator 宿主秒 | NativeDram 模拟 ms | Ramulator 模拟 ms |
|---|---:|---:|---:|---:|
| test | 0.614 | 0.727 | 0.767972 | 0.759127 |
| train | 169.591 | 224.530 | 335.802684 | 334.812950 |

两种输入的各子项均通过，逐项提交指令数一致。train 共提交 316,163,296 条计量指令。Ramulator 相对 NativeDram 的模拟总时间缩短 0.295%，其中 dinic 缩短 8.475%。研究结论应逐项检查敏感性。两个后端在这两种输入上均未记录 RAM 端口重试。

## 直连读

归档的 `sweep` 使用单个 Traffic 直连 16 MiB RAM，每次读取 64 B，从地址零起。键为后端、请求数、地址步长（字节），全部在 tick 0 发出。中间为 `gap` 的键表示八次连续地址读，末项为请求间隔（tick）。先带追踪检查返回数据、事务和排空，再关闭追踪预热一次、测量七次，逐次核对结束 tick 和统计。

| 负载 | NativeDram 事件 / 重试 | Ramulator 事件 / 重试 | 宿主中位数 ms（原生 / 外部） |
|---|---:|---:|---:|
| 8 次读，间隔 10 µs | 67 / 0 | 84,096 / 0 | 0.193 / 5.673 |
| 32 次读，步长 128 KiB | 164 / 0 | 1,809 / 0 | 0.228 / 1.052 |
| 128 次读，步长 128 KiB | 708 / 2,080 | 12,507 / 250,896 | 0.532 / 37.623 |

稀疏访问可观察[外部后端逐周期推进](../../src/memory/ramulator/target.rs)的事件成本。高并发还叠加[等待请求重新仲裁](../../src/memory/system/targets.rs)的成本。128 次跨行读的模拟吞吐分别为 1.38 和 1.40 GB/s。宿主测量覆盖当前集成路径，不能外推为两个独立 DRAM 库的速度比。

## 参考时序

归档的 `reference` 对[四组 gem5 记录](../../tools/reference/fixtures/)按到达 tick、地址、大小和载荷在单个 Traffic 上重放，合并了原始来源。比较每组两个响应的就绪 tick 集合（保留重复值），不对照端口传输或最终排空。NativeDram 四组均与记录一致。Ramulator 四组均有差异，例如 write_capacity 的最后响应从 10 ns 变为 651.406 ns。队列配置与写响应边界不同，不能据此评价硬件误差。未使用真实 DDR4 设备测量。

## 维护边界

常规 CPU、缓存和 DMA 实验优先考虑 NativeDram。维护范围包括[设备约束](../../src/memory/dram/timing.rs)、[控制器](../../src/memory/dram/controller.rs)和[调度](../../src/memory/dram/scheduler.rs)。超出已验证范围的器件或控制器研究可评估 Ramulator，需另行验证所选配置在桥接层可用。外部模型仍需维护[依赖与补丁](../../vendor/ramulator/)、[构建检查](../../build.rs)、[C++ 桥接](../../cpp/ramulator_bridge.cc)和[异步目标](../../src/memory/ramulator/target.rs)。

以 `0862af4` 为准，按物理行统计，原生 `src/memory/dram` 排除独立测试文件后有 2,176 行。外部接入的 `src/memory/ramulator.rs`、`src/memory/ramulator/target.rs` 与 `cpp/ramulator_bridge.{cc,h}` 共 1,164 行，另有 281 行上游补丁。该口径不含共享框架、构建配置或上游库，只描述本地维护范围，无法换算成人时。

建议长期保留 NativeDram 作为单通道 DDR4 主模型，承担本地时序验证成本，避免常规实验依赖外部库版本和跨语言构建。Ramulator 保留为可选对照后端，复用上游器件和调度研究成果。代价是两条路径都需要持续验证事务、排空和 DMA 竞争。暂无证据支持在 Rust 中复刻 Ramulator 的完整器件目录。

## L2 下一行预取

[六组报告](../observations/l2_prefetch_2026-12-13.json.gz)使用 `8ebfe18`、同一 release 扩展、FiveStage 性能配置与冻结 MicroBench test ELF。按[基准入口](../workflows.md#日常运行)设置 `--input test --warmups 0 --repeats 2`，分别选择 `--memory fixed`、`--memory native_dram`、`--memory ramulator`，在各自的第二组命令加 `--l2-next-line-prefetch`。每组运行两次，仿真记录一致。每对配置仅 L2 预取开关不同，六组的十项计量区间逐项退休指令数一致，合计 711,905 条。

| 后端 | 关闭时 ROI 周期 | 开启时 ROI 周期 | 周期减少 | 发起预取 | 首次命中 | 在途合并 | 开启后 L2 填充字节 |
|---|---:|---:|---:|---:|---:|---:|---:|
| FixedRam | 767,230 | 756,665 | 1.377% | 1,389 | 1,369 | 0 | 91,840 |
| NativeDram | 765,001 | 755,943 | 1.184% | 1,387 | 1,364 | 5 | 91,808 |
| Ramulator | 756,435 | 750,774 | 0.748% | 1,386 | 1,368 | 1 | 91,744 |

周期列按十项 ROI 求和，缓存计数覆盖全程序测量窗口，包含区间外的初始化。关闭预取时三组 L2 均填充 91,200 字节。开启后各组都未观察到[未使用即替换或失效](../p3_plan.md#p33-参数与时序)，测量结束时仍驻留或在途的预取不能据此归为命中。

三个后端上节省周期最多的子项都是 15pz，分别减少 3,614、2,627 和 1,775 周期。该输入上 L2 预取增加了少量传输，模拟周期收益随内存后端变化。默认保持关闭，其他工作负载需单独测量。
