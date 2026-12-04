# Microbenchmark 选型调研

调研日期：2026-11-28。本文记录来源核对与接入建议，尚未移植或运行这些程序。AM 源码固定在 `NJU-ProjectN/am-kernels@9c433f7cf4b4e05d09543bf7e269b23502d1b2b6`；ysyx 引用为 v23.06 官方在线讲义，页面可能更新。

## ysyx 实际提到什么

用户记忆中的程序很可能是 **AM MicroBench**：它本身是一套含十个子项的裸机基准。ysyx B3 明确选择它，说明模拟器可用 `ref`、RTL 仿真可用 `train`，后文未指定时默认 `train`。同一页有“CoreMark和Dhrystone不是好的benchmark”一节，理由是合成程序的应用代表性有限。因此不能把“仓库包含 CoreMark、Dhrystone”说成“ysyx 推荐用它们衡量整体性能”。[1]

另一类是 `tests/cpu-tests`：ysyx C4 从 `dummy` 开始用它验证指令和运行时；源码含 `add`、`bit`、`load-store`、`shift`、排序等小程序。它适合功能回归，不是微结构性能套件；其中 `wrong.c` 故意返回 1，不能要求所有文件都成功退出。[2][3]

AM 专有名称 `microbench` 与本项目为依赖、缓存、分支等行为编写的定向 microbenchmarks 也要区分。后者的计划见 [P2 §8.3](p2_plan.md)，用于解释某项模型变化；AM 套件用于观察较完整算法的行为。

具体实施决策已收敛到 [AM benchmark 实施计划](am_benchmark_plan.md)：BareMetal + SimpleUart 输出子集 + 最小 m5ops，配套同一 ELF 的交互式 Spike 差分。本文保留来源与选型依据，实施范围及验收以该计划为准。

## AM MicroBench 的实际规模

下表直接摘自固定版本的 `benchmark.h`；`size` 是各算法自己的输入参数，不能统一解释为字节数。堆限额不包含代码、静态数据和栈。[4]

| 子项 | 工作内容 | test size | test 堆限额 |
| --- | --- | ---: | ---: |
| qsort | 随机整数快速排序 | 100 | 1 KiB |
| queen | 位运算 n 皇后 | 8 | 0 |
| bf | Brainf**k 解释器 | 2 | 32 KiB |
| fib | 矩阵求解广义 Fibonacci | 2 | 1 KiB |
| sieve | Eratosthenes 素数筛 | 100 | 1 KiB |
| 15pz | A* 解十五数码 | 0 | 1 KiB |
| dinic | 二分图最大流 | 10 | 8 KiB |
| lzip | 数据压缩 | 128 | 128 KiB |
| ssort | Skew 后缀排序 | 100 | 4 KiB |
| md5 | 随机字符串 MD5 | 100 | 1 KiB |

上游 README 给出的全套动态指令数约为 `test` 300K、`train` 60M、`ref` 2B、`huge` 50B。这些是上游估计，不是本项目 RV64I 编译结果的预算保证。`test` 用于正确性；`train` 计时但不计总分；`ref` 和 `huge` 计时计分；空 `mainargs` 默认选择 `ref`，接入时必须显式选小规模。[5]

运行器要求 TRM/IOE 接口、`putch`、初始化的 `heap`；`AM_TIMER_UPTIME` 可返回 0 以进行功能验证，但此时不能得到有效性能时间。每个子项分为 `prepare/run/validate`，只给 `run` 计时，逐项复用堆。内存不足会 **Ignored**，而最终仍可能输出 **PASS**，因此验收必须同时记录实际运行和跳过的子项。[5][6]

## 与本项目现状的差距

- 当前 [构建脚本](../workloads/build.sh) 使用 RV64I/LP64、`-nostdlib -nodefaultlibs`；[链接脚本](../workloads/link.ld) 只有 4 KiB RAM；[启动代码](../workloads/start.S) 调用 `workload_main` 后向 `0x100000` 写退出码。这不是 AM 的现成运行时。AM 程序接入需要启动/入口、退出、自检失败、库函数及必要 IOE 的适配。
- [Spike 工具](../tools/spike_trace.py) 也固定 4 KiB RAM，默认只允许 512 条指令。扩大工作负载时应同步模型、ELF 链接布局和参考工具的内存与执行预算；仅调整链接脚本不够。完整 `test` 的最大单项堆限额已达 128 KiB，不能假定现有 RAM 放得下。
- C 源码出现乘除运算不必然要求硬件 M 扩展，但 RV64I 编译可能生成软件辅助函数；当前禁用默认库，必须检查链接依赖及辅助函数自身 ISA。最终以 ELF 属性、反汇编和运行验证确认，不能直接套用 ysyx 的 RV32E/RV32IM 构建。`15pz/dinic/ssort` 含 C++ 源码，完整套件 Makefile 会纳入 `.cc` 文件，需额外核对构建和运行时依赖。[2][4][7]
- CoreMark 的 AM 移植默认 1000 次迭代、静态数据区 2000 字节、关闭浮点，使用 AM 计时；这不代表整个镜像能放入 4 KiB。Dhrystone 默认 500000 次迭代，仅 `int Arr_2_Glob[50][50]` 在本项目 ABI 下就需 10000 字节。两者都不适合作为当前最先接入的工作负载。[8][9]

## 建议接入顺序（设计建议，尚未验证）

1. **先完成 P2 定向探针和少量 cpu-tests 适配。** 为依赖、分支、数据复用等行为保留小而可解释的输入；从无需大数组和额外运行时的功能测试开始。保留 Spike 功能比对，用小型定向测试验证关键不变量；不要求手算完整 benchmark 的周期数。
2. **再接入 AM MicroBench 的少量 test 子项。** 优先考虑 `queen`、`qsort`、`sieve`、`md5`，先验证构建、内存占用、结果校验和执行预算。这只是候选顺序，不是它们已能放进 4 KiB 的承诺。保留上游输入与校验；若抽取或缩小输入，明确标注为改编负载。
3. **资源和运行时完善后运行完整 test，再选 train。** `ref/huge` 暂不作为默认 CI。完整接入前处理 C++ 依赖和第三方授权；预设预计子项数，禁止用忽略部分测试后的 PASS 代替全套通过。
4. **CoreMark/Dhrystone 作为可选兼容负载。** 有明确比较需求再添加，避免把其单一分数作为模型正确性或一般应用性能结论。

性能数据应自动采集：固定二进制、输入、编译参数和模型配置，记录提交指令数、模拟时间/周期定义、缓存/停顿等统计及结果校验，对比不同配置。经验基线用于回归，不是时序真值；Spike 验证功能，也不提供本模型的周期真值。只在定义了 tick 与时钟频率的关系后换算模拟秒数，不把宿主运行耗时作为被模拟 CPU 的性能。移植改变运行时、ISA 或计时方式后，不能宣称与上游分数直接等价。[1][5]

## 来源与复用边界

`am-kernels` 顶层为 MIT 许可，但不能覆盖所有第三方内容：`lzip/quicklz.c` 明示 GPL 1/2/3 或商业许可；AM 中旧版 CoreMark 文件有单独的 EEMBC 许可声明，README 另列正式成绩的运行/报告要求（包括至少 10 秒）。如后续采用 CoreMark，应从官方完整发行版本核对许可和规则，不把旧 AM 副本一概按 MIT 导入。官方当前仓库的 `LICENSE.md` 还包含 CoreMark acceptable-use agreement。[10][11][12]

[1]: https://ysyx.oscc.cc/docs/2306/basic/1.9.html
[2]: https://ysyx.oscc.cc/docs/2306/basic/1.4.html
[3]: https://github.com/NJU-ProjectN/am-kernels/tree/9c433f7cf4b4e05d09543bf7e269b23502d1b2b6/tests/cpu-tests
[4]: https://github.com/NJU-ProjectN/am-kernels/blob/9c433f7cf4b4e05d09543bf7e269b23502d1b2b6/benchmarks/microbench/include/benchmark.h
[5]: https://github.com/NJU-ProjectN/am-kernels/blob/9c433f7cf4b4e05d09543bf7e269b23502d1b2b6/benchmarks/microbench/README.md
[6]: https://github.com/NJU-ProjectN/am-kernels/blob/9c433f7cf4b4e05d09543bf7e269b23502d1b2b6/benchmarks/microbench/src/bench.c
[7]: https://github.com/NJU-ProjectN/am-kernels/blob/9c433f7cf4b4e05d09543bf7e269b23502d1b2b6/benchmarks/microbench/Makefile
[8]: https://github.com/NJU-ProjectN/am-kernels/tree/9c433f7cf4b4e05d09543bf7e269b23502d1b2b6/benchmarks/coremark
[9]: https://github.com/NJU-ProjectN/am-kernels/blob/9c433f7cf4b4e05d09543bf7e269b23502d1b2b6/benchmarks/dhrystone/dry.c
[10]: https://github.com/NJU-ProjectN/am-kernels/blob/9c433f7cf4b4e05d09543bf7e269b23502d1b2b6/LICENSE
[11]: https://github.com/NJU-ProjectN/am-kernels/blob/9c433f7cf4b4e05d09543bf7e269b23502d1b2b6/benchmarks/microbench/src/lzip/quicklz.c
[12]: https://github.com/eembc/coremark/blob/1f483d5b8316753a742cbf5590caf5bd0a4e4777/LICENSE.md

## AM 运行时如何接入：打印、计时与 gem5 的区别

以下补充核对 `abstract-machine@068dc8cc150c63388fc5f457ff7b7dd70c5dd0f5` 和本地 gem5 `9d368896ce119c17e1289dcbb18f33624724b843`，仍是接入设计，未实现。

**AM 定义接口，平台决定怎么做。** `putch` 并不规定必须实现某一种 UART；同一版本已有以下不同实现：[13]

| AM 平台 | `putch` | `halt` |
| --- | --- | --- |
| NEMU | 向 `SERIAL_PORT` 输出字节 | RISC-V 路径使用 `ebreak` 和 `a0` 退出码 |
| Spike | HTIF console | HTIF poweroff |
| native | 宿主 `putchar` | 平台退出函数 |
| NPC 模板 | 空函数 | 无限循环，等待实现 |

NEMU 的 `_trm_init` 设置调用链 `main(mainargs) → halt(ret)`，`heap` 是链接符号到平台内存末端的区域；它们也需要按本项目内存布局适配。特别是此 AM 版本的裸机 `klib` 中 `printf/sprintf` 等函数仍是 `panic("Not implemented")`，NEMU uptime 模板返回 0，不能认为克隆仓库后串口、格式化和计时已全部可用。[13][14]

**gem5 也没有唯一的“打印机制”。** 选用 SE 或 FS，以及具体板卡和 guest 软件，会改变输出路径：

- SE 的 `writeFunc` 从 guest 地址空间拷贝缓冲区，映射文件描述符，再调用宿主 `write/fsync`；这条路径没有执行 guest 内核的串口驱动，不能把它当作真实 UART 的耗时模型。[15]
- 使用 UART8250 的系统可通过 guest MMIO 写发送寄存器，模型返回 `pioDelay` 并把字符交给 `Terminal::writeData`。这只是 gem5 的一种设备模型；地址、连接和延迟仍由平台配置决定，FS 也不等于所有输出都经过同一种 UART。[16]
- gem5 的 `workbegin/workend` 是显式工作区标记，可按配置产生退出事件；Python 可在事件处理处重置或输出统计，也可用 `m5_reset_stats/m5_dump_stats` 对应的伪指令。边界和动作需要明确配置，不能假定每个 `workbegin` 都自动清空全部统计。[17]

**建议为 gem5-rs 定义一个最小 AM 平台适配层**，保留现有 RV64I 裸机方向；运行 MicroBench 不必先增加 Linux、SE syscall 或完整 UART。

| 接口 | 建议契约 |
| --- | --- |
| 启动与参数 | 初始化栈/数据，调用 `main(mainargs)`；配置显式选择 `test`，记录链接布局与参数 |
| `heap` | 提供与模型 RAM 一致、独立于栈的边界；运行前报告每项是否满足限额 |
| 格式化与 `putch` | 提供所需 klib 格式化函数；`putch` 写专用、不可缓存的 console MMIO，宿主先收集字节、结束后显示 |
| `halt(code)` | AM 平台映射 `m5_exit(0)` / `m5_fail(0, code)`；原纯 RV64I 基线保留 Exit MMIO |
| `ioe_init` / uptime | 只提供实际需要的接口；选定方案通过 `m5_rpns` 读模拟时间，不以零值代替实现 |
| ROI 与统计 | 给每个子项的 `run` 加开始/结束标记，按明确的提交或设备完成边界取统计快照，并记录标记自身开销 |

console 是测试输出端点，不宣称 UART 波特率、FIFO 或中断行为。guest 的格式化指令、字节写及配置的 MMIO 延迟仍参与仿真；宿主终端刷新造成的墙钟耗时不应回灌模拟 tick。是否显示收集到的文本应只改变宿主展示，不改变 guest 执行；若直接删掉 guest `printf`，则属于另一份二进制/实验配置。

`AM_TIMER_UPTIME.us` 应来自模拟 tick 与显式频率换算，不使用宿主 `gettimeofday`。短区域可能不足一微秒，因此性能报告保留原始 tick；若软件要分多次读取 64 位时间值，定义原子读取或快照锁存协议，避免高低字拼接跨越计数更新。不能仅照抄其他平台的时钟地址与换算常数。

MicroBench 的实际边界是 `prepare → 读时间 → run → 读时间 → validate`；运行器的标题、逐项状态和结果打印位于这段计时之外，最终 `Total time` 则覆盖循环内准备、校验和输出等开销。两次采样之间仍包括包装函数/计时路径的部分开销，不能称为纯算法指令数。[6]

因此建议同时报告每项 ROI 和端到端统计。ROI 外的输出与准备仍可能改变缓存、预测器和未完成请求状态，重置计数器不等于清空这些状态；先采用并记录“保持运行时自然状态”的策略。如另做冷缓存实验，应作为独立配置，不把清空模型状态混进默认 ROI。结果验证不移除，打印不充当唯一通过判据。

当前 P2 没有通用设备框架；上述简易 console、计时端点和 ROI 控制若采用，都是需要明确加入计划的范围。可先做功能适配和宿主侧端到端统计，再决定是否增加 guest 计时/ROI，不为打印提前实现完整 UART。新增 Python 装配接口仍使用具名配置、方向端口和有类型结果。

[13]: https://github.com/NJU-ProjectN/abstract-machine/tree/068dc8cc150c63388fc5f457ff7b7dd70c5dd0f5/am/src
[14]: https://github.com/NJU-ProjectN/abstract-machine/blob/068dc8cc150c63388fc5f457ff7b7dd70c5dd0f5/klib/src/stdio.c
[15]: https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/sim/syscall_emul.hh
[16]: https://github.com/gem5/gem5/tree/9d368896ce119c17e1289dcbb18f33624724b843/src/dev/serial
[17]: https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/sim/pseudo_inst.cc

## 从 gem5 源码推导的推荐方案

本节修订前面的通用接入建议：不把“先实际运行 gem5”作为设计的前置条件，也不将自定义 console、timer、ROI MMIO 一并作为默认选择。以下基于同一 gem5 commit 的源码，尚未实现或完成跨模拟器运行验证。

源码提供了三类独立机制：

- `RiscvBareMetal` 装载镜像并从 ELF 入口复位，可选 semihosting；不需要启动 Linux。平台初始化与 CPU 微架构是不同职责。[18]
- `SimpleUart` 已经是一个简化字符设备：配置地址范围、字节序与 PIO 延迟，写入值的低 8 位交给 SerialDevice；EOT 退出是可关闭的选项。不必先实现 UART8250 全套寄存器、FIFO 和中断。[19]
- m5ops 是独立的模拟器控制机制。RISC-V 指令形式编码为 `0x7b | (func << 25)`，通过通用分发处理模拟时间、退出及工作区事件；译码标记为 `IsNonSpeculative`、`IsSerializeAfter`。[20]

推荐 gem5-rs 的 AM 实验平台组合为 **BareMetal workload + SimpleUart 兼容输出子集 + 最小 m5ops 控制子集**：

| AM/实验需求 | 建议映射 |
| --- | --- |
| 启动、heap、mainargs | AM 启动与链接布局；模拟器 Workload 负责装载和初态 |
| `putch` | byte store 到配置的 SimpleUart 输出地址；禁用 EOT 自动退出 |
| `halt(0)` / `halt(nonzero)` | `m5_exit(0)` / `m5_fail(0, code)`，固定零延迟子集 |
| `AM_TIMER_UPTIME` | `m5_rpns()` 取得模拟纳秒，再换算微秒；报告同时保留原始 tick |
| 子项 ROI | `m5_work_begin/end` 携带子项 ID，实验控制器在明确边界采集快照；不假定标记自动 reset/dump |

`rpns` 在源码中返回 `curTick() / sim_clock::as_int::ns`；exit/fail 的 delay 参数以 ns 换算调度，不能把其单位当成 tick。P2 初次只支持零延迟退出，不承诺完整 libm5。workbegin/end、resetstats、dumpstats 是不同操作。[17]

这是显式启用的实验平台扩展，不是纯 RV64I。纯 RV64I 基线默认仍将这些自定义编码视为不支持，保留原有 Exit 工作负载。共享 ISA 解码产生有类型的服务意图，CPU 在不可推测的执行边界调用实验控制器；时间、退出和 ROI 不进入缓存/互连的普通数据事务。串行化边界及标记是否计入统计须另作定向测试；`IsSerializeAfter` 不能简单解释成自动排空所有缓存和内存请求。

选择此组合的原因是：输出沿正常访存路径传递一个字符值，最小 m5ops 通过寄存器传参与返回，不需要服务端沿 guest 指针读取字符串或参数块。它复用 gem5 已有机制，同时把设备行为与实验控制分开。

**semihosting 仍是可行的后续 adapter，不要求先实现它。** gem5 识别 `slli x0,x0,31; ebreak; srai x0,x0,7` 魔术序列，在配置启用且调用有效时才提供服务，普通 EBREAK 仍是 breakpoint。`SYS_WRITEC` 会功能读取 guest 内存；若后续采用该 ABI，必须补齐运行时访问对脏缓存的一致视图，不能只读 backing RAM。m5ops 的地址触发形式也存在，但 gem5 通过 TLB 的 local accessor 拦截并设置严格顺序，并非一个普通 MMIO target；不能只照抄地址就声称时序兼容。[21][22]

尚需验证的具体差异：gem5 的 SimpleTimingPort 在收到请求时调用设备处理，再按返回延迟调度响应。因此字符产生时刻与响应时刻不同；gem5-rs 必须明确采用相同的接收副作用规则，或记录差异，不能只配置相同 `pio_latency` 就宣称完全一致。拒收仍不得重复输出。[23]

当前离线 Spike 参考工具不自动支持这些 m5 指令和 console 地址。选定方案新增固定版本 Spike 独立参考进程，加载与 DUT 相同的 ELF：普通指令逐条比较，成功完成的白名单平台操作跳过参考执行，并同步 DUT 提交后的全部 GPR 和 next PC；服务语义由独立测试覆盖。协议、边界和阶段见 [实施计划 §8–9](am_benchmark_plan.md#8-spike-参考进程与-difftest)。该能力尚未实现；与 gem5 共用 ELF 也仍是待验证目标。

[18]: https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/arch/riscv/bare_metal/fs_workload.cc
[19]: https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/dev/serial/simple.cc
[20]: https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/arch/riscv/isa/formats/m5ops.isa
[21]: https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/arch/riscv/semihosting.cc
[22]: https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/arch/riscv/tlb.cc
[23]: https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/tport.cc
