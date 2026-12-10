from __future__ import annotations

import argparse
from pathlib import Path

import m5
import m5.ticks
from fixture import Fixture
from m5.objects import (
    AddrRange,
    DDR4_2400_8x8,
    MemCtrl,
    PortTerminator,
    ReplayGen,
    Root,
    SrcClockDomain,
    System,
    VoltageDomain,
)

APERTURE = 128 * 1024


def parse_fixture_arg() -> Path:
    parser = argparse.ArgumentParser()
    parser.add_argument("fixture")
    value: object = vars(parser.parse_args())["fixture"]
    if not isinstance(value, str):
        raise TypeError("fixture path must be a string")
    return Path(value)


def validate_bounds(fixture: Fixture) -> None:
    for entry in fixture.entries:
        if entry.address + entry.size > APERTURE:
            raise ValueError("entry lies outside the reference aperture")


def configure(fixture: Fixture, *, exit_on_complete: bool = True) -> Root:
    validate_bounds(fixture)
    system = System(mem_mode="timing", mem_ranges=[AddrRange(APERTURE)])
    system.clk_domain = SrcClockDomain(clock="1GHz", voltage_domain=VoltageDomain())

    mem_ctrl = MemCtrl()
    mem_ctrl.dram = DDR4_2400_8x8()
    mem_ctrl.dram.range = AddrRange(APERTURE)
    mem_ctrl.dram.addr_mapping = "RoRaBaCoCh"
    mem_ctrl.dram.ranks_per_channel = 1
    mem_ctrl.dram.page_policy = "open"
    mem_ctrl.dram.max_accesses_per_row = 0
    mem_ctrl.dram.enable_dram_powerdown = False
    mem_ctrl.static_frontend_latency = "10ns"
    mem_ctrl.static_backend_latency = "10ns"
    mem_ctrl.write_high_thresh_perc = 85
    mem_ctrl.write_low_thresh_perc = 50
    mem_ctrl.min_writes_per_switch = 16
    mem_ctrl.min_reads_per_switch = 16
    mem_ctrl.command_window = "10ns"
    system.mem_ctrl = mem_ctrl

    root = Root(full_system=False, system=system)

    replay = ReplayGen(
        system=system,
        arrive=fixture.arrive,
        source=fixture.source,
        sequence=fixture.sequence,
        address=fixture.address,
        bytes=fixture.byte_count,
        write=fixture.write,
        payload=fixture.payload_hex,
        max_requests=max(1, len(fixture.entries)),
        exit_on_complete=exit_on_complete,
    )
    replay.port = mem_ctrl.port
    system.replay = replay

    terminator = PortTerminator()
    terminator.resp_ports = system.system_port
    system.terminator = terminator
    return root


def run_complete(fixture: Fixture) -> None:
    m5.ticks.setGlobalFrequency("1THz")
    _root = configure(fixture, exit_on_complete=True)
    m5.instantiate()
    event = m5.simulate()
    if event.getCause() != "replay-complete":
        raise RuntimeError(f"unexpected exit cause {event.getCause()!r}")
    replay_tick = m5.curTick()
    m5.drain()
    drain_tick = m5.curTick()
    print(f"REPLAY_TICK {replay_tick}")
    print(f"DRAIN_TICK {drain_tick}")
