import argparse
from pathlib import Path

from gem5rs import LinuxPayload, P6Boot, RamulatorPreset, StopReason, Tick


def check_firmware_reset(
    reference: Path, ramulator: RamulatorPreset | None = None
) -> None:
    result = P6Boot(
        firmware=reference / "fw_jump.bin",
        payload=LinuxPayload(reference / "Image", reference / "initramfs.cpio"),
        dtb=reference / "platform.dtb",
        events=2,
        ticks=Tick(16),
        instructions=8,
        ramulator=ramulator,
    ).run()
    assert result.stop_reason == StopReason.EVENT_LIMIT
    assert bool(result.layers.drams) == (ramulator is not None)
    assert result.stats.events == 2 and result.stats.committed == 0
    assert result.boot is not None and result.boot.stopped_hart is not None
    hart = result.boot.stopped_hart
    assert hart.csrs.satp == 0 and hart.csrs.privilege == 3
    assert len(hart.registers) == 32 and not any(hart.registers[:11])
    assert hart.registers[11] > hart.pc
    assert result.initramfs is not None and result.initramfs.start > hart.pc
    assert result.boot.in_flight and result.boot.in_flight[0].address == hart.pc


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("reference", type=Path)
    reference = parser.parse_args().reference
    check_firmware_reset(reference)
    check_firmware_reset(reference, RamulatorPreset.DDR4_2400R_1CH)
