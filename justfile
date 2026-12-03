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

check-p6-boot:
    bash tools/check-p6-boot.sh

check-p6-privilege:
    cargo test --locked --offline --lib machine::
    cargo test --locked --offline --lib cpu::pipeline::frontend::
    bash tools/check-p6-core.sh privilege

check-p6-ma:
    cargo test --locked --offline --lib riscv::multiply::
    cargo test --locked --offline --lib configured_multiply_and_divide
    cargo test --locked --offline --lib memory::cache::
    cargo test --locked --offline --test memory_transactions atomic::
    bash tools/check-p6-core.sh ma
