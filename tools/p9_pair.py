from __future__ import annotations

import argparse
import gzip
import json
import re
from configparser import ConfigParser
from dataclasses import asdict
from hashlib import sha256
from pathlib import Path
from struct import pack

from am_benchmark import ROOT, prepare_guest, validate, validate_microbench
from gem5rs import OutOfOrderConfig, Tick, _native, am_test_platform
from reference.frozen_microbench import reference_input

ARCHIVE_SHA = "a15bfd42f1db69d574742670a2be9ea65fd1c712fa8b543d50f5a365720882a2"


def main() -> None:
    elf, digest, count = reference_input(ROOT, "test")
    archive = (ROOT / "docs/observations/p7-ooo.json.gz").read_bytes()
    if sha256(archive).hexdigest() != ARCHIVE_SHA:
        raise ValueError("unexpected P7 archive")
    data: object = json.loads(gzip.decompress(archive))
    if not isinstance(data, dict):
        raise TypeError("invalid P7 archive")
    official = data["gem5"]["test"]
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--reference", type=Path, help="Linux am_core.py o3 50 --input test output"
    )
    directory = parser.parse_args().reference
    raw = official["raw"]
    identity = {
        "gem5_binary_sha256": official["binary_sha256"],
        "gem5_revision": official["source_revision"],
        "reference": "archive",
    }
    if directory is not None:
        expected = ConfigParser(interpolation=None)
        expected.read_string(raw["config.ini"])
        raw = {
            name: (directory / name).read_text()
            for name in ("config.ini", "log", "stats.txt", "system.uart.device")
        }
        actual = ConfigParser(interpolation=None)
        actual.read_string(raw["config.ini"])
        if set(actual.sections()) != set(expected.sections()):
            raise ValueError("gem5 configuration sections mismatch")
        for section in expected.sections():
            for key in expected[section].keys() | actual[section].keys():
                if (section, key) != ("system.workload", "bootloader") and expected[
                    section
                ].get(key) != actual[section].get(key):
                    raise ValueError(f"gem5 configuration mismatch: {section}.{key}")
        identity = {
            "reference": str(directory),
            "gem5_config_sha256": sha256(raw["config.ini"].encode()).hexdigest(),
            "gem5_stats_sha256": sha256(raw["stats.txt"].encode()).hexdigest(),
        }
    if f"AM_ELF {digest}" not in raw["log"].splitlines():
        raise ValueError("gem5 ELF mismatch")
    validate_microbench(raw["system.uart.device"], tuple(range(1, count + 1)))
    config = ConfigParser(interpolation=None)
    config.read_string(raw["config.ini"])
    cpu = config["system.cpu"]
    core = OutOfOrderConfig(fetch_buffer_bytes=int(cpu["fetchBufferSize"]))
    for key, value in asdict(core).items():
        name = {
            "rob_entries": "numROBEntries",
            "physical_registers": "numPhysIntRegs",
            "load_queue_entries": "LQEntries",
            "store_queue_entries": "SQEntries",
            "fetch_queue_entries": "fetchQueueSize",
            "lfst_entries": "LFSTSize",
            "ssit_entries": "SSITSize",
        }.get(key, key.replace("_", ""))
        if name in cpu and cpu[name] != ("NullOpt" if value is None else str(value)):
            raise ValueError(f"O3 parameter mismatch: {key}")
    for section, field, parameter in [
        ("instQueues", "numEntries", core.issue_queue_entries),
        ("branchPred.ras", "numEntries", core.return_stack_entries),
        ("branchPred.btb", "numEntries", core.btb_entries),
        (
            "branchPred.conditionalBranchPred",
            "globalPredictorSize",
            core.direction_entries,
        ),
        (
            "branchPred.conditionalBranchPred",
            "type",
            core.direction_predictor.value + "BP",
        ),
    ]:
        if config["system.cpu." + section][field].lower() != str(parameter).lower():
            raise ValueError(f"O3 parameter mismatch: {section}.{field}")
    sections = raw["stats.txt"].split("Begin Simulation Statistics")[1 : 2 * count + 1]
    counters = {
        "ticks": "simTicks",
        "committed": "simInsts",
        "icache": "system.i.demandMisses::total",
        "dcache": "system.d.demandMisses::total",
    }
    snapshots = [
        {
            parts[0]: int(parts[1])
            for line in section.splitlines()
            if (parts := line.split()) and parts[0] in counters.values()
        }
        for section in sections
    ]
    marks = [line for line in raw["log"].splitlines() if line.startswith("MARK ")]
    if (
        "gem5 version 26.0.0.0" not in raw["log"].splitlines()
        or len(marks) != 2 * count + 1
        or not re.fullmatch(r"MARK m5_exit instruction encountered 0 [0-9]+", marks[-1])
    ):
        raise ValueError("missing gem5 version or successful exit")
    for i, (mark, snapshot) in enumerate(zip(marks[:-1], snapshots, strict=True)):
        edge = "workend" if i % 2 else "workbegin"
        if mark != f"MARK {edge} {i // 2 + 1} {snapshot['simTicks']}" or any(
            snapshot[field] < (snapshots[i - 1][field] if i else 0)
            for field in counters.values()
        ):
            raise ValueError(f"invalid gem5 snapshot {i}")
    platform = am_test_platform()
    line = config.getint("system", "cache_line_size")
    machine, limit = prepare_guest(
        elf.read_bytes(),
        platform,
        out_of_order=core,
        l1=True,
        cache_sets=config.getint("system.i", "size") // line,
        cache_line_bytes=line,
        cache_latency=platform.cpu_period,
        ram_latency=Tick(config.getint("system.mem", "latency")),
        trace=True,
    )
    result = machine.run(limit)
    validate(result, "microbench")
    symbols = {
        name: int(address, 16)
        for address, _, name in (
            line.split()
            for line in data["symbols"].splitlines()
            if line.endswith((" m5_work_begin", " m5_work_end"))
        )
    }
    commits = iter(result.commits)
    rows = []
    for region, layers, start, stop, baseline in zip(
        result.regions,
        result.region_layers,
        snapshots[::2],
        snapshots[1::2],
        data["traces"]["gem5-o3"]["roi_hashes"],
        strict=True,
    ):
        next(c for c in commits if c.pc == symbols["m5_work_begin"])
        signature = sha256()
        for _ in range(region.committed):
            c = next(commits)
            signature.update(pack("<QI", c.pc, c.instruction))
        if next(commits).pc != symbols["m5_work_end"]:
            raise ValueError(f"retirement boundary mismatch at ROI {region.id}")
        gem5 = {key: stop[field] - start[field] for key, field in counters.items()}
        gem5["committed"] -= 1
        rust = {
            "ticks": region.end_tick - region.begin_tick,
            "committed": region.committed,
            "icache": layers.caches["icache"].misses,
            "dcache": layers.caches["dcache"].misses,
        }
        rows.append(
            {
                "id": region.id,
                "rust": rust,
                "gem5": gem5,
                "rust_sha256": signature.hexdigest(),
                "local_p7_sha256": baseline,
            }
        )
    report: dict[str, object] = {
        "elf_sha256": digest,
        "binding_sha256": sha256(Path(_native.__file__).read_bytes()).hexdigest(),
        "archive_sha256": ARCHIVE_SHA,
        **identity,
        "core": asdict(core),
        "regions": rows,
    }
    for side in ("rust", "gem5"):
        report[side] = {key: sum(row[side][key] for row in rows) for key in counters}
    report["first_count_difference"] = next(
        (
            row["id"]
            for row in rows
            if row["rust"]["committed"] != row["gem5"]["committed"]
        ),
        None,
    )
    report["first_resource_difference"] = next(
        (
            row["id"]
            for row in rows
            if any(row["rust"][key] != row["gem5"][key] for key in ("icache", "dcache"))
        ),
        None,
    )
    report["first_local_hash_difference"] = next(
        (row["id"] for row in rows if row["rust_sha256"] != row["local_p7_sha256"]),
        None,
    )
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
