from tools.p6_system import validate, validate_serial


def test_serial_shutdown_messages() -> None:
    prefix = (
        "OpenSBI v1.6\nLinux version 6.12.1 test\nRun /init as init process\n"
        "P6-INIT: START\nP6-INIT: BUSYBOX\n"
    )
    for separator in ("\r\n", ""):
        validate_serial(
            "linux", prefix + f"P6-INIT: PASS{separator}reboot: Power down\r\n"
        )
    for suffix in (
        "P6-INIT: PASreboot: Power down",
        "P6-INIT: PASSreboot: Power",
        "reboot: Power downP6-INIT: PASS",
        "echo P6-INIT: PASSreboot: Power down",
        "P6-INIT: PASSreboot: Power down\nP6-INIT: FAIL",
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
    }
    for reason, serial in [
        ("instruction_limit", "P6-INIT: PASS"),
        ("exit", "P6-INIT: PASS\nKernel panic"),
        ("exit", "P6-INIT: PASS\n"),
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
