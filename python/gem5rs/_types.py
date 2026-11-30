from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass, field
from enum import StrEnum
from typing import NewType

Address = NewType("Address", int)
Tick = NewType("Tick", int)


@dataclass(frozen=True, slots=True)
class Read:
    at: Tick
    addr: Address
    size_bytes: int


@dataclass(frozen=True, slots=True)
class Write:
    at: Tick
    addr: Address
    data: bytes


@dataclass(frozen=True, slots=True)
class Traffic:
    operations: Sequence[Read | Write]


@dataclass(frozen=True, slots=True)
class FixedRam:
    size_bytes: int
    latency: Tick
    capacity: int


@dataclass(frozen=True, slots=True)
class DualBankRam:
    size_bytes: int
    latency: Tick
    bank_bytes: int


@dataclass(frozen=True, slots=True)
class Exit:
    addr: Address
    width_bytes: int = 8


@dataclass(frozen=True, slots=True)
class SimpleUart:
    addr: Address
    size_bytes: int
    latency: Tick


@dataclass(frozen=True, slots=True)
class SimulatedTimerClock:
    tick_period: Tick


@dataclass(frozen=True, slots=True)
class WallTimerClock:
    frequency_hz: int


@dataclass(frozen=True, slots=True)
class MachineTimer:
    addr: Address
    clock: SimulatedTimerClock | WallTimerClock
    latency: Tick


@dataclass(frozen=True, slots=True)
class ExperimentConfig:
    tick_femtoseconds: int
    instruction_budget: int


@dataclass(frozen=True, slots=True)
class DifftestConfig:
    adapter: str
    timeout_ms: int = 5000
    expected_exit_code: int = 0
    expected_failure: bool = False
    allow_instruction_limit: bool = False


@dataclass(frozen=True, slots=True)
class _CoreConfig:
    elf: bytes
    stack_pointer: Address
    cycle: Tick = Tick(1)
    experiment: ExperimentConfig | None = None
    stack_bytes: int = 16
    difftest: DifftestConfig | None = None
    machine_mode: bool = False


@dataclass(frozen=True, slots=True)
class BlockingCore(_CoreConfig):
    """Single-outstanding core with clocked, separate instruction/data ports."""


@dataclass(frozen=True, slots=True)
class FiveStageCore(_CoreConfig):
    """In-order RV64I pipeline with separate instruction and data ports."""


@dataclass(frozen=True, slots=True)
class Rv64Core(_CoreConfig):
    """Legacy single-port timing reference for migration tests."""


@dataclass(frozen=True, slots=True)
class AddressRange:
    start: Address
    size_bytes: int


@dataclass(frozen=True, slots=True)
class L1Cache:
    coverage: AddressRange
    read_only: bool = False
    line_bytes: int = 32
    sets: int = 32
    lookup_latency: Tick = Tick(1)
    response_latency: Tick = Tick(0)
    bypass_latency: Tick = Tick(0)
    install_latency: Tick = Tick(0)
    observe: Sequence[Address] = ()


@dataclass(frozen=True, slots=True)
class CacheHandle:
    input: TargetIn
    requests: RequestOut


@dataclass(frozen=True, slots=True)
class CacheStatistics:
    accepted: int
    rejected: int
    occupied_ticks: int
    hits: int
    misses: int
    bypasses: int
    write_allocations: int
    writebacks: int
    fill_bytes: int
    writeback_bytes: int


@dataclass(frozen=True, slots=True)
class ObservedByte:
    address: Address
    backing: int
    coherent: int


@dataclass(frozen=True, slots=True)
class Router:
    inputs: int
    ranges: Sequence[AddressRange]
    priority: Sequence[int] | None = None
    response_latency: Tick = Tick(0)


@dataclass(frozen=True, slots=True, kw_only=True)
class Interconnect(Router):
    capacity: int
    forward_latency: Tick = Tick(0)


@dataclass(frozen=True, slots=True)
class RequestOut:
    _graph_id: int
    _node: int
    _port: int


@dataclass(frozen=True, slots=True)
class TargetIn:
    _graph_id: int
    _node: int
    _port: int


@dataclass(frozen=True, slots=True)
class RequestorHandle:
    requests: RequestOut


@dataclass(frozen=True, slots=True)
class InterruptOut:
    _graph_id: int
    _node: int
    _port: int


@dataclass(frozen=True, slots=True)
class InterruptIn:
    _graph_id: int
    _node: int
    _port: int


@dataclass(frozen=True, slots=True)
class CoreHandle(RequestorHandle):
    timer_interrupt: InterruptIn


@dataclass(frozen=True, slots=True)
class FiveStageCoreHandle:
    ifetch: RequestOut
    daccess: RequestOut


@dataclass(frozen=True, slots=True)
class BlockingCoreHandle:
    ifetch: RequestOut
    daccess: RequestOut
    timer_interrupt: InterruptIn


@dataclass(frozen=True, slots=True)
class TimerHandle:
    input: TargetIn
    interrupt: InterruptOut


@dataclass(frozen=True, slots=True)
class TargetHandle:
    input: TargetIn


@dataclass(frozen=True, slots=True)
class RouterHandle:
    inputs: tuple[TargetIn, ...]
    outputs: tuple[RequestOut, ...]


@dataclass(frozen=True, slots=True)
class RunLimit:
    events: int
    ticks: Tick = Tick((1 << 64) - 1)
    trace: bool = True


class StopReason(StrEnum):
    IDLE = "idle"
    EVENT_LIMIT = "event_limit"
    TICK_LIMIT = "tick_limit"
    INSTRUCTION_LIMIT = "instruction_limit"
    EXIT = "exit"
    FAULT = "fault"
    FAIL = "fail"


class AccessKind(StrEnum):
    FETCH = "fetch"
    READ = "read"
    WRITE = "write"


@dataclass(frozen=True, slots=True)
class Fault:
    reason: str
    pc: Address | None
    addr: Address | None


@dataclass(frozen=True, slots=True)
class Transaction:
    id: int
    source: str
    addr: Address
    kind: AccessKind
    size_bytes: int
    accepted_at: Tick
    completed_at: Tick
    data: bytes | None
    fault: str | None


@dataclass(frozen=True, slots=True)
class RegisterWrite:
    register: int
    value: int


@dataclass(frozen=True, slots=True)
class Commit:
    at: Tick
    pc: Address
    instruction: int
    writeback: RegisterWrite | None


@dataclass(frozen=True, slots=True)
class Statistics:
    events: int
    accepted: int
    rejected: int
    retries: int
    fetches: int
    reads: int
    writes: int
    committed: int
    timer_interrupts: int = 0


@dataclass(frozen=True, slots=True)
class InterconnectStatistics:
    accepted: int
    rejected: int
    retries: int
    forwarded: int
    responses: int
    request_bytes: int
    response_bytes: int
    peak_occupied: int


@dataclass(frozen=True, slots=True)
class RunResult:
    stop_reason: StopReason
    final_tick: Tick
    exit_code: int | None
    fault: Fault | None
    transactions: tuple[Transaction, ...]
    commits: tuple[Commit, ...]
    stats: Statistics
    console: tuple[ConsoleByte, ...] = ()
    regions: tuple[Region, ...] = ()
    difftest: DifftestStatistics | None = None
    caches: dict[str, CacheStatistics] = field(default_factory=dict)
    observations: dict[str, tuple[ObservedByte, ...]] = field(default_factory=dict)
    interconnects: dict[str, InterconnectStatistics] = field(default_factory=dict)


@dataclass(frozen=True, slots=True)
class DifftestStatistics:
    protocol_version: int
    reference_commit: str
    compared: int
    synced_m5: int
    synced_console: int
    synced_exit: int
    passed: bool
    synced_mmio: int = 0
    traps: int = 0
    interrupts: int = 0
    csr_compared: int = 0
    bounded: bool = False


@dataclass(frozen=True, slots=True)
class ConsoleByte:
    at: Tick
    value: int


@dataclass(frozen=True, slots=True)
class Region:
    id: int
    begin_tick: Tick
    end_tick: Tick
    committed: int
