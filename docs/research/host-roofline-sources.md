# 宿主 Roofline 来源与测量边界

核对日期：2026-12-04。范围：Apple M4 上单线程整数与事件驱动模拟器；这里只核对方法与工具，不包含性能测量。

## 公式与字节口径

原始 Roofline 定义 `I = W / Q_DRAM`，性能上界为 `P ≤ min(P_compute, B_DRAM × I)`。`W` 在论文实例中是浮点操作数，`Q_DRAM` 是经过缓存层级过滤后、缓存与主存之间的流量；不是源程序读取的元素字节数。论文使用实测可持续带宽，明确区分它与 DRAM 芯片引脚带宽。[1, §3]

由此推导：若以完成事件或 guest 提交指令作为工作量 `W`，横轴应为 events/DRAM-byte 或 guest-instructions/DRAM-byte，纵轴为对应的完成量/秒。计算上界必须采用相同工作单位。若只统计业务访问长度，则只能称 `logical bytes`；guest 事务字节、Rust 数据结构大小、RSS 均不能替代宿主 DRAM 流量。缓存复用、整行传输和写回会改变这两种字节口径的关系。[1, §3、§6.3]

单线程校准应采用同样的线程与核类型约束；全芯片带宽可以作为宽松物理上界，但不能直接作为单线程可达到的带宽。实测流式带宽是特定访问模式的参考值，并非所有随机访问负载都能达到的保证。原论文讨论并行度、指令混合与预取等附加 ceiling；Apple 的二分搜索实例则说明缓存与分支会在吞吐饱和前限制性能。[1, Appendix A.1][2, 19:51–31:33]

## 整数与 instruction Roofline 的边界

原论文选择 operational intensity 一词，也考虑非算术操作，但其主要实例与计算峰值仍使用 FLOP/s。[1, §3] 因此不能把整数模拟器直接放到浮点峰值下衡量效率。

可按量纲构造宿主指令版本：`I_inst = N_host / Q_DRAM`，`P_inst = N_host / t`，单位分别为 host-instructions/byte 和 host-instructions/s。这里必须声明计数是 retired、issued 还是其他事件，不能混用。这个版本只给吞吐上界，不给依赖链、分支错误、前端取指和随机访存延迟的完整模型。Apple 明确说明一条机器指令可能分解为多个微操作，执行单元并行度与流水线停顿又会影响吞吐，因此一个统一的“整数指令峰值”不足以描述所有指令混合。[1, Appendix A.1.4][2, 20:03–22:18]

应用指标仍应保留 events/s 或 guest-instructions/s：优化可能减少 `N_host`，使业务吞吐提高而宿主 instructions/s 降低。这是计量定义的推论，不是性能退步。只有取得可信的宿主 DRAM 流量后，才应绘制实际 DRAM Roofline 工作点；缺失时保留数据缺口。

## Apple Instruments 与 xctrace

Apple WWDC25 说明 CPU Counters 从硬件事件构建高层指标，新增预设模式用于 bottleneck analysis；它通过采样收集线程数据，展示时间范围内的瓶颈比例与聚合结果。配置界面的说明入口解释各模式语义。[2, 22:18–24:26] 这些证据支持用它调查分支与指令处理瓶颈，**不证明某个 M4/macOS/Xcode 组合暴露了可按进程归属的 DRAM bytes**，也不支持把缓存 miss 数无条件乘以行大小当成完整 DRAM 流量。

本机 Apple `xctrace` 26.0 (17B54) 的内置帮助确认：`record` 按模板采集，`list devices|templates|instruments` 枚举当前环境能力，`export --toc` 查看 trace 可导出的实体，`export --xpath` 导出所选 XML 表。具体 schema 与事件必须以实际 trace 和模式说明为准，不能从模板名称推断。核对入口是 `xcrun xctrace help`、`xcrun xctrace help export` 与 `xcrun xctrace version`；本次只读取帮助，未录制程序。

Processor Trace 是另一种工具。Apple 说明 Instruments 16.3 起支持 M4 及以后 Mac/iPad Pro、A18 及以后 iPhone 的用户态指令轨迹，记录分支决定、周期数和时间来重建执行路径；它不等于 DRAM 传输计数。[2, 14:05–19:51]

## 一手来源与访问限制

1. Samuel Williams、Andrew Waterman、David Patterson，[*Roofline: An Insightful Visual Performance Model for Floating-Point Programs and Multicore Architectures*，Berkeley 技术报告 EECS-2008-134](https://www2.eecs.berkeley.edu/Pubs/TechRpts/2008/EECS-2008-134.pdf)。已下载并读取 PDF 正文。另尝试的 `people.eecs.berkeley.edu/~pattrsn/roofline.pdf` 与 LBL 旧链接返回 HTML，未作为证据。
2. Apple，[*Optimize CPU performance with Instruments*，WWDC25 session 308](https://developer.apple.com/videos/play/wwdc2025/308/)。已读取官方完整 transcript，时间定位见正文。这里描述的是官方功能与示例；本次没有验证本机 CPU Counters 采集权限、M4 具体事件清单、导出 schema 或 DRAM 字节事件的可用性。
