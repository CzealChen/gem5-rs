"""Run the named P3 reference and one-factor ROI experiments without Spike."""

from __future__ import annotations

import argparse
import hashlib
import json
from collections.abc import Mapping
from dataclasses import replace
from pathlib import Path
from typing import TypedDict

from am_benchmark import (
    CPU_PERIODS,
    EXPECTED,
    ROOT,
    GuestBuild,
    MemoryResources,
    ModelConfig,
    nonnegative_option,
    positive_option,
    run_case,
)
from check_p2_baseline import record
from gem5rs import (
    ArrayPorts,
    Bandwidth,
    BareMetalPlatform,
    Cache,
    Tick,
    am_test_platform,
)

REFERENCE = ROOT / "tests/baselines/p3/reference.json"


class IntervalMetrics(TypedDict):
    elapsed_fs: int
    elapsed_ns: float
    cycles: int
    committed: int
    ipc: float | None
    layers: dict[str, object]


class RoiMetrics(IntervalMetrics):
    id: int
    name: str


class Metrics(IntervalMetrics):
    frequency_hz: float
    roi: list[RoiMetrics]


def reference_models(platform: BareMetalPlatform) -> dict[str, ModelConfig]:
    model = ModelConfig(
        five_stage=False,
        l1=True,
        period=CPU_PERIODS["blocking"],
        ram_latency=Tick(50000),
        cache_latency=Tick(500),
        cache_sets=512,
        cache_line_bytes=32,
        resources=MemoryResources(
            ways=1,
            demand_slots=4,
            mshrs=2,
            targets_per_mshr=4,
            writeback_slots=2,
            ram_capacity=4,
            ram_issue_interval=Tick(0),
            ram_bandwidth=Bandwidth(8, Tick(1000)),
            tag_ports=ArrayPorts(1, Tick(1000)),
            data_ports=ArrayPorts(1, Tick(1000)),
            data_latency=Tick(500),
        ),
        l2=Cache(
            platform.ram,
            line_bytes=32,
            sets=1024,
            ways=4,
            lookup_latency=Tick(4000),
            data_latency=Tick(6000),
            tag_ports=ArrayPorts(1, Tick(1000)),
            data_ports=ArrayPorts(1, Tick(1000)),
            demand_slots=8,
            mshrs=4,
            targets_per_mshr=4,
            writeback_slots=4,
        ),
        interconnect_capacity=16,
        bus_bandwidth=Bandwidth(16, Tick(1000)),
        memory_bus_bandwidth=Bandwidth(8, Tick(1000)),
    )
    return {
        "blocking": model,
        "five-stage": replace(model, five_stage=True, period=CPU_PERIODS["five-stage"]),
        "blocking-same-frequency": replace(model, period=CPU_PERIODS["five-stage"]),
    }


def sweep_models(base: ModelConfig) -> dict[str, ModelConfig]:
    l2 = base.l2
    resources = base.resources
    ram_rate = resources.ram_bandwidth
    link_rate = base.memory_bus_bandwidth
    l1_data = resources.data_ports
    if (
        l2 is None
        or ram_rate is None
        or link_rate is None
        or l1_data is None
        or l2.data_ports is None
    ):
        raise ValueError(
            "P3 sweep requires L2, array ports and finite memory/link bandwidth"
        )
    return {
        "ram-latency-x2": replace(base, ram_latency=Tick(base.ram_latency * 2)),
        "ram-bandwidth-half": replace(
            base,
            resources=replace(
                resources,
                ram_bandwidth=replace(ram_rate, period=Tick(ram_rate.period * 2)),
            ),
        ),
        "l2-capacity-half": replace(base, l2=replace(l2, sets=l2.sets // 2)),
        "l2-tag-latency-x2": replace(
            base, l2=replace(l2, lookup_latency=Tick(l2.lookup_latency * 2))
        ),
        "l2-data-latency-x2": replace(
            base, l2=replace(l2, data_latency=Tick(l2.data_latency * 2))
        ),
        "l1-mshrs-x2": replace(
            base, resources=replace(resources, mshrs=resources.mshrs * 2)
        ),
        "l2-mshrs-x2": replace(base, l2=replace(l2, mshrs=l2.mshrs * 2)),
        "memory-link-half": replace(
            base,
            memory_bus_bandwidth=replace(
                link_rate, bytes_per_cycle=link_rate.bytes_per_cycle // 2
            ),
        ),
        "l1-data-ports-x2": replace(
            base,
            resources=replace(
                resources, data_ports=replace(l1_data, ports=l1_data.ports * 2)
            ),
        ),
        "l2-data-ports-x2": replace(
            base,
            l2=replace(
                l2, data_ports=replace(l2.data_ports, ports=l2.data_ports.ports * 2)
            ),
        ),
    }


def interval_metrics(
    raw: Mapping[str, object], tick_fs: int, layers: object
) -> IntervalMetrics:
    elapsed = nonnegative_option(raw["ticks"]) * tick_fs
    cycles = nonnegative_option(raw["cycles"])
    committed = nonnegative_option(raw["committed"])
    return {
        "elapsed_fs": elapsed,
        "elapsed_ns": elapsed / 1_000_000,
        "cycles": cycles,
        "committed": committed,
        "ipc": committed / cycles if cycles else None,
        "layers": record(layers),
    }


def summarize(report: Mapping[str, object]) -> Metrics:
    platform = record(report["platform"])
    tick_fs = positive_option(platform["tick_femtoseconds"])
    period = positive_option(platform["cpu_period"])
    roi = report["roi"]
    if not isinstance(roi, list) or len(roi) != len(EXPECTED):
        raise ValueError("P3 report must contain all ten ROIs")
    regions: list[RoiMetrics] = []
    for index, raw in enumerate(roi, 1):
        region = record(raw)
        if nonnegative_option(region["id"]) != index:
            raise ValueError("P3 ROI order or identity changed")
        regions.append(
            {
                "id": index,
                "name": EXPECTED[index - 1],
                **interval_metrics(region, tick_fs, region["layers"]),
            }
        )
    return {
        **interval_metrics(record(report["measurement"]), tick_fs, report["layers"]),
        "frequency_hz": 1_000_000_000_000_000 / (period * tick_fs),
        "roi": regions,
    }


def frozen_projection(report: Mapping[str, object]) -> dict[str, object]:
    drain = record(report["drain"])
    if (
        report["passed"] is not True
        or report["difftest"] is not None
        or drain["complete"] is not True
        or drain["error"] is not None
    ):
        raise ValueError(
            "P3 acceptance requires self-check success and complete drain without Spike"
        )
    return {
        "elf_sha256": report["elf_sha256"],
        "configuration": report["configuration"],
        "run_limit": report["run_limit"],
        "initial_state": report["initial_state"],
        "stop_reason": report["stop_reason"],
        "exit_code": report["exit_code"],
        "drain": drain,
        "metrics": summarize(report),
    }


def check_reference(
    actual: Mapping[str, object], expected: Mapping[str, object]
) -> None:
    changed = sorted(
        (actual.keys() ^ expected.keys())
        | {
            key
            for key in actual.keys() & expected.keys()
            if actual[key] != expected[key]
        }
    )
    if changed:
        raise ValueError(f"P3 deterministic baseline mismatch: {', '.join(changed)}")


def write_summary(
    output: Path,
    metrics: Mapping[str, Metrics],
    references: Mapping[str, str],
    elf_sha256: str,
) -> None:
    comparisons = {
        "default_frequency_speedup": metrics["blocking"]["elapsed_fs"]
        / metrics["five-stage"]["elapsed_fs"],
        "same_frequency_speedup": metrics["blocking-same-frequency"]["elapsed_fs"]
        / metrics["five-stage"]["elapsed_fs"],
    }
    rows: dict[str, object] = {}
    lines = [
        "# P3 MicroBench test",
        "",
        "Times are simulated; per-case JSON contains the resolved configuration and ROI counters.",
        "",
        "| Case | GHz | Time (ms) | Speedup vs reference |",
        "| --- | ---: | ---: | ---: |",
    ]
    for label, result in metrics.items():
        baseline = metrics[references[label]]
        speedup = baseline["elapsed_fs"] / result["elapsed_fs"]
        roi = [
            {
                "name": r["name"],
                "elapsed_ns": r["elapsed_ns"],
                "speedup": b["elapsed_fs"] / r["elapsed_fs"],
            }
            for b, r in zip(baseline["roi"], result["roi"], strict=True)
        ]
        rows[label] = {
            "report": f"{label}.json",
            "reference": references[label],
            "speedup": speedup,
            "metrics": result,
            "roi_comparison": roi,
        }
        lines.append(
            f"| {label} | {result['frequency_hz'] / 1e9:g} | {result['elapsed_fs'] / 1e12:.6f} | {speedup:.4f} |"
        )
    lines.extend(
        [
            "",
            f"Default-frequency FiveStage speedup: {comparisons['default_frequency_speedup']:.4f}; same-frequency speedup: {comparisons['same_frequency_speedup']:.4f}.",
            "",
            "## ROI elapsed time (ns)",
            "",
            "| Case | " + " | ".join(EXPECTED) + " |",
            "| --- | " + " | ".join("---:" for _ in EXPECTED) + " |",
        ]
    )
    for label, result in metrics.items():
        lines.append(
            f"| {label} | "
            + " | ".join(f"{r['elapsed_ns']:.3f}" for r in result["roi"])
            + " |"
        )
    output.joinpath("summary.json").write_text(
        json.dumps(
            {
                "schema": 1,
                "profile": "p3-reference",
                "elf_sha256": elf_sha256,
                "comparisons": comparisons,
                "cases": rows,
            },
            indent=2,
        )
        + "\n"
    )
    output.joinpath("summary.md").write_text("\n".join(lines) + "\n")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "target/am-results/p3")
    parser.add_argument("--sweep", action="store_true")
    parser.add_argument(
        "--record-reference",
        action="store_true",
        help="explicitly replace the tracked deterministic reference after review",
    )
    args = parser.parse_args()
    output: object = args.output
    if not isinstance(output, Path):
        raise TypeError("output must be a path")
    platform = am_test_platform()
    models = reference_models(platform)
    labels = {label: label for label in models}
    if args.sweep:
        for cpu in ("blocking", "five-stage"):
            for label, model in sweep_models(models[cpu]).items():
                name = f"{cpu}-{label}"
                models[name] = model
                labels[name] = cpu
    elf = ROOT / "tests/baselines/p2/microbench-test.elf"
    digest = hashlib.sha256(elf.read_bytes()).hexdigest()
    build = GuestBuild(elf, "p3-reference", "frozen ELF", digest)
    reference: dict[str, object] = {}
    metrics: dict[str, Metrics] = {}
    for label, model in models.items():
        projections: list[dict[str, object]] = []
        for suffix in ("", "-repeat"):
            destination = output / f"{label}{suffix}.json"
            run_case(
                build,
                replace(platform, cpu_period=model.period),
                "microbench",
                "test",
                model,
                None,
                destination,
                False,
            )
            report = record(json.loads(destination.read_text()))
            projections.append(frozen_projection(report))
            if not suffix:
                metrics[label] = summarize(report)
        check_reference({label: projections[1]}, {label: projections[0]})
        if [r["committed"] for r in metrics[label]["roi"]] != [
            r["committed"] for r in metrics["blocking"]["roi"]
        ]:
            raise ValueError(
                f"{label}: ROI work changed across timing-only configurations"
            )
        if label == labels[label]:
            reference[label] = projections[0]
    write_summary(output, metrics, labels, digest)
    if args.record_reference:
        REFERENCE.parent.mkdir(parents=True, exist_ok=True)
        REFERENCE.write_text(json.dumps(reference, indent=2, sort_keys=True) + "\n")
    else:
        check_reference(reference, record(json.loads(REFERENCE.read_text())))
    print(
        f"P3: {len(models)} cases validated; every case replayed; {output / 'summary.md'}"
    )


if __name__ == "__main__":
    main()
