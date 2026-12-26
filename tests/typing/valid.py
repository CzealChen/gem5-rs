from typing import assert_type

from gem5rs import (
    Address,
    AddressRange,
    ArrayPorts,
    Bandwidth,
    BlockingCore,
    Board,
    Cache,
    Commit,
    CoreHandle,
    CpuStatistics,
    DifftestStatistics,
    DirectionPredictor,
    DmaHandle,
    DramAddressMapping,
    DramControllerConfig,
    DramPagePolicy,
    DramPreset,
    DramSchedulerPolicy,
    DramStatistics,
    DualBankRam,
    Exit,
    Fault,
    FiveStageCore,
    FixedPriorityQosPolicy,
    FixedRam,
    Interconnect,
    InterconnectHandle,
    L1Cache,
    LayerStatistics,
    MachineTimer,
    MemoryMover,
    NativeDram,
    NativeDramStatistics,
    OutOfOrderConfig,
    OutOfOrderCore,
    OutOfOrderStatistics,
    Paused,
    PipelineConfig,
    PipelineStatistics,
    RamulatorRam,
    Read,
    RequestorHandle,
    RunLimit,
    RunResult,
    SimpleUart,
    SimulatedTimerClock,
    Simulation,
    StageStatistics,
    Statistics,
    StopReason,
    TargetHandle,
    TargetStatistics,
    Tick,
    TimerHandle,
    Traffic,
    Transaction,
    WallTimerClock,
    Write,
    dma_registers,
)


def experiment() -> tuple[int, ...]:
    board = Board()
    src = board.add(Traffic([Write(at=Tick(0), addr=Address(0), data=b"A")]))
    ram = board.add(FixedRam(size_bytes=64, latency=Tick(10), capacity=1))
    board.connect(src.requests, ram.input)
    result = board.build().run(RunLimit(events=100))
    return tuple(
        int(tx.completed_at)
        for tx in result.transactions
        if tx.completed_at is not None
    )


def dma_assembly(elf: bytes) -> None:
    board = Board()
    cpu = board.add(BlockingCore(elf, Address(4096), machine_mode=True))
    shared = AddressRange(Address(0), 4096)
    dma = board.add(MemoryMover(Address(4096), Tick(3), shared, 4))
    mmio = AddressRange(Address(4096), dma_registers()["span"])
    router = board.add(Interconnect(3, [shared, mmio], capacity=3))
    cache = board.add(Cache(shared))
    ram = board.add(FixedRam(4096, Tick(10), 1))
    assert_type(dma, DmaHandle)
    board.connect(cpu.ifetch, router.inputs[0])
    board.connect(cpu.daccess, router.inputs[1])
    board.connect(dma.requests, router.inputs[2])
    board.connect(router.outputs[0], cache.input)
    board.connect(cache.requests, ram.input)
    board.connect(router.outputs[1], dma.input)
    board.connect_interrupt(dma.interrupt, cpu.machine_external_interrupt)


def ramulator_assembly() -> None:
    board = Board()
    source = board.add(
        Traffic([Read(Tick(0), Address(0), 1)], priority=1), name="traffic"
    )
    ram = board.add(RamulatorRam(64, 1_000_000_000_000), name="dram")
    assert_type(ram, TargetHandle)
    board.connect(source.requests, ram.input)
    result = board.build().run(RunLimit(events=100))
    assert_type(result.layers.drams["dram.input"], DramStatistics)


def console_assembly() -> None:
    board = Board()
    source = board.add(Traffic([Write(Tick(0), Address(4096), b"A")]))
    console = board.add(SimpleUart(Address(4096), 4096, Tick(3)))
    assert_type(console, TargetHandle)
    board.connect(source.requests, console.input)


def native_dram_assembly() -> None:
    board = Board()
    source = board.add(Traffic([Read(Tick(0), Address(0), 1)]))
    dram = board.add(
        NativeDram(
            size_bytes=64,
            ticks_per_second=1_000_000_000_000,
            controller=DramControllerConfig(
                read_buffer=64,
                write_buffer=128,
                write_low_threshold=64,
                write_high_threshold=108,
                min_reads_per_switch=16,
                min_writes_per_switch=16,
                max_parent_requests=192,
                frontend_latency=Tick(10_000),
                backend_latency=Tick(10_000),
                scheduler=DramSchedulerPolicy.FCFS,
            ),
            page_policy=DramPagePolicy.CLOSE_ADAPTIVE,
            max_accesses_per_row=2,
            address_mapping=DramAddressMapping.RO_CO_RA_BA_CH,
            preset=DramPreset.DDR5_4400_4X8,
            ranks_per_channel=2,
            channels=2,
            enable_dram_powerdown=True,
            qos_priorities=2,
            qos_policy=FixedPriorityQosPolicy({"traffic": 1}),
        )
    )
    assert_type(dram, TargetHandle)
    board.connect(source.requests, dram.input)
    with board.build().start() as session:
        assert_type(session, Simulation)
        result = session.advance(events=10, until=Tick(100))
        assert_type(result, Paused | RunResult)
        if isinstance(result, Paused):
            assert_type(result.tick, Tick)
        else:
            assert_type(result.layers.native_drams, dict[str, NativeDramStatistics])


def out_of_order_assembly(elf: bytes) -> None:
    board = Board()
    config = OutOfOrderConfig(
        rob_entries=16,
        issue_width=1,
        load_queue_entries=16,
        store_queue_entries=16,
        physical_registers=64,
        fetch_width=2,
        fetch_buffer_bytes=16,
        fetch_queue_entries=16,
        dispatch_width=2,
        decode_width=1,
        rename_width=1,
        fetch_to_decode_delay=1,
        decode_to_rename_delay=1,
        rename_to_iew_delay=1,
        iew_to_commit_delay=1,
        iew_to_fetch_delay=2,
        commit_to_fetch_delay=2,
        decode_to_fetch_delay=2,
        rename_to_decode_delay=2,
        commit_to_decode_delay=2,
        wb_width=2,
        alu_units=2,
        alu_latency=1,
        alu_pipelined=True,
        multiply_divide_units=1,
        multiply_latency=3,
        multiply_pipelined=True,
        divide_latency=16,
        divide_pipelined=False,
        memory_units=2,
        cache_load_ports=200,
        cache_store_ports=200,
        lfst_entries=1024,
        ssit_entries=1024,
        ssit_assoc=1,
        store_set_clear_period=250_000,
    )
    core = board.add(OutOfOrderCore(elf, Address(64), out_of_order=config))
    assert_type(core, CoreHandle)
    board.connect(core.ifetch, board.add(FixedRam(64, Tick(1), 1)).input)


def assemble(elf: bytes) -> None:
    board = Board()
    traffic = board.add(Traffic([Read(Tick(0), Address(0), 1)]))
    core = board.add(
        BlockingCore(elf=elf, stack_pointer=Address(64), machine_mode=True)
    )
    ram = board.add(DualBankRam(64, Tick(10), 8))
    exit_port = board.add(Exit(Address(64)))
    router = board.add(
        Interconnect(
            3,
            [AddressRange(Address(0), 64), AddressRange(Address(64), 8)],
            priority=[1, 2, 0],
        )
    )
    assert_type(traffic, RequestorHandle)
    assert_type(core, CoreHandle)
    assert_type(ram, TargetHandle)
    assert_type(exit_port, TargetHandle)
    assert_type(router, InterconnectHandle)
    board.connect(traffic.requests, router.inputs[0])
    board.connect(core.ifetch, router.inputs[1])
    board.connect(core.daccess, router.inputs[2])
    board.connect(router.outputs[0], ram.input)
    board.connect(router.outputs[1], exit_port.input)
    result = board.build().run(RunLimit(events=100))
    assert_type(result.stop_reason, StopReason)
    assert_type(result.final_tick, Tick)
    assert_type(result.exit_code, int | None)
    assert_type(result.fault, Fault | None)
    assert_type(result.transactions, tuple[Transaction, ...])
    assert_type(result.transactions[0].arrived_at, Tick)
    assert_type(result.transactions[0].attempts, tuple[Tick, ...])
    assert_type(result.transactions[0].retries, tuple[Tick, ...])
    assert_type(result.transactions[0].data, bytes | None)
    assert_type(result.commits, tuple[Commit, ...])
    assert_type(result.commits[0].pc, Address)
    assert_type(result.region_layers, tuple[LayerStatistics, ...])
    assert_type(result.layers.cpus["cpu"], CpuStatistics)
    assert_type(result.layers.cpus["cpu"].arithmetic_stall_ticks, Tick)
    assert_type(result.layers.cpus["cpu"].csr_serialization_ticks, Tick)
    assert_type(result.layers.cpus["cpu"].wfi_wait_ticks, Tick)
    assert_type(result.layers.cpus["cpu"].wfi_wakeups, int)
    pipeline = result.layers.cpus["cpu"].pipeline
    assert_type(pipeline, PipelineStatistics | None)
    out_of_order = result.layers.cpus["cpu"].out_of_order
    assert_type(out_of_order, OutOfOrderStatistics | None)
    if out_of_order is not None:
        assert_type(out_of_order.rob_occupancy.buckets, dict[str, int])
        assert_type(out_of_order.load_queue_occupancy.buckets, dict[str, int])
        assert_type(out_of_order.store_queue_full_cycles, int)
        assert_type(out_of_order.loads_completed, int)
        assert_type(out_of_order.memory_order_violations, int)
        assert_type(out_of_order.fu_wait_events, int)
        assert_type(out_of_order.writeback_stalled_cycles, int)
        assert_type(out_of_order.store_set_predictions, int)
    if pipeline is not None:
        assert_type(pipeline.stages["ex"], StageStatistics)
        assert_type(pipeline.bypass["mem_load"].store_data, int)
        assert_type(pipeline.recovery.buckets, dict[str, int])
    assert_type(result.layers.targets["ram.input"], TargetStatistics)
    assert_type(result.stats, Statistics)
    assert_type(result.difftest, DifftestStatistics | None)


def timer_assembly(elf: bytes, five_stage: bool) -> None:
    board = Board()
    model = (
        FiveStageCore(
            elf,
            Address(0x80010000),
            machine_mode=True,
            pipeline=PipelineConfig(
                multiply_cycles=3,
                divide_cycles=16,
                store_lookup_cycles=2,
                direction_predictor=DirectionPredictor.TOURNAMENT,
            ),
        )
        if five_stage
        else BlockingCore(elf, Address(0x80010000), machine_mode=True)
    )
    core = board.add(model)
    assert_type(core, CoreHandle)
    timer = board.add(
        MachineTimer(Address(0x2000000), SimulatedTimerClock(Tick(1000)), Tick(10))
    )
    assert_type(timer, TimerHandle)
    ram = board.add(FixedRam(65536, Tick(1), 1))
    router = board.add(
        Interconnect(
            2,
            [
                AddressRange(Address(0x80000000), 65536),
                AddressRange(Address(0x2000000), 16),
            ],
        )
    )
    board.connect(core.ifetch, router.inputs[0])
    board.connect(core.daccess, router.inputs[1])
    board.connect(router.outputs[0], ram.input)
    board.connect(router.outputs[1], timer.input)
    board.connect_interrupt(timer.interrupt, core.timer_interrupt)
    # Wall time is an alternative clock configuration on the same device/ports.
    MachineTimer(Address(0x2000000), WallTimerClock(frequency_hz=1_000_000), Tick(10))


def serial_interconnects(board: Board, window: AddressRange) -> None:
    first = board.add(Interconnect(1, [window], capacity=2))
    second = board.add(Interconnect(1, [window], capacity=1))
    board.connect(first.outputs[0], second.inputs[0])


def pipeline_ports(board: Board, elf: bytes) -> None:
    core = board.add(FiveStageCore(elf, Address(4096)))
    board.connect(core.ifetch, board.add(FixedRam(4096, Tick(1), 1)).input)
    board.connect(core.daccess, board.add(FixedRam(4096, Tick(1), 1)).input)


def pipeline_cache_ports(board: Board, elf: bytes) -> None:
    core = board.add(FiveStageCore(elf, Address(4096)))
    instruction = board.add(L1Cache(AddressRange(Address(0), 4096), read_only=True))
    data = board.add(L1Cache(AddressRange(Address(0), 4096)))
    memory = board.add(FixedRam(4096, Tick(1), 1))
    board.connect(core.ifetch, instruction.input)
    board.connect(core.daccess, data.input)
    board.connect(instruction.requests, memory.input)
    board.connect(data.requests, memory.input)


def configuration_snapshot(board: Board) -> dict[str, object]:
    return board.build().snapshot()


def shared_cache(board: Board, window: AddressRange) -> None:
    private = board.add(Cache(window))
    bus = board.add(Interconnect(1, [window]))
    shared = board.add(Cache(window))
    board.connect(private.requests, bus.inputs[0])
    board.connect(bus.outputs[0], shared.input)
    board.connect(
        shared.requests, board.add(FixedRam(window.size_bytes, Tick(1), 1)).input
    )


def bandwidth_configuration() -> None:
    rate = Bandwidth(bytes_per_cycle=16, period=Tick(1000))
    FixedRam(4096, Tick(100), 4, bandwidth=rate)
    Interconnect(1, [AddressRange(Address(0), 4096)], bandwidth=rate)


def cache_array_configuration() -> None:
    ports = ArrayPorts(ports=1, issue_interval=Tick(1000))
    Cache(
        AddressRange(Address(0), 4096),
        tag_ports=ports,
        data_ports=ports,
        data_latency=Tick(1000),
    )
