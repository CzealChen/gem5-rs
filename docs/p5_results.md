# P5 五级流水线 train 测量

[完整参数搜索、最低 tick 与紧凑配置](p5_search_results.md)提供扩大搜索范围后的结果；下表保留固定实现/参数对照。

[完整原始数据](observations/p5_train_2026-12-03.json)包含分层/逐 ROI 计数、生效配置、原生包摘要、脚本和重复运行结果。[冻结 train ELF](../tests/baselines/p5/microbench-train.elf)及其[构建身份](../tests/baselines/p5/microbench-train.json)是本表的输入；test 仅用于短探针和开发参数扫描。

各配置使用 1 GHz FiveStage、1 tick = 1 ps 与同一 P3 内存参数。已验证除 pipeline 参数外的配置相同、ELF 相同、每个 ROI 的提交工作量相同。P4 使用修改前保留的原生包；原生摘要标识执行的二进制，工作区摘要不等于历史原生包的源码归档。

| 配置 | ROI tick | 全程序 tick | 相对 P4 的 ROI 加速比 |
| --- | ---: | ---: | ---: |
| P4：请求/缓冲 4，store 4，BTB 64 | 344,139,650,000 | 419,371,235,000 | 1.0000× |
| P5：同参数，精确 store 依赖 | 340,950,963,000 | 414,757,989,000 | 1.0094× |
| P5：BTB 256、RAS 16，其他同上 | 340,760,116,000 | 414,441,482,000 | 1.0099× |
| P5：BTB 64，仅指令缓冲缩为 1 | 338,119,664,000 | 411,910,556,000 | 1.0178× |
| P5：缓冲 1、BTB 256、RAS 16、方向表 1024、历史 8 位 | 337,491,403,000 | 411,088,650,000 | 1.0197× |

本表最佳组合减少 6,648,247,000 ROI tick，耗时下降 1.93%。P4 一次宿主预热加两次正式运行，其余各一次预热加一次正式运行；每次客户机冷启动，全部重复结果确定。宿主 s 样本在原始记录中，期间存在并行开发与仿真，不据此宣称宿主加速。

## 上限与剩余瓶颈

ROI 提交 316,163,296 条普通指令；同频单发射的理想下限约 316,163,296,000 tick。相对 P4 的理想上限约 1.0885×，2× 无法在相同工作量、时钟和单发射约束下达到。本表最佳实测约 1.06746 周期/指令。Fibonacci 占约 69% 的提交指令，原本已经接近单发射吞吐上限。

本表最佳配置的 ROI 提交槽分区中，data_wait 为 14,765,040 个边沿，store_full 为 1,621,427，frontend 为 42,825，pipeline 为 4,898,805。分区口径与 ROI 标记处理见[统计契约](pipeline_statistics.md)，不能把这些数直接当作独立可消除的性能损失。

ROI 内部分覆盖 store 等待为零；数据就绪但被阻塞主要受老写退休背压约束。没有以增加端口或缩短 RAM/cache 延迟替代 CPU 优化，也未为无证据的部分覆盖路径增加合并状态机。按块取指、多写在途和更激进的投机预测不属于本次已验证实现。

## 复现与检查

公开参数见 [PipelineConfig](../python/gem5rs/_types.py)。实验入口默认 train；省略 `--elf` 会按当前工具链重新构建，固定对照应使用冻结 ELF。

```sh
devenv shell -- maturin develop --release
devenv shell -- python tools/benchmark.py \
  --input train --elf tests/baselines/p5/microbench-train.elf \
  --fetch-depth 4 --fetch-buffer-entries 1 --store-capacity 4 \
  --btb-entries 256 --direction-entries 1024 --history-bits 8 \
  --return-stack-entries 16 --repeats 2 \
  --output target/am-results/p5/train.json
devenv shell -- bash tools/check-pipeline-prediction.sh
```

[检查入口](../tools/check-pipeline-prediction.sh)覆盖 CPU/Board/ISA 定向测试、真实 ELF/Spike、FENCE.I、挂起一致性、配置拒绝、计数分区、安装包 strict mypy、Ruff 及格式检查。P3 FiveStage 原有字段经两次重放确认完全不变，冻结记录仅增加统计字段。满 FIFO 的 WB 覆盖前递和实验参数拒绝见[验收测试](../tests/e2e/pipeline_prediction.py)与[逐周期探针](../src/cpu/pipeline/performance_tests.rs)。
