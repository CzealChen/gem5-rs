# P8 单核 Sv39 翻译

[重写路线](rust_rewrite.md) · [机器态入口](../src/machine.rs) · [流水线接入](../src/cpu/pipeline/translation.rs)

[MMU](../src/machine/sv39.rs) 在指令和数据翻译间共享遍历名额。未取得名额的请求返回 `Busy`，不计入缺失。切换页表或执行地址翻译栅栏会让在途遍历过期。取消时仍统计已完成的 A/D 写入，禁止回填。

[TLB](../src/machine/sv39/tlb.rs) 保留快照中的数组形式和 LRU 顺序。并发遍历返回不同页大小时，同一地址空间内最后回填的映射替换所有重叠项。全局映射与所有 ASID 匹配。该策略不免除软件在修改页表后执行 `SFENCE.VMA` 的责任。

[遍历器](../src/machine/sv39/walker.rs) 由内存响应推进。页表读取和 A/D 比较交换走原有内存端口。比较失败后从根重试，保留首次开始时间。CPU 仍负责请求标识、重定向和同页取指等待。仅支持单阶段 Sv39，保存快照前须排空遍历。

## 定向验证

机器态 14 项与流水线 15 项均通过。重叠回填用例在修复前因定向失效后仍命中旧小页而失败。

[机器态用例](../src/machine/sv39_tests.rs) 覆盖重叠回填后定向失效、权限、故障、替换、快照和 CAS 重试。[流水线用例](../src/cpu/pipeline/translation.rs) 覆盖同页合并、资源冲突、重定向、外部停止与访存。

```sh
devenv shell -- env CARGO_TARGET_DIR=target/p5-check cargo test --lib machine::sv39_tests
devenv shell -- env CARGO_TARGET_DIR=target/p5-check cargo test --lib cpu::pipeline::translation
```
