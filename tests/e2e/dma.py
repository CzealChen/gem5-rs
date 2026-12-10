import json
import os
import subprocess
import sys
from dataclasses import asdict
from itertools import accumulate
from pathlib import Path

from gem5rs import (
    AccessKind,
    Address,
    AddressRange,
    BlockingCore,
    Board,
    ConfigurationError,
    Exit,
    FiveStageCore,
    FixedRam,
    Interconnect,
    L1Cache,
    Machine,
    MemoryMover,
    RamulatorRam,
    RunLimit,
    StopReason,
    Tick,
    dma_registers,
)

RAM = Address(0x8000_0000)
SHARED = AddressRange(Address(RAM + 0x1000), 0x1000)
SCRATCH = Address(RAM + 0x2000)
MMIO = Address(0x1000_0000)
EXIT = Address(0x10_0000)
RAM_BYTES = 0x4000


def assemble(
    elf: bytes,
    ram: FixedRam | RamulatorRam,
    *,
    pipeline: bool,
    shared: AddressRange = SHARED,
) -> Machine:
    board = Board()
    stack = Address(RAM + 0x1000 - 16)
    core = board.add(
        FiveStageCore(elf, stack, Tick(1000), machine_mode=True)
        if pipeline
        else BlockingCore(elf, stack, Tick(1000), machine_mode=True),
        name="cpu",
    )
    mover = board.add(MemoryMover(MMIO, Tick(1000), shared, 4), name="dma")
    cached = AddressRange(RAM, 0x1000)
    icache = board.add(L1Cache(cached, read_only=True), name="icache")
    dcache = board.add(L1Cache(cached), name="dcache")
    router = board.add(
        Interconnect(
            3,
            [
                AddressRange(RAM, RAM_BYTES),
                AddressRange(MMIO, dma_registers()["span"]),
                AddressRange(EXIT, 4),
            ],
            capacity=3,
        )
    )
    memory = board.add(ram, name="memory")
    exit_port = board.add(Exit(EXIT, width_bytes=4))
    board.connect(core.ifetch, icache.input)
    board.connect(core.daccess, dcache.input)
    board.connect(icache.requests, router.inputs[0])
    board.connect(dcache.requests, router.inputs[1])
    board.connect(mover.requests, router.inputs[2])
    board.connect(router.outputs[0], memory.input)
    board.connect(router.outputs[1], mover.input)
    board.connect(router.outputs[2], exit_port.input)
    board.connect_interrupt(mover.interrupt, core.machine_external_interrupt)
    return board.build()


def main(output: Path) -> None:
    root = Path(os.environ["GEM5RS_REPO_ROOT"])
    output.parent.mkdir(parents=True, exist_ok=True)
    elf = output.with_suffix(".elf")
    registers = dma_registers()
    defines = {f"DMA_{name.upper()}": value for name, value in registers.items()}
    defines.update(DMA_BASE=MMIO, SHARED_BASE=SHARED.start, SCRATCH_BASE=SCRATCH)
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
            "-Wl,--no-relax,--build-id=none",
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
    image = elf.read_bytes()
    fixed = FixedRam(RAM_BYTES, Tick(1000), 1)
    backends: dict[str, FixedRam | RamulatorRam] = {
        "fixed": fixed,
        "ramulator": RamulatorRam(RAM_BYTES, 10**12),
    }
    try:
        assemble(image, fixed, pipeline=False, shared=AddressRange(RAM, 32))
    except ConfigurationError as exc:
        assert "overlaps cache coverage" in str(exc)
    else:
        raise AssertionError("DMA accepted a cacheable shared region")
    results: dict[str, object] = {}
    for backend, ram in backends.items():
        for pipeline in (False, True):
            label = f"{backend}-{'five-stage' if pipeline else 'blocking'}"
            machine = assemble(image, ram, pipeline=pipeline)
            result = machine.run(RunLimit(events=2_000_000, ticks=Tick(200_000_000)))
            assert result.stop_reason == StopReason.EXIT, (
                label,
                result.stop_reason,
                result.fault,
            )
            assert result.exit_code == 0 and result.drain_complete, (
                label,
                result.exit_code,
            )
            transfers = [tx for tx in result.transactions if tx.source == "dma"]
            writes = [tx for tx in transfers if tx.kind == AccessKind.WRITE]
            assert sum(tx.size_bytes for tx in writes) == 139 + 8 + 17
            assert all(tx.delivered_at is not None for tx in transfers)
            first_end = next(
                tx.id
                for tx, written in zip(
                    writes, accumulate(tx.size_bytes for tx in writes), strict=True
                )
                if written == 139
            )
            first_copy = [tx for tx in transfers if tx.id <= first_end]
            begin = min(
                int(tx.accepted_at) for tx in first_copy if tx.accepted_at is not None
            )
            end = max(
                int(tx.delivered_at) for tx in first_copy if tx.delivered_at is not None
            )
            competing = [
                int(tx.accepted_at)
                for tx in result.transactions
                if tx.source == "cpu"
                and tx.addr == SCRATCH
                and tx.accepted_at is not None
                and begin <= tx.accepted_at <= end
            ]
            assert competing
            for tx in transfers:
                assert SHARED.start <= tx.addr < SHARED.start + SHARED.size_bytes
            results[label] = {
                "configuration": machine.snapshot(),
                "tick": result.final_tick,
                "bytes_copied": sum(tx.size_bytes for tx in writes),
                "first_copy": {
                    "accepted_tick": begin,
                    "delivered_tick": end,
                    "bytes": 139,
                    "competing_cpu_accept_ticks": competing,
                    "transactions": [
                        {
                            "id": tx.id,
                            "address": tx.addr,
                            "kind": tx.kind,
                            "bytes": tx.size_bytes,
                            "accepted_tick": tx.accepted_at,
                            "completed_tick": tx.completed_at,
                            "delivered_tick": tx.delivered_at,
                        }
                        for tx in first_copy
                    ],
                },
                "interconnects": {
                    name: asdict(counts)
                    for name, counts in result.layers.interconnects.items()
                },
                "dma_requests": len(transfers),
                "drain_complete": result.drain_complete,
            }
            print(f"{label}: {len(transfers)} DMA requests, tick {result.final_tick}")
    output.write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
