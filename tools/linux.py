"""Run and verify the frozen firmware and kernel on the five-stage board."""

import argparse
import asyncio
import hashlib
import json
import os
import subprocess
from pathlib import Path
from time import perf_counter
from typing import BinaryIO, Literal

ROOT = Path(os.environ.get("GEM5RS_REPO_ROOT", Path(__file__).resolve().parent.parent))

MemoryBackend = Literal["fixed", "native_dram", "ramulator"]
DEFAULT_OUT: dict[MemoryBackend, Path] = {
    "ramulator": Path("target/linux/ramulator"),
    "fixed": Path("target/linux/system"),
    "native_dram": Path("target/linux/native-dram"),
}


def record(value: object) -> dict[str, object]:
    if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
        raise ValueError("expected a named report record")
    return dict(value)


def memory_backend(value: object) -> MemoryBackend:
    if value == "ramulator":
        return "ramulator"
    if value == "fixed":
        return "fixed"
    if value == "native_dram":
        return "native_dram"
    raise ValueError(f"unknown memory backend {value!r}")


def validate_memory(memory: MemoryBackend, report: dict[str, object]) -> None:
    expected = "fixed_ram" if memory == "fixed" else memory
    instances = record(record(report["configuration"])["instances"])
    actual = record(instances["ram"])["kind"]
    if actual != expected:
        raise ValueError(
            f"requested {memory} memory but report configuration selected {actual!r}"
        )


def count(value: object) -> int:
    if type(value) is not int or value < 0:
        raise ValueError(f"expected a counter, got {value!r}")
    return value


def configuration(name: str) -> dict[str, object]:
    return record(json.loads((ROOT / "configs" / f"{name}.json").read_bytes()))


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


def validate_platform(
    report: dict[str, object], memory: MemoryBackend, ramulator: str | None
) -> int | None:
    validate_memory(memory, report)
    instances = record(record(report["configuration"])["instances"])
    cpu = record(instances["cpu"])
    if cpu["kind"] != "core" or cpu["five_stage"] is not True:
        raise ValueError("expected a five-stage boot CPU")
    ticks_per_second = count(report["ticks_per_second"])
    if ticks_per_second != count(configuration("performance")["ticks_per_second"]):
        raise ValueError("invalid simulation timebase")
    ram = record(instances["ram"])
    if memory != "ramulator":
        return None
    if ramulator is None or not ramulator.isidentifier():
        raise ValueError("invalid Ramulator preset")
    identity = configuration("ramulator/identity")
    preset = configuration(f"ramulator/{ramulator}")
    if (
        ram["kind"] != "ramulator"
        or ram.get("preset") != ramulator
        or ram.get("source_commit") != identity["commit"]
        or ram.get("backend_config") != preset
        or count(ram.get("ticks_per_second")) != ticks_per_second
    ):
        raise ValueError("Ramulator identity, preset or timebase mismatch")
    controllers = record(preset["memory_system"])["controllers"]
    if not isinstance(controllers, list) or len(controllers) != 1:
        raise ValueError("expected a single DDR4 controller")
    timing = record(record(controllers[0])["dram"])["timing"]
    if not isinstance(timing, list) or not timing:
        raise ValueError("missing DDR4 timing")
    tck_ps = count(timing[-1])
    cycle_ticks, remainder = divmod(tck_ps * ticks_per_second, 10**12)
    if not cycle_ticks or remainder:
        raise ValueError("invalid DRAM clock period")
    return cycle_ticks


def validate_native_activity(
    stage: str, layers: dict[str, object], prior: dict[str, int]
) -> dict[str, int]:
    native = record(layers.get("native_dram/ram.input"))
    target = record(layers.get("target/ram.input"))
    current = {
        key: count(native.get(key))
        for key in (
            "reads",
            "writes",
            "completed",
            "read_rejections",
            "write_rejections",
            "read_bursts",
            "write_bursts",
            "row_hits",
            "row_misses",
            "row_conflicts",
        )
    }
    accepted = current["reads"] + current["writes"]
    rejected = current["read_rejections"] + current["write_rejections"]
    bursts = current["read_bursts"] + current["write_bursts"]
    rows = current["row_hits"] + current["row_misses"] + current["row_conflicts"]
    if (
        not current["reads"]
        or not current["read_bursts"]
        or not 0 < current["completed"] <= accepted
        or accepted != count(target.get("accepted"))
        or rejected != count(target.get("rejected"))
        or current["completed"] != count(target.get("completed"))
        or bursts != rows
        or any(current[key] < value for key, value in prior.items())
    ):
        raise ValueError(f"invalid native DRAM activity at {stage}")
    return current


def validate(
    case: str,
    report: dict[str, object],
    serial: str,
    ramulator: str | None = None,
    *,
    memory: MemoryBackend = "fixed",
) -> None:
    if (
        report["stop_reason"] != "exit"
        or count(report["exit_code"]) != 0
        or report["failure"] is not None
        or report["fault"] is not None
        or report["drain_complete"] is not True
    ):
        raise ValueError(
            f"{case} stopped at {report['stop_reason']} with code {report['exit_code']}, fault={report['fault']}, failure={report['failure']}"
        )
    if count(report["outstanding"]) != 0:
        raise ValueError("outstanding transactions after shutdown")
    validate_serial(case, serial)
    boot = record(report["boot"])
    backend = "ramulator" if ramulator is not None else memory
    cycle_ticks = validate_platform(report, backend, ramulator)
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
    prior = (0, 0)
    prior_reads = prior_writes = prior_completed = 0
    prior_native: dict[str, int] = {}
    for stage in required:
        data = record(milestones[stage])
        here = (count(data["tick"]), count(data["retired"]))
        layers = record(data["layers"])
        if here[0] <= prior[0] or here[1] <= prior[1] or not layers:
            raise ValueError(f"invalid boundary {stage} at {here}")
        if backend == "native_dram":
            prior_native = validate_native_activity(stage, layers, prior_native)
        elif "native_dram/ram.input" in layers:
            raise ValueError(f"unexpected native DRAM activity on {backend} at {stage}")
        if cycle_ticks is not None:
            dram = record(layers.get("dram/ram.input"))
            reads = count(dram["read_bursts"])
            writes = count(dram["write_bursts"])
            completed = count(dram["completed_bursts"])
            if (
                count(dram["cycles"]) != here[0] // cycle_ticks
                or reads == 0
                or completed == 0
                or reads < prior_reads
                or writes < prior_writes
                or completed < prior_completed
                or completed > reads + writes
            ):
                raise ValueError(f"invalid DRAM activity at {stage}")
            prior_reads, prior_writes, prior_completed = reads, writes, completed
        elif "dram/ram.input" in layers:
            raise ValueError(f"unexpected Ramulator activity on {backend} at {stage}")
        prior = here
    stats = record(report["stats"])
    if (
        prior != (count(report["measurement_end"]), count(stats["committed"]))
        or prior[0] > count(report["final_tick"])
        or record(milestones["stop"])["layers"] != report["layers"]
    ):
        raise ValueError("stop boundary disagrees with the simulation report")
    if count(stats["timer_interrupts"]) == 0:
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
    memory: MemoryBackend = "fixed",
    live: bool = False,
    timeout: float = 1800,
) -> tuple[dict[str, object], float, dict[str, object]]:
    profile = configuration("performance")
    dtb = images / "platform.dtb"
    config: dict[str, object] = {
        "firmware": str(images / "fw_jump.bin"),
        "dtb": str(dtb),
        "events": 10_000_000_000,
        "ticks": 5 * count(profile["ticks_per_second"]),
        "instructions": 1_000_000_000,
        "memory": {"kind": memory},
        "pipeline": record(profile["pipeline"]),
    }
    if ramulator is not None:
        config["memory"] = {"kind": "ramulator", "preset": ramulator}
    supervisor = out / "supervisor.elf"
    if case == "supervisor":
        subprocess.run(
            ["bash", ROOT / "tools/build-supervisor.sh", images, supervisor], check=True
        )
        config["payload"] = {"supervisor_elf": str(supervisor)}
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
        [supervisor]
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
    validate(case, report, raw.decode(errors="replace"), ramulator, memory=memory)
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
    parser.add_argument("--out", type=Path)
    backends = parser.add_mutually_exclusive_group()
    backends.add_argument("--memory", choices=("fixed", "native_dram"), default="fixed")
    backends.add_argument("--ramulator", metavar="PRESET")
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--timeout", type=float, default=1800)
    args = parser.parse_args()
    if args.live and args.case != "shell":
        parser.error("--live requires the shell case")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    memory = memory_backend("ramulator" if args.ramulator is not None else args.memory)
    out: Path = DEFAULT_OUT[memory] if args.out is None else args.out
    out.mkdir(parents=True, exist_ok=True)
    summary = out / "summary.json"
    summary.unlink(missing_ok=True)
    report, seconds, identity = run(
        args.binary,
        args.images,
        out,
        args.case,
        args.ramulator,
        memory=memory,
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
                "memory": memory,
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
