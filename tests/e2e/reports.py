import hashlib
import json
from dataclasses import replace
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from am_benchmark import (
    REFERENCE_MEMORY,
    ROOT,
    GuestBuild,
    ModelConfig,
    cases,
    layer_report,
    prepare_guest,
    run_case,
    validate,
)
from check_am_baseline import check_matrix_counts
from gem5rs import (
    Address,
    ArrayPorts,
    Bandwidth,
    Board,
    Cache,
    FixedRam,
    LayerStatistics,
    RamulatorRam,
    Read,
    Region,
    RunFailure,
    RunLimit,
    StopReason,
    Tick,
    Traffic,
    am_test_platform,
)


def check_failure_report() -> None:
    board = Board()
    source = board.add(Traffic([Read(Tick(0), Address(0), 1)]))
    ram = board.add(FixedRam(64, Tick(10), 1))
    board.connect(source.requests, ram.input)
    machine = board.build()
    partial = machine.run(RunLimit(events=100, ticks=Tick(2), trace=False))
    assert partial.transactions[0].accepted_at == 0
    result = replace(
        partial,
        stop_reason=StopReason.EXIT,
        exit_code=0,
        measurement_end=Tick(1),
        regions=(Region(1, Tick(0), Tick(1), 1),),
        region_layers=(LayerStatistics(),),
        failure=RunFailure("data", 0, 0, Address(32), Address(0), "writeback failed"),
    )
    fixture = ROOT / "tests/baselines/p2/rv64i.elf"
    build = GuestBuild(
        fixture, "fixture", "fixture", hashlib.sha256(fixture.read_bytes()).hexdigest()
    )
    with TemporaryDirectory() as directory:
        destination = Path(directory) / "failure.json"
        with patch.object(type(machine), "run", return_value=result):
            try:
                run_case(
                    build,
                    am_test_platform(),
                    "hello",
                    "test",
                    ModelConfig(False, False, Tick(1000), Tick(1000), Tick(1), 32),
                    None,
                    destination,
                    False,
                )
            except ValueError as error:
                assert str(error) == "writeback failed"
            else:
                raise AssertionError("failed drain must fail CLI validation")
        report: object = json.loads(destination.read_text())
        assert isinstance(report, dict)
        assert report["passed"] is False and report["stop_reason"] == "exit"
        assert report["exit_code"] == 0 and report["measurement"] is not None
        roi: object = report["roi"]
        assert isinstance(roi, list) and len(roi) == 1
        layers: object = report["layers"]
        assert isinstance(layers, dict) and "drams" not in layers
        row: object = roi[0]
        assert isinstance(row, dict)
        roi_layers: object = row["layers"]
        assert isinstance(roi_layers, dict) and "drams" not in roi_layers
        drain: object = report["drain"]
        assert isinstance(drain, dict) and drain["complete"] is False
        error_record: object = drain["error"]
        assert isinstance(error_record, dict) and error_record["writeback_address"] == 0
        pending: object = report["unfinished_transactions"]
        assert isinstance(pending, list) and len(pending) == 1


def check_dram_report() -> None:
    board = Board()
    source = board.add(Traffic([Read(Tick(0), Address(0), 128)]))
    dram = board.add(RamulatorRam(4096, 1_000_000_000_000), name="dram")
    board.connect(source.requests, dram.input)
    run = board.build().run(RunLimit(events=1000))
    assert run.drain_complete
    counts = layer_report(run.layers)["drams"]
    assert isinstance(counts, dict)
    stats: object = counts["dram.input"]
    assert isinstance(stats, dict)
    assert stats["read_bursts"] == stats["completed_bursts"] == 2


def check_budget_report() -> None:
    fixture = ROOT / "tests/baselines/p2/rv64i.elf"
    build = GuestBuild(
        fixture, "fixture", "fixture", hashlib.sha256(fixture.read_bytes()).hexdigest()
    )
    for platform, reason in (
        (replace(am_test_platform(), tick_budget=Tick(2)), "tick_limit"),
        (replace(am_test_platform(), event_budget=3), "event_limit"),
    ):
        with TemporaryDirectory() as directory:
            destination = Path(directory) / "budget.json"
            try:
                run_case(
                    build,
                    platform,
                    "hello",
                    "test",
                    ModelConfig(False, False, Tick(1000), Tick(1000), Tick(1), 32),
                    None,
                    destination,
                    False,
                )
            except ValueError:
                pass
            else:
                raise AssertionError("budget exhaustion must fail benchmark validation")
            payload: object = json.loads(destination.read_text())
            assert isinstance(payload, dict)
            assert payload["stop_reason"] == reason and payload["passed"] is False
            pending: object = payload["unfinished_transactions"]
            assert isinstance(pending, list) and len(pending) == 1
            request: object = pending[0]
            assert isinstance(request, dict)
            assert request["state"] == "accepted" and request["accepted_at"] == 0
            assert request["completed_at"] is None and request["id"] == 0


def check_matrix_regressions_are_rejected() -> None:
    frozen: object = json.loads((ROOT / "tests/baselines/p2/matrix.json").read_text())
    assert isinstance(frozen, dict)
    for label, raw in frozen.items():
        assert isinstance(label, str) and isinstance(raw, dict)
        report: dict[str, object] = {
            "final_tick": raw["final_tick"],
            "statistics": {"committed": raw["committed"]},
            "difftest": {
                key: raw[key] for key in ("compared", "synced_m5", "synced_console")
            },
        }
        check_matrix_counts(label, report, frozen)
        for field in raw:
            changed = {
                **report,
                "statistics": {"committed": raw["committed"]},
                "difftest": {
                    key: raw[key] for key in ("compared", "synced_m5", "synced_console")
                },
            }
            if field == "final_tick":
                changed[field] = raw[field] + 1
            elif field == "committed":
                stats = changed["statistics"]
                assert isinstance(stats, dict)
                stats[field] = raw[field] + 1
            else:
                diff = changed["difftest"]
                assert isinstance(diff, dict)
                diff[field] = raw[field] + 1
            try:
                check_matrix_counts(label, changed, frozen)
            except ValueError:
                pass
            else:
                raise AssertionError(f"missed {label}/{field} regression")


def check_am_shared_l2() -> None:
    platform = am_test_platform()
    elf = (ROOT / "tests/baselines/p2/microbench-test.elf").read_bytes()
    for five_stage, capacity in [(False, None), (True, 2)]:
        machine, limit = prepare_guest(
            elf,
            platform,
            l1=True,
            five_stage=five_stage,
            interconnect_capacity=capacity,
            bus_bandwidth=Bandwidth(16, Tick(2)),
            memory_bus_bandwidth=Bandwidth(8, Tick(3)) if capacity else None,
            resources=replace(
                REFERENCE_MEMORY,
                ram_capacity=4,
                ram_bandwidth=Bandwidth(8, Tick(3)),
                tag_ports=ArrayPorts(1, Tick(2)),
                data_ports=ArrayPorts(1, Tick(2)),
                data_latency=Tick(1),
            ),
            l2=Cache(
                platform.ram,
                sets=128,
                ways=2,
                lookup_latency=Tick(3),
                tag_ports=ArrayPorts(1, Tick(3)),
                data_ports=ArrayPorts(1, Tick(3)),
                data_latency=Tick(2),
                demand_slots=4,
                mshrs=2,
                targets_per_mshr=2,
                writeback_slots=2,
            ),
        )
        instances = machine.snapshot()["instances"]
        assert isinstance(instances, dict)
        shared = instances["l2"]
        assert isinstance(shared, dict) and shared["capacity_bytes"] == 8192
        run = machine.run(replace(limit, trace=False))
        assert len(validate(run, "microbench")) == 10
        assert run.drain_complete and run.difftest is None
        assert run.caches["l2"].misses > 0 and run.caches["l2"].hits > 0
        assert run.caches["l2"].bypasses == 0
        assert run.caches["l2"].data_accesses > 0
        config = shared["config"]
        assert isinstance(config, dict)
        assert config["data_latency"] == 2
        assert config["tag_ports"] == {"ports": 1, "issue_interval": 3}
        assert run.caches["dcache"].bypasses > 0


def check_cpu_frequency_selection() -> None:
    base = ModelConfig(False, True, Tick(2000), Tick(50000), Tick(1000), 512)
    for override in (None, Tick(1000)):
        variants = cases(base, True, False, period_override=override)
        for variant in variants.values():
            assert variant.period == (
                override
                if override is not None
                else Tick(1000 if variant.five_stage else 2000)
            )
            assert variant.ram_latency == base.ram_latency
            assert variant.cache_latency == base.cache_latency
            assert variant.resources == base.resources
    assert cases(base, False, False)["baseline"].period == Tick(2000)


if __name__ == "__main__":
    check_failure_report()
    check_dram_report()
    check_budget_report()
    check_matrix_regressions_are_rejected()
    check_am_shared_l2()

    check_cpu_frequency_selection()
