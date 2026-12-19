# gem5-rs

用 Rust 重写 gem5 的核心仿真能力，以 Python 装配和运行模型。当前平台以单 hart RISC-V 裸机程序为主。项目范围和对照边界见[项目目标](docs/PLAN.md#项目目标)。

[文档索引](docs/README.md) · [开发规范](AGENTS.md) · [后续路线](docs/next_plan.md)

## 快速开始

在仓库根目录通过 [devenv](devenv.nix) 运行。入口使用[均衡性能配置](configs/performance.json)。

```sh
devenv shell -- just benchmark
```

`benchmark` 使用冻结 MicroBench ELF，输出模拟 tick、ROI、宿主耗时和实际配置。参数与默认值见[性能运行器](tools/benchmark.py)，报告默认保存到 `target/benchmark/report.json`。快速验证可运行：

```sh
devenv shell -- just benchmark --input test --warmups 0 --repeats 1
```

完整命令、内存后端选择和输出见[运行与验证](docs/workflows.md)。组装自定义实验可从[类型示例](tests/typing/valid.py)和[工作负载](workloads/README.md)开始。
