from dataclasses import replace
from itertools import pairwise
from pathlib import Path
from sys import argv

from am_benchmark import ROOT, prepare_guest
from gem5rs import (
    AccessKind,
    DifftestConfig,
    Machine,
    PipelineConfig,
    RunLimit,
    RunResult,
    StopReason,
    Sv39Config,
    Tick,
    am_test_platform,
)

PIPELINE = PipelineConfig(fetch_depth=4, store_capacity=4)


def configure(
    elf: bytes,
    five_stage: bool,
    cached: bool,
    machine_mode: bool,
    reference: DifftestConfig | None,
    sv39: Sv39Config | None,
    *,
    pipeline: PipelineConfig = PIPELINE,
) -> tuple[Machine, RunLimit]:
    return prepare_guest(
        elf,
        am_test_platform(),
        five_stage=five_stage,
        pipeline=pipeline if five_stage else None,
        ram_latency=Tick(13_000),
        l1=cached,
        difftest=reference,
        trace=True,
        machine_mode=machine_mode,
        sv39=sv39,
    )


def check_variant(baseline: RunResult, variant: RunResult) -> None:
    assert variant.stop_reason == StopReason.EXIT and variant.exit_code == 0
    assert variant.drain_complete
    assert variant.difftest is not None and variant.difftest.passed, variant.failure
    assert variant.difftest.compared == len(variant.commits) - 1
    for expected, actual in zip(baseline.commits, variant.commits, strict=True):
        assert (actual.pc, actual.instruction, actual.writeback) == (
            expected.pc,
            expected.instruction,
            expected.writeback,
        )


def check_walk_budget_and_latency(
    elf: bytes, full: RunResult, five_stage: bool, reference: DifftestConfig
) -> None:
    pte = next(t for t in full.transactions if t.kind == AccessKind.PAGE_TABLE_READ)
    assert pte.accepted_at is not None and pte.completed_at is not None
    stop = Tick(pte.accepted_at + 1)
    assert stop < pte.completed_at
    machine, limits = configure(elf, five_stage, False, True, None, Sv39Config())
    bounded = machine.run(replace(limits, ticks=stop, drain_events=0))
    assert bounded.stop_reason == StopReason.TICK_LIMIT and bounded.final_tick == stop
    assert bounded.commits == tuple(c for c in full.commits if c.at <= stop)
    assert any(
        t.kind == AccessKind.PAGE_TABLE_READ and t.completed_at is None
        for t in bounded.transactions
    )
    assert bounded.outstanding > 0 and bounded.exit_code is None
    for config, expect_slower in (
        (Sv39Config(instruction_lookup_cycles=4), True),
        (Sv39Config(data_lookup_cycles=4), True),
        (Sv39Config(instruction_lookup_cycles=0, walkers=1), False),
    ):
        machine, limits = configure(elf, five_stage, False, True, reference, config)
        variant = machine.run(limits)
        check_variant(full, variant)
        if not five_stage and expect_slower:
            assert variant.final_tick > full.final_tick, (
                config,
                variant.final_tick,
                full.final_tick,
            )


def check(elf_path: Path, probe: str) -> None:
    machine_mode = probe in ("sv39", "privilege")
    elf = elf_path.read_bytes()
    reference = DifftestConfig(str(ROOT / "target/spike/adapter"))
    for five_stage in (False, True):
        for cached in (False, True):
            machine, limits = configure(
                elf,
                five_stage,
                cached,
                machine_mode,
                reference,
                Sv39Config() if probe == "sv39" else None,
            )
            result = machine.run(limits)
            assert result.stop_reason == StopReason.EXIT, (result.fault, result.failure)
            assert result.exit_code == 0 and result.drain_complete
            assert result.difftest is not None and result.difftest.passed
            assert result.difftest.compared == len(result.commits) - 1
            if machine_mode:
                assert result.difftest.traps > 0
                assert result.difftest.csr_compared >= len(result.commits)
                if probe == "privilege" and five_stage:
                    recovery = result.layers.cpus["cpu"].pipeline
                    assert recovery is not None
                    assert recovery.recovery_started - recovery.recovery_completed == 1
                    assert (
                        sum(recovery.recovery.buckets.values())
                        == recovery.recovery_completed
                    )
                if probe == "sv39":
                    mmu = result.layers.cpus["cpu"].translation
                    assert mmu is not None
                    assert mmu.itlb_hits and mmu.dtlb_hits and mmu.ptw_ad_updates
                    assert mmu.itlb_misses and mmu.dtlb_misses and mmu.ptw_pte_reads
                    assert mmu.ptw_4k_leaves and mmu.ptw_2m_leaves and mmu.ptw_1g_leaves
                    assert mmu.itlb_invalidations == 3
                    assert mmu.dtlb_invalidations == 2
                    assert result.difftest.traps == 13
                    counters = result.layers.transactions
                    assert counters["load_reserved"] == 5
                    assert counters["store_conditional_success"] == 2
                    assert counters["store_conditional_failure"] == 4
                    assert counters["reservation_write_invalidations"] == 3
                    assert counters["atomic_rmw"] == 0
                    if five_stage:
                        predicted, budget = configure(
                            elf,
                            True,
                            cached,
                            True,
                            reference,
                            Sv39Config(),
                            pipeline=replace(PIPELINE, btb_entries=4096),
                        )
                        check_variant(result, predicted.run(budget))
                    if not cached:
                        check_walk_budget_and_latency(
                            elf, result, five_stage, reference
                        )
            else:
                counters = result.layers.transactions
                assert counters["load_reserved"] == 8
                assert counters["store_conditional_success"] == 3
                assert counters["store_conditional_failure"] == 6
                assert counters["reservation_write_invalidations"] == 2
                assert counters["atomic_rmw"] == 20
                stalls = result.layers.cpus["cpu"].arithmetic_stall_ticks
                assert (stalls > 0) == five_stage
                if five_stage and cached:
                    alternate, limit = configure(
                        elf,
                        True,
                        True,
                        False,
                        reference,
                        None,
                        pipeline=replace(PIPELINE, mem_load_bypass=False),
                    )
                    delayed = alternate.run(limit)
                    check_variant(result, delayed)
                    pipeline = delayed.layers.cpus["cpu"].pipeline
                    assert pipeline is not None
                    assert pipeline.bypass["mem_load"].branch_rs1 == 0
                    assert pipeline.bypass["wb_load"].branch_rs1 > 0
                    period = am_test_platform().cpu_period
                    sc_branches = [
                        b.at - a.at
                        for a, b in pairwise(delayed.commits)
                        if a.instruction & 0xF800007F == 0x1800002F
                        and b.instruction & 0x7F == 0x63
                    ]
                    assert sc_branches and min(sc_branches) == 2 * period
            print(
                f"{'five-stage' if five_stage else 'blocking'} "
                f"{'L1' if cached else 'uncached'}: "
                f"{result.difftest.compared} Spike steps, {result.final_tick} ticks"
            )


if __name__ == "__main__":
    check(Path(argv[1]), argv[2])
