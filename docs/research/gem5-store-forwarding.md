# gem5 store-to-load forwarding 的覆盖规则与时序

核验日期：2026-12-04。范围为 gem5 `v26.0.0.0`（`fed0e07e930fecf1e73dce94dd44e69a5bf70c46`）的 MinorCPU 和 O3 LSQ 普通 load/store；通过本地 Git 对象核验，未编译或运行 gem5。提交与故障边界见 [store retirement 研究](gem5-store-retirement.md)。

## 覆盖规则

| 问题 | 固定版本源码与结论 |
| --- | --- |
| Minor 如何选 store？ | [逆序搜索](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L762-L800) 从最新到最旧，遇到同线程、非 cache-maintenance 的第一条重叠记录就停止。[覆盖判断](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L120-L153) 使用物理地址；masked store 即使范围完全覆盖也按部分覆盖处理。 |
| Minor 是否合并多条 store？ | 否。[数据复制](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L802-L831) 从单条完全覆盖的 store 取出整个 load。[部分覆盖](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L1095-L1123) 等待 store 完成，不继续寻找更老的完整覆盖，也不拼接内存数据。 |
| O3 如何选 store？ | [LSQUnit::read](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1464-L1533) 从该 load 之前的 store 边界向 `storeWBIt` 逆序检查；检查有数据、非严格顺序、非 cache-maintenance 的候选，比较有效虚拟地址。普通非 masked、非 atomic store 完全覆盖普通 load 才转发。不能把此 O3 搜索范围表述成整个已提交 store buffer。 |
| O3 是否合并多条 store？ | 否。[完整覆盖路径](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1530-L1607) 从单条 store 复制后返回；[部分覆盖路径](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1608-L1644) 停顿并重新调度 load。[store 完成](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1250-L1258) 唤醒等待它的 load。 |

## 模拟时序与资源

| 问题 | 固定版本源码与结论 |
| --- | --- |
| Minor 转发额外收取多少延迟？ | [转发](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L1103-L1112) 直接填充响应；[完成路径](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L1167-L1170) 当次设为 `Complete` 并移到 transfers。[Execute::evaluate](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/execute.cc#L1494-L1552) 先执行 LSQ step 再尝试提交，因此满足其他条件时可在该次 evaluate 消费响应。这条路径没有独立 forwarding 延迟；不能据此说整个 load 没有流水线、排队或翻译延迟。 |
| O3 是固定一周期转发吗？ | [调度语句](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L1596-L1602) 实际是 `cpu->schedule(wb, curTick())`。相邻注释写“一周期”，但实现没有推进 tick。[事件处理](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/lsq_unit.cc#L76-L95) 调用 writeback。这里只能断言该响应事件在当前 tick 调度；后续消费者时序还受 O3 流水线约束。 |
| 有哪些独立资源参数？ | Minor 的 [配置](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/BaseMinorCPU.py#L380-L414) 分开提供 memory issue/commit limit、并发内存访问数、每周期 store 发送数、requests/transfers 队列和 store-buffer 容量。O3 分开提供 [cache load/store ports](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/BaseO3CPU.py#L75-L78) 与 [LQ/SQ 容量](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/o3/BaseO3CPU.py#L142-L143)。cache ports 不能直接称为 forwarding 搜索端口。 |
| 容量会自动增加搜索延迟吗？ | 上述两条搜索循环和完成路径都没有按扫描项数、容量或比较器层数推进模拟时间。容量会改变可排队数量及相关停顿，但更多宿主 C++ 比较不等于更多被模拟周期。这些源码不能提供物理 CAM 延迟、频率或功耗随容量变化的定量关系。 |

## 对五级顺序核的设计依据

可以借鉴“最新重叠优先、单条完整覆盖才转发、部分覆盖等待、无重叠访问内存”的策略；这避免引入 gem5 上述路径不具备的多 store 字节拼接能力。EX 地址生成与 MEM 数据响应应遵守本项目自己的阶段契约，不能因为转发绕过外部内存就提前宣告 load 数据可用。

容量、吞吐和延迟属于不同模型参数。若本项目需要转发延迟或有限搜索端口，应明确建模为本项目的架构选择，并通过周期行为验证；不能把任意容量到周期的公式或固定一周期延迟归因于此版本 gem5。容量扫描实现本身也不能证明真实硬件需要串行扫描。
