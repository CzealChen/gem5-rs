# gem5 MinorCPU 的 store 提交与物理路由故障

核验日期：2026-12-02。范围为 gem5 `v26.0.0.0`（`fed0e07e930fecf1e73dce94dd44e69a5bf70c46`）的 MinorCPU、RISC-V 全系统翻译路径和 Classic crossbar。通过本地 gem5 Git 对象读取该提交；未编译或运行 gem5，不推广为所有 ISA、CPU 或内存系统的统一行为。

## 结论

MinorCPU 在普通 store 提交前完成地址翻译等架构检查，提交后由 store buffer 发往内存；该入队条件没有检查整个物理互连路径是否可达。Classic crossbar 无法选出目标或适用的默认端口时直接终止仿真，不将其转换为该 store 的精确架构异常。因此，不能用 gem5 证明“所有物理地址洞都必须在 store 提交前被发现”。依据见下表。

## 源码入口

| 问题 | 固定版本源码与结论 |
| --- | --- |
| 哪些 store 可提前提交？ | [LSQ::tryToSendToTransfers](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L960-L1049) 先等待翻译、处理翻译故障；普通 store 只有在非严格顺序、非 LL/SC、非 swap、非 atomic、非 release 且非 local access 时进入 `StoreToStoreBuffer`。此处不遍历物理端口或总线路由。 |
| 是否等写响应才提交？ | [LSQ::findResponse](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L1485-L1507) 在 store buffer 有空间时就允许 `StoreToStoreBuffer` 返回给提交端；[Execute::handleMemResponse](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/execute.cc#L345-L403) 检查翻译故障、执行 `completeAcc`，无故障后入 buffer；[commit 调用处](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/execute.cc#L1186-L1223) 完成该指令。之后由 [StoreBuffer::step](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L843-L909) 向内存发送。 |
| 架构故障在哪里发现？ | RISC-V 全系统 [TLB::translate](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/arch/riscv/tlb.cc#L544-L623) 包含地址对齐、翻译、物理地址处理、PMP 和 PMA 检查；[翻译回调](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L270-L297) 将故障保存在指令上，提交端 [invoke fault](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/execute.cc#L345-L360)。这与互连找不到目的端口是不同路径。 |
| PMA 是否验证 RAM 可达性？ | 此版本 RISC-V [PMAChecker::check](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/arch/riscv/pma_checker.cc#L65-L73) 根据 uncacheable 配置设置 `UNCACHEABLE | STRICT_ORDER` 并按配置检查对齐，不检查 crossbar 拓扑。 |
| 物理互连没有目的端口怎么办？ | [BaseXBar::findPort](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/mem/xbar.cc#L337-L372) 先查本 crossbar 的端口地址映射，再查默认端口；均不适用时 `fatal("Unable to find destination ...")`。配置了默认端口时，后续行为由其目标实现决定。 |
| 收到 error packet 是否等同于精确异常？ | 未经 store buffer 完成的访问在 [Execute::handleMemResponse](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/execute.cc#L367-L371) 遇到 error packet 时 `fatal`。已提交 store 的 [LSQ::recvTimingResp](https://github.com/gem5/gem5/blob/fed0e07e930fecf1e73dce94dd44e69a5bf70c46/src/cpu/minor/lsq.cc#L1295-L1338) 仅对 error 打 debug 日志，随后完成并删除已完成 buffer 请求，没有重新调用提交端 fault 路径。不能笼统表述为“所有迟到错误都会 fatal”，也不能把它当作完整的异步硬件错误模型。 |

## 对本项目契约的意义

本项目的提前提交与故障要求以 [P4 LSU/store buffer 契约](../p4_plan.md#lsu-与-cpu-store-buffer) 为准。若本项目把不可达目标定义为可恢复的精确 `Unmapped` 故障，就需要在提交前验证足够条件，或等待响应；这是本项目的语义选择，不能声称 MinorCPU 已提供同样保证。

另一种设计是将缺失物理路由定义为装配或仿真系统错误，并让两种提交路径遵守同一错误分类；Classic crossbar 的上述行为可作为这种边界的参考。两种设计都不能通过回滚已经退休的 store 来伪造精确异常。
