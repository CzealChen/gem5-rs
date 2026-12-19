import argparse
import json
import subprocess
from pathlib import Path


def record(value: object) -> dict[str, object]:
    if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
        raise ValueError("expected a named report record")
    return dict(value)


def count(value: object) -> int:
    if type(value) is not int or value < 0:
        raise ValueError(f"expected a counter, got {value!r}")
    return value


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("case", choices=("benchmark",))
    args = parser.parse_args()
    out = Path("target/workflow-checks") / args.case
    if args.case == "benchmark":
        path = out / "report.json"
        subprocess.run(
            [
                "just",
                "benchmark",
                "--input",
                "test",
                "--warmups",
                "0",
                "--repeats",
                "1",
                "--output",
                str(path),
            ],
            check=True,
        )
        report = record(json.loads(path.read_text()))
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
