"""Build AM guests with Make and run them on the selected RV64 core."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import time
from dataclasses import asdict, dataclass, field, replace
from enum import StrEnum
from pathlib import Path
from typing import Literal, TypedDict, Unpack

from gem5rs import (
    DEFAULT_LINE_BYTES,
    Address,
    AddressRange,
    ArrayPorts,
    Bandwidth,
    BareMetalPlatform,
    BlockingCore,
    Board,
    Cache,
    DifftestConfig,
    ExperimentConfig,
    FiveStageCore,
    FixedRam,
    Interconnect,
    L1Cache,
    LayerStatistics,
    Machine,
    MachineTimer,
    NativeDram,
    OutOfOrderConfig,
    OutOfOrderCore,
    PipelineConfig,
    RamulatorRam,
    RunLimit,
    RunResult,
    SimpleUart,
    SimulatedTimerClock,
    SimulationError,
    StopReason,
    Sv39Config,
    Tick,
    WallTimerClock,
    _native,
    am_test_platform,
)

ROOT = Path(
    os.environ.get("GEM5RS_REPO_ROOT", str(Path(__file__).resolve().parents[1]))
)
CPU_PERIODS = {"blocking": Tick(2000), "five-stage": Tick(1000)}

EXPECTED = (
    "qsort",
    "queen",
    "bf",
    "fib",
    "sieve",
    "15pz",
    "dinic",
    "lzip",
    "ssort",
    "md5",
)
DEFAULT_RAM_LATENCY = Tick(1000)
DEFAULT_CACHE_LATENCY = Tick(1)
# The native engine uses u64 counters; no CLI budget means their full range.
NATIVE_MAX = (1 << 64) - 1
type Workload = Literal["hello", "microbench", "yield-os", "thread-os"]
type InputSize = Literal["test", "train", "ref", "huge"]
HEAP_BYTES: dict[InputSize, int] = {
    "test": 128 * 1024,
    "train": 1024 * 1024,
    "ref": 10 * 1024 * 1024,
    "huge": 64 * 1024 * 1024,
}


def input_size(value: object) -> InputSize:
    if value == "test":
        return "test"
    if value == "train":
        return "train"
    if value == "ref":
        return "ref"
    if value == "huge":
        return "huge"
    raise ValueError("input must be test, train, ref or huge")


def timer_clock(value: object) -> Literal["simulated", "wall"]:
    if value == "simulated":
        return "simulated"
    if value == "wall":
        return "wall"
    raise ValueError("timer clock must be simulated or wall")


def nonnegative_option(value: object) -> int:
    if type(value) is not int or value < 0:
        raise ValueError("expected a nonnegative integer")
    return value


def positive_option(value: object) -> int:
    if type(value) is not int or value <= 0:
        raise ValueError("expected a positive integer option")
    return value


def positive_int(value: str) -> int:
    number = int(value)
    if number <= 0:
        raise argparse.ArgumentTypeError("must be positive")
    return number


@dataclass(frozen=True)
class GuestBuild:
    elf: Path
    key: str
    compiler: str
    elf_sha256: str


def build_guest(
    platform: BareMetalPlatform, workload: Workload, mainargs: InputSize = "test"
) -> GuestBuild:
    """Content-address sources, overlay, layout and toolchain; let Make compile."""
    mainargs = input_size(mainargs)
    if workload != "microbench" and mainargs != "test":
        raise ValueError("input selection is only supported for microbench")
    if workload == "thread-os" and platform.timer is None:
        raise ValueError("thread-os requires a machine timer")
    compiler = subprocess.check_output(
        ["riscv64-none-elf-gcc", "--version"], text=True
    ).strip()
    inputs = sorted(
        path
        for parent in (ROOT / "third_party", ROOT / "workloads/am")
        for path in parent.rglob("*")
        if path.is_file()
    )
    digest = hashlib.sha256()
    for path in inputs:
        digest.update(
            str(path.relative_to(ROOT)).encode() + b"\0" + path.read_bytes() + b"\0"
        )
    digest.update(Path(__file__).read_bytes())
    digest.update((ROOT / "devenv.lock").read_bytes())
    digest.update(compiler.encode())
    digest.update(
        platform.linker_script().encode() + workload.encode() + mainargs.encode()
    )
    if workload == "thread-os":
        digest.update(str(platform.timer_reload).encode())
    key = digest.hexdigest()
    work = ROOT / "target/am" / key
    elf = work / "build" / f"{workload}-riscv64-gem5rs.elf"
    marker = work / "complete.json"
    if not marker.exists():
        # A failed build never becomes a cache hit. Do not reuse partial object files.
        if work.exists():
            shutil.rmtree(work)
        work.mkdir(parents=True)
        am = work / "abstract-machine"
        shutil.copytree(ROOT / "third_party/abstract-machine", am)
        (am / "scripts").mkdir()
        shutil.copyfile(
            ROOT / "workloads/am/riscv64-gem5rs.mk", am / "scripts/riscv64-gem5rs.mk"
        )
        runtime = am / "am/src/platform/gem5rs"
        runtime.mkdir(parents=True)
        for name in ("start.S", "runtime.c", "m5.S"):
            shutil.copyfile(ROOT / "workloads/am" / name, runtime / name)
        klib = am / "klib/src"
        klib.mkdir()
        shutil.copyfile(ROOT / "workloads/am/klib.c", klib / "klib.c")
        shutil.copyfile(ROOT / "workloads/am/softarith.c", klib / "softarith.c")
        upstream = ROOT / "third_party/am-kernels/benchmarks/microbench"
        shutil.copytree(upstream / "include", work / "include")
        shutil.copyfile(upstream / "src/bench.c", work / "upstream_bench.c")
        shutil.copytree(upstream / "src", work / "src")
        for name in ("runner.c", "hello.c"):
            shutil.copyfile(ROOT / "workloads/am" / name, work / name)
        (runtime / "mainargs.h").write_text(f'#define GEM5RS_MAINARGS "{mainargs}"\n')
        if workload in ("yield-os", "thread-os"):
            shutil.copyfile(
                ROOT / f"third_party/am-kernels/kernels/{workload}/{workload}.c",
                work / f"{workload}.c",
            )
            for name in ("cte.c", "trap.S"):
                shutil.copyfile(ROOT / "workloads/am" / name, work / name)
        if workload == "thread-os":
            (work / "timer-config.h").write_text(
                f"#define GEM5RS_TIMER_RELOAD UINT64_C({platform.timer_reload})\n"
            )
        script = work / "platform.ld"
        script.write_text(platform.linker_script())
        env = os.environ.copy()
        for name in (
            "CFLAGS",
            "CPPFLAGS",
            "CXXFLAGS",
            "ASFLAGS",
            "LDFLAGS",
            "MAKEFLAGS",
            "LIBS",
            "CROSS_COMPILE",
        ):
            env.pop(name, None)
        command = [
            "make",
            "-f",
            str(ROOT / "workloads/am/Makefile"),
            f"AM_HOME={am}",
            f"PLATFORM_LD={script}",
            f"WORKLOAD={workload}",
        ]
        subprocess.run([*command, "image"], cwd=work, env=env, check=True)
        # LP64 (soft-float), no RVC; Rust additionally validates segments at build().
        attributes = elf.with_suffix(".attributes").read_text()
        isa = (
            "rv64i2p1_zicsr2p0" if workload in ("yield-os", "thread-os") else "rv64i2p1"
        )
        if not re.search(
            rf'Tag_RISCV_arch:\s+"{isa}"\s*$', attributes, re.MULTILINE
        ) or not re.search(r"Flags:\s+0x0\s*$", attributes, re.MULTILINE):
            raise ValueError(f"unexpected guest ISA/ABI attributes: {attributes}")
        symbols = subprocess.check_output(
            ["riscv64-none-elf-nm", "-n", str(elf)], text=True
        )
        addresses: dict[str, int] = {}
        for line in symbols.splitlines():
            fields = line.split()
            if len(fields) == 3 and fields[2] in (
                "_heap_start",
                "_heap_end",
                "_stack_top",
                "_console",
            ):
                addresses[fields[2]] = int(fields[0], 16)
        platform.heap_bounds(
            Address(addresses["_heap_start"]),
            HEAP_BYTES[mainargs] if workload == "microbench" else 1024,
        )
        if (addresses["_heap_end"], addresses["_stack_top"], addresses["_console"]) != (
            platform.stack_bottom,
            platform.stack_top,
            platform.console.start,
        ):
            raise ValueError("ELF symbols do not match the resolved platform")
        # Objdump reports m5 as data. No other undecoded instruction is allowed.
        stubs = (ROOT / "workloads/am/m5.S").read_text()
        m5_words = {
            int(word, 16) for word in re.findall(r"\.long (0x[0-9a-f]+)", stubs)
        }
        for line in elf.with_suffix(".disasm").read_text().splitlines():
            instruction = re.match(r"\s*[0-9a-f]+:\s+([0-9a-f]+)\s+(\S+)", line)
            if instruction is not None:
                word, mnemonic = instruction.groups()
                if len(word) != 8 or (
                    mnemonic.startswith(".") and int(word, 16) not in m5_words
                ):
                    raise ValueError(f"unexpected guest instruction: {line}")
        marker.write_text(
            json.dumps(
                {
                    "key": key,
                    "compiler": compiler,
                    "elf_sha256": hashlib.sha256(elf.read_bytes()).hexdigest(),
                },
                indent=2,
            )
        )
    elf_hash = hashlib.sha256(elf.read_bytes()).hexdigest()
    saved: object = json.loads(marker.read_text())
    if not isinstance(saved, dict) or saved.get("elf_sha256") != elf_hash:
        raise ValueError("cached ELF content no longer matches its build record")
    return GuestBuild(elf, key, compiler, elf_hash)


@dataclass(frozen=True, kw_only=True)
class MemoryResources:
    ways: int
    demand_slots: int
    mshrs: int
    targets_per_mshr: int
    writeback_slots: int
    ram_capacity: int
    ram_issue_interval: Tick
    ram_bandwidth: Bandwidth | None = None
    tag_ports: ArrayPorts | None = None
    data_ports: ArrayPorts | None = None
    data_latency: Tick = field(default_factory=lambda: Tick(0))


REFERENCE_MEMORY = MemoryResources(
    ways=1,
    demand_slots=1,
    mshrs=1,
    targets_per_mshr=1,
    writeback_slots=1,
    ram_capacity=1,
    ram_issue_interval=Tick(0),
)


class BenchmarkMemory(StrEnum):
    FIXED = "fixed"
    NATIVE = "native_dram"
    RAMULATOR = "ramulator"


def prepare_guest(
    elf: bytes,
    platform: BareMetalPlatform,
    *,
    resources: MemoryResources = REFERENCE_MEMORY,
    memory: BenchmarkMemory = BenchmarkMemory.FIXED,
    ram_latency: Tick = DEFAULT_RAM_LATENCY,
    interconnect_capacity: int | None = None,
    bus_bandwidth: Bandwidth | None = None,
    memory_bus_bandwidth: Bandwidth | None = None,
    cache_latency: Tick = DEFAULT_CACHE_LATENCY,
    cache_sets: int = 32,
    cache_line_bytes: int = DEFAULT_LINE_BYTES,
    l1: bool = False,
    l2: Cache | None = None,
    five_stage: bool = False,
    pipeline: PipelineConfig | None = None,
    out_of_order: OutOfOrderConfig | None = None,
    trace: bool = False,
    difftest: DifftestConfig | None = None,
    machine_mode: bool = False,
    sv39: Sv39Config | None = None,
) -> tuple[Machine, RunLimit]:
    if l2 is not None and not l1:
        raise ValueError("L2 requires private I/D L1 caches")
    if memory_bus_bandwidth is not None and interconnect_capacity is None:
        raise ValueError("memory bus bandwidth requires interconnect_capacity")
    board = Board()
    if out_of_order is not None and (five_stage or pipeline is not None):
        raise ValueError("out-of-order configuration cannot be combined with pipeline")
    experiment = (
        ExperimentConfig(
            platform.tick_femtoseconds,
            platform.instruction_budget
            if platform.instruction_budget is not None
            else NATIVE_MAX,
        )
        if platform.m5_enabled
        else None
    )
    if out_of_order is not None:
        config: BlockingCore | FiveStageCore | OutOfOrderCore = OutOfOrderCore(
            elf=elf,
            stack_pointer=platform.stack_top,
            cycle=platform.cpu_period,
            stack_bytes=platform.stack_bytes,
            difftest=difftest,
            machine_mode=machine_mode,
            sv39=sv39,
            experiment=experiment,
            out_of_order=out_of_order,
        )
    else:
        base = (FiveStageCore if five_stage else BlockingCore)(
            elf=elf,
            stack_pointer=platform.stack_top,
            cycle=platform.cpu_period,
            stack_bytes=platform.stack_bytes,
            difftest=difftest,
            machine_mode=machine_mode,
            sv39=sv39,
            experiment=experiment,
        )
        if pipeline is not None:
            if not isinstance(base, FiveStageCore):
                raise ValueError("pipeline configuration requires FiveStageCore")
            base = replace(base, pipeline=pipeline)
        config = base
    core = board.add(config, name="cpu")
    size = platform.ram.size_bytes
    if memory == BenchmarkMemory.FIXED:
        backend: FixedRam | NativeDram | RamulatorRam = FixedRam(
            size,
            ram_latency,
            capacity=resources.ram_capacity,
            issue_interval=resources.ram_issue_interval,
            bandwidth=resources.ram_bandwidth,
        )
    else:
        rate, remainder = divmod(10**15, platform.tick_femtoseconds)
        if remainder:
            raise ValueError("DRAM requires an integral number of ticks per second")
        if memory == BenchmarkMemory.NATIVE:
            backend = NativeDram(size, rate)
        elif memory == BenchmarkMemory.RAMULATOR:
            backend = RamulatorRam(size, rate)
        else:
            raise ValueError(f"unknown benchmark memory: {memory}")
    ram = board.add(backend, name="ram")
    uart = board.add(
        SimpleUart(
            platform.console.start, platform.console.size_bytes, platform.pio_latency
        ),
        name="console",
    )
    ranges = [platform.ram, platform.console]
    if platform.timer is not None:
        ranges.append(platform.timer)
    router = board.add(
        Interconnect(
            2, ranges, capacity=interconnect_capacity, bandwidth=bus_bandwidth
        ),
        name="bus",
    )
    memory_output = router.outputs[0]
    if l2 is not None:
        shared = board.add(l2, name="l2")
        board.connect(memory_output, shared.input)
        memory_output = shared.requests
    if interconnect_capacity is not None:
        memory_bus = board.add(
            Interconnect(
                1,
                [platform.ram],
                capacity=interconnect_capacity,
                bandwidth=memory_bus_bandwidth,
            ),
            name="memory_bus",
        )
        board.connect(memory_output, memory_bus.inputs[0])
        memory_output = memory_bus.outputs[0]
    board.connect(memory_output, ram.input)
    for port, output, name, read_only in (
        (0, core.ifetch, "icache", True),
        (1, core.daccess, "dcache", False),
    ):
        if l1:
            cache = board.add(
                L1Cache(
                    platform.ram,
                    read_only=read_only,
                    lookup_latency=cache_latency,
                    tag_ports=resources.tag_ports,
                    data_ports=resources.data_ports,
                    data_latency=resources.data_latency,
                    sets=cache_sets,
                    line_bytes=cache_line_bytes,
                    ways=resources.ways,
                    demand_slots=resources.demand_slots,
                    mshrs=resources.mshrs,
                    targets_per_mshr=resources.targets_per_mshr,
                    writeback_slots=resources.writeback_slots,
                ),
                name=name,
            )
            board.connect(output, cache.input)
            output = cache.requests
        board.connect(output, router.inputs[port])
    board.connect(router.outputs[1], uart.input)
    if platform.timer is not None:
        clock = (
            WallTimerClock(platform.timer_frequency_hz)
            if platform.timer_clock == "wall"
            else SimulatedTimerClock(platform.timer_tick_period)
        )
        timer = board.add(
            MachineTimer(platform.timer.start, clock, platform.pio_latency),
            name="timer",
        )
        board.connect(router.outputs[2], timer.input)
        board.connect_interrupt(timer.interrupt, core.timer_interrupt)
    return board.build(), RunLimit(
        platform.event_budget if platform.event_budget is not None else NATIVE_MAX,
        platform.tick_budget if platform.tick_budget is not None else Tick(NATIVE_MAX),
        trace,
    )


class GuestOptions(TypedDict, total=False):
    l2: Cache | None
    resources: MemoryResources
    ram_latency: Tick
    interconnect_capacity: int | None
    bus_bandwidth: Bandwidth | None
    memory_bus_bandwidth: Bandwidth | None
    cache_latency: Tick
    cache_sets: int
    cache_line_bytes: int
    l1: bool
    five_stage: bool
    out_of_order: OutOfOrderConfig | None
    trace: bool
    difftest: DifftestConfig | None
    machine_mode: bool


def run_guest(
    elf: bytes, platform: BareMetalPlatform, **options: Unpack[GuestOptions]
) -> RunResult:
    machine, limit = prepare_guest(elf, platform, **options)
    return machine.run(limit)


def source_identity() -> dict[str, object]:
    return {
        "git_revision": subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True
        ).strip(),
        "git_dirty": bool(
            subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT)
        ),
        "devenv_lock_sha256": hashlib.sha256(
            (ROOT / "devenv.lock").read_bytes()
        ).hexdigest(),
    }


def validate(result: RunResult, workload: Workload) -> list[dict[str, str]]:
    if result.failure is not None:
        raise ValueError(result.failure.message)
    if not result.drain_complete or result.outstanding:
        raise ValueError(f"simulation did not drain ({result.outstanding} outstanding)")
    if workload == "thread-os":
        output = bytes(byte.value for byte in result.console).decode("ascii")
        counts = {name: 0 for name in "ABCDE"}
        lines = output.split("\n")
        partial = lines.pop()
        for line in lines:
            match = re.fullmatch(r"Thread-([A-E]) on CPU #0", line)
            if match is None:
                raise ValueError(f"unexpected thread output: {line!r}")
            counts[match[1]] += 1
        if partial and not any(
            f"Thread-{name} on CPU #0\n".startswith(partial) for name in counts
        ):
            raise ValueError(f"invalid partial thread output: {partial!r}")
        if (
            result.stop_reason != StopReason.INSTRUCTION_LIMIT
            or result.fault is not None
            or result.stats.timer_interrupts < 5
            or min(counts.values()) < 2
        ):
            raise ValueError(
                f"thread-os did not make five-thread progress: {result.stop_reason}, {counts}, interrupts={result.stats.timer_interrupts}, fault={result.fault}"
            )
        return [
            {"name": f"thread-{name}", "status": "bounded-progress"} for name in counts
        ]
    if workload == "yield-os":
        output = bytes(byte.value for byte in result.console).decode("ascii")
        if (
            result.stop_reason != StopReason.INSTRUCTION_LIMIT
            or result.fault is not None
            or len(output) < 4
            or output != ("AB" * ((len(output) + 1) // 2))[: len(output)]
        ):
            raise ValueError(
                f"yield-os did not make alternating progress: {result.stop_reason}, {output!r}, {result.fault}"
            )
        return [{"name": "yield-os", "status": "bounded-progress"}]
    if result.stop_reason != StopReason.EXIT or result.exit_code != 0:
        raise ValueError(
            f"guest did not succeed: {result.stop_reason}, {result.exit_code}, {result.fault}"
        )
    output = bytes(byte.value for byte in result.console).decode("ascii")
    if workload == "hello":
        if not output.startswith("Hi\ntime=") or len(result.regions) != 1:
            raise ValueError(f"unexpected hello result: {output!r}")
        return [{"name": "hello", "status": "passed"}]
    return validate_microbench(output, tuple(region.id for region in result.regions))


def validate_microbench(output: str, ids: tuple[int, ...]) -> list[dict[str, str]]:
    actual: list[dict[str, str]] = []
    for line in output.splitlines():
        if not line.startswith("AM_RESULT"):
            continue
        fields = line.split()
        if len(fields) != 3 or fields[0] != "AM_RESULT":
            raise ValueError(f"unexpected benchmark output: {line!r}")
        actual.append({"name": fields[1], "status": fields[2]})
    expected = [{"name": name, "status": "passed"} for name in EXPECTED]
    if actual != expected or ids != tuple(range(1, len(EXPECTED) + 1)):
        raise ValueError(f"benchmark execution/validation mismatch: {actual!r}")
    return actual


@dataclass(frozen=True)
class ModelConfig:
    five_stage: bool
    l1: bool
    period: Tick
    ram_latency: Tick
    cache_latency: Tick
    cache_sets: int
    cache_line_bytes: int = DEFAULT_LINE_BYTES
    resources: MemoryResources = REFERENCE_MEMORY
    l2: Cache | None = None
    interconnect_capacity: int | None = None
    bus_bandwidth: Bandwidth | None = None
    memory_bus_bandwidth: Bandwidth | None = None
    pipeline: PipelineConfig | None = None
    out_of_order: OutOfOrderConfig | None = None


def cases(
    base: ModelConfig, matrix: bool, sweep: bool, *, period_override: Tick | None = None
) -> dict[str, ModelConfig]:
    if matrix:
        return {
            f"{cpu}-{cache}": replace(
                base,
                five_stage=cpu == "five-stage",
                period=period_override
                if period_override is not None
                else CPU_PERIODS[cpu],
                l1=cache != "none",
                l2=base.l2 if cache == "l1-l2" else None,
            )
            for cpu in ("blocking", "five-stage")
            for cache in (
                ("none", "l1", "l1-l2") if base.l2 is not None else ("none", "l1")
            )
        }
    if sweep:
        if not base.l1:
            raise ValueError(
                "--sweep requires --cache l1 to measure cache latency and capacity"
            )
        return {
            "baseline": base,
            "cpu-period": replace(base, period=Tick(base.period * 2)),
            "ram-latency": replace(base, ram_latency=Tick(base.ram_latency * 2)),
            "cache-latency": replace(base, cache_latency=Tick(base.cache_latency * 2)),
            "cache-capacity": replace(base, cache_sets=base.cache_sets * 2),
        }
    return {"baseline": base}


def interval(begin: int, end: int, committed: int, period: Tick) -> dict[str, object]:
    cycles = end // period - begin // period
    return {
        "begin_tick": begin,
        "end_tick": end,
        "ticks": end - begin,
        "cycles": cycles,
        "committed": committed,
        "ipc": committed / cycles if cycles else None,
        "cpi": cycles / committed if committed else None,
    }


def performance_defaults() -> dict[str, object]:
    raw: object = json.loads(_native.performance_profile())
    if not isinstance(raw, dict):
        raise TypeError("expected a performance profile record")
    defaults: dict[str, object] = {"cpu": "five-stage", "cache": "l1-l2"}
    for name in (
        "cpu_period",
        "ram_latency",
        "ram_capacity",
        "ram_issue_interval",
        "interconnect_capacity",
    ):
        defaults[name] = (
            positive_option(raw[name])
            if name != "ram_issue_interval"
            else nonnegative_option(raw[name])
        )
    for name in ("ram", "bus", "memory_bus"):
        rate: object = raw[f"{name}_bandwidth"]
        if not isinstance(rate, dict):
            raise TypeError("expected bandwidth parameters")
        defaults[f"{name}_width"] = positive_option(rate["bytes_per_cycle"])
        defaults[f"{name}_period"] = positive_option(rate["period"])
    for source, target in (("l1", "cache"), ("l2", "l2")):
        cache: object = raw[source]
        if not isinstance(cache, dict):
            raise TypeError("expected cache parameters")
        for parameter in (
            "sets",
            "ways",
            "demand_slots",
            "mshrs",
            "targets_per_mshr",
            "writeback_slots",
            "data_latency",
        ):
            defaults[f"{target}_{parameter}"] = nonnegative_option(cache[parameter])
        defaults[f"{target}_latency"] = nonnegative_option(cache["lookup_latency"])
        if source == "l1":
            defaults["cache_line_bytes"] = positive_option(cache["line_bytes"])
        for array in ("tag", "data"):
            ports: object = cache[f"{array}_ports"]
            if not isinstance(ports, dict):
                raise TypeError("expected array ports")
            defaults[f"{target}_{array}_ports"] = positive_option(ports["ports"])
            defaults[f"{target}_{array}_interval"] = positive_option(
                ports["issue_interval"]
            )
    return defaults


def main() -> None:
    profile_parser = argparse.ArgumentParser(add_help=False)
    profile_parser.add_argument(
        "--profile", choices=("performance", "reference"), default="performance"
    )
    selected, _ = profile_parser.parse_known_args()
    parser = argparse.ArgumentParser(description=__doc__, parents=[profile_parser])
    parser.add_argument(
        "--workload",
        choices=("hello", "microbench", "yield-os", "thread-os"),
        default="microbench",
    )
    parser.add_argument(
        "--input", choices=("test", "train", "ref", "huge"), default="test"
    )
    parser.add_argument(
        "--ram-mib",
        type=positive_int,
        help="RAM MiB (default: 128 for huge, otherwise 16)",
    )
    parser.add_argument(
        "--instruction-budget",
        type=positive_int,
        default=None,
        help="Instruction limit (default: unlimited)",
    )
    parser.add_argument(
        "--event-budget",
        type=positive_int,
        default=None,
        help="Event limit (default: unlimited)",
    )
    parser.add_argument(
        "--tick-budget",
        type=positive_int,
        default=None,
        help="Tick limit (default: unlimited)",
    )
    parser.add_argument(
        "--timer-clock",
        choices=("simulated", "wall"),
        default="simulated",
        help="thread-os timer time source (default: simulated)",
    )
    parser.add_argument(
        "--timer-frequency-hz",
        type=positive_int,
        default=1_000_000,
        help="mtime counts per second (default: 1000000)",
    )
    parser.add_argument(
        "--timer-interval-us",
        type=positive_int,
        default=1000,
        help="guest timer rearm interval in microseconds (default: 1000)",
    )
    parser.add_argument("--cpu", choices=("blocking", "five-stage"), default="blocking")
    parser.add_argument(
        "--cache",
        choices=("none", "l1", "l1-l2"),
        default="l1",
        help="cache model (default depends on profile)",
    )
    parser.add_argument(
        "--cpu-period",
        type=positive_int,
        help="CPU period in ticks; overrides per-core defaults, including every matrix case",
    )
    parser.add_argument("--ram-latency", type=positive_int, default=DEFAULT_RAM_LATENCY)
    parser.add_argument("--cache-latency", type=positive_int, default=1)
    parser.add_argument(
        "--cache-line-bytes", type=positive_int, default=DEFAULT_LINE_BYTES
    )
    parser.add_argument(
        "--cache-ways", type=positive_int, default=REFERENCE_MEMORY.ways
    )
    parser.add_argument(
        "--cache-demand-slots", type=positive_int, default=REFERENCE_MEMORY.demand_slots
    )
    parser.add_argument(
        "--cache-mshrs", type=positive_int, default=REFERENCE_MEMORY.mshrs
    )
    parser.add_argument(
        "--cache-targets-per-mshr",
        type=positive_int,
        default=REFERENCE_MEMORY.targets_per_mshr,
    )
    parser.add_argument(
        "--cache-writeback-slots",
        type=positive_int,
        default=REFERENCE_MEMORY.writeback_slots,
    )
    parser.add_argument(
        "--ram-capacity", type=positive_int, default=REFERENCE_MEMORY.ram_capacity
    )
    parser.add_argument(
        "--ram-issue-interval",
        type=int,
        default=REFERENCE_MEMORY.ram_issue_interval,
        help="minimum ticks between RAM grants",
    )
    parser.add_argument("--interconnect-capacity", type=positive_int)
    for name in ("bus", "memory-bus", "ram"):
        parser.add_argument(
            f"--{name}-width",
            type=positive_int,
            help="bytes per cycle; omitted means unlimited bandwidth",
        )
        parser.add_argument(
            f"--{name}-period",
            type=positive_int,
            default=1000,
            help="bandwidth clock period in ticks",
        )
    parser.add_argument("--cache-sets", type=positive_int, default=32)
    for level in ("cache", "l2"):
        parser.add_argument(
            f"--{level}-data-latency",
            type=int,
            default=0,
            help="data array latency in ticks",
        )
        for array in ("tag", "data"):
            parser.add_argument(
                f"--{level}-{array}-ports",
                type=positive_int,
                help="array ports; omitted means unlimited initiation rate",
            )
            parser.add_argument(
                f"--{level}-{array}-interval",
                type=positive_int,
                default=1000,
                help="minimum ticks between initiations on each array port",
            )
    parser.add_argument("--l2-sets", type=positive_int, default=1024)
    parser.add_argument("--l2-ways", type=positive_int, default=4)
    parser.add_argument("--l2-latency", type=positive_int, default=10000)
    parser.add_argument("--l2-demand-slots", type=positive_int, default=8)
    parser.add_argument("--l2-mshrs", type=positive_int, default=4)
    parser.add_argument("--l2-targets-per-mshr", type=positive_int, default=4)
    parser.add_argument("--l2-writeback-slots", type=positive_int, default=4)
    parser.add_argument(
        "--elf", type=Path, help="run existing guest bytes with the selected platform"
    )
    group = parser.add_mutually_exclusive_group()
    group.add_argument(
        "--matrix",
        action="store_true",
        help="run both CPUs with none/L1, plus L1-L2 when selected",
    )
    group.add_argument(
        "--sweep",
        action="store_true",
        help="double each timing or capacity parameter separately",
    )
    parser.add_argument("--build-only", action="store_true")
    parser.add_argument("--display", action="store_true")
    parser.add_argument(
        "--difftest",
        action="store_true",
        help="compare each retirement with the pinned Spike process",
    )
    parser.add_argument("--output", type=Path, default=None)
    if selected.profile == "performance":
        parser.set_defaults(**performance_defaults())
    args = parser.parse_args()
    raw_workload: object = args.workload
    if raw_workload not in ("hello", "microbench", "yield-os", "thread-os"):
        raise ValueError("unsupported workload")
    workload: Workload = (
        "hello"
        if raw_workload == "hello"
        else "yield-os"
        if raw_workload == "yield-os"
        else "thread-os"
        if raw_workload == "thread-os"
        else "microbench"
    )
    destination: object = args.output
    if destination is None:
        destination = ROOT / "target/am-results" / f"run-{time.time_ns()}.json"
    if not isinstance(destination, Path):
        raise TypeError("output must be a path")
    mainargs = input_size(args.input)
    if workload != "microbench" and mainargs != "test":
        parser.error("--input is only supported for microbench")
    base = am_test_platform()
    ram_mib = (
        positive_option(args.ram_mib)
        if args.ram_mib is not None
        else (128 if mainargs == "huge" else 16)
    )
    platform = replace(
        base,
        ram=AddressRange(base.ram.start, ram_mib * 1024 * 1024),
        instruction_budget=positive_option(args.instruction_budget)
        if args.instruction_budget is not None
        else None,
        event_budget=positive_option(args.event_budget)
        if args.event_budget is not None
        else None,
        tick_budget=Tick(positive_option(args.tick_budget))
        if args.tick_budget is not None
        else None,
        timer=AddressRange(Address(0x0200_0000), 16)
        if workload == "thread-os"
        else None,
        timer_clock=timer_clock(args.timer_clock),
        timer_frequency_hz=positive_option(args.timer_frequency_hz),
        timer_interval_us=positive_option(args.timer_interval_us),
    )
    cpu: object = args.cpu
    cache: object = args.cache
    if cpu not in ("blocking", "five-stage") or cache not in ("none", "l1", "l1-l2"):
        raise ValueError("unsupported CPU or cache")
    issue_interval: object = args.ram_issue_interval
    if type(issue_interval) is not int or issue_interval < 0:
        parser.error("--ram-issue-interval must be a nonnegative tick count")
    period_override = (
        Tick(positive_option(args.cpu_period)) if args.cpu_period is not None else None
    )
    model = ModelConfig(
        cpu == "five-stage",
        cache != "none",
        period_override
        if period_override is not None
        else CPU_PERIODS["five-stage" if cpu == "five-stage" else "blocking"],
        Tick(positive_option(args.ram_latency)),
        Tick(positive_option(args.cache_latency)),
        positive_option(args.cache_sets),
        positive_option(args.cache_line_bytes),
        MemoryResources(
            ways=positive_option(args.cache_ways),
            demand_slots=positive_option(args.cache_demand_slots),
            mshrs=positive_option(args.cache_mshrs),
            targets_per_mshr=positive_option(args.cache_targets_per_mshr),
            writeback_slots=positive_option(args.cache_writeback_slots),
            ram_capacity=positive_option(args.ram_capacity),
            ram_issue_interval=Tick(issue_interval),
            tag_ports=ArrayPorts(
                positive_option(args.cache_tag_ports),
                Tick(positive_option(args.cache_tag_interval)),
            )
            if args.cache_tag_ports is not None
            else None,
            data_ports=ArrayPorts(
                positive_option(args.cache_data_ports),
                Tick(positive_option(args.cache_data_interval)),
            )
            if args.cache_data_ports is not None
            else None,
            data_latency=Tick(nonnegative_option(args.cache_data_latency)),
            ram_bandwidth=Bandwidth(
                positive_option(args.ram_width), Tick(positive_option(args.ram_period))
            )
            if args.ram_width is not None
            else None,
        ),
        Cache(
            platform.ram,
            line_bytes=positive_option(args.cache_line_bytes),
            sets=positive_option(args.l2_sets),
            ways=positive_option(args.l2_ways),
            lookup_latency=Tick(positive_option(args.l2_latency)),
            tag_ports=ArrayPorts(
                positive_option(args.l2_tag_ports),
                Tick(positive_option(args.l2_tag_interval)),
            )
            if args.l2_tag_ports is not None
            else None,
            data_ports=ArrayPorts(
                positive_option(args.l2_data_ports),
                Tick(positive_option(args.l2_data_interval)),
            )
            if args.l2_data_ports is not None
            else None,
            data_latency=Tick(nonnegative_option(args.l2_data_latency)),
            demand_slots=positive_option(args.l2_demand_slots),
            mshrs=positive_option(args.l2_mshrs),
            targets_per_mshr=positive_option(args.l2_targets_per_mshr),
            writeback_slots=positive_option(args.l2_writeback_slots),
        )
        if cache == "l1-l2"
        else None,
        interconnect_capacity=positive_option(args.interconnect_capacity)
        if args.interconnect_capacity is not None
        else None,
        bus_bandwidth=Bandwidth(
            positive_option(args.bus_width), Tick(positive_option(args.bus_period))
        )
        if args.bus_width is not None
        else None,
        memory_bus_bandwidth=Bandwidth(
            positive_option(args.memory_bus_width),
            Tick(positive_option(args.memory_bus_period)),
        )
        if args.memory_bus_width is not None
        else None,
    )
    if args.profile == "performance":
        model = replace(model, pipeline=PipelineConfig.performance())
    if model.memory_bus_bandwidth is not None and model.interconnect_capacity is None:
        parser.error("--memory-bus-width requires --interconnect-capacity")
    variants = cases(model, args.matrix, args.sweep, period_override=period_override)
    elf_path: object = args.elf
    if elf_path is None:
        build = build_guest(platform, workload, mainargs)
    elif isinstance(elf_path, Path):
        digest = hashlib.sha256(elf_path.read_bytes()).hexdigest()
        compiler = "externally supplied ELF"
        key = digest
        if (
            elf_path.resolve().parent == (ROOT / "tests/baselines/p2").resolve()
            and elf_path.with_suffix(".json").is_file()
        ):
            metadata: object = json.loads(elf_path.with_suffix(".json").read_text())
            if not isinstance(metadata, dict) or metadata.get("elf_sha256") != digest:
                raise ValueError("frozen ELF hash differs from the baseline report")
            raw_compiler: object = metadata.get("compiler")
            raw_key: object = metadata.get("build_key")
            if isinstance(raw_compiler, str) and isinstance(raw_key, str):
                compiler, key = raw_compiler, raw_key
        build = GuestBuild(elf_path.resolve(), key, compiler, digest)
    else:
        raise TypeError("ELF must be a path")
    if args.build_only:
        print(build.elf)
        return
    difftest = None
    if args.difftest:
        subprocess.run(["bash", str(ROOT / "tools/build-spike-adapter.sh")], check=True)
        difftest = DifftestConfig(
            str(ROOT / "target/spike/adapter"),
            allow_instruction_limit=workload in ("yield-os", "thread-os"),
        )
    reports: dict[str, str] = {}
    failures: list[str] = []
    for label, variant in variants.items():
        path = (
            destination
            if len(variants) == 1
            else destination.with_name(
                f"{destination.stem}-{label}{destination.suffix}"
            )
        )
        try:
            run_case(
                build,
                replace(platform, cpu_period=variant.period),
                workload,
                mainargs,
                variant,
                difftest,
                path,
                args.display,
            )
        except (ValueError, SimulationError) as error:
            if len(variants) == 1:
                raise
            failures.append(f"{label}: {error}")
        reports[label] = path.name
    if len(variants) > 1:
        destination.write_text(
            json.dumps({"elf_sha256": build.elf_sha256, "reports": reports}, indent=2)
            + "\n"
        )

    if failures:
        raise ValueError("\n".join(failures))


def layer_report(layers: LayerStatistics) -> dict[str, object]:
    report: dict[str, object] = asdict(layers)
    if not layers.drams:
        del report["drams"]
    return report


def completion_report(result: RunResult) -> dict[str, object]:
    return {
        "drain": {
            "end_tick": result.final_tick,
            "outstanding": result.outstanding,
            "complete": result.drain_complete,
            "error": None if result.failure is None else asdict(result.failure),
        },
        "transport_totals": {
            **asdict(result.transport_totals),
            "caches": {k: asdict(v) for k, v in result.caches.items()},
            "interconnects": {k: asdict(v) for k, v in result.interconnects.items()},
        },
        "final_tick": result.final_tick,
        "stop_reason": result.stop_reason,
        "exit_code": result.exit_code,
        "fault": None if result.fault is None else asdict(result.fault),
    }


def run_case(
    build: GuestBuild,
    platform: BareMetalPlatform,
    workload: Workload,
    mainargs: InputSize,
    model: ModelConfig,
    difftest: DifftestConfig | None,
    destination: Path,
    display: bool,
) -> None:
    report: dict[str, object] = {
        "workload": workload,
        "mainargs": mainargs,
        "expected_items": list(EXPECTED)
        if workload == "microbench"
        else [f"thread-{name}" for name in "ABCDE"]
        if workload == "thread-os"
        else [workload],
        "machine_mode": workload in ("yield-os", "thread-os"),
        "excluded_by_configuration": [],
        "build_key": build.key,
        "elf_sha256": build.elf_sha256,
        "compiler": build.compiler,
        "platform": asdict(platform),
        "elf": str(
            build.elf.relative_to(ROOT) if build.elf.is_relative_to(ROOT) else build.elf
        ),
        "model_version": "p2.1",
        "statistics_version": 7,
        "initial_state": "cold at ELF entry; suite runs in guest order",
        **source_identity(),
    }
    destination.parent.mkdir(parents=True, exist_ok=True)
    start = time.perf_counter()
    try:
        machine, limit = prepare_guest(
            build.elf.read_bytes(),
            platform,
            five_stage=model.five_stage,
            pipeline=model.pipeline if model.five_stage else None,
            out_of_order=model.out_of_order,
            l1=model.l1,
            l2=model.l2,
            interconnect_capacity=model.interconnect_capacity,
            bus_bandwidth=model.bus_bandwidth,
            memory_bus_bandwidth=model.memory_bus_bandwidth,
            cache_latency=model.cache_latency,
            resources=model.resources,
            cache_sets=model.cache_sets,
            cache_line_bytes=model.cache_line_bytes,
            ram_latency=model.ram_latency,
            difftest=difftest,
            machine_mode=workload in ("yield-os", "thread-os"),
        )
        report["configuration"] = machine.snapshot()
        report["run_limit"] = asdict(limit)
        result = machine.run(limit)
    except (SimulationError, ValueError) as error:
        report.update(
            passed=False,
            simulation_error=str(error),
            measurement=None,
            roi=[],
            stop_reason="simulation_error",
            host_seconds=time.perf_counter() - start,
        )
        destination.write_text(json.dumps(report, indent=2) + "\n")
        raise
    host_seconds = time.perf_counter() - start
    console = bytes(byte.value for byte in result.console).decode("ascii")
    if display:
        print(console, end="\n" if workload == "yield-os" else "", flush=True)
    report.update(
        {
            "difftest": asdict(result.difftest) if result.difftest else None,
            "measurement": interval(
                0, result.measurement_end, result.stats.committed, model.period
            ),
            **completion_report(result),
            "unfinished_transactions": [
                {**asdict(tx), "data": None if tx.data is None else list(tx.data)}
                for tx in result.transactions
                if tx.delivered_at is None and tx.withdrawn_at is None
            ],
            "layers": layer_report(result.layers),
            "roi": [
                {
                    "id": r.id,
                    **interval(r.begin_tick, r.end_tick, r.committed, model.period),
                    "layers": layer_report(layers),
                }
                for r, layers in zip(result.regions, result.region_layers, strict=True)
            ],
            "host_seconds": host_seconds,
            "statistics": asdict(result.stats),
            "regions": [asdict(region) for region in result.regions],
            "console": console,
        }
    )
    destination.parent.mkdir(parents=True, exist_ok=True)
    try:
        report["items"] = validate(result, workload)
        report["passed"] = True
    except ValueError as error:
        report["passed"] = False
        report["validation_error"] = str(error)
        destination.write_text(json.dumps(report, indent=2) + "\n")
        raise
    destination.write_text(json.dumps(report, indent=2) + "\n")
    print(
        f"{workload}: validated; commits={result.stats.committed}; tick={result.final_tick}; report={destination}"
    )


if __name__ == "__main__":
    main()
