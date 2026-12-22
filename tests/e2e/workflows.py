import argparse
import json
import subprocess
import sys
from dataclasses import asdict, replace
from pathlib import Path


def record(value: object) -> dict[str, object]:
    if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
        raise ValueError("expected a named report record")
    return dict(value)


def count(value: object) -> int:
    if type(value) is not int or value < 0:
        raise ValueError(f"expected a counter, got {value!r}")
    return value


def measure(path: Path, *options: str, build: bool = False) -> dict[str, object]:
    command = ["just", "benchmark"] if build else [sys.executable, "tools/benchmark.py"]
    subprocess.run(
        [
            *command,
            "--input",
            "test",
            "--warmups",
            "0",
            "--repeats",
            "1",
            "--output",
            str(path),
            *options,
        ],
        check=True,
    )
    return record(json.loads(path.read_text()))


def verify_core(
    report: dict[str, object], label: str, field: str, expected: dict[str, object]
) -> None:
    instances = record(record(report["configuration"])["instances"])
    cpu = record(instances["cpu"])
    assert report["label"] == label, report["label"]
    assert cpu["cycle"] == report["cpu_period_ticks"]
    assert cpu[field] == expected, cpu[field]
    assert cpu["five_stage"] == (field == "pipeline_config")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("case", choices=("benchmark",))
    args = parser.parse_args()
    out = Path("target/workflow-checks") / args.case
    if args.case == "benchmark":
        report = measure(out / "report.json", build=True)
        from gem5rs import DirectionPredictor, OutOfOrderConfig, PipelineConfig

        verify_core(
            report,
            "five-stage",
            "pipeline_config",
            asdict(PipelineConfig.performance()),
        )
        args_ooo = ("--core", "out-of-order")
        default = measure(out / "ooo.json", *args_ooo)
        reference = OutOfOrderConfig()
        verify_core(default, "out-of-order", "out_of_order", asdict(reference))
        assert reference.direction_predictor == DirectionPredictor.TOURNAMENT
        assert (reference.btb_entries, reference.return_stack_entries) == (4096, 16)
        assert (reference.direction_entries, reference.history_bits) == (8192, 13)
        minimal = measure(out / "minimal.json", "--core", "ooo-minimal")
        verify_core(
            minimal, "ooo-minimal", "out_of_order", asdict(OutOfOrderConfig.minimal())
        )
        assert reference.fetch_width == reference.commit_width == 8
        assert (reference.rob_entries, reference.issue_queue_entries) == (192, 64)
        assert (reference.multiply_latency, reference.divide_latency) == (3, 20)
        assert (reference.rename_to_iew_delay, reference.trap_latency) == (2, 13)
        blocked = measure(out / "blocking.json", "--core", "blocking")
        cpu = record(record(record(blocked["configuration"])["instances"])["cpu"])
        assert not cpu["five_stage"] and cpu.get("out_of_order") is None
        for candidate in (blocked, default, minimal):
            assert (
                record(candidate["result"])["roi_committed"]
                == record(report["result"])["roi_committed"]
            )
            assert candidate["elf_sha256"] == report["elf_sha256"]
            assert candidate["native_sha256"] == report["native_sha256"]
        custom = measure(out / "custom.json", *args_ooo, "--label", "custom")
        verify_core(custom, "custom", "out_of_order", asdict(OutOfOrderConfig()))
        for key in (
            "configuration",
            "result",
            "run_limit",
            "elf_sha256",
            "native_sha256",
            "input",
        ):
            assert default[key] == custom[key], key
        explicit = measure(
            out / "explicit.json", *args_ooo, "--fetch-depth", "3", "--btb-entries", "0"
        )
        verify_core(
            explicit,
            "out-of-order",
            "out_of_order",
            asdict(replace(OutOfOrderConfig(), fetch_depth=3, btb_entries=0)),
        )
        assert report["measured_repeats"] == 1
        assert report["warmups"] == 0
        result = record(report["result"])
        assert count(result["roi_committed"]) > 0
        assert count(result["roi_ticks"]) > 0
        assert result["stop_reason"] == "exit" and result["exit_code"] == 0
        assert count(result["final_tick"]) >= count(result["measurement_end"])
        drain = record(result["drain"])
        assert drain["end_tick"] == result["final_tick"]
        assert drain["complete"] is True and drain["error"] is None
        assert count(drain["outstanding"]) == 0
        assert count(record(report["run_limit"])["drain_events"]) > 0
    print(f"{args.case} workflow passed")


if __name__ == "__main__":
    main()
