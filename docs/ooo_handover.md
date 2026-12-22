# OOO 核心交接

交接基线：`main` 分支提交 `1572412 Model out-of-order widths, resources, and speculation`，已推送到 `origin/main`。当前工作区在该基线上完成独立 LSQ（LQ/SQ）生命周期与容量配置、阶段 time buffer/skid buffer 与可配置阶段延迟、IEW 的 IQ/LSQ 分离调度与翻译 walk 状态拆分，以及按字节取指缓冲、FTQ、按指令 fetch queue 与取指级预测历史投机，尚未 Git Commit；代码状态和设计约束以[OOO 计划](ooo_plan.md)、源码与测试为准。

## 当前能力

### 流水线与宽度

- 支持 `fetch_width`、`decode_width`、`rename_width`、`dispatch_width`、`issue_width`、`wb_width`、`commit_width`。
- 取指按对齐的多指令块请求，字节块大小受 `fetch_buffer_bytes`、`fetch_width` 与对齐约束，按预测路径拆分；字节经 `FetchBuffer` 暂存、以取指块进入 FTQ，再逐指令进入 `fetch_queue`；`decode_queue` 保存已译码指令，`rename_width` 与 `dispatch_width` 共同限制派发。
- 结果进入延迟写回队列；writeback 宽度限制每周期写回数量。
- 阶段队列实现位于 [src/cpu/ooo/stages.rs](../src/cpu/ooo/stages.rs)：`StageQueue` 组合延迟槽（time buffer）与有序 `SkidBuffer`，队列满时对上游形成背压；`fetch_queue`、`decode_queue`、`dispatch_queue` 分别连接 fetch→decode→dispatch(rename)→IEW→commit 边界，其中 `dispatch_queue` 容量为 `(rename_to_iew_delay + 1) * rename_width`，阶段方法仍在同一 Wake 内顺序调用。
- 支持 `fetch_to_decode_delay`、`decode_to_rename_delay`、`rename_to_iew_delay`、`iew_to_commit_delay`、`iew_to_fetch_delay`、`commit_to_fetch_delay`（对应 gem5 `*To*Delay`），默认均为 0 以保持基线行为；`iew_to_commit_delay` 通过 ROB 的 `commit_visible_at` 延迟提交可见时间，`iew_to_fetch_delay`/`commit_to_fetch_delay` 通过 `fetch_hold_until` 延迟重定向后的新取指。尚未公开 `trap_latency`、`fetch_trap_latency`、`back_com_size`、`forward_com_size`，也未拆成每阶段独立 tick 事件。实现位于 [src/cpu/ooo.rs](../src/cpu/ooo.rs)。
- 前端由 [src/cpu/ooo/frontend.rs](../src/cpu/ooo/frontend.rs) 的按字节 `FetchBuffer`、`FetchTargetQueue`（FTQ）和按指令 `fetch_queue` 组成：`fetch_buffer_bytes` 限制取指字节缓冲与块大小，`fetch_queue_entries` 限制逐指令取指队列，`fetch_depth` 保持前端在途指令总窗口；取指块按预测路径拆分并保留每条指令的 `history_before`/`branch_history`，预测器投机历史在取指阶段推进，分支、访存违规与陷入冲刷回滚到对应快照。

### 执行资源

- ALU、共享乘除单元和访存单元均支持数量、延迟与流水化属性。
- 支持 `memory_units`、`cache_load_ports`、`cache_store_ports`。
- 除法默认非流水；乘法和 ALU 默认流水。当前基准 ELF 为 RV64I/RV64I_ZICSR，不包含 M 扩展指令，因此乘除法参数在现有 test/train 测量中不会生效；M 扩展由单独的合成单元测试覆盖。

### 访存与 store-set

- load、store 的地址、数据、前递、StoreSet 预测和顺序违规重放已接入 OOO 核。
- load/store 槽位、容量、前递、排序、违规检测和提交后释放由 [src/cpu/ooo/lsq.rs](../src/cpu/ooo/lsq.rs) 的独立 `Lsq` 承担；ROB 不再保存 store 数据或 load 访问记录，只保留原子/串行指令的排序标记。
- LSQ 同时持有 load/store/原子指令的操作数标签、发射就绪判定、翻译缓存和 walk 请求状态；`DataWalk` 与 `translated` 状态已迁出统一发射队列。LR/SC/AMO 仍按串行化内存指令在 ROB 队头经 LSQ 有序槽位执行，不占 LQ/SQ 槽位。
- `load_queue_entries`、`store_queue_entries` 默认 16，派发时把 `dispatch_queue` 中已预留的同类请求一并计入容量；load 与 store 分别在提交时释放 LQ/SQ 槽位，store 从 SQ 移入 store buffer。分支冲刷、陷入和 `reset_window` 同步清理 LSQ（walk 请求由响应侧取消）。
- StoreSet 的派发依赖过滤、store 解析、违规训练和冲刷已接入 LSQ；`lfst_entries`、`ssit_entries`、`ssit_assoc`、`store_set_clear_period` 已公开并校验，SSIT 支持组相联和轮转替换，实现位于 [src/cpu/ooo/store_set.rs](../src/cpu/ooo/store_set.rs)。
- IEW 结构位于 [src/cpu/ooo/iew.rs](../src/cpu/ooo/iew.rs)：`dispatch_queue` 经 `iew_dispatch_step` 路由，非访存指令进入 [IQ](../src/cpu/ooo/iq.rs)（按 ALU/乘/除运算类分组，分支/Other 归 ALU），load/store/原子指令进入 LSQ；`issue_step` 按程序顺序在 IQ 各分组与 LSQ 就绪候选中仲裁最老指令，受 `issue_width` 限制。`issue_queue_entries` 现在仅限制非访存 IQ 槽位（含已预留的 dispatch queue 条目），写回通过共享物理寄存器 ready/value 数组广播唤醒 ROB、IQ 与 LSQ。

### 分支预测与投机历史

- 条件分支在取指阶段保存投机历史快照并按预测方向推进；预测错误、年轻指令冲刷、访存违规、陷入和串行化时回滚。
- 提交时使用 `train_without_history` 训练预测表，同时推进 `committed_history`。
- checkpoint 排空要求投机历史等于已提交历史。
- 相关实现位于 [src/cpu/ooo.rs](../src/cpu/ooo.rs)、[src/cpu/ooo/frontend.rs](../src/cpu/ooo/frontend.rs) 和 [src/cpu/predictor/mod.rs](../src/cpu/predictor/mod.rs)。

### 配置、统计与工具

- Rust 配置字段、默认值和校验位于 [src/cpu/ooo.rs](../src/cpu/ooo.rs) 的 `OutOfOrderConfig`；`load_queue_entries` 与 `store_queue_entries` 为非零容量配置，`fetch_buffer_bytes`（至少 4 字节）与 `fetch_queue_entries` 为非零前端缓冲配置，六个 `*_delay` 字段为阶段延迟周期数。
- Python 类型与解码见 [python/gem5rs/_types.py](../python/gem5rs/_types.py)、[python/gem5rs/_wire.py](../python/gem5rs/_wire.py)；默认值由 [tools/config_defaults.py](../tools/config_defaults.py) 从 Rust 生成到 [python/gem5rs/_defaults.py](../python/gem5rs/_defaults.py)。
- OOO 统计类与 wire 字段包含停顿、占用、访存、前递、违规、store-set 预测、`fu_wait_events`、`writeback_stalled_cycles` 以及 `load_queue_full_cycles`、`store_queue_full_cycles`、`load_queue_occupancy`、`store_queue_occupancy`；`issue_queue_occupancy` 统计非访存 IQ 占用，访存调度由 LSQ 统计覆盖。
- [tools/benchmark.py](../tools/benchmark.py) 提供宽度、ROB/IQ/LQ/SQ/物理寄存器、取指缓冲、阶段延迟、功能单元、store-set 和 cache 端口选项。
- 配置契约和路线图见 [docs/ooo_plan.md](ooo_plan.md)。

## 关键实现约束

- 新增 Rust 配置默认值后，必须运行 `python tools/config_defaults.py python/gem5rs/_defaults.py` 更新 Python 默认值，并运行 `tools/check-all.sh` 内的默认值检查。
- 配置字段必须在 `OutOfOrderConfig::validate` 中校验；容量字段使用 `NonZeroUsize` 拒绝零值，未实现的公开取值不能静默接受。
- `OutOfOrderConfig` 会使 Board 的 `Model::Core` 枚举变大，[src/board/graph.rs](../src/board/graph.rs) 中该字段已使用 `Option<Box<OutOfOrderConfig>>`，不要无意中改回内联值。
- 当前 checkpoint 是排空边界：ROB、发射队列、LQ/SQ、阶段队列/skid buffer、取指字节缓冲、FTQ、重定向 hold、访存、store buffer、翻译 walker 和功能单元都必须排空后保存；不序列化投机状态。
- store 提交时从 SQ 移入 store buffer 异步排空；load/atomic 结果经写回队列；非 store 执行结果也经写回队列。
- 当前 OOO 测试中写有分支、访存、store-set、功能单元、LSQ 容量与冲刷释放、阶段延迟与队列冲刷、IQ 分组/容量隔离、延迟派发容量预留、原子有序路径、取指字节缓冲/FTQ 背压与取指级历史投机回归；修改 `src/cpu/ooo.rs`、[src/cpu/ooo/frontend.rs](../src/cpu/ooo/frontend.rs)、[src/cpu/ooo/lsq.rs](../src/cpu/ooo/lsq.rs)、[src/cpu/ooo/iq.rs](../src/cpu/ooo/iq.rs)、[src/cpu/ooo/iew.rs](../src/cpu/ooo/iew.rs) 或 [src/cpu/ooo/stages.rs](../src/cpu/ooo/stages.rs) 后优先跑 `cargo test --locked --all-features --lib cpu::ooo`。

## 交接前验证（基线提交与历史测量）

- `NEXTEST_TEST_THREADS=1 bash tools/check-all.sh`：exit 0；本轮日志中 Rust nextest 为 636 passed、15 skipped，Python/mypy/文档和 e2e 步骤通过。
- `cargo test --locked --all-features --lib`：481 passed（最后一次代码提交前运行）。
- 默认及 2-wide/4-wide 的 Sv39、特权探针均通过 Spike 差分（无缓存和 L1）；默认 Sv39 为 844 compared、26 traps，特权为 566 compared、15 traps、4 interrupts。
- test 输入当前测量：
  - OOO 默认宽度：ROI 752,521,000 ticks，提交 711,905 条，IPC 约 0.946。
  - OOO 4-wide + gem5 风格整数功能单元参数：ROI 369,688,000 ticks，提交 711,905 条，IPC 约 1.926。
  - 对应报告为 `target/benchmark/ooo-hist1-test.json`、`target/benchmark/ooo-hist4-test.json`。
- train 4-wide 同配置的最后一次测量早于最终分支投机历史改动：ROI 147,502,451,000 ticks、提交 316,163,296 条、IPC 约 2.14，尚未在该改动后重跑。
- 上述 test/train ELF 为 RV64I/RV64I_ZICSR；不要用它们推导乘除法功能单元的性能影响。上述两份 test 报告生成时还没有 LSQ 容量字段，复现基线结果时需将 `--load-queue-entries`/`--store-queue-entries` 显式设为当时的 ROB 上限。

## 本次 LSQ 实现验证

- `cargo test --locked --all-features --lib cpu::ooo`：32 passed，包含 3 个 LSQ 模块测试和 4 个 LQ/SQ 容量、提交释放、冲刷释放回归。
- `cargo fmt --all -- --check`、`cargo clippy --locked --all-features --all-targets -- -D warnings`：通过。
- `NEXTEST_TEST_THREADS=1 bash tools/check-all.sh`：exit 0；nextest 643 passed、15 skipped，Rust/Python/mypy、默认值生成检查和 e2e 步骤通过。
- `tools/check-privileged-core.sh sv39` 与 `privilege`：exit 0；OOO uncached/L1 均通过 Spike 差分（Sv39 844 步，特权 566 步）。
- 使用与基线相同的参数重跑 test 输入，Rust 仿真结果除新增 4 个 LSQ 统计字段外逐字段一致：
  - 默认宽度加 `--btb-entries 64 --direction-entries 1024 --history-bits 10 --return-stack-entries 8`：ROI 752,521,000 ticks、提交 711,905 条，报告 `target/benchmark/ooo-lsq-lifecycle-test.json`。
  - 4-wide/gem5 风格功能单元参数并把 `--load-queue-entries 64 --store-queue-entries 64` 设为 ROB 上限：ROI 369,688,000 ticks、提交 711,905 条，报告 `target/benchmark/ooo-lsq-lifecycle-hist4-test.json`。
  - 两组测量中 LQ/SQ 满周期均为 0。

## 本次阶段 time buffer 实现验证

- `cargo test --locked --all-features --lib cpu::ooo`：39 passed，包含 `StageQueue`/`SkidBuffer` 单元测试、六个阶段延迟字段回归、延迟发射队列冲刷释放源寄存器回归；正延迟下架构提交与寄存器结果保持一致。
- `cargo fmt --all -- --check`、`cargo clippy --locked --all-features --all-targets -- -D warnings`：通过。
- `NEXTEST_TEST_THREADS=1 bash tools/check-all.sh`：exit 0；nextest 650 passed、15 skipped，Rust/Python/mypy、默认值生成检查和 e2e 步骤通过；带正阶段延迟配置的 OOO checkpoint 排空恢复测试通过。
- `tools/check-privileged-core.sh sv39` 与 `privilege`：exit 0；OOO uncached/L1 均通过 Spike 差分（Sv39 844 步，特权 566 步）。
- 默认阶段延迟均为 0 时，test 输入基准结果与基线逐字段一致：
  - 默认宽度（同基线预测器参数）：ROI 752,521,000 ticks、提交 711,905 条，报告 `target/benchmark/ooo-stage-buffer-test.json`。
  - 4-wide/gem5 风格功能单元参数并把 LQ/SQ 设为 64：ROI 369,688,000 ticks、提交 711,905 条，报告 `target/benchmark/ooo-stage-buffer-hist4-test.json`。

## 本次 IQ/LSQ 分离实现验证

- `cargo test --locked --all-features --lib cpu::ooo`：47 passed，新增 IQ 分组/操作数就绪仲裁、LSQ 发射与 walk 状态、IQ/LSQ 容量隔离、延迟派发 LQ 预留和有序原子走 LSQ 的回归。
- `cargo fmt --all -- --check`、`cargo clippy --locked --all-features --all-targets -- -D warnings`：通过。
- `NEXTEST_TEST_THREADS=1 bash tools/check-all.sh`：exit 0；nextest 658 passed、15 skipped，Rust/Python/mypy、默认值生成检查和 e2e 步骤通过。
- `tools/check-privileged-core.sh sv39` 与 `privilege`：exit 0；OOO uncached/L1 均通过 Spike 差分（Sv39 844 步，特权 566 步）。
- 默认参数下 test 输入基准的 ROI 与提交数与基线一致（IQ 占用统计现仅计非访存条目）：
  - 默认宽度（同基线预测器参数）：ROI 752,521,000 ticks、提交 711,905 条，报告 `target/benchmark/ooo-iq-lsq-test.json`。
  - 4-wide/gem5 风格功能单元参数并把 LQ/SQ 设为 64：ROI 369,688,000 ticks、提交 711,905 条，报告 `target/benchmark/ooo-iq-lsq-hist4-test.json`。

## 本次前端结构实现验证

- `cargo test --locked --all-features --lib cpu::ooo`：52 passed，新增取指字节缓冲（块大小/容量）、FTQ 背压、取指级历史投机早于派发以及 FTQ/延迟配置下 checkpoint 排空回归。
- `cargo fmt --all -- --check`、`cargo clippy --locked --all-features --all-targets -- -D warnings`：通过。
- `NEXTEST_TEST_THREADS=1 bash tools/check-all.sh`：exit 0；nextest 663 passed、15 skipped，Rust/Python/mypy、默认值生成检查和 e2e 步骤通过。
- `tools/check-privileged-core.sh sv39` 与 `privilege`：exit 0；OOO uncached/L1 均通过 Spike 差分（Sv39 844 步，特权 566 步）。
- test 输入基准（预测器参数同基线；取指级历史投机改变少量预测时序）：
  - 默认宽度：ROI 752,405,000 ticks、提交 711,905 条，报告 `target/benchmark/ooo-frontend-test.json`。
  - 4-wide/gem5 风格功能单元参数并把 LQ/SQ 设为 64：ROI 369,670,000 ticks、提交 711,905 条，报告 `target/benchmark/ooo-frontend-hist4-test.json`。

## 与 gem5 O3 剩余的结构差距

按建议补齐顺序排列：

1. **提交与冲刷及阶段通信完备性**：缺少可选 `squash_width`、`trap_latency`/`fetch_trap_latency`、`back_com_size`/`forward_com_size` 通信窗口参数以及每阶段独立 tick 调度；当前阶段方法仍在同一 Wake 内顺序执行，冲刷和提交重置仍即时清空后端，仅取指重启受后退延迟约束。
2. **后续可选**：具名 gem5 `BaseO3CPU` 参考预设、阶段/FU 级统计扩展。

SMT、多核、浮点/向量仍按计划属于非目标。

## 常用验证命令

在仓库根目录的 devenv 中执行：

```sh
devenv shell -- bash -ec 'cargo test --locked --all-features --lib cpu::ooo'
devenv shell -- bash -ec 'cargo fmt --all -- --check && cargo clippy --locked --all-features --all-targets -- -D warnings'
devenv shell -- bash -ec 'NEXTEST_TEST_THREADS=1 bash tools/check-all.sh'
```

完整检查耗时较长。只改文档时不需要重跑全部仿真；改 Rust/Python 配置、预测器、访存或 checkpoint 逻辑时，应至少运行对应的 `cpu::ooo`、预测器、checkpoint 和 `tools/check-all.sh` 回归；涉及真实页面翻译或特权流程时再运行 [check-privileged-core.sh](../tools/check-privileged-core.sh) 的 Sv39/privilege 探针。
