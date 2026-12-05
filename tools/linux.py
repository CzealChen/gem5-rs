"""Run and verify the frozen firmware and kernel on the five-stage board."""

import argparse
import hashlib
import json
import os
import subprocess
from pathlib import Path
from time import perf_counter


def record(value: object) -> dict[str, object]:
    if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
        raise ValueError("expected a named report record")
    return dict(value)


def count(value: object) -> int:
    if type(value) is not int:
        raise ValueError(f"expected a counter, got {value!r}")
    return value


def validate_serial(case: str, serial: str) -> None:
    markers = ["OpenSBI v1.6"]
    shutdown = ["LINUX-SELFTEST: PASS", "reboot: Power down"]
    if case == "supervisor":
        markers += ["P6-SBI: BASE OK", "P6-SBI: TIMER RETURN PASS"]
    else:
        markers += ["Linux version 6.12.1 "]
        markers += ["Run /sbin/init as init process"]
        if case == "shell":
            markers += ["P6-UART-ACK"]
        markers += [
            "LINUX-SELFTEST: START",
            "LINUX-SELFTEST: INIT BUSYBOX",
            "LINUX-SELFTEST: BUSYBOX",
            *shutdown,
        ]
    for line in serial.splitlines():
        if any(
            s in line for s in ("Kernel panic", "LINUX-SELFTEST: FAIL", "P6-SBI: FAIL")
        ):
            raise ValueError(line)
        if markers == shutdown and line == "".join(shutdown):
            markers.clear()
            continue
        if markers and (
            line == markers[0]
            or markers[0].endswith(" ")
            and line.startswith(markers[0])
        ):
            markers.pop(0)
    if markers:
        raise ValueError(f"{case} missing serial marker {markers[0]!r}")


def validate(case: str, report: dict[str, object], serial: str) -> None:
    if (
        report["stop_reason"],
        report["exit_code"],
        report["failure"],
        report["fault"],
        report["drain_complete"],
    ) != ("exit", 0, None, None, True):
        raise ValueError(
            f"{case} stopped at {report['stop_reason']} with code {report['exit_code']}, fault={report['fault']}, failure={report['failure']}"
        )
    if count(report["outstanding"]) != 0:
        raise ValueError("outstanding transactions after shutdown")
    validate_serial(case, serial)
    boot = record(report["boot"])
    retired = record(boot["retired"])
    milestones = record(boot["milestones"])
    required = ["firmware", "payload"]
    if count(retired["machine"]) == 0 or count(retired["supervisor"]) == 0:
        raise ValueError("missing firmware or supervisor retirement")
    if case != "supervisor":
        required += ["user", "poweroff_request"]
        traps = record(boot["traps"])
        user = record(traps["user"])
        if count(retired["user"]) == 0 or count(user.get("8", 0)) == 0:
            raise ValueError("user instructions and system calls required")
        if count(user.get(str((1 << 63) | 5), 0)) == 0:
            raise ValueError(
                "Linux did not take a supervisor timer interrupt from user mode"
            )
        if case == "shell" and not any(
            count(record(values).get(str((1 << 63) | 9), 0))
            for values in traps.values()
        ):
            raise ValueError(
                "interactive Linux did not take a supervisor external interrupt"
            )
        for cause in ["12", "13", "15"]:
            if (
                sum(count(record(values).get(cause, 0)) for values in traps.values())
                == 0
            ):
                raise ValueError(f"missing page fault cause {cause}")
    required.append("stop")
    prior = (-1, -1)
    for stage in required:
        data = record(milestones[stage])
        here = (count(data["tick"]), count(data["retired"]))
        if here[0] <= prior[0] or here[1] <= prior[1] or not record(data["layers"]):
            raise ValueError(f"invalid boundary {stage} at {here}")
        prior = here
    if count(record(report["stats"])["timer_interrupts"]) == 0:
        raise ValueError("guest did not take a machine timer interrupt")


def run(
    binary: Path, images: Path, out: Path, case: str
) -> tuple[dict[str, object], float]:
    root = Path(
        os.environ.get("GEM5RS_REPO_ROOT", Path(__file__).resolve().parent.parent)
    )
    profile = record(json.loads((root / "configs/performance.json").read_text()))
    dtb = images / "platform.dtb"
    config: dict[str, object] = {
        "firmware": str(images / "fw_jump.bin"),
        "dtb": str(dtb),
        "events": 10_000_000_000,
        "ticks": 5 * count(profile["ticks_per_second"]),
        "instructions": 1_000_000_000,
        "pipeline": record(profile["pipeline"]),
    }
    if case == "supervisor":
        config["payload"] = {"supervisor_elf": str(out / "supervisor.elf")}
    else:
        config["payload"] = {
            "linux": {
                "image": str(images / "Image"),
                "initramfs": str(images / "initramfs.cpio"),
            }
        }
        if case == "shell":
            args = subprocess.check_output(
                ["fdtget", dtb, "/chosen", "bootargs"], text=True
            ).split()
            args.append("linux.mode=shell")
            shell = out / "shell.dtb"
            shell.write_bytes(dtb.read_bytes())
            subprocess.run(
                ["fdtput", "-t", "s", shell, "/chosen", "bootargs", " ".join(args)],
                check=True,
            )
            config.update(
                dtb=str(shell),
                rx_after_tx=list(b"\n# "),
                rx=list(b'p=P6-UART; echo "$p-ACK"; exec /sbin/check-linux\n'),
            )
    path = out / f"{case}.config.json"
    path.write_text(json.dumps(config, indent=2) + "\n")
    started = perf_counter()
    result = out / f"{case}.json"
    result.unlink(missing_ok=True)
    serial_path = out / f"{case}.serial.log"
    print(f"Serial: {serial_path}; report: {result}", flush=True)
    if case == "shell":
        with result.open("w") as stream:
            subprocess.run([binary, path], stdout=stream, check=True)
    else:
        with serial_path.open("wb") as serial:
            subprocess.run(
                [binary, "--stdio", path, result],
                stdin=subprocess.DEVNULL,
                stdout=serial,
                check=True,
            )
    elapsed = perf_counter() - started
    report = record(json.loads(result.read_bytes()))
    console = report["console"]
    if not isinstance(console, list):
        raise TypeError("missing serial stream")
    raw = bytes(count(record(event)["value"]) for event in console)
    if case == "shell":
        serial_path.write_bytes(raw)
    elif serial_path.read_bytes() != raw:
        raise ValueError("live serial differs from the report")
    validate(case, report, raw.decode(errors="replace"))
    print(
        f"{case} passed in {elapsed:.2f} host s, {report['measurement_end']} ticks, {record(report['stats'])['committed']} retired",
        flush=True,
    )
    return report, elapsed


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "case", nargs="?", choices=("linux", "shell", "supervisor"), default="linux"
    )
    parser.add_argument(
        "--binary", type=Path, default=Path("target/release/linux-boot")
    )
    parser.add_argument("--images", type=Path, default=Path("target/linux/reference"))
    parser.add_argument("--out", type=Path, default=Path("target/linux/system"))
    args = parser.parse_args()
    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    summary = out / "summary.json"
    summary.unlink(missing_ok=True)
    report, seconds = run(args.binary, args.images, out, args.case)
    summary.write_text(
        json.dumps(
            {
                "case": args.case,
                "host_seconds": seconds,
                "host_scope": "process startup, image loading, simulation, serial and report output",
                "measurement_end": report["measurement_end"],
                "ticks_per_second": report["ticks_per_second"],
                "report": f"{args.case}.json",
                "serial": f"{args.case}.serial.log",
                "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
            },
            indent=2,
        )
        + "\n"
    )
    print(f"Summary: {summary}", flush=True)


if __name__ == "__main__":
    main()
