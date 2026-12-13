from copy import deepcopy
from dataclasses import replace

from am_benchmark import EXPECTED, ROOT, prepare_guest
from gem5rs import Tick, am_test_platform
from memory_experiments import (
    check_reference,
    reference_models,
    summarize,
    sweep_models,
)


def check_profiles() -> None:
    platform = am_test_platform()
    models = reference_models(platform)
    assert models["blocking"].period == Tick(2000)
    assert (
        models["five-stage"].period
        == models["blocking-same-frequency"].period
        == Tick(1000)
    )
    elf = (ROOT / "tests/baselines/p2/microbench-test.elf").read_bytes()
    snapshots: list[dict[str, object]] = []
    for model in models.values():
        machine, _ = prepare_guest(
            elf,
            replace(platform, cpu_period=model.period),
            five_stage=model.five_stage,
            l1=model.l1,
            l2=model.l2,
            resources=model.resources,
            cache_sets=model.cache_sets,
            cache_latency=model.cache_latency,
            ram_latency=model.ram_latency,
            interconnect_capacity=model.interconnect_capacity,
            bus_bandwidth=model.bus_bandwidth,
            memory_bus_bandwidth=model.memory_bus_bandwidth,
        )
        instances = machine.snapshot()["instances"]
        assert isinstance(instances, dict)
        snapshots.append({k: v for k, v in instances.items() if k != "cpu"})
    assert snapshots[0] == snapshots[1] == snapshots[2]
    for model in models.values():
        variants = sweep_models(model)
        assert all(v.period == model.period for v in variants.values())
        prefetch = variants["l2-next-line-prefetch"]
        assert model.l2 is not None and not model.l2.next_line_prefetch
        assert prefetch == replace(model, l2=replace(model.l2, next_line_prefetch=True))
        slower = variants["ram-latency-x2"]
        assert slower.ram_latency == model.ram_latency * 2
        assert replace(slower, ram_latency=model.ram_latency) == model
        more_mshrs = variants["l1-mshrs-x2"]
        assert more_mshrs.resources.demand_slots == model.resources.demand_slots
        assert more_mshrs.resources.mshrs == model.resources.mshrs * 2


def check_time_units_and_reference_failures() -> None:
    report: dict[str, object] = {
        "platform": {"tick_femtoseconds": 1000, "cpu_period": 2},
        "measurement": {"ticks": 200, "cycles": 100, "committed": 100},
        "roi": [
            {
                "id": i,
                "ticks": 10,
                "cycles": 5,
                "committed": 5,
                "layers": {
                    "caches": {},
                    "interconnects": {},
                    "targets": {},
                    "transactions": {},
                },
            }
            for i in range(1, len(EXPECTED) + 1)
        ],
        "layers": {
            "caches": {},
            "interconnects": {},
            "targets": {},
            "transactions": {},
        },
    }
    slow = summarize(report)
    fast_report = deepcopy(report)
    fast_report["platform"] = {"tick_femtoseconds": 1000, "cpu_period": 1}
    fast_report["measurement"] = {"ticks": 200, "cycles": 200, "committed": 100}
    fast = summarize(fast_report)
    assert slow["elapsed_fs"] == fast["elapsed_fs"] == 200000
    assert slow["frequency_hz"] * 2 == fast["frequency_hz"]
    check_reference({"case": slow}, {"case": slow})
    for changed in ({"case": fast}, {}, {"case": slow, "extra": None}):
        try:
            check_reference(changed, {"case": slow})
        except ValueError:
            pass
        else:
            raise AssertionError(
                "configuration/count changes must fail frozen acceptance"
            )


if __name__ == "__main__":
    check_profiles()
    check_time_units_and_reference_failures()
