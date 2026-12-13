set positional-arguments

linux *args:
    bash tools/run-linux.sh linux "$@"

linux-block:
    bash tools/check-linux-block.sh
    python -m tests.e2e.p6_block target/linux/block

linux-dma:
    bash workloads/linux/build.sh target/linux/dma --dma
    python -m tests.e2e.p6_dma target/linux/dma --driver

benchmark *args:
    bash tools/run-benchmark.sh "$@"

pgo:
    bash tools/build-pgo.sh
