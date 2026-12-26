# 运行与验证

[文档索引](README.md) · [开发规范](../AGENTS.md) · [日常命令](../justfile) · [运行参数](../configs/performance.json)

## 日常运行

在仓库根目录运行。性能测量使用冻结的 MicroBench ELF，参数及输出以[测量入口](../tools/benchmark.py)为准。

| 任务 | 命令 |
| --- | --- |
| 详细内存基准 | `devenv shell -- just benchmark --memory native_dram` · `devenv shell -- just benchmark --memory ramulator` |
| [PGO 构建与验证](pgo.md) | `devenv --profile pgo shell -- just pgo` |
| 基准测量 | `devenv shell -- just benchmark` |
| 快速测量 | `devenv shell -- just benchmark --input test --warmups 0 --repeats 1` |
| L2 下一行预取 | `devenv shell -- just benchmark --input test --l2-next-line-prefetch --output target/benchmark/prefetch.json` |

[OOO 预设映射](ooo_plan.md#outoforderconfig)适用于 `--core out-of-order`，使用八宽流水线及 Tournament 预测器。`--core ooo-minimal` 保留原单宽前端。复现 [P7](observations/p7-ooo.md) 的旧八宽配置时，加上 `--btb-entries 0 --direction-entries 0 --history-bits 0 --return-stack-entries 0 --direction-predictor gshare`。先在 devenv 运行 `bash tools/build-spike-adapter.sh`，再用 `just benchmark --core out-of-order --input test --difftest target/spike/adapter --warmups 0 --repeats 1` 检查差分。计时样本应关闭差分。

[基准构建](../tools/run-benchmark.sh) · [客户程序构建](../workloads/README.md) · [AM 高级实验](../workloads/am/README.md)

基准报告的 `run_limit` 保存运行预算。`result.measurement_end` 是计量结束时间，`result.final_tick` 包括停止后的排空；`result.drain` 和 `result.transport_totals` 采用 [AM 报告](../tools/am_benchmark.py)的格式。预热和正式测量都必须成功退出、完成排空，且完整运行结果与首轮一致。结果比较与报告序列化不计入宿主耗时。

P5 的[端口统计](timing_port_plan.md#p57-端口与逐跳统计)同时出现在 `layers`、`region_layers` 和 `transport_totals`。比较退出后完成的访问时使用 `transport_totals`。观察 ROI 时结合期初和期末余额。

[内存单因素扫描](../tools/memory_experiments.py)和 FiveStage 基准共用 `l2-next-line-prefetch` 变体，仅开启二级缓存的下一行预取。基准采用 `PipelineConfig.performance()`，扫描使用五级核默认配置。应在同一入口内保持输入、流水线和内存后端一致，核对逐项 ROI 退休指令数，再比较周期、L2 填充字节与预取效果。

## 暂停与继续

[Python Machine](../python/gem5rs/_board.py) 的 `run` 每次从初态运行。`start` 创建独立的[运行实例](../src/board/session.rs)，使用模拟时钟。每次 `advance` 的 `events` 是本次事件额度，`until` 是包含端点的绝对 tick，不能早于上次暂停。返回 `Paused` 时事件数累计，保留在途工作和统计。返回 `RunResult` 后实例结束。提前关闭会放弃实例。

```python
from gem5rs import Paused, Tick

with machine.start() as simulation:
    result = simulation.advance(events=100, until=Tick(1000))
    while isinstance(result, Paused):
        result = simulation.advance(events=100_000)
```

[跨进程 checkpoint](checkpoint.md) · [逐事件与排空边界](../src/board/tests/native_dram.rs) · [安装包验收](../tests/e2e/native_dram.py) · [两种 CPU 与三种内存后端的续跑对照](../tests/e2e/dma.py)

## 定向验证

以下命令在 `devenv shell` 内执行。Python 复用已同步的 uv 环境。按改动选择对应行，安装包的隔离目录与导入路径见[检查脚本](../tools/check-all.sh)。

| 范围 | 检查入口 |
| --- | --- |
| 全量本地检查 | `just test`（依次执行 [check-all](../tools/check-all.sh)、[Spike](../tools/check-spike.sh)、[AM](../tools/check-am.sh)、[内存参数](../tools/check-memory-profiles.sh) 和 benchmark workflow；与 CI 的 `check` job 本地等价） |
| Rust 格式与静态检查 | `cargo fmt --all -- --check`、`cargo clippy --locked --all-features --all-targets -- -D warnings` |
| Python 格式与类型 | `ruff check`、`ruff format --check`、`mypy --strict`，显式传入改动范围。安装包用[构建脚本](../tools/install-wheel.sh)和[接线验收](../tests/typing/check.py) |
| 事件与事务 | `cargo test --locked --lib sim::tests`、`cargo test --locked --test async_target_protocol --test memory_transactions`，含[原子操作](../tests/memory_transactions/atomic.rs) |
| 原生 DRAM | `cargo test --locked --no-default-features --lib memory::dram::`、`cargo test --locked --no-default-features --test native_dram --test native_dram_system`、[Python 装配](../tests/e2e/native_dram.py) |
| Ramulator 与 DMA | `cargo test --locked --test ramulator_bridge --test async_target_protocol --test dma`、[裸机竞争](../tests/e2e/dma.py)、交付证据 |
| CPU 与 ISA | [流水线时序](../tools/check-pipeline-timing.sh)、[预测器](../tools/check-pipeline-prediction.sh)、[特权核与翻译](../tools/check-privileged-core.sh)、[Spike 差分](../tools/check-spike.sh) |
| 内存与性能 | [配置与 AM](../tools/check-am.sh)、[内存参数](../tools/check-memory-profiles.sh)、[资源对照](../tools/check-memory-resources.sh) |
| 日常入口验收 | [工作流测试](../tests/e2e/workflows.py)接受 `benchmark` |

## 外部依赖与 CI

- Ramulator 的[构建开关](../Cargo.toml)、[Nix 配方](../vendor/ramulator/default.nix)和[消费者检查](../vendor/ramulator/tests/default.nix)分别控制链接、打包和独立使用。仓库根目录运行 `devenv build outputs.ramulator-consumer-test`。无 FFI 构建用 `devenv shell -- cargo check --locked --no-default-features --lib`。
- [常规 CI](../.github/workflows/check.yml)维护运行矩阵与产物路径。gem5 对照只在本地使用 `gem5` profile 通过[资源对照](../tools/check-memory-resources.sh)运行，探针见[参考工具](../tools/reference)，可比较范围见[独立验收与可选差分](native_dram_plan.md#d4-独立验收与可选参考差分)。
- `target/` 是可清理目录，包含编译产物、生成镜像和运行报告。需要留存的实测结果应先归档到[观测目录](observations/)，保留当时的版本、输入与配置。

## AM 单核对照

`--core out-of-order` 在 macOS 和 Linux 上均运行本地 Rust 乱序核，使用[默认配置](ooo_plan.md#outoforderconfig)。两端都检查配置、架构结果、ROI 退休数和统计守恒。可在默认 devenv 中运行 `python -m tests.e2e.workflows benchmark`。同一模拟模型和确定性输入的 tick 差异需要调查。宿主耗时只在可比的构建与机器环境下评估。

官方 `RiscvO3CPU` 的[固定构建](../tools/gem5.nix)仅支持 Linux。macOS 本地验收无需构建或运行官方 O3。跨模型对照先核对 ELF、输出和 ROI 边界，再按[已知模型差异](observations/p7-ooo.md)解释 IPC 和 tick，不要求数值相等。

在 Linux 的 `devenv --profile gem5 shell` 中，从仓库根目录运行[裸机参考](../tools/reference/am_core.py)。使用[冻结输入](../tests/baselines/p2/microbench-test.json)，每组保留 `log`、`stats.txt`、`config.ini` 和 `system.uart.device`。

```bash
set -eu
for cpu in simple minor; do
  for ns in 10 50; do
    out="target/am-reference/$cpu-$ns"
    mkdir -p "$out"
    gem5 -d "$out" tools/reference/am_core.py "$cpu" "$ns" >"$out/log" 2>&1
  done
done
```

在仓库根目录运行 `bash tools/run-am-o3.sh`。[官方 O3 入口](../tools/run-am-o3.sh)先判断平台，仅在 Linux 上进入 gem5 profile。test 和 train 分别写入 `target/am-reference/o3-50-test` 和 `target/am-reference/o3-50-train`，与 Simple 和 Minor 的四组结果分开。

本地与参考机使用[同一组冻结输入](../tools/reference/frozen_microbench.py)。本地报告记录 ELF 摘要，参考机对照相应清单验证摘要，并用 test 清单中的项目列表确定两种输入共用的 ROI 标记数量。

[对照工具](../tools/am_comparison.py)读取 Simple 和 Minor 的四组输出并运行本地 Rust 模型。可将整个 `target/am-reference` 复制到另一台机器。在相同源码的仓库根目录执行以下命令。

```bash
devenv shell -- bash -ec '
  wheel=$(mktemp -d)
  bash tools/install-wheel.sh "$wheel" --release
  PYTHONPATH="$wheel" python tools/am_comparison.py target/am-reference target/am-comparison.json.gz
'
```

仅对照 FiveStage 和 Minor 的分支预测时，将上面循环的模型列表换成 `minor-0 minor minor-2`，并将脚本调用改为 `python tools/am_comparison.py --frontend target/am-reference target/am-frontend.json.gz`，保留示例中的 `PYTHONPATH`。每档 RAM 延迟下，Minor 与开启 64 项 BTB 的 FiveStage 分别测量 0、1、2 周期的预测反馈延迟。FiveStage 的 `five` 使用默认 0 周期，`five-feedback-1` 和 `five-feedback-2` 只改 `feedback_cycles`，另保留 `no-btb` 对照。FiveStage 直接记录 ROI 区间统计。Minor 保留每个 ROI 两端的累计计数，条件分支采用 `committed_0::DirectCond` 和 `mispredicted_0::DirectCond` 的区间差。

参考脚本的端口与 [gem5 类型声明](../tools/reference/stubs/m5/objects.pyi)在 `tools/reference` 下用 `MYPYPATH=stubs mypy --strict am_core.py workload.py` 核验。[同向连接反例](../tools/reference/am_ports.py.case)单独检查，应有七条赋值错误。
