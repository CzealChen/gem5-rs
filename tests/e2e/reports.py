import hashlib
import json
from dataclasses import replace
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from am_benchmark import ROOT, GuestBuild, ModelConfig, run_case
from check_p2_baseline import check_matrix_counts
from gem5rs import (
    Address,
    Board,
    FixedRam,
    LayerStatistics,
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
        drain: object = report["drain"]
        assert isinstance(drain, dict) and drain["complete"] is False
        error_record: object = drain["error"]
        assert isinstance(error_record, dict) and error_record["writeback_address"] == 0
        pending: object = report["unfinished_transactions"]
        assert isinstance(pending, list) and len(pending) == 1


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


if __name__ == "__main__":
    check_failure_report()
    check_budget_report()
    check_matrix_regressions_are_rejected()
