from tools.linux import validate, validate_serial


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


if __name__ == "__main__":
    test_serial_shutdown_messages()
    test_budget_and_false_serial_success_are_rejected()
