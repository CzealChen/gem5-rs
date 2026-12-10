import asyncio
from io import BytesIO

from tools.linux import read_prompt, validate, validate_serial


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
    ram = {"kind": "ramulator", "preset": preset}
    firmware_layers = {"dram/ram.input": {"cycles": 1, "read_bursts": 1}}
    boundaries = {
        name: {"tick": index, "retired": index, "layers": firmware_layers}
        for index, name in enumerate(
            ("firmware", "payload", "user", "poweroff_request", "stop"), 1
        )
    }
    report: dict[str, object] = {
        "stop_reason": "exit",
        "exit_code": 0,
        "failure": None,
        "fault": None,
        "drain_complete": True,
        "outstanding": 0,
        "configuration": {"instances": {"ram": ram}},
        "boot": {
            "retired": {"machine": 1, "supervisor": 1, "user": 1},
            "milestones": boundaries,
            "traps": {
                "user": {"8": 1, str((1 << 63) | 5): 1, "12": 1, "13": 1, "15": 1}
            },
        },
        "stats": {"timer_interrupts": 1},
    }
    validate("linux", report, LINUX_SERIAL, preset)
    for key, value in (("drain_complete", False), ("outstanding", 1), ("exit_code", 1)):
        reject_boot(report | {key: value}, preset)
    reject_boot(
        report | {"configuration": {"instances": {"ram": {"kind": "fixed_ram"}}}},
        preset,
    )
    firmware_layers["dram/ram.input"]["read_bursts"] = 0
    reject_boot(report, preset)


def reject_boot(report: dict[str, object], preset: str) -> None:
    try:
        validate("linux", report, LINUX_SERIAL, preset)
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


if __name__ == "__main__":
    test_serial_shutdown_messages()
    test_budget_and_false_serial_success_are_rejected()
    test_cold_boot_backend_gate()
    asyncio.run(test_serial_timeout_keeps_output())
