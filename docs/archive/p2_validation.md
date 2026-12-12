# P2 契约验收快照

需求来源：[P2 契约](../p2_contracts.md)、[P2 计划](../p2_plan.md)。代码与可执行测试是实现行为的唯一来源。

按以下顺序逐项执行，每项先运行失败回归，再实现并运行相关定向检查。

- [x] 统一事务责任记录：公开预算截断状态，关闭 trace 后仍保留未完成责任。
- [x] 结构化排空失败：保留测量结束、原停止原因、ROI 与排空错误，贯通 Rust、Python 和 CLI。
- [x] 有界发送与撤回：统一等待责任、请求代际和迟到 retry 处理，验证超容量与重复拒收。
- [x] 调度契约：拒绝已结束相位和源零时间循环，验证零延迟拓扑顺序。
- [x] CPU 与缓存定向验证：周期 1 路径等价、两级返回延迟、store hit、观察不扰动、MMIO read、load/store 前递、分支与故障、统计。
- [x] Python 类型与实验验收：新增接线正反例、四配置数值冻结、基线检查入口。
- [x] 文档与最终审核：删除过时描述，检查类型单一来源、责任边界和无效代码。

测试边界：Queue、System、Board、安装后的 Python 包、CLI。Python 构建及 strict mypy 使用 devenv 已同步的 uv 环境；原生绑定变更同步 `.pyi`。只运行受影响的定向检查，不执行全量验收或 Git 提交。

## 验收证据

- Rust 定向测试：`board::tests`、`cpu::pipeline::tests`、`memory::cache`、`memory::system::tests`、`sim::tests`、`memory_transactions`、`platform_services`。
- 安装后检查：wheel 产物检查、strict mypy、15 条预期类型诊断、Traffic、裸机与流水线探针及 Spike 对照。
- 报告检查：`tests/e2e/reports.py` 验证真实事件/tick 预算报告、排空失败报告和冻结数值变更拒绝。排空失败在报告层注入有类型结果，真实写回故障在 Rust transport 测试覆盖。
- 冻结矩阵：`tests/e2e/experiments.py::check_matrix` 四配置十项自检及 Spike 对照通过，数值匹配 [唯一基线](../../tests/baselines/p2/matrix.json)。完整 blocking-none 报告通过 `tools/check_am_baseline.py`。
- 静态检查：Rust fmt、Clippy（lib/tests）、受影响 Python 文件的 Ruff、shell 语法及 diff 空白检查。

未执行全量 `check-p2`、OS 长前缀验收或 Git 提交。原生调用签名未变；新增结果类型定义于 Python `_types.py`，已验证安装后的可见性。
