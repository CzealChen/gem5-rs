# gem5 的 PGO 构建边界

已核对 gem5 v25.0.0.1 的 [SConstruct](https://github.com/gem5/gem5/blob/v25.0.0.1/SConstruct)：`CCFLAGS_EXTRA` 与 `LINKFLAGS_EXTRA` 分别追加到编译和链接参数；`--gprof`／`--pprof` 是采样分析支持，不是 profile-use 优化开关。本地未编译或实测上游 gem5。

Clang 的流程为同一源码与构建目标下使用 `-fprofile-generate` 构建、运行真实训练负载、用匹配版本 llvm-profdata 合并，再使用 `-fprofile-use=<绝对路径>` 重建。参数需同时传给编译与链接阶段，构建期间生成的 profile 与真实训练进程的数据分开保存。上游用法以 [Clang PGO 文档](https://clang.llvm.org/docs/UsersManual.html#profile-guided-optimization)为准。

训练数据应覆盖实际使用的 CPU、经典缓存或 Ruby、设备和工作负载。KVM／Atomic 热身不能替代目标详细 CPU 的训练。客户机 ISA 与宿主 PGO 编译器是不同维度：模拟 RISC-V 不要求用 RISC-V 交叉编译器构建宿主 gem5。

保存未插桩基线并使用相同 gem5.opt／gem5.fast 类型、LTO、分配器及配置做顺序反转对照。保持语义统计与客户机输出一致，宿主性能相关统计允许不同。普通插桩 profile 在进程正常退出时写出，不以强制杀进程作为正常训练结束方式。

[gem5-rs 的实测](pgo-evaluation.md)不能外推为上游 gem5 的收益；训练集、编译器与现有内联布局均不同。
