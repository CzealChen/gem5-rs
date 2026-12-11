# gem5-rs

用 Python 装配 Rust 的 RISC-V 仿真模型。日常运行只有两个入口，使用同一套[均衡性能配置](configs/performance.json)。

```sh
devenv --profile linux shell -- just linux
devenv shell -- just benchmark
```

`linux` 从 OpenSBI 启动 Linux，执行 BusyBox 自检并关机。串口实时写入 `target/linux/system/linux.serial.log`，完整报告和耗时摘要保存在同目录。

`benchmark` 使用冻结 MicroBench ELF，输出模拟 tick、ROI、宿主耗时和实际配置。参数与默认值见[性能运行器](tools/benchmark.py)，报告默认保存到 `target/benchmark/report.json`。快速验证可运行：

```sh
devenv shell -- just benchmark --input test --warmups 0 --repeats 1
```

- [运行、输出与开发验证索引](docs/workflows.md)
- [Ramulator、DMA 与双后端冷启动验收](docs/p7_plan.md#交付记录)
- [共享配置与 Linux 内存层次](docs/linux-memory.md)
- [Linux 镜像与参考环境](docs/p6_reference.md)
- [性能与资源均衡的测量依据](docs/p5_balanced_results.md)
- [宿主优化总结](docs/optimization-assessment.md)与[可选 PGO](docs/pgo.md)
- [Python 装配与裸机工作负载](workloads/README.md)、[AM 高级实验](workloads/am/README.md)
