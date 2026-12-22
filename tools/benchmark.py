from __future__ import annotations

import argparse
import json
from dataclasses import asdict, replace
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
    validate,
)
from gem5rs import (
    OutOfOrderConfig,
    PipelineConfig,
    RunResult,
    am_test_platform,
)
from memory_experiments import reference_models, sweep_models


def main() -> None:
    defaults = PipelineConfig.performance()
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
    parser.add_argument("--label", default="five-stage")
    parser.add_argument(
        "--core", choices=("five-stage", "out-of-order"), default="five-stage"
    )
    parser.add_argument("--fetch-width", type=int)
    parser.add_argument("--fetch-buffer-bytes", type=int)
    parser.add_argument("--fetch-queue-entries", type=int)
    parser.add_argument("--dispatch-width", type=int)
    parser.add_argument("--decode-width", type=int)
    parser.add_argument("--rename-width", type=int)
    parser.add_argument("--fetch-to-decode-delay", type=int)
    parser.add_argument("--decode-to-rename-delay", type=int)
    parser.add_argument("--rename-to-iew-delay", type=int)
    parser.add_argument("--iew-to-commit-delay", type=int)
    parser.add_argument("--iew-to-fetch-delay", type=int)
    parser.add_argument("--commit-to-fetch-delay", type=int)
    parser.add_argument("--wb-width", type=int)
    parser.add_argument("--alu-units", type=int)
    parser.add_argument("--alu-latency", type=int)
    parser.add_argument(
        "--alu-pipelined", action=argparse.BooleanOptionalAction, default=None
    )
    parser.add_argument("--multiply-divide-units", type=int)
    parser.add_argument("--multiply-latency", type=int)
    parser.add_argument(
        "--multiply-pipelined", action=argparse.BooleanOptionalAction, default=None
    )
    parser.add_argument("--divide-latency", type=int)
    parser.add_argument(
        "--divide-pipelined", action=argparse.BooleanOptionalAction, default=None
    )
    parser.add_argument("--memory-units", type=int)
    parser.add_argument("--cache-load-ports", type=int)
    parser.add_argument("--cache-store-ports", type=int)
    parser.add_argument("--rob-entries", type=int)
    parser.add_argument("--issue-queue-entries", type=int)
    parser.add_argument("--load-queue-entries", type=int)
    parser.add_argument("--store-queue-entries", type=int)
    parser.add_argument("--physical-registers", type=int)
    parser.add_argument("--issue-width", type=int)
    parser.add_argument("--commit-width", type=int)
    parser.add_argument("--fetch-depth", type=int, default=defaults.fetch_depth)
    parser.add_argument("--fetch-buffer-entries", type=int)
    parser.add_argument("--store-capacity", type=int, default=defaults.store_capacity)
    parser.add_argument(
        "--store-lookup-cycles", type=int, default=defaults.store_lookup_cycles
    )
    parser.add_argument("--btb-entries", type=int, default=defaults.btb_entries)
    parser.add_argument("--return-stack-entries", type=int)
    parser.add_argument("--direction-entries", type=int)
    parser.add_argument("--history-bits", type=int)
    parser.add_argument("--lfst-entries", type=int)
    parser.add_argument("--ssit-entries", type=int)
    parser.add_argument("--ssit-assoc", type=int)
    parser.add_argument("--store-set-clear-period", type=int)
    parser.add_argument(
        "--mem-load-bypass",
        action=argparse.BooleanOptionalAction,
        default=defaults.mem_load_bypass,
    )
    parser.add_argument("--alu-cycles", type=int, default=defaults.alu_cycles)
    parser.add_argument("--multiply-cycles", type=int, default=defaults.multiply_cycles)
    parser.add_argument("--divide-cycles", type=int, default=defaults.divide_cycles)
    parser.add_argument("--lookup-cycles", type=int, default=defaults.lookup_cycles)
    parser.add_argument("--lookup-interval", type=int, default=defaults.lookup_interval)
    parser.add_argument("--feedback-cycles", type=int, default=defaults.feedback_cycles)
    parser.add_argument(
        "--suspend-idle", action="store_true", default=defaults.suspend_idle
    )
    parser.add_argument("--repeats", type=int, default=2)
    parser.add_argument("--warmups", type=int, default=1)
    args = parser.parse_args()
    if args.warmups < 0:
        parser.error("warmups must be nonnegative")
    if args.repeats < 1:
        parser.error("repeats must be positive")
    if args.history_bits is not None and args.direction_entries is None:
        parser.error("--history-bits requires --direction-entries")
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
    config = replace(
        defaults,
        fetch_depth=args.fetch_depth,
        store_capacity=args.store_capacity,
        store_lookup_cycles=args.store_lookup_cycles,
        btb_entries=args.btb_entries,
        mem_load_bypass=args.mem_load_bypass,
        alu_cycles=args.alu_cycles,
        multiply_cycles=args.multiply_cycles,
        divide_cycles=args.divide_cycles,
        lookup_cycles=args.lookup_cycles,
        lookup_interval=args.lookup_interval,
        feedback_cycles=args.feedback_cycles,
        suspend_idle=args.suspend_idle,
    )
    if args.fetch_buffer_entries is not None:
        config = replace(config, fetch_buffer_entries=args.fetch_buffer_entries)
    if args.return_stack_entries is not None:
        config = replace(config, return_stack_entries=args.return_stack_entries)
    if args.direction_entries is not None:
        config = replace(
            config,
            direction_entries=args.direction_entries,
            history_bits=args.history_bits or 0,
        )
    out_of_order = None
    if args.core == "out-of-order":
        ooo = OutOfOrderConfig()
        ooo = replace(
            ooo,
            fetch_depth=args.fetch_depth,
            fetch_buffer_bytes=(
                args.fetch_buffer_bytes
                if args.fetch_buffer_bytes is not None
                else ooo.fetch_buffer_bytes
            ),
            fetch_queue_entries=(
                args.fetch_queue_entries
                if args.fetch_queue_entries is not None
                else ooo.fetch_queue_entries
            ),
            fetch_width=(
                args.fetch_width if args.fetch_width is not None else ooo.fetch_width
            ),
            dispatch_width=(
                args.dispatch_width
                if args.dispatch_width is not None
                else ooo.dispatch_width
            ),
            decode_width=(
                args.decode_width if args.decode_width is not None else ooo.decode_width
            ),
            rename_width=(
                args.rename_width if args.rename_width is not None else ooo.rename_width
            ),
            fetch_to_decode_delay=(
                args.fetch_to_decode_delay
                if args.fetch_to_decode_delay is not None
                else ooo.fetch_to_decode_delay
            ),
            decode_to_rename_delay=(
                args.decode_to_rename_delay
                if args.decode_to_rename_delay is not None
                else ooo.decode_to_rename_delay
            ),
            rename_to_iew_delay=(
                args.rename_to_iew_delay
                if args.rename_to_iew_delay is not None
                else ooo.rename_to_iew_delay
            ),
            iew_to_commit_delay=(
                args.iew_to_commit_delay
                if args.iew_to_commit_delay is not None
                else ooo.iew_to_commit_delay
            ),
            iew_to_fetch_delay=(
                args.iew_to_fetch_delay
                if args.iew_to_fetch_delay is not None
                else ooo.iew_to_fetch_delay
            ),
            commit_to_fetch_delay=(
                args.commit_to_fetch_delay
                if args.commit_to_fetch_delay is not None
                else ooo.commit_to_fetch_delay
            ),
            wb_width=args.wb_width if args.wb_width is not None else ooo.wb_width,
            alu_units=args.alu_units if args.alu_units is not None else ooo.alu_units,
            alu_latency=(
                args.alu_latency if args.alu_latency is not None else ooo.alu_latency
            ),
            alu_pipelined=(
                args.alu_pipelined
                if args.alu_pipelined is not None
                else ooo.alu_pipelined
            ),
            multiply_divide_units=(
                args.multiply_divide_units
                if args.multiply_divide_units is not None
                else ooo.multiply_divide_units
            ),
            multiply_latency=(
                args.multiply_latency
                if args.multiply_latency is not None
                else ooo.multiply_latency
            ),
            multiply_pipelined=(
                args.multiply_pipelined
                if args.multiply_pipelined is not None
                else ooo.multiply_pipelined
            ),
            divide_latency=(
                args.divide_latency
                if args.divide_latency is not None
                else ooo.divide_latency
            ),
            divide_pipelined=(
                args.divide_pipelined
                if args.divide_pipelined is not None
                else ooo.divide_pipelined
            ),
            memory_units=(
                args.memory_units if args.memory_units is not None else ooo.memory_units
            ),
            cache_load_ports=(
                args.cache_load_ports
                if args.cache_load_ports is not None
                else ooo.cache_load_ports
            ),
            cache_store_ports=(
                args.cache_store_ports
                if args.cache_store_ports is not None
                else ooo.cache_store_ports
            ),
            btb_entries=args.btb_entries,
            direction_entries=(
                args.direction_entries
                if args.direction_entries is not None
                else ooo.direction_entries
            ),
            history_bits=(
                args.history_bits if args.history_bits is not None else ooo.history_bits
            ),
            return_stack_entries=(
                args.return_stack_entries
                if args.return_stack_entries is not None
                else ooo.return_stack_entries
            ),
            lfst_entries=(
                args.lfst_entries if args.lfst_entries is not None else ooo.lfst_entries
            ),
            ssit_entries=(
                args.ssit_entries if args.ssit_entries is not None else ooo.ssit_entries
            ),
            ssit_assoc=args.ssit_assoc
            if args.ssit_assoc is not None
            else ooo.ssit_assoc,
            store_set_clear_period=(
                args.store_set_clear_period
                if args.store_set_clear_period is not None
                else ooo.store_set_clear_period
            ),
            rob_entries=(
                args.rob_entries if args.rob_entries is not None else ooo.rob_entries
            ),
            issue_queue_entries=(
                args.issue_queue_entries
                if args.issue_queue_entries is not None
                else ooo.issue_queue_entries
            ),
            load_queue_entries=(
                args.load_queue_entries
                if args.load_queue_entries is not None
                else ooo.load_queue_entries
            ),
            store_queue_entries=(
                args.store_queue_entries
                if args.store_queue_entries is not None
                else ooo.store_queue_entries
            ),
            physical_registers=(
                args.physical_registers
                if args.physical_registers is not None
                else ooo.physical_registers
            ),
            issue_width=(
                args.issue_width if args.issue_width is not None else ooo.issue_width
            ),
            commit_width=(
                args.commit_width if args.commit_width is not None else ooo.commit_width
            ),
        )
        out_of_order = ooo
    first: RunResult | None = None
    record: dict[str, object] = {}
    samples: list[float] = []
    cpu_samples: list[float] = []
    snapshot: object = None
    for repetition in range(args.repeats + args.warmups):
        machine, limit = prepare_guest(
            elf,
            replace(platform, cpu_period=model.period),
            five_stage=args.core == "five-stage",
            memory=args.memory,
            pipeline=config if args.core == "five-stage" else None,
            out_of_order=out_of_order,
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
            f"{args.label} run={repetition} roi={roi_ticks} tick "
            f"total={result.measurement_end} tick committed={committed} host={seconds:.6f} s",
            flush=True,
        )
    artifact = {
        "input": mainargs,
        "label": args.label,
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
