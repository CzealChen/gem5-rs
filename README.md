# gem5-rs

用 Python 装配 Rust 仿真模型，观察同一份工作负载在不同内存配置下的结果与耗时。

宿主性能的可选构建方式见 [PGO 备选方案](docs/pgo.md)。

```sh
devenv shell -- just check-p2
```

从[双请求源实验](tests/e2e/traffic.py)开始：先预测两个请求的完成时刻，再比较单服务槽与双 bank 内存。[裸机工作负载](workloads/README.md)给出了 RV64I 汇编和 C 实验的输入、预期结果与 Spike 对照方法。

AM MicroBench 完整十项 `test` 支持 BlockingCore、FiveStageCore 及各自的无缓存、独立 I/D L1 配置。单独运行 AM 验收：

```sh
devenv shell -- just check-am
```

使用上游 Makefile 编译 RV64I guest，生成逐项自检、ROI 和端到端 JSON 报告。
构建方式、参数和当前验证边界见 [AM 入口](workloads/am/README.md)；验收包含 AM 的逐指令 Spike 流式差分。

### 比较同一份 ELF

在 devenv shell 中执行 `maturin develop --release`，随后运行：

```sh
python -m tools.am_benchmark --elf tests/baselines/p2/microbench-test.elf --matrix --difftest --output target/am-results/matrix.json
python -m tools.am_benchmark --workload hello --cpu five-stage --cache l1 --sweep --output target/am-results/sweep.json
```

矩阵索引指向四份独立报告。扫描以命令行配置为基线，分别加倍 CPU 周期、RAM 延迟、L1 查找延迟和每个 L1 的组数，共五次运行。可用 `--cpu-period`、`--ram-latency`、`--cache-latency` 和 `--cache-sets` 指定基线。前三项以 tick 计，每行固定 32 字节。各次运行共用同一 ELF，从冷缓存开始，套件内按原顺序保留缓存状态。

AM 命令默认启用独立 I/D L1；`--cache none` 用于显式无缓存对照。经验参数配置见 [P3 计划](docs/p3_plan.md#5-经验配置实验)。

单核内存层次见 [P3 计划](docs/p3_plan.md)。五级核的预测、取指、store buffer 和事件挂起配置见 [P4 装配与复验](docs/p4_plan.md#3-装配与复验)。

报告中 `measurement` 给出运行区间与 IPC/CPI，`roi` 给出各段的起止 tick、提交及按实例分层的统计，`drain` 给出排空结果。时序口径及旧接口迁移见[实验契约](docs/p2_contracts.md#m5-实验报告与接口迁移)。

单核 `yield-os` 已支持机器态异常与协作式上下文切换。在 `devenv shell` 中安装
`maturin develop --release` 后运行：

```sh
python -m tools.am_benchmark --workload yield-os --instruction-budget 3000000 --display
```

该无限循环程序以预算内的 `ABAB…` 交替进展验收；可加 `--difftest` 比较 M 态 CSR、异常/返回和指令执行。
其他 kernel 的接入状态见 [AM kernels 说明](third_party/am-kernels/README.md)。

单核 `thread-os` 也已接入定时器抢占，时钟来源可选：

```sh
python -m tools.am_benchmark --workload thread-os --instruction-budget 6000000 --timer-clock simulated --display
python -m tools.am_benchmark --workload thread-os --instruction-budget 6000000 --timer-clock wall --timer-interval-us 10000 --display
```

`simulated` 跟随仿真时间，`wall` 跟随主机单调墙钟；计数频率用
`--timer-frequency-hz` 配置。墙钟模式的调度位置会随主机负载变化。

AM 命令默认不限制指令数、事件数和仿真时间；需要限额时显式传入
`--instruction-budget`、`--event-budget` 或 `--tick-budget`。OS 示例使用显式
指令预算验收进展，不加预算会持续运行。

五级核可以从 OpenSBI 冷启动 Linux，运行 BusyBox 和 initramfs 自检，并通过 SBI 关机：

```sh
devenv --profile p6 shell -- just check-p6-linux
```

[五级核启动与交互终端](docs/p6_results.md)给出串口操作和实测结果。[P6 分阶段验收入口](docs/p6_plan.md#阶段验收入口)列出 QEMU 参考启动、两种核的 Spike 差分、设备及时序回归。
