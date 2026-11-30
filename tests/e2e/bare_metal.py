"""Compare both installed-wheel ELF runs with the real Spike interpreter."""

import argparse
import struct
from pathlib import Path

from gem5rs import (
    AccessKind,
    Address,
    AddressRange,
    BlockingCore,
    Board,
    Exit,
    FixedRam,
    Interconnect,
    L1Cache,
    Machine,
    RequestOut,
    Router,
    RunLimit,
    RunResult,
    Rv64Core,
    SimulationError,
    StopReason,
    Tick,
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
EXIT_LATENCY = Tick(1)


def build(
    elf: bytes,
    latency: Tick,
    cycle: Tick = CYCLE,
    *,
    split: bool = False,
    network: bool = False,
    l1: bool = False,
) -> Machine:
    board = Board()
    stack = Address(RAM_BASE + RAM_SIZE - 16)
    outputs: tuple[RequestOut, ...]
    if split:
        core = board.add(BlockingCore(elf, stack, cycle), name="core")
        outputs = (core.ifetch, core.daccess)
    else:
        legacy = board.add(Rv64Core(elf, stack, cycle), name="core")
        outputs = (legacy.requests,)
    ram = board.add(FixedRam(RAM_SIZE, latency, capacity=1), name="ram")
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
        router = board.add(Router(len(outputs), ranges))
        board.connect(router.outputs[0], ram.input)
    for index, (output, ingress) in enumerate(zip(outputs, router.inputs, strict=True)):
        if l1:
            cache = board.add(
                L1Cache(
                    ram_window,
                    read_only=index == 0,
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
        tick += latency + CYCLE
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
            tick += service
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
        5,
    )
    try:
        build(elf, Tick(3), Tick((1 << 64) - 1)).run(LIMIT)
    except SimulationError as error:
        assert "execution tick overflow: 3 + 18446744073709551615" in str(error)
    else:
        raise AssertionError("Expected an overflowing CPU execution tick diagnostic")


def check_elf(path: Path, expected_ticks: tuple[int, int]) -> None:
    reference = run_spike(path)
    elf = path.read_bytes()
    runs: list[RunResult] = []
    for latency in (Tick(3), Tick(7)):
        aligned = build(elf, latency, Tick(1), split=True).run(LIMIT)
        assert aligned == build(elf, latency, Tick(1)).run(LIMIT)
        buffered = build(elf, latency, Tick(1), split=True, network=True).run(LIMIT)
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
        rounded = build(elf, latency, split=True).run(LIMIT)
        assert compare_trace(reference, architectural_trace(rounded)) is None
        assert all(commit.at % CYCLE == 0 for commit in rounded.commits)
        assert rounded.commits[0].at == ((latency + CYCLE - 1) // CYCLE + 1) * CYCLE
        machine = build(elf, latency)
        run = machine.run(LIMIT)
        runs.append(run)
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
        run = build(path.read_bytes(), Tick(3), split=True, network=True, l1=True).run(
            LIMIT
        )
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


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf_dir", type=Path)
    directory: object = parser.parse_args().elf_dir
    assert isinstance(directory, Path)
    check_cache_probes(directory)
    check_cpu_errors()
    check_elf(directory / "rv64i.elf", (416, 772))
    check_elf(directory / "loop.elf", (742, 1402))


if __name__ == "__main__":
    main()
