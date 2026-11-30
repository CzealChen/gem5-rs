check-mvp:
    bash tools/check-mvp.sh

check-spike:
    bash tools/check-spike.sh

check-am:
    bash tools/check-am.sh

check-p2: check-mvp check-spike check-am

check-p2-baseline actual:
    python tools/check_p2_baseline.py tests/baselines/p2/microbench-test.json {{quote(actual)}}
