check-mvp:
    bash tools/check-mvp.sh

check-spike:
    bash tools/check-spike.sh

check-am:
    bash tools/check-am.sh

check-p2: check-mvp check-spike check-am

check-p2-baseline actual:
    python tools/check_p2_baseline.py tests/baselines/p2/microbench-test.json {{quote(actual)}}

check-p3-memory:
    maturin develop --release --locked
    PYTHONPATH=tools python tests/e2e/p3_memory.py

check-p3:
    bash tools/check-p3.sh

p3-sweep:
    bash tools/check-p3.sh --sweep

check-p4:
    bash tools/check-p4.sh

check-p5:
    bash tools/check-p5.sh
