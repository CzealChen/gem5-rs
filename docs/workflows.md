# 运行与验证

日常命令由 [justfile](../justfile)定义，只提供 Linux 自检关机和性能 benchmark。构建使用 Cargo 增量缓存；性能测量使用冻结 ELF，不隐式编译客户程序或重新搜索配置。默认参数的唯一定义见[性能配置](../configs/performance.json)，TLB 保持 [Sv39Config](../src/machine/sv39.rs) 的默认值。

| 用途 | 实现与输出 |
| --- | --- |
| Linux 自检关机 | [构建与镜像检查](../tools/run-linux.sh)、[运行与验收](../tools/linux.py)；固定 RAM 输出到 `target/linux/system`，原生 DRAM 输出到 `target/linux/native-dram`，包含串口、配置、完整报告和耗时摘要 |
| 性能 benchmark | [构建入口](../tools/run-benchmark.sh)、[测量入口及参数](../tools/benchmark.py)；记录 ELF、原生包摘要、实际配置、模拟时间与宿主时间 |
| 客户程序构建或高级装配 | [AM 工具](../tools/am_benchmark.py)、[构建说明](../workloads/am/README.md) |

Linux 串口在运行时即可查看：`tail -f target/linux/system/linux.serial.log`。成功要求自检标记、正常退出、事务排空同时成立。失败时进程返回非零状态，不生成成功摘要。完整报告中的 `configuration` 是实际生效配置，不从当前源码推测历史运行配置。

默认固定 RAM 的启动命令为 `devenv shell -- bash tools/run-linux.sh linux`；原生 DRAM 冷启动使用 `devenv shell -- bash tools/run-linux.sh linux --memory native_dram`。输出目录由 [tools/linux.py](../tools/linux.py) 的 `DEFAULT_OUT` 决定。

开发检查按改动范围选择，不属于日常运行的隐含步骤：

- [两个运行入口的真实环境验收](../tests/e2e/workflows.py)：`devenv shell -- python -m tests.e2e.workflows linux` 或 `benchmark`。
- Linux 验收：[快速检查](../tests/e2e/linux_acceptance.py)始终运行 `devenv shell -- python -m tests.e2e.linux_acceptance`；真实 supervisor 集成（固定、原生默认与显式输出共 3 次启动）需显式 `devenv shell -- python -m tests.e2e.linux_acceptance --cli`，缺失二进制、镜像或工具链时直接失败。
- [AM 与默认性能配置](../tools/check-am.sh)、[内存参数](../tools/check-memory-profiles.sh)、[内存资源与 gem5 对照](../tools/check-memory-resources.sh)、[流水线时序](../tools/check-pipeline-timing.sh)、[预测器](../tools/check-pipeline-prediction.sh)。
- [特权核与翻译](../tools/check-privileged-core.sh)、[参考镜像](../tools/check-linux-reference.sh)、[交互终端](../tools/check-linux-terminal.sh)、[Spike 协议](../tools/check-spike.sh)。
- Ramulator 机制检查使用 `devenv shell -- cargo test --locked --test ramulator_bridge --test async_target_protocol`；安装包及真实裸机对照由 [CI 检查入口](../tools/check-all.sh)调用。
- DMA 机制检查使用 `devenv shell -- cargo test --locked --test dma`；[裸机验收](../tests/e2e/dma.py)由 [CI 检查入口](../tools/check-all.sh)运行并归档竞争记录。
- [P7 Linux 冷启动与终端验收](../.github/workflows/check.yml)复用同一入口选择 FixedRam 或 Ramulator，归档镜像身份、后端配置、串口、排空与耗时。
- [验证用 wheel 构建与安装](../tools/install-wheel.sh)由各检查入口共用。
- Ramulator：[Nix 打包与安装验收](../vendor/ramulator/default.nix)由 [devenv](../devenv.nix)引入；[隔离消费者验证](../vendor/ramulator/tests/default.nix)使用 `devenv build outputs.ramulator-consumer-test`；[真实库 FFI 验证](../tests/ramulator_bridge.rs)使用 `devenv shell -- cargo test --locked --test ramulator_bridge`。
- Ramulator：[Cargo feature](../Cargo.toml)、[Nix 打包与安装验收](../vendor/ramulator/default.nix)及 [devenv 集成](../devenv.nix)；[隔离消费者验证](../vendor/ramulator/tests/default.nix)使用 `devenv build outputs.ramulator-consumer-test`；[真实库 FFI 验证](../tests/ramulator_bridge.rs)使用 `devenv shell -- cargo test --locked --test ramulator_bridge`；无 FFI 构建使用 `devenv shell -- cargo check --locked --no-default-features --lib`。
- 内存目标：[异步协议与生命周期验收](../tests/async_target_protocol.rs)、[RAM 事务验收](../tests/memory_transactions.rs)与[原子访问验收](../tests/memory_transactions/atomic.rs)。
- 原生 DRAM 常规测试（不依赖 gem5 fixtures）：[配置与地址映射验收](../tests/native_dram.rs)、[System 原生挂载验收](../tests/native_dram_system.rs)、[Python 原生装配验收](../tests/e2e/native_dram.py)、[命令时序验收](../src/memory/dram/timing/tests.rs)、[控制器验收](../src/memory/dram/controller/tests.rs)、[容量重试](../src/memory/dram/controller/tests/capacity.rs)与[繁忙写跨刷新](../src/memory/dram/controller/tests/refresh.rs)；`devenv shell -- cargo test --locked --no-default-features --lib memory::dram::controller::tests`，以及 `devenv shell -- cargo test --locked --no-default-features --test native_dram --test native_dram_system`。
- 可选 gem5 内存诊断（显式手工）：[参考范围与历史证据](native_dram_plan.md#d4-独立验收与可选参考差分)及 [tools/reference](../tools/reference) 的冷读、刷新、单写与读/写容量探针；容量探针以 `--scenario` 选择 read_capacity、read_capacity_at_ready 或 write_capacity。需要 gem5 profile 时显式使用 `devenv --profile gem5`，不进入常规原生测试。
- [完整 CI 检查](../tools/check-all.sh)及 [CI 编排](../.github/workflows/check.yml)。

CI 的模型探针与 Linux 验收在常规推送和拉取请求上运行，见[编排文件](../.github/workflows/check.yml)。可选 gem5 对照由独立的[手工工作流](../.github/workflows/gem5-diff.yml)运行；常规原生 DRAM 测试不依赖 gem5。Linux runner 的系统依赖见[参考环境](p6_reference.md)；失败时也上传已有的日志与报告。

阶段性实验报告及冻结观测保留历史身份；当前运行入口以本索引和 justfile 为准。
