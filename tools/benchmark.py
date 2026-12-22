from __future__ import annotations

import argparse
import json
from dataclasses import asdict, fields, replace
from hashlib import sha256
from pathlib import Path
from statistics import median
from time import perf_counter, process_time

import gem5rs._native as native
from am_benchmark import (
    ROOT,
    BenchmarkMemory,
    completion_report,
    input_size,
    layer_report,
    prepare_guest,
    source_identity,
    validate,
)
from gem5rs import (
    DifftestConfig,
    DirectionPredictor,
    OutOfOrderConfig,
    PipelineConfig,
    RunResult,
    am_test_platform,
)
from memory_experiments import reference_models, sweep_models


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--memory",
        type=BenchmarkMemory,
        choices=BenchmarkMemory,
        default=BenchmarkMemory.FIXED,
    )
    parser.add_argument("--l2-next-line-prefetch", action="store_true")
    parser.add_argument("--elf", type=Path)
    parser.add_argument("--input", choices=("test", "train"), default="train")
    parser.add_argument(
        "--output", type=Path, default=ROOT / "target/benchmark/report.json"
    )
    parser.add_argument("--label")
    parser.add_argument("--difftest", type=Path, metavar="SPIKE_ADAPTER")
    cores: dict[str, PipelineConfig | OutOfOrderConfig | None] = {
        "blocking": None,
        "gem5-o3": OutOfOrderConfig.gem5_o3(),
        "five-stage": PipelineConfig.performance(),
        "out-of-order": OutOfOrderConfig(),
    }
    parser.add_argument("--core", choices=cores, default="five-stage")
    options = {
        key: value
        for core in cores.values()
        if core is not None
        for key, value in asdict(core).items()
    }
    for name, value in options.items():
        flag = "--" + name.replace("_", "-")
        if isinstance(value, bool):
            parser.add_argument(
                flag, action=argparse.BooleanOptionalAction, default=argparse.SUPPRESS
            )
        elif isinstance(value, DirectionPredictor):
            parser.add_argument(
                flag,
                type=DirectionPredictor,
                choices=DirectionPredictor,
                default=argparse.SUPPRESS,
            )
        else:
            parser.add_argument(flag, type=int, default=argparse.SUPPRESS)
    parser.add_argument("--repeats", type=int, default=2)
    parser.add_argument("--warmups", type=int, default=1)
    args = parser.parse_args()
    if args.warmups < 0:
        parser.error("warmups must be nonnegative")
    if args.repeats < 1:
        parser.error("repeats must be positive")
    defaults = cores[args.core]
    overrides = {key: value for key, value in vars(args).items() if key in options}
    supported = {field.name for field in fields(defaults)} if defaults else set()
    unsupported = overrides.keys() - supported
    if unsupported:
        parser.error(
            f"{args.core} does not support --{min(unsupported).replace('_', '-')}"
        )
    if "history_bits" in overrides and "direction_entries" not in overrides:
        parser.error("--history-bits requires --direction-entries")
    if "direction_entries" in overrides:
        overrides.setdefault("history_bits", 0)
    config = replace(defaults, **overrides) if defaults is not None else None
    difftest = DifftestConfig(str(args.difftest.resolve())) if args.difftest else None
    label = args.label if args.label is not None else args.core
    mainargs = input_size(args.input)
    platform = replace(
        am_test_platform(),
        instruction_budget=None,
        event_budget=None,
        tick_budget=None,
    )
    model = reference_models(platform)["five-stage"]
    if args.l2_next_line_prefetch:
        model = sweep_models(model)["l2-next-line-prefetch"]
    elf_path = args.elf or ROOT / "tests/baselines" / (
        "p2/microbench-test.elf" if mainargs == "test" else "p5/microbench-train.elf"
    )
    elf = elf_path.read_bytes()
    first: RunResult | None = None
    record: dict[str, object] = {}
    samples: list[float] = []
    cpu_samples: list[float] = []
    snapshot: object = None
    for repetition in range(args.repeats + args.warmups):
        machine, limit = prepare_guest(
            elf,
            replace(platform, cpu_period=model.period),
            five_stage=isinstance(config, PipelineConfig),
            memory=args.memory,
            difftest=difftest,
            pipeline=config if isinstance(config, PipelineConfig) else None,
            out_of_order=config if isinstance(config, OutOfOrderConfig) else None,
            resources=model.resources,
            l1=model.l1,
            l2=model.l2,
            ram_latency=model.ram_latency,
            cache_latency=model.cache_latency,
            cache_sets=model.cache_sets,
            cache_line_bytes=model.cache_line_bytes,
            interconnect_capacity=model.interconnect_capacity,
            bus_bandwidth=model.bus_bandwidth,
            memory_bus_bandwidth=model.memory_bus_bandwidth,
        )
        cpu_start = process_time()
        start = perf_counter()
        result = machine.run(limit)
        seconds = perf_counter() - start
        cpu_seconds = process_time() - cpu_start
        validate(result, "microbench")
        if difftest and (result.difftest is None or not result.difftest.passed):
            raise ValueError("Spike comparison failed")
        if first is not None and result != first:
            raise ValueError("nondeterministic replay")
        output = bytes(byte.value for byte in result.console).decode("ascii")
        if f"[input *{mainargs}*]" not in output:
            raise ValueError(f"guest output does not match input {mainargs}")
        roi_ticks = sum(r.end_tick - r.begin_tick for r in result.regions)
        committed = sum(r.committed for r in result.regions)
        if first is None:
            first = result
            snapshot = machine.snapshot()
            record = {
                **completion_report(result),
                "measurement_end": result.measurement_end,
                "committed": result.stats.committed,
                "difftest": asdict(result.difftest) if result.difftest else None,
                "roi_ipc": committed * model.period / roi_ticks if roi_ticks else None,
                "roi_ticks": roi_ticks,
                "roi_committed": committed,
                "single_issue_floor_ticks": committed * model.period,
                "events": result.stats.events,
                "regions": [asdict(r) for r in result.regions],
                "layers": layer_report(result.layers),
                "region_layers": [
                    layer_report(layers) for layers in result.region_layers
                ],
                "console": output,
            }
        if repetition >= args.warmups:
            samples.append(seconds)
            cpu_samples.append(cpu_seconds)
        print(
            f"{label} run={repetition} roi={roi_ticks} tick "
            f"total={result.measurement_end} tick committed={committed} host={seconds:.6f} s",
            flush=True,
        )
    artifact = {
        "source": source_identity(),
        "input": mainargs,
        "label": label,
        "elf_sha256": sha256(elf).hexdigest(),
        "native_sha256": sha256(Path(native.__file__).read_bytes()).hexdigest(),
        "workspace_sha256": {
            str(path.relative_to(ROOT)): sha256(path.read_bytes()).hexdigest()
            for path in sorted(
                [*ROOT.glob("src/**/*.rs"), ROOT / "configs/performance.json"]
            )
        },
        "cpu_period_ticks": model.period,
        "tick_femtoseconds": platform.tick_femtoseconds,
        "configuration": snapshot,
        "run_limit": asdict(limit),
        "host_seconds": samples,
        "process_cpu_seconds": cpu_samples,
        "host_median_seconds": median(samples),
        "warmups": args.warmups,
        "measured_repeats": args.repeats,
        "host_scope": "machine.run including result decoding",
        "result": record,
        "harness": Path(__file__).read_text(),
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(artifact, indent=2) + "\n")
    print(f"Report: {args.output}; median: {median(samples):.6f} host s", flush=True)


if __name__ == "__main__":
    main()
