set positional-arguments

test:
    bash tools/check-all.sh
    bash tools/check-spike.sh
    bash tools/check-am.sh
    bash tools/check-memory-profiles.sh
    python -m tests.e2e.workflows benchmark

benchmark *args:
    bash tools/run-benchmark.sh "$@"

pgo:
    bash tools/build-pgo.sh
