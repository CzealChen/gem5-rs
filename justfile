check-mvp:
    bash tools/check-mvp.sh

check-spike:
    bash tools/check-spike.sh

check-am:
    bash tools/check-am.sh

check-p2: check-mvp check-spike check-am
