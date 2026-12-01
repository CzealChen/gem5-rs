"""Compare deterministic fields of two MicroBench acceptance reports."""

import argparse
import json
from pathlib import Path

FIELDS = (
    "workload",
    "mainargs",
    "expected_items",
    "elf_sha256",
    "devenv_lock_sha256",
    "configuration",
    "ram_latency",
    "cpu",
    "cache",
    "items",
    "final_tick",
    "stop_reason",
    "exit_code",
    "fault",
    "statistics",
    "regions",
    "console",
    "difftest",
)


def record(value: object) -> dict[str, object]:
    if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
        raise TypeError("expected a named report record")
    return dict(value)


def load_report(path: Path) -> dict[str, object]:
    value = record(json.loads(path.read_text()))
    if "platform" in value:
        snapshot = record(value["configuration"])
        if snapshot["version"] != 1:
            raise ValueError(f"{path}: unsupported configuration snapshot version")
        instances = record(snapshot["instances"])
        cpu = record(instances["cpu"])
        ram = record(instances["ram"])
        caches = {
            name: v
            for name, v in instances.items()
            if record(v)["kind"] in ("l1", "cache")
        }
        value.update(
            configuration=value["platform"],
            ram_latency=ram["latency"],
            cpu="five-stage" if cpu["five_stage"] else "blocking",
            cache=caches or None,
        )
    missing = [key for key in FIELDS if key not in value]
    if missing:
        raise ValueError(f"{path}: missing fields {missing}")
    return {key: value[key] for key in FIELDS}


def check_matrix_counts(
    label: str, report: dict[str, object], frozen: dict[str, object]
) -> None:
    expected: object = frozen[label]
    stats: object = report["statistics"]
    diff: object = report["difftest"]
    if (
        not isinstance(expected, dict)
        or not isinstance(stats, dict)
        or not isinstance(diff, dict)
    ):
        raise TypeError("expected matrix statistics records")
    actual = {
        "final_tick": report["final_tick"],
        "committed": stats["committed"],
        **{key: diff[key] for key in ("compared", "synced_m5", "synced_console")},
    }
    if actual != expected:
        raise ValueError(
            f"{label}: frozen matrix mismatch: expected {expected}, got {actual}"
        )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("actual", type=Path)
    args = parser.parse_args()
    reference = load_report(args.reference)
    actual = load_report(args.actual)
    differences = [key for key in FIELDS if actual[key] != reference[key]]
    if differences:
        raise SystemExit(f"P2 baseline mismatch in {', '.join(differences)}")
    print("P2 uncached blocking-core baseline matches")


if __name__ == "__main__":
    main()
