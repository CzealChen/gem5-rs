from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass, replace
from itertools import pairwise
from multiprocessing import get_context
from pathlib import Path
from sys import argv

from am_benchmark import ROOT, BenchmarkMemory, prepare_guest
from checkpoint_steps import check_segmented_drain
from gem5rs import (
    AccessKind,
    DifftestConfig,
    Machine,
    OutOfOrderConfig,
    Paused,
    PipelineConfig,
    RunLimit,
    RunResult,
    SimulationError,
    StopReason,
    Sv39Config,
    Tick,
    am_test_platform,
)

DEFAULT_MEMORY = BenchmarkMemory.FIXED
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
    out_of_order: OutOfOrderConfig | None = None,
    memory: BenchmarkMemory = DEFAULT_MEMORY,
) -> tuple[Machine, RunLimit]:
    return prepare_guest(
        elf,
        am_test_platform(),
        memory=memory,
        five_stage=five_stage,
        pipeline=pipeline if five_stage else None,
        out_of_order=out_of_order,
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


def walk_interval(full: RunResult, kind: AccessKind) -> tuple[Tick, Tick]:
    pte = next(t for t in full.transactions if t.kind == kind)
    if (
        pte.accepted_at is None
        or pte.completed_at is None
        or pte.accepted_at >= pte.completed_at
    ):
        raise ValueError(f"expected a timed page table operation: {pte}")
    if kind == AccessKind.ATOMIC:
        assert pte.size_bytes == 8 and any(
            t.kind == AccessKind.PAGE_TABLE_READ
            and t.addr == pte.addr
            and t.completed_at is not None
            and t.completed_at <= pte.accepted_at
            for t in full.transactions
        ), pte
    return pte.accepted_at, pte.completed_at


@dataclass(frozen=True)
class WalkCase:
    elf: bytes
    five_stage: bool
    cached: bool
    memory: BenchmarkMemory = DEFAULT_MEMORY
    out_of_order: OutOfOrderConfig | None = None

    def build(
        self, reference: DifftestConfig | None = None
    ) -> tuple[Machine, RunLimit]:
        return configure(
            self.elf,
            self.five_stage,
            self.cached,
            True,
            reference,
            Sv39Config(),
            memory=self.memory,
            out_of_order=self.out_of_order,
        )


def restore_walk(case: WalkCase, saved: bytes, drained: Paused) -> RunResult:
    machine, limit = case.build()
    with machine.restore(saved) as resumed:
        if resumed.advance(events=0) != drained or resumed.checkpoint() != saved:
            raise ValueError("restored page walk boundary changed")
        restored = resumed.advance(events=limit.events)
        if not isinstance(restored, RunResult):
            raise TypeError("restored Sv39 session exhausted its event budget")
        return restored


def check_walk_drain(
    case: WalkCase, full: RunResult, compared: Machine, kind: AccessKind
) -> None:
    accepted, completed = walk_interval(full, kind)
    machine, limit = case.build()
    with machine.start() as session, compared.start() as observed:
        before = session.advance(events=limit.events, until=accepted)
        observed_before = observed.advance(events=limit.events, until=accepted)
        if (
            not isinstance(before, Paused)
            or before.tick != accepted
            or observed_before != before
        ):
            raise ValueError("Spike changed the page walk pause boundary")
        drained = session.drain(events=10_000)
        observed_drain = observed.drain(events=10_000)
        if (
            not isinstance(drained, Paused)
            or drained.events <= before.events
            or drained.tick < completed
        ):
            raise ValueError("drain did not finish the page table operation")
        if observed_drain != drained or observed.drain(events=1) != drained:
            raise ValueError(
                f"Spike changed the drain boundary: {observed_drain}, {drained}"
            )
        saved = session.checkpoint()
        try:
            observed.checkpoint()
        except SimulationError as error:
            if "observer" not in str(error):
                raise
        else:
            raise AssertionError("checkpoint discarded a live Spike observer")
        expected = session.advance(events=limit.events)
        actual = observed.advance(events=limit.events)
        if not isinstance(expected, RunResult) or not isinstance(actual, RunResult):
            raise TypeError("Sv39 session exhausted its event budget")
        if (
            actual.difftest is None
            or not actual.difftest.passed
            or replace(actual, difftest=None) != expected
        ):
            raise ValueError("Spike changed execution after page walk drain")
        check_variant(full, actual)
    check_segmented_drain(machine, before, drained, saved, expected, limit.events)
    with ProcessPoolExecutor(max_workers=1, mp_context=get_context("spawn")) as worker:
        restored = worker.submit(restore_walk, case, saved, drained).result()
        if restored != expected:
            raise ValueError(
                "restored Sv39 execution differs from in-place continuation"
            )


def check_walk_budget_and_latency(
    elf: bytes, full: RunResult, five_stage: bool, reference: DifftestConfig
) -> None:
    accepted, completed = walk_interval(full, AccessKind.PAGE_TABLE_READ)
    stop = Tick(accepted + 1)
    assert stop < completed
    machine, limits = WalkCase(elf, five_stage, False).build()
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


def check_out_of_order(
    elf: bytes, probe: str, machine_mode: bool, reference: DifftestConfig
) -> None:
    for cached in (False, True):
        config = OutOfOrderConfig(trap_latency=3, fetch_trap_latency=2, squash_width=2)
        case = WalkCase(elf, False, cached, out_of_order=config)
        if probe == "sv39":
            machine, limit = case.build(reference)
        else:
            machine, limit = configure(
                elf, False, cached, machine_mode, reference, None, out_of_order=config
            )
        result = machine.run(limit)
        assert result.stop_reason == StopReason.EXIT, (result.fault, result.failure)
        assert result.exit_code == 0 and result.drain_complete
        assert result.difftest is not None and result.difftest.passed
        assert result.difftest.compared == len(result.commits) - 1
        ooo = result.layers.cpus["cpu"].out_of_order
        assert ooo is not None and ooo.cycles > 0 and ooo.committed > 0
        assert sum(ooo.rob_occupancy.buckets.values()) == ooo.cycles
        assert result.layers.cpus["cpu"].pipeline is None
        if probe == "sv39":
            assert result.difftest.traps == 26, result.difftest
            mmu = result.layers.cpus["cpu"].translation
            assert mmu is not None and mmu.ptw_ad_updates > 0
            for kind in (AccessKind.PAGE_TABLE_READ, AccessKind.ATOMIC):
                check_walk_drain(case, result, machine, kind)
        elif probe == "privilege":
            assert result.difftest.traps == 15, result.difftest
            assert result.difftest.interrupts == 4, result.difftest
        else:
            counters = result.layers.transactions
            assert counters["load_reserved"] == 8
            assert counters["store_conditional_success"] == 3
            assert counters["store_conditional_failure"] == 6
            assert counters["atomic_rmw"] == 20
        if machine_mode:
            assert ooo.trap_wait_cycles > 0
        print(
            f"out-of-order {'L1' if cached else 'uncached'}: "
            f"{result.difftest.compared} Spike steps, {result.final_tick} ticks"
        )


def check(elf_path: Path, probe: str) -> None:
    machine_mode = probe in ("sv39", "privilege")
    elf = elf_path.read_bytes()
    reference = DifftestConfig(str(ROOT / "target/spike/adapter"))
    for five_stage in (False, True):
        for cached in (False, True):
            fixed = WalkCase(elf, five_stage, cached)
            if probe == "sv39":
                machine, limits = fixed.build(reference)
            else:
                machine, limits = configure(
                    elf, five_stage, cached, machine_mode, reference, None
                )
            result = machine.run(limits)
            assert result.stop_reason == StopReason.EXIT, (result.fault, result.failure)
            assert result.exit_code == 0 and result.drain_complete
            assert result.difftest is not None and result.difftest.passed
            assert result.difftest.compared == len(result.commits) - 1
            if machine_mode:
                ticks = result.layers.cpus["cpu"].csr_serialization_ticks
                assert ticks % am_test_platform().cpu_period == 0
                if not five_stage:
                    assert ticks == 0
                elif cached:
                    assert ticks > 0
                assert result.difftest.csr_compared >= len(result.commits)
                if probe == "privilege":
                    assert result.difftest.traps == 15, result.difftest
                    assert result.difftest.interrupts == 4, result.difftest
                    if five_stage:
                        recovery = result.layers.cpus["cpu"].pipeline
                        assert recovery is not None
                        assert (
                            recovery.recovery_started - recovery.recovery_completed == 1
                        )
                        assert (
                            sum(recovery.recovery.buckets.values())
                            == recovery.recovery_completed
                        )
                if probe == "sv39":
                    dram = replace(fixed, memory=BenchmarkMemory.NATIVE)
                    native, budget = dram.build(reference)
                    native_result = native.run(budget)
                    check_variant(result, native_result)
                    for kind in (AccessKind.PAGE_TABLE_READ, AccessKind.ATOMIC):
                        check_walk_drain(fixed, result, machine, kind)
                        check_walk_drain(dram, native_result, native, kind)
                    mmu = result.layers.cpus["cpu"].translation
                    assert mmu is not None
                    assert mmu.itlb_hits and mmu.dtlb_hits and mmu.ptw_ad_updates
                    assert mmu.itlb_misses and mmu.dtlb_misses and mmu.ptw_pte_reads
                    assert mmu.ptw_4k_leaves and mmu.ptw_2m_leaves and mmu.ptw_1g_leaves
                    assert mmu.itlb_invalidations == 3
                    assert mmu.dtlb_invalidations == 3
                    assert result.difftest.traps == 26, result.difftest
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
    check_out_of_order(elf, probe, machine_mode, reference)


if __name__ == "__main__":
    check(Path(argv[1]), argv[2])
