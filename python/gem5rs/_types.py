from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from enum import StrEnum
from typing import Literal, NewType

from . import _defaults

Address = NewType("Address", int)
Tick = NewType("Tick", int)
MAX_TICK = Tick((1 << 64) - 1)
DEFAULT_DRAIN_EVENTS = 1_000_000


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
    priority: int = field(default=0, kw_only=True)


@dataclass(frozen=True, slots=True)
class Bandwidth:
    bytes_per_cycle: int
    period: Tick


@dataclass(frozen=True, slots=True)
class FixedRam:
    size_bytes: int
    latency: Tick
    capacity: int
    issue_interval: Tick = field(default=Tick(0), kw_only=True)
    bandwidth: Bandwidth | None = field(default=None, kw_only=True)


class RamulatorPreset(StrEnum):
    DDR4_2400R_1CH = "ddr4_2400r_1ch"


class DramSchedulerPolicy(StrEnum):
    FRFCFS = "frfcfs"
    FCFS = "fcfs"


class DramPagePolicy(StrEnum):
    OPEN = "open"
    OPEN_ADAPTIVE = "open_adaptive"
    CLOSE = "close"
    CLOSE_ADAPTIVE = "close_adaptive"


class DramAddressMapping(StrEnum):
    RO_RA_BA_CO_CH = "RoRaBaCoCh"
    RO_RA_BA_CH_CO = "RoRaBaChCo"
    RO_CO_RA_BA_CH = "RoCoRaBaCh"


class DramPreset(StrEnum):
    DDR4_2400_8X8 = "DDR4_2400_8x8"
    DDR5_4400_4X8 = "DDR5_4400_4x8"
    DDR5_6400_4X8 = "DDR5_6400_4x8"
    DDR5_8400_4X8 = "DDR5_8400_4x8"
    HBM_1000_4H_1X128 = "HBM_1000_4H_1x128"
    HBM_1000_4H_1X64 = "HBM_1000_4H_1x64"
    HBM_2000_4H_1X64 = "HBM_2000_4H_1x64"
    HBM_6400_8H_1X64 = "HBM_6400_8H_1x64"
    HBM_9600_8H_1X64 = "HBM_9600_8H_1x64"


class DirectionPredictor(StrEnum):
    STATIC = "static"
    BIMODAL = "bimodal"
    GSHARE = "gshare"
    TOURNAMENT = "tournament"


@dataclass(frozen=True, slots=True)
class RamulatorRam:
    size_bytes: int
    ticks_per_second: int
    preset: RamulatorPreset = RamulatorPreset.DDR4_2400R_1CH


@dataclass(frozen=True, slots=True, kw_only=True)
class DramControllerConfig:
    read_buffer: int
    write_buffer: int
    write_low_threshold: int
    write_high_threshold: int
    min_reads_per_switch: int
    min_writes_per_switch: int
    max_parent_requests: int
    frontend_latency: Tick
    backend_latency: Tick
    scheduler: DramSchedulerPolicy = DramSchedulerPolicy.FRFCFS


@dataclass(frozen=True, slots=True)
class FixedPriorityQosPolicy:
    requestor_priorities: Mapping[str, int] = field(default_factory=dict)
    default_priority: int = 0


@dataclass(frozen=True, slots=True)
class ProportionalFairQosPolicy:
    requestor_scores: Mapping[str, float] = field(default_factory=dict)
    weight: float = 0.5


@dataclass(frozen=True, slots=True)
class NativeDram:
    size_bytes: int
    ticks_per_second: int
    controller: DramControllerConfig | None = field(default=None, kw_only=True)
    preset: DramPreset = field(default=DramPreset.DDR4_2400_8X8, kw_only=True)
    ranks_per_channel: int = field(default=1, kw_only=True)
    channels: int = field(default=1, kw_only=True)
    page_policy: DramPagePolicy | None = field(default=None, kw_only=True)
    max_accesses_per_row: int | None = field(default=None, kw_only=True)
    address_mapping: DramAddressMapping = field(
        default=DramAddressMapping.RO_RA_BA_CO_CH, kw_only=True
    )
    enable_dram_powerdown: bool = field(default=False, kw_only=True)
    qos_priorities: int = field(default=1, kw_only=True)
    qos_policy: FixedPriorityQosPolicy | ProportionalFairQosPolicy | None = field(
        default=None, kw_only=True
    )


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
class MemoryMover:
    addr: Address
    latency: Tick
    shared: AddressRange
    window: int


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
class Sv39Config:
    instruction_entries: int = _defaults.SV39_INSTRUCTION_ENTRIES
    data_entries: int = _defaults.SV39_DATA_ENTRIES
    instruction_lookup_cycles: int = _defaults.SV39_INSTRUCTION_LOOKUP_CYCLES
    data_lookup_cycles: int = _defaults.SV39_DATA_LOOKUP_CYCLES
    walkers: int = _defaults.SV39_WALKERS


@dataclass(frozen=True, slots=True)
class _CoreConfig:
    elf: bytes
    stack_pointer: Address
    cycle: Tick = Tick(1)
    experiment: ExperimentConfig | None = None
    stack_bytes: int = 16
    difftest: DifftestConfig | None = None
    machine_mode: bool = False
    sv39: Sv39Config | None = None


@dataclass(frozen=True, slots=True)
class BlockingCore(_CoreConfig):
    """Single-outstanding core with clocked, separate instruction/data ports."""


@dataclass(frozen=True, slots=True)
class PipelineConfig:
    fetch_depth: int = _defaults.PIPELINE_FETCH_DEPTH
    fetch_buffer_entries: int | None = _defaults.PIPELINE_FETCH_BUFFER_ENTRIES
    btb_entries: int = _defaults.PIPELINE_BTB_ENTRIES
    direction_entries: int = _defaults.PIPELINE_DIRECTION_ENTRIES
    direction_predictor: DirectionPredictor = field(
        default_factory=lambda: DirectionPredictor(
            _defaults.PIPELINE_DIRECTION_PREDICTOR
        )
    )
    return_stack_entries: int = _defaults.PIPELINE_RETURN_STACK_ENTRIES
    history_bits: int = _defaults.PIPELINE_HISTORY_BITS
    lookup_cycles: int = _defaults.PIPELINE_LOOKUP_CYCLES
    lookup_interval: int = field(
        default=_defaults.PIPELINE_LOOKUP_INTERVAL, kw_only=True
    )
    feedback_cycles: int = field(
        default=_defaults.PIPELINE_FEEDBACK_CYCLES, kw_only=True
    )
    store_capacity: int = _defaults.PIPELINE_STORE_CAPACITY
    store_lookup_cycles: int = _defaults.PIPELINE_STORE_LOOKUP_CYCLES
    suspend_idle: bool = _defaults.PIPELINE_SUSPEND_IDLE
    mem_load_bypass: bool = field(
        default=_defaults.PIPELINE_MEM_LOAD_BYPASS, kw_only=True
    )
    alu_cycles: int = field(default=_defaults.PIPELINE_ALU_CYCLES, kw_only=True)
    multiply_cycles: int = _defaults.PIPELINE_MULTIPLY_CYCLES
    divide_cycles: int = _defaults.PIPELINE_DIVIDE_CYCLES

    @classmethod
    def performance(cls) -> PipelineConfig:
        return cls(
            btb_entries=_defaults.PERFORMANCE_PIPELINE_BTB_ENTRIES,
            direction_entries=_defaults.PERFORMANCE_PIPELINE_DIRECTION_ENTRIES,
            direction_predictor=DirectionPredictor(
                _defaults.PERFORMANCE_PIPELINE_DIRECTION_PREDICTOR
            ),
            divide_cycles=_defaults.PERFORMANCE_PIPELINE_DIVIDE_CYCLES,
            fetch_buffer_entries=_defaults.PERFORMANCE_PIPELINE_FETCH_BUFFER_ENTRIES,
            fetch_depth=_defaults.PERFORMANCE_PIPELINE_FETCH_DEPTH,
            history_bits=_defaults.PERFORMANCE_PIPELINE_HISTORY_BITS,
            lookup_cycles=_defaults.PERFORMANCE_PIPELINE_LOOKUP_CYCLES,
            lookup_interval=_defaults.PERFORMANCE_PIPELINE_LOOKUP_INTERVAL,
            feedback_cycles=_defaults.PERFORMANCE_PIPELINE_FEEDBACK_CYCLES,
            mem_load_bypass=_defaults.PERFORMANCE_PIPELINE_MEM_LOAD_BYPASS,
            alu_cycles=_defaults.PERFORMANCE_PIPELINE_ALU_CYCLES,
            multiply_cycles=_defaults.PERFORMANCE_PIPELINE_MULTIPLY_CYCLES,
            return_stack_entries=_defaults.PERFORMANCE_PIPELINE_RETURN_STACK_ENTRIES,
            store_capacity=_defaults.PERFORMANCE_PIPELINE_STORE_CAPACITY,
            store_lookup_cycles=_defaults.PERFORMANCE_PIPELINE_STORE_LOOKUP_CYCLES,
            suspend_idle=_defaults.PERFORMANCE_PIPELINE_SUSPEND_IDLE,
        )


@dataclass(frozen=True, slots=True)
class FiveStageCore(_CoreConfig):
    """In-order pipeline with separate instruction and data ports."""

    pipeline: PipelineConfig = PipelineConfig()


@dataclass(frozen=True, slots=True)
class OutOfOrderConfig:
    fetch_depth: int = _defaults.OUT_OF_ORDER_FETCH_DEPTH
    fetch_buffer_bytes: int = _defaults.OUT_OF_ORDER_FETCH_BUFFER_BYTES
    fetch_queue_entries: int = _defaults.OUT_OF_ORDER_FETCH_QUEUE_ENTRIES
    fetch_width: int = _defaults.OUT_OF_ORDER_FETCH_WIDTH
    dispatch_width: int = _defaults.OUT_OF_ORDER_DISPATCH_WIDTH
    decode_width: int = _defaults.OUT_OF_ORDER_DECODE_WIDTH
    rename_width: int = _defaults.OUT_OF_ORDER_RENAME_WIDTH
    fetch_to_decode_delay: int = _defaults.OUT_OF_ORDER_FETCH_TO_DECODE_DELAY
    decode_to_rename_delay: int = _defaults.OUT_OF_ORDER_DECODE_TO_RENAME_DELAY
    rename_to_iew_delay: int = _defaults.OUT_OF_ORDER_RENAME_TO_IEW_DELAY
    rename_to_rob_delay: int = field(
        default=_defaults.OUT_OF_ORDER_RENAME_TO_ROB_DELAY, kw_only=True
    )
    iew_to_rename_delay: int = field(
        default=_defaults.OUT_OF_ORDER_IEW_TO_RENAME_DELAY, kw_only=True
    )
    commit_to_rename_delay: int = field(
        default=_defaults.OUT_OF_ORDER_COMMIT_TO_RENAME_DELAY, kw_only=True
    )
    commit_to_iew_delay: int = field(
        default=_defaults.OUT_OF_ORDER_COMMIT_TO_IEW_DELAY, kw_only=True
    )
    issue_to_execute_delay: int = field(
        default=_defaults.OUT_OF_ORDER_ISSUE_TO_EXECUTE_DELAY, kw_only=True
    )
    iew_to_commit_delay: int = _defaults.OUT_OF_ORDER_IEW_TO_COMMIT_DELAY
    iew_to_fetch_delay: int = _defaults.OUT_OF_ORDER_IEW_TO_FETCH_DELAY
    commit_to_fetch_delay: int = _defaults.OUT_OF_ORDER_COMMIT_TO_FETCH_DELAY
    decode_to_fetch_delay: int = field(
        default=_defaults.OUT_OF_ORDER_DECODE_TO_FETCH_DELAY, kw_only=True
    )
    rename_to_decode_delay: int = field(
        default=_defaults.OUT_OF_ORDER_RENAME_TO_DECODE_DELAY, kw_only=True
    )
    commit_to_decode_delay: int = field(
        default=_defaults.OUT_OF_ORDER_COMMIT_TO_DECODE_DELAY, kw_only=True
    )
    trap_latency: int = field(default=_defaults.OUT_OF_ORDER_TRAP_LATENCY, kw_only=True)
    fetch_trap_latency: int = field(
        default=_defaults.OUT_OF_ORDER_FETCH_TRAP_LATENCY, kw_only=True
    )
    wb_width: int = _defaults.OUT_OF_ORDER_WB_WIDTH
    alu_units: int = _defaults.OUT_OF_ORDER_ALU_UNITS
    alu_latency: int = _defaults.OUT_OF_ORDER_ALU_LATENCY
    alu_pipelined: bool = _defaults.OUT_OF_ORDER_ALU_PIPELINED
    multiply_divide_units: int = _defaults.OUT_OF_ORDER_MULTIPLY_DIVIDE_UNITS
    multiply_latency: int = _defaults.OUT_OF_ORDER_MULTIPLY_LATENCY
    multiply_pipelined: bool = _defaults.OUT_OF_ORDER_MULTIPLY_PIPELINED
    divide_units: int | None = field(
        default=_defaults.OUT_OF_ORDER_DIVIDE_UNITS, kw_only=True
    )
    divide_latency: int = _defaults.OUT_OF_ORDER_DIVIDE_LATENCY
    divide_pipelined: bool = _defaults.OUT_OF_ORDER_DIVIDE_PIPELINED
    memory_units: int = _defaults.OUT_OF_ORDER_MEMORY_UNITS
    cache_load_ports: int = _defaults.OUT_OF_ORDER_CACHE_LOAD_PORTS
    cache_store_ports: int = _defaults.OUT_OF_ORDER_CACHE_STORE_PORTS
    rob_entries: int = _defaults.OUT_OF_ORDER_ROB_ENTRIES
    issue_queue_entries: int = _defaults.OUT_OF_ORDER_ISSUE_QUEUE_ENTRIES
    load_queue_entries: int = _defaults.OUT_OF_ORDER_LOAD_QUEUE_ENTRIES
    store_queue_entries: int = _defaults.OUT_OF_ORDER_STORE_QUEUE_ENTRIES
    physical_registers: int = _defaults.OUT_OF_ORDER_PHYSICAL_REGISTERS
    issue_width: int = _defaults.OUT_OF_ORDER_ISSUE_WIDTH
    commit_width: int = _defaults.OUT_OF_ORDER_COMMIT_WIDTH
    squash_width: int | None = field(
        default=_defaults.OUT_OF_ORDER_SQUASH_WIDTH, kw_only=True
    )
    btb_entries: int = _defaults.OUT_OF_ORDER_BTB_ENTRIES
    direction_entries: int = _defaults.OUT_OF_ORDER_DIRECTION_ENTRIES
    direction_predictor: DirectionPredictor = field(
        default_factory=lambda: DirectionPredictor(
            _defaults.OUT_OF_ORDER_DIRECTION_PREDICTOR
        )
    )
    return_stack_entries: int = _defaults.OUT_OF_ORDER_RETURN_STACK_ENTRIES
    history_bits: int = _defaults.OUT_OF_ORDER_HISTORY_BITS
    lsq_dep_check_shift: int = field(
        default=_defaults.OUT_OF_ORDER_LSQ_DEP_CHECK_SHIFT, kw_only=True
    )
    lfst_entries: int = _defaults.OUT_OF_ORDER_LFST_ENTRIES
    ssit_entries: int = _defaults.OUT_OF_ORDER_SSIT_ENTRIES
    ssit_assoc: int = _defaults.OUT_OF_ORDER_SSIT_ASSOC
    store_set_clear_period: int = _defaults.OUT_OF_ORDER_STORE_SET_CLEAR_PERIOD

    @classmethod
    def minimal(cls) -> OutOfOrderConfig:
        return cls(
            fetch_depth=_defaults.MINIMAL_OUT_OF_ORDER_FETCH_DEPTH,
            fetch_buffer_bytes=_defaults.MINIMAL_OUT_OF_ORDER_FETCH_BUFFER_BYTES,
            fetch_queue_entries=_defaults.MINIMAL_OUT_OF_ORDER_FETCH_QUEUE_ENTRIES,
            fetch_width=_defaults.MINIMAL_OUT_OF_ORDER_FETCH_WIDTH,
            decode_width=_defaults.MINIMAL_OUT_OF_ORDER_DECODE_WIDTH,
            rename_width=_defaults.MINIMAL_OUT_OF_ORDER_RENAME_WIDTH,
            dispatch_width=_defaults.MINIMAL_OUT_OF_ORDER_DISPATCH_WIDTH,
            issue_width=_defaults.MINIMAL_OUT_OF_ORDER_ISSUE_WIDTH,
            wb_width=_defaults.MINIMAL_OUT_OF_ORDER_WB_WIDTH,
            commit_width=_defaults.MINIMAL_OUT_OF_ORDER_COMMIT_WIDTH,
            fetch_to_decode_delay=_defaults.MINIMAL_OUT_OF_ORDER_FETCH_TO_DECODE_DELAY,
            decode_to_rename_delay=_defaults.MINIMAL_OUT_OF_ORDER_DECODE_TO_RENAME_DELAY,
            rename_to_iew_delay=_defaults.MINIMAL_OUT_OF_ORDER_RENAME_TO_IEW_DELAY,
            rename_to_rob_delay=_defaults.MINIMAL_OUT_OF_ORDER_RENAME_TO_ROB_DELAY,
            iew_to_rename_delay=_defaults.MINIMAL_OUT_OF_ORDER_IEW_TO_RENAME_DELAY,
            commit_to_rename_delay=_defaults.MINIMAL_OUT_OF_ORDER_COMMIT_TO_RENAME_DELAY,
            commit_to_iew_delay=_defaults.MINIMAL_OUT_OF_ORDER_COMMIT_TO_IEW_DELAY,
            issue_to_execute_delay=_defaults.MINIMAL_OUT_OF_ORDER_ISSUE_TO_EXECUTE_DELAY,
            iew_to_commit_delay=_defaults.MINIMAL_OUT_OF_ORDER_IEW_TO_COMMIT_DELAY,
            iew_to_fetch_delay=_defaults.MINIMAL_OUT_OF_ORDER_IEW_TO_FETCH_DELAY,
            commit_to_fetch_delay=_defaults.MINIMAL_OUT_OF_ORDER_COMMIT_TO_FETCH_DELAY,
            decode_to_fetch_delay=_defaults.MINIMAL_OUT_OF_ORDER_DECODE_TO_FETCH_DELAY,
            rename_to_decode_delay=_defaults.MINIMAL_OUT_OF_ORDER_RENAME_TO_DECODE_DELAY,
            commit_to_decode_delay=_defaults.MINIMAL_OUT_OF_ORDER_COMMIT_TO_DECODE_DELAY,
            trap_latency=_defaults.MINIMAL_OUT_OF_ORDER_TRAP_LATENCY,
            fetch_trap_latency=_defaults.MINIMAL_OUT_OF_ORDER_FETCH_TRAP_LATENCY,
            alu_units=_defaults.MINIMAL_OUT_OF_ORDER_ALU_UNITS,
            multiply_divide_units=_defaults.MINIMAL_OUT_OF_ORDER_MULTIPLY_DIVIDE_UNITS,
            multiply_latency=_defaults.MINIMAL_OUT_OF_ORDER_MULTIPLY_LATENCY,
            divide_units=_defaults.MINIMAL_OUT_OF_ORDER_DIVIDE_UNITS,
            divide_latency=_defaults.MINIMAL_OUT_OF_ORDER_DIVIDE_LATENCY,
            memory_units=_defaults.MINIMAL_OUT_OF_ORDER_MEMORY_UNITS,
            rob_entries=_defaults.MINIMAL_OUT_OF_ORDER_ROB_ENTRIES,
            issue_queue_entries=_defaults.MINIMAL_OUT_OF_ORDER_ISSUE_QUEUE_ENTRIES,
            load_queue_entries=_defaults.MINIMAL_OUT_OF_ORDER_LOAD_QUEUE_ENTRIES,
            store_queue_entries=_defaults.MINIMAL_OUT_OF_ORDER_STORE_QUEUE_ENTRIES,
            physical_registers=_defaults.MINIMAL_OUT_OF_ORDER_PHYSICAL_REGISTERS,
            btb_entries=_defaults.MINIMAL_OUT_OF_ORDER_BTB_ENTRIES,
            direction_entries=_defaults.MINIMAL_OUT_OF_ORDER_DIRECTION_ENTRIES,
            direction_predictor=DirectionPredictor(
                _defaults.MINIMAL_OUT_OF_ORDER_DIRECTION_PREDICTOR
            ),
            return_stack_entries=_defaults.MINIMAL_OUT_OF_ORDER_RETURN_STACK_ENTRIES,
            history_bits=_defaults.MINIMAL_OUT_OF_ORDER_HISTORY_BITS,
            lsq_dep_check_shift=_defaults.MINIMAL_OUT_OF_ORDER_LSQ_DEP_CHECK_SHIFT,
        )


@dataclass(frozen=True, slots=True)
class OutOfOrderCore(_CoreConfig):
    """Out-of-order core with explicit reorder and issue resources."""

    out_of_order: OutOfOrderConfig = OutOfOrderConfig()


@dataclass(frozen=True, slots=True)
class AddressRange:
    start: Address
    size_bytes: int


DEFAULT_LINE_BYTES = 32


@dataclass(frozen=True, slots=True)
class ArrayPorts:
    ports: int
    issue_interval: Tick


@dataclass(frozen=True, slots=True)
class Cache:
    coverage: AddressRange
    read_only: bool = False
    line_bytes: int = DEFAULT_LINE_BYTES
    sets: int = 32
    lookup_latency: Tick = Tick(1)
    response_latency: Tick = Tick(0)
    bypass_latency: Tick = Tick(0)
    install_latency: Tick = Tick(0)
    observe: Sequence[Address] = ()
    ways: int = field(default=1, kw_only=True)
    replacement: Literal["lru", "fifo"] | None = field(default=None, kw_only=True)
    demand_slots: int = field(default=1, kw_only=True)
    mshrs: int = field(default=1, kw_only=True)
    targets_per_mshr: int = field(default=1, kw_only=True)
    writeback_slots: int = field(default=1, kw_only=True)
    next_line_prefetch: bool = field(
        default=_defaults.CACHE_NEXT_LINE_PREFETCH, kw_only=True
    )
    prefetcher: Literal["disabled", "next_line", "previous_line"] | None = field(
        default=None, kw_only=True
    )
    tag_ports: ArrayPorts | None = field(default=None, kw_only=True)
    data_ports: ArrayPorts | None = field(default=None, kw_only=True)
    data_latency: Tick = field(default=Tick(0), kw_only=True)


L1Cache = Cache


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
    responses: int = 0
    retries: int = 0
    merged: int = 0
    mshr_full: int = 0
    target_list_full: int = 0
    reserved_way_stalls: int = 0
    writeback_full: int = 0
    writeback_conflicts: int = 0
    prefetches: int = 0
    tag_accesses: int = 0
    data_accesses: int = 0
    tag_wait_ticks: int = 0
    data_wait_ticks: int = 0
    prefetch_hits: int = 0
    prefetch_merges: int = 0
    prefetch_unused: int = 0


@dataclass(frozen=True, slots=True)
class ObservedByte:
    address: Address
    backing: int
    coherent: int


@dataclass(frozen=True, slots=True)
class Interconnect:
    inputs: int
    ranges: Sequence[AddressRange]
    priority: Sequence[int] | None = None
    response_latency: Tick = Tick(0)
    capacity: int | None = field(default=None, kw_only=True)
    forward_latency: Tick = field(default=Tick(0), kw_only=True)
    bandwidth: Bandwidth | None = field(default=None, kw_only=True)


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
class CoreHandle:
    ifetch: RequestOut
    daccess: RequestOut
    timer_interrupt: InterruptIn
    machine_external_interrupt: InterruptIn


@dataclass(frozen=True, slots=True)
class TimerHandle:
    input: TargetIn
    interrupt: InterruptOut


@dataclass(frozen=True, slots=True)
class DmaHandle:
    input: TargetIn
    requests: RequestOut
    interrupt: InterruptOut


@dataclass(frozen=True, slots=True)
class TargetHandle:
    input: TargetIn


@dataclass(frozen=True, slots=True)
class InterconnectHandle:
    inputs: tuple[TargetIn, ...]
    outputs: tuple[RequestOut, ...]


@dataclass(frozen=True, slots=True)
class RunLimit:
    events: int
    ticks: Tick = MAX_TICK
    trace: bool = True
    drain_events: int = DEFAULT_DRAIN_EVENTS


class StopReason(StrEnum):
    SIMULATION_ERROR = "simulation_error"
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
    PAGE_TABLE_READ = "page_table_read"
    WRITE = "write"
    ATOMIC = "atomic"


@dataclass(frozen=True, slots=True)
class Fault:
    reason: str
    pc: Address | None
    addr: Address | None


class TransactionState(StrEnum):
    WITHDRAWN = "withdrawn"
    WAITING = "waiting"
    ACCEPTED = "accepted"
    COMPLETED = "completed"
    DELIVERED = "delivered"


@dataclass(frozen=True, slots=True)
class Transaction:
    parent_id: int | None
    withdrawn_at: Tick | None
    id: int
    source: str
    addr: Address
    kind: AccessKind
    size_bytes: int
    state: TransactionState
    arrived_at: Tick
    attempts: tuple[Tick, ...]
    retries: tuple[Tick, ...]
    accepted_at: Tick | None
    completed_at: Tick | None
    delivered_at: Tick | None
    data: bytes | None
    fault: str | None
    parent_source: str | None = None
    merged_into: tuple[str, int] | None = None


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
class InterconnectCounters:
    accepted: int
    rejected: int
    retries: int
    forwarded: int
    responses: int
    request_bytes: int
    response_bytes: int
    capacity_wait_ticks: int = field(default=0, kw_only=True)
    request_wait_ticks: int = field(default=0, kw_only=True)
    response_wait_ticks: int = field(default=0, kw_only=True)
    forward_ticks: int = field(default=0, kw_only=True)
    round_trip_ticks: int = field(default=0, kw_only=True)


@dataclass(frozen=True, slots=True)
class InterconnectStatistics(InterconnectCounters):
    peak_occupied: int


@dataclass(frozen=True, slots=True)
class StageStatistics:
    valid: int
    idle: int
    advanced: int
    blocked: int
    waiting: int
    flushed: int


@dataclass(frozen=True, slots=True)
class CycleHistogram:
    buckets: dict[str, int]
    total_cycles: int


@dataclass(frozen=True, slots=True)
class OperandStatistics:
    alu_rs1: int
    alu_rs2: int
    load_address: int
    store_address: int
    store_data: int
    branch_rs1: int
    branch_rs2: int
    jalr_target: int


OccupancyBucket = Literal["0", "1", "2", "3", "4", "5_plus"]
CommitSlotName = Literal[
    "retired",
    "terminal",
    "store_full",
    "data_wait",
    "synchronizing",
    "frontend",
    "pipeline",
]


@dataclass(frozen=True, slots=True)
class PipelineStatistics:
    predictions: int
    btb_hits: int
    ras_predictions: int
    ras_errors: int
    direction_errors: int
    target_errors: int
    store_retired: int
    store_completed: int
    wrong_path_fetches: int
    fetch_request_full_cycles: int
    fetch_buffer_full_cycles: int
    fetch_stale_cycles: int
    fetch_empty_cycles: int
    fetch_interval_wait_cycles: int
    fetch_target_wait_cycles: int
    execution_serialized_cycles: int
    store_pending_forwarded: int
    fetch_requests: dict[OccupancyBucket, int]
    fetch_slots: dict[OccupancyBucket, int]
    fetch_stale: dict[OccupancyBucket, int]
    commit_slots: dict[CommitSlotName, int]
    store_full_cycles: int
    store_forwarded: int
    store_partial_wait_cycles: int
    store_lookup_started: int
    store_lookup_wait_cycles: int
    store_order_wait_cycles: int
    store_completion_ticks: Tick
    store_completion: CycleHistogram
    load_completion: CycleHistogram
    load_completed: int
    load_completion_ticks: Tick
    store_occupancy: dict[OccupancyBucket, int]
    edges: int
    stages: dict[Literal["if", "id", "ex", "mem", "wb"], StageStatistics]
    bypass: dict[Literal["mem_alu", "mem_load", "wb_alu", "wb_load"], OperandStatistics]
    commit_gap: CycleHistogram
    recovery: CycleHistogram
    load_ready_blocked: int
    load_dependency_wait: int
    conditional_branches: int
    conditional_redirects: int
    jal: int
    jalr: int
    recovery_started: int
    recovery_completed: int


@dataclass(frozen=True, slots=True)
class OutOfOrderStatistics:
    cycles: int
    dispatched: int
    committed: int
    branch_redirects: int
    trap_wait_cycles: int
    fetch_trap_wait_cycles: int
    squash_cycles: int
    squashed: int
    rob_full_cycles: int
    issue_queue_full_cycles: int
    load_queue_full_cycles: int
    store_queue_full_cycles: int
    physical_register_full_cycles: int
    fetch_wait_cycles: int
    fetch_walk_wait_cycles: int
    fetch_lookup_wait_cycles: int
    fetch_paused_cycles: int
    fetch_queue_full_cycles: int
    serializing_cycles: int
    fetch_queue_empty_cycles: int
    issue_idle_cycles: int
    issue_stalled_cycles: int
    memory_order_wait_events: int
    memory_order_violations: int
    fu_wait_events: int
    writeback_stalled_cycles: int
    store_set_predictions: int
    store_set_wait_events: int
    store_buffer_wait_events: int
    load_forwarded: int
    loads_sent: int
    loads_completed: int
    fetched: int
    invalidated: int
    restart_wait_cycles: int
    loads_cancelled: int
    alu_unit_cycles: int
    multiply_divide_unit_cycles: int
    memory_unit_cycles: int
    decoded: int
    iew_dispatched: int
    issued: int
    writebacks: int
    decode_blocked_cycles: int
    dispatch_full_cycles: int
    commit_wait_cycles: int
    stores_committed: int
    store_writes_sent: int
    store_writes_completed: int
    rob_occupancy: CycleHistogram
    issue_queue_occupancy: CycleHistogram
    load_queue_occupancy: CycleHistogram
    store_queue_occupancy: CycleHistogram
    store_buffer_occupancy: CycleHistogram
    fetch_queue_occupancy: CycleHistogram


@dataclass(frozen=True, slots=True)
class TranslationStatistics:
    itlb_hits: int
    itlb_misses: int
    itlb_invalidations: int
    dtlb_hits: int
    dtlb_misses: int
    dtlb_invalidations: int
    ptw_started: int
    ptw_pte_reads: int
    ptw_4k_leaves: int
    ptw_2m_leaves: int
    ptw_1g_leaves: int
    ptw_ad_updates: int
    ptw_cas_retries: int
    ptw_stale: int
    ptw_ticks: Tick


@dataclass(frozen=True, slots=True)
class CpuStatistics:
    fetch_stall_ticks: Tick
    data_stall_ticks: Tick
    load_use_stall_ticks: Tick
    control_stall_ticks: Tick
    arithmetic_stall_ticks: Tick
    csr_serialization_ticks: Tick
    branches: int
    redirects: int
    discarded_fetches: int
    instruction_syncs: int
    instruction_sync_completed: int
    instruction_sync_ticks: Tick
    wfi_wait_ticks: Tick
    wfi_wakeups: int
    pipeline: PipelineStatistics | None = None
    translation: TranslationStatistics | None = None
    out_of_order: OutOfOrderStatistics | None = None


@dataclass(frozen=True, slots=True)
class TargetStatistics:
    accepted: int
    rejected: int
    retries: int
    completed: int
    service_ticks: Tick
    completion_latency_ticks: Tick


@dataclass(frozen=True, slots=True)
class NativeDramStatistics:
    reads: int
    writes: int
    read_rejections: int
    write_rejections: int
    completed: int
    forwarded: int
    merged: int
    read_bursts: int
    write_bursts: int
    peak_read_buffer: int
    peak_write_buffer: int
    row_hits: int
    row_misses: int
    row_conflicts: int
    switches: int
    refreshes: int
    refresh_ticks: Tick
    active_powerdown_ticks: Tick
    precharge_powerdown_ticks: Tick
    self_refresh_ticks: Tick
    wait_ticks: Tick
    service_ticks: Tick
    activations: int
    precharges: int
    active_ticks: Tick
    precharge_ticks: Tick
    activation_energy_pj: int
    precharge_energy_pj: int
    read_energy_pj: int
    write_energy_pj: int
    refresh_energy_pj: int
    background_energy_pj: int
    energy_pj: int
    average_power_uw: int


@dataclass(frozen=True, slots=True)
class DramStatistics:
    cycles: int
    read_bursts: int
    write_bursts: int
    rejected_bursts: int
    completed_bursts: int
    synchronous_completions: int


@dataclass(frozen=True, slots=True)
class HopStatistics:
    first_attempts: int
    retries: int
    rejected: int
    accepted: int
    responses: int


@dataclass(frozen=True, slots=True)
class PortStatistics(HopStatistics):
    submitted: int
    withdrawn: int
    completed: int
    delivered: int
    invalidated: int
    late_responses: int
    pending_begin: int
    pending_end: int
    inflight_begin: int
    inflight_end: int
    returning_begin: int
    returning_end: int
    admission_ticks: Tick
    service_ticks: Tick
    delivery_ticks: Tick
    response_rejected: int = 0
    response_retries: int = 0


@dataclass(frozen=True, slots=True, kw_only=True)
class TransportStatistics:
    ports: dict[str, PortStatistics] = field(default_factory=dict)
    hops: dict[str, HopStatistics] = field(default_factory=dict)


@dataclass(frozen=True, slots=True)
class LayerStatistics(TransportStatistics):
    cpus: dict[str, CpuStatistics] = field(default_factory=dict)
    caches: dict[str, CacheStatistics] = field(default_factory=dict)
    interconnects: dict[str, InterconnectCounters] = field(default_factory=dict)
    targets: dict[str, TargetStatistics] = field(default_factory=dict)
    transactions: dict[str, int] = field(default_factory=dict)
    native_drams: dict[str, NativeDramStatistics] = field(default_factory=dict)
    drams: dict[str, DramStatistics] = field(default_factory=dict)


@dataclass(frozen=True, slots=True)
class RunFailure:
    component: str
    source: int
    id: int
    address: Address
    writeback_address: Address | None
    message: str


class Privilege(StrEnum):
    MACHINE = "machine"
    SUPERVISOR = "supervisor"
    USER = "user"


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
    layers: LayerStatistics = field(default_factory=LayerStatistics)
    region_layers: tuple[LayerStatistics, ...] = ()
    measurement_end: Tick = Tick(0)
    outstanding: int = 0
    drain_complete: bool = True
    failure: RunFailure | None = None
    cache_transfers: tuple[Transaction, ...] = ()
    transport_totals: TransportStatistics = field(default_factory=TransportStatistics)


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
