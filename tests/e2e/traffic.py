"""Exercise the public board interface with typed traffic sources."""

from collections.abc import Callable

from gem5rs import (
    AccessKind,
    Address,
    AddressRange,
    Bandwidth,
    BlockingCore,
    Board,
    Cache,
    ConfigurationError,
    DualBankRam,
    FixedRam,
    Interconnect,
    L1Cache,
    Machine,
    RamulatorRam,
    Read,
    RunLimit,
    RunResult,
    SimpleUart,
    SimulationError,
    StopReason,
    Tick,
    Traffic,
    Write,
)
from valid import experiment

LIMIT = RunLimit(events=100)

type TraceRow = tuple[str, AccessKind, Address, Tick | None, Tick | None, bytes | None]


def trace(result: RunResult) -> tuple[TraceRow, ...]:
    return tuple(
        (tx.source, tx.kind, tx.addr, tx.accepted_at, tx.completed_at, tx.data)
        for tx in result.transactions
    )


def same_location(*, reverse: bool) -> Machine:
    board = Board()
    models = {
        "A": Traffic([Write(Tick(0), Address(0), b"A")]),
        "B": Traffic([Read(Tick(0), Address(0), 1)]),
    }
    order = ("A", "B") if reverse else ("B", "A")
    handles = {name: board.add(models[name], name=name) for name in order}
    router = board.add(Interconnect(2, [AddressRange(Address(0), 64)], priority=[1, 0]))
    ram = board.add(FixedRam(64, Tick(10), 1))
    board.connect(handles["B"].requests, router.inputs[0])
    board.connect(handles["A"].requests, router.inputs[1])
    board.connect(router.outputs[0], ram.input)
    return board.build()


def different_banks(model: FixedRam | DualBankRam) -> Machine:
    board = Board()
    a = board.add(
        Traffic([Write(Tick(0), Address(0), b"A"), Read(Tick(21), Address(0), 1)]),
        name="A",
    )
    b = board.add(
        Traffic([Write(Tick(0), Address(8), b"B"), Read(Tick(21), Address(8), 1)]),
        name="B",
    )
    router = board.add(Interconnect(2, [AddressRange(Address(0), 64)]))
    ram = board.add(model)
    board.connect(a.requests, router.inputs[0])
    board.connect(b.requests, router.inputs[1])
    board.connect(router.outputs[0], ram.input)
    return board.build()


def expect_graph_error(build: Callable[[], Machine], *labels: str) -> None:
    try:
        build()
    except ConfigurationError as error:
        assert all(label in str(error) for label in labels), (labels, str(error))
    else:
        raise AssertionError(f"Expected a graph error naming {labels}")


def check_graphs() -> None:
    board, other = Board(), Board()
    local = board.add(Traffic([]), name="local_cpu")
    foreign = other.add(Traffic([]), name="local_cpu")
    ram = board.add(FixedRam(32, Tick(10), 1), name="local_ram")
    board.connect(local.requests, ram.input)
    board.connect(foreign.requests, ram.input)
    expect_graph_error(board.build, "graph", "local_cpu", "requests")

    board = Board()
    src = board.add(Traffic([]), name="duplicate_src")
    first = board.add(FixedRam(32, Tick(10), 1), name="first_ram")
    second = board.add(FixedRam(32, Tick(10), 1), name="second_ram")
    board.connect(src.requests, first.input)
    board.connect(src.requests, second.input)
    expect_graph_error(board.build, "duplicate_src", "requests", "already connected")

    board = Board()
    left = board.add(Traffic([]), name="left")
    right = board.add(Traffic([]), name="right")
    ram = board.add(FixedRam(32, Tick(10), 1), name="duplicate_ram")
    board.connect(left.requests, ram.input)
    board.connect(right.requests, ram.input)
    expect_graph_error(board.build, "duplicate_ram", "input", "already connected")

    board = Board()
    board.add(Traffic([]), name="unbound_src")
    expect_graph_error(board.build, "unbound_src", "requests", "unconnected")

    board = Board()
    src = board.add(Traffic([]))
    router = board.add(
        Interconnect(1, [AddressRange(Address(0), 32), AddressRange(Address(16), 32)]),
        name="overlap_router",
    )
    first = board.add(FixedRam(32, Tick(10), 1))
    second = board.add(FixedRam(32, Tick(10), 1))
    board.connect(src.requests, router.inputs[0])
    board.connect(router.outputs[0], first.input)
    board.connect(router.outputs[1], second.input)
    expect_graph_error(
        board.build, "overlap_router", "outputs[0]", "outputs[1]", " overlaps "
    )


def check_initial_state() -> None:
    board = Board()
    probe = board.add(
        Traffic(
            [
                Read(Tick(0), Address(4), 1),
                Write(Tick(4), Address(4), b"Z"),
                Read(Tick(8), Address(4), 1),
            ]
        )
    )
    ram = board.add(FixedRam(64, Tick(1), 1))
    board.connect(probe.requests, ram.input)
    machine = board.build()
    for _ in range(2):
        result = machine.run(LIMIT)
        assert tuple(tx.data for tx in result.transactions) == (b"\0", None, b"Z")
        assert (result.stop_reason, result.final_tick) == (StopReason.IDLE, Tick(9))


def check_causes() -> None:
    board = Board()
    core = board.add(BlockingCore(b"short", Address(32), Tick(1)), name="boot")
    ram = board.add(FixedRam(64, Tick(1), 1), name="sram")
    bus = board.add(Interconnect(2, [AddressRange(Address(0), 64)]))
    board.connect(core.ifetch, bus.inputs[0])
    board.connect(core.daccess, bus.inputs[1])
    board.connect(bus.outputs[0], ram.input)
    try:
        board.build()
    except ConfigurationError as error:
        assert "boot.ifetch" in str(error)
        cause = error.__cause__
        assert cause is not None and "sram.input" in str(cause)
        assert cause.__cause__ is not None and "ELF64 header" in str(cause.__cause__)
        reader = cause.__cause__.__cause__
        assert reader is not None and "Invalid ELF header" in str(reader)
    else:
        raise AssertionError("Expected a truncated ELF header diagnostic")

    board = Board()
    probe = board.add(Traffic([Read(Tick((1 << 64) - 2), Address(0), 1)]))
    ram = board.add(FixedRam(64, Tick(2), 1))
    board.connect(probe.requests, ram.input)
    machine = board.build()
    try:
        machine.run(LIMIT)
    except SimulationError as runtime_error:
        assert "event queue" in str(runtime_error)
        assert "completion tick overflow" in str(runtime_error.__cause__)
    else:
        raise AssertionError("Expected an overflowing event completion diagnostic")


def check_multihop() -> None:
    window = [AddressRange(Address(0), 16)]
    for banked in (False, True):
        board = Board()
        writers = [
            board.add(
                Traffic(
                    [
                        Write(Tick(0), Address(offset), value),
                        Read(Tick(0), Address(offset), 1),
                    ]
                ),
                name=name,
            )
            for name, offset, value in [("A", 0, b"A"), ("B", 8, b"B")]
        ]
        front = board.add(
            Interconnect(
                2, window, capacity=4, forward_latency=Tick(1), response_latency=Tick(2)
            )
        )
        back = board.add(
            Interconnect(
                1, window, capacity=4, forward_latency=Tick(1), response_latency=Tick(3)
            )
        )
        target = board.add(
            DualBankRam(16, Tick(5), 8) if banked else FixedRam(16, Tick(5), 1)
        )
        for writer, ingress in zip(writers, front.inputs, strict=True):
            board.connect(writer.requests, ingress)
        board.connect(front.outputs[0], back.inputs[0])
        board.connect(back.outputs[0], target.input)
        run = board.build().run(RunLimit(events=200))
        assert run.stop_reason == StopReason.IDLE
        assert run.final_tick == (17 if banked else 27), run
        assert len(run.transactions) == run.stats.accepted == 4
        assert run.stats.reads == run.stats.writes == 2
        assert all(tx.accepted_at == 0 for tx in run.transactions)
        assert {(tx.source, tx.id): tx.data for tx in run.transactions} == {
            ("A", 0): None,
            ("B", 0): None,
            ("A", 1): b"A",
            ("B", 1): b"B",
        }
        for counters in run.interconnects.values():
            assert counters.accepted == counters.forwarded == counters.responses == 4
            assert counters.request_bytes == counters.response_bytes == 2
            assert counters.peak_occupied == 4
        if not banked:
            assert run.stats.rejected == run.stats.retries == 3
            totals = run.transport_totals
            assert totals.ports == run.layers.ports
            for label in ("A.0", "B.0"):
                port = totals.ports[label]
                assert port.submitted == port.accepted == port.delivered == 2
                assert port.rejected == port.retries == 0
                assert port.delivery_ticks == 10
                assert totals.hops[f"{label}/1"].responses == 2
                assert totals.hops[f"{label}/2"].responses == 2
            assert sum(h.retries for h in totals.hops.values()) == 3
            assert all(tx.arrived_at == 0 for tx in run.transactions)
            assert [(tx.attempts, tx.retries) for tx in run.transactions] == [
                ((0, 1, 2), ()),
                ((0, 1, 2, 7), (7,)),
                ((0, 1, 7, 12), (12,)),
                ((0, 1, 12, 17), (17,)),
            ]

    # Three upstream buffers converge on one slot. Each source keeps its own ID 0.
    board = Board()
    downstream = board.add(
        Interconnect(3, window, capacity=1, response_latency=Tick(2)), name="join"
    )
    target = board.add(FixedRam(16, Tick(4), 1))
    board.connect(downstream.outputs[0], target.input)
    for i in range(3):
        source = board.add(
            Traffic([Write(Tick(0), Address(i), bytes([i]))]), name=str(i)
        )
        upstream = board.add(
            Interconnect(1, window, capacity=1, response_latency=Tick(1))
        )
        board.connect(source.requests, upstream.inputs[0])
        board.connect(upstream.outputs[0], downstream.inputs[i])
    run = board.build().run(LIMIT)
    assert [
        (tx.source, tx.id, tx.accepted_at, tx.completed_at) for tx in run.transactions
    ] == [("0", 0, 0, 4), ("1", 0, 0, 10), ("2", 0, 0, 16)]
    join = run.interconnects["join"]
    assert [(tx.attempts, tx.retries) for tx in run.transactions] == [
        ((0, 0, 0), ()),
        ((0, 0, 6, 6), (6,)),
        ((0, 0, 6, 12, 12), (6, 12)),
    ]
    assert join.peak_occupied == 1
    assert join.accepted == join.responses == join.forwarded == 3
    assert join.retries == join.rejected == 3
    assert run.final_tick == 19
    assert run.stats.rejected == run.stats.retries == 3


def check_path_specific_returns() -> None:
    # First request goes through both hops; second takes the fast branch at root.
    for extra in (Tick(0), Tick(5)):
        board = Board()
        low, high = AddressRange(Address(0), 8), AddressRange(Address(8), 8)
        source = board.add(
            Traffic([Read(Tick(0), Address(0), 1), Read(Tick(1), Address(8), 2)])
        )
        root = board.add(
            Interconnect(1, [low, high], capacity=2, response_latency=Tick(2))
        )
        leaf = board.add(Interconnect(1, [low], capacity=1, response_latency=extra))
        fast = board.add(FixedRam(8, Tick(1), 1))
        slow = board.add(FixedRam(8, Tick(9), 1))
        board.connect(source.requests, root.inputs[0])
        board.connect(root.outputs[0], leaf.inputs[0])
        board.connect(leaf.outputs[0], slow.input)
        board.connect(root.outputs[1], fast.input)
        machine = board.build()
        early = machine.run(RunLimit(events=100, ticks=Tick(4)))
        assert early.stats.accepted == 2
        assert [(tx.id, tx.data, tx.delivered_at) for tx in early.transactions] == [
            (1, bytes(2), 4),
            (0, None, None),
        ]
        run = machine.run(LIMIT)
        assert [(tx.id, tx.data) for tx in run.transactions] == [
            (1, bytes(2)),
            (0, bytes(1)),
        ]
        assert run.final_tick == 11 + extra


def cache_probe(operations: list[Read | Write]) -> Machine:
    board = Board()
    source = board.add(Traffic(operations))
    cache = board.add(
        L1Cache(
            AddressRange(Address(0), 128),
            sets=1,
            lookup_latency=Tick(2),
            install_latency=Tick(3),
            response_latency=Tick(1),
            observe=[Address(0), Address(32)],
        ),
        name="data",
    )
    ram = board.add(FixedRam(128, Tick(5), 1))
    board.connect(source.requests, cache.input)
    board.connect(cache.requests, ram.input)
    return board.build()


def check_cache_windows_and_bypass() -> None:
    ram_range = AddressRange(Address(0), 64)
    uart_range = AddressRange(Address(4096), 32)

    def assemble(coverage: AddressRange, *, read_only: bool = False) -> Machine:
        board = Board()
        source = board.add(
            Traffic([Write(Tick(0), Address(4096), b"Z"), Read(Tick(0), Address(0), 1)])
        )
        cache = board.add(
            L1Cache(
                coverage,
                read_only=read_only,
                lookup_latency=Tick(2),
                bypass_latency=Tick(4),
                response_latency=Tick(1),
            ),
            name="l1",
        )
        router = board.add(Interconnect(1, [ram_range, uart_range]))
        ram = board.add(FixedRam(64, Tick(2), 1))
        uart = board.add(SimpleUart(Address(4096), 32, Tick(3)))
        board.connect(source.requests, cache.input)
        board.connect(cache.requests, router.inputs[0])
        board.connect(router.outputs[0], ram.input)
        board.connect(router.outputs[1], uart.input)
        return board.build()

    expect_graph_error(lambda: assemble(uart_range), "one RAM target")
    expect_graph_error(
        lambda: assemble(AddressRange(Address(16), 32)), "line alignment"
    )
    expect_graph_error(lambda: assemble(AddressRange(Address(0), 96)), "one RAM target")
    run = assemble(ram_range).run(LIMIT)
    stats = run.caches["l1"]
    assert (stats.bypasses, stats.misses, stats.fill_bytes) == (1, 1, 32)
    assert bytes(b.value for b in run.console) == b"Z"
    assert run.transactions[0].completed_at == 10
    protected = assemble(ram_range, read_only=True).run(LIMIT)
    assert not protected.console and protected.transactions[0].fault is not None
    assert protected.transactions[1].data == bytes(1)


def dcache_reuse() -> None:
    run = cache_probe([Read(Tick(0), Address(0), 1) for _ in range(3)]).run(LIMIT)
    assert [(t.accepted_at, t.completed_at) for t in run.transactions] == [
        (0, 11),
        (11, 13),
        (13, 15),
    ]
    stats = run.caches["data"]
    assert (stats.hits, stats.misses, stats.fill_bytes, stats.rejected) == (2, 1, 32, 2)
    assert stats.accepted == 3 and stats.occupied_ticks == 15


def dcache_conflict() -> None:
    run = cache_probe([Read(Tick(0), Address(a), 1) for a in (0, 32, 0)]).run(LIMIT)
    stats = run.caches["data"]
    assert (stats.hits, stats.misses, stats.writebacks, stats.fill_bytes) == (
        0,
        3,
        0,
        96,
    )
    assert run.final_tick == 33


def dirty_evict() -> None:
    board = cache_probe(
        [Write(Tick(0), Address(0), b"A"), Write(Tick(0), Address(32), b"B")]
    )
    run = board.run(LIMIT)
    stats = run.caches["data"]
    assert (
        stats.misses,
        stats.writebacks,
        stats.writeback_bytes,
        stats.write_allocations,
    ) == (2, 1, 32, 2)
    assert run.final_tick == 23
    assert [(b.address, b.backing, b.coherent) for b in run.observations["data"]] == [
        (0, 65, 65),
        (32, 0, 66),
    ]
    assert not board.run(RunLimit(events=2)).observations


def check_uart_contention() -> None:
    window = [AddressRange(Address(4096), 4096)]
    board = Board()
    direct = board.add(Traffic([Write(Tick(0), Address(4096), b"B")]))
    relayed = board.add(Traffic([Write(Tick(0), Address(4096), b"A")]))
    upstream = board.add(Interconnect(1, window, capacity=1))
    join = board.add(Interconnect(2, window, capacity=1, priority=[1, 0]), name="join")
    uart = board.add(SimpleUart(Address(4096), 4096, Tick(3)))
    board.connect(direct.requests, join.inputs[0])
    board.connect(relayed.requests, upstream.inputs[0])
    board.connect(upstream.outputs[0], join.inputs[1])
    board.connect(join.outputs[0], uart.input)
    run = board.build().run(LIMIT)
    assert run.stop_reason == StopReason.IDLE
    assert bytes(entry.value for entry in run.console) == b"AB"
    stats = run.interconnects["join"]
    assert stats.rejected == stats.retries == 1
    assert stats.accepted == stats.responses == len(run.transactions) == 2


def check_network_errors() -> None:
    window = [AddressRange(Address(0), 8)]
    board = Board()
    a = board.add(Interconnect(1, window, capacity=1))
    b = board.add(Interconnect(1, window, capacity=1))
    board.connect(a.outputs[0], b.inputs[0])
    board.connect(b.outputs[0], a.inputs[0])
    expect_graph_error(board.build, "cycle")

    board = Board()
    source = board.add(
        Traffic([Write(Tick(0), Address(7), b"XY"), Read(Tick(0), Address(7), 1)])
    )
    a = board.add(Interconnect(1, window, capacity=1, response_latency=Tick(2)))
    b = board.add(Interconnect(1, window, capacity=1, response_latency=Tick(3)))
    ram = board.add(FixedRam(8, Tick(1), 1))
    board.connect(source.requests, a.inputs[0])
    board.connect(a.outputs[0], b.inputs[0])
    board.connect(b.outputs[0], ram.input)
    run = board.build().run(LIMIT)
    assert len(run.transactions) == 2 and run.transactions[0].fault is not None
    assert run.transactions[1].data == bytes(1)
    assert run.final_tick == 9  # root fault at 1+2, then read at 1+3+2


def check_out_of_order_returns() -> None:
    for delay in (Tick(0), Tick(4)):
        board = Board()
        source = board.add(
            Traffic([Read(Tick(0), Address(0), 1), Read(Tick(1), Address(8), 2)])
        )
        bus = board.add(
            Interconnect(
                1,
                [AddressRange(Address(0), 8), AddressRange(Address(8), 8)],
                response_latency=delay,
            )
        )
        slow = board.add(FixedRam(8, Tick(9), 1))
        fast = board.add(FixedRam(8, Tick(2), 1))
        board.connect(source.requests, bus.inputs[0])
        board.connect(bus.outputs[0], slow.input)
        board.connect(bus.outputs[1], fast.input)
        machine = board.build()
        run = machine.run(LIMIT)
        assert [
            (tx.id, tx.accepted_at, tx.completed_at, tx.data) for tx in run.transactions
        ] == [
            (1, 1, 3, bytes(2)),
            (0, 0, 9, bytes(1)),
        ]
        assert run.final_tick == 9 + delay
        before = machine.run(RunLimit(events=100, ticks=Tick(2 + delay)))
        assert before.stats.accepted == 2
        assert len(before.transactions) == 2
        assert all(tx.delivered_at is None for tx in before.transactions)
        first = machine.run(RunLimit(events=100, ticks=Tick(3 + delay)))
        assert [tx.id for tx in first.transactions if tx.delivered_at is not None] == [
            1
        ]
        assert len(first.transactions) == 2


def check_two_return_links() -> None:
    results: list[RunResult] = []
    for delay in (Tick(0), Tick(2)):
        board = Board()
        source = board.add(Traffic([Read(Tick(0), Address(0), 1)]))
        window = [AddressRange(Address(0), 64)]
        first = board.add(Interconnect(1, window, capacity=1, response_latency=delay))
        second = board.add(Interconnect(1, window, capacity=1, response_latency=delay))
        ram = board.add(FixedRam(64, Tick(3), 1))
        board.connect(source.requests, first.inputs[0])
        board.connect(first.outputs[0], second.inputs[0])
        board.connect(second.outputs[0], ram.input)
        results.append(board.build().run(LIMIT))
    assert [run.transactions[0].completed_at for run in results] == [3, 3]
    assert [run.transactions[0].delivered_at for run in results] == [3, 7]
    assert results[1].final_tick - results[0].final_tick == 4


def check_store_hit_and_observation() -> None:
    operations: list[Read | Write] = [
        Write(Tick(0), Address(0), b"A"),
        Write(Tick(0), Address(0), b"B"),
        Read(Tick(0), Address(0), 1),
        Read(Tick(0), Address(32), 1),
    ]
    runs: list[RunResult] = []
    for observe in ((), (Address(0), Address(32))):
        board = Board()
        source = board.add(Traffic(operations))
        cache = board.add(
            L1Cache(
                AddressRange(Address(0), 64),
                sets=1,
                lookup_latency=Tick(2),
                observe=observe,
            ),
            name="data",
        )
        ram = board.add(FixedRam(64, Tick(5), 1))
        board.connect(source.requests, cache.input)
        board.connect(cache.requests, ram.input)
        runs.append(board.build().run(LIMIT))
    plain, observed = runs
    assert plain.final_tick == observed.final_tick == 23
    assert plain.stats == observed.stats and plain.layers == observed.layers
    assert (
        plain.transactions == observed.transactions and plain.caches == observed.caches
    )
    assert observed.caches["data"].hits == 2
    assert observed.caches["data"].writebacks == 1
    assert [(tx.accepted_at, tx.completed_at) for tx in observed.transactions] == [
        (0, 7),
        (7, 9),
        (9, 11),
        (11, 18),
    ]
    assert observed.transactions[2].data == b"B"
    assert [(v.backing, v.coherent) for v in observed.observations["data"]] == [
        (66, 66),
        (0, 0),
    ]


def check_mmio_read_bypass() -> None:
    board = Board()
    source = board.add(
        Traffic([Read(Tick(0), Address(4101), 1), Read(Tick(0), Address(4101), 1)])
    )
    cache = board.add(
        L1Cache(AddressRange(Address(0), 64), bypass_latency=Tick(4)), name="l1"
    )
    bus = board.add(
        Interconnect(1, [AddressRange(Address(0), 64), AddressRange(Address(4096), 32)])
    )
    ram = board.add(FixedRam(64, Tick(2), 1))
    uart = board.add(SimpleUart(Address(4096), 32, Tick(3)))
    board.connect(source.requests, cache.input)
    board.connect(cache.requests, bus.inputs[0])
    board.connect(bus.outputs[0], ram.input)
    board.connect(bus.outputs[1], uart.input)
    run = board.build().run(LIMIT)
    assert [tx.fault for tx in run.transactions] == [
        "InvalidMmioAccess",
        "InvalidMmioAccess",
    ]
    assert [tx.delivered_at for tx in run.transactions] == [6, 12]
    stats = run.caches["l1"]
    assert (stats.bypasses, stats.hits, stats.misses, stats.fill_bytes) == (2, 0, 0, 0)
    assert not run.console


def check_traffic() -> None:
    assert experiment() == (10,), (
        "Single direct write completes after its 10-tick service"
    )

    expected = (
        ("A", AccessKind.WRITE, Address(0), Tick(0), Tick(10), None),
        ("B", AccessKind.READ, Address(0), Tick(10), Tick(20), b"A"),
    )
    for reverse in (False, True):
        machine = same_location(reverse=reverse)
        run = machine.run(LIMIT)
        assert run == machine.run(LIMIT), "Dual-source replay changed the run result"
        assert (run.stop_reason, run.final_tick) == (StopReason.IDLE, Tick(20)), run
        assert trace(run) == expected, trace(run)
        stats = run.stats
        assert (
            stats.accepted,
            stats.rejected,
            stats.retries,
            stats.reads,
            stats.writes,
        ) == (2, 1, 1, 1, 1), stats

    for model, tick, times in (
        (FixedRam(64, Tick(10), 1), Tick(41), {"A": (10, 31), "B": (20, 41)}),
        (DualBankRam(64, Tick(10), 8), Tick(31), {"A": (10, 31), "B": (10, 31)}),
    ):
        machine = different_banks(model)
        run = machine.run(LIMIT)
        assert run == machine.run(LIMIT), "Different-bank replay changed the run result"
        assert (run.stop_reason, run.final_tick) == (StopReason.IDLE, tick), run
        actual = sorted(
            (tx.source, tx.kind, tx.completed_at, tx.data) for tx in run.transactions
        )
        expected_banks = sorted(
            [
                ("A", AccessKind.WRITE, times["A"][0], None),
                ("A", AccessKind.READ, times["A"][1], b"A"),
                ("B", AccessKind.WRITE, times["B"][0], None),
                ("B", AccessKind.READ, times["B"][1], b"B"),
            ]
        )
        assert actual == expected_banks, actual
        print(
            f"{type(model).__name__}: {run.stop_reason}, tick={run.final_tick}, reads=A/B"
        )

    stopped = same_location(reverse=False).run(RunLimit(events=0))
    assert (stopped.stop_reason, stopped.final_tick, stopped.stats.events) == (
        StopReason.EVENT_LIMIT,
        Tick(0),
        0,
    ), stopped
    print(
        "Traffic: single write completed at tick 10; contention completed at ticks 10 and 20"
    )


def check_prefetch_bandwidth() -> None:
    for capacity in (1, 2):
        board = Board()
        span = AddressRange(Address(0), 128)
        probe = board.add(
            Traffic([Read(Tick(0), Address(0), 1), Read(Tick(4), Address(8), 1)])
        )
        cache = board.add(
            Cache(
                span,
                sets=4,
                line_bytes=8,
                demand_slots=2,
                mshrs=3,
                next_line_prefetch=True,
            ),
            name="data",
        )
        bus = board.add(
            Interconnect(1, [span], capacity=capacity, bandwidth=Bandwidth(4, Tick(2))),
            name="bus",
        )
        ram = board.add(FixedRam(128, Tick(10), 2))
        board.connect(probe.requests, cache.input)
        board.connect(cache.requests, bus.inputs[0])
        board.connect(bus.outputs[0], ram.input)
        machine = board.build()
        run = machine.run(LIMIT)
        assert run.drain_complete and run.outstanding == 0
        assert [tx.data for tx in run.transactions] == [b"\0", b"\0"]
        stats = run.caches["data"]
        assert (stats.prefetches, stats.merged, stats.fill_bytes) == (1, 1, 16)
        assert (stats.prefetch_hits, stats.prefetch_merges, stats.prefetch_unused) == (
            0,
            1,
            0,
        )
        link = run.interconnects["bus"]
        assert link.capacity_wait_ticks == (10 if capacity == 1 else 0)
        assert (
            run.layers.interconnects["bus"].capacity_wait_ticks
            == link.capacity_wait_ticks
        )
        if capacity == 2:
            assert (link.request_wait_ticks, link.response_wait_ticks) == (3, 4)
        assert link.rejected == link.retries == 2 - capacity
        assert link.accepted == link.responses == 2 and link.response_bytes == 16
        assert [tx.delivered_at for tx in run.transactions] == [
            16,
            26 if capacity == 1 else 22,
        ]
        summary = machine.run(RunLimit(100, trace=False))
        assert (summary.caches, summary.final_tick) == (run.caches, run.final_tick)
        assert summary.interconnects == run.interconnects


def check_previous_line_prefetch() -> None:
    board = Board()
    span = AddressRange(Address(0), 128)
    probe = board.add(
        Traffic([Read(Tick(0), Address(8), 1), Read(Tick(40), Address(0), 1)])
    )
    cache = board.add(
        Cache(span, sets=4, line_bytes=8, mshrs=3, prefetcher="previous_line"),
        name="data",
    )
    ram = board.add(FixedRam(128, Tick(4), 2))
    board.connect(probe.requests, cache.input)
    board.connect(cache.requests, ram.input)
    result = board.build().run(LIMIT)
    stats = result.caches["data"]
    assert result.drain_complete
    assert (stats.misses, stats.hits, stats.prefetch_hits) == (1, 1, 1)


def check_cache_replacement() -> None:
    for fifo in (False, True):
        board = Board()
        span = AddressRange(Address(0), 64)
        probe = board.add(
            Traffic(
                [
                    Read(Tick(i * 20), Address(addr), 1)
                    for i, addr in enumerate((0, 8, 0, 16, 0))
                ]
            )
        )
        cache = board.add(
            Cache(
                span,
                sets=1,
                ways=2,
                line_bytes=8,
                replacement="fifo" if fifo else "lru",
            ),
            name="data",
        )
        ram = board.add(FixedRam(64, Tick(4), 1))
        board.connect(probe.requests, cache.input)
        board.connect(cache.requests, ram.input)
        machine = board.build()
        instances = machine.snapshot()["instances"]
        assert isinstance(instances, dict)
        assert instances["data"]["replacement"] == ("fifo" if fifo else "lru")
        run = machine.run(RunLimit(events=500))
        assert run.drain_complete
        assert run.caches["data"].misses == (4 if fifo else 3)


def check_nonblocking_cache() -> None:
    board = Board()
    source = board.add(
        Traffic(
            [
                Write(Tick(0), Address(0), b"A"),
                Read(Tick(0), Address(0), 1),
                Read(Tick(0), Address(8), 1),
            ]
        ),
        name="probe",
    )
    cache = board.add(
        Cache(
            AddressRange(Address(0), 64),
            sets=1,
            ways=2,
            line_bytes=8,
            demand_slots=3,
            mshrs=2,
            targets_per_mshr=2,
        ),
        name="data",
    )
    ram = board.add(
        FixedRam(64, Tick(10), capacity=2, issue_interval=Tick(3)), name="ram"
    )
    board.connect(source.requests, cache.input)
    board.connect(cache.requests, ram.input)
    machine = board.build()
    instances = machine.snapshot()["instances"]
    assert isinstance(instances, dict)
    assert (
        instances["data"]["capacity_bytes"] == 16
        and instances["data"]["replacement"] == "lru"
    )
    assert instances["ram"]["issue_interval"] == 3
    run = machine.run(LIMIT)
    assert [tx.completed_at for tx in run.transactions] == [11, 11, 14]
    assert run.transactions[1].merged_into == ("probe", 0)
    assert [(tx.arrived_at, tx.attempts, tx.retries) for tx in run.cache_transfers] == [
        (1, (1,), ()),
        (1, (1, 4), (4,)),
    ]
    partial = machine.run(RunLimit(events=100, ticks=Tick(2), trace=False))
    assert [(tx.source, tx.arrived_at) for tx in partial.transactions] == [
        ("probe", 0),
        ("probe", 0),
        ("probe", 0),
        ("data", 1),
        ("data", 1),
    ]
    assert all(not tx.attempts and not tx.retries for tx in partial.transactions)
    assert run.transactions[1].data == b"A"
    assert run.caches["data"].merged == 1 and run.caches["data"].fill_bytes == 16
    summary = machine.run(RunLimit(100, trace=False))
    assert summary.caches == run.caches and summary.final_tick == run.final_tick
    assert not summary.cache_transfers and not summary.transactions


def check_ramulator() -> None:
    board = Board()
    payload = bytes(range(128))
    source = board.add(
        Traffic(
            [
                Write(Tick(0), Address(4096), payload),
                Read(Tick(100_000), Address(4096), 128),
            ]
        )
    )
    router = board.add(Interconnect(1, [AddressRange(Address(4096), 4096)]))
    dram = board.add(RamulatorRam(4096, 1_000_000_000_000), name="dram")
    board.connect(source.requests, router.inputs[0])
    board.connect(router.outputs[0], dram.input)
    machine = board.build()
    instances = machine.snapshot()["instances"]
    assert isinstance(instances, dict)
    assert instances["dram"]["preset"] == "ddr4_2400r_1ch"
    assert instances["dram"]["backend_config"]["memory_system"]["impl"] == "GenericDRAM"
    limit = RunLimit(events=1000)
    first = machine.run(limit)
    assert first.stop_reason == StopReason.IDLE and first.drain_complete
    assert [tx.data for tx in first.transactions] == [None, payload]
    counts = first.layers.drams["dram.input"]
    assert (counts.read_bursts, counts.write_bursts, counts.completed_bursts) == (
        2,
        2,
        4,
    )
    assert machine.run(limit) == first

    invalid = Board()
    probe = invalid.add(Traffic([Read(Tick(0), Address(0), 1)]))
    bad_dram = invalid.add(RamulatorRam(64, 1_000_000_000), name="bad_dram")
    invalid.connect(probe.requests, bad_dram.input)
    expect_graph_error(invalid.build, "bad_dram", "cannot be represented exactly")


if __name__ == "__main__":
    check_previous_line_prefetch()
    check_cache_replacement()
    check_nonblocking_cache()
    check_prefetch_bandwidth()
    check_ramulator()
    check_two_return_links()
    check_store_hit_and_observation()
    check_mmio_read_bypass()
    check_cache_windows_and_bypass()
    dcache_reuse()
    dcache_conflict()
    dirty_evict()
    check_uart_contention()
    check_network_errors()
    check_path_specific_returns()
    check_multihop()
    check_out_of_order_returns()
    check_traffic()
    check_graphs()
    check_initial_state()
    check_causes()
    print(
        "Graph diagnostics: cross-board handles, duplicate bindings, missing output, overlapping ranges"
    )
