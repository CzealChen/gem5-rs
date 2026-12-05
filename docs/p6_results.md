# P6 五级核启动与交互终端

默认使用与 AM 性能评测相同的内存参数；缓存拓扑、时间单位与配置对照入口见[Linux 内存层次](linux-memory.md)。

性能配置的[自动与串口验收记录](observations/linux_performance_profile_2026-12-05.json)对应[自动启动串口](../target/linux/performance/linux.serial.log)和[命令往返串口](../target/linux/performance/shell.serial.log)。

使用[参考环境与冻结镜像](p6_reference.md#复现)。在仓库根目录运行以下命令，执行 BusyBox init 自动自检并关机。日常入口与输出见[运行索引](workflows.md)。

```sh
devenv --profile linux shell -- just linux
```

交互终端属于开发验收。先运行 `devenv --profile linux shell -- bash tools/run-linux.sh shell` 生成 shell 配置，再在同一目录打开终端。看到 `# ` 后可以输入命令，输入 `exec /sbin/check-linux` 执行用户态自检并关机。

```sh
target/release/linux-boot --stdio target/linux/system/shell.config.json target/linux/system/terminal.json
```

交互模式从终端接收输入，UART 输出立即显示，结束报告写入最后一个参数指定的文件。脚本模式使用配置中的输入，在 `target/linux/system/` 保存配置、逐字节串口记录和结构化报告。[冷启动检查](../tests/e2e/linux_loader.py)与[双命令终端测试](../tests/e2e/linux_terminal.py)从安装后的 Python wheel 运行。以下入口在缺少 shell 配置时会生成并验收 shell 配置。

```sh
devenv --profile linux shell -- bash tools/check-linux-terminal.sh
```

[镜像装载器](../src/board/p6.rs)验证各镜像足迹，在 Linux Image 中定位内置 initramfs 并报告其物理范围。[设备树校验](../src/board/p6/tree.rs)和[五级核装配](../src/board/graph/p6.rs)供命令行与[Python 启动配置](../python/gem5rs/_p6.py)共用。

## 观测

- [BusyBox init 验收](observations/linux_busybox_2026-12-04.json)：Mac 本机自动自检、脚本串口往返、真实终端输入与关机；镜像在 lizhirui 构建并通过 QEMU 参考检查。[完整串口](../target/linux/system/linux.serial.log)、[运行报告](../target/linux/system/linux.json)。

- [lizhirui 启动验收](observations/p6_boot_2026-12-04.json)：历史自定义 PID 1 镜像的源码身份、镜像身份、QEMU 对照与自检关机结果。该记录不代表当前 BusyBox init 镜像。

- [独立 S 态载荷](../workloads/linux/supervisor.S)通过 OpenSBI 识别 BASE、设置 TIME、等待委托的定时器中断，返回后调用 SRST。Linux 启动另外记录了 M、S、U 三态退休、从 U 态进入的定时器中断、用户系统调用，以及执行、读、写三类缺页。
- 用户态入口是 BusyBox init；装配见 [inittab](../workloads/linux/rootfs/etc/inittab) 与 [启动脚本](../workloads/linux/rootfs/etc/init.d/rcS)。[独立自检](../workloads/linux/user/selftest.c)通过 `/proc/1/exe` 核验 PID 1，退出状态交给 [自检关机入口](../workloads/linux/rootfs/sbin/check-linux)。[验收程序](../tools/linux.py)同时核验消息顺序、关机退出码和事务排空。
- [启动时序记录](observations/p6_boot_2026-12-03.json)给出验收配置、镜像清单与执行文件摘要、宿主耗时，以及固件、内核、用户态与关机各段的仿真 tick 和分层计数。两次重复启动的完整报告相同，关闭空闲挂起后只有调度事件数发生变化。边界采样见[启动统计](../src/boot_stats.rs)。
- 同一版本重跑了 P5 的 `p5-gshare-slots1` train 输入。配置、测量终点、各 ROI、分层计数和串口记录全部与[冻结基线](p5_results.md)相符。复跑的原始报告位于 `target/p6/system/p5-train.json`。

各阶段的独立复现命令见 [P6 计划](p6_plan.md#阶段验收入口)。
