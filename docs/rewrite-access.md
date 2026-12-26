# P7 同步内存访问与地址范围

[重写计划](rust_rewrite.md) · [系统接口及层次测试](../src/memory/system/functional.rs) · [公开接口验收](../tests/memory_data.rs)

`System::address_ranges(port)` 按物理请求端口查询当前可达的闭区间，逐跳求路由窗口与目标区间的交集。结果按起点排序，保留相邻目标的边界及最大物理地址。挂载后重新查询即可见变化，未实现主动变更通知。可达范围包含 MMIO，具体操作仍受目标能力限制。

`functional_access(&request)` 支持 RAM 读、取指、页表读和写，允许非对齐与跨缓存行的字节访问。`atomic_access(&request)` 同步返回结果和估算的 `Tick`。两者要求在途请求、指令同步及 CPU 写缓冲已经排空，有缓存时要求单一可写路径。读取叠加驻留数据，写入同步更新 RAM 和驻留副本并使重叠保留失效。两者都不执行 ISA AMO、LR/SC 或比较交换。

Atomic 模式支持固定延迟和分银行 RAM。延迟包含路径上的互连往返及缓存查询与数据开销，命中时停止累加，未命中计入安装、响应及下游服务。访问不推进事件队列，不分配新缓存行，不模拟争用、带宽排队、替换或预取。跨缓存行请求需拆分。地址和对齐等访问故障返回 `Fault`，延迟为零。未提供同步延迟的目标（包括原生 DRAM、Ramulator 和退出寄存器）在写入前返回错误。

定向验证在 `devenv shell -- env CARGO_TARGET_DIR=target/p5-check` 下运行。`cargo test --lib memory::system::functional` 通过 6 项，覆盖脏数据、保留、在途隔离、只读路径、路由范围以及两级缓存命中和未命中的 8 与 11 tick。`cargo test --test memory_data` 通过 5 项，验证范围边界、失败写入的数据完整性和直连 12 tick。拒绝退出寄存器写入后仅有请求源启动唤醒，系统在零拍空闲退出。
