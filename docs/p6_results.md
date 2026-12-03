# P6 五级核启动与交互终端

使用[参考环境与冻结镜像](p6_reference.md#复现)。在仓库根目录运行以下命令，同时验收直接启动 PID 1 和先进入 BusyBox shell 的两条路径。

```sh
devenv --profile p6 shell -- just check-p6-linux
```

在同一目录打开终端，使用上一步生成的 shell 配置启动。看到 `# ` 后可以输入命令，输入 `exec /init` 执行用户态自检并关机。

```sh
target/release/p6-boot --stdio target/p6/system/shell.config.json target/p6/system/terminal.json
```

交互模式从终端接收输入，UART 输出立即显示，结束报告写入最后一个参数指定的文件。脚本模式使用配置中的输入，在 `target/p6/system/` 保存配置、逐字节串口记录和结构化报告。[冷启动检查](../tests/e2e/p6_loader.py)与[双命令终端测试](../tests/e2e/p6_stdio.py)从安装后的 Python wheel 运行。以下入口在缺少 shell 配置时会首先运行 `check-p6-linux`。

```sh
devenv --profile p6 shell -- just check-p6-terminal
```

[镜像装载器](../src/board/p6.rs)验证各镜像足迹，在 Linux Image 中定位内置 initramfs 并报告其物理范围。[设备树校验](../src/board/p6/tree.rs)和[五级核装配](../src/board/graph/p6.rs)供命令行与[Python 启动配置](../python/gem5rs/_p6.py)共用。

## 观测

- [独立 S 态载荷](../workloads/p6/supervisor.S)通过 OpenSBI 识别 BASE、设置 TIME、等待委托的定时器中断，返回后调用 SRST。Linux 启动另外记录了 M、S、U 三态退休、从 U 态进入的定时器中断、用户系统调用，以及执行、读、写三类缺页。
- [PID 1 自检](../workloads/p6/user/init.c)覆盖匿名页、fork 后的写时复制、执行 BusyBox、回收子进程以及定时睡眠。实测用户态的 `P6-INIT: PASS` 与内核的 `reboot: Power down` 可出现在同一行。UART 寄存器追踪显示内核写关机消息时，用户态的行尾仍在等待发送。[验收程序](../tools/p6_system.py)同时核验消息顺序、关机退出码和事务排空。
- [启动时序记录](observations/p6_boot_2026-12-03.json)给出验收配置、镜像清单与执行文件摘要、宿主耗时，以及固件、内核、用户态与关机各段的仿真 tick 和分层计数。两次重复启动的完整报告相同，关闭空闲挂起后只有调度事件数发生变化。边界采样见[启动统计](../src/boot_stats.rs)。
- 同一版本重跑了 P5 的 `p5-gshare-slots1` train 输入。配置、测量终点、各 ROI、分层计数和串口记录全部与[冻结基线](p5_results.md)相符。复跑的原始报告位于 `target/p6/system/p5-train.json`。

各阶段的独立复现命令见 [P6 计划](p6_plan.md#阶段验收入口)。
