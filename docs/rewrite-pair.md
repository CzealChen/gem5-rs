# P9 微基准配对

[工具](../tools/p9_pair.py)在安装后的 Rust 绑定上运行冻结 test，读取历史官方 O3 或指定参考目录，分别报告区间计数首差与历史本地退休摘要首差。详见[实测、身份及复验命令](observations/rust-p9.md)。

[独立用例](../tests/test_p9_pair.py)两项通过，包括异参数拒绝。使用归档原始文件另行验证外部目录入口。两个 Python 文件均通过 `ruff check`、`ruff format --check` 和 `mypy --strict`。Darwin 未运行官方 gem5，官方统计仅支持区间级判断。
