# 单核时序与 AM MicroBench 对照

[逐指令周期、缓存与停顿统计](../observations/single_core_2026-12-13.json.gz) · [统计口径](../pipeline_statistics.md) · [互连差异](../p3_gem5_alignment.md)

## 对照边界

2026-12-13，Rust `eaace5d` release wheel 与[项目构建的 gem5 26.0](../../tools/gem5.nix)。用 GCC 16.2.0 构建的[同一批 RV64I ELF](../../workloads/build.sh) 在 Rust 裸机运行到正常退出并排空，再以退出写之前最后一条指令的提交 tick 为上限重跑，核对提交前缀。gem5 使用 RISC-V SE 模式，按对应指令数停止。从 tick 0 到 PC `0x8000001c`，包含[启动代码](../../workloads/start.S)，不含退出写。42 组 Exec 轨迹与 Rust 提交 PC 逐条一致。此项只验证控制流和测量区间。

- 时钟 1 GHz，Rust 用 1 tick 表示一周期，gem5 用 1000 tick。独立 I/D L1，每侧 1 KiB、直接映射、32 B 行、1 个 MSHR、每个 MSHR 1 个目标、1 个写缓冲、关闭预取。命中 1 周期。RAM 延迟 10 或 50 ns。
- [Rust 装配](../../tests/e2e/bare_metal.py)用 `build`，设置 `l1=True`、`cycle=Tick(1)`。五级核选 `PipelineConfig(fetch_depth=2, btb_entries=64)`。FixedRam 容量为一个在途请求。
- gem5 用 SimpleMemory，128 MiB，带宽不限。SystemXBar 宽 32 B，头部占用 1 周期，前端、转发与响应延迟为 0。Classic Cache 并行 tag/data 各 1 周期，响应延迟为 0。Minor 的 `decodeInputWidth`、`executeInputWidth`、`executeIssueLimit`、`executeCommitLimit` 均为 1。Minor 32 使用默认整行取指，Minor 4 将 `fetch1LineWidth` 和 `fetch1LineSnapWidth` 同时设为 4 B。其余沿用参考默认值。

## RAM 延迟 50 ns 时的模拟周期

| ELF | 指令数 | Blocking | TimingSimple | FiveStage | Minor 32 | Minor 4 |
|---|---:|---:|---:|---:|---:|---:|
| alu_chain | 13 | 126 | 121 | 173 | 175 | 144 |
| alu_independent | 14 | 128 | 122 | 173 | 175 | 199 |
| branch_pattern | 30 | 210 | 190 | 208 | 327 | 261 |
| dcache_conflict | 17 | 337 | 336 | 326 | 288 | 306 |
| dcache_reuse | 17 | 237 | 232 | 226 | 230 | 205 |
| load_use | 15 | 232 | 229 | 224 | 230 | 200 |
| loop | 122 | 936 | 853 | 790 | 708 | 760 |

## 归因

- Blocking 与 TimingSimple 的 I/D 缺失次数在两档延迟下均一致。RAM 每次增加 40 周期，两者在七个探针上的总周期增量分别相等。`loop` 的差值始终为 83 周期，调整 RAM 延迟无法解释这个固定差值。
- 在无数据访问的 `alu_chain` 中，[Blocking](../../src/cpu.rs#L274) 取指完成后另等一周期执行，[TimingSimple](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/simple/timing.cc#L805-L899) 可在完成取指的路径上执行并发起下次取指。50 ns 时，12 个相邻提交间隔中，Blocking 有 11 个为 2 周期，TimingSimple 有 9 个为 1 周期。
- `branch_pattern` 的 Minor 32 在页内偏移 `0x60` 和 `0x80` 额外取行，提交轨迹没有进入这两行。取指收窄后 I 缺失由 5 降至 3，和 FiveStage 相同。RAM 由 10 增至 50 ns 时，Minor 32、Minor 4、FiveStage 分别增加 200、120、120 周期。后两者仍有 53 周期差距，其中 FiveStage 有 21 个相邻提交间隔为 1 周期，Minor 4 有 22 个为 2 周期。不能把全部差值归为预测失败惩罚。
- `loop` 的 Minor 32 对包含页内偏移 `0x118` 的行发出四次写权限升级，Minor 4 未发出。两者 D 缺失分别为 9 和 5。归档中 `cache_trace` 保存这两个探针在 50 ns 下的 I 缺失和 D 请求生成记录。写缓冲和内存并发也可能影响结果，本次未独立测量两者的贡献。
- 每组 IPC 取提交数除以末次提交周期。取指请求粒度不同，I 命中率不能直接横比。Rust 停顿计数可重叠，gem5 Exec 时间差只能反映提交间隔。短探针包含冷启动，无法外推稳定吞吐或真机误差。

## 稳态对照

[循环 ELF 源码](../../workloads/steady.S) · [Rust 与 Spike 验收](../../tests/e2e/pipeline_timing.py) · [18 条运行轨迹](../observations/steady_2026-12-13.json.gz)

沿用上面的模拟器版本、工具链和装配，新增五级核关闭 BTB 的对照。每个循环预热 64 轮，取第 65 至第 321 次循环入口的提交时间差，共 256 轮，每轮提交 8 条指令。各组退出写前的 12,905 个 PC 与 Spike 一致，Rust 另核对指令和寄存器写回。运行 `devenv shell -- bash tools/check-pipeline-timing.sh` 可验证 Rust 基线。

下表为每轮平均周期。前三行的 D 命中为 1 周期，RAM 从 10 ns 调到 50 ns 时所有窗口的周期数保持不变。最后一行固定 RAM 为 50 ns，将 D 命中调至 3 周期，Rust 采用 1 周期 tag 加 2 周期数据，gem5 并行访问分别为 1 和 3 周期。

| 循环 | Blocking | TimingSimple | FiveStage | FiveStage 关闭 BTB | Minor 32 | Minor 4 |
|---|---:|---:|---:|---:|---:|---:|
| 连续依赖、独立算术 | 16 | 8 | 8 | 11 | 11 | 18 |
| 两种加载，D 命中 1 周期 | 17 | 9 | 8 | 11 | 11 | 18 |
| 额外一次固定跳转 | 16 | 8 | 8 | 14 | 13 | 20 |
| 两种加载，D 命中 3 周期 | 19 | 11 | 10 | 12 | 11 | 18 |

- Blocking 与 TimingSimple 每轮固定相差 8 周期，符合[阻塞核取指契约](../p2_contracts.md#时钟与兼容性)。两者对 D 命中延迟的增量相同。保留现有阻塞核的执行周期。
- FiveStage 在 MEM 等待时[限制后续执行](../../src/cpu/pipeline.rs#L716-L754)。将加载结果的使用延后四条独立指令，周期数保持不变。这个窗口可以区分模型的停顿行为，无法单凭总周期判断是否前递正确。
- 关闭 BTB 后，五级核在纯算术循环每轮多用 3 周期，在额外跳转循环多用 6 周期。额外跳转循环还跨越了缓存行，横比不同循环时需考虑取指布局。Minor 取指收窄在本组稳态探针中降低了吞吐，冷启动偏差缩小不足以支持修改默认取指宽度。

归档的 `pc` 为 Spike 序列，`pc_by_run` 为各次实际轨迹。`windows` 保存起止提交的零基下标，周期数为 `commit_cycle_deltas[run][begin + 1:end + 1]` 的和。运行名中的数字表示 RAM 延迟（ns），`slow` 表示 D 命中 3 周期，`narrow` 表示 Minor 4，`ref-minor` 和 `slow-minor` 为 Minor 32。

## AM MicroBench 算法对照

[复现入口](../workflows.md#am-单核对照) · [14 组运行归档](../observations/am_core_2026-12-13.json.gz) · [算法与测量标记](../../workloads/am/runner.c)

2026-12-13，Rust `50cca6c` 与 gem5 26.0 裸机运行同一份[冻结 test ELF](../../tests/baselines/p2/microbench-test.json)。各次冷启动后按来宾顺序执行，算法之间保留缓存和预测状态。每组十项串口自检均通过，各项 ROI 提交指令数分别一致，合计 711,905 条。周期取 WorkBegin 到 WorkEnd 的时间差，指令数不含两个标记。此处未做逐条 PC 差分。

两端均为 1 GHz、独立 16 KiB 直接映射 I/D L1、32 B 行、1 周期命中，无 L2 和预取。归档键的数字后缀为 RAM 延迟（ns）。下表 I/D 缺失和 IPC 取 50 ns 组，IPC 用十项总提交数除以总周期。所有数字均为模拟结果。

| 模型 | 10 ns 周期 | 50 ns 周期 | IPC | I 缺失 | D 缺失 |
|---|---:|---:|---:|---:|---:|
| Blocking | 1,510,649 | 1,548,209 | 0.460 | 382 | 295 |
| TimingSimple | 798,040 | 825,120 | 0.863 | 382 | 295 |
| FiveStage | 757,537 | 795,657 | 0.895 | 397 | 295 |
| FiveStage 关闭 BTB | 1,004,445 | 1,042,485 | 0.683 | 395 | 295 |
| Minor | 1,051,472 | 1,078,147 | 0.660 | 413 | 317 |

- **延迟敏感性**。RAM 增加 40 周期，Blocking 增加 37,560 周期，TimingSimple 增加 27,080 周期。逐项复算，前者等于 40 乘以缺失与脏行写回次数之和，后者等于 40 乘以缺失次数。差值恰为 262 次写回的延迟。该版本的 Rust 缓存等待写回确认再读取新行。将 RAM 在途容量从 1 调至 2，Blocking 总周期不变，50 ns 下 FiveStage 只减少 740 周期。
- **分支**。50 ns 下 FiveStage 开启 64 项 BTB 后，101,856 条条件分支中发生重定向的次数从 78,348 降至 6,446，总周期减少 246,828。gem5 的 [condIncorrect](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/pred/bpred_unit.cc#L398-L410)累计各类已提交误预测，不能用它除以条件预测查询次数来比较两端条件分支错误率。
- **算法差异**。50 ns 下，FiveStage 仅在 lzip 的周期数高于 Minor（20,767 对 17,119）。该项占 Blocking 全部 262 次脏行写回中的 118 次，适合继续核验回填与写回的并行性。取指粒度、预测器、访存并发和设备模型仍不同，不能将总差距归给单一部件。
- **无效地址**。50 ns 下 Minor 在 15pz 期间对低地址行 `0x20` 发出了六次数据读取。参考平台按 gem5 Classic 的惯例连接 BadAddr，[调试轨迹](../observations/am_15pz_minor_50.txt)确认返回 BadAddressError。该区间最终通过算法自检，未将这些请求计为有效 RAM 读取。D 缓存请求数包含可能未退休的访问。

## 脏行写回与回填重叠

[14 组运行归档](../observations/cache_overlap_2026-12-13.json.gz) · [调度与 gem5 的差异](../p3_gem5_alignment.md) · [容量与旧地址冲突测试](../../src/board/tests/arrays.rs)

Rust `481fbe8` 使用上节的 ELF 和装配重新运行十组配置，另四组复用上节 gem5 原始快照。各算法 ROI 的提交数与上节逐项一致。下表按 RAM 在途槽数列出十项合计的模拟周期，最后一列为相对 `50cca6c` 同容量配置减少的周期。

| 模型 | 槽数 | 10 ns | 50 ns | 延迟增量 | 50 ns 减少 |
|---|---:|---:|---:|---:|---:|
| Blocking | 1 | 1,508,192 | 1,538,801 | 30,609 | 9,408 |
| Blocking | 2 | 1,508,029 | 1,535,109 | 27,080 | 13,100 |
| FiveStage | 1 | 755,280 | 788,085 | 32,805 | 7,572 |
| FiveStage | 2 | 754,836 | 782,156 | 27,320 | 12,761 |

双槽 Blocking 的 677 次 I/D 缺失各增加 40 周期，十项增量与 TimingSimple 逐项相同。两者总周期仍相差很大。单槽 Blocking 在 50 ns 下有 14,847 周期的 RAM 排队时间，包括后台写回等待，不能将这部分时间全部计为 CPU 停顿。

写回可以跨越 ROI 边界。单槽 Blocking 在 50 ns 下，bf 和 dinic 各比接收数多完成一笔 RAM 事务，ssort 少完成一笔。十项合计观察到 263 次写回确认，双槽为 262 次。比较分段计数时应同时核对接收和完成。

50 ns 下 lzip 的单槽 FiveStage 从 20,767 降至 16,643 周期，双槽为 14,711 周期，Minor 为 17,119 周期。这个结果对下游容量敏感，不能据此推断其他算法或宿主机的执行速度。

## FiveStage 与 Minor 的预测反馈时序

[十组运行归档](../observations/frontend_2026-12-13.json.gz) · [复现入口](../workflows.md#am-单核对照) · [FiveStage 取指](../../src/cpu/pipeline.rs#L842-L862) · [Minor 阶段求值顺序](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/pipeline.cc#L126-L136)

使用 `100926f` 和 gem5 26.0 重跑冻结 ELF。每组十项 ROI 共提交 711,905 条指令，逐项一致。FiveStage 使用单槽 RAM。每档 RAM 延迟下，三份 Minor 配置仅 `fetch1ToFetch2BackwardDelay` 不同。该参数控制 Fetch2 的预测何时送到 Fetch1，0 允许同周期生效，默认值为 1。执行阶段纠错延迟保持不变。

| 模型 | 10 ns 周期 | 50 ns 周期 | 50 ns 条件分支事件数 |
|---|---:|---:|---:|
| FiveStage，64 项 BTB | 755,280 | 788,085 | 6,446 |
| FiveStage，关闭 BTB | 1,002,186 | 1,034,479 | 78,348 |
| Minor，反馈 0 周期 | 905,139 | 931,765 | 4,386 |
| Minor，反馈 1 周期 | 1,051,472 | 1,078,147 | 4,390 |
| Minor，反馈 2 周期 | 1,079,293 | 1,106,033 | 4,390 |

各组条件分支计数均为 101,856。末列在 FiveStage 统计 [EX 阶段的条件分支重定向](../pipeline_statistics.md)，在 Minor 统计已提交的直接条件分支误预测。两种计数所处阶段不同，适合在各自模型内比较。

50 ns 时，Minor 默认配置与开启 BTB 的 FiveStage 相差 290,062 周期。同周期反馈将差距缩小至 143,680 周期，缩小 50.5%。Minor 只少了 4 次条件分支误预测。周期变化主要集中在 ssort、fib、bf，分别减少 64,611、38,280、33,807 周期。

反馈从 1 增至 2 周期只增加 27,886 周期。反馈时序可能影响错误路径流量，同周期反馈下 I/D 缺失从 413/317 变为 406/323。不能按每次跳转固定加减一个周期来复现这些结果。该版本的 FiveStage 在取指查表时选定下一 PC，`lookup_cycles` 还影响连续查表间隔，与 Minor 的反馈延迟不等价。

## 分离 FiveStage 的预测反馈延迟

[十四组运行归档](../observations/feedback_2026-12-13.json.gz) · [复现入口](../workflows.md#am-单核对照) · [取指时序](../p4_plan.md#3-装配与复验)

在 `2654e56` 用同一 ELF 重新运行 FiveStage，复用上节六组 gem5 原始输出。每组十个 ROI 的指令数逐项一致，共 711,905 条。保留 64 项 BTB、两个取指槽，每周期可发起一次预测查询，只改变预测跳转目标到达取指端的延迟。

| 反馈周期 | FiveStage 10 ns | Minor 10 ns | FiveStage 50 ns | Minor 50 ns |
|---:|---:|---:|---:|---:|
| 0 | 755,280 | 905,139 | 788,085 | 931,765 |
| 1 | 830,723 | 1,051,472 | 863,419 | 1,078,147 |
| 2 | 917,686 | 1,079,293 | 950,131 | 1,106,033 |

表中列出十二组模拟 CPU 周期数，归档另含两组关闭 BTB 的对照。50 ns 下，反馈从 0 增至 1 周期时，FiveStage 增加 75,334 周期，Minor 增加 146,382 周期。再增至 2 周期时，两者分别增加 86,712 和 27,886 周期。FiveStage 三档条件分支重定向均为 6,446 次，耗时变化不能归因于该计数变化。两种模型对反馈延迟的敏感度不同，设置相同拍数仍需分别核对取指缓冲、执行和访存等待。

### 预测目标等待与提交空槽

[等待统计归档](../observations/fetch_wait_2026-12-13.json.gz)使用 `d54851b` 复验上述十四组。除两个新增的[等待计数](../pipeline_statistics.md)以外，每组运行记录与上节一致。以下对照 50 ns 的 FiveStage，十个 ROI 各含一个 WorkBegin 提交边沿，故 `retired` 合计 711,915。

| 反馈周期 | 目标等待边沿 | 相对 0 拍增加的周期 | 提交槽 pipeline | 提交槽 frontend | 提交槽 data_wait |
|---:|---:|---:|---:|---:|---:|
| 0 | 0 | 0 | 37,483 | 19,849 | 18,838 |
| 1 | 96,201 | 75,334 | 112,981 | 19,740 | 18,783 |
| 2 | 192,370 | 162,046 | 199,950 | 19,632 | 18,634 |

三组查询间隔等待均为零。反馈延迟增加时，提交空槽的增量主要落在 `pipeline`，而 `frontend` 略降。后者只覆盖 ID、EX 同时为空且前端无就绪指令的边沿，漏掉了前端气泡传播到 WB 时年轻指令已经到达的情况。目标等待可与提交并行，不能把 96,201 次等待直接当作 96,201 个可节省周期。
