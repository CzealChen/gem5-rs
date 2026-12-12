# PGO 备选构建

PGO 是可选的宿主编译策略，不改变模拟模型或默认 Cargo 配置。当前 Python wheel 的已测产物、运行入口与适用边界见[PGO 实验](research/pgo-evaluation.md)；上游 gem5 的构建接口见[gem5 PGO](research/gem5-pgo.md)。

## Python wheel

运行 `devenv shell -- just pgo`。若 sysroot 缺少匹配工具，在仓库根目录用 `LLVM_PROFDATA="$PWD/tools/llvm/bin/llvm-profdata" devenv shell -- just pgo` 指向实际安装位置。工具来源见[匹配工具链](#匹配工具链)。

[构建与训练](../tools/build-pgo.sh)复用[隔离安装](../tools/install-wheel.sh)。输出目录包括采集包、训练数据和优化包。使用末行打印的相对目录作为 `package`，在同一源码下测量未参与训练的完整输入。

```sh
devenv shell -- env GEM5RS_REPO_ROOT="$PWD" python -Es "$package/benchmark.py" --input train --memory native_dram --warmups 0 --repeats 1 --output "$package/train.json"
```

## 更高层的入口

[cargo-pgo 0.3.0](https://docs.rs/crate/cargo-pgo/0.3.0)封装 Cargo 的采集和优化阶段，可代替手动设置 RUSTFLAGS、合并 profile；底层仍需要匹配版本的 llvm-profdata。对于独立可执行文件，其接口为 `cargo pgo run -- --bin linux-boot -- <配置文件>`，随后执行 `cargo pgo optimize -- --bin linux-boot`。该工具尚未在本项目安装或验收。

上游列出的命令入口为 Cargo build/run/test/bench，没有将 maturin wheel 打包列为直接支持入口。因此不能用 CLI 构建成功代替 Python wheel 的优化与安装验收。项目默认交付仍沿用 maturin；高层自动化应封装工具链匹配、训练、合并和打包，不让调用者管理 profraw/profdata 路径，也不重写 LLVM 的 profile 格式处理。

## Rust 构建流程

rustc 使用 LLVM 的执行频率记录，通过 `RUSTFLAGS` 将 `-Cprofile-generate` 或 `-Cprofile-use` 传入 Cargo；使用 maturin 构建原生 Python 包时，这些参数同样生效。先构建采集版本并运行代表性任务，再合并 profile，最后重新编译无采集计数的优化版本。

以下是独立 `linux-boot` 可执行文件的命令模板，不是已评测 wheel 的重建命令。先进入 `devenv shell`，在仓库根目录执行，并将 `profdata` 与配置文件路径替换为实际位置：

```sh
pgo_work="$PWD/target/pgo-cli"
rust_host="$(rustc -vV | sed -n 's/^host: //p')"
profdata=./tools/llvm/bin/llvm-profdata
mkdir -p "$pgo_work/raw"

CARGO_TARGET_DIR="$pgo_work/generate" \
RUSTFLAGS="-Cprofile-generate=$pgo_work/raw" \
cargo build --release --locked --target "$rust_host" --bin linux-boot

LLVM_PROFILE_FILE="$pgo_work/raw/training-%m-%p.profraw" \
"$pgo_work/generate/$rust_host/release/linux-boot" ./target/pgo-cli/config.json

"$profdata" merge "$pgo_work"/raw/training-*.profraw \
  -o "$pgo_work/training.profdata"

CARGO_TARGET_DIR="$pgo_work/use" \
RUSTFLAGS="-Cprofile-use=$pgo_work/training.profdata -Cllvm-args=-pgo-warn-missing-function" \
cargo build --release --locked --target "$rust_host" --bin linux-boot
```

优化后的可执行文件位于 `target/pgo-cli/use/<宿主 triple>/release/linux-boot`。显式指定宿主 target，使 RUSTFLAGS 作用于目标产物，避免将构建脚本和过程宏的宿主执行混入训练。两阶段保持源码位置、features、目标和其他优化参数相同；profile 路径使用绝对路径。

命令中的 RUSTFLAGS 仅作用于对应构建命令，不写入 `.cargo/config.toml`，普通构建目录也不被覆盖。每次独立训练使用新目录，避免合并历史 profile。训练正常退出后再合并，最终性能测量只使用 profile-use 产物。

## 匹配工具链

用 `rustc -vV` 查看 rustc 内置的 LLVM 版本，并选择匹配的 `llvm-profdata`。本项目以 devenv 中的编译器为准，不能将系统 rustup 的工具与它随意混用。

独立使用 rustup 管理 Rust 的项目，可以安装同一工具链的 `llvm-tools-preview` 组件，工具位于该工具链 sysroot 的 `lib/rustlib/<宿主 triple>/bin/llvm-profdata`。本项目本次使用的匹配工具来源及摘要保存在[实验记录](observations/pgo_iteration_2026-12-05.json)。

## 采纳条件

训练应覆盖实际使用的模型和配置，并以未参与训练的负载检查泛化。保留普通 release 基线，核对客户机输出、模拟时序、统计与排空，再进行无插桩顺序反转对照。源码、工具链或负载分布变化后重新训练和验证；PGO 的编译参数不能保证固定加速幅度。

上游参考：[rustc PGO 指南](https://doc.rust-lang.org/rustc/profile-guided-optimization.html)。
