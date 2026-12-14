"""Check the installed CLI's four frozen MicroBench runs and one-factor sweep."""

import json
import subprocess
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from am import main as check_compiled_guests
from am_benchmark import ROOT, ModelConfig, cases, interval
from check_am_baseline import (
    am_baseline,
    check_matrix_counts,
    compare_reports,
    load_report,
    record,
)
from frozen_am import check as check_frozen_guest
from gem5rs import Tick


def read(path: Path) -> dict[str, object]:
    payload: object = json.loads(path.read_text())
    return record(payload)


def integer(value: object) -> int:
    if type(value) is not int:
        raise TypeError("expected an integer")
    return value


def execute(destination: Path, options: list[str]) -> dict[str, Path]:
    subprocess.run(
        [
            sys.executable,
            str(Path(__file__).with_name("am_benchmark.py")),
            "--profile",
            "reference",
            *options,
            "--output",
            str(destination),
        ],
        check=True,
    )
    reports = record(read(destination)["reports"])
    paths: dict[str, Path] = {}
    for key, value in reports.items():
        if not isinstance(value, str):
            raise TypeError("expected a report path")
        paths[key] = destination.parent / value
    return paths


def check_matrix(destination: Path) -> None:
    fixture = ROOT / "tests/baselines/p2/microbench-test.elf"
    baseline = load_report(fixture.with_suffix(".json"))
    frozen_counts = am_baseline(ROOT, "matrix")
    regions = baseline["regions"]
    assert isinstance(regions, list) and len(regions) == 10
    budgets = {
        "event_budget": 16_000_000,
        "tick_budget": 5_000_000_000,
        "instruction_budget": 2_000_000,
    }
    paths = execute(
        destination,
        [
            "--elf",
            str(fixture),
            "--cpu-period",
            "1000",
            "--ram-latency",
            "1000",
            "--cache-latency",
            "1",
            "--cache-sets",
            "32",
            "--cache-line-bytes",
            "32",
            "--matrix",
            "--difftest",
            *[
                v
                for k, n in budgets.items()
                for v in ("--" + k.replace("_", "-"), str(n))
            ],
        ],
    )
    assert set(paths) == {
        "blocking-none",
        "blocking-l1",
        "five-stage-none",
        "five-stage-l1",
    }
    for label, path in paths.items():
        run = read(path)
        check_matrix_counts(label, run, frozen_counts)
        assert (
            run["elf_sha256"] == baseline["elf_sha256"]
            and run["items"] == baseline["items"]
        )
        assert (
            run["passed"] is True
            and run["stop_reason"] == "exit"
            and run["exit_code"] == 0
        )
        assert record(run["drain"])["complete"] is True
        stats = record(run["statistics"])
        diff = record(run["difftest"])
        assert diff["passed"] is True and diff["bounded"] is False
        assert (
            sum(integer(diff[k]) for k in ("compared", "synced_m5", "synced_console"))
            == stats["committed"]
        )
        config = record(run["platform"])
        assert all(config[k] == n for k, n in budgets.items())
        roi = run["roi"]
        assert isinstance(roi, list)
        for index, (raw, frozen) in enumerate(zip(roi, regions, strict=True), 1):
            region = record(raw)
            original = record(frozen)
            assert region["id"] == original["id"] == index
            assert region["committed"] == original["committed"], (label, index)
            expected = interval(
                integer(region["begin_tick"]),
                integer(region["end_tick"]),
                integer(region["committed"]),
                Tick(integer(config["cpu_period"])),
            )
            assert all(region[k] == v for k, v in expected.items())
            layers = record(region["layers"])
            assert "cpu" in record(layers["cpus"]) and "bus" in record(
                layers["interconnects"]
            )
            assert "ram.input" in record(layers["targets"])
            assert set(record(layers["caches"])) == (
                {"icache", "dcache"} if label.endswith("-l1") else set()
            )
        if label == "blocking-none":
            report = load_report(path)
            report["configuration"] = {**config, **dict.fromkeys(budgets)}
            print(compare_reports(baseline, report), flush=True)


def check_sweep(destination: Path) -> None:
    paths = execute(
        destination,
        [
            "--workload",
            "hello",
            "--cpu",
            "five-stage",
            "--cache",
            "l1",
            "--cache-line-bytes",
            "64",
            "--cache-ways",
            "2",
            "--cache-demand-slots",
            "3",
            "--cache-mshrs",
            "2",
            "--cache-targets-per-mshr",
            "2",
            "--cache-writeback-slots",
            "2",
            "--ram-capacity",
            "2",
            "--ram-issue-interval",
            "3",
            "--sweep",
            "--instruction-budget",
            "200000",
            "--event-budget",
            "2000000",
            "--tick-budget",
            "1000000000",
        ],
    )
    variants = cases(
        ModelConfig(True, True, Tick(1000), Tick(1000), Tick(1), 32), False, True
    )
    assert set(paths) == set(variants)
    baseline = read(paths["baseline"])
    for name, model in variants.items():
        report = read(paths[name])
        instances = record(record(report["configuration"])["instances"])
        cache = record(record(instances["dcache"])["config"])
        assert cache["line_bytes"] == 64
        assert record(instances["dcache"])["capacity_bytes"] == 128 * model.cache_sets
        assert [
            cache[k]
            for k in (
                "ways",
                "demand_slots",
                "mshrs",
                "targets_per_mshr",
                "writeback_slots",
            )
        ] == [2, 3, 2, 2, 2]
        assert (
            record(instances["ram"])["capacity"] == 2
            and record(instances["ram"])["issue_interval"] == 3
        )
        assert (
            report["elf_sha256"] == baseline["elf_sha256"]
            and report["items"] == baseline["items"]
        )
        assert (
            report["passed"] is True and record(instances["cpu"])["five_stage"] is True
        )
        assert (
            record(instances["cpu"])["cycle"],
            record(instances["ram"])["latency"],
            cache["lookup_latency"],
            cache["sets"],
        ) == (model.period, model.ram_latency, model.cache_latency, model.cache_sets)
        assert sum(
            a != b
            for a, b in zip(
                (
                    model.period,
                    model.ram_latency,
                    model.cache_latency,
                    model.cache_sets,
                ),
                (1000, 1000, 1, 32),
                strict=True,
            )
        ) == int(name != "baseline")
    assert interval(0, 0, 0, Tick(10))["ipc"] is None
    assert interval(0, 10, 0, Tick(10))["cpi"] is None


def check_spike_protocol_evidence() -> None:
    frozen = load_report(ROOT / "tests/baselines/p2/microbench-test.json")
    version = int((ROOT / "tools/spike/protocol-version").read_text())
    difftest = {**record(frozen["difftest"]), "protocol_version": version}
    actual = {**frozen, "difftest": difftest}
    assert (
        compare_reports(frozen, actual)
        == f"Spike report protocols: reference v2, actual v{version}"
    )
    changes: dict[str, object] = {
        "protocol_version": 99,
        "reference_commit": "different",
        "compared": integer(difftest["compared"]) - 1,
        "passed": False,
    }
    for field, changed in changes.items():
        try:
            compare_reports(
                frozen, {**actual, "difftest": {**difftest, field: changed}}
            )
        except ValueError as error:
            assert ("protocol" if field == "protocol_version" else field) in str(error)
        else:
            raise AssertionError(f"baseline accepted changed {field}")


def check_suite() -> None:
    check_spike_protocol_evidence()
    out = ROOT / "target/am-results/m5"
    # The four frozen jobs only read guest artifacts. The compiled-guest suite
    # owns the build directory until it finishes, then the sweep can reuse it.
    with ProcessPoolExecutor(max_workers=5) as pool:
        jobs = [
            pool.submit(check_compiled_guests),
            pool.submit(check_frozen_guest, "yield-os", "yield-os", 3_000_000),
            pool.submit(check_frozen_guest, "thread-os", "thread-os", 6_000_000),
            pool.submit(check_frozen_guest, "microbench", "microbench-test", None),
            pool.submit(check_matrix, out / "matrix.json"),
        ]
        for job in jobs:
            job.result()
    check_sweep(out / "sweep.json")


if __name__ == "__main__":
    check_suite()
