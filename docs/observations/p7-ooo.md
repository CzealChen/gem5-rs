# P7 单核 RV64 对照

[原始报告](p7-ooo.json.gz) · [参数映射](../ooo_plan.md#outoforderconfig) · [验收记录](../p7_plan.md#验收记录) · [运行入口](../workflows.md)

## 正式配对

本地提交 `e2ab687`，同一个 release wheel，[冻结 train 输入](../../tests/baselines/p5/microbench-train.json)。两组使用相同的 [1 GHz 平台和内存层次](../../configs/performance.json)，每 tick 为 1 ps。两组都关闭动态预测，仅改变映射表中的 OOO 参数。每组预热一次、计时两次，三次完整仿真结果均一致。两组均退出 0、排空成功，无未完成事务。10 个 ROI 逐项退休数相同，合计 316,163,296 条。

| 配置 | ROI ticks | ROI IPC | 计量结束 tick | 排空结束 tick | 宿主秒（两次） | 中位秒 |
| --- | ---: | ---: | ---: | ---: | --- | ---: |
| out-of-order | 367,954,126,000 | 0.859247 | 446,176,349,000 | 446,176,349,000 | 646.535、625.999 | 636.267 |
| gem5-o3 | 365,686,275,000 | 0.864575 | 452,266,012,000 | 452,266,012,000 | 1,512.882、1,492.961 | 1,502.921 |

参考预设的 ROI ticks 减少 0.62%，全程计量结束更晚。第 4 项节省 6,579,834,000 ticks，第 9 项增加 8,747,134,000 ticks。多参数同时变化，不能据此推断单个参数的收益。两组在同一台 i5-10400F 的 WSL 环境并发启动，部分时段与 gem5 并行。宿主耗时包含结果解码，负载和采样数限制了吞吐量比较。

全程分别退休 384,692,972 和 384,692,933 条，差异全部在 ROI 外。[客户程序](../../workloads/am/runner.c)会按模拟时间评分并打印耗时，区间外的执行路径依赖计时值。train 全程未采集逐 PC 轨迹，下面的归因只针对 test。

## 独立核对

- [冻结 test 输入](../../tests/baselines/p2/microbench-test.json)上，Blocking、FiveStage、默认 OOO、参考预设分别与 Spike 比对 1,130,511、1,130,451、1,130,436、1,130,459 条指令，另各同步 43 次 m5 操作和 734 次控制台写。四组均通过。两组 OOO 关闭差分后，除差分字段外完整结果不变。
- 按 ELF 符号定位提交序列中的 `m5_work_begin` 与 `m5_work_end`，取开区间。逐条拼接小端 PC（8 B）和指令字（4 B）的 SHA-256 在 10 段均一致，合计退休 711,905 条。相对默认 OOO，Blocking、FiveStage、参考预设的全程差异分别为 75、15、23 条，逐 PC 计数差异仅在 [__udivdi3 和 __umoddi3](../../workloads/am/softarith.c)。仅改默认 ALU 延迟为 3 拍时，ROI 退休数不变，ticks 从 836,778,000 增至 1,113,350,000。
- [gem5 26.0 固定构建](../../tools/gem5.nix)在 `1145d87` 使用[裸机脚本](../../tools/reference/am_core.py)，两种输入的退出码和每段退休数均与本地一致。按照[统计口径](../../tools/am_comparison.py)，每对标记的累计 `simInsts` 差扣除结束指令。train 的 ROI 为 137,363,056,000 ticks，IPC 2.301662，退出 tick 为 164,099,921,000。test 的 ROI 为 331,917,000 ticks。gem5 使用 TournamentBP、独立的直接映射 L1 和 SimpleMemory，本地包含 L2、带宽与队列限制。两者只核对架构与区间，不计算跨模拟器速度比。gem5 每种输入运行一次，未使用本地排空指标。train 全程退休 384,691,145 条，统计覆盖到 m5 退出，区间外计时与输出不要求逐条相同。

## 复现

在本地测量提交的干净工作树执行。下列命令在 `devenv shell` 中运行。差分和短输入不参与正式采样。

```bash
set -euo pipefail
work=$(mktemp -d)
bash tools/install-wheel.sh "$work" --release --offline
bash tools/build-spike-adapter.sh
export PYTHONPATH="$work"
out=target/p7/reports
for cpu in blocking five-stage out-of-order gem5-o3; do
    python tools/benchmark.py --input test --core "$cpu" --difftest target/spike/adapter --warmups 0 --repeats 1 --output "$out/spike-$cpu.json"
done
python tools/benchmark.py --input test --core out-of-order --warmups 0 --repeats 1 --output "$out/default.json"
python tools/benchmark.py --input test --core out-of-order --alu-latency 3 --warmups 0 --repeats 1 --output "$out/latency.json"
python tools/benchmark.py --input test --core gem5-o3 --warmups 0 --repeats 1 --output "$out/preset.json"
pids=()
for cpu in out-of-order gem5-o3; do
    python tools/benchmark.py --input train --core "$cpu" --warmups 1 --repeats 2 --output "$out/train-$cpu.json" &
    pids+=("$!")
done
for pid in "${pids[@]}"; do wait "$pid"; done
```

gem5 两组按[参考命令](../workflows.md#am-单核对照)分别指定 test 和 train。归档解压后，`local` 保存九份原始 JSON，`traces` 保存 test 的逐 PC 次数和区间摘要，`symbols` 来自 `riscv64-none-elf-nm -n`。用[同一装配](../../tools/benchmark.py)的 `prepare_guest(..., trace=True)` 单独采集轨迹，不计入计时。`gem5` 保存可执行文件哈希、配置、UART、日志、原始统计和区间，日志省去宿主机名与进程号。
