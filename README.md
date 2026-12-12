# gem5-rs

用 Rust 重写 gem5 的核心仿真能力，以 Python 装配和运行模型。当前平台以单 hart RISC-V 为主，支持裸机程序、OpenSBI 与 Linux。项目范围和对照边界见[项目目标](docs/PLAN.md#项目目标)。

[文档索引](docs/README.md) · [开发规范](AGENTS.md) · [后续路线](docs/next_plan.md)

## 快速开始

在仓库根目录通过 [devenv](devenv.nix) 运行。两个入口共用[均衡性能配置](configs/performance.json)。

```sh
devenv --profile linux shell -- just linux
devenv shell -- just benchmark
```

`linux` 从 OpenSBI 启动 Linux，执行 BusyBox 自检并关机。串口实时写入 `target/linux/system/linux.serial.log`，完整报告和耗时摘要保存在同目录。

`benchmark` 使用冻结 MicroBench ELF，输出模拟 tick、ROI、宿主耗时和实际配置。参数与默认值见[性能运行器](tools/benchmark.py)，报告默认保存到 `target/benchmark/report.json`。快速验证可运行：

```sh
devenv shell -- just benchmark --input test --warmups 0 --repeats 1
```

完整命令、内存后端选择和输出见[运行与验证](docs/workflows.md)。组装自定义实验可从[类型示例](tests/typing/valid.py)和[工作负载](workloads/README.md)开始。
