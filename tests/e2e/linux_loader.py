import argparse
import json
from dataclasses import replace
from pathlib import Path

from gem5rs import (
    LinuxPayload,
    P6Boot,
    P6FixedMemory,
    P6NativeMemory,
    Privilege,
    RamulatorPreset,
    StopReason,
    Tick,
    _native,
)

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


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("reference", type=Path)
    reference = parser.parse_args().reference
    check_firmware_reset(reference)
    check_native_short_run(reference)
