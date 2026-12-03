from __future__ import annotations

import argparse
import json
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import asdict, dataclass, replace
from hashlib import sha256
from itertools import product
from pathlib import Path

import gem5rs._native as native
from am_benchmark import ROOT
from check_p2_baseline import record
from gem5rs import PipelineConfig


@dataclass(frozen=True)
class Measurement:
    config: PipelineConfig
    ticks: int
    artifact: Path

    def order(self) -> tuple[int, int, str]:
        counts = (
            self.config.fetch_depth
            + (self.config.fetch_buffer_entries or self.config.fetch_depth)
            + self.config.store_capacity
            + self.config.btb_entries
            + self.config.direction_entries
            + self.config.return_stack_entries
        )
        return self.ticks, counts, json.dumps(asdict(self.config), sort_keys=True)


class Search:
    def __init__(self, directory: Path, workers: int) -> None:
        self.harness = Path(__file__).read_text()
        self.directory = directory
        self.workers = workers
        self.elf = ROOT / "tests/baselines/p5/microbench-train.elf"
        self.elf_hash = sha256(self.elf.read_bytes()).hexdigest()
        self.native_hash = sha256(Path(native.__file__).read_bytes()).hexdigest()
        reference = record(
            json.loads(
                (ROOT / "docs/observations/p5_train_2026-12-03.json").read_text()
            )
        )
        self.seeds = record(reference["runs"])
        baseline = record(self.seeds["p4"])
        if baseline["input"] != "train" or baseline["elf_sha256"] != self.elf_hash:
            raise ValueError("P4 baseline does not describe the frozen train ELF")
        self.baseline = self.work(record(baseline["result"]))
        self.machine = record(baseline["configuration"])
        self.measurements: dict[PipelineConfig, Measurement] = {}
        self.stages: list[dict[str, object]] = []
        self.directory.mkdir(parents=True, exist_ok=True)

    @staticmethod
    def work(result: dict[str, object]) -> list[int]:
        regions = result["regions"]
        if not isinstance(regions, list):
            raise TypeError("regions must be a list")
        work: list[int] = []
        for region in regions:
            committed = record(region)["committed"]
            if not isinstance(committed, int) or isinstance(committed, bool):
                raise TypeError("committed must be an integer")
            work.append(committed)
        return work

    @staticmethod
    def hardware(configuration: dict[str, object]) -> dict[str, object]:
        normalized = dict(configuration)
        instances = record(normalized["instances"])
        cpu = record(instances["cpu"])
        cpu.pop("pipeline_config", None)
        instances["cpu"] = cpu
        normalized["instances"] = instances
        return normalized

    def validate(self, raw: dict[str, object], config: PipelineConfig) -> int:
        if (
            raw["input"] != "train"
            or raw["elf_sha256"] != self.elf_hash
            or raw["native_sha256"] != self.native_hash
        ):
            raise ValueError("measurement input or native identity differs")
        result = record(raw["result"])
        if self.work(result) != self.baseline:
            raise ValueError("ROI work changed")
        machine = record(raw["configuration"])
        instances = record(machine["instances"])
        cpu = record(instances["cpu"])
        if cpu["pipeline_config"] != asdict(config):
            raise ValueError("effective pipeline differs from requested configuration")
        if self.hardware(machine) != self.hardware(self.machine):
            raise ValueError("non-pipeline configuration changed")
        ticks = result["roi_ticks"]
        if not isinstance(ticks, int) or isinstance(ticks, bool) or ticks <= 0:
            raise ValueError("ROI ticks must be positive")
        return ticks

    def measure(self, config: PipelineConfig) -> Measurement:
        identity = json.dumps(
            [self.native_hash, self.elf_hash, asdict(config)], sort_keys=True
        )
        key = sha256(identity.encode()).hexdigest()[:16]
        artifact = self.directory / f"{key}.json"
        if not artifact.exists():
            for value in self.seeds.values():
                seed = record(value)
                if seed["native_sha256"] != self.native_hash:
                    continue
                machine = record(seed["configuration"])
                cpu = record(record(machine["instances"])["cpu"])
                if cpu["pipeline_config"] == asdict(config):
                    self.validate(seed, config)
                    artifact.write_text(json.dumps(seed, indent=2) + "\n")
                    break
        if not artifact.exists():
            command = [
                sys.executable,
                str(ROOT / "tools/p5_experiments.py"),
                "--input",
                "train",
                "--elf",
                str(self.elf),
                "--output",
                str(artifact),
                "--label",
                key,
                "--warmups",
                "0",
                "--repeats",
                "1",
                "--fetch-depth",
                str(config.fetch_depth),
                "--fetch-buffer-entries",
                str(config.fetch_buffer_entries),
                "--store-capacity",
                str(config.store_capacity),
                "--btb-entries",
                str(config.btb_entries),
                "--direction-entries",
                str(config.direction_entries),
                "--history-bits",
                str(config.history_bits),
                "--return-stack-entries",
                str(config.return_stack_entries),
            ]
            with artifact.with_suffix(".log").open("w") as log:
                subprocess.run(
                    command, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT, check=True
                )
        raw = record(json.loads(artifact.read_text()))
        return Measurement(config, self.validate(raw, config), artifact)

    def checkpoint(self) -> None:
        ordered = sorted(self.measurements.values(), key=Measurement.order)
        manifest = {
            "input": "train",
            "elf_sha256": self.elf_hash,
            "native_sha256": self.native_hash,
            "workers": self.workers,
            "stages": self.stages,
            "completed": len(ordered),
            "results": [
                {
                    "pipeline": asdict(m.config),
                    "roi_ticks": m.ticks,
                    "artifact": str(m.artifact),
                }
                for m in ordered
            ],
            "harness": self.harness,
        }
        temporary = self.directory / "manifest.tmp"
        temporary.write_text(json.dumps(manifest, indent=2) + "\n")
        temporary.replace(self.directory / "manifest.json")

    def evaluate(self, configs: list[PipelineConfig], name: str) -> list[Measurement]:
        unique = list(dict.fromkeys(configs))
        missing = [config for config in unique if config not in self.measurements]
        self.stages.append({"name": name, "candidates": [asdict(c) for c in unique]})
        self.checkpoint()
        print(f"stage={name} candidates={len(unique)} new={len(missing)}", flush=True)
        with ThreadPoolExecutor(max_workers=self.workers) as executor:
            pending = {executor.submit(self.measure, c): c for c in missing}
            for future in as_completed(pending):
                measurement = future.result()
                self.measurements[measurement.config] = measurement
                self.checkpoint()
                ordered = sorted(self.measurements.values(), key=Measurement.order)
                print(
                    f"stage={name} completed={len(ordered)} roi={measurement.ticks} "
                    f"best={ordered[0].ticks} config={asdict(measurement.config)}",
                    flush=True,
                )
        return sorted((self.measurements[c] for c in unique), key=Measurement.order)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--output", type=Path, default=ROOT / "target/am-results/p5-search"
    )
    parser.add_argument("--workers", type=int, default=6)
    args = parser.parse_args()
    if args.workers < 1:
        parser.error("workers must be positive")
    search = Search(args.output.resolve(), args.workers)
    base = PipelineConfig(
        fetch_depth=4,
        fetch_buffer_entries=1,
        store_capacity=4,
        btb_entries=256,
        direction_entries=1024,
        history_bits=8,
        return_stack_entries=16,
    )
    fronts = [
        replace(base, fetch_depth=r, fetch_buffer_entries=b)
        for r, b in product((1, 2, 4, 8), (1, 2, 4))
    ]
    stores = [replace(base, store_capacity=s) for s in (0, 1, 2, 4, 8, 16, 32)]
    search.evaluate(fronts + stores, "resources")
    best_fronts = sorted(
        (search.measurements[c] for c in fronts), key=Measurement.order
    )[:3]
    best_stores = sorted(
        (search.measurements[c] for c in stores), key=Measurement.order
    )[:3]
    resources = search.evaluate(
        [
            replace(f.config, store_capacity=s.config.store_capacity)
            for f, s in product(best_fronts, best_stores)
        ],
        "resource-interactions",
    )
    base = resources[0].config
    btbs = [
        replace(base, btb_entries=b) for b in (16, 32, 64, 128, 256, 512, 1024, 2048)
    ]
    stacks = [replace(base, return_stack_entries=r) for r in (0, 4, 8, 16, 32, 64)]
    directions = [replace(base, direction_entries=0, history_bits=0)] + [
        replace(base, direction_entries=d, history_bits=h)
        for d, h in product((64, 256, 1024, 4096), (0, 2, 4, 8, 12))
    ]
    search.evaluate(btbs + stacks + directions, "prediction")
    top_btbs = sorted((search.measurements[c] for c in btbs), key=Measurement.order)[:2]
    top_stacks = sorted(
        (search.measurements[c] for c in stacks), key=Measurement.order
    )[:2]
    top_directions = sorted(
        (search.measurements[c] for c in directions), key=Measurement.order
    )[:3]
    predictors = search.evaluate(
        [
            replace(
                base,
                btb_entries=b.config.btb_entries,
                return_stack_entries=r.config.return_stack_entries,
                direction_entries=d.config.direction_entries,
                history_bits=d.config.history_bits,
            )
            for b, r, d in product(top_btbs, top_stacks, top_directions)
        ],
        "prediction-interactions",
    )
    best = predictors[0].config
    final = search.evaluate(
        [
            replace(
                best,
                fetch_depth=f.config.fetch_depth,
                fetch_buffer_entries=f.config.fetch_buffer_entries,
                store_capacity=s.config.store_capacity,
            )
            for f, s in product(best_fronts, best_stores)
        ]
        + [
            replace(best, btb_entries=4096),
            replace(best, direction_entries=16384, history_bits=16),
        ],
        "final-interactions",
    )
    winner = min(search.measurements.values(), key=Measurement.order)
    replay = search.directory / "winner-replay.json"
    original = record(json.loads(winner.artifact.read_text()))
    command = [
        sys.executable,
        str(ROOT / "tools/p5_experiments.py"),
        "--elf",
        str(search.elf),
        "--input",
        "train",
        "--output",
        str(replay),
        "--warmups",
        "0",
        "--repeats",
        "2",
    ]
    for name, value in asdict(winner.config).items():
        if name == "suspend_idle":
            if value:
                command.append("--suspend-idle")
        else:
            command.extend(["--" + name.replace("_", "-"), str(value)])
    reusable = False
    if replay.exists():
        previous = record(json.loads(replay.read_text()))
        previous_cpu = record(
            record(record(previous["configuration"])["instances"])["cpu"]
        )
        repetitions = previous.get("measured_repeats", 0)
        reusable = (
            previous.get("native_sha256") == search.native_hash
            and previous.get("elf_sha256") == search.elf_hash
            and previous_cpu["pipeline_config"] == asdict(winner.config)
            and isinstance(repetitions, int)
            and repetitions >= 2
            and previous.get("result") == original["result"]
        )
    if not reusable:
        subprocess.run(command, check=True, cwd=ROOT)
    repeated = record(json.loads(replay.read_text()))
    search.validate(repeated, winner.config)
    if repeated["result"] != original["result"]:
        raise ValueError("winner changed on replay")
    print(
        f"winner={asdict(winner.config)} roi={winner.ticks} final_candidates={len(final)} replay=passed",
        flush=True,
    )


if __name__ == "__main__":
    main()
