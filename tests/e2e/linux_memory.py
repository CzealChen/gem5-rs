import argparse
import json
from copy import deepcopy
from dataclasses import asdict, replace
from pathlib import Path

from am_benchmark import ROOT, prepare_guest
from check_am_baseline import record
from gem5rs import (
    Address,
    AddressRange,
    BareMetalPlatform,
    PipelineConfig,
    am_test_platform,
)
from memory_experiments import reference_models


def memory_instances(platform: BareMetalPlatform) -> dict[str, object]:
    model = reference_models(platform)["five-stage"]
    machine, _ = prepare_guest(
        (ROOT / "tests/baselines/p2/microbench-test.elf").read_bytes(),
        replace(platform, cpu_period=model.period),
        five_stage=True,
        pipeline=PipelineConfig.performance(),
        l1=model.l1,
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
    return record(machine.snapshot()["instances"])


def check_memory(report_path: Path) -> None:
    reference = record(
        json.loads(
            (
                ROOT / "docs/observations/end_to_end_performance_2026-12-05.json"
            ).read_text()
        )
    )
    frozen = record(
        record(record(record(reference["outcomes"])["train"])["configuration"])[
            "instances"
        ]
    )
    defaults = memory_instances(am_test_platform())
    for name in ("icache", "dcache", "l2", "ram", "bus", "memory_bus"):
        assert defaults[name] == frozen[name], f"MicroBench reference changed: {name}"
    report = record(json.loads(report_path.read_text()))
    actual = record(record(report["configuration"])["instances"])
    coverage = record(record(actual["dcache"])["config"])
    start, size = coverage["start"], coverage["size_bytes"]
    assert type(start) is int and type(size) is int
    platform = replace(am_test_platform(), ram=AddressRange(Address(start), size))
    model = reference_models(platform)["five-stage"]
    expected = memory_instances(platform)
    for name in ("icache", "dcache", "l2", "ram", "memory_bus"):
        assert actual[name] == expected[name], name
    actual_bus = deepcopy(record(actual["bus"]))
    expected_bus = deepcopy(record(expected["bus"]))
    actual_ranges, expected_ranges = (
        actual_bus.pop("ranges"),
        expected_bus.pop("ranges"),
    )
    assert isinstance(actual_ranges, list) and isinstance(expected_ranges, list)
    assert actual_ranges[0] == expected_ranges[0]
    assert actual_bus == expected_bus
    assert record(actual["cpu"])["cycle"] == model.period
    assert record(actual["cpu"])["pipeline_config"] == asdict(
        PipelineConfig.performance()
    )
    assert report["ticks_per_second"] == 10**15 // platform.tick_femtoseconds
    print("Linux and AM performance memory parameters match, including time units")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("report", type=Path)
    check_memory(parser.parse_args().report)
