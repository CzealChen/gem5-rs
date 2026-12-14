import argparse
import asyncio
import json
import subprocess
import sys
import tempfile
from io import BytesIO
from pathlib import Path

from tools.linux import (
    MemoryBackend,
    configuration,
    memory_backend,
    read_prompt,
    record,
    validate,
    validate_memory,
    validate_serial,
)

ROOT = Path(__file__).resolve().parents[2]
BINARY = ROOT / "target/release/linux-boot"
IMAGES = ROOT / "target/linux/reference"


def run_cli(arguments: list[str], cwd: Path) -> None:
    result = subprocess.run(
        [sys.executable, str(ROOT / "tools/linux.py"), *arguments],
        cwd=cwd,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode:
        raise AssertionError(result.stdout + result.stderr)


def test_cli_memory_selection_and_default_outputs() -> None:
    with tempfile.TemporaryDirectory(prefix="gem5rs-p6-cli-") as directory:
        cwd = Path(directory)
        common = ["supervisor", "--binary", str(BINARY), "--images", str(IMAGES)]
        run_cli(common, cwd)
        fixed = cwd / "target/linux/system"
        validate_memory(
            "fixed", record(json.loads((fixed / "supervisor.json").read_text()))
        )
        assert record(json.loads((fixed / "supervisor.config.json").read_text()))[
            "memory"
        ] == {"kind": "fixed"}
        run_cli([*common, "--memory", "native_dram"], cwd)
        native = cwd / "target/linux/native-dram"
        validate_memory(
            "native_dram", record(json.loads((native / "supervisor.json").read_text()))
        )
        assert record(json.loads((native / "supervisor.config.json").read_text()))[
            "memory"
        ] == {"kind": "native_dram"}
        explicit = cwd / "explicit"
        run_cli([*common, "--memory", "native_dram", "--out", str(explicit)], cwd)
        validate_memory(
            "native_dram",
            record(json.loads((explicit / "supervisor.json").read_text())),
        )
        assert (explicit / "supervisor.elf").is_file()


def test_memory_selection_mismatch_is_rejected() -> None:
    report: dict[str, object] = {
        "configuration": {"instances": {"ram": {"kind": "fixed_ram"}}}
    }
    try:
        validate_memory("native_dram", report)
    except ValueError:
        return
    raise AssertionError("accepted a report from a different memory backend")


def test_memory_choice_is_narrowed() -> None:
    assert memory_backend("fixed") == "fixed"
    assert memory_backend("native_dram") == "native_dram"
    for value in ("native", None, 1):
        try:
            memory_backend(value)
        except ValueError:
            continue
        raise AssertionError(f"accepted unknown memory backend {value!r}")


def test_serial_shutdown_messages() -> None:
    prefix = (
        "OpenSBI v1.6\nLinux version 6.12.1 test\nRun /sbin/init as init process\n"
        "LINUX-SELFTEST: START\nLINUX-SELFTEST: INIT BUSYBOX\nLINUX-SELFTEST: BUSYBOX\n"
    )
    for separator in ("\r\n", ""):
        validate_serial(
            "linux", prefix + f"LINUX-SELFTEST: PASS{separator}reboot: Power down\r\n"
        )
    for incomplete in (
        prefix.replace("Run /sbin/init as init process\n", ""),
        prefix.replace("LINUX-SELFTEST: INIT BUSYBOX\n", ""),
    ):
        try:
            validate_serial(
                "linux", incomplete + "LINUX-SELFTEST: PASS\nreboot: Power down\n"
            )
        except ValueError:
            continue
        raise AssertionError("accepted a boot without BusyBox PID 1 evidence")
    for suffix in (
        "LINUX-SELFTEST: PASreboot: Power down",
        "LINUX-SELFTEST: PASSreboot: Power",
        "reboot: Power downLINUX-SELFTEST: PASS",
        "echo LINUX-SELFTEST: PASSreboot: Power down",
        "LINUX-SELFTEST: PASSreboot: Power down\nLINUX-SELFTEST: FAIL",
    ):
        try:
            validate_serial("linux", prefix + suffix)
        except ValueError:
            continue
        raise AssertionError(f"accepted invalid shutdown messages {suffix!r}")


def test_budget_and_false_serial_success_are_rejected() -> None:
    report: dict[str, object] = {
        "stop_reason": "instruction_limit",
        "exit_code": 0,
        "failure": None,
        "fault": None,
        "drain_complete": True,
        "outstanding": 0,
    }
    for reason, serial in [
        ("instruction_limit", "LINUX-SELFTEST: PASS"),
        ("exit", "LINUX-SELFTEST: PASS\nKernel panic"),
        ("exit", "LINUX-SELFTEST: PASS\n"),
    ]:
        report["stop_reason"] = reason
        try:
            validate("linux", report, serial)
        except ValueError:
            continue
        raise AssertionError("accepted an incomplete or failed boot")


LINUX_SERIAL = (
    "OpenSBI v1.6\nLinux version 6.12.1 test\nRun /sbin/init as init process\n"
    "LINUX-SELFTEST: START\nLINUX-SELFTEST: INIT BUSYBOX\nLINUX-SELFTEST: BUSYBOX\n"
    "LINUX-SELFTEST: PASS\nreboot: Power down\n"
)


def test_cold_boot_backend_gate() -> None:
    preset = "ddr4_2400r_1ch"
    identity = configuration("ramulator/identity")
    ram = {
        "kind": "ramulator",
        "preset": preset,
        "ticks_per_second": 10**12,
        "source_commit": identity["commit"],
        "backend_config": configuration(f"ramulator/{preset}"),
    }
    cpu = {"kind": "core", "five_stage": True}
    stages = ("firmware", "payload", "user", "poweroff_request", "stop")
    dram = {
        name: {
            "cycles": index * 10000 // 833,
            "read_bursts": index,
            "write_bursts": index - 1,
            "completed_bursts": index,
        }
        for index, name in enumerate(stages, 1)
    }
    boundaries = {
        name: {
            "tick": index * 10000,
            "retired": index,
            "layers": {"dram/ram.input": dram[name]},
        }
        for index, name in enumerate(stages, 1)
    }
    report: dict[str, object] = {
        "stop_reason": "exit",
        "exit_code": 0,
        "failure": None,
        "fault": None,
        "drain_complete": True,
        "outstanding": 0,
        "ticks_per_second": 10**12,
        "measurement_end": 50000,
        "final_tick": 51000,
        "configuration": {"instances": {"cpu": cpu, "ram": ram}},
        "layers": boundaries["stop"]["layers"],
        "boot": {
            "retired": {"machine": 1, "supervisor": 1, "user": 1},
            "milestones": boundaries,
            "traps": {
                "user": {"8": 1, str((1 << 63) | 5): 1, "12": 1, "13": 1, "15": 1}
            },
        },
        "stats": {"timer_interrupts": 1, "committed": 5},
    }
    validate("linux", report, LINUX_SERIAL, preset)
    fixed = {"instances": {"cpu": cpu, "ram": {"kind": "fixed_ram"}}}
    fixed_report = report | {"configuration": fixed}
    reject_boot(fixed_report, preset)
    reject_boot(fixed_report, None)
    for key, value in (
        ("drain_complete", False),
        ("drain_complete", 1),
        ("outstanding", 1),
        ("exit_code", 1),
        ("exit_code", False),
        ("measurement_end", 40000),
        ("final_tick", 49000),
        ("ticks_per_second", 0),
        ("layers", {}),
        ("stats", {"timer_interrupts": 1, "committed": 4}),
    ):
        reject_boot(report | {key: value}, preset)
    for instances in (
        {"cpu": cpu | {"five_stage": False}, "ram": ram},
        {"cpu": cpu, "ram": ram | {"source_commit": "0" * 40}},
        {"cpu": cpu, "ram": ram | {"ticks_per_second": 1}},
        {"cpu": cpu, "ram": ram | {"backend_config": {}}},
    ):
        reject_boot(report | {"configuration": {"instances": instances}}, preset)
    ram["ticks_per_second"] = 10
    reject_boot(report | {"ticks_per_second": 10}, preset)
    ram["ticks_per_second"] = 10**12
    for counter, invalid in (
        ("cycles", dram["payload"]["cycles"]),
        ("cycles", dram["user"]["cycles"] - 1),
        ("read_bursts", 1),
        ("write_bursts", 0),
        ("completed_bursts", 6),
        ("completed_bursts", 1),
    ):
        previous = dram["user"][counter]
        dram["user"][counter] = invalid
        reject_boot(report, preset)
        dram["user"][counter] = previous
    dram["firmware"]["read_bursts"] = 0
    reject_boot(report, preset)
    dram["firmware"]["read_bursts"] = 1
    dram["firmware"]["completed_bursts"] = 0
    reject_boot(report, preset)
    dram["firmware"]["completed_bursts"] = 1

    def with_layers(
        base: dict[str, object], activity: dict[str, dict[str, object]]
    ) -> dict[str, object]:
        snapshots = {
            name: boundary | {"layers": activity[name]}
            for name, boundary in boundaries.items()
        }
        return base | {
            "boot": record(base["boot"]) | {"milestones": snapshots},
            "layers": activity["stop"],
        }

    fixed_report = with_layers(
        fixed_report, {name: {"memory": {"reads": 1}} for name in stages}
    )
    validate("linux", fixed_report, LINUX_SERIAL)
    native = {"instances": {"cpu": cpu, "ram": {"kind": "native_dram"}}}
    native_report = fixed_report | {"configuration": native}
    reject_boot(native_report, None, memory="native_dram")
    activity: dict[str, dict[str, object]] = {
        name: {
            "native_dram/ram.input": {
                "reads": index,
                "writes": 1,
                "completed": index,
                "read_rejections": 1,
                "write_rejections": 0,
                "read_bursts": index,
                "write_bursts": 1,
                "row_hits": index,
                "row_misses": 1,
                "row_conflicts": 0,
            },
            "target/ram.input": {
                "accepted": index + 1,
                "completed": index,
                "rejected": 1,
            },
        }
        for index, name in enumerate(stages, 1)
    }
    native_report = with_layers(native_report, activity)
    validate("linux", native_report, LINUX_SERIAL, memory="native_dram")
    reject_boot(native_report | {"configuration": fixed}, None)
    layers = activity["user"]
    counters = record(layers["native_dram/ram.input"])
    target = record(layers["target/ram.input"])
    mismatched = layers | {"target/ram.input": target | {"rejected": 2}}
    reject_boot(
        with_layers(native_report, activity | {"user": mismatched}),
        None,
        memory="native_dram",
    )
    mixed = layers | {"dram/ram.input": dram["user"]}
    reject_boot(
        with_layers(native_report, activity | {"user": mixed}),
        None,
        memory="native_dram",
    )
    for changes in (
        {"reads": 4},
        {"completed": 4},
        {"read_rejections": 0},
        {"row_hits": 4},
        {"read_bursts": 1, "row_hits": 1},
    ):
        altered = layers | {"native_dram/ram.input": counters | changes}
        reject_boot(
            with_layers(native_report, activity | {"user": altered}),
            None,
            memory="native_dram",
        )


def reject_boot(
    report: dict[str, object], preset: str | None, *, memory: MemoryBackend = "fixed"
) -> None:
    try:
        validate("linux", report, LINUX_SERIAL, preset, memory=memory)
    except ValueError:
        return
    raise AssertionError("accepted an invalid cold boot report")


async def test_serial_timeout_keeps_output() -> None:
    reader = asyncio.StreamReader()
    serial = BytesIO()
    reader.feed_data(b"OpenSBI v1.6\n")
    try:
        async with asyncio.timeout(0):
            await read_prompt(reader, serial)
    except TimeoutError:
        assert serial.getvalue() == b"OpenSBI v1.6\n"
    else:
        raise AssertionError("accepted a serial stream without a prompt")


def main() -> None:
    parser = argparse.ArgumentParser(description="Run Linux acceptance checks.")
    parser.add_argument(
        "--cli",
        action="store_true",
        help="also boot the real supervisor CLI on fixed and native DRAM",
    )
    args = parser.parse_args()
    test_serial_shutdown_messages()
    test_budget_and_false_serial_success_are_rejected()
    test_memory_selection_mismatch_is_rejected()
    test_memory_choice_is_narrowed()
    test_cold_boot_backend_gate()
    asyncio.run(test_serial_timeout_keeps_output())
    if args.cli:
        test_cli_memory_selection_and_default_outputs()


if __name__ == "__main__":
    main()
