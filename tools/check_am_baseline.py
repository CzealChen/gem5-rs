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


def am_baseline(root: Path, name: str) -> dict[str, object]:
    baselines = record(json.loads((root / "tests/baselines/am.json").read_text()))
    return record(baselines[name])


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


def spike_evidence(value: object) -> tuple[int, dict[str, object]]:
    evidence = record(value)
    version = evidence.pop("protocol_version", None)
    if type(version) is not int or version not in (2, 3, 4, 5, 6, 7):
        raise ValueError(f"unsupported AM Spike report protocol: {version!r}")
    return version, evidence


def compare_reports(reference: dict[str, object], actual: dict[str, object]) -> str:
    reference_version, expected = spike_evidence(reference["difftest"])
    actual_version, observed = spike_evidence(actual["difftest"])
    identity = f"Spike report protocols: reference v{reference_version}, actual v{actual_version}"
    differences = [
        key for key in FIELDS if key != "difftest" and actual[key] != reference[key]
    ]
    differences.extend(
        f"difftest.{key}"
        for key in sorted(expected.keys() | observed.keys())
        if key not in expected or key not in observed or expected[key] != observed[key]
    )
    if differences:
        raise ValueError(
            f"AM baseline mismatch in {', '.join(differences)} ({identity})"
        )
    return identity


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("actual", type=Path)
    args = parser.parse_args()
    reference = load_report(args.reference)
    actual = load_report(args.actual)
    try:
        identity = compare_reports(reference, actual)
    except ValueError as error:
        raise SystemExit(str(error)) from error
    print(f"AM uncached blocking-core baseline matches ({identity})")


if __name__ == "__main__":
    main()
