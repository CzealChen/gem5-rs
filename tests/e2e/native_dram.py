from gem5rs import (
    Address,
    AddressRange,
    Board,
    ConfigurationError,
    DramAddressMapping,
    DramControllerConfig,
    DramPagePolicy,
    DramPreset,
    DramSchedulerPolicy,
    FixedPriorityQosPolicy,
    Interconnect,
    NativeDram,
    Paused,
    Read,
    RunLimit,
    SimulationError,
    StopReason,
    Tick,
    Traffic,
    Write,
)

LIMIT = RunLimit(events=100)
TICKS_PER_SECOND = 1_000_000_000_000


def controller_snapshot(
    ticks_per_second: int, controller: DramControllerConfig | None = None
) -> dict[str, object]:
    board = Board()
    source = board.add(Traffic([]), name="traffic")
    ram = board.add(
        NativeDram(
            size_bytes=64,
            ticks_per_second=ticks_per_second,
            controller=controller,
        ),
        name="memory",
    )
    board.connect(source.requests, ram.input)
    instances = board.build().snapshot()["instances"]
    assert isinstance(instances, dict)
    memory = instances["memory"]
    assert isinstance(memory, dict)
    snapshot = memory["controller"]
    assert isinstance(snapshot, dict)
    return dict(snapshot)


def cold_read() -> None:
    board = Board()
    source = board.add(Traffic([Read(Tick(0), Address(0), 1)]))
    ram = board.add(NativeDram(size_bytes=64, ticks_per_second=TICKS_PER_SECOND))
    board.connect(source.requests, ram.input)
    result = board.build().run(LIMIT)
    assert result.stop_reason == StopReason.IDLE
    assert result.final_tick == Tick(65_812)
    assert len(result.transactions) == 1
    transaction = result.transactions[0]
    assert transaction.addr == Address(0)
    assert transaction.accepted_at == Tick(0)
    assert transaction.data == b"\0"
    with board.build().start() as simulation:
        pause = simulation.advance(events=100, until=Tick(65_811))
        assert isinstance(pause, Paused) and pause.tick == Tick(65_811)
        assert simulation.advance(events=100, until=Tick(65_812)) == result
    try:
        simulation.advance(events=1)
    except SimulationError:
        pass
    else:
        raise AssertionError("closed simulation resumed")
    with board.build().start() as cancelled:
        assert isinstance(cancelled.advance(events=1), Paused)


def high_address_router() -> None:
    base = 1 << 48
    board = Board()
    source = board.add(Traffic([Read(Tick(0), Address(base), 1)]))
    router = board.add(Interconnect(1, [AddressRange(Address(base), 64)]))
    ram = board.add(NativeDram(size_bytes=64, ticks_per_second=TICKS_PER_SECOND))
    board.connect(source.requests, router.inputs[0])
    board.connect(router.outputs[0], ram.input)
    result = board.build().run(LIMIT)
    assert result.stop_reason == StopReason.IDLE
    assert result.final_tick == Tick(65_812)
    assert result.transactions[0].addr == Address(base)
    assert result.transactions[0].data == b"\0"


def small_controller_retries_then_drains() -> None:
    controller = DramControllerConfig(
        read_buffer=2,
        write_buffer=2,
        write_low_threshold=1,
        write_high_threshold=1,
        min_reads_per_switch=1,
        min_writes_per_switch=1,
        max_parent_requests=8,
        frontend_latency=Tick(10_000),
        backend_latency=Tick(10_000),
    )
    board = Board()
    source = board.add(
        Traffic(
            [
                Write(Tick(0), Address(0), bytes([0x11]) * 64),
                Write(Tick(1), Address(0), bytes([0x22]) * 128),
            ]
        )
    )
    ram = board.add(
        NativeDram(
            size_bytes=128,
            ticks_per_second=TICKS_PER_SECOND,
            controller=controller,
        )
    )
    board.connect(source.requests, ram.input)
    result = board.build().run(RunLimit(events=1_000, ticks=Tick(100_000)))
    assert result.stop_reason == StopReason.IDLE
    assert result.drain_complete
    assert result.final_tick < Tick(100_000)
    assert result.stats.accepted == 2
    assert result.stats.rejected >= 1
    assert result.stats.retries >= 1
    assert len(result.transactions) == 2
    assert all(tx.delivered_at is not None for tx in result.transactions)


def snapshot_controllers() -> None:
    assert controller_snapshot(TICKS_PER_SECOND) == {
        "read_buffer": 64,
        "write_buffer": 128,
        "write_low_threshold": 64,
        "write_high_threshold": 108,
        "min_reads_per_switch": 16,
        "min_writes_per_switch": 16,
        "max_parent_requests": 192,
        "frontend_latency": 10_000,
        "backend_latency": 10_000,
        "scheduler": "frfcfs",
    }
    custom = DramControllerConfig(
        read_buffer=3,
        write_buffer=5,
        write_low_threshold=1,
        write_high_threshold=4,
        min_reads_per_switch=2,
        min_writes_per_switch=3,
        max_parent_requests=11,
        frontend_latency=Tick(1_000),
        backend_latency=Tick(2_000),
        scheduler=DramSchedulerPolicy.FCFS,
    )
    assert controller_snapshot(TICKS_PER_SECOND, custom) == {
        "read_buffer": 3,
        "write_buffer": 5,
        "write_low_threshold": 1,
        "write_high_threshold": 4,
        "min_reads_per_switch": 2,
        "min_writes_per_switch": 3,
        "max_parent_requests": 11,
        "frontend_latency": 1_000,
        "backend_latency": 2_000,
        "scheduler": "fcfs",
    }
    scaled = controller_snapshot(2 * TICKS_PER_SECOND)
    assert scaled["frontend_latency"] == 20_000
    assert scaled["backend_latency"] == 20_000


def repeated_runs() -> None:
    board = Board()
    source = board.add(
        Traffic(
            [
                Read(Tick(0), Address(0), 1),
                Write(Tick(1), Address(0), b"Z"),
                Read(Tick(20_000), Address(0), 1),
            ]
        )
    )
    ram = board.add(NativeDram(size_bytes=64, ticks_per_second=TICKS_PER_SECOND))
    board.connect(source.requests, ram.input)
    machine = board.build()
    first = machine.run(RunLimit(events=10_000))
    second = machine.run(RunLimit(events=10_000))
    assert first == second
    for run in (first, second):
        assert run.stop_reason == StopReason.IDLE
        assert run.drain_complete
        by_id = {tx.id: tx for tx in run.transactions}
        assert by_id[0].data == b"\0"
        assert by_id[2].data == b"Z"


def malformed_controller() -> None:
    controller = DramControllerConfig(
        read_buffer=2,
        write_buffer=2,
        write_low_threshold=2,
        write_high_threshold=1,
        min_reads_per_switch=1,
        min_writes_per_switch=1,
        max_parent_requests=8,
        frontend_latency=Tick(10_000),
        backend_latency=Tick(10_000),
    )
    board = Board()
    source = board.add(Traffic([]))
    ram = board.add(
        NativeDram(
            size_bytes=64,
            ticks_per_second=TICKS_PER_SECOND,
            controller=controller,
        )
    )
    board.connect(source.requests, ram.input)
    try:
        board.build()
    except ConfigurationError as error:
        assert "write low threshold" in str(error)
    else:
        raise AssertionError("Expected a named controller threshold error")


def page_policy_snapshot() -> None:
    board = Board()
    source = board.add(Traffic([]), name="traffic")
    ram = board.add(
        NativeDram(
            size_bytes=64,
            ticks_per_second=TICKS_PER_SECOND,
            page_policy=DramPagePolicy.CLOSE_ADAPTIVE,
            max_accesses_per_row=2,
            address_mapping=DramAddressMapping.RO_CO_RA_BA_CH,
            preset=DramPreset.DDR5_4400_4X8,
            ranks_per_channel=2,
            channels=2,
            enable_dram_powerdown=True,
            qos_priorities=2,
            qos_policy=FixedPriorityQosPolicy({"traffic": 1}),
        ),
        name="memory",
    )
    board.connect(source.requests, ram.input)
    instances = board.build().snapshot()["instances"]
    assert isinstance(instances, dict)
    memory = instances["memory"]
    assert isinstance(memory, dict)
    device = memory["device"]
    assert isinstance(device, dict)
    assert device["page_policy"] == "close_adaptive"
    assert device["max_accesses_per_row"] == 2
    assert device["address_mapping"] == "RoCoRaBaCh"
    assert device["preset"] == "DDR5_4400_4x8"
    geometry = device["geometry"]
    assert isinstance(geometry, dict)
    assert geometry["ranks_per_channel"] == 2
    assert geometry["channels"] == 2
    assert device["enable_dram_powerdown"] is True
    assert device["qos_priorities"] == 2
    qos_policy = device["qos_policy"]
    assert isinstance(qos_policy, dict)
    assert qos_policy["kind"] == "fixed_priority"
    assert qos_policy["default_priority"] == 0
    assert qos_policy["requestor_priorities"] == [[0, 1]]


def hbm_preset_snapshot() -> None:
    board = Board()
    source = board.add(Traffic([]))
    ram = board.add(
        NativeDram(
            size_bytes=64,
            ticks_per_second=TICKS_PER_SECOND,
            preset=DramPreset.HBM_1000_4H_1X128,
        ),
        name="memory",
    )
    board.connect(source.requests, ram.input)
    instances = board.build().snapshot()["instances"]
    assert isinstance(instances, dict)
    memory = instances["memory"]
    assert isinstance(memory, dict)
    device = memory["device"]
    assert isinstance(device, dict)
    assert device["preset"] == "HBM_1000_4H_1x128"
    assert device["page_policy"] == "open_adaptive"
    assert device["max_accesses_per_row"] == 16
    geometry = device["geometry"]
    assert isinstance(geometry, dict)
    assert geometry["bank_groups_per_rank"] == 0
    assert geometry["banks_per_rank"] == 8
    assert geometry["burst_bytes"] == 64


def oversized_write_faults() -> None:
    controller = DramControllerConfig(
        read_buffer=2,
        write_buffer=2,
        write_low_threshold=1,
        write_high_threshold=2,
        min_reads_per_switch=1,
        min_writes_per_switch=1,
        max_parent_requests=8,
        frontend_latency=Tick(10_000),
        backend_latency=Tick(10_000),
    )
    board = Board()
    source = board.add(Traffic([Write(Tick(0), Address(0), bytes(192))]))
    ram = board.add(
        NativeDram(
            size_bytes=256,
            ticks_per_second=TICKS_PER_SECOND,
            controller=controller,
        )
    )
    board.connect(source.requests, ram.input)
    result = board.build().run(RunLimit(events=1_000))
    assert result.stop_reason == StopReason.IDLE
    assert len(result.transactions) == 1
    assert result.transactions[0].fault == "RequestTooLarge"
    assert result.transactions[0].delivered_at is not None


if __name__ == "__main__":
    cold_read()
    high_address_router()
    small_controller_retries_then_drains()
    snapshot_controllers()
    page_policy_snapshot()
    hbm_preset_snapshot()
    repeated_runs()
    malformed_controller()
    oversized_write_faults()
    print("NativeDram: cold read, router, retry drain, snapshots, replay, faults")
