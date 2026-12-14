# 详细内存下的宿主性能与流水线选型

[测量数据](../observations/host_2026-12-13.json.gz) · [基准入口](../workflows.md) · [PGO 环境与构建](../pgo.md) · [内存时序对照](dram-comparison.md)

## 事务追踪和响应校验回归

[配对报告](../observations/transaction-return-host.json.gz)比较 A `5a92283` 和 B `08d7d65`。覆盖逐跳尝试记录、Python 时间字段、目标响应校验和互连返回路径的合计影响。Apple M4，devenv 普通 Release，rustc 1.100.0，CPython 3.13.18。两版用独立的 Cargo 构建目录安装 wheel，按原生库和源文件 SHA-256 核对身份。

单核五级流水线搭配 L1、L2，关闭追踪，使用[冻结 ELF](../../tests/baselines/p2/microbench-test.elf)。按 ABBA 顺序重复两轮，每个版本依次测 NativeDram、FixedRam、Ramulator。每个后端独立进程运行[基准入口](../../tools/benchmark.py)，参数为 `--input test --warmups 1 --repeats 5` 和相应的 `--memory`。计时覆盖运行和结果解码，每格为 20 次正式样本中位数。变化按 B / A − 1 计算。

| 后端 | A 宿主 ms | B 宿主 ms | 宿主耗时变化 | A 进程 CPU ms | B 进程 CPU ms |
|---|---:|---:|---:|---:|---:|
| NativeDram | 528.92 | 521.23 | −1.45% | 518.36 | 518.10 |
| FixedRam | 510.82 | 510.45 | −0.07% | 506.34 | 502.89 |
| Ramulator | 663.30 | 662.27 | −0.16% | 653.12 | 653.35 |

每个后端的八份报告均核对 ELF、配置、运行预算、控制台、事件、ROI、分层统计和排空结果。两版逐项一致，ROI 均退休 711,905 条指令，排空后在途数为零。报告按后端保留一份共同字段和按运行顺序排列的计时样本。

按相邻进程的耗时中位数配对，NativeDram 和 FixedRam 各有一对变慢，Ramulator 四对都变快。三种后端的进程 CPU 时间总体中位数变化均小于 0.7%。短测未见稳定回退，无法据此判定持续加速或开启追踪时的成本。

## 原生 DRAM 队列调度

[配对样本](../observations/native-dram-queue.json)比较 `d517d35` 和 `0069f55`。后者直接遍历读写队列，并在读准入时复用片段列表完成前递筛选。测量覆盖两项改动的合计效果。

Apple M4，devenv 普通 Release，CPython 3.13.18。单个 Traffic 直连 1 MiB NativeDram，默认控制器，每秒 10¹² tick。请求编号 `i` 从 0 到 1023，时刻为 `i * 间隔`，地址为 `((i * 17) % 128) * 8192 + (i % 16) * 64`。每次传输 64 字节。编号为 4 的倍数时写入重复字节 `i % 256`，其余读取。

| 请求间隔（tick） | 拒收次数 | 原版 ms/次 | 优化后 ms/次 | 耗时降幅 |
|---:|---:|---:|---:|---:|
| 60,000 | 0 | 1.106 | 1.038 | 6.1% |
| 4,000 | 0 | 1.141 | 1.083 | 5.1% |
| 3,300 | 14,008 | 2.716 | 2.418 | 11.0% |

按旧、新、新、旧顺序运行两轮。每进程每档先打开跟踪核对完整结果，再关闭跟踪计时 11 批，每批调用六次 `machine.run`。舍弃前两批，计算每进程的批次中位数，再取进程间中位数。两版各档的事务、事件、分层统计和最终 tick 一致。拒收次数包含同一请求的重复拒收。该负载不含 CPU 和缓存，不能据此推算 Linux 加速比。

### 单核 MicroBench 复测

[端到端报告](../observations/native-dram-queue-am.json.gz)使用上述两个普通 Release 构建，A 为 `d517d35`，B 为 `0069f55`。单核五级流水线搭配 L1、L2 和 NativeDram，运行[冻结 ELF](../../tests/baselines/p2/microbench-test.elf)。按 ABBA 顺序重复两轮，每个进程用[基准入口](../../tools/benchmark.py)执行 `--memory native_dram --input test --warmups 1 --repeats 5`。计时覆盖运行和结果解码。

每版 20 次正式运行的宿主耗时中位数分别为 461.47 ms 和 458.50 ms，下降 0.64%。进程 CPU 时间中位数分别为 461.03 ms 和 458.13 ms，下降 0.63%。四组相邻配对中有一组变慢，差异小于进程间波动，无法确认稳定的端到端加速。

两版配置、控制台、自检、ROI 和分层统计一致。每次处理 7,794,463 个事件，计量结束于 tick 1,337,577,000，ROI 合计 711,905 条指令、765,001,000 tick。各轮均通过排空检查，该版本报告未单独记录排空结束 tick。

## 普通 Release 的事件分发与事务跟踪

[对照数据](../observations/release-dispatch.json.gz) 中的 `final` 比较 `534cb09` 和 `9b1e129`。Apple M4，devenv 普通 Release，五级核，冻结的 MicroBench test。每轮按 NativeDram、FixedRam、Ramulator 顺序运行[基准](../../tools/benchmark.py)，版本顺序 ABBA，每个进程预热一次、正式计时四次。下表为各版本八次宿主耗时中位数。各后端分别核对 ELF、时钟、配置、控制台、事件、ROI 与分层统计，结果一致，自检与排空通过。

| 后端 | 原版 | 优化后 | 耗时降幅 |
|---|---:|---:|---:|
| NativeDram | 510.3 ms | 478.1 ms | 6.3% |
| FixedRam | 494.6 ms | 470.7 ms | 4.8% |
| Ramulator | 629.6 ms | 611.4 ms | 2.9% |

其余组仅测 NativeDram。`r8b` 对比原版与 `3c05ef2`，`check10` 对比 `3c05ef2` 与最终版。`r9`、`r10`、`r10retry` 分别以 `3c05ef2` 为对照，测试事件携带缓存端口、事务保存端口的初版及其复测。`r10` 第三个进程中位耗时超过一秒，保留全部样本。各组独立计时，宿主负载有波动，短测不代表 train 的持续吞吐。

## PGO 下的事件分发与事务跟踪

[配对数据](../observations/pgo-dispatch.json.gz)中的 A 为 `534cb09`，B 为 `9b1e129`。两个提交在 Apple M4 上分别按[同一流程](../pgo.md)训练。三种后端的 test 和 DMA 参与训练，NativeDram 的 train 为同一程序的留出输入。两版独立训练后的比较衡量代码变更在 PGO 下的净收益。

按 ABBA 串行运行，每个版本先后测 NativeDram、FixedRam、Ramulator 的 test，每进程预热一次、计时六次。随后单独按 ABBA 跑 NativeDram 的 train，每进程一次，无预热。表中为各版本全部样本的中位数。

| 输入与后端 | A 宿主耗时 | B 宿主耗时 | 耗时降幅 | 进程 CPU 时间降幅 |
|---|---:|---:|---:|---:|
| train · NativeDram | 98.22 s | 94.92 s | 3.4% | 3.0% |
| test · NativeDram | 377.1 ms | 363.7 ms | 3.5% | 3.1% |
| test · FixedRam | 370.1 ms | 365.5 ms | 1.2% | 0.2% |
| test · Ramulator | 479.4 ms | 466.8 ms | 2.6% | 2.9% |

train 正反两对的宿主耗时分别下降 5.1% 和 1.5%。每版只有两个长测样本，幅度仍有不确定性。FixedRam 短测两对方向不同。各组的配置、ELF、控制台、tick、事件、ROI 与分层统计均与对应参考结果相同。四个采集和优化包的 DMA 仿真结果一致。

## 宿主耗时

Apple M4，Rust 1.100.0，LLVM 23.1.5。NativeDram 的冻结 MicroBench test，计时覆盖 `machine.run` 和结果解码。按 A、B、C、C、B、A 顺序，每个进程预热一次、正式运行四次。各版配置、输出、模拟 tick、事件和分层统计相同，客户机自检与排空通过。测量记录见归档 `end`，各版代码身份见 `commits`。

| 构建 | 版本 | 八次宿主耗时中位数 |
|---|---|---:|
| A 普通 release | `0862af4` | 633.9 ms |
| B 普通 release | `53bf504` | 543.4 ms |
| C devenv PGO | `1ca689a` | 337.6 ms |

B 比 A 缩短 14.3%，C 比 A 缩短 46.7%。test 参与 PGO 训练。独立输入 train 在 devenv PGO 下耗时 109.00 秒，配置和完整模拟结果与搜索基线一致，见 `managed_train`。长测每种构建仅一个样本，宿主耗时波动大，不用于估算稳定加速比。各轮的训练数据摘要、扩展摘要和 DMA 结果见 `pgo`。其中 `managed` 使用 devenv 的 pgo profile，`p1` 和 `final` 使用普通 devenv 加匹配的 Rust 官方 LLVM 工具。复测使用 [pgo profile](../pgo.md)。

## 热点和边界

- `sampling` 为两种详细后端各 4 秒、1 ms 间隔的主线程栈顶采样。事件循环和五级核推进在两组中均居前。采样与正式计时分开，内联影响符号归属。
- `pressure.p2` 对照 `0862af4` 与 `2285d50` 的[调度选择](../../src/memory/dram/scheduler.rs)。单个 Traffic 直连 16 MiB RAM，tick 0 提交 128 个 64 B 请求，起始地址为零。顺序读、128 KiB 步长读和每三次请求首个为写的顺序混合流量，ABBA 四个进程各 13 次，合并中位数分别下降 10.4%、8.4%、7.9%。事件、结束 tick、重试次数逐组相同。
- `pressure.p34` 覆盖相同流量下的 [Rust 接入层](../../src/memory/ramulator.rs)与[仲裁](../../src/memory/system/targets.rs)。对照 `2285d50` 和 `b2696f4`。数据漂移明显，不据此声称稳定提速。跨行读仍有 250,896 次重试。上游库和补丁未变，拒收后同址写仍可能被合并，不能把一次拒收当作全部请求都不能前进的依据。
- `short` 为 `b2696f4` 和 `53bf504` 的事件循环 ABBA 对照。NativeDram 和 Ramulator 在同一短输入下的中位耗时分别下降 27.9% 和 22.6%。与上表的基线、执行时段不同，百分比不能相加。
- [双核、DMA 与积压请求](../../tests/native_dram_system.rs)在 System 层核对交付、竞争、排空和分段恢复。[单核裸机 DMA](../../tests/e2e/dma.py)和[队列顺序](../../tests/queue_ordering.rs)分别验证真实设备装配及队列排序。未测多核 Linux 或缓存一致性。

## NativeDram 下的流水线参数

固定同一 PGO 扩展和 train ELF。归档 `search` 的键 `dN-sM` 对应[基准](../../tools/benchmark.py)参数 `--memory native_dram --input train --fetch-depth N --store-capacity M --warmups 0 --repeats 1`。独立进程并行搜索，只比较十个计量区间的模拟 tick。七组的逐项提交量相同，总计 316,163,296 条。其余参数取[均衡配置](../p5_balanced_results.md)。

| 取指深度 | 写缓冲容量 | 模拟 ms |
|---:|---:|---:|
| 2 | 32 | 335.802684 |
| 1 | 32 | 335.793082 |
| 4 | 32 | 335.798773 |
| 2 | 4 | 336.407834 |
| 2 | 16 | 335.975661 |
| 4 | 16 | 335.981003 |
| 2 | 64 | 335.775855 |

在所测组合中，容量翻倍到 64 的总时间收益仅 0.008%。保留默认 2/32。容量 4 的总时间只增加 0.18%，但 15pz 增加 3.55%。本次聚焦取指和写缓冲，未重新搜索预测器或缓存参数。归档 `replay` 在优化后的实现上重放默认与最低 tick 组合，两组均与搜索时对应的完整结果一致。
