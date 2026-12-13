"""Compare both installed-wheel ELF runs with the real Spike interpreter."""

import argparse
import struct
from concurrent.futures import ProcessPoolExecutor
from dataclasses import replace
from itertools import product
from multiprocessing import get_context
from pathlib import Path

from gem5rs import (
    AccessKind,
    Address,
    AddressRange,
    BlockingCore,
    Board,
    Cache,
    Exit,
    FiveStageCore,
    FixedRam,
    Interconnect,
    L1Cache,
    Machine,
    NativeDram,
    Paused,
    PipelineConfig,
    RamulatorRam,
    Read,
    RequestOut,
    RunLimit,
    RunResult,
    SimulationError,
    StopReason,
    Tick,
    Traffic,
)
from spike_trace import (
    EXIT_ADDRESS,
    RAM_BASE,
    RAM_SIZE,
    Commit,
    ReferenceTrace,
    compare_trace,
    run_spike,
)

LIMIT = RunLimit(events=10_000)
CYCLE = Tick(2)
ZERO_LATENCY = Tick(0)
EXIT_LATENCY = Tick(1)
REFERENCE_PIPELINE = PipelineConfig()


def build(
    elf: bytes,
    latency: Tick,
    cycle: Tick = CYCLE,
    *,
    five_stage: bool = False,
    pipeline: PipelineConfig = REFERENCE_PIPELINE,
    icache_sets: int = 32,
    dcache_data_latency: Tick = ZERO_LATENCY,
    competing_read: Tick | None = None,
    network: bool = False,
    l1: bool = False,
    l2: bool = False,
    dram: NativeDram | RamulatorRam | None = None,
) -> Machine:
    board = Board()
    stack = Address(RAM_BASE + RAM_SIZE - 16)
    outputs: tuple[RequestOut, ...]
    core = board.add(
        FiveStageCore(elf, stack, cycle, pipeline=pipeline)
        if five_stage
        else BlockingCore(elf, stack, cycle),
        name="core",
    )
    outputs = (core.ifetch, core.daccess)
    ram = board.add(dram or FixedRam(RAM_SIZE, latency, capacity=1), name="ram")
    exit_port = board.add(Exit(Address(EXIT_ADDRESS), width_bytes=4), name="exit")
    ram_window = AddressRange(Address(RAM_BASE), RAM_SIZE)
    ranges = [ram_window, AddressRange(Address(EXIT_ADDRESS), 4)]
    if network:
        router = board.add(
            Interconnect(len(outputs), ranges, capacity=2, response_latency=Tick(2))
        )
        memory_bus = board.add(
            Interconnect(1, [ram_window], capacity=1, response_latency=Tick(3))
        )
        board.connect(router.outputs[0], memory_bus.inputs[0])
        board.connect(memory_bus.outputs[0], ram.input)
    else:
        router = board.add(
            Interconnect(len(outputs) + int(competing_read is not None), ranges)
        )
        if competing_read is not None:
            traffic = board.add(Traffic([Read(competing_read, Address(RAM_BASE), 1)]))
            board.connect(traffic.requests, router.inputs[-1])
        if l2:
            shared = board.add(
                Cache(
                    ram_window,
                    sets=2,
                    ways=2,
                    demand_slots=4,
                    mshrs=2,
                    targets_per_mshr=2,
                    writeback_slots=2,
                ),
                name="l2",
            )
            board.connect(router.outputs[0], shared.input)
            board.connect(shared.requests, ram.input)
        else:
            board.connect(router.outputs[0], ram.input)
    for index, (output, ingress) in enumerate(
        zip(outputs, router.inputs[: len(outputs)], strict=True)
    ):
        if l1:
            cache = board.add(
                L1Cache(
                    ram_window,
                    read_only=index == 0,
                    data_latency=ZERO_LATENCY if index == 0 else dcache_data_latency,
                    sets=icache_sets if index == 0 else 32,
                    observe=()
                    if index == 0
                    else (Address(RAM_BASE + 2048), Address(RAM_BASE + 3072)),
                ),
                name="i" if index == 0 else "d",
            )
            board.connect(output, cache.input)
            output = cache.requests
        board.connect(output, ingress)
    board.connect(router.outputs[1], exit_port.input)
    return board.build()


def architectural_trace(run: RunResult) -> tuple[Commit, ...]:
    return tuple(
        Commit(
            commit.pc,
            commit.instruction,
            None
            if commit.writeback is None
            else (commit.writeback.register, commit.writeback.value),
        )
        for commit in run.commits
    )


def check_timing(run: RunResult, ref: ReferenceTrace, latency: Tick) -> int:
    # Reference instruction words identify the data operations independently of
    # the simulator's counters. Each instruction pays fetch + cycle, and loads
    # and stores pay one extra service. An exit store pays the MMIO service.
    tick = reads = writes = 0
    ref_commits = (*ref.commits, ref.exit_commit)
    transactions = iter(run.transactions)
    for index, (expected, actual) in enumerate(
        zip(ref_commits, run.commits, strict=True)
    ):
        fetch = next(transactions, None)
        assert fetch is not None, f"commit[{index}]: expected fetch"
        assert (fetch.kind, fetch.addr, fetch.size_bytes) == (
            AccessKind.FETCH,
            expected.pc,
            4,
        ), (index, fetch)
        assert (fetch.accepted_at, fetch.completed_at) == (tick, tick + latency), (
            index,
            fetch,
        )
        assert (fetch.data, fetch.fault) == (
            expected.instruction.to_bytes(4, "little"),
            None,
        ), (index, fetch)
        tick += ((latency + CYCLE - 1) // CYCLE + 1) * CYCLE
        opcode = expected.instruction & 0x7F
        if opcode in (0x03, 0x23):
            kind = AccessKind.READ if opcode == 0x03 else AccessKind.WRITE
            reads += kind is AccessKind.READ
            writes += kind is AccessKind.WRITE
            service = EXIT_LATENCY if index == len(ref.commits) else latency
            data = next(transactions, None)
            assert data is not None, f"commit[{index}]: expected {kind}"
            width = 1 << ((expected.instruction >> 12) & 3)
            assert (
                data.kind,
                data.size_bytes,
                data.accepted_at,
                data.completed_at,
                data.fault,
            ) == (kind, width, tick, tick + service, None), (index, data)
            if index == len(ref.commits):
                assert (data.addr, data.data) == (EXIT_ADDRESS, None), data
            else:
                assert RAM_BASE <= data.addr < RAM_BASE + RAM_SIZE, data
            tick += (service + CYCLE - 1) // CYCLE * CYCLE
        assert actual.at == tick, (index, actual.at, tick)

    assert next(transactions, None) is None, (
        "Unexpected response after the terminal store"
    )
    assert run.final_tick == tick, (run.final_tick, tick)
    stats = run.stats
    count = len(ref_commits)
    assert (stats.fetches, stats.reads, stats.writes, stats.committed) == (
        count,
        reads,
        writes,
        count,
    ), stats
    assert (stats.accepted, stats.rejected, stats.retries) == (
        count + reads + writes,
        0,
        0,
    ), stats
    return count + reads + writes - 1


def check_cpu_errors() -> None:
    # One executable PT_LOAD containing an illegal instruction at the entry.
    header = struct.pack(
        "<16sHHIQQQIHHHHHH",
        b"\x7fELF\x02\x01\x01",
        2,
        243,
        1,
        RAM_BASE,
        64,
        0,
        0,
        64,
        56,
        1,
        0,
        0,
        0,
    )
    segment = struct.pack("<IIQQQQQQ", 1, 5, 120, RAM_BASE, RAM_BASE, 4, 4, 4)
    elf = header + segment + b"\xff" * 4
    run = build(elf, Tick(3)).run(LIMIT)
    assert run.stop_reason == StopReason.FAULT and run.fault is not None
    assert (run.fault.pc, run.fault.reason, run.final_tick) == (
        RAM_BASE,
        "IllegalInstruction(4294967295)",
        6,
    )
    try:
        build(elf, Tick(3), Tick((1 << 64) - 1)).run(LIMIT)
    except SimulationError as error:
        assert "execution tick overflow" in str(error)
    else:
        raise AssertionError("Expected an overflowing CPU execution tick diagnostic")


def check_elf(path: Path, expected_ticks: tuple[int, int]) -> None:
    reference = run_spike(path)
    elf = path.read_bytes()
    runs: list[RunResult] = []
    for latency in (Tick(3), Tick(7)):
        aligned = build(elf, latency, Tick(1)).run(LIMIT)
        buffered = build(elf, latency, Tick(1), network=True).run(LIMIT)
        assert buffered.stop_reason == StopReason.EXIT and buffered.exit_code == 0
        assert compare_trace(reference, architectural_trace(buffered)) is None
        # All accesses except the final Exit store use both response links.
        assert (
            buffered.final_tick
            == aligned.final_tick + (len(aligned.transactions) - 1) * 5 + 2
        )
        assert [(x.id, x.kind, x.addr, x.data) for x in buffered.transactions] == [
            (x.id, x.kind, x.addr, x.data) for x in aligned.transactions
        ]
        rounded = build(elf, latency).run(LIMIT)
        assert compare_trace(reference, architectural_trace(rounded)) is None
        assert all(commit.at % CYCLE == 0 for commit in rounded.commits)
        assert rounded.commits[0].at == ((latency + CYCLE - 1) // CYCLE + 1) * CYCLE
        machine = build(elf, latency)
        run = machine.run(LIMIT)
        runs.append(run)
        fetches = [tx for tx in run.transactions if tx.kind == AccessKind.FETCH]
        boundary = fetches[len(fetches) // 2].delivered_at
        assert boundary is not None
        with machine.start() as original:
            pause = original.advance(events=LIMIT.events, until=boundary)
            assert isinstance(pause, Paused) and pause.tick == boundary
            saved = original.checkpoint()
            assert isinstance(saved, bytes)
            assert original.advance(events=LIMIT.events) == run
        with machine.restore(saved) as restored:
            assert restored.advance(events=0) == pause
            assert restored.advance(events=LIMIT.events) == run
        try:
            machine.restore(saved[:-1])
        except SimulationError:
            pass
        else:
            raise AssertionError("truncated checkpoint accepted")
        diff = compare_trace(reference, architectural_trace(run))
        stats = run.stats
        print(
            f"{path.name} (RAM latency={latency}): {run.stop_reason}, code={run.exit_code}, "
            f"commits={len(run.commits)}, tick={run.final_tick}, fetches={stats.fetches}, "
            f"reads={stats.reads}, writes={stats.writes}, accepted={stats.accepted}, "
            f"rejected={stats.rejected}, retries={stats.retries}; Spike: {diff or 'match'}",
            flush=True,
        )
        assert diff is None, diff
        assert (run.stop_reason, run.exit_code, run.fault) == (
            StopReason.EXIT,
            0,
            None,
        ), (run.stop_reason, run.exit_code, run.fault)
        assert run.exit_code == reference.exit_code, reference.exit_code
        ram_accesses = check_timing(run, reference, latency)
        assert run == machine.run(LIMIT), f"{path.name} replay changed the run result"

    fast, slow = runs
    assert (fast.final_tick, slow.final_tick) == expected_ticks, path.name
    assert architectural_trace(fast) == architectural_trace(slow), (
        "Changing RAM latency changed commits"
    )
    fast_responses = tuple((tx.addr, tx.kind, tx.data) for tx in fast.transactions)
    slow_responses = tuple((tx.addr, tx.kind, tx.data) for tx in slow.transactions)
    assert fast_responses == slow_responses, "Changing RAM latency changed responses"
    assert slow.final_tick - fast.final_tick == (7 - 3) * ram_accesses


def check_cache_probes(directory: Path) -> None:
    for name, hits, misses, writebacks in (
        ("dcache_reuse", 2, 1, 0),
        ("dcache_conflict", 0, 3, 0),
        ("dirty_evict", 0, 2, 1),
    ):
        path = directory / f"{name}.elf"
        reference = run_spike(path)
        run = build(path.read_bytes(), Tick(3), network=True, l1=True).run(LIMIT)
        assert run.stop_reason == StopReason.EXIT and run.exit_code == 0
        assert compare_trace(reference, architectural_trace(run)) is None
        stats = run.caches["d"]
        assert (stats.hits, stats.misses, stats.writebacks, stats.bypasses) == (
            hits,
            misses,
            writebacks,
            1,
        )
        if name == "dirty_evict":
            assert [(b.backing, b.coherent) for b in run.observations["d"]] == [
                (65, 65),
                (0, 66),
            ]


def checkpoint_machine(elf: bytes, native: bool, pipeline: PipelineConfig) -> Machine:
    return build(
        elf,
        Tick(10),
        Tick(1000) if native else CYCLE,
        five_stage=True,
        pipeline=pipeline,
        l1=True,
        l2=True,
        dram=NativeDram(RAM_SIZE, 10**12) if native else None,
    )


def resume_pipeline(
    elf: bytes, native: bool, pipeline: PipelineConfig, saved: bytes, drained: Paused
) -> RunResult:
    with checkpoint_machine(elf, native, pipeline).restore(saved) as resumed:
        assert resumed.advance(events=0) == drained
        result = resumed.advance(events=100_000)
        assert isinstance(result, RunResult)
        return result


def check_pipeline_checkpoint(directory: Path) -> None:
    elf = (directory / "loop.elf").read_bytes()
    reference = run_spike(directory / "loop.elf")
    default = PipelineConfig.performance()
    delayed_pipeline = replace(
        default,
        lookup_interval=2,
        feedback_cycles=3,
        alu_cycles=3,
        mem_load_bypass=False,
        suspend_idle=True,
        fetch_buffer_entries=4,
    )
    with ProcessPoolExecutor(max_workers=1, mp_context=get_context("spawn")) as worker:
        for native, pipeline in product((False, True), (default, delayed_pipeline)):
            with checkpoint_machine(elf, native, pipeline).start() as session:
                before = session.advance(events=300)
                assert isinstance(before, Paused)
                drained = session.drain(events=10_000)
                assert isinstance(drained, Paused) and drained.events >= before.events
                saved = session.checkpoint()
                mismatch = replace(
                    pipeline, mem_load_bypass=not pipeline.mem_load_bypass
                )
                try:
                    checkpoint_machine(elf, native, mismatch).restore(saved)
                except SimulationError as error:
                    assert "checkpoint configuration or ELF mismatch" in str(error)
                else:
                    raise AssertionError(
                        "checkpoint accepted different load forwarding"
                    )
                expected = session.advance(events=100_000)
                assert isinstance(expected, RunResult) and expected.exit_code == 0
                assert compare_trace(reference, architectural_trace(expected)) is None
            assert (
                worker.submit(
                    resume_pipeline, elf, native, pipeline, saved, drained
                ).result()
                == expected
            )


def check_pipeline(directory: Path) -> None:
    for name in (
        "alu_chain",
        "alu_independent",
        "load_use",
        "branch_pattern",
        "ifetch_squash",
    ):
        path = directory / f"{name}.elf"
        reference = run_spike(path)
        for cached in (False, True):
            run = build(
                path.read_bytes(),
                Tick(7),
                Tick(1),
                five_stage=True,
                l1=cached,
                icache_sets=1,
            ).run(LIMIT)
            assert run.stop_reason == StopReason.EXIT and run.exit_code == 0, run.fault
            assert compare_trace(reference, architectural_trace(run)) is None
            if name == "ifetch_squash" and cached:
                # The jump at the last word of A fetches B speculatively.
                jump = next(
                    c
                    for c in run.commits
                    if c.pc % 32 == 28 and c.instruction & 127 == 0x6F
                )
                a, b = jump.pc - 28, jump.pc + 4
                assert all(c.pc != b for c in run.commits)
                visits = [tx for tx in run.transactions if tx.addr == a]
                wrong = next(tx for tx in run.transactions if tx.addr == b)
                assert wrong.accepted_at is not None and wrong.completed_at is not None
                assert (
                    visits[1].accepted_at is not None
                    and visits[1].completed_at is not None
                )
                assert wrong.accepted_at < jump.at <= wrong.completed_at
                assert len(visits) == 2
                assert visits[1].accepted_at >= wrong.completed_at
                assert visits[1].completed_at - visits[1].accepted_at >= 7
                # With one set every change of line replaces its predecessor,
                # including changes caused by instructions that never retire.
                previous_line: int | None = None
                misses = 0
                hits = 0
                for tx in run.transactions:
                    if tx.kind != AccessKind.FETCH:
                        continue
                    assert tx.completed_at is not None and tx.accepted_at is not None
                    line = tx.addr // 32
                    if line != previous_line:
                        misses += 1
                        assert tx.completed_at - tx.accepted_at >= 8
                    else:
                        hits += 1
                        assert tx.completed_at - tx.accepted_at == 1
                    previous_line = line
                assert (run.caches["i"].hits, run.caches["i"].misses) == (hits, misses)
            if name == "ifetch_squash" and not cached:
                # Queue a competing read while the jump itself is being fetched.
                jump = next(
                    c
                    for c in run.commits
                    if c.pc % 32 == 28 and c.instruction & 127 == 0x6F
                )
                wrong = next(tx for tx in run.transactions if tx.addr == jump.pc + 4)
                assert wrong.accepted_at is not None
                delayed = build(
                    path.read_bytes(),
                    Tick(7),
                    Tick(1),
                    five_stage=True,
                    competing_read=Tick(wrong.accepted_at - 1),
                ).run(LIMIT)
                retried = next(
                    tx for tx in delayed.transactions if tx.addr == jump.pc + 4
                )
                resolved = next(c for c in delayed.commits if c.pc == jump.pc)
                assert retried.accepted_at is not None
                assert retried.accepted_at > resolved.at
                assert delayed.stats.retries > run.stats.retries
                assert compare_trace(reference, architectural_trace(delayed)) is None


def check_ramulator(path: Path) -> None:
    reference = run_spike(path)
    for five_stage in (False, True):
        for cached in (False, True):
            machine = build(
                path.read_bytes(),
                Tick(7),
                Tick(1000),
                five_stage=five_stage,
                l1=cached,
                l2=cached,
                dram=RamulatorRam(RAM_SIZE, 1_000_000_000_000),
            )
            run = machine.run(RunLimit(events=100_000))
            assert (run.stop_reason, run.exit_code, run.drain_complete) == (
                StopReason.EXIT,
                0,
                True,
            ), run
            diff = compare_trace(reference, architectural_trace(run))
            assert diff is None, diff
            assert run.layers.drams["ram.input"].read_bursts > 0


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf_dir", type=Path)
    directory: object = parser.parse_args().elf_dir
    assert isinstance(directory, Path)
    for core in (False, True):
        for workload in ("rv64i", "ifetch_squash"):
            path = directory / f"{workload}.elf"
            hierarchy = build(
                path.read_bytes(),
                Tick(7),
                Tick(1),
                five_stage=core,
                icache_sets=1,
                l1=True,
                l2=True,
            )
            run = hierarchy.run(LIMIT)
            assert run.stop_reason == StopReason.EXIT and run.drain_complete
            assert compare_trace(run_spike(path), architectural_trace(run)) is None
            assert run.caches["l2"].misses and run.caches["d"].bypasses
            assert run == hierarchy.run(LIMIT)
            if workload == "rv64i":
                parents = {
                    tx.parent_source for tx in run.cache_transfers if tx.source == "l2"
                }
                assert parents == {"i", "d"}
            elif core:
                jump = next(
                    c
                    for c in run.commits
                    if c.pc % 32 == 28 and c.instruction & 127 == 0x6F
                )
                wrong = next(tx for tx in run.transactions if tx.addr == jump.pc + 4)
                assert wrong.accepted_at is not None and wrong.delivered_at is not None
                assert wrong.accepted_at < jump.at <= wrong.delivered_at
                assert all(c.pc != wrong.addr for c in run.commits)
    check_ramulator(directory / "rv64i.elf")
    check_pipeline_checkpoint(directory)
    check_pipeline(directory)
    check_cache_probes(directory)
    check_cpu_errors()
    check_elf(directory / "rv64i.elf", (506, 862))
    check_elf(directory / "loop.elf", (908, 1568))


if __name__ == "__main__":
    main()
