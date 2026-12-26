# P9 单核 O3 配对复验

[配对工具](../../tools/p9_pair.py) · [独立用例](../../tests/test_p9_pair.py) · [归档说明](p7-ooo.md) · [原始报告](p7-ooo.json.gz)

## 实测范围

Darwin 本地从 `e1ce5e1` 上的并行开发工作区构建 release 绑定，SHA-256 为 `2bd9782820f598a1a2097248bfdc41680016e929b259fec9012f982ed0cdc0df`。本次仅重跑 Rust。官方 gem5 26 版 O3 数据取自 `1145d87` 的 `gem5.test.raw`，按归档指纹锁定，未在本机运行 Linux 专用构建。两侧均使用[冻结 test ELF](../../tests/baselines/p2/microbench-test.json)，SHA-256 为 `89489ac59c38941e520394efe40cf7354805f42a5046f03badabb6824356514e`。没有测量 train。

集成后以绑定 `442406f0b51aabfb63306af23ed5c7c0907eec7d1f70c8289080968210fcc75d` 重跑下述 test。区间退休数、首差和汇总计数保持一致。独立的 train 回归使用 P5 冻结配置，未用于官方 O3 配对。

[官方裸机装配](../../tools/reference/am_core.py)与 [Rust 装配](../../tools/am_benchmark.py)共有 1 ps tick、1 GHz 时钟、16 MiB RAM、50 ns 内存延迟、分立 16 KiB 直接映射 L1、32 B 行和单 MSHR，无 L2。按官方配置将 Rust 取指缓冲设为 32 B。对齐 8 宽各阶段、192 ROB、64 IQ、32/32 LQ/SQ、256 整数物理寄存器、Tournament 方向预测及 4096 BTB、16 RAS。运行报告保留 Rust 核参数。预测器内部行为、互连仲裁、内存并发与缓存占用规则仍可能不同。

| 10 段 ROI 合计 | 退休 | ticks | L1I 未命中 | L1D 未命中 |
| --- | ---: | ---: | ---: | ---: |
| Rust 实测 | 711,905 | 306,951,000 | 424 | 299 |
| 官方 O3 归档 | 711,905 | 331,917,000 | 421 | 783 |

官方按标记相邻快照作差，`simInsts` 再扣结束指令。Rust 使用 `regions` 和 `region_layers`。两侧均通过十项客户输出检查，逐段退休数一致。首段时长已有差异，Rust 与官方各为 8,971,000 和 8,324,000 ticks。比较 Rust `misses` 和官方 `demandMisses::total`，首次资源计数差异在第 3 段，I 侧均为 36，D 侧分别为 39 和 508。该差异只能定位到区间，不能从累计值推断第一条不同的访存或性能原因。

Rust 从两个 m5 标记之间的退休记录提取小端 PC 和指令字（8 + 4 字节），十段 SHA-256 均与 `traces.gem5-o3` 一致。该字段来自 **历史本地 Rust 预设**。官方归档没有逐条退休和资源轨迹，跨模拟器逐事件首差尚不可判定。

## 复验

在仓库根目录运行，重定向放在 shell 内以分离 devenv 启动信息。

```bash
devenv shell -- env CARGO_TARGET_DIR=target/p5-check UV_CACHE_DIR=target/p5-check/pair-uv bash -eu <<'PAIR'
mkdir -p "$CARGO_TARGET_DIR"
work=$(mktemp -d "$CARGO_TARGET_DIR/pair.XXXXXX")
bash tools/install-wheel.sh "$work" --release --offline
export PYTHONPATH="$work"
python tests/test_p9_pair.py
python tools/p9_pair.py >"$work/report.json"
echo "$work/report.json"
PAIR
```

报告中的 `first_count_difference`、`first_resource_difference`、`first_local_hash_difference` 均为首个不同的区间编号，从 1 开始，`null` 表示所比字段一致。工具保留差异并输出报告，独立用例要求冻结退休数和本地摘要一致。

Linux 可先按[官方入口](../../tools/run-am-o3.sh)采集，再在以上环境中执行 `python tools/p9_pair.py --reference target/am-reference/o3-50-test`。外部模式校验配置（忽略 bootloader 路径，另核 ELF 指纹）、版本、输出、标记和快照。报告记录外部配置和统计指纹，不沿用归档的二进制身份。
