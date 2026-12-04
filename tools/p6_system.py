"""Run and verify the frozen firmware and kernel on the five-stage board."""

import argparse
import hashlib
import json
import subprocess
import sys
from itertools import pairwise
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
    binary: Path, images: Path, out: Path, case: str, label: str, suspend: bool
) -> tuple[dict[str, object], float]:
    dtb = images / "platform.dtb"
    config: dict[str, object] = {
        "firmware": str(images / "fw_jump.bin"),
        "dtb": str(dtb),
        "events": 2_000_000_000,
        "ticks": 5_000_000_000,
        "instructions": 200_000_000,
        "cpu_period": 10,
        "ram_latency": 10,
        "pio_latency": 20,
        "pipeline": {
            "fetch_depth": 2,
            "store_capacity": 4,
            "btb_entries": 256,
            "direction_entries": 1024,
            "history_bits": 8,
            "suspend_idle": suspend,
        },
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
    path = out / f"{label}.config.json"
    path.write_text(json.dumps(config, indent=2) + "\n")
    started = perf_counter()
    result = out / f"{label}.json"
    with result.open("w") as stream:
        subprocess.run([binary, path], stdout=stream, check=True)
    elapsed = perf_counter() - started
    report = record(json.loads(result.read_bytes()))
    console = report["console"]
    if not isinstance(console, list):
        raise TypeError("missing serial stream")
    raw = bytes(count(record(event)["value"]) for event in console)
    (out / f"{label}.serial.log").write_bytes(raw)
    validate(case, report, raw.decode(errors="replace"))
    print(
        f"{label} passed in {elapsed:.2f} host s, {report['measurement_end']} ticks, {record(report['stats'])['committed']} retired",
        flush=True,
    )
    return report, elapsed


def compare_frozen(path: str, expected: object, actual: object) -> None:
    if isinstance(expected, dict) and isinstance(actual, dict):
        for key, value in record(expected).items():
            if key not in actual:
                raise ValueError(f"P5 train missing {path}.{key}")
            compare_frozen(f"{path}.{key}", value, actual[key])
    elif (
        isinstance(expected, list)
        and isinstance(actual, list)
        and len(expected) == len(actual)
    ):
        for index, (before, after) in enumerate(zip(expected, actual, strict=True)):
            compare_frozen(f"{path}[{index}]", before, after)
    elif expected != actual:
        raise ValueError(f"P5 train delta at {path}: {expected!r} vs {actual!r}")


def replay_train(runner: Path, out: Path) -> None:
    root = Path(__file__).resolve().parent.parent
    baseline = root / "docs/observations/p5_train_2026-12-03.json"
    label = "p5-gshare-slots1"
    frozen = record(record(json.loads(baseline.read_bytes())["runs"])[label])
    instances = record(record(frozen["configuration"])["instances"])
    pipeline = record(record(instances["cpu"])["pipeline_config"])
    options: list[str] = []
    for key, value in pipeline.items():
        flag = "--" + key.replace("_", "-")
        if value is True:
            options.append(flag)
        elif type(value) is int:
            options.extend([flag, str(value)])
    output = out / "p5-train.json"
    subprocess.run(
        [
            sys.executable,
            str(runner),
            "--input",
            "train",
            "--elf",
            str(root / "tests/baselines/p5/microbench-train.elf"),
            "--output",
            str(output),
            "--label",
            label,
            "--warmups",
            "0",
            "--repeats",
            "1",
            *options,
        ],
        check=True,
    )
    replay = record(json.loads(output.read_bytes()))
    for field in (
        "input",
        "elf_sha256",
        "cpu_period_ticks",
        "tick_femtoseconds",
        "configuration",
        "result",
    ):
        compare_frozen(field, frozen[field], replay[field])
    print(
        "P5 train matched all frozen configuration, ROI, layer, timing and console evidence",
        flush=True,
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case", choices=["supervisor", "linux", "performance", "train"])
    parser.add_argument("--p5-runner", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/release/p6-boot"))
    parser.add_argument("--images", type=Path, default=Path("target/linux/reference"))
    parser.add_argument("--out", type=Path, default=Path("target/linux/system"))
    args = parser.parse_args()
    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    if args.case == "train":
        if args.p5_runner is None:
            parser.error(
                "train requires --p5-runner from the installed wheel environment"
            )
        replay_train(args.p5_runner, out)
        return
    if args.case != "performance":
        for case in ["linux", "shell"] if args.case == "linux" else ["supervisor"]:
            run(args.binary, args.images, out, case, case, True)
        return
    binary_sha256 = hashlib.sha256(args.binary.read_bytes()).hexdigest()
    first, first_seconds = run(args.binary, args.images, out, "linux", "repeat-1", True)
    repeat, repeat_seconds = run(
        args.binary, args.images, out, "linux", "repeat-2", True
    )
    if repeat != first:
        raise ValueError("repeated Linux boot reports differ")
    awake, awake_seconds = run(args.binary, args.images, out, "linux", "awake", False)
    if hashlib.sha256(args.binary.read_bytes()).hexdigest() != binary_sha256:
        raise ValueError("boot executable changed during performance measurement")
    for key in first:
        if key == "stats":
            before, after = record(first[key]), record(awake[key])
            before.pop("events")
            after.pop("events")
            if before != after:
                raise ValueError("hardware statistics differ with suspension")
        elif first[key] != awake[key]:
            raise ValueError(f"{key} differs with suspension")
    boot = record(first["boot"])
    boundaries = record(boot["milestones"])
    phases: list[dict[str, object]] = []
    stages = ["firmware", "payload", "user", "poweroff_request", "stop"]
    for start, end in pairwise(stages):
        begin, finish = record(boundaries[start]), record(boundaries[end])
        before, after = record(begin["layers"]), record(finish["layers"])
        counts: dict[str, dict[str, int]] = {}
        for layer, counters in after.items():
            older, newer = record(before[layer]), record(counters)
            counts[layer] = {
                name: count(value) - count(older[name])
                for name, value in newer.items()
                if not name.startswith("pipeline.")
            }
        phases.append(
            {
                "from": start,
                "to": end,
                "ticks": count(finish["tick"]) - count(begin["tick"]),
                "retired": count(finish["retired"]) - count(begin["retired"]),
                "layers": counts,
            }
        )
    summary = {
        "host_seconds": {
            "repeat-1": first_seconds,
            "repeat-2": repeat_seconds,
            "awake": awake_seconds,
        },
        "images_sha256": hashlib.sha256(
            (args.images / "SHA256SUMS").read_bytes()
        ).hexdigest(),
        "binary_sha256": binary_sha256,
        "configuration": record(
            json.loads((out / "repeat-1.config.json").read_bytes())
        ),
        "boot": {
            key: boot[key]
            for key in (
                "retired",
                "traps",
                "returns",
                "wfi",
                "csr",
                "csr_serialization_ticks",
            )
        },
        "phases": phases,
        "boundaries": {
            name: {k: record(data)[k] for k in ("tick", "retired")}
            for name, data in boundaries.items()
        },
        "suspended_events": record(first["stats"])["events"],
        "awake_events": record(awake["stats"])["events"],
    }
    (out / "performance.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()
