import argparse
from hashlib import sha256
from pathlib import Path

from gem5rs import LinuxPayload, P6Boot, StopReason, Tick

from tests.e2e.linux_loader import check_checkpoint
from tools.linux import validate_serial


def check_block(images: Path, *, checkpoint: bool) -> None:
    disk = images / "root.ext4"
    before = sha256(disk.read_bytes()).digest()
    boot = P6Boot(
        firmware=images / "fw_jump.bin",
        dtb=images / "platform.dtb",
        payload=LinuxPayload(images / "Image"),
        disk=disk,
        events=10**10,
        ticks=Tick(10 * P6Boot.ticks_per_second),
        instructions=10**9,
    )
    if checkpoint:
        at, result = check_checkpoint(
            boot, boot.events, trace=False, until=Tick(3 * boot.ticks_per_second // 4)
        )
        output = bytes(byte.value for byte in result.console)
        assert result.console[output.index(b"VIRTIO-BLK: ROOT SYNCED")].at < at.tick
        assert at.tick < result.console[output.index(b"VIRTIO-BLK: ROOT WRITE PASS")].at
    else:
        result = boot.run()
    serial = bytes(byte.value for byte in result.console).decode()
    assert result.stop_reason == StopReason.EXIT and result.exit_code == 0, serial
    assert result.drain_complete and result.outstanding == 0
    validate_serial("linux", serial)
    assert "virtio_blk" in serial and "[vda]" in serial, serial
    assert "Mounted root (ext4 filesystem)" in serial, serial
    assert serial.splitlines().count("VIRTIO-BLK: ROOT WRITE PASS") == 1, serial
    assert sha256(disk.read_bytes()).digest() == before
    print(f"VirtIO ext4 boot passed at tick {result.final_tick}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("images", type=Path)
    parser.add_argument("--checkpoint", action="store_true")
    args = parser.parse_args()
    check_block(args.images, checkpoint=args.checkpoint)
