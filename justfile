set positional-arguments

linux *args:
    bash tools/run-linux.sh linux "$@"

benchmark *args:
    bash tools/run-benchmark.sh "$@"

pgo:
    bash tools/build-pgo.sh
