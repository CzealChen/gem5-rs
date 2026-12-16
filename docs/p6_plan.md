# P6：五级流水线启动 OpenSBI 与 Linux

## 目标与完成标准

在单 hart、五级、单发射、顺序执行与提交的 CPU 上，从冷启动执行真实 OpenSBI，进入 Linux，启动 initramfs 中的 U 态程序并完成自动自检。OpenSBI banner、Linux 第一行日志和进入用户态分别是里程碑，不能替代最终验收。

最终运行必须覆盖：M→S→U 特权切换、Sv39 地址翻译、缺页与系统调用、定时器抢占、用户程序切换、串口输入输出及正常关机。用户态验收包括匿名内存读写、子进程创建与回收、定时睡眠和确定性结果校验；进入 shell 作为可交互演示。

硬件时间继续使用 tick，宿主耗时使用 s。保留 P5 的性能计数和 train 回归；P6 不设无依据的加速倍率，以完整启动、架构正确和可解释时序为准。

## 阶段验收入口

五级核 Linux 的交互命令和时序数据见[实测记录](p6_results.md)。

| 阶段 | 复现命令 | 实现与验收依据 |
| --- | --- | --- |
| P6.0 参考启动 | `devenv --profile linux shell -- bash tools/check-linux-reference.sh` | [参考环境、镜像摘要与启动记录](p6_reference.md) |
| P6.1 两种核模型的共享特权态 | `devenv shell -- bash tools/check-privileged-core.sh privilege` | [共享特权状态](../src/machine.rs)、[PMP](../src/machine/pmp.rs)、[特权探针](../workloads/p6_privilege.S)、[计数器与权限测试](../src/machine/privilege_tests.rs) |
| P6.2 乘除与原子访存 | `devenv shell -- bash tools/check-privileged-core.sh ma` | [RV64M](../src/riscv/multiply.rs)、[原子操作与保留状态](../src/memory/atomic.rs)、[M/A 探针](../workloads/p6_ma.S)、[并发、故障与失效测试](../tests/memory_transactions/atomic.rs) |
| P6.3 固件与标准设备 | `devenv --profile linux shell -- bash tools/run-linux.sh supervisor` | [板级装配与镜像放置](../src/board/p6.rs)、[设备模型](../src/devices.rs)、[串口时间边界和中断测试](../tests/virt_devices.rs)、[独立 S 态载荷](../workloads/linux/supervisor.S) |
| P6.4 Sv39 | `devenv shell -- bash tools/check-privileged-core.sh sv39` | [翻译、TLB 与页表遍历](../src/machine/sv39.rs)、[五级核翻译事务](../src/cpu/pipeline/translation.rs)、[特权与翻译探针](../workloads/p6_sv39.S) |
| P6.5 Linux 与用户态 | `devenv --profile linux shell -- just linux` | [五级核启动入口](../src/bin/linux-boot.rs)、[具名 Python 启动配置](../python/gem5rs/_p6.py)、[自检与串口往返验收](../tools/linux.py) |
| P6.6 时序与性能 | `devenv --profile linux shell -- just benchmark` | [启动统计](../src/boot_stats.rs)、[Linux 时序摘要](../tools/linux.py)、[MicroBench 性能测量](../tools/benchmark.py) |

[两核差分入口](../tests/e2e/privileged_core.py)分别在无缓存和 L1 配置执行，两种配置中的五级核都开启 store buffer。[五级核定向测试](../src/cpu/pipeline/performance_tests.rs)验证可配置的乘除延迟。

P6 的原子访问使用单 hart 的数据端口，按完整访存屏障排序。多个写源共用可写缓存路径或直接访问同一 RAM 时共享该数据视图。跨独立私有缓存的一致性属于后续多核平台范围。

## 首个可验收平台

- 单 hart 的[冻结 ISA](../workloads/linux/isa)，M/S/U，Sv39 与硬件 A/D 位更新。首版固件、内核及用户态统一采用无压缩、无浮点指令的构建配置；用户态采用 LP64 soft-float。冻结版本后必须检查实际 ISA 需求，不能只依赖编译参数推断兼容性。
- 使用上游 OpenSBI generic 平台，优先采用 `FW_JUMP`，由装载器放置固件、Linux Image、DTB 和 initramfs。固件真实执行 SBI；不由宿主拦截 ECALL 伪造 Linux 服务。
- 设备集合为 NS16550A UART、ACLINT/CLINT 兼容的机器定时器与软件中断、PLIC，以及支持标准驱动的关机设备。具体 compatible、寄存器行为和中断拓扑以冻结版本实际使用的驱动为验收对象。
- Linux 使用 MMU、单核配置和内置 initramfs，关闭 F/D、C、SMP 及未实现扩展的依赖。用户态采用可复现的最小 BusyBox/自检环境；初始目标无需块设备和网络。
- 地址布局、RAM 容量、时钟、设备地址和中断号集中于一个具名平台配置，由其派生 Board 接线、DTS/DTB 和镜像放置约束。优先匹配 QEMU `virt` 的必要设备子集，兼容边界明确，不承诺完整复刻该机器。

启动配置可参数化，但固定一套验收配置。C、F/D、SMP、DMA、一致性协议、磁盘和网络留待后续需求；接口预留的依据是地址空间、事务和中断所有权，不预建空泛扩展框架。

## 架构约束

### 共享架构语义与精确提交

将现有 M-only 状态重构为共享的特权态组件，BlockingCore 与 FiveStageCore 使用同一套 CSR、异常、权限和返回语义。BlockingCore 可用于短程序 bring-up，最终启动验收必须使用 FiveStageCore。

特权指令在执行阶段计算结果与待提交效果，CSR 写、特权切换、页表上下文切换等架构变化在确定的提交边界生效。异常指令不退休；中断在精确指令边界接受，保存正确的恢复 PC。处理老 store、在途访存和年轻取指的责任，禁止通过每次清空全部内存状态解决冲刷。

[阻塞核定时器验收](../tests/machine_timer.rs)同时核对退休 PC 和取指事务。退休或 WFI 唤醒时已可接受的中断直接转向处理程序。取指期间到达的中断在执行前再次检查，被丢弃的取指计入 `discarded_fetches`。五级核有提前发出的取指，按[流水线统计](pipeline_statistics.md)核对冲刷和迟到响应。

[WFI 与 CLINT 验收](../src/devices/tests.rs)将 CPU 周期设为 4 tick，定时器在 tick 301 到期。软件中断写入在 tick 304 完成时，两个中断在同一 CPU 边沿可见，先处理软件中断。写入在 tick 305 完成时，先处理定时器中断。两种核均核对两次 `mcause`、同一 `mepc`、一次唤醒以及返回后首条指令只退休一次。在到期和采样边沿前后分段运行，提交轨迹与完整内存系统报告须和连续执行一致。

统一 ISA 能力描述，驱动解码、`misa`、DTB、构建和参考执行配置。公开类型区分虚拟地址、物理地址、访问类型、特权级与 tick。沿用 [端口访问契约](../src/memory/access.rs)；静态可缓冲属性不能替代地址翻译、PMP 或运行期权限判定。

[特权探针](../workloads/p6_privilege.S)分别撤销 S 态对 `instret` 和 U 态对 `time` 的读取权限，检查非法指令进入 M 态和委托至 S 态的路径。对只读 CSR 执行 `CSRRS` 时，源寄存器编号非零且内容为零仍构成写入。探针还核对 `EBREAK` 的断点地址和 `JALR` 清除最低位后仍未按四字节对齐的目标地址。异常不得改写目的寄存器。[安装包验收](../tests/e2e/privileged_core.py)分别核对同步异常和中断次数，并由 Spike 逐次对照陷入现场。

同一探针通过 M 态写入 `mip`，使委托给 S 态的外部、软件和定时器中断同时挂起。S 态保持全局中断关闭，按 `sip` 设置 `sie` 后执行 `SRET`。首条 U 态指令退休前，三个中断按原因号 9、1、5 依次进入 `stvec.BASE + 4 × cause`，每次只屏蔽已处理的一项。处理程序核对入口偏移、`sepc`、`stval` 和 `sstatus` 的 SPP、SIE 位。后续同步异常仍从向量表基址进入。

[Sv39 探针](../workloads/p6_sv39.S)在 M 态设置 `mstatus.TVM`、`TW` 和 `TSR`，进入 S 态后依次读写 `satp`、执行 `SFENCE.VMA`、`WFI`、`SRET` 和仅限 M 态的 `MRET`。六次非法指令陷入均核对 `mcause`、`mepc`、`mtval` 和来源特权级。解除限制后核对读指令的目的寄存器和原地址空间。[单项控制测试](../src/machine/privilege_tests.rs)分别置位，检查各项权限相互独立。

### 翻译、原子访问与内存时序

CPU 提交虚拟访问，翻译组件产生物理访问或精确故障。I/D TLB 共享翻译语义，容量与查找延迟独立配置；页表遍历有明确的并发上限和请求身份。PTE 读取走已有内存事务与缓存路径，不能用宿主直接读 RAM 绕过缓存中的脏页表、竞争和延迟。

[页表遍历响应验收](../src/machine/sv39_tests.rs)区分目标报告的访问故障和内存协议错误。页表项读取及 A/D 位比较交换都应返回 8 字节数据。写确认或长度错误的数据会释放遍历器，保留原 PC、虚拟地址和访问类型，禁止填充 TLB 或进入客户机异常处理程序。

[五级核取指翻译](../src/cpu/pipeline/translation.rs)每个边沿先处理已排队且就绪的查询，再发起新查询。零周期查找同样遵守这一顺序，避免新请求抢占刚释放的遍历器。重定向取消尚未送往遍历器的旧查询时，同一边沿即可复用取指额度。在途遍历仍需等待响应。无需遍历的 TLB 命中可以继续完成。

阻塞核和五级核收到外部停止通知后，指令和数据遍历均停止发起后续请求。已接收的页表访问在响应交付时释放遍历器，未接收的访问在[撤回通知](../src/memory.rs)携带的 tick 释放。两者都不填充 TLB。已经接收的页表 A 位原子更新仍可写入内存，成功时计入更新次数。排空期间的内部计数由[事务对照](../src/cpu/pipeline/translation.rs)检查，运行报告的分层统计仍截止于计量结束。

参照 [gem5 RISC-V 遍历队列出队时重查 TLB](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/arch/riscv/pagetable_walker.cc#L237-L268)，同一取指流中落在同一 4 KiB 虚拟页的后续查询等待已有遍历结束，再独立翻译各自的 PC。成功填充后可命中 ITLB，故障时不复制前一请求的异常现场。不同页、重定向后的新取指流和数据访问仍可使用剩余遍历器。大页尺寸在读取叶 PTE 后才能确定。

指令与数据查询延迟通过同一边沿发起取指与加载，核对各自首次 PTE 读取请求的发出 tick。整段程序受总线争用与并行取指影响，延长某项查询可能改变事务顺序，不能要求五级核总耗时随查询延迟单调上升。

[替换与遍历微基准](../src/machine/sv39_tests.rs)对照 gem5 `fed0e07` 的 `src/arch/riscv/tlb.cc` 中 `lookup` 与 `evictLRU`，核对指令和数据命中后的淘汰顺序。单测按每次 PTE 响应 10 tick 核对累计值，真实访存、预算停止与查找时延见[两种 CPU 的探针](../tests/e2e/privileged_core.py)。指令与 CSR 的精确异常由[陷入处理程序](../tests/machine_mode.rs)核对，参考同版本 `src/arch/riscv/isa/decoder.isa`、`faults.hh` 与 `faults.cc`。

Sv39 覆盖规范地址、三级遍历、4 KiB/2 MiB/1 GiB 页、U/S 权限、SUM/MXR、全局映射及 ASID。明确 `satp` 写和 `SFENCE.VMA` 的不同语义，验证按地址/ASID 失效以及切换期间旧请求返回；不允许旧上下文响应污染新 TLB。

[权限探针](../workloads/p6_sv39.S)在 S 态读通仅可执行的用户页后，分别撤销和恢复 MXR、SUM，期间不执行 `SFENCE.VMA`。每次撤销后立即加载都必须触发页故障，保留目的寄存器并从下一条指令恢复。恢复权限后应再次读到原值。即使两位都开启，S 态也不能执行用户代码页。探针对照取指故障与随后 U 态成功执行时的页表 A/D 位，[翻译单测](../src/machine/sv39_tests.rs)另核对超级页命中时的权限检查。

[Sv39 探针](../workloads/p6_sv39.S)验证 `MPRV` 只改变数据访问的有效特权级。M 态按 U 态权限读写用户页，访问仅限 S 态的页时仍陷入 M 态，即使已委托加载页故障。探针核对前一条写入的物理数据和页表 A/D 位，以及故障指令的目的寄存器、`mepc`、`mtval`、`mcause` 和 `mstatus`。[Spike 对照](../tests/e2e/privileged_core.py)覆盖 `MRET` 返回 M 态保留 `MPRV` 和返回 S 态清除 `MPRV` 两条路径。

[Sv39 探针](../workloads/p6_sv39.S)用 PMP 将一个用户页的叶页表项设为只读。关闭硬件 A/D 更新时，首次加载触发页故障。开启更新后，重试加载和后续存储分别因无法写入 A 位和 D 位触发访问故障。M 态处理程序核对原指令地址、虚拟地址、页表项和数据，再逐次补位、执行定向 `SFENCE.VMA` 并重试。[翻译测试](../src/machine/sv39_tests.rs)另覆盖取指，检查失败不占用遍历器或安装映射。

[Sv39 探针](../workloads/p6_sv39.S)在已有翻译上撤销写权限和执行权限，核对页故障、恢复地址及原数据。代码页先从 A 切换到 B。虚拟地址 `0x6004` 在 A 中为返回指令，在 B 中为加载指令。五级核启用 BTB 后，旧的返回预测不能跳过 `0x6008` 上使用加载结果的加法。开启与关闭 BTB 的提交 PC、指令字和寄存器写回应一致。随后 B 内的指令将当前页映射回 A。两页在相同偏移执行 `SFENCE.VMA`，紧随其后的指令产生不同结果，用于检测流水线是否沿用旧取指。[安装包验收](../tests/e2e/privileged_core.py)在默认 TLB 容量下核对指令和数据失效次数，并用 Spike 对照异常现场。

首版实现硬件 A/D 位更新，更新使用可验证的原子 PTE 操作，处理遍历期间 PTE 变化。关闭 `menvcfg.ADUE` 时，缺少 A/D 位触发页故障且不改写 PTE；开启时写保护下的更新失败报告访问故障。区分原访问的 page fault、页表访问失败和最终物理访问失败，并正确生成 cause/tval。MMIO 取指和被冲刷访问继续遵守副作用约束。

LR/SC 与 AMO 通过统一内存访问路径执行，定义物理地址上的保留范围、失效条件、失败结果和 aq/rl 排序。原子访问与普通缓存访问观察同一份最新数据，不能另建直接访问 RAM 的原子通路。首版串行化原子操作和相关旧写，等待计入 `store_order_wait_cycles`，限制见[访问模型](p4_access_plan.md)。

[Sv39 探针](../workloads/p6_sv39.S)与[安装包验收](../tests/e2e/privileged_core.py)区分保留失败和翻译失败。在当前模型与固定版本 Spike 中，可写页上的 SC 先完成写权限检查和硬件脏位更新，再判断保留是否有效。无保留时数据保持原值。只读页上的 SC 和 AMO 触发存储页故障，保留原虚拟地址，目标寄存器、数据和页表 A/D 位不变，事务层不计入已执行的原子操作。

### 设备、启动与时间

设备作为现有端口模型接入；UART、定时器和中断控制器分别持有状态，CPU 只接收中断线和架构待处理中断。实现电平、屏蔽、优先级、claim/complete 与清除语义，完成清除不依赖当前使能状态，避免在调度器中堆积 Linux 专用分支。

性能验收只使用仿真时钟。`mtime`、SBI TIME、S 态 timer interrupt 与 WFI 唤醒串成可验证链路；计数频率来自平台配置并写入 DTB。WFI 的宿主挂起不跳过设备事件或虚构硬件时间，和现有空闲挂起保持统计等价。

多镜像装载统一检查范围、重叠、对齐与入口，按 Linux 启动协议设置寄存器、特权态和 MMU 初态。固件保留内存、DTB 和 initramfs 范围必须正确向 Linux 描述。复用 ELF 能力，独立支持 Linux Image；不把裸机栈初始化规则强加给固件。

## 实施顺序与阶段验收

| 阶段 | 交付 | 通过条件 |
| --- | --- | --- |
| P6.0 冻结启动契约 | 固定 OpenSBI/Linux/用户态源码、工具链、配置及平台描述 | 同一组镜像先在参考平台启动；记录实际扩展/CSR/设备需求、构建命令和摘要 |
| P6.1 共享特权态 | M/S/U、CSR 权限与 WARL、委托、trap/return、计数器权限、PMP | 两种核执行短探针；覆盖嵌套陷入、非法 CSR、委托和 PMP 边界；五级核错误路径无架构副作用 |
| P6.2 M/A 与精确排序 | 乘除、LR/SC、AMO、屏障及相关流水线等待 | 覆盖除零/溢出、word 符号扩展、SC 成败、缓存脏数据、保留失效和故障；与 Spike 对照 |
| P6.3 标准平台与 OpenSBI | UART、定时器、中断控制器、DTB、固件装载 | 五级核运行 OpenSBI 并进入独立 S 态测试载荷；SBI BASE/TIME、陷入返回及中断可复验 |
| P6.4 Sv39 | TLB、事务化 PTW、A/D、SFENCE.VMA | 用户/内核权限、超级页、上下文切换、PTE 故障、脏页表、在途冲刷和预算停止定向通过 |
| P6.5 Linux 与用户态 | Linux Image、initramfs、启动与关机脚本 | 从冷启动到 BusyBox init，执行用户态自检、定时器驱动调度、串口往返及 SBI 关机，明确成功/失败标记 |
| P6.6 性能与回归 | 启动分段统计、重复运行证据、P5 train 对照 | 固定输入的硬件 tick/计数确定；挂起开关等价；原有裸机参考配置没有未解释回退 |

P6.0 是进入模型开发的门槛：如选定上游版本依赖额外 ISA 扩展或设备，先更新能力契约与阶段验收，再实现；不能把探测 CSR 一律返回零、把未知指令当 NOP 或修改 guest 绕开必要语义。

## 性能观测与参数

保留现有 [流水线统计口径](pipeline_statistics.md)，新增统计以事件和组件状态为源，不从日志反推：

- 按特权级统计退休数、异常/中断次数与分类；分别记录 trap、return、CSR 串行化和 WFI 等待。启动报告的 `csr_serialization_ticks` 取自停止时的 [CPU 层统计](pipeline_statistics.md#阶段边沿采样)。
- 分开记录 I/D TLB 命中、缺失、失效，PTW 次数、级数、PTE 流量、A/D 更新和完成延迟；统计旧路径请求的收尾。
- 记录原子操作、SC 成败、保留失效与排序等待；区分 CPU 等待、缓存流量和 RAM 服务时间。
- 分别报告 OpenSBI 入口→S 态入口、Linux→BusyBox init、用户态自检和关机的起止 tick、退休数及分层计数。里程碑观察不插入模拟延迟；识别方法与镜像身份绑定。

可配置项优先覆盖 TLB 容量/查找延迟、PTW 请求资源、乘除延迟、设备时钟与 PIO 延迟，复用现有流水线和缓存资源配置。计数不重复相加为 CPI 损失；UART 输出是实际设备流量，其硬件开销与宿主日志写入 s 分开报告。

## 验证与交付

各模块先用失败探针确定架构与时序要求，再实现。真实 Board、缓存和设备参与测试；仅隔离更深层依赖。Spike 用于短架构轨迹，QEMU 用于镜像/设备启动基线，gem5 用于选定微架构语义和计数口径对照；三者不能直接作为绝对 tick 相同的判据。

验收入口按特权态、原子、MMU、设备和 boot 分层，日常执行相关检查。通过 devenv 完成 Rust fmt/clippy、定向测试、Python Ruff/格式/strict mypy；公开配置与绑定同步，类型检查针对安装包。完整 Linux 启动属于本阶段必要端到端检查，不以全仓测试替代。

长运行默认保存计数和有界诊断窗口，失败保留 PC、特权态、CSR、翻译上下文、在途事务及最近提交，避免无限 trace。硬预算是独立停止原因，不算启动成功；异常退出、超时和关机设备的错误码都必须可自动判断。

交付包含可复现镜像构建、唯一平台配置、DTB 生成、五级核启动入口、自动自检、启动阶段报告和镜像/源码摘要。固件及内核版本在 P6.0 冻结；实现后本页链接到实际配置和检查入口，不复制代码中的寄存器表或默认参数。提交仍按独立可回滚变更，在 review、相关检查与用户授权后进行。

## 规范入口

- [RISC-V ISA 与特权规范](https://docs.riscv.org/reference/isa/)
- [RISC-V SBI 规范](https://github.com/riscv-non-isa/riscv-sbi-doc)
- [OpenSBI generic 平台](https://github.com/riscv-software-src/opensbi/blob/master/docs/platform/generic.md)
- [Linux RISC-V 启动要求](https://docs.kernel.org/arch/riscv/boot.html)
- [QEMU RISC-V virt 平台](https://www.qemu.org/docs/master/system/riscv/virt.html)
- [P5 目标与回归边界](p5_plan.md)、[冻结 train 证据](p5_results.md)
