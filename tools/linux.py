"""Run and verify the frozen firmware and kernel on the five-stage board."""

import argparse
import asyncio
import hashlib
import json
import os
import subprocess
from pathlib import Path
from time import perf_counter
from typing import BinaryIO

ROOT = Path(os.environ.get("GEM5RS_REPO_ROOT", Path(__file__).resolve().parent.parent))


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


def validate(
    case: str, report: dict[str, object], serial: str, ramulator: str | None = None
) -> None:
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
    ram = record(record(record(report["configuration"])["instances"])["ram"])
    if ramulator is None:
        if ram["kind"] != "fixed_ram":
            raise ValueError("expected the fixed RAM backend")
    elif ram["kind"] != "ramulator" or ram["preset"] != ramulator:
        raise ValueError("expected the selected Ramulator backend")
    retired = record(boot["retired"])
    milestones = record(boot["milestones"])
    if ramulator is not None:
        firmware = record(milestones["firmware"])
        first_dram = record(record(firmware["layers"])["dram/ram.input"])
        if count(first_dram["cycles"]) <= 0 or count(first_dram["read_bursts"]) <= 0:
            raise ValueError("Ramulator did not service the firmware from reset")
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


async def read_prompt(reader: asyncio.StreamReader, serial: BinaryIO) -> bytes:
    response = bytearray()
    prompt = b"\n# "
    while data := await reader.read(4096):
        serial.write(data)
        serial.flush()
        start = max(0, len(response) - len(prompt) + 1)
        response.extend(data)
        if response.find(prompt, start) != -1:
            return bytes(response)
    raise EOFError("guest stopped before the serial prompt")


async def run_terminal(
    binary: Path, config: Path, report: Path, serial: BinaryIO, timeout: float
) -> None:
    proc = await asyncio.create_subprocess_exec(
        binary,
        "--stdio",
        config,
        report,
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
    )
    assert proc.stdout is not None and proc.stdin is not None
    try:
        async with asyncio.timeout(timeout):
            await read_prompt(proc.stdout, serial)
            for command, expected in (
                (b'tag=P6-UART; echo "$tag-ACK"\n', b"\nP6-UART-ACK\r\n"),
                (
                    b'case "$tag" in P6-UART) echo "$tag-TWO";; esac\n',
                    b"\nP6-UART-TWO\r\n",
                ),
            ):
                proc.stdin.write(command)
                await proc.stdin.drain()
                response = await read_prompt(proc.stdout, serial)
                if expected not in response:
                    raise ValueError(
                        f"missing serial response {expected!r}: {response!r}"
                    )
            proc.stdin.write(b"exec /sbin/check-linux\n")
            await proc.stdin.drain()
            proc.stdin.close()
            while data := await proc.stdout.read(4096):
                serial.write(data)
                serial.flush()
            status = await proc.wait()
            if status != 0:
                raise subprocess.CalledProcessError(status, [binary, config])
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()


def run(
    binary: Path,
    images: Path,
    out: Path,
    case: str,
    ramulator: str | None = None,
    *,
    live: bool = False,
    timeout: float = 1800,
) -> tuple[dict[str, object], float, dict[str, object]]:
    profile = record(json.loads((ROOT / "configs/performance.json").read_text()))
    dtb = images / "platform.dtb"
    config: dict[str, object] = {
        "firmware": str(images / "fw_jump.bin"),
        "dtb": str(dtb),
        "events": 10_000_000_000,
        "ticks": 5 * count(profile["ticks_per_second"]),
        "instructions": 1_000_000_000,
        "pipeline": record(profile["pipeline"]),
    }
    if ramulator is not None:
        config["ramulator"] = ramulator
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
            config["dtb"] = str(shell)
            if not live:
                config.update(
                    rx_after_tx=list(b"\n# "),
                    rx=list(b'p=P6-UART; echo "$p-ACK"; exec /sbin/check-linux\n'),
                )
    path = out / f"{case}.config.json"
    path.write_text(json.dumps(config, indent=2) + "\n")
    files = [
        images / "fw_jump.bin",
        out / "shell.dtb" if case == "shell" else images / "platform.dtb",
    ]
    files.extend(
        [out / "supervisor.elf"]
        if case == "supervisor"
        else [images / "Image", images / "initramfs.cpio"]
    )
    revision = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True
    ).strip()
    dirty = bool(
        subprocess.check_output(
            ["git", "status", "--porcelain"], cwd=ROOT, text=True
        ).strip()
    )
    identity: dict[str, object] = {
        "source_commit": revision,
        "working_tree_dirty": dirty,
        "images_sha256": {
            path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in files
        },
        "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
    }
    (out / f"{case}.inputs.json").write_text(json.dumps(identity, indent=2) + "\n")
    started = perf_counter()
    result = out / f"{case}.json"
    result.unlink(missing_ok=True)
    serial_path = out / f"{case}.serial.log"
    print(f"Serial: {serial_path}; report: {result}", flush=True)
    if live:
        with serial_path.open("wb") as serial:
            asyncio.run(run_terminal(binary, path, result, serial, timeout))
    elif case == "shell":
        with result.open("w") as stream:
            subprocess.run([binary, path], stdout=stream, check=True, timeout=timeout)
    else:
        with serial_path.open("wb") as serial:
            subprocess.run(
                [binary, "--stdio", path, result],
                stdin=subprocess.DEVNULL,
                stdout=serial,
                check=True,
                timeout=timeout,
            )
    elapsed = perf_counter() - started
    report = record(json.loads(result.read_bytes()))
    console = report["console"]
    if not isinstance(console, list):
        raise TypeError("missing serial stream")
    raw = bytes(count(record(event)["value"]) for event in console)
    if case == "shell" and not live:
        serial_path.write_bytes(raw)
    elif serial_path.read_bytes() != raw:
        raise ValueError("live serial differs from the report")
    validate(case, report, raw.decode(errors="replace"), ramulator)
    print(
        f"{case} passed in {elapsed:.2f} host s, {report['measurement_end']} ticks, {record(report['stats'])['committed']} retired",
        flush=True,
    )
    return report, elapsed, identity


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
    parser.add_argument("--ramulator", metavar="PRESET")
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--timeout", type=float, default=1800)
    args = parser.parse_args()
    if args.live and args.case != "shell":
        parser.error("--live requires the shell case")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    summary = out / "summary.json"
    summary.unlink(missing_ok=True)
    report, seconds, identity = run(
        args.binary,
        args.images,
        out,
        args.case,
        args.ramulator,
        live=args.live,
        timeout=args.timeout,
    )
    summary.write_text(
        json.dumps(
            {
                "case": args.case,
                **identity,
                "memory_backend": record(
                    record(record(report["configuration"])["instances"])["ram"]
                ),
                "stop_reason": report["stop_reason"],
                "exit_code": report["exit_code"],
                "drain_complete": report["drain_complete"],
                "outstanding": report["outstanding"],
                "final_tick": report["final_tick"],
                "host_seconds": seconds,
                "host_scope": "process startup, image loading, simulation, serial and report output",
                "measurement_end": report["measurement_end"],
                "ticks_per_second": report["ticks_per_second"],
                "report": f"{args.case}.json",
                "serial": f"{args.case}.serial.log",
            },
            indent=2,
        )
        + "\n"
    )
    print(f"Summary: {summary}", flush=True)


if __name__ == "__main__":
    main()
