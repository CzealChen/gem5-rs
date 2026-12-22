#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
host=$(rustc -vV | awk '/^host:/ {print $2}')
llvm=$(rustc -vV | awk '/^LLVM version:/ {print $3}')
profdata=${LLVM_PROFDATA:?Run devenv --profile pgo shell -- just pgo}
version=$("$profdata" --version | awk '/LLVM version/ {print $3}')
if [[ -z "$llvm" || "${version%%-*}" != "$llvm" ]]; then
    printf 'Expected llvm-profdata for LLVM %s, got %s\n' "$llvm" "$version" >&2
    exit 1
fi
export GEM5RS_REPO_ROOT="$PWD"
mkdir -p target
work=$(mktemp -d "$PWD/target/pgo.XXXXXXXX")
mkdir "$work"/{raw,generate,optimized}
for phase in generate optimized; do
    if [[ "$phase" == generate ]]; then
        flag="-Cprofile-generate=$work/raw"
    else
        "$profdata" merge -o "$work/training.profdata" "$work"/raw/training-*.profraw
        flag="-Cprofile-use=$work/training.profdata"
    fi
    package="$work/$phase"
    RUSTFLAGS="${RUSTFLAGS:-} $flag" CARGO_TARGET_DIR="$work/build-$phase" \
        bash tools/install-wheel.sh "$package" --release --target "$host"
    cp tools/{benchmark,am_benchmark,memory_experiments,check_am_baseline}.py tests/e2e/{dma,installed,checkpoint_steps}.py "$package/"
    mkdir -p "$package/reference"
    cp tools/reference/frozen_microbench.py "$package/reference/"
    (
        cd "$package"
        if [[ "$phase" == generate ]]; then
            export LLVM_PROFILE_FILE="$work/raw/training-%m-%p.profraw"
        else
            python -Es installed.py
        fi
        for memory in fixed native_dram ramulator; do
            python -Es benchmark.py --memory "$memory" --input test --warmups 0 --repeats 1 --output "$memory.json"
        done
        python -Es dma.py "$package/dma.json"
    )
done
printf 'Optimized package: %s/optimized\n' "${work#"$PWD"/}"
