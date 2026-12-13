from __future__ import annotations

import argparse
import gzip
import json
import re
from configparser import ConfigParser
from dataclasses import asdict, replace
from hashlib import sha256
from pathlib import Path

from am_benchmark import (
    EXPECTED,
    REFERENCE_MEMORY,
    ROOT,
    prepare_guest,
    source_identity,
    validate,
    validate_microbench,
)
from gem5rs import PipelineConfig, Region, Tick, _native, am_test_platform

COUNTERS = {
    "simTicks",
    "simInsts",
    *(
        f"system.{side}.demand{metric}::total"
        for side in ("i", "d")
        for metric in ("Hits", "Misses", "MissLatency")
    ),
}


def reference(
    directory: Path, feedback: int | None, latency: int, digest: str
) -> tuple[list[Region], dict[str, object]]:
    config = ConfigParser(interpolation=None)
    config.read(directory / "config.ini")
    log = (directory / "log").read_text().splitlines()
    compiled = [line for line in log if line.startswith("gem5 compiled ")]
    if (
        f"AM_ELF {digest}" not in log
        or "gem5 version 26.0.0.0" not in log
        or len(compiled) != 1
    ):
        raise ValueError(f"reference identity mismatch in {directory}")
    cache: dict[str, int | str] = {
        "size": 16384,
        "assoc": 1,
        "tag_latency": 1,
        "data_latency": 1,
        "response_latency": 0,
        "mshrs": 1,
        "tgts_per_mshr": 1,
        "write_buffers": 1,
        "prefetcher": "Null",
        "sequential_access": "false",
    }
    expected: dict[str, dict[str, int | str]] = {
        "system": {"cache_line_size": 32, "type": "RiscvSystem"},
        "system.cpu": {
            "type": "BaseTimingSimpleCPU" if feedback is None else "BaseMinorCPU"
        },
        "system.mem": {
            "latency": latency,
            "type": "SimpleMemory",
            "bandwidth": "0.000000",
        },
        "system.clk_domain": {"clock": 1000},
        "system.bus": {
            "width": 32,
            "header_latency": 1,
            "frontend_latency": 0,
            "forward_latency": 0,
            "response_latency": 0,
        },
        "system.i": {**cache, "is_read_only": "true"},
        "system.d": {**cache, "is_read_only": "false"},
    }
    if feedback is not None:
        expected["system.cpu"].update(
            fetch1ToFetch2BackwardDelay=feedback,
            executeIssueLimit=1,
            executeCommitLimit=1,
            decodeInputWidth=1,
            executeInputWidth=1,
            fetch1LineWidth=0,
            fetch1LineSnapWidth=0,
        )
    for section, params in expected.items():
        for field, value in params.items():
            if config.get(section, field, fallback=None) != str(value):
                raise ValueError(f"unexpected {section}.{field} in {directory}")
    marks = [line for line in log if line.startswith("MARK ")]
    if len(marks) != 2 * len(EXPECTED) + 1 or not re.fullmatch(
        r"MARK m5_exit instruction encountered 0 \d+", marks[-1]
    ):
        raise ValueError(f"missing successful MicroBench exit in {directory}")
    sections = (
        (directory / "stats.txt").read_text().split("Begin Simulation Statistics")[1:]
    )
    if len(sections) not in (len(marks) - 1, len(marks)):
        raise ValueError(f"unexpected statistics dump count in {directory}")
    required = COUNTERS
    if feedback is not None:
        required = required | {
            "system.cpu.branchPred.committed_0::DirectCond",
            "system.cpu.branchPred.mispredicted_0::DirectCond",
            "system.cpu.branchPred.committed_0::total",
            "system.cpu.branchPred.mispredicted_0::total",
            "system.cpu.branchPred.condIncorrect",
            "system.cpu.branchPred.condPredicted",
        }
    snapshots: list[dict[str, int]] = []
    for index, section in enumerate(sections[: len(marks) - 1]):
        stats: dict[str, int] = {}
        for line in section.splitlines():
            fields = line.split(maxsplit=2)
            if len(fields) >= 2 and fields[0] in required:
                stats[fields[0]] = int(fields[1])
        if stats.keys() != required or any(
            value < 0 or (snapshots and value < snapshots[-1][key])
            for key, value in stats.items()
        ):
            raise ValueError(
                f"missing or decreasing counters in {directory}, snapshot {index}"
            )
        edge = "workbegin" if index % 2 == 0 else "workend"
        if marks[index] != f"MARK {edge} {index // 2 + 1} {stats['simTicks']}":
            raise ValueError(f"unmatched {edge} snapshot in {directory}")
        snapshots.append(stats)
    regions = [
        Region(
            i,
            Tick(a["simTicks"]),
            Tick(b["simTicks"]),
            b["simInsts"] - a["simInsts"] - 1,
        )
        for i, (a, b) in enumerate(zip(snapshots[::2], snapshots[1::2], strict=True), 1)
    ]
    output = (directory / "system.uart.device").read_text()
    validate_microbench(output, tuple(r.id for r in regions))
    return regions, {
        "output": output,
        "snapshots": snapshots,
        "configuration": expected,
        "compiled": compiled[0],
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument(
        "--frontend",
        action="store_true",
        help="compare FiveStage with Minor prediction feedback delays of 0, 1 and 2 cycles",
    )
    args = parser.parse_args()
    elf = (ROOT / "tests/baselines/p2/microbench-test.elf").read_bytes()
    digest = sha256(elf).hexdigest()
    platform = replace(am_test_platform(), tick_budget=None, event_budget=None)
    runs: dict[str, object] = {}
    counts: tuple[int, ...] | None = None
    predictor = PipelineConfig(fetch_depth=2, btb_entries=64)
    models: dict[str, tuple[PipelineConfig | None, int]] = {
        "five": (predictor, 1),
        "no-btb": (replace(predictor, btb_entries=0), 1),
    }
    references: dict[str, int | None] = {"minor": 1}
    if args.frontend:
        references.update({"minor-0": 0, "minor-2": 2})
        for cycles in (1, 2):
            models[f"five-feedback-{cycles}"] = (
                replace(predictor, feedback_cycles=cycles),
                1,
            )
    else:
        references["simple"] = None
        models.update(
            {"blocking": (None, 1), "blocking2": (None, 2), "five2": (predictor, 2)}
        )
    compiled: object = None
    for ns in (10, 50):
        latency = Tick(ns * 1000)
        for label in (*references, *models):
            key = f"{label}-{ns}"
            if label in references:
                regions, data = reference(
                    args.source / key, references[label], latency, digest
                )
                if compiled is not None and data["compiled"] != compiled:
                    raise ValueError("mixed gem5 builds")
                compiled = data["compiled"]
            else:
                pipe, capacity = models[label]
                machine, limit = prepare_guest(
                    elf,
                    platform,
                    resources=replace(REFERENCE_MEMORY, ram_capacity=capacity),
                    ram_latency=latency,
                    cache_latency=platform.cpu_period,
                    cache_sets=512,
                    l1=True,
                    five_stage=pipe is not None,
                    pipeline=pipe,
                )
                result = machine.run(limit)
                validate(result, "microbench")
                if (
                    not result.drain_complete
                    or result.outstanding
                    or len(result.region_layers) != len(EXPECTED)
                ):
                    raise ValueError(f"incomplete run {key}")
                regions = list(result.regions)
                data = {
                    "output": bytes(byte.value for byte in result.console).decode(),
                    "layers": [asdict(v) for v in result.region_layers],
                    "configuration": {
                        "ram_capacity": capacity,
                        "period": platform.cpu_period,
                        "pipeline": asdict(pipe) if pipe else None,
                        "ram_latency": latency,
                    },
                }
            instructions = tuple(r.committed for r in regions)
            if counts is None:
                counts = instructions
            if counts != instructions or any(
                r.committed <= 0 or r.end_tick <= r.begin_tick for r in regions
            ):
                raise ValueError(f"invalid ROI counts in {key}: {instructions}")
            data["regions"] = [asdict(r) for r in regions]
            runs[key] = data
            ticks = sum(r.end_tick - r.begin_tick for r in regions)
            print(key, sum(counts), ticks)
    report = {
        **source_identity(),
        "native_sha256": sha256(Path(_native.__file__).read_bytes()).hexdigest(),
        "elf_sha256": digest,
        "items": EXPECTED,
        "runs": runs,
    }
    args.destination.write_bytes(
        gzip.compress(json.dumps(report, sort_keys=True).encode(), mtime=0)
    )


if __name__ == "__main__":
    main()
