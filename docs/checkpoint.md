# 单核 checkpoint 验收契约

[文档索引](README.md) · [运行与验证](workflows.md#暂停与继续) · [后续路线](next_plan.md)

目标是从同一个已排空边界分别原地继续和在新进程恢复，对照后续提交、控制台、设备副作用、最终 tick、事件数与分层统计。恢复必须读取保存的状态，禁止从程序开头重放。配置快照和[进程内暂停](workflows.md#暂停与继续)不能证明整机恢复。

## 已验证范围

P5 的[整机格式](../src/board/checkpoint.rs)为 v2，保存各输出端口和后续跳的累计计数以及进行中的 ROI 起点。[恢复](../src/memory/system/checkpoint.rs)核对端口集合与排空守恒。v1 缺少这些计数，加载时返回 `unsupported checkpoint format`。跨进程恢复要求保存者与恢复者使用相同格式。

OOO 只保存已退休的预测历史。保存前[投机撤销队列](../src/cpu/predictor/speculation.rs)必须为空，全局历史必须与退休历史相同。恢复时从空撤销队列开始。配置核对包括 `lsq_dep_check_shift`，不同粒度的模型不能互相恢复。恢复边界还要求冲刷反馈和已撤销请求排空。三条反向反馈延迟参与配置匹配。多路 [Store Set](../src/cpu/ooo/store_set.rs) 保存插入时刻。缺少时刻的旧表项按原替换游标顺序淘汰，新表项按插入时刻和路号决定顺序。此兼容性只覆盖表项格式。

保存前，[访存依赖单元](../src/cpu/ooo/mem_dep.rs)的屏障、等待者和在途写必须排空。恢复时校验 SSIT 表形状、替换游标、SSID 范围及清表周期，拒绝带有待发射写的快照。旧快照可能在 LFST 里残留早已发射的写序号。恢复到排空边界时清空 LFST，保留 SSIT 训练数据和清表计数，避免新指令复用旧序号后等待自身。见[恢复后重新派发](../src/cpu/ooo/tests.rs)。

[OOO 恢复](../src/cpu/ooo.rs)在替换架构状态前核验预测器种类、表容量、历史掩码和返回栈容量。[预测器](../src/cpu/predictor/mod.rs)检查历史范围及 Tournament 表项。旧版 Tournament 快照缺少局部历史表，恢复会失败。使用当前构建重新生成快照可保留完整训练状态。 OOO 还保存[间接预测器](../src/cpu/predictor/indirect.rs)的表项、历史、路径和替换状态。缺少这些状态的旧 OOO 快照需要重新生成。

[有限容量互连验收](../src/board/tests/checkpoint.rs)在连续执行和逐个排空点恢复时比较完整报告。请求和响应均已交付时，发送端口仍可能占用到下一个时钟边沿。测试在 tick 26 保存，恢复后保留响应端口到 tick 39 的占用。[互连](../src/memory/fabric.rs)按配置检查端口、仲裁游标、峰值占用和收发计数，响应数据必须在保存时交付完毕。[目标仲裁](../src/memory/system/checkpoint.rs)拒绝越界的轮转游标。

开启带宽模型后，最后一次获准进入互连的输入端口必须有响应记录。若请求方向从未携带数据，发送层在排空后最多还会占用一个周期。[路由故障](../src/board/tests/bandwidth.rs)可能提前返回并丢弃写入数据，写请求已预留的带宽可以继续占用，因此不能把这一时间上界用于所有写入。

[阻塞核恢复](../src/cpu.rs)在替换 CPU 状态前核对时钟周期和执行阶段。恢复失败后原 CPU 应能按原时钟继续执行已取回的指令。阻塞核存档包含时钟周期，缺少该字段的旧构建存档无法恢复。

乱序核在[阶段等待、陷入等待、写应答和指令同步](../src/board/tests/access.rs)期间拒绝保存。已接收工作在排空期间继续推进，等待状态随排空结束，时序配置和累计计数保留。改变时钟后恢复必须失败。带延迟的 OOO 也参加 [Sv39 跨进程验收](../tests/e2e/privileged_core.py)。

[乱序核回收](../src/cpu/ooo/recovery.rs)要求待执行项、完成通知和已标记的 ROB 项全部排空后才能保存。保存配置与累计统计，恢复后从空队列继续。[迟到读应答验收](../src/board/tests/access.rs)覆盖冲刷前、同拍和后一拍到达，核对分段排空、立即重存和继续运行的完整报告。

普通暂停还需等[空槽反馈和物理寄存器归还](../src/cpu/ooo/tests/feedback.rs)完成。WFI 进入停钟等待时已重建空窗口，同拍清空剩余反馈，避免依赖下一次时钟唤醒。参见[停钟恢复](../src/board/tests/checkpoint.rs)。

各核按[执行时的 WFI 条件](../src/cpu/arch.rs)检查恢复目标是否支持中断等待。等待起点不能晚于最后一次 CPU 事件。

[特权状态](../src/machine.rs)保存上一次采样的设备中断线，与客户程序写入的待处理位分别保存。恢复后在下一次中断检查时重新采样，允许设备电平在两次检查之间变化。快照校验覆盖中断来源、使能、委托及当前地址翻译配置允许的状态位。[两种 CPU 的恢复测试](../src/cpu.rs)核对外部中断撤销和无效快照被拒绝后原状态保持不变。

[Sv39 快照校验](../src/machine/sv39_tests.rs)从真实页表遍历生成指令和数据 TLB 条目。恢复时核对虚拟地址规范性、页级与物理页号对齐、叶项权限、访问位及全局映射。指令条目必须可执行。上级页表项设置的全局标志可以由叶项继承。无效条目会使恢复失败，保留原 CPU 状态。

[地址翻译](../src/machine/sv39.rs)和[物理内存保护](../src/machine/pmp.rs)在恢复时复用 CSR 写入规则。`satp` 只接受当前模型可保存的 Bare 零值或 Sv39 编码。`menvcfg`、`senvcfg` 和 PMP 配置中的保留位、超宽 PMP 地址及只写无读权限均会导致恢复失败。非四字节对齐的 PC、`mepc`/`sepc`、保留的陷阱向量模式、计数器使能保留位及超出可写掩码的 `mstatus` 和中断状态同样拒绝恢复。[板级验收](../src/board/tests/checkpoint.rs)在锁定 PMP 条目并启用 Sv39 后恢复，客户程序尝试清除锁定配置，随后读回原值。篡改单个字段并重新计算校验和的用例单独验证状态检查。

[WFI 等待](../src/board/tests/checkpoint.rs)允许事件队列为空且 CPU 仍在等待中断。定时器到期或 CPU 边沿对齐超出 tick 范围时，较早的[设备中断](../src/devices/tests.rs)仍可唤醒 CPU。没有更早的事件时，有限 tick 预算可以暂停和恢复，等待期间事件数保持不变。推进到 `u64::MAX` 仍无法表示唤醒时间时报告溢出。

[Python 安装包验收](../tests/e2e/bare_metal.py)覆盖 `Simulation.checkpoint() -> bytes` 与 `Machine.restore(data) -> Simulation`，在独立进程对照五级流水线和两级缓存搭配固定 RAM 或原生 DRAM 的结果，并核对 Spike 提交轨迹。

在相同的排空点，性能配置与自定义配置分别比较恢复后完整的运行结果。自定义配置同时改变预测查询间隔、跳转目标反馈、取指缓冲、整数延迟、加载前递与空闲挂起。只切换加载前递时必须拒绝恢复。

暂停后可用 `simulation.drain(events=...)` 推进到可保存边界。排空消耗模拟时间和事件，可能改变后续时序。返回 `RunResult` 表示已结束，返回 `Paused` 也可能是预算耗尽，此时用 `checkpoint()` 确认能否保存。[排空对照](../src/board/tests/checkpoint.rs)从同一排空点分别原地继续和恢复。需要维持原始时序时，只在自然排空点保存。

连续调用 `drain` 共用一次排空过程。事件预算用完后仍暂停新取指，目标保留排空状态。零事件的 `advance` 和 `drain` 不改变该状态。到达可保存边界或用正事件预算调用 `advance` 时，恢复正常执行。[刷新期间的分段排空测试](../src/board/tests/checkpoint.rs)覆盖原生 DRAM 正在刷新且有读取等待仲裁的情形，追加预算不能重复安排控制器唤醒。

[Sv39 安装包验收](../tests/e2e/privileged_core.py)分别在首次页表读取和首次页表项原子更新被接收后暂停。阻塞核与五级核分别搭配无缓存或 L1、固定 RAM 或原生 DRAM，比较启用和关闭 Spike 时排空所需的事件数与 tick。[逐事件对照](../tests/e2e/checkpoint_steps.py)同时用于 Sv39 和 DMA，检查零预算不推进、单事件预算不超支、时间不倒退、排空后重复请求无副作用，并与一次排空比较存档字节和继续运行的完整结果。活动的参考进程可以随仿真原地继续，但无法保存到快照中。此时 `checkpoint()` 返回错误，继续执行仍须通过差分。未启用 Spike 的会话在独立进程从同一边界恢复，完整结果须与原地继续一致。

如果暂停时已经结束计量，`drain(events=...)` 继续完成[在途工作](../src/board/tests/checkpoint.rs)。每次调用只消耗本次事件额度，创建会话时设定的 `drain_events` 仍是整个停止阶段的上限。此阶段不能再保存快照。

[Rust 会话](../src/board/session.rs)通过 `Simulation::checkpoint` 导出已暂停实例，通过 `Configuration::restore` 恢复为暂停实例。使用同一构建、相同节点顺序、有效配置和 ELF。只加载可信来源的存档，[校验和](../src/board/checkpoint.rs)用于检测损坏。

[板级对照](../src/board/tests/checkpoint.rs)覆盖阻塞 CPU、五级流水线的锁存器和分支预测、固定延迟 RAM、原生 DRAM 的开放行与周期刷新、两级缓存的脏行、替换与端口时序、写后跨进程读取、LR/SC 与事件间暂停。保存要求系统已排空，CPU 有待处理的唤醒或正在等待中断。阻塞 CPU 可在取指前、取指完成后或 WFI 等待期间保存。排空时允许已锁存的指令完成，随后按 CPU 周期等待，不再发起新取指。恢复后从保存的 PC 和取指阶段继续。定时器与串口对照覆盖刷新前后的等待和输出。原生 DRAM 刷新期间不能保存。当刷新完成与定时器唤醒在同一 tick 时，排空可在刷新完成后、CPU 唤醒前结束。此时再次排空不消耗事件，恢复后仍须在原 tick 唤醒一次。[不满足边界](../src/memory/system/checkpoint.rs)时保存会失败，可以原地继续。

[设备对照](../src/devices/tests.rs)覆盖 UART 在途字符和队列、PLIC 仲裁、CLINT 时基及中断线。PLIC 恢复拒绝越界优先级与阈值、保留源位及同时处于 pending 与 active 的源；UART 恢复拒绝寄存器保留位。实时串口不支持存档。

[DMA 裸机验收](../tests/e2e/dma.py)覆盖首次传输、共享缓存上的 LR/SC 保留和 WFI 等待期间的排空请求。共享缓存用例在 DMA 写入保留区相邻字节后、CPU 发出 SC 前保存，恢复后 SC 必须成功。在途 DMA 阻止保存，逐事件排空与一次排空须到达相同的事件数和 tick，生成相同的存档。两种 CPU 分别搭配固定 RAM 和原生 DRAM，对照原地继续与独立进程重建机器并恢复后的完整结果。固定 RAM 用例在 DMA 响应交付后、下一个 CPU 边沿前保存，恢复后只唤醒一次。原生 DRAM 的后台写入可能将可保存边界推迟到唤醒之后。[中断线验收](../tests/dma.rs)覆盖恢复后确认中断。Ramulator 暂不支持存档。

[事件队列](../src/sim.rs)支持可序列化的事件载荷。[跨进程对照](../tests/queue_ordering.rs)覆盖同 tick 阶段、FIFO、恢复后新增事件、时间倒退和序号耗尽。

## 整机边界

[固定延迟内存测试](../src/memory/ram.rs)覆盖排空、稀疏页、末页与下一次发请求的时间限制。[定时器测试](../src/timer.rs)覆盖共享中断线的时基与比较值。

[原生 DRAM 恢复](../src/memory/dram/controller.rs)要求目标控制器已排空。控制器和设备时序校验通过后才装入 [RAM 镜像](../src/memory/store.rs)。[目标级测试](../src/memory/ram.rs)比较拒绝错误镜像前后的完整存档，并验证在途读取遇到恢复请求时仍能完成。

| 状态归属 | 验收条件 |
| --- | --- |
| [装配](../src/board/run.rs)与[会话](../src/board/session.rs) | 先核验格式版本、有效配置、镜像内容和组件身份，再装入状态。损坏、来源不符或无法恢复的外部输入必须明确拒绝。 |
| [事件循环](../src/memory/system.rs) | 停止新输入，允许已发事务、重试和写回前进，反复确认各组件排空。恢复不得重复启动源或丢失后续唤醒。保留累计预算、ROI 和统计边界。 |
| [CPU](../src/cpu/arch.rs)与[特权态](../src/machine.rs) | 在精确提交边界比较 PC、寄存器、CSR、异常、LR/SC 保留状态和中断。流水线与翻译状态若规范化，两条对照路径执行同样的规范化。 |
| [缓存](../src/memory/cache.rs)与[RAM](../src/memory/store.rs) | 脏数据必须保存或完成写回。核对层级间脏行、替换次序、地址映射及内存内容。 |
| [控制器](../src/memory/dram/controller.rs)与[外部后端](../src/memory/ramulator.rs) | 比较 bank、开放行、刷新、总线方向及下一条命令的时序。外部库状态若不能导出，需定义双方共同的重建边界，未验收前拒绝恢复。 |
| [设备](../src/devices.rs)与[DMA](../src/devices/dma.rs) | 核对时基、串口队列、PLIC、DMA 进度、中断和写入次数，覆盖边界两侧的 MMIO 与定时事件。 |

参考 gem5 `9d368896ce` 的[排空与写回](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/python/m5/simulate.py#L433-L491)、[事件恢复](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/sim/eventq.cc#L263-L300)和[脏缓存校验](https://github.com/gem5/gem5/blob/9d368896ce119c17e1289dcbb18f33624724b843/src/mem/cache/base.cc#L2057-L2086)。
