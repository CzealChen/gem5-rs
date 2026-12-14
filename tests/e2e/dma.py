import hashlib
import json
import os
import subprocess
import sys
from collections.abc import Callable
from concurrent.futures import ProcessPoolExecutor
from dataclasses import asdict, replace
from enum import IntEnum
from functools import partial
from multiprocessing import get_context
from pathlib import Path
from time import perf_counter
from typing import TYPE_CHECKING

from gem5rs import (
    AccessKind,
    Address,
    AddressRange,
    BlockingCore,
    Board,
    Cache,
    ConfigurationError,
    Exit,
    FiveStageCore,
    FixedRam,
    Interconnect,
    L1Cache,
    Machine,
    MemoryMover,
    NativeDram,
    Paused,
    RamulatorRam,
    RunLimit,
    RunResult,
    StopReason,
    Tick,
    Traffic,
    Transaction,
    TransactionState,
    Write,
    _native,
    dma_registers,
)

if TYPE_CHECKING or not __package__:
    from checkpoint_steps import check_segmented_drain
else:
    from .checkpoint_steps import check_segmented_drain


RAM = Address(0x8000_0000)
SHARED = AddressRange(Address(RAM + 0x1000), 0x1000)
SCRATCH = Address(RAM + 0x2000)
MMIO = Address(0x1000_0000)
EXIT = Address(0x10_0000)
RAM_BYTES = 0x4000
COPY_SOURCE = Address(SHARED.start + 0x83)
COPY_DESTINATION = Address(SHARED.start + 0x203)
COPY_BYTES = 139
INTERRUPT_BYTES = 17
RESERVED = Address(SHARED.start + 0x300)
LR_BYTES = 8
RESERVATION_WRITES = ((0, LR_BYTES), (LR_BYTES, 1), (LR_BYTES - 1, 1))
RESET_SOURCE = Address(SHARED.start + 0x500)
RESET_DESTINATION = Address(SHARED.start + 0x800)
RESET_BYTES = 256
CPU_ITERATIONS = 20
ROUTER_CAPACITY = 3
MODE_ADDRESS = Address(SCRATCH + 8)
TICKS_PER_SECOND = 10**12
CPU_CYCLE = Tick(1000)


class Mode(IntEnum):
    CPU = 1
    DMA = 2
    BOTH = 3
    CORRUPT = 4
    MISDIRECT = 5


def assemble(
    elf: bytes,
    ram: FixedRam | NativeDram | RamulatorRam,
    *,
    pipeline: bool,
    shared: AddressRange = SHARED,
    shared_cache: bool = False,
    window: int = 4,
    mode: Mode | None = None,
) -> Machine:
    board = Board()
    stack = Address(RAM + 0x1000 - 16)
    core = board.add(
        FiveStageCore(elf, stack, CPU_CYCLE, machine_mode=True)
        if pipeline
        else BlockingCore(elf, stack, CPU_CYCLE, machine_mode=True),
        name="cpu",
    )
    mover = board.add(MemoryMover(MMIO, Tick(1000), shared, window), name="dma")
    cached = AddressRange(RAM, 0x1000)
    icache = board.add(L1Cache(cached, read_only=True), name="icache")
    dcache = board.add(L1Cache(cached), name="dcache")
    router = board.add(
        Interconnect(
            3 if mode is None else 4,
            [
                AddressRange(RAM, RAM_BYTES),
                AddressRange(MMIO, dma_registers()["span"]),
                AddressRange(EXIT, 4),
            ],
            capacity=ROUTER_CAPACITY,
        ),
        name="fabric",
    )
    memory = board.add(ram, name="memory")
    exit_port = board.add(Exit(EXIT, width_bytes=4))
    board.connect(core.ifetch, icache.input)
    board.connect(core.daccess, dcache.input)
    board.connect(icache.requests, router.inputs[0])
    board.connect(dcache.requests, router.inputs[1])
    board.connect(mover.requests, router.inputs[2])
    if mode is not None:
        config = board.add(
            Traffic([Write(Tick(0), MODE_ADDRESS, mode.to_bytes(8, "little"))])
        )
        board.connect(config.requests, router.inputs[3])
    if shared_cache:
        cache = board.add(Cache(shared, sets=4, ways=2), name="shared")
        board.connect(router.outputs[0], cache.input)
        board.connect(cache.requests, memory.input)
    else:
        board.connect(router.outputs[0], memory.input)
    board.connect(router.outputs[1], mover.input)
    board.connect(router.outputs[2], exit_port.input)
    board.connect_interrupt(mover.interrupt, core.machine_external_interrupt)
    return board.build()


def require_pause(outcome: Paused | RunResult) -> Paused:
    if not isinstance(outcome, Paused):
        raise TypeError(f"expected pause, got {outcome.stop_reason}")
    return outcome


def require_shutdown(result: RunResult, expected_exit: int = 0) -> None:
    if (
        result.stop_reason != StopReason.EXIT
        or result.exit_code != expected_exit
        or result.fault is not None
        or result.failure is not None
        or not result.drain_complete
        or result.outstanding != 0
    ):
        raise ValueError(
            f"guest shutdown failed: {result.stop_reason}, exit={result.exit_code}, "
            f"expected={expected_exit}, fault={result.fault}, failure={result.failure}, "
            f"drained={result.drain_complete}, outstanding={result.outstanding}"
        )


def delivered(tx: Transaction) -> tuple[int, int, int]:
    accepted, completed, received = tx.accepted_at, tx.completed_at, tx.delivered_at
    if (
        accepted is None
        or completed is None
        or received is None
        or not 0 <= accepted <= completed <= received
        or tx.state != TransactionState.DELIVERED
        or tx.fault is not None
    ):
        raise ValueError(f"invalid completion for {tx.source} request {tx.id}")
    return int(accepted), int(completed), int(received)


def dma_requests(result: RunResult) -> list[Transaction]:
    return [tx for tx in result.transactions if tx.source == "dma"]


def check_reservations(result: RunResult) -> tuple[Transaction, Transaction]:
    counters = result.layers.transactions
    invalidated = sum(offset < LR_BYTES for offset, _ in RESERVATION_WRITES)
    if (
        counters["load_reserved"] != len(RESERVATION_WRITES)
        or counters["store_conditional_success"]
        != len(RESERVATION_WRITES) - invalidated
        or counters["store_conditional_failure"] != invalidated
        or counters["reservation_write_invalidations"] != invalidated
    ):
        raise ValueError(f"unexpected LR/SC accounting: {counters}")
    atomic = [
        tx
        for tx in result.transactions
        if tx.source == "cpu" and tx.kind == AccessKind.ATOMIC and tx.addr == RESERVED
    ]
    writes = [
        tx
        for tx in dma_requests(result)
        if tx.kind == AccessKind.WRITE and RESERVED <= tx.addr <= RESERVED + LR_BYTES
    ]
    surviving = []
    for lr, write, sc, (offset, size) in zip(
        atomic[::2], writes, atomic[1::2], RESERVATION_WRITES, strict=True
    ):
        accepted, _, done = delivered(write)
        overlaps = offset < LR_BYTES
        if (
            lr.size_bytes != LR_BYTES
            or sc.size_bytes != LR_BYTES
            or write.addr != RESERVED + offset
            or write.size_bytes != size
            or delivered(lr)[2] > accepted
            or done > delivered(sc)[0]
            or sc.data != int(overlaps).to_bytes(LR_BYTES, "little")
        ):
            raise ValueError(f"incorrect DMA reservation sequence: {lr}, {write}, {sc}")
        if not overlaps:
            surviving.append((write, sc))
    (adjacent,) = surviving
    return adjacent


def wfi_index(result: RunResult) -> int:
    (index,) = [
        i for i, commit in enumerate(result.commits) if commit.instruction == 0x10500073
    ]
    return index


def check_interrupt_wait(result: RunResult, transfers: list[Transaction]) -> int:
    index = wfi_index(result)
    start = result.commits[index].at
    done = max(delivered(tx)[2] for tx in transfers)
    wake = (done + CPU_CYCLE - 1) // CPU_CYCLE * CPU_CYCLE
    cpu = result.layers.cpus["cpu"]
    if (
        cpu.wfi_wait_ticks != max(0, wake - start)
        or cpu.wfi_wakeups != int(done > start)
        or result.commits[index + 1].at < wake
    ):
        raise ValueError(
            f"incorrect WFI timing: start={start}, DMA done={done}, "
            f"wait={cpu.wfi_wait_ticks}, wakeups={cpu.wfi_wakeups}"
        )
    return done - start


def restore_checkpoint(
    build: Callable[[], Machine], saved: bytes, drained: Paused, events: int
) -> RunResult:
    with build().restore(saved) as restored:
        if restored.advance(events=0) != drained:
            raise ValueError("DMA checkpoint boundary changed")
        result = restored.advance(events=events)
        if not isinstance(result, RunResult):
            raise TypeError("restored DMA run exhausted event budget")
        return result


def check_checkpoint(
    build: Callable[[], Machine], limit: RunLimit, at: Tick
) -> tuple[Paused, RunResult]:
    machine = build()
    with machine.start() as original:
        before = require_pause(original.advance(events=limit.events, until=at))
        if before.tick != at:
            raise ValueError(f"missed DMA checkpoint request at {at}")
        drained = require_pause(original.drain(events=limit.events))
        if drained.tick <= at:
            raise ValueError("DMA drain did not advance time")
        saved = original.checkpoint()
        resumed = original.advance(events=limit.events)
        if not isinstance(resumed, RunResult):
            raise TypeError("resumed DMA run exhausted event budget")
        require_shutdown(resumed)
    with ProcessPoolExecutor(max_workers=1, mp_context=get_context("spawn")) as worker:
        restored = worker.submit(
            restore_checkpoint, build, saved, drained, limit.events
        ).result()
        if restored != resumed:
            raise ValueError("restored DMA run differs from resumed run")
    check_segmented_drain(machine, before, drained, saved, resumed, limit.events)
    return drained, resumed


def check_wfi_checkpoint(
    image: bytes, ram: FixedRam | NativeDram, pipeline: bool, limit: RunLimit
) -> None:
    if isinstance(ram, FixedRam):
        ram = replace(ram, latency=Tick(10_000))
    build = partial(assemble, image, ram, pipeline=pipeline, window=1)
    continuous = build().run(limit)
    require_shutdown(continuous)
    start = continuous.commits[wfi_index(continuous)].at
    drained, resumed = check_checkpoint(build, limit, start)
    transfers = [
        tx for tx in dma_requests(resumed) if tx.state != TransactionState.WITHDRAWN
    ]
    offset = check_interrupt_wait(resumed, transfers)
    if offset <= 0 or resumed.commits[wfi_index(resumed)].at != start:
        raise ValueError("checkpoint did not exercise WFI during DMA")
    if drained.tick < start + offset:
        raise ValueError("DMA drain completed before the last response")
    if isinstance(ram, FixedRam) and (
        drained.tick != start + offset
        or drained.tick % CPU_CYCLE == 0
        or resumed != continuous
    ):
        raise ValueError("expected a checkpoint between DMA completion and CPU wake")


def validate_copy(transfers: list[Transaction]) -> None:
    identities = {tx.id for tx in transfers}
    if len(identities) != len(transfers):
        raise ValueError("duplicate DMA transaction")
    reads = sorted(
        (tx for tx in transfers if tx.kind == AccessKind.READ), key=lambda tx: tx.addr
    )
    writes = sorted(
        (tx for tx in transfers if tx.kind == AccessKind.WRITE), key=lambda tx: tx.addr
    )
    if len(reads) + len(writes) != len(transfers):
        raise ValueError("unexpected DMA operation")
    offset = 0
    for read, write in zip(reads, writes, strict=True):
        if (
            read.addr != COPY_SOURCE + offset
            or write.addr != COPY_DESTINATION + offset
            or read.size_bytes <= 0
            or read.size_bytes != write.size_bytes
        ):
            raise ValueError(f"invalid DMA chunk at offset {offset}")
        if delivered(write)[0] < delivered(read)[2]:
            raise ValueError(f"DMA write preceded read delivery at offset {offset}")
        offset += read.size_bytes
    if offset != COPY_BYTES:
        raise ValueError("incomplete DMA copy")


def measure(transfers: list[Transaction], byte_count: int) -> dict[str, object] | None:
    if not transfers:
        return None
    timings = [delivered(tx) for tx in transfers]
    start = min(t[0] for t in timings)
    end = max(t[2] for t in timings)
    if end <= start:
        raise ValueError("zero-latency transfer window")
    transitions = sorted(
        edge
        for accepted, _, received in timings
        if accepted < received
        for edge in ((accepted, 1), (received, -1))
    )
    pending = 0
    peak = 0
    for _, change in transitions:
        pending += change
        peak = max(peak, pending)
    return {
        "first_accepted_tick": start,
        "last_delivered_tick": end,
        "duration_ticks": end - start,
        "bytes": byte_count,
        "peak_in_flight": peak,
        "bytes_per_second": byte_count * TICKS_PER_SECOND / (end - start),
        "transactions": [
            {
                "id": tx.id,
                "address": tx.addr,
                "kind": tx.kind,
                "bytes": tx.size_bytes,
                "accepted_tick": accepted,
                "completed_tick": completed,
                "delivered_tick": received,
            }
            for tx, (accepted, completed, received) in zip(
                transfers, timings, strict=True
            )
        ],
    }


def rejects[T](action: Callable[[T], None], evidence: T) -> None:
    try:
        action(evidence)
    except ValueError:
        return
    raise AssertionError("acceptance gate approved invalid evidence")


def snapshot_record(
    machine: Machine, result: RunResult, host_seconds: float
) -> dict[str, object]:
    return {
        "configuration": machine.snapshot(),
        "stop_reason": result.stop_reason,
        "exit_code": result.exit_code,
        "drain_complete": result.drain_complete,
        "outstanding": result.outstanding,
        "final_tick": result.final_tick,
        "host_seconds": host_seconds,
        "interconnects": {
            name: asdict(counts) for name, counts in result.layers.interconnects.items()
        },
        "native_dram": {
            name: asdict(counts) for name, counts in result.layers.native_drams.items()
        },
        "dram": {name: asdict(counts) for name, counts in result.layers.drams.items()},
    }


def build_guest(root: Path, elf: Path) -> bytes:
    registers = dma_registers()
    writes = ",".join(f"{{{offset},{size}}}" for offset, size in RESERVATION_WRITES)
    defines = {f"DMA_{name.upper()}": value for name, value in registers.items()}
    defines.update(
        DMA_BASE=MMIO,
        RESERVED=RESERVED,
        SCRATCH_BASE=SCRATCH,
        MODE_ADDRESS=MODE_ADDRESS,
        COPY_SOURCE=COPY_SOURCE,
        COPY_DESTINATION=COPY_DESTINATION,
        COPY_BYTES=COPY_BYTES,
        INTERRUPT_BYTES=INTERRUPT_BYTES,
        CPU_ITERATIONS=CPU_ITERATIONS,
        RESET_SOURCE=RESET_SOURCE,
        RESET_DESTINATION=RESET_DESTINATION,
        RESET_BYTES=RESET_BYTES,
        **{f"MODE_{mode.name}": mode.value for mode in Mode},
    )
    subprocess.run(
        [
            "riscv64-none-elf-gcc",
            f"-march={(root / 'workloads/linux/isa').read_text().strip()}",
            "-mabi=lp64",
            "-mcmodel=medany",
            "-mno-relax",
            "-O2",
            "-ffreestanding",
            "-nostdlib",
            "-nostartfiles",
            "-static",
            "-Wl,--no-relax,--build-id=none,--discard-all",
            f"-DRESERVATION_WRITES={{{writes}}}",
            *[f"-D{name}={value}" for name, value in sorted(defines.items())],
            "-T",
            str(root / "workloads/link.ld"),
            str(root / "workloads/start.S"),
            str(root / "workloads/dma_copy.c"),
            "-o",
            str(elf),
        ],
        check=True,
    )
    return elf.read_bytes()


def main(output: Path) -> None:
    root = Path(os.environ["GEM5RS_REPO_ROOT"])
    output.parent.mkdir(parents=True, exist_ok=True)
    output.unlink(missing_ok=True)
    elf = output.with_suffix(".elf")
    image = build_guest(root, elf)
    if build_guest(root, elf) != image:
        raise ValueError("DMA guest ELF changed across consecutive builds")
    fixed = FixedRam(RAM_BYTES, Tick(1000), 1)
    backends: dict[str, FixedRam | NativeDram | RamulatorRam] = {
        "fixed": fixed,
        "native_dram": NativeDram(RAM_BYTES, TICKS_PER_SECOND),
        "ramulator": RamulatorRam(RAM_BYTES, TICKS_PER_SECOND),
    }
    try:
        assemble(image, fixed, pipeline=False, shared=AddressRange(RAM, 32))
    except ConfigurationError as exc:
        if "overlaps cache coverage" not in str(exc):
            raise
    else:
        raise AssertionError("DMA bypassed a private data cache")

    revision = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=root, text=True
    ).strip()
    dirty = bool(
        subprocess.check_output(
            ["git", "status", "--porcelain"], cwd=root, text=True
        ).strip()
    )
    native = _native.__file__
    if native is None:
        raise ValueError("missing native extension path")
    functional: dict[str, object] = {}
    samples: dict[str, object] = {}
    gates: dict[str, object] = {}
    report: dict[str, object] = {
        "passed": False,
        "source_commit": revision,
        "working_tree_dirty": dirty,
        "elf_sha256": hashlib.sha256(image).hexdigest(),
        "native_sha256": hashlib.sha256(Path(native).read_bytes()).hexdigest(),
        "ticks_per_second": TICKS_PER_SECOND,
        "functional": functional,
        "samples": samples,
        "error_injection": gates,
    }
    limit = RunLimit(events=2_000_000, ticks=Tick(200_000_000))
    try:
        for backend, ram in backends.items():
            for pipeline in (False, True):
                label = f"{backend}-{'five-stage' if pipeline else 'blocking'}"
                build_cached = partial(
                    assemble, image, ram, pipeline=pipeline, shared_cache=True
                )
                cached_run = build_cached().run(limit)
                require_shutdown(cached_run)
                adjacent, _ = check_reservations(cached_run)
                if not isinstance(ram, RamulatorRam):
                    drained, resumed = check_checkpoint(
                        build_cached, limit, Tick(delivered(adjacent)[0])
                    )
                    write, sc = check_reservations(resumed)
                    if not delivered(write)[2] <= drained.tick < sc.arrived_at:
                        raise ValueError(
                            f"{label}: checkpoint missed the live reservation"
                        )
                shared = cached_run.caches["shared"]
                if shared.writebacks <= 0 or shared.hits <= 0:
                    raise ValueError(
                        f"{label}: missing shared cache writebacks or hits"
                    )
                build = partial(assemble, image, ram, pipeline=pipeline)
                machine = build()
                start = perf_counter()
                result = machine.run(limit)
                case = snapshot_record(machine, result, perf_counter() - start)
                if isinstance(ram, NativeDram):
                    stats = result.layers.native_drams["memory.input"]
                    target = result.layers.targets["memory.input"]
                    if (
                        stats.reads + stats.writes != target.accepted
                        or stats.completed != target.completed
                        or stats.read_rejections + stats.write_rejections
                        != target.rejected
                        or not stats.read_bursts
                        or not stats.writes
                    ):
                        raise ValueError(f"{label}: inconsistent native DRAM traffic")
                with machine.start() as simulation:
                    require_pause(simulation.advance(events=1, until=Tick(0)))
                    halfway = Tick(result.final_tick // 2)
                    require_pause(
                        simulation.advance(events=limit.events, until=halfway)
                    )
                    if (
                        simulation.advance(events=limit.events, until=limit.ticks)
                        != result
                    ):
                        raise ValueError(
                            f"{label}: segmented run differs from continuous run"
                        )
                functional[label] = case
                require_shutdown(result)
                check_reservations(result)
                requests = dma_requests(result)
                if not isinstance(ram, RamulatorRam):
                    check_checkpoint(build, limit, Tick(delivered(requests[0])[0]))
                    check_wfi_checkpoint(image, ram, pipeline, limit)
                reset_reads = [
                    tx
                    for tx in requests
                    if tx.kind == AccessKind.READ
                    and RESET_SOURCE <= tx.addr < RESET_SOURCE + RESET_BYTES
                ]
                reset_writes = [
                    tx
                    for tx in requests
                    if tx.kind == AccessKind.WRITE
                    and RESET_DESTINATION <= tx.addr < RESET_DESTINATION + RESET_BYTES
                ]
                if (
                    not reset_reads
                    or sum(
                        tx.size_bytes
                        for tx in reset_writes
                        if tx.delivered_at is not None
                    )
                    >= RESET_BYTES
                ):
                    raise ValueError("guest did not reset a live DMA command")
                for tx in requests:
                    if tx.state != TransactionState.WITHDRAWN:
                        delivered(tx)
                    elif tx not in reset_reads and tx not in reset_writes:
                        raise ValueError("transaction withdrawn outside the reset case")
                    if not SHARED.start <= tx.addr < SHARED.start + SHARED.size_bytes:
                        raise ValueError("DMA accessed an address outside shared RAM")
                normal_writes = [
                    tx
                    for tx in requests
                    if tx.kind == AccessKind.WRITE and tx not in reset_writes
                ]
                if (
                    sum(tx.size_bytes for tx in normal_writes)
                    != COPY_BYTES
                    + sum(size for _, size in RESERVATION_WRITES)
                    + INTERRUPT_BYTES
                ):
                    raise ValueError(
                        "functional guest did not complete the expected copies"
                    )
                case["dma_requests"] = len(requests)
                case["reset_writes"] = measure(
                    [tx for tx in reset_writes if tx.delivered_at is not None],
                    sum(
                        tx.size_bytes
                        for tx in reset_writes
                        if tx.delivered_at is not None
                    ),
                )
                print(
                    f"{label}: {len(requests)} DMA requests, tick {result.final_tick}"
                )

            blocking = assemble(image, ram, pipeline=False, mode=Mode.DMA).run(limit)
            require_shutdown(blocking)
            if check_interrupt_wait(blocking, dma_requests(blocking)) <= 0:
                raise ValueError(f"{backend}: blocking core never waited for DMA")

            completion_offsets: list[int] = []
            for window in (1, 4):
                for mode in (Mode.CPU, Mode.DMA, Mode.BOTH):
                    label = f"{backend}-window-{window}-{mode.name.lower()}"
                    machine = assemble(
                        image, ram, pipeline=True, window=window, mode=mode
                    )
                    start = perf_counter()
                    result = machine.run(limit)
                    case = snapshot_record(machine, result, perf_counter() - start)
                    samples[label] = case
                    require_shutdown(result)
                    dma = dma_requests(result)
                    cpu = [
                        tx
                        for tx in result.transactions
                        if tx.source == "cpu" and tx.addr == SCRATCH
                    ]
                    if mode != Mode.CPU:
                        validate_copy(dma)
                        completion_offsets.append(check_interrupt_wait(result, dma))
                    elif dma:
                        raise ValueError("CPU-only sample sent DMA requests")
                    if (
                        mode != Mode.DMA
                        and sum(tx.kind == AccessKind.WRITE for tx in cpu)
                        != CPU_ITERATIONS
                    ):
                        raise ValueError("missing CPU foreground writes")
                    if mode == Mode.DMA and cpu:
                        raise ValueError(
                            "DMA-only sample accessed the CPU working address"
                        )
                    if mode == Mode.BOTH:
                        dma_start = min(delivered(tx)[0] for tx in dma)
                        dma_end = max(delivered(tx)[2] for tx in dma)
                        if not any(
                            delivered(tx)[0] < dma_end and delivered(tx)[2] > dma_start
                            for tx in cpu
                        ):
                            raise ValueError("CPU and DMA did not overlap")
                    case["cpu"] = measure(cpu, sum(tx.size_bytes for tx in cpu))
                    dma_measurement = measure(dma, COPY_BYTES)
                    case["dma"] = dma_measurement
                    if mode == Mode.DMA:
                        if dma_measurement is None:
                            raise ValueError(f"{label}: missing DMA measurements")
                        if dma_measurement["peak_in_flight"] != min(
                            window, ROUTER_CAPACITY
                        ):
                            raise ValueError("DMA did not reach the expected window")
                        retries = result.layers.interconnects["fabric"].retries
                        if (retries > 0) != (window > ROUTER_CAPACITY):
                            raise ValueError(
                                "unexpected backpressure at the shared router"
                            )
                    if mode == Mode.BOTH and window == 4:
                        rejects(validate_copy, dma[1:])
                        rejects(
                            validate_copy,
                            [replace(dma[0], delivered_at=None), *dma[1:]],
                        )
                        rejects(
                            validate_copy,
                            [replace(dma[0], completed_at=Tick(0)), *dma[1:]],
                        )
                        first_read = next(tx for tx in dma if tx.addr == COPY_SOURCE)
                        too_early = Tick(delivered(first_read)[2] - 1)
                        rejects(
                            validate_copy,
                            [
                                replace(tx, accepted_at=too_early)
                                if tx.addr == COPY_DESTINATION
                                else tx
                                for tx in dma
                            ],
                        )
                        gates[f"{backend}-trace"] = [
                            "missing request",
                            "missing completion",
                            "invalid timing",
                            "write before read delivery",
                        ]

            if not min(completion_offsets) < 0 < max(completion_offsets):
                raise ValueError(
                    f"{backend}: expected DMA completion before and after WFI"
                )

        for injection, expected, name in (
            (Mode.CORRUPT, 22, "guest_data"),
            (Mode.MISDIRECT, 9, "misdirected_interrupt_copy"),
        ):
            failed = assemble(image, fixed, pipeline=True, mode=injection).run(limit)
            require_shutdown(failed, expected)
            rejects(require_shutdown, failed)
            gates[name] = {"exit_code": failed.exit_code}
        report["passed"] = True
    finally:
        output.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
