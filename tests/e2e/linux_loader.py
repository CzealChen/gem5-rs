import argparse
import json
from concurrent.futures import ProcessPoolExecutor
from dataclasses import replace
from multiprocessing import get_context
from pathlib import Path

from gem5rs import (
    LinuxPayload,
    P6Boot,
    P6FixedMemory,
    P6NativeMemory,
    Paused,
    Privilege,
    RamulatorPreset,
    RunResult,
    Simulation,
    StopReason,
    Tick,
    _native,
)

from tools.linux import validate_serial

SHORT_EVENTS = 100_000
SHORT_TICKS = Tick(1_000_000)
SHORT_INSTRUCTIONS = 32


def _boot(
    reference: Path,
    memory: P6FixedMemory | P6NativeMemory | RamulatorPreset | None,
    events: int,
    ticks: Tick,
    instructions: int,
) -> P6Boot:
    boot = P6Boot(
        firmware=reference / "fw_jump.bin",
        payload=LinuxPayload(reference / "Image", reference / "initramfs.cpio"),
        dtb=reference / "platform.dtb",
        events=events,
        ticks=ticks,
        instructions=instructions,
    )
    return boot if memory is None else replace(boot, memory=memory)


def _record(value: object) -> dict[str, object]:
    if not isinstance(value, dict):
        raise TypeError("boot report must contain objects")
    return value


def _integer(value: object) -> int:
    if not isinstance(value, int) or isinstance(value, bool):
        raise TypeError("boot report must contain integers")
    return value


def check_firmware_reset(reference: Path) -> None:
    configurations = (
        _boot(reference, RamulatorPreset.DDR4_2400R_1CH, 2, Tick(16), 8),
        _boot(reference, None, 2, Tick(16), 8),
        _boot(reference, P6NativeMemory(), 2, Tick(16), 8),
    )
    for config in configurations:
        result = config.run()
        assert result.stop_reason == StopReason.EVENT_LIMIT
        assert bool(result.layers.native_drams) == isinstance(
            config.memory, P6NativeMemory
        )
        assert bool(result.layers.drams) == isinstance(config.memory, RamulatorPreset)
        assert result.stats.events == 2 and result.stats.committed == 0
        assert result.boot is not None and result.boot.stopped_hart is not None
        hart = result.boot.stopped_hart
        assert hart.csrs.satp == 0 and hart.csrs.privilege == 3
        assert hart.csrs.mcountinhibit == hart.csrs.senvcfg == 0
        assert hart.csrs.menvcfg == 1 << 61
        assert len(hart.registers) == 32 and not any(hart.registers[:11])
        assert hart.registers[11] > hart.pc
        assert result.initramfs is not None and result.initramfs.start > hart.pc
        assert result.boot.in_flight and result.boot.in_flight[0].address == hart.pc


def check_native_short_run(reference: Path) -> None:
    config = _boot(
        reference,
        P6NativeMemory(),
        SHORT_EVENTS,
        SHORT_TICKS,
        SHORT_INSTRUCTIONS,
    )
    result = config.run()
    assert result.stop_reason == StopReason.INSTRUCTION_LIMIT
    assert result.stats.committed == SHORT_INSTRUCTIONS
    assert result.boot is not None
    assert result.boot.retired[Privilege.MACHINE] == SHORT_INSTRUCTIONS
    assert result.failure is None and result.drain_complete
    report = _record(json.loads(_native.p6_boot(config.configuration_json())))
    configuration = _record(report["configuration"])
    ram = _record(_record(configuration["instances"])["ram"])
    assert ram["kind"] == "native_dram"
    device = _record(ram["device"])
    window = _record(_record(configuration["address_windows"])["ram.input"])
    start = _integer(window["start"])
    size = _integer(window["size_bytes"])
    assert _integer(device["aperture_start"]) == start
    assert _integer(device["aperture_end"]) == start + size
    assert _integer(device["ticks_per_second"]) == _integer(report["ticks_per_second"])


def finish(session: Simulation, boot: P6Boot, at: Paused) -> RunResult:
    assert session.advance(events=0) == at
    result = session.advance(events=boot.events - at.events, until=boot.ticks)
    assert isinstance(result, RunResult)
    return result


def resume(boot: P6Boot, data: bytes, at: Paused) -> RunResult:
    with boot.restore(data) as session:
        return finish(session, boot, at)


def check_checkpoint(
    boot: P6Boot, events: int, *, trace: bool, until: Tick | None = None
) -> tuple[Paused, RunResult]:
    with boot.start(trace=trace) as session:
        assert isinstance(
            session.advance(
                events=events, until=boot.ticks if until is None else until
            ),
            Paused,
        )
        at = session.drain(events=100_000)
        assert isinstance(at, Paused)
        saved = session.checkpoint()
        print(f"Saved {len(saved)} bytes at {at}", flush=True)
        with ProcessPoolExecutor(
            max_workers=1, mp_context=get_context("spawn")
        ) as worker:
            restored = worker.submit(resume, boot, saved, at)
            original = finish(session, boot, at)
            assert original == restored.result()
            return at, original


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("reference", type=Path)
    parser.add_argument(
        "--linux-checkpoint", nargs="?", const="fixed", choices=("fixed", "native_dram")
    )
    args = parser.parse_args()
    reference = args.reference
    check_firmware_reset(reference)
    check_native_short_run(reference)
    for backend in (None, P6NativeMemory()):
        short = _boot(reference, backend, 1_000_000, Tick(10**12), 1_000)
        at, firmware = check_checkpoint(short, 1_000, trace=True)
        assert len(firmware.commits) == firmware.stats.committed == short.instructions
        assert firmware.commits[-1].at > at.tick
    if args.linux_checkpoint:
        native = args.linux_checkpoint == "native_dram"
        linux = _boot(
            reference,
            P6NativeMemory() if native else P6FixedMemory(),
            10**10,
            Tick(5 * P6Boot.ticks_per_second),
            10**9,
        )
        at, result = check_checkpoint(linux, 1_500_000_000, trace=False)
        assert result.stop_reason == StopReason.EXIT and result.exit_code == 0
        assert result.drain_complete and result.outstanding == 0
        assert bool(result.layers.native_drams) == native
        if native:
            dram = result.layers.native_drams["ram.input"]
            assert dram.read_bursts and dram.write_bursts and dram.refreshes
        assert result.boot is not None and result.boot.retired[Privilege.USER] > 0
        serial = bytes(byte.value for byte in result.console)
        validate_serial("linux", serial.decode())
        assert result.console[serial.index(b"Linux version")].at < at.tick
        assert at.tick < result.console[serial.index(b"LINUX-SELFTEST: PASS")].at
        print(
            f"{args.linux_checkpoint} Linux shutdown matched at tick "
            f"{result.final_tick}, {result.stats.committed} commits"
        )
