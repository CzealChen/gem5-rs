# 宿主执行提速：一手来源与适用边界

核验日期：2026-12-04。范围是保持既有模型周期、事件顺序和可见结果的宿主优化研究；下述外部先例不构成本项目的加速证明，也不授权改变模拟模型。评估入口以主研究报告为准；使用 MicroBench 的固定 ELF、输入规模和固定模型配置，`test` 与 `train` 分别报告，不能从其中一种外推另一种。Linux 启动不作为本轮性能证据。

本项目语义和实现只链接其唯一来源：[事件队列及顺序测试](../../src/sim.rs)、[事务系统](../../src/memory/system.rs)、[装配图](../../src/board/graph.rs)、[流水线](../../src/cpu/pipeline.rs)、[指令同步](../../src/memory/system/instructions.rs)、[Sv39](../../src/machine/sv39.rs)、[MicroBench](../microbenchmarks.md)。以下“事实”来自已打开的一手材料；“适用假设”需要本项目实验验证。

## 1. Verilator：把模型编译为宿主程序

来源：[官方 Overview](https://verilator.org/guide/latest/overview.html)。读取的是 `latest` 页面，未取得固定版本；它证明机制存在，不用于复现任何速度数字。

**已核实事实：** Verilator 将 Verilog/SystemVerilog 设计编译为 C++/SystemC 模型，再与运行库和用户包装程序一起经 C++ 编译器产生仿真可执行文件。官方明确将其描述为编译器；支持生成多线程模型。

**适用假设：** 可以研究把 Python 装配所得静态结构降低为紧凑执行计划，进一步为固定拓扑、组件类型和配置生成专门执行代码。这为“将不变的结构工作提前完成”提供直接工程先例。应让同一装配与模型语义生成执行形式，避免维护第二套 CPU/cache 行为。

**边界：** HDL 模型编译不证明本项目可安全融合事件或提前提交指令。此来源也未证明特定静态调度算法适合本项目，更不能借用 Verilator 的速度宣传预测收益。必须单独核验当前装配过程已完成的工作，防止把已有预计算重复列为优化。

## 2. QEMU TCG：精确退出与状态恢复，不等于周期精确

来源：[官方 TCG Instruction Counting](https://www.qemu.org/docs/master/devel/tcg-icount.html)、[TCG Translator Internals](https://www.qemu.org/docs/master/devel/tcg.html)。`master` 页面本次显示 QEMU **11.1.93**；链接会变化，本文不将其称为稳定发布版。

**已核实事实：**

- `icount` 文档明确表示它不是 cycle-accurate emulation。计数可以换算为固定每指令纳秒数，也可以动态调整；这不是微架构时延模型。
- TCG 按下一个 timer 的预算限制 translation block；超预算时重新生成恰好满足剩余指令数的块。
- MMIO 可能在任意 load/store 时出现。相关路径恢复未执行指令预算，重新生成当前 PC 的单指令块并退出 CPU 循环；存在 delay slot 时可能为两条。其他影响时钟的 I/O 操作也需要块边界。
- translator 文档说明翻译代码失效及解除直接块链接，并通过宿主 PC 到目标 PC 的映射和逐指令状态信息恢复异常点。

**适用假设：** JIT 可以专门化已有模型的状态转移、译码结果和纯计算，但必须保留模型的访存发出、响应、流水推进、异常和事件交互边界。可借鉴的是受预算控制的退出、失效与状态恢复机制；不能用 `icount` 的指令预算代替本项目的周期/事件约束。

**边界：** “最终寄存器一致”不足以证明时序一致。缓存、错误路径请求、背压、同 tick 事件、MMIO、计时器及中断均可能观察到块内行为。代码缓存还必须服从本项目取指可见性和 `FENCE.I`，并区分地址翻译/权限上下文；不能直接复制 QEMU 的缓存失效规则。对整个 guest basic block 一次运行后补周期，不具备由这些来源支持的等价性依据。

## 3. gem5：事件顺序与并行前视约束

来源：官方 Doxygen 本次显示 **gem5 v25.0.0.1**：[eventq.hh](https://doxygen.gem5.org/release/current/eventq_8hh_source.html)、[eventq.cc](https://doxygen.gem5.org/release/current/eventq_8cc_source.html)、[EventQueue 类说明](https://doxygen.gem5.org/release/current/classgem5_1_1EventQueue.html)、[simulate.cc](https://doxygen.gem5.org/release/current/simulate_8cc_source.html)。这是 `release/current` 文档快照标识，不是永久链接；固定 tag 的 GitHub/Googlesource 访问未成功，未将其列为已核验材料。

**已核实事实：**

- `eventq.hh` 的优先级定义区分同周期 CPU tick、统计、退出等事件。相同 tick/priority 的 bin 内采用 **LIFO**；`eventq.cc::Event::insertBefore` 将新事件插到 bin 栈顶。
- `EventQueue` 文档说明，确定性的跨队列异步事件在每个 simulation quantum 结束时合入队列，因而必须至少安排到一个 quantum 之后，否则可能合入“过去”的事件。
- `simulate.cc` 在多事件队列模式要求非零 `simQuantum` 并安排 `GlobalSyncEvent`。文档同时警告，临时迁移并锁定其他队列可以导致非确定性，只适合允许这种行为的场景。

**适用假设：** 队列替换、同 tick 批处理或组件融合必须保留本项目自己的完整顺序键与停止边界。并行分区需要从模型通信路径证明安全前视距离：未来一个窗口内，其他分区不可能发送更早影响本分区状态的事件，才可独立推进。

**边界：** gem5 的 LIFO 不能取代[本项目队列的 FIFO tie 测试](../../src/sim.rs)。不能把“与 gem5 一致”当作改变现有顺序的授权。缓存命中、同 tick 回调或紧密 CPU/cache 交互可能使有效前视很短；线程数不证明加速，不能为了扩大 quantum 而增加模拟延迟。gem5 的并行机制证明的是受约束的实现方式，不证明本项目当前拓扑有足够并行性。

## 4. slotmap：稳定、带代际的存储键

固定版本来源：[slotmap 1.0.7 官方 crate 文档](https://docs.rs/slotmap/1.0.7/slotmap/)。这里只评估已核验版本的机制，不表示应锁定该旧版本。

**已核实事实：**

- `SlotMap` 以内部 `Vec` 的 slot/version 实现插入、访问、删除 O(1)，删除后可复用存储；键与当前 slot 的 version 比较用于拒绝旧引用。
- `new_key_type!` 支持不同领域的键类型。`SecondaryMap` 可以用同一主键关联额外数据。
- `DenseSlotMap` 使值紧凑存储、改善遍历，但随机访问多一次间接寻址。普通 `SlotMap` 的遍历会扫过空 slot，不能把所有变体视为同一性能特征。
- 文档明确指出：同一个 slot 经 **2³¹ 次删除/插入**后 version 会回绕，旧键有可能重新匹配；内存安全不等于永不发生逻辑 ABA。将同一键类型用于不同 map 也不能自动检测误用。

**适用假设：** 对反复创建/删除且由事件引用的事务对象，可评估成熟 generational arena 替换基于有序树的对象查找。稳定拓扑索引与动态生命周期句柄应分别建模，不能给所有对象机械套用代际机制。

**边界：** 存储键不应兼任确定性排序或对外观察的事务序号。任何依赖 `BTreeMap` 遍历顺序的仲裁路径必须明确保留排序语义。需要定义取消、迟到事件和释放时机，证明旧键不会存活到代际回绕；不能仅以“不太可能”充当长期正确性证明。O(1) 复杂度不证明完整模拟器 wall time 改善。

## 5. generational-arena：独立成熟库对照

固定版本来源：[generational-arena 0.2.9 官方 crate 文档](https://docs.rs/generational-arena/0.2.9/generational_arena/)。

**已核实事实：** 官方将其定位为支持动态删除的 arena，使用 index/generation 对避免简单 `Vec<Option<T>>` 重用槽位的 ABA；文档列出零 `unsafe`、quickcheck 测试及 `no_std` 支持。

**适用假设：** 可与 slotmap 对照 API、键领域封装、内存布局、遍历及本项目生命周期要求，选现成库而非再写一套通用 arena。

**边界：** 本次仅核验 crate 概览，未逐项审计其代际溢出实现，不能宣称它天然解决任意时长运行的回绕问题。库之间的选择需要实际事务 churn/峰值在途规模和查找/遍历比例，不能从功能介绍决定胜者。

## 证据如何进入后续评估

上述来源支持三条研究路径：结构专门化、精确边界下的编译执行、减少动态对象管理开销；并行推进额外依赖可证明的前视。它们没有提供本项目的瓶颈占比或速度上界。

用同一 MicroBench ELF、输入、有效配置和构建条件分别验证：宿主时间/分配等性能指标，以及 guest 结果、模拟 tick、事务/缓存/流水线计数和确定性事件顺序。对 JIT、事件融合与并行机制，还需有 MMIO、中断、异常、代码可见性及同 tick 交互的定向等价性证据；MicroBench 自检不能替代这些证明。主研究报告负责记录实际测量与优先级，本页只保留外部机制及其适用限制。
