# FiveStage 性能观察：2026-12-01

本记录以整套 MicroBench 的全程序 measurement 为统一口径，覆盖当前公开计数器的全部层级和单因素核外扫描；不是完整的五级流水级性能验收。数据用于后续 P4 对照，不表示模型已达到 RTL 可实现频率或最优五级吞吐。

## 数据与复现

- [完整原始报告快照](observations/five_stage_2026-12-01.json)：23 个配置的完整生效配置、measurement、ROI、CPU/cache/interconnect/target/transaction 计数、排空结果及宿主时间。`reports` 按配置名称索引。
- 配置与扫描唯一实现：[reference_models / sweep_models](../tools/p3_experiments.py)；执行与安装检查：[check-p3.sh](../tools/check-p3.sh)。
- 原始 ELF：[冻结 MicroBench](../tests/baselines/p2/microbench-test.elf)，SHA256：`89489ac59c38941e520394efe40cf7354805f42a5046f03badabb6824356514e`。
- 基于 Git `e0924ddfc7bdef2c85c0ce18ec5d7c02b62085b7` 的未提交工作区；快照中的 `source_sha256` 记录源码、工具和锁文件摘要。仅 checkout 此提交不能复现未提交的 P3 实现；这些摘要用于确认代码是否匹配，不替代源码归档。
- 从 ELF 入口冷启动，十项按 guest 顺序执行；各 ROI 继承准备阶段及前项留下的缓存状态，并非逐项冷启动。ROI 边界口径见 [AM README](../workloads/am/README.md)。

```sh
devenv shell -- just p3-sweep
devenv shell -- cargo test cpu::pipeline::tests -- --nocapture
```

本次完成 23 配置 × 2 次运行；每次十项自检通过，确定性投影重放一致，三个参考配置匹配冻结基线，所有配置逐 ROI 提交数一致。7 个流水线定向测试通过。扫描入口的 Ruff、格式检查、安装后 strict mypy 均通过。未运行 Spike 差分或 gem5。

## 整体性能

一个 tick 为 1 ps。时间为 measurement，不含排空；本次参考 FiveStage 排空完整、outstanding=0、无错误且未增加结束 tick。频率是配置假设，不是综合所得。

| 配置 | GHz | 时间 ms | 提交数 | 周期数 | IPC | 相对 FiveStage 耗时 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| blocking | 0.5 | 5.008142 | 1131299 | 2504071 | 0.451784 | 2.903284× |
| blocking-same-frequency | 1.0 | 2.636745 | 1131259 | 2636745 | 0.429036 | 1.528555× |
| five-stage | 1.0 | 1.724992 | 1131224 | 1724992 | 0.655785 | 1.000000× |

全程序包括准备、校验、计时和输出；不同模拟时间会影响 guest 输出，整体提交数略有变化，因此这里比较的是整套程序的端到端性能，不是严格相同指令数的比较。整体 2.903× 包含频率差，同频为 1.529×。所有表格均直接使用全程序计数，不对各子项的 IPC、命中率或加速比做算术平均。

## 停顿与控制流

表中四类停顿由 tick / CPU period 转为周期。括号为该区间时间占比。分类优先级与计数实现见 [pipeline.rs](../src/cpu/pipeline.rs)；这些是控制状态累计，不是独立的性能损失。不能将其与提交周期相加构造 CPI 栈，也不能把消除某计数直接等同于可获得的加速比。

| 区间 | Fetch 周期 (%) | Data 周期 (%) | Load-use 周期 (%) | Control 周期 (%) | branches | redirects | discarded_fetches |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 全程序 | 29866 (1.73%) | 302945 (17.56%) | 27017 (1.57%) | 506653 (29.37%) | 191824 | 164312 | 328582 |

- 全程序 Control 29.37%，Data 17.56%，Load-use 1.57%，Fetch 1.73%。控制恢复是值得优先研究的方向，但现有计数不隔离预测、旧取指返回和正确路径取指延迟。
- `branches` 包含条件分支、JAL、JALR；redirects / branches 不是动态预测器错误率。当前顺序预测下，164,312 次重定向和 328,582 次丢弃表明错误路径活动显著。
- Load-use 包含等待 load 返回的时间，不等于经典五级的一周期气泡；Data 与 Load-use 按当前状态互斥归类。
- Fetch 计数较低不代表前端没有瓶颈，较高优先级的等待可以遮住取指等待。

## 缓存、互连与内存

命中率分母为 hits + misses，排除 bypass；MPKI 的分母为区间已提交指令。L2 访问包括上层写回，不能当作纯 CPU load miss 率。

| 区间 | L1I miss / MPKI | L1D miss / MPKI | L2 miss / MPKI | L1D 写回 | L1D data 排队周期 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 全程序 | 654 / 0.578 | 3538 / 3.128 | 2851 / 2.520 | 2929 | 1769 |

| 全程序层级 | 命中率 | 接受数 | 数据阵列等待 tick | fill bytes | writeback bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| dcache | 96.7236% | 108719 | 1769000 | 113216 | 93728 |
| icache | 99.9552% | 1459809 | 327000 | 20928 | 0 |
| l2 | 59.9635% | 7121 | 0 | 91232 | 0 |

参考配置三层 cache 的 tag_wait_ticks、rejected、retries、merged、mshr_full、target_list_full、reserved_way_stalls、writeback_full、writeback_conflicts 均为 0。data_wait_ticks 是发出时预约的排队时长，不是阵列利用率，也不能与 CPU stall 直接相加。

| 全程序链路 | 接受数 | 请求 bytes | 响应 bytes | 累计往返 tick |
| --- | ---: | ---: | ---: | ---: |
| bus | 7855 | 94462 | 134144 | 250639500 |
| memory_bus | 2851 | 0 | 91232 | 142583000 |

两条链路 rejected/retries/forward_ticks 均为 0；累计往返时间不是链路忙碌时间。RAM 接受/完成 2,851 次，service_ticks=142,550,000、completion_latency_ticks=142,574,000；console 完成 734 次。CPU 侧共接受 1,568,528 个事务：取指 1,459,809、读 62,166、写 46,553，拒收/重试为 0。分层计数并非同一事务集合，不应跨层累加。逐 ROI 全部链路与目标计数保存在原始快照。

## 单因素敏感性

每行只修改配置中的一个因素。耗时变化为整套程序相对 FiveStage 参考配置的变化。

| FiveStage 变体 | 全程序 ms | 耗时变化 |
| --- | ---: | ---: |
| ram-latency-x2 | 1.866942 | +8.2290% |
| ram-bandwidth-half | 1.725016 | +0.0014% |
| l2-capacity-half | 1.758635 | +1.9503% |
| l2-tag-latency-x2 | 1.753311 | +1.6417% |
| l2-data-latency-x2 | 1.784507 | +3.4502% |
| l1-mshrs-x2 | 1.724992 | +0.0000% |
| l2-mshrs-x2 | 1.724992 | +0.0000% |
| memory-link-half | 1.736379 | +0.6601% |
| l1-data-ports-x2 | 1.720827 | -0.2415% |
| l2-data-ports-x2 | 1.724992 | +0.0000% |

当前工作负载更敏感于 RAM 延迟、L2 数据访问延迟及局部容量，而不是增加 MSHR 或 L2 data ports。MSHR 翻倍不变与参考配置 mshr_full=0 一致；不代表其他工作负载或未来多请求前端也无收益。这些结论只针对整套程序的端到端表现。

## 五级时序的定向证据与缺口

本次重跑 [pipeline 定向测试](../src/cpu/pipeline.rs)，其中 fetch 返回 1 tick、数据返回 7 tick、CPU 周期 1 tick，是合成时序契约，不是上面的 P3 物理参数。

| 场景 | 本次通过的时序断言 |
| --- | --- |
| 老指令 WB 与 load 等待并存、load→ALU | 数据请求 tick 4；提交 tick 5/12/13；结果 42；IF 与 D 可同 tick 发出 |
| load→store 数据前递 | store 在 tick 10 发出，load/store 提交 tick 11/18；load-use/data 各 7 tick |
| taken 分支 | tick 0/1/2 顺序取指，tick 3 重取目标，分支 tick 5 提交；redirect=1、discard=2 |
| 旧代 fetch fault | 重定向后等待旧响应，tick 8 收到后才能再次取正确路径，旧故障不提交 |
| 停止与精确副作用 | 停止后同代响应计入丢弃；退出/指令预算/数据故障阻止年轻 store |

从五级流水线角度，当前数据仍不完善：

| 缺口 | 后续应记录或运行的证据 |
| --- | --- |
| 各级利用率与背压 | IF/ID/EX/MEM/WB 有效、推进、空闲、下游阻塞周期；明确重叠与优先级 |
| 稳态吞吐 | 长独立 ALU、依赖 ALU、连续同 rd、x0 探针；排除填充/排空，记录提交间隔直方图，验证理想 IPC=1 |
| bypass 与 hazard | 按来源/消费者记录前递次数，独立测试 store 数据/地址、分支操作数；拆分未就绪 load 等待与额外气泡 |
| 控制恢复 | 条件分支/JAL/JALR 分开；全 taken/not-taken/交替、间接跳转、迟到 fetch；记录 EX 解决到正确路径首次提交的分布 |
| 前端请求限制 | outstanding/缓冲占用和满周期、旧代响应等待、错误路径取指事务/缓存流量；当前 discard 不足以归因 |
| LSU / 内存并行度 | load/store 分别的延迟分布、在途请求直方图、命中/未命中相关性；当前单数据请求不能代表未来 store buffer |
| 因果对照 | 同频同内存，独立开关前递/预测/队列等设计；现在只有核外扫描，不能定量承诺核内优化收益 |
| 工作负载代表性 | 本次仅 test 输入；没有 train/ref/huge、长期稳态、更多访存密度或 DRAM bank/row 时序 |

后续按 [P4 计划](p4_plan.md) 固定阶段语义并补观测，再测优化。优先补稳态提交间隔、控制恢复拆分、hazard/bypass 明细；本次保留的原始计数可作为回归对照，但不足以宣称“完整五级性能已验证”。
