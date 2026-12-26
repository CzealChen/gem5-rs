# 单核 OOO 交接 · P2 至 P4

[文档索引](README.md) · [模型与时序](ooo_plan.md) · [历史交接](ooo_handover.md) · [检查点契约](checkpoint.md) · [运行环境](workflows.md)

**接手基线为 `main` 的 `e1ce5e1`。** P2.1-A 至 H 已在本地提交。交接时 `origin/main` 仍指向 `4267f32`，仅从该远端检出会缺少下面四个提交。先用 `git log -4 --oneline` 核对。

**P2.2 至 P2.6、P3.1 至 P3.6 及 P4.1 至 P4.7 已在 `e1ce5e1` 基础上实现，尚未提交。** [当前验收](#p4-验收)和 [P2 记录](#p2-验收)覆盖本地逐拍行为、真实内存程序和 Spike 架构差分。对照版本沿用项目固定的 [gem5 26.0](ooo_plan.md#gem5-源码参照)。尚未用同一输入对两套仿真器做逐周期比对。

## P4 验收

2026-12-25，在 `e1ce5e1` 加 P2、P3 的工作树上完成 P4.1 至 P4.7。沿用下方 P3 的冻结 test、零预热和四组配置，每组一次。10 个 ROI 的编号和提交数与 P3 逐项一致，合计 711,905 条，均已排空。

| 配置 | P3 ROI ticks | P4 ROI ticks |
| --- | ---: | ---: |
| 默认 | 285,639,000 | 284,329,000 |
| 单宽 | 832,533,000 | 832,533,000 |
| 执行延迟 3 拍 | 516,360,000 | 516,324,000 |
| 小队列与单宽冲刷、提交 | 1,931,905,000 | 1,931,905,000 |

默认 ROI 的 IPC 为 2.50381，模拟 ticks 较 P3 减少 0.46%。多项时序与预测策略同时变化，无法分离单项贡献。Spike 全程比对 1,130,417 条通过，另同步 43 次 m5 和 734 次控制台操作，ROI ticks 与默认组一致。五份报告位于本地 `target/ooo-p4-final.xxOZSM/`，源码哈希一致，原生绑定 SHA-256 为 `8e8612eb3d6888d501227b3bbadae71ebe66780dc04fd38c82ca3eac4c1b8cd7`。

[模型结构](ooo_plan.md#模型结构)列出七项改动对应的实现。Rust 定向回归 458 项，异步协议和内存事务集成测试 56 项通过。Clippy、Ruff、严格类型检查及安装包全程和 ROI 统计通过。无缓存与 L1 两种配置下，OOO 的非对齐与原子、特权态、Sv39 分别通过 110、566、844 步 Spike 比对。本轮未做 gem5 逐阶段差分。

### P4 train 补测

使用 [基准入口](../tools/benchmark.py)分别加载 P3 和 P4 验收时保留的 release 安装包。两组均为默认八宽、64 字节取指缓冲、零预热、测量一次、关闭差分。配置仅相差 P4 新增的三项反馈延迟，均为一拍。两组 train ELF 与 [P2.1](#p21-补测记录) 指纹相同，10 个 ROI 的编号和提交数逐项一致，合计 316,163,296 条。两组退出码均为 0，排空后未完成请求数为 0。

| 安装包 | ROI ticks | IPC | 本地报告 |
| --- | ---: | ---: | --- |
| P3 | 111,496,167,000 | 2.83564 | `train-p3.json` |
| P4 | 111,549,593,000 | 2.83428 | `train.json` |

P4 合计增加 53,426,000 ticks（0.048%）。ROI 10 从 2,275,186,000 增到 2,497,522,000 ticks（+9.77%），发射队列满和解码阻塞分别增加 234,269 和 234,270 周期。两类阻塞可能重叠，不能直接相加或据此判断根因。ROI 2 和 ROI 8 分别减少 86,272,000 和 63,040,000 ticks。

两份补测报告与上方五份报告同目录。原生绑定 SHA-256 和配置分别与各自版本的 test 报告一致。两份 `workspace_sha256` 均记录补测时的 P4 工作树，P3 的源码身份以[原始验收记录](#p3-验收)对应的安装包为准。

### P4 源码复审后验收

在 P4.1 至 P4.7 工作树上修复[检查点恢复后写指令自依赖](../src/cpu/ooo/tests.rs)、[零延迟页表遍历资源占用](../src/cpu/ooo/tests/squash_pipeline.rs)和[同拍资源等待重复统计](../src/cpu/ooo/tests/timing.rs)。条件撤回改用[发起者的实际在途路由](../tests/memory_transactions.rs)，保留已受理请求等待应答的行为。首次取指与后续页表遍历共用翻译结果处理。

Rust 定向测试 462 项，异步协议与内存事务测试 58 项，Clippy 和独立安装包统计检查通过。Spike 全程比对 1,130,417 条。无缓存和 L1 下 OOO 的非对齐与原子、特权态和 Sv39 分别比对 110、566 和 844 步。

本地 `target/ooo-p4-fixes.THBsau/` 的六份报告使用同一源码清单和原生绑定，SHA-256 为 `4c5dbb2949409f83431ea350258747109cd749159034ef159d030f2d531d7f71`。对照修复前 P4 的默认、Spike、单宽、三拍延迟、小队列 test 与默认 train，`result` 中仅 `fu_wait_events` 有变化。默认 test 全程从 17,821 降到 8,235，train 从 1,251,761 降到 830,032。各 ROI 提交数、模拟 ticks 和排空结果不变。下方 ROI 10 撤回对照仍适用。


### ROI 10 的撤回对照

完整 train 的第 10 项耗时变化主要来自 [P4.5 未受理数据请求的撤回](../src/cpu/ooo/data_request.rs)。隔离副本仅取消 `self.withdrawals.push(id)`，仍标记失效并丢弃迟到应答。三次运行使用同一个冻结 ELF，ROI 10 均提交 7,355,923 条，完整负载均正常退出并排空。

| 完整 train 的 ROI 10 | CPU 周期 | D-cache 受理次数 | IQ 满周期 |
| --- | ---: | ---: | ---: |
| P3 | 2,275,186 | 869,242 | 870,219 |
| P4 | 2,497,522 | 853,539 | 1,104,488 |
| P4 仅关闭对外撤回 | 2,275,198 | 869,235 | 870,168 |

[提交冲刷](../src/cpu/ooo/recovery.rs)可取消本拍刚发出或此前排队的读。[事务系统](../src/memory/system.rs)保留已受理请求，只从到达集合或等待队列撤走未受理项。这改变了[缓存端口](../src/memory/system/cache_port.rs)的访问顺序、缺失合并和等待分布。IQ 满周期统计的是[重命名无法继续分配](../src/cpu/ooo.rs)的时间。各类等待会重叠，无法据此分摊额外周期。

单项复现只在 ELF 副本中将驱动循环起点改为第 10 项，保留原始工作项、地址布局和结果校验。P3 与 P4 分别耗时 2,275,188 和 2,497,504 周期。仅关闭对外撤回后，该区间所有分层计数与 P3 一致。仅撤回同拍请求为 2,494,311 周期，仅撤回早先请求为 2,497,433 周期。两种时点均可独立触发大部分差异。

单独将 D-cache 数据端口从 1 增至 2，仍相差 202,066 周期。单独将 IQ 从 64 增至 128 项，两版分别耗时 2,441,213 和 2,441,228 周期，差距缩小主要源于 P3 变慢。保留[未受理读撤回与已受理读等应答的契约](../src/board/tests/access.rs)。这些对照解释本地时序变化，不能判定哪版更接近 gem5。

本地诊断目录为 `target/ooo-diag10.YAhURs/`。完整对照报告 `full-keep.json` 的原生绑定 SHA-256 为 `4d84a087a178ee2286aa3e9645825002a40d151a8ca6e6423476a7e8983bb2c7`，其源码清单记录的是主工作树。单项副本的 SHA-256 为 `d33589fef90c4334d043878df071d256bce77b8af8752d3a6da75e957af033e4`。


## P3 验收

2026-12-25，在 `e1ce5e1` 和 P2 修复后的工作树上，使用同一份独立 release wheel，冻结 test 输入，零预热，每项一次。下表与 [P2 修复后的复验](#源码对照修复后的复验)比较。四组均完成排空，10 个 ROI 的编号和提交数与基线逐项一致，合计提交 711,905 条。

| 配置 | P2 修复后 ROI ticks | P3 ROI ticks |
| --- | ---: | ---: |
| 默认 | 400,251,000 | 285,639,000 |
| 单宽 `ooo-minimal` | 841,715,000 | 832,533,000 |
| 执行延迟 3 拍 | 752,537,000 | 516,360,000 |
| 3 拍，冲刷和提交宽度 1，ROB/IQ/LQ/SQ 为 4/2/1/1，36 个物理寄存器 | 1,978,472,000 | 1,931,905,000 |

默认 ROI 的 IPC 为 2.49232，模拟 ticks 减少 28.64%。变化包含六项模型调整，无法从该对照分离单项贡献。Spike 全程比对 1,130,421 条通过，另同步 43 次 m5 操作和 734 次控制台操作，ROI ticks 与默认组一致。五份报告位于本地 `target/ooo-p3-validate.WK0SrN/`，源码哈希一致，原生绑定 SHA-256 为 `39a6463c078dad9f953da37e0bf6f3561aa4b5a74856480f50cb7c64cd2ec91d`。

- P0 覆盖[对齐取指与复用](../src/cpu/ooo/fetch.rs)、[分支和间接目标预测](../src/cpu/ooo/tests/prediction.rs)、[越序读与外部写入重放](../src/board/tests/access.rs)。
- P1 覆盖[原子队列和端口](../src/cpu/ooo/tests/memory_order.rs)、[跨阶段冲刷](../src/cpu/ooo/tests/squash_pipeline.rs)、[指令分类](../src/cpu/ooo/tests/op_classes.rs)。
- Rust 定向回归 435 项、异步协议和内存事务集成测试 56 项通过。格式、Clippy、Ruff、严格类型、安装包默认值及全程与 ROI 统计通过。
- [特权程序](../tests/e2e/privileged_core.py)在无缓存与 L1 下通过 Spike 差分，OOO 的非对齐与原子、特权态、Sv39 分别比对 110、566、844 步。Sv39 覆盖年轻读观察旧页表项和年轻遍历提前更新访问位两种次序。

本轮未重跑 train 或进行 gem5 逐周期比对。Decode 反馈、设备退休和间接预测替换的边界见[模型说明](ooo_plan.md)。旧 OOO 快照须按[检查点契约](checkpoint.md)重新生成。

## 提交和代码入口

| 提交 | 已交付行为 | 优先阅读 |
| --- | --- | --- |
| `cc276e6` | P0、P1 及 P2.1-A 至 E。缓冲写、预测、统一 IQ 容量、ROB 到达、空槽反馈、物理寄存器回收及访存提交授权 | [反馈](../src/cpu/ooo/feedback.rs) · [LSQ](../src/cpu/ooo/lsq.rs) · [逐拍测试](../src/cpu/ooo/tests/feedback.rs) |
| `8e20111` | F、G。发射后等待执行，完成通知在退休选择后到达 | [IEW](../src/cpu/ooo/iew.rs) · [提交](../src/cpu/ooo/commit.rs) · [板级请求](../src/board/tests/access.rs) |
| `418cb91` | H。按宽度逆序回滚，已驻留的错误路径项保留到 ROB 队头移除 | [冲刷](../src/cpu/ooo/recovery.rs) · [ROB 规则](ooo_plan.md#rob-冲刷与移除) |
| `e1ce5e1` | 修正执行拍重复计费，执行结果参与同拍写回和依赖唤醒 | [核心事件](../src/cpu/ooo.rs) · [阶段测试](../src/cpu/ooo/tests/timing.rs) |

### 修改时应保持的边界

- **预留、驻留和复用分开计时。** Rename 立即扣容量。ROB 到达前不计驻留，失效的驻留项仍占槽直到按序移除。真正释放后，Rename 还要等待反馈。不要把空槽反馈再计入占用直方图。详见[资源反馈](ooo_plan.md#重命名与资源反馈)。
- **执行、写回和退休分开验证。** 默认单拍 ALU 在第 N 拍发射，无争用时 N+1 写回并唤醒依赖项，N+2 拍末标记可提交，最早 N+3 退休。`minimal()` 的零延迟路径保留原阶段顺序。参见[延迟公式](ooo_plan.md#发射执行与退休)。
- **已退休的缓冲写继续排空。** 默认第 N 拍退休的写可立即前递，最早 N+2 发送，等待队首连续应答后释放 SQ。停止、反压与重试都要遵守[写回规则](ooo_plan.md#存储队列与写回)。
- **恢复点必须排空。** 已发射未执行、待写回、待标记完成、待移除、待反馈和迟到应答都要纳入检查。WFI 停钟边界单独验证，见[恢复契约](checkpoint.md)。

## P2.1 实测基线

使用冻结的 MicroBench `test`，关闭差分，零预热、一次测量。四组 ROI 均提交 711,905 条指令。表内为模拟 tick，不能用来比较宿主执行速度。

| 配置 | ROI ticks | 复现选项 |
| --- | ---: | --- |
| 默认八宽 | 383,121,000 | `--core out-of-order` |
| 单宽预设 | 836,719,000 | `--core ooo-minimal` |
| 执行延迟三拍 | 734,740,000 | 默认加 `--issue-to-execute-delay 3` |
| 小窗口压力 | 1,969,704,000 | 三拍配置再加 `--squash-width 1 --commit-width 1 --rob-entries 4 --issue-queue-entries 2 --store-queue-entries 1 --load-queue-entries 1 --physical-registers 36` |

默认 ROI IPC 为 1.85817。相对 A–E 工作树测量的 356,815,000 ticks 增加 7.37%。早期 F–H 工作树的 488,356,000 ticks 包含重复计费，不能作为最终基线。A–E 的 train 曾测得 120,418,160,000 ticks、316,163,296 条 ROI 指令，最终提交的补测见下节。

交接时重跑了干净的 `e1ce5e1`。默认 test 的 `configuration`、`workspace_sha256`、`native_sha256` 和完整 `result` 均与 `418cb91` 加最终写回修正的工作树报告一致。test ELF 的 SHA-256 为 `89489ac59c38941e520394efe40cf7354805f42a5046f03badabb6824356514e`。其余三组及以下验收记录来自提交前的最终实现。报告位于本地 `target/ooo-p21-final.NkMYzx/`，干净复验位于 `target/ooo-handover.9YtgrS/test.json`，均未纳入版本控制。

### P2.1 补测记录

在 `e1ce5e1` 上用同一默认八宽配置、零预热、一次测量、关闭差分复测。test 与交接时干净报告的 `configuration`、`workspace_sha256`、`native_sha256` 和完整 `result` 相同。train 的 ROI 为 124,690,824,000 ticks，提交 316,163,296 条，IPC 2.53558。train ELF SHA-256 为 `86c50a0b5a4ca80ce4dc152a5b418b38fbb4f32c20b6464d11b52191a412035a`。

两次运行和干净报告的原生绑定 SHA-256 均为 `a409341ff8f40a55f5c7d37f97694dd343cc167013ad74d62201877191b5c4f9`。[基准入口](../tools/benchmark.py)在运行结束时采集源码哈希。train 运行期间已开始修改七个 Rust 文件，因此此项为原生绑定基线，不能作为干净工作树报告。原始报告保存在本地 `target/ooo-p2-base.PpxHWf/`。

### 已有验收证据

- Rust 定向回归主组 251 项，另有 1 项独立测试。外部内存、DMA、定时器等 6 组共 83 项通过。格式、Clippy、Ruff、严格类型检查、独立 wheel 和公开基准工作流通过。
- [Spike 差分](../tools/build-spike-adapter.sh)在默认 test 比对 1,130,401 条指令，另同步 43 次 m5 操作和 734 次控制台操作。比对数覆盖全程，和 ROI 提交数口径不同。Sv39、特权态、非对齐访问在无缓存及 L1 配置下均通过。
- 十个 ROI 各取中点暂停并排空。新进程恢复后的暂停状态、立即重存字节和续跑完整结果均与同一排空点的原进程一致。每个点分别改动 `rename_to_rob_delay`、`iew_to_rename_delay`、`commit_to_rename_delay`、`commit_to_iew_delay`、`issue_to_execute_delay`、`iew_to_commit_delay`，共 60 次恢复均被拒绝。该十点实验使用临时脚本，仓库内的[板级恢复测试](../src/board/tests/checkpoint.rs)只覆盖其中部分场景。

## 复现与补测

在仓库根目录执行。以下命令使用新目录保留历次报告。[基准入口](../tools/run-benchmark.sh)会构建并安装 release 绑定。先核对 test，再运行 train，差分另跑。

```bash
mkdir -p target
out=$(mktemp -d target/ooo-verify.XXXXXX)
devenv shell -- just benchmark --core out-of-order --input test --warmups 0 --repeats 1 --output "$out/test.json"
devenv shell -- just benchmark --core out-of-order --input train --warmups 0 --repeats 1 --output "$out/train.json"
devenv shell -- bash tools/build-spike-adapter.sh
devenv shell -- just benchmark --core out-of-order --input test --difftest target/spike/adapter --warmups 0 --repeats 1 --output "$out/spike.json"
```

修改阶段逻辑后先跑定向回归。比较报告时核对版本、输入、ELF、配置与各 ROI 提交数。若发生变化，先定位首个分歧区间，再解释时序差异。

```bash
devenv shell -- cargo test --locked --all-features --lib -- cpu::ooo cpu::stores cpu::pipeline out_of_order wfi_beyond instruction_sync store_buffer cpu::predictor board::tests::checkpoint board::tests::arrays
devenv shell -- cargo fmt --all -- --check
devenv shell -- cargo clippy --locked --all-features --all-targets -- -D warnings
```

## P2 验收

| 范围 | 行为与证据 |
| --- | --- |
| P2.2 | [前端反压](ooo_plan.md#前端反压)、[直接目标纠偏和取指撤回](ooo_plan.md#直接跳转与取指撤回)、[非推测执行与设备写回](ooo_plan.md#非推测执行与设备写回)。[板级用例](../src/board/tests/access.rs)覆盖未受理撤回、已受理迟到响应、分段排空和恢复。 |
| P2.3 | [完成与写回顺序](ooo_plan.md#发射执行与退休)。[逐拍对照](../src/cpu/ooo/tests/timing.rs)覆盖同拍单拍与多拍结果、两条乘法竞争、分支到期和非流水资源占用。 |
| P2.4 | [依赖与重放](ooo_plan.md#访存依赖与就绪仲裁)。用有效地址检测违例，物理字节范围决定前递。`lsq_dep_check_shift` 默认 4，单宽预设为 0。 |
| P2.5 | [预测历史恢复](ooo_plan.md#tournament-方向预测)。覆盖跳到顺序地址、局部表别名和满返回栈撤销，保存前要求投机记录清空。 |
| P2.6 | [板级微基准](../src/board/tests/access.rs)和冻结 MicroBench 的独立安装包复测，结果如下。 |

### 板级时序对照

运行 `devenv shell -- cargo test --locked --all-features --lib out_of_order_timing_microbenchmarks`。指令 RAM 延迟 1 tick，数据 RAM 延迟 60 ticks，默认八宽，除单槽对照外 IQ 均为 64 项。表中取 `ooo.cycles`，包括启动及退出序列。每组还校验退出码、提交数、重定向数、IQ 满周期和排空状态。

| 改变的条件 | 对照周期 | 实验周期 | 观察 |
| --- | ---: | ---: | --- |
| 四条独立加法改成依赖链 | 15 | 18 | 同为 6 条提交，三次依赖各多一拍 |
| 后续三条加法改为依赖慢读结果 | 45 | 48 | 同为 6 条提交，慢读返回前无法执行依赖链 |
| 条件分支由不跳转改为跳过一条写寄存器指令 | 16 | 24 | 提交由 5 条减至 4 条，重定向由 0 次增至 1 次，退出码仍为 1 |
| 慢读与独立运算，IQ 从 64 项改成 1 项 | 45 | 59 | IQ 满 56 拍，其中部分与等待内存重叠 |

### 源码对照修复后的复验

2026-12-25，基于 `e1ce5e1` 的未提交工作树。修正了[强序读、设备写和屏障授权](ooo_plan.md#非推测执行与设备写回)、串行退休时非流水功能单元的占用，以及方向错误但下一 PC 正确时的历史恢复。普通 FENCE 保留独立计算，FENCE.I 等待同步。设备退出写也经过授权，上表已计入新增等待。

使用独立 release wheel、零预热、一次测量。默认 test 为 400,251,000 ROI ticks，IPC 1.77865。单宽、三拍和小窗口压力分别为 841,715,000、752,537,000 和 1,978,472,000 ticks。四组均提交 711,905 条 ROI 指令，十个区间的提交数逐项与修复前相同。Spike 全程比对 1,130,430 条通过，差分与默认 test 的 ROI ticks 一致。此次未重跑 train。

五份报告位于本地 `target/ooo-p2-corrected.2f5mDs/`，工作树源码哈希一致，原生绑定 SHA-256 为 `2264917e4f2e82c1f69dae69da31aff9ee4faa5fd850ce5ddaf47c217fdd81e4`。Rust 定向回归 356 项通过，包括[错误路径除法后的 WFI 排空和恢复](../src/board/tests/checkpoint.rs)。非对齐与原子、特权态和 Sv39 探针分别在无缓存和 L1 配置通过 Spike 差分。

### 冻结负载（修复前的历史记录）

2026-12-25，基于 `e1ce5e1` 的未提交工作树，使用独立 release wheel、零预热、一次测量。复现选项和 ELF 身份沿用上文。默认 test 的 10 个 ROI 提交数逐项与 P2.1 相同。下表的 Spike 比对数来自另一次开启差分的全程运行。

| 默认 test 测量点 | ROI ticks | ROI IPC | Spike 比对指令 |
| --- | ---: | ---: | ---: |
| P2.1 | 383,121,000 | 1.85817 | 1,130,401 |
| P2.2 | 403,395,000 | 1.76478 | 1,130,429 |
| P2.3 和 P2.4 地址粒度改动后，尚未计入原子派发清空修正 | 403,652,000 | 1.76366 | 1,130,431 |
| P2.6 | 400,270,000 | 1.77856 | 1,130,416 |

最终 test 比 P2.1 增加 17,149,000 ticks（4.48%），其中 ROI 3 增加 11,503,000 ticks。该差值包含多项时序变更，不能据此推断单项开销或 gem5 的周期差。Spike 通过，另同步 43 次 m5 和 734 次控制台操作。

另三组 test 的 ROI ticks 分别为单宽 841,715,000、三拍执行延迟 752,491,000、小窗口压力 1,978,495,000。三组的 10 个 ROI 各自提交数均与默认配置相同。

默认 train 关闭差分，ROI 共 128,027,672,000 ticks，提交 316,163,296 条，IPC 2.46949。相对 P2.1 增加 2.68% ticks，10 个 ROI 的提交数逐项相同。退出码 0，排空后未完成请求数为 0。

最终六份报告保存在本地 `target/ooo-p26.txv7H4/`，均未纳入版本控制。六份报告的 `workspace_sha256` 一致，原生绑定 SHA-256 均为 `f63e86baebb6ebf0304523744eaab51e45ac7787487469298fb294ae867a61db`。

[特权程序](../tests/e2e/privileged_core.py)在无缓存和 L1 下分别通过非对齐与原子、特权态、Sv39 对照，OOO 每组依次比对 110、566、844 步，包含页表读及原子更新期间的排空与跨进程恢复。Rust 定向回归 341 项、[异步协议](../tests/async_target_protocol.rs)和[内存事务](../tests/memory_transactions.rs)集成测试 56 项通过，另通过格式、Clippy、Ruff、严格类型、安装包默认值和边界检查。

### 证据边界

P2 按阶段事件和程序结果验收。若要量化与 gem5 的差距，可用相同二进制、时钟和内存配置对齐首个分歧拍，优先检查重定向传播和访存排序。当时本地仍在执行时撤销错误路径，按反馈延迟限制目标重取，且保留对未知地址较老读的顺序约束。
