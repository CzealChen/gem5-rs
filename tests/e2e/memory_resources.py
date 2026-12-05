import json
import re
import subprocess
import sys
from dataclasses import asdict

from am_benchmark import ROOT
from experiments import integer, read, record
from gem5rs import (
    AccessKind,
    Address,
    AddressRange,
    Board,
    Cache,
    FixedRam,
    Interconnect,
    Read,
    RunLimit,
    StopReason,
    Tick,
    Traffic,
    Write,
)

ADDRESSES = (0, 128, 0, 256, 128, 0)
OUT = ROOT / "target/am-results/p3-memory"


def check_trace(line: int) -> None:
    span = AddressRange(Address(0), 4096)
    operations: list[Read | Write] = []
    for index, address in enumerate(ADDRESSES):
        at = Tick(index * 100_000)
        operations.append(
            Read(at, Address(address), 1)
            if index
            else Write(at, Address(address), b"A")
        )
    board = Board()
    source = board.add(Traffic(operations))
    cache = board.add(Cache(span, sets=2, ways=2, line_bytes=line), name="cache")
    bus = board.add(
        Interconnect(
            1, [span], capacity=1, forward_latency=Tick(2), response_latency=Tick(3)
        ),
        name="bus",
    )
    ram = board.add(FixedRam(4096, Tick(10), 1))
    board.connect(source.requests, cache.input)
    board.connect(cache.requests, bus.inputs[0])
    board.connect(bus.outputs[0], ram.input)
    machine = board.build()
    result = machine.run(RunLimit(2000))
    assert result.stop_reason == StopReason.IDLE and result.drain_complete
    assert [tx.delivered_at for tx in result.transactions] == [
        16,
        100016,
        200001,
        300016,
        400031,
        500016,
    ]
    assert result.transactions[-1].data == b"A"
    stats = result.caches["cache"]
    assert (stats.hits, stats.misses, stats.writebacks) == (1, 5, 1)
    bus_stats = result.interconnects["bus"]
    assert (
        bus_stats.request_bytes,
        bus_stats.response_bytes,
        bus_stats.round_trip_ticks,
    ) == (line, 5 * line, 90)
    output = OUT / str(line)
    output.mkdir(parents=True, exist_ok=True)
    trace = [
        ("W" if isinstance(op, Write) else "R") + str(op.addr) for op in operations
    ]
    evidence = {
        "configuration": machine.snapshot(),
        "operations": trace,
        "delivered_at": [tx.delivered_at for tx in result.transactions],
        "cache": asdict(stats),
        "bus": asdict(bus_stats),
        "transfers": [
            {
                "kind": tx.kind,
                "address": tx.addr,
                "size": tx.size_bytes,
                "completed_at": tx.completed_at,
            }
            for tx in result.cache_transfers
        ],
    }
    (output / "gem5rs.json").write_text(json.dumps(evidence, indent=2) + "\n")
    subprocess.run(
        [
            "gem5",
            "--debug-flags=MemoryAccess",
            "--debug-file=memory.trace",
            "-d",
            str(output),
            str(ROOT / "tools/gem5-memory.py"),
            str(line),
            *trace,
        ],
        check=True,
    )
    packets = re.findall(
        r"(Read|Write) from \S+ of size (\d+) on address (0x[0-9a-f]+|0) ",
        (output / "memory.trace").read_text(),
    )
    for kind in (AccessKind.READ, AccessKind.WRITE):
        actual = [
            (int(addr, 0), int(size))
            for command, size, addr in packets
            if command.lower() == kind.value
        ]
        expected_packets = [
            (tx.addr, tx.size_bytes) for tx in result.cache_transfers if tx.kind == kind
        ]
        assert actual == expected_packets, (kind, actual, expected_packets)
    counters = {
        fields[0]: fields[1]
        for row in (output / "stats.txt").read_text().splitlines()
        if len(fields := row.split()) >= 2
    }
    for key, expected in {
        "cache.demandHits::total": stats.hits,
        "cache.demandMisses::total": stats.misses,
        "mem.numReads::total": stats.fill_bytes // line,
        "mem.numWrites::total": stats.writebacks,
        "mem.bytesRead::total": bus_stats.response_bytes,
        "mem.bytesWritten::total": bus_stats.request_bytes,
    }.items():
        assert int(counters["system." + key]) == expected, (key, expected)


def check_roi() -> None:
    fixture = ROOT / "tests/baselines/p2/microbench-test.elf"
    frozen = read(fixture.with_suffix(".json"))
    reports = []
    for name, latency, capacity in (
        ("baseline", 1000, 1),
        ("slower", 3000, 1),
        ("capacity", 1000, 4),
        ("repeat", 1000, 1),
    ):
        path = OUT / f"{name}.json"
        subprocess.run(
            [
                sys.executable,
                str(ROOT / "tools/am_benchmark.py"),
                "--profile",
                "reference",
                "--elf",
                str(fixture),
                "--cpu",
                "blocking",
                "--cpu-period",
                "1000",
                "--cache",
                "l1",
                "--ram-latency",
                str(latency),
                "--ram-capacity",
                str(capacity),
                "--output",
                str(path),
            ],
            check=True,
        )
        report = read(path)
        instances = record(record(report["configuration"])["instances"])
        ram = record(instances["ram"])
        assert (ram["latency"], ram["capacity"], record(instances["cpu"])["cycle"]) == (
            latency,
            capacity,
            1000,
        )
        assert (
            report["passed"]
            and record(report["drain"])["complete"]
            and report["difftest"] is None
        )
        assert (
            report["elf_sha256"] == frozen["elf_sha256"]
            and report["items"] == frozen["items"]
        )
        reports.append(report)
    base, slower, capacity_run, repeat = reports
    assert base["roi"] == capacity_run["roi"]
    for key in ("roi", "statistics", "measurement", "drain", "configuration"):
        assert base[key] == repeat[key], key
    first, second = base["roi"], slower["roi"]
    assert isinstance(first, list) and isinstance(second, list) and len(first) == 10
    for index, (left, right) in enumerate(zip(first, second, strict=True), 1):
        a, b = record(left), record(right)
        assert a["id"] == b["id"] == index and a["committed"] == b["committed"]
        counts = []
        for region in (a, b):
            ram = record(record(record(region["layers"])["targets"])["ram.input"])
            counts.append(integer(ram["completed"]))
        assert counts[0] == counts[1] > 0
        assert integer(b["cycles"]) - integer(a["cycles"]) == 2 * counts[0]


if __name__ == "__main__":
    for line_bytes in (32, 64):
        check_trace(line_bytes)
    check_roi()
