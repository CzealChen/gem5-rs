import argparse
import gzip
import json
from dataclasses import asdict
from pathlib import Path

from am_benchmark import ROOT
from check_am_baseline import record
from gem5rs import PipelineConfig, _native


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--am", type=Path)
    parser.add_argument("--microbench", type=Path)
    args = parser.parse_args()
    archive = record(
        json.loads(
            gzip.decompress(
                (ROOT / "docs/observations/p5_balanced_2026-12-03.json.gz").read_bytes()
            )
        )
    )
    selected = record(record(archive["selection"])["pipeline"])
    actual = asdict(PipelineConfig.performance())
    for name, value in selected.items():
        assert actual[name] == value, (name, actual[name], value)
    compiled = record(json.loads(_native.performance_profile()))
    source = record(json.loads((ROOT / "configs/performance.json").read_text()))
    assert compiled == source
    assert actual == compiled["pipeline"]
    if args.am is not None and args.microbench is not None:
        am = record(json.loads(args.am.read_text()))
        bench = record(json.loads(args.microbench.read_text()))
        assert am["configuration"] == bench["configuration"]
        instances = record(record(am["configuration"])["instances"])
        assert record(instances["cpu"])["pipeline_config"] == actual
    print("Default pipeline matches the measured resource-balanced selection")


if __name__ == "__main__":
    main()
