import argparse
import shutil
import subprocess
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from pathlib import Path
from tempfile import TemporaryDirectory

from gem5rs import (
    ConfigurationError,
    LinuxPayload,
    P6Boot,
    P6FixedMemory,
    P6NativeMemory,
    Privilege,
    StopReason,
    SupervisorPayload,
    Tick,
    dma_registers,
)

from tools.dma_tree import DmaTree
from tools.linux import validate_serial


def check_dma(images: Path, work: Path, *, linux: bool) -> None:
    dtb = work / "dma.dtb"
    shutil.copyfile(images / "platform.dtb", dtb)
    elf = work / "dma.elf"
    registers = dma_registers()
    tree = DmaTree(dtb)
    tree.configure()
    pool, device = tree.pool, tree.device
    defines = {
        "SHARED": tree.cells(pool, "reg")[1],
        "MMIO": tree.cells(device, "reg")[1],
        "IRQ": tree.cells(device, "interrupts")[0],
        "PLIC": tree.cells(tree.plic, "reg")[1],
        "FINISHER": tree.cells("/soc/test@100000", "reg")[1],
        **{f"DMA_{name.upper()}": value for name, value in registers.items()},
    }
    subprocess.run(
        [
            "bash",
            "tools/build-supervisor.sh",
            images,
            elf,
            "workloads/linux/dma.S",
            *(f"-D{k}={v}" for k, v in defines.items()),
        ],
        check=True,
    )

    base = P6Boot(
        firmware=images / "fw_jump.bin",
        payload=SupervisorPayload(elf),
        dtb=dtb,
        events=2_000_000_000,
        ticks=Tick(P6Boot.ticks_per_second),
        instructions=200_000_000,
    )

    def rejected(error: str) -> None:
        try:
            with base.start():
                raise AssertionError(f"expected {error}")
        except ConfigurationError as exc:
            assert error in str(exc), exc

    for owner, status in (
        (pool, "reserved"),
        (pool, "fail"),
        (pool, "disabled"),
        ("/reserved-memory", "disabled"),
    ):
        tree.put_string(owner, "status", status)
        rejected("reserved memory-region")
        tree.put_string(owner, "status", "okay")
    for node, key, invalid, error in (
        (
            device,
            "interrupts",
            tree.cells("/soc/serial@10000000", "interrupts"),
            "dedicated PLIC",
        ),
        (device, "memory-region", [101], "reserved memory-region"),
        (pool, "reg", [*tree.cells(pool, "reg")[:-1], 4096], "exclusive no-map"),
        (device, "reg", [*tree.cells(device, "reg")[:-1], 8], "register range"),
    ):
        valid = tree.cells(node, key)
        tree.put(node, key, *invalid)
        rejected(error)
        tree.put(node, key, *valid)

    def run(memory: P6FixedMemory | P6NativeMemory) -> None:
        boot = replace(base, memory=memory)
        result = boot.run()
        assert result.stop_reason == StopReason.EXIT and result.exit_code == 0, (
            result.stop_reason,
            result.exit_code,
            result.boot.stopped_hart if result.boot else None,
        )
        assert result.drain_complete and result.outstanding == 0
        assert result.boot and result.boot.retired[Privilege.SUPERVISOR] > 0
        print(
            f"{type(memory).__name__} DMA passed at tick {result.final_tick}",
            flush=True,
        )

    with ThreadPoolExecutor(max_workers=2) as workers:
        list(workers.map(run, (P6FixedMemory(), P6NativeMemory())))

    if linux:
        check_linux(images, dtb, driver=False)


def check_linux(images: Path, dtb: Path, *, driver: bool) -> None:
    result = P6Boot(
        firmware=images / "fw_jump.bin",
        dtb=dtb,
        payload=LinuxPayload(images / "Image", images / "initramfs.cpio"),
        events=10**10,
        ticks=Tick(5 * P6Boot.ticks_per_second),
        instructions=10**9,
    ).run()
    assert result.stop_reason == StopReason.EXIT and result.exit_code == 0
    assert result.drain_complete and result.outstanding == 0
    serial = bytes(byte.value for byte in result.console).decode()
    validate_serial("linux", serial)
    if driver:
        assert serial.splitlines().count("P6-DMA: PASS") == 1, serial
        assert serial.index("P6-DMA: PASS") < serial.index("Run /sbin/init")

    case = "driver" if driver else "reservation"
    print(f"Linux DMA {case} passed at tick {result.final_tick}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("images", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--linux", action="store_true")
    mode.add_argument("--driver", action="store_true")
    args = parser.parse_args()
    if args.driver:
        check_linux(args.images, args.images / "platform.dtb", driver=True)
    else:
        with TemporaryDirectory() as directory:
            check_dma(args.images, Path(directory), linux=args.linux)
