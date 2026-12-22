from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

import m5
import m5.stats
import m5.ticks
from m5.objects import (
    AddrRange,
    BadAddr,
    Cache,
    Clint,
    HiFiveBase,
    Plic,
    PMAChecker,
    RiscvBareMetal,
    RiscvMinorCPU,
    RiscvO3CPU,
    RiscvSystem,
    RiscvTimingSimpleCPU,
    Root,
    SimpleMemory,
    SimpleUart,
    SrcClockDomain,
    SystemXBar,
    Terminal,
    VoltageDomain,
)


def main() -> None:
    feedback = {"minor-0": 0, "minor": 1, "minor-2": 2}
    parser = argparse.ArgumentParser()
    parser.add_argument("cpu", choices=("simple", "o3", *feedback))
    parser.add_argument("latency", choices=("10", "50"))
    parser.add_argument("--input", choices=("test", "train"), default="test")
    args = parser.parse_args()
    cpu, latency = args.cpu, args.latency
    baselines = Path(__file__).resolve().parents[2] / "tests/baselines"
    test = baselines / "p2/microbench-test.elf"
    elf = test if args.input == "test" else baselines / "p5/microbench-train.elf"
    manifest: object = json.loads(elf.with_suffix(".json").read_text())
    digest = hashlib.sha256(elf.read_bytes()).hexdigest()
    if not isinstance(manifest, dict) or manifest.get("elf_sha256") != digest:
        raise ValueError("frozen MicroBench ELF digest mismatch")
    items: object = json.loads(test.with_suffix(".json").read_text())["expected_items"]
    if (
        not isinstance(items, list)
        or not items
        or not all(isinstance(name, str) for name in items)
    ):
        raise ValueError("invalid MicroBench item list")

    print("AM_ELF", digest, flush=True)
    m5.ticks.setGlobalFrequency("1THz")
    ram = AddrRange(0x80000000, size=16 * 1024 * 1024)
    console = AddrRange(0x10000000, size=4096)
    system = RiscvSystem(
        mem_mode="timing", mem_ranges=[ram], cache_line_size=32, exit_on_work_items=True
    )
    system.clk_domain = SrcClockDomain(clock="1GHz", voltage_domain=VoltageDomain())
    system.workload = RiscvBareMetal(bootloader=str(elf))
    if cpu == "simple":
        system.cpu = RiscvTimingSimpleCPU()
    elif cpu == "o3":
        system.cpu = RiscvO3CPU(fetchBufferSize=32)
    else:
        system.cpu = RiscvMinorCPU(
            fetch1ToFetch2BackwardDelay=feedback[cpu],
            executeIssueLimit=1,
            executeCommitLimit=1,
            decodeInputWidth=1,
            executeInputWidth=1,
        )
    system.cpu.mmu.pma_checker = PMAChecker(uncacheable=[console])
    system.cpu.createThreads()
    system.cpu.createInterruptController()
    system.platform = HiFiveBase(
        clint=Clint(pio_addr=0x2000000, num_threads=1),
        plic=Plic(pio_addr=0xC000000, n_src=2, hart_config="MS"),
        uart_int_id=1,
    )
    system.uart = SimpleUart(
        pio_addr=console.start,
        pio_size=console.size(),
        pio_latency="1ns",
        device=Terminal(),
        platform=system.platform,
    )
    system.bus = SystemXBar(
        width=32,
        frontend_latency=0,
        forward_latency=0,
        response_latency=0,
        header_latency=1,
    )
    system.bus.badaddr_responder = BadAddr()
    system.bus.default = system.bus.badaddr_responder.pio
    system.bus.cpu_side_ports = system.system_port
    system.mem = SimpleMemory(range=ram, latency=f"{latency}ns", bandwidth="0GiB/s")
    system.mem.port = system.bus.mem_side_ports
    system.uart.pio = system.bus.mem_side_ports
    system.platform.clint.pio = system.bus.mem_side_ports
    system.platform.plic.pio = system.bus.mem_side_ports
    for instruction in (True, False):
        cache = Cache(
            size="16KiB",
            assoc=1,
            tag_latency=1,
            data_latency=1,
            response_latency=0,
            mshrs=1,
            tgts_per_mshr=1,
            write_buffers=1,
            is_read_only=instruction,
        )
        if instruction:
            system.i = cache
            system.cpu.icache_port = cache.cpu_side
        else:
            system.d = cache
            system.cpu.dcache_port = cache.cpu_side
        cache.mem_side = system.bus.cpu_side_ports
    _root = Root(full_system=True, system=system)
    m5.instantiate()
    markers = [
        (edge, i) for i in range(1, len(items) + 1) for edge in ("workbegin", "workend")
    ]
    for expected in [*markers, ("m5_exit instruction encountered", 0)]:
        event = m5.simulate(
            10_000_000_000 if args.input == "test" else 2_000_000_000_000
        )
        actual = event.getCause(), event.getCode()
        if actual != expected:
            raise RuntimeError(f"expected {expected}, got {actual} at {m5.curTick()}")
        print("MARK", *actual, m5.curTick(), flush=True)
        if event.getCode():
            m5.stats.dump()


if __name__ == "__m5_main__":
    main()
