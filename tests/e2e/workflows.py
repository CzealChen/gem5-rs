import argparse
import json
import subprocess
from pathlib import Path

from tools.linux import count, record, validate


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("case", choices=("linux", "benchmark"))
    args = parser.parse_args()
    out = Path("target/workflow-checks") / args.case
    if args.case == "linux":
        subprocess.run(["just", "linux", "--out", str(out)], check=True)
        report = record(json.loads((out / "linux.json").read_text()))
        serial = (out / "linux.serial.log").read_bytes()
        validate("linux", report, serial.decode(errors="replace"))
        console = report["console"]
        assert isinstance(console, list)
        assert serial == bytes(count(record(event)["value"]) for event in console)
        summary = record(json.loads((out / "summary.json").read_text()))
        assert summary["measurement_end"] == report["measurement_end"]
        assert not (out / "shell.json").exists()
    else:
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
