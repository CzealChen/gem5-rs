# Rust 模拟框架与单核模型 P6 至 P9

[索引](README.md) · [P5 协议与基线](timing_port_plan.md) · [历史 OOO P7](p7_plan.md)

这里的 P6 至 P9 指 Rust 重写路线。历史 OOO 的 P7 验收记录仍按原编号引用。范围止于单核 CPU 与 gem5 配对。多核一致性和完整操作系统平台另行规划。

| 阶段 | 实施范围 | 验收 |
| --- | --- | --- |
| P6 框架 | 组件身份与注册、初始化和启动、事件上下文、运行时接线、排空恢复、统计和探针 | 组件自行调度，注册失败不留下事件。保持 P5 合法拓扑的事件时序、退出与恢复结果 |
| P7 内存协议 | 逻辑请求、传输内容、逐跳责任、返回上下文、双向重试、功能访问、原子模拟访问与地址范围 | 上下行可分别拒绝，通知后仍可再拒绝。验证负载身份、单次副作用和前进性。分开模拟访问模式与 ISA 原子指令 |
| P8 内存模型 | 缓存控制、MSHR、写回、替换和预取策略、互连层、控制器与介质、MMU 及遍历器 | 替换策略和拓扑不修改核心事件队列。覆盖资源冲突、合并、翻译及故障 |
| P9 CPU | CPU 生命周期、阶段通信和动态指令、功能单元、LSQ、预测器与配对微基准 | 对照相同配置、输入、退休序列和资源事件，记录首差、聚合计数及适用范围 |

## P6.1 冻结基线

[六份原始报告](timing_port_plan.md#冻结报告)在改动前通过报告 SHA-256 与各自 129 项源码和配置指纹核对。默认 test、单宽、三拍、小窗口、Spike 和 train 分别处理 2,970,142、4,548,328、3,971,966、5,314,458、2,970,142 和 820,195,569 个事件。保留原始 release 安装包及原目录用于复验。

[前缀重放](timing_port_plan.md#p58-首次差异与冻结负载)的 P5 原始输出在同目录的 `test1.json` 和 `train1.json`。以 Python `json.dumps(data, sort_keys=True).encode()` 对事务、缓存传输及退休记录一起计算 SHA-256。

| 输入 | 根记录 | 退休 | SHA-256 |
| --- | ---: | ---: | --- |
| test | 2,074 | 2,352 | `5e4c1f14b4a2799a0c43dff67a6b677a3a23b010b43a9e7c8e85dc3fabd541f2` |
| train | 2,124 | 2,330 | `80c441eff9d8fd8771a0b5100ff61aef09e24ae116508e8e603bfe2be8c6d01b` |

## 组件与端口

[组件注册](../src/sim/component.rs)接受借用模型和独立的事件类型。名称非空且唯一。先按名称完成所有初始化，再按名称启动。组件只能给自身安排事件，事件使用仿真队列的绝对 tick、同拍排序和统一预算。原有 `PrivateComponent` 通过同一个调度入口运行。[生命周期用例](../tests/components.rs)核对初始化失败隔离、组件间顺序及预算。

注册返回与事件类型绑定的 `ComponentHandle`。装配时可用 `schedule_component` 向指定实例投递。另一个系统即使有同名组件，也无法使用该句柄。

[端口图](../src/memory/system/ports.rs)维护请求源、输出序号和实际端口之间的对应关系。重试、响应和指令同步从同一来源获取时钟。Rust 直接装配的[稀疏输出](../tests/memory_transactions.rs)按源和逻辑输出命名，如 `0.7`。事务记录保留物理端口。板级名称和 I/D 序号保持原义。

[组件计数](../src/sim/component.rs)按 `component/名称` 写入测量层。原有 `memory::Counters` 与 `memory::Layers` 保持可用。[裁决探针](../src/memory/system/statistics.rs)只借用请求，按跳报告尝试结果和重试标志。关闭明细跟踪时仍可观察。

[排空用例](../src/memory/system/checkpoint/tests.rs)以真实阻塞核验证周期组件。保存时要求组件已经排空，按名称保存并核对集合，恢复时先初始化再加载状态，跳过冷启动调度。已有无扩展组件的 v2 快照不增加字段。未声明恢复能力的组件拒绝保存。

### P6 回归

release 绑定 SHA-256 为 `6f46fd607b3b810b922a6feeba2fa61873e3b06bef34a0cd31c32cba36cff123`。报告位于 `target/p6-release.nDTHP0/results/`。test 和 train 的前缀重放逐条一致。四组 test 的配置、镜像、预算及完整 `result` 均与 P5 一致。

Spike 和完整 train 的配置、镜像、预算及 `result` 也与 P5 一致。train 退休 316,163,296 条，10 个 ROI 共 111,624,198,000 tick。train 结束后采集的源码指纹含 5 个已进入 P7 的路径。以同一原生绑定哈希和 `target/p6-release.nDTHP0/source/` 中逐项匹配 test 的 132 项构建快照核实身份，保留原报告。

## P7 传输与返回背压

[请求与包](../src/memory.rs)分开逻辑请求和发送尝试。目标端在 `try_packet` 获得借用的请求、本地偏移、目标请求标识、跳数和重试标志。[写载荷测试](../tests/async_target_protocol.rs)校验拒绝前后的底层数据地址。逐跳传输保存返回栈及尚未消费的带宽延迟，响应头成功排程后才弹出该跳。

[响应端](../src/memory/system/responses.rs)在接收时钟沿交付。`RetryAt` 指定未来可以重试的最早 tick，重试还可被拒绝。每个物理返回口维护独立队列。只有接收成功才释放窗口、移交数据、通知请求者并释放缓存资源。重试不重复目标副作用。

[端口测试](../tests/memory_transactions.rs)覆盖关闭和开启跟踪、逐事件暂停、跨时钟连续拒绝、另一路写入和预算截断。`response_rejected` 和 `response_retries` 独立于请求统计，完整排空要求两者相等。

[同步访问与地址范围](rewrite-access.md)列出 Functional、Atomic 和 Timing 的适用边界。端口按需查询当前拓扑，不发送动态变更通知。同步访问要求排空和单一可写路径。Atomic 对固定或分银行 RAM 估时，不分配新行，不执行 ISA 原子指令。

## P8 内存模型

- [缓存控制器、MSHR 与写回队列](rewrite-cache.md)支持配置替换策略和双向相邻行预取。[安装包测试](../tests/e2e/traffic.py)用访问序列 0、8、0、16、0 验证两路缓存的 LRU 缺失 3 次、FIFO 缺失 4 次。反向预取命中地址 0。
- [互连传输层、DRAM 控制器与介质](rewrite-mem.md)分离端口带宽预约、调度与设备时序。[返回路径](../src/memory/system/transfer.rs)在调度成功后提交预约。
- [Sv39、TLB 与遍历器](rewrite-mmu.md)覆盖并发回填、访问权限、定向失效和 A/D 更新。

## P9 单核 CPU

[CPU 生命周期和执行资源](rewrite-cpu.md)覆盖阻塞核与乱序核。五级流水线保留自己的生命周期。Python `OutOfOrderConfig(divide_units=1)` 将除法从乘除共享单元中分离。省略该参数时保持原配置。[配置验收](../tests/e2e/configuration_defaults.py)核对默认值、参数位置、快照和无效资源数。

[配对验证](rewrite-pair.md)使用冻结 test 和历史官方 O3 归档。十段退休数相同，时间及缓存计数存在差异。官方缺少逐条轨迹，因此只报告可验证的[区间首差](observations/rust-p9.md)。

## 集成验证

原生绑定 `442406f0b51aabfb63306af23ed5c7c0907eec7d1f70c8289080968210fcc75d` 的报告位于 `target/p9-release.8JNW1k/results/`。test 与 train 的前 5,000,000 tick 中事务、缓存传输、退休记录与 P5 完全相同。四组 test 和 Spike 对照的旧结果字段逐项一致。默认配置增加三处 `prefetcher=disabled` 和 `divide_units=null`。端口新增的两个响应计数均为零。

在 `devenv` 中通过格式检查、全特性全目标严格 Clippy、641 项定向库测试和 10 组集成测试。安装包通过 Ruff、严格 mypy、默认配置校验、接线正例与 26 项诊断、流量、流水线、报告及配对测试。

完整 train 处理 820,195,569 个事件，退休 316,163,296 条指令，ROI 共 111,624,198,000 tick，宿主单次运行 359.337114 秒。与 P5 的旧结果字段逐项一致，新增字段与 test 相同。六份报告各自的 141 项源码和配置指纹全部通过核对。
