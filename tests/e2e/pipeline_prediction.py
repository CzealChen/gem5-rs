import json
import subprocess
import sys
from dataclasses import replace
from pathlib import Path

from am_benchmark import ROOT, prepare_guest, validate
from bare_metal import architectural_trace, build
from check_am_baseline import record
from gem5rs import (
    ConfigurationError,
    DirectionPredictor,
    PipelineConfig,
    RunLimit,
    Tick,
    am_test_platform,
)
from memory_experiments import reference_models
from pipeline_search import Search
from spike_trace import compare_trace, run_spike


def check(directory: Path) -> None:
    search = Search(directory / "search-check", 1)
    assert search.evaluate([], "empty-first") == []
    assert search.evaluate([], "empty-second") == []
    manifest = record(json.loads((search.directory / "manifest.json").read_text()))
    stages = manifest["stages"]
    assert isinstance(stages, list) and len(stages) == 2
    sample = directory / "zero-warmup.json"
    subprocess.run(
        [
            sys.executable,
            "benchmark.py",
            "--input",
            "test",
            "--elf",
            str(ROOT / "tests/baselines/p2/microbench-test.elf"),
            "--warmups",
            "0",
            "--repeats",
            "1",
            "--output",
            str(sample),
        ],
        check=True,
    )
    measured = record(json.loads(sample.read_text()))
    assert measured["warmups"] == 0 and measured["measured_repeats"] == 1
    seconds = measured["host_seconds"]
    assert isinstance(seconds, list) and len(seconds) == 1
    for history in (8, 33):
        rejection = subprocess.run(
            [
                sys.executable,
                "benchmark.py",
                "--history-bits",
                str(history),
                "--output",
                str(directory / "invalid.json"),
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        assert rejection.returncode == 2
        assert "--history-bits requires --direction-entries" in rejection.stderr
    config = PipelineConfig(
        fetch_depth=4,
        fetch_buffer_entries=1,
        store_capacity=4,
        btb_entries=256,
        direction_entries=1024,
        history_bits=8,
        return_stack_entries=16,
    )
    for name in (
        "rv64i",
        "loop",
        "branch_pattern",
        "ifetch_squash",
        "load_use",
        "fence_i",
    ):
        path = directory / f"{name}.elf"
        spike = run_spike(path)
        awake = build(
            path.read_bytes(),
            Tick(17),
            five_stage=True,
            l1=True,
            l2=True,
            pipeline=config,
        ).run(RunLimit(100_000))
        asleep = build(
            path.read_bytes(),
            Tick(17),
            five_stage=True,
            l1=True,
            l2=True,
            pipeline=replace(config, suspend_idle=True),
        ).run(RunLimit(100_000))
        assert compare_trace(spike, architectural_trace(awake)) is None
        assert awake.commits == asleep.commits
        assert awake.layers == asleep.layers
        assert awake.final_tick == asleep.final_tick
        assert awake.failure is None and awake.drain_complete
    for invalid in (
        replace(config, fetch_buffer_entries=0),
        replace(config, history_bits=33),
        replace(config, direction_entries=0),
        replace(config, return_stack_entries=-1),
        replace(config, direction_predictor=DirectionPredictor.BIMODAL),
    ):
        try:
            build(
                (directory / "rv64i.elf").read_bytes(),
                Tick(1),
                five_stage=True,
                pipeline=invalid,
            )
        except ConfigurationError:
            pass
        else:
            raise AssertionError(f"invalid pipeline configuration accepted: {invalid}")
    platform = am_test_platform()
    model = reference_models(platform)["five-stage"]
    machine, limit = prepare_guest(
        (ROOT / "tests/baselines/p2/microbench-test.elf").read_bytes(),
        replace(platform, cpu_period=model.period),
        five_stage=True,
        pipeline=config,
        l1=True,
        l2=model.l2,
        resources=model.resources,
        ram_latency=model.ram_latency,
        cache_latency=model.cache_latency,
        cache_sets=model.cache_sets,
        cache_line_bytes=model.cache_line_bytes,
        interconnect_capacity=model.interconnect_capacity,
        bus_bandwidth=model.bus_bandwidth,
        memory_bus_bandwidth=model.memory_bus_bandwidth,
    )
    result = machine.run(limit)
    validate(result, "microbench")
    for layers in (result.layers, *result.region_layers):
        counters = layers.cpus["cpu"].pipeline
        assert counters is not None
        for histogram in (
            counters.fetch_requests,
            counters.fetch_slots,
            counters.fetch_stale,
            counters.store_occupancy,
            counters.commit_slots,
        ):
            assert sum(histogram.values()) == counters.edges
        assert sum(counters.load_completion.buckets.values()) == counters.load_completed
        assert counters.commit_slots["retired"] == counters.stages["wb"].advanced
        assert counters.ras_errors <= counters.ras_predictions
        assert counters.store_pending_forwarded <= counters.store_forwarded
    print(
        "P5: Spike, suspension, configuration validation and counter partitions passed"
    )


if __name__ == "__main__":
    import sys

    check(Path(sys.argv[1]))
