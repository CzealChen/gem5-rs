set positional-arguments

test:
    bash tools/check-all.sh
    bash tools/check-spike.sh
    bash tools/check-am.sh
    bash tools/check-memory-profiles.sh
    python -m tests.e2e.workflows benchmark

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
