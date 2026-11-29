"""Replay M0 guest bytes, including binaries whose compiler embedded build paths."""

import hashlib
import json
from dataclasses import asdict, replace

from am_benchmark import ROOT, Workload, run_guest, validate
from gem5rs import Address, AddressRange, DifftestConfig, am_test_platform


def check(workload: Workload, fixture: str, budget: int | None) -> None:
    base = ROOT / "tests/baselines/p2" / fixture
    elf = base.with_suffix(".elf").read_bytes()
    expected: object = json.loads(base.with_suffix(".json").read_text())
    if not isinstance(expected, dict):
        raise TypeError("expected a baseline report")
    assert hashlib.sha256(elf).hexdigest() == expected["elf_sha256"]
    platform = replace(
        am_test_platform(),
        instruction_budget=budget,
        event_budget=None,
        tick_budget=None,
        timer=AddressRange(Address(0x02000000), 16)
        if workload == "thread-os"
        else None,
    )
    assert asdict(platform) == expected["configuration"]
    reference = (
        DifftestConfig(str(ROOT / "target/spike/adapter"))
        if workload == "microbench"
        else None
    )
    run = run_guest(
        elf, platform, machine_mode=workload != "microbench", difftest=reference
    )
    assert validate(run, workload) == expected["items"]
    assert (run.final_tick, run.stop_reason, run.exit_code, run.fault) == (
        expected["final_tick"],
        expected["stop_reason"],
        expected["exit_code"],
        expected["fault"],
    )
    assert asdict(run.stats) == expected["statistics"]
    assert [asdict(region) for region in run.regions] == expected["regions"]
    assert (
        bytes(entry.value for entry in run.console).decode("ascii")
        == expected["console"]
    )
    assert (asdict(run.difftest) if run.difftest else None) == expected["difftest"]
    # The normal CLI above exercises the compatibility topology. Reuse the very
    # same ELF with a buffered CPU ingress and a second hop on the RAM path.
    buffered = run_guest(
        elf, platform, machine_mode=workload != "microbench", interconnect_capacity=1
    )
    assert buffered.interconnects["bus"].responses == run.stats.accepted
    ram_stats = buffered.interconnects["memory_bus"]
    assert 0 < ram_stats.accepted == ram_stats.responses <= run.stats.accepted
    assert buffered.stats.events > run.stats.events
    assert replace(
        buffered,
        interconnects={},
        stats=replace(buffered.stats, events=run.stats.events),
    ) == replace(run, difftest=None)
    print(f"{fixture}: M0 binary, tick, counters, ROI and console match", flush=True)


if __name__ == "__main__":
    check("yield-os", "yield-os", 3_000_000)
    check("thread-os", "thread-os", 6_000_000)
    check("microbench", "microbench-test", None)
