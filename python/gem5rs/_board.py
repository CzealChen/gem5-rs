from __future__ import annotations

import json
from dataclasses import asdict, dataclass
from itertools import count
from types import TracebackType
from typing import Protocol, Self, overload

from . import _native
from ._types import (
    DEFAULT_DRAIN_EVENTS,
    MAX_TICK,
    BlockingCore,
    Cache,
    CacheHandle,
    CoreHandle,
    DmaHandle,
    DualBankRam,
    Exit,
    FiveStageCore,
    FixedPriorityQosPolicy,
    FixedRam,
    Interconnect,
    InterconnectHandle,
    InterruptIn,
    InterruptOut,
    MachineTimer,
    MemoryMover,
    NativeDram,
    OutOfOrderCore,
    ProportionalFairQosPolicy,
    RamulatorRam,
    Read,
    RequestorHandle,
    RequestOut,
    RunLimit,
    RunResult,
    SimpleUart,
    SimulatedTimerClock,
    TargetHandle,
    TargetIn,
    Tick,
    TimerHandle,
    Traffic,
    Write,
    _CoreConfig,
)
from ._wire import decode_result

type _Model = (
    Traffic
    | Cache
    | FixedRam
    | RamulatorRam
    | NativeDram
    | DualBankRam
    | Exit
    | SimpleUart
    | BlockingCore
    | FiveStageCore
    | OutOfOrderCore
    | Interconnect
    | MachineTimer
    | MemoryMover
)
type _Handle = (
    CacheHandle
    | CoreHandle
    | RequestorHandle
    | TargetHandle
    | InterconnectHandle
    | TimerHandle
    | DmaHandle
)

_graph_ids = count(1)


def _operation(operation: Read | Write) -> dict[str, object]:
    if isinstance(operation, Read):
        return {
            "kind": "read",
            "at": operation.at,
            "addr": operation.addr,
            "size_bytes": operation.size_bytes,
        }
    return {
        "kind": "write",
        "at": operation.at,
        "addr": operation.addr,
        "data": list(operation.data),
    }


def _qos_policy(
    policy: FixedPriorityQosPolicy | ProportionalFairQosPolicy | None,
) -> dict[str, object] | None:
    if policy is None:
        return None
    if isinstance(policy, FixedPriorityQosPolicy):
        return {
            "kind": "fixed_priority",
            "requestor_priorities": [
                list(item) for item in policy.requestor_priorities.items()
            ],
            "default_priority": policy.default_priority,
        }
    return {
        "kind": "proportional_fair",
        "requestor_scores": [list(item) for item in policy.requestor_scores.items()],
        "weight": policy.weight,
    }


def _node(model: _Model) -> dict[str, object]:
    match model:
        case Cache():
            if model.prefetcher is not None and model.next_line_prefetch:
                raise _native.ConfigurationError(
                    "choose prefetcher or next_line_prefetch"
                )
            return {
                "kind": "cache",
                "config": {
                    "start": model.coverage.start,
                    "size_bytes": model.coverage.size_bytes,
                    "read_only": model.read_only,
                    "line_bytes": model.line_bytes,
                    "sets": model.sets,
                    "ways": model.ways,
                    **(
                        {"replacement": model.replacement}
                        if model.replacement is not None
                        else {}
                    ),
                    "demand_slots": model.demand_slots,
                    "mshrs": model.mshrs,
                    "targets_per_mshr": model.targets_per_mshr,
                    "writeback_slots": model.writeback_slots,
                    **(
                        {"next_line_prefetch": model.next_line_prefetch}
                        if model.prefetcher is None
                        else {"prefetcher": model.prefetcher}
                    ),
                    "tag_ports": asdict(model.tag_ports)
                    if model.tag_ports is not None
                    else None,
                    "data_ports": asdict(model.data_ports)
                    if model.data_ports is not None
                    else None,
                    "data_latency": model.data_latency,
                    "lookup_latency": model.lookup_latency,
                    "response_latency": model.response_latency,
                    "bypass_latency": model.bypass_latency,
                    "install_latency": model.install_latency,
                    "observe": list(model.observe),
                },
            }
        case Traffic(operations):
            return {
                "kind": "traffic",
                "operations": [_operation(op) for op in operations],
                "priority": model.priority,
            }
        case FixedRam(size_bytes, latency, capacity):
            return {
                "kind": "fixed_ram",
                "issue_interval": model.issue_interval,
                "bandwidth": asdict(model.bandwidth)
                if model.bandwidth is not None
                else None,
                "size_bytes": size_bytes,
                "latency": latency,
                "capacity": capacity,
            }
        case RamulatorRam(size_bytes, ticks_per_second, preset):
            return {
                "kind": "ramulator",
                "size_bytes": size_bytes,
                "ticks_per_second": ticks_per_second,
                "preset": preset.value,
            }
        case NativeDram(size_bytes, ticks_per_second):
            return {
                "kind": "native_dram",
                "size_bytes": size_bytes,
                "ticks_per_second": ticks_per_second,
                "preset": model.preset.value,
                "ranks_per_channel": model.ranks_per_channel,
                "channels": model.channels,
                **(
                    {"page_policy": model.page_policy.value}
                    if model.page_policy is not None
                    else {}
                ),
                **(
                    {"max_accesses_per_row": model.max_accesses_per_row}
                    if model.max_accesses_per_row is not None
                    else {}
                ),
                "address_mapping": model.address_mapping.value,
                "enable_dram_powerdown": model.enable_dram_powerdown,
                "qos_priorities": model.qos_priorities,
                **(
                    {"qos_policy": _qos_policy(model.qos_policy)}
                    if model.qos_policy is not None
                    else {}
                ),
                **(
                    {"controller": asdict(model.controller)}
                    if model.controller is not None
                    else {}
                ),
            }
        case DualBankRam(size_bytes, latency, bank_bytes):
            return {
                "kind": "dual_bank_ram",
                "size_bytes": size_bytes,
                "latency": latency,
                "bank_bytes": bank_bytes,
            }
        case Exit(addr, width_bytes):
            return {"kind": "exit", "addr": addr, "width_bytes": width_bytes}
        case SimpleUart(addr, size_bytes, latency):
            return {
                "kind": "simple_uart",
                "addr": addr,
                "size_bytes": size_bytes,
                "latency": latency,
            }
        case MemoryMover(addr, latency, shared, window):
            return {
                "kind": "memory_mover",
                "addr": addr,
                "latency": latency,
                "shared": asdict(shared),
                "window": window,
            }
        case MachineTimer(addr, clock, latency):
            clock_config: dict[str, object]
            if isinstance(clock, SimulatedTimerClock):
                clock_config = {"kind": "simulated", "tick_period": clock.tick_period}
            else:
                clock_config = {"kind": "wall", "frequency_hz": clock.frequency_hz}
            return {
                "kind": "machine_timer",
                "addr": addr,
                "clock": clock_config,
                "latency": latency,
            }
        case _CoreConfig(
            elf, stack_pointer, cycle, experiment, stack_bytes, difftest, machine_mode
        ):
            return {
                "kind": "core",
                "five_stage": isinstance(model, FiveStageCore),
                **(
                    {"pipeline_config": asdict(model.pipeline)}
                    if isinstance(model, FiveStageCore)
                    else {}
                ),
                **(
                    {"out_of_order": asdict(model.out_of_order)}
                    if isinstance(model, OutOfOrderCore)
                    else {}
                ),
                "machine_mode": machine_mode,
                "sv39": asdict(model.sv39) if model.sv39 is not None else None,
                "elf": list(elf),
                "stack_pointer": stack_pointer,
                "cycle": cycle,
                "experiment": asdict(experiment) if experiment is not None else None,
                "stack_bytes": stack_bytes,
                "difftest": asdict(difftest) if difftest is not None else None,
            }
        case Interconnect(inputs, ranges, priority, response_latency):
            return {
                "kind": "interconnect",
                "response_latency": response_latency,
                "capacity": model.capacity,
                "forward_latency": model.forward_latency,
                "bandwidth": asdict(model.bandwidth)
                if model.bandwidth is not None
                else None,
                "inputs": inputs,
                "ranges": [
                    {"start": window.start, "size_bytes": window.size_bytes}
                    for window in ranges
                ],
                "priority": list(range(inputs) if priority is None else priority),
            }


def _endpoint(
    port: RequestOut | TargetIn | InterruptOut | InterruptIn,
) -> dict[str, int]:
    return {"graph_id": port._graph_id, "node": port._node, "port": port._port}


class Board:
    """Declare models and connect their request outputs to target inputs."""

    def __init__(self) -> None:
        self._graph_id = next(_graph_ids)
        self._nodes: list[dict[str, object]] = []
        self._connections: list[dict[str, dict[str, int]]] = []
        self._interrupt_connections: list[dict[str, dict[str, int]]] = []

    @overload
    def add(self, model: Cache, *, name: str | None = None) -> CacheHandle: ...

    @overload
    def add(self, model: Traffic, *, name: str | None = None) -> RequestorHandle: ...

    @overload
    def add(
        self,
        model: BlockingCore | FiveStageCore | OutOfOrderCore,
        *,
        name: str | None = None,
    ) -> CoreHandle: ...

    @overload
    def add(self, model: MemoryMover, *, name: str | None = None) -> DmaHandle: ...

    @overload
    def add(self, model: MachineTimer, *, name: str | None = None) -> TimerHandle: ...

    @overload
    def add(
        self,
        model: FixedRam | NativeDram | DualBankRam | RamulatorRam | Exit | SimpleUart,
        *,
        name: str | None = None,
    ) -> TargetHandle: ...

    @overload
    def add(
        self, model: Interconnect, *, name: str | None = None
    ) -> InterconnectHandle: ...

    def add(self, model: _Model, *, name: str | None = None) -> _Handle:
        """Add a model instance and return its typed ports."""
        index = len(self._nodes)
        node = _node(model)
        node["name"] = f"{node['kind']}[{index}]" if name is None else name
        graph_id = self._graph_id
        handle: _Handle
        if isinstance(model, Cache):
            handle = CacheHandle(
                TargetIn(graph_id, index, 0), RequestOut(graph_id, index, 0)
            )
        elif isinstance(model, _CoreConfig):
            handle = CoreHandle(
                RequestOut(graph_id, index, 0),
                RequestOut(graph_id, index, 1),
                InterruptIn(graph_id, index, 0),
                InterruptIn(graph_id, index, 1),
            )
        elif isinstance(model, MemoryMover):
            handle = DmaHandle(
                TargetIn(graph_id, index, 0),
                RequestOut(graph_id, index, 0),
                InterruptOut(graph_id, index, 0),
            )
        elif isinstance(model, MachineTimer):
            handle = TimerHandle(
                TargetIn(graph_id, index, 0), InterruptOut(graph_id, index, 0)
            )
        elif isinstance(model, Traffic):
            handle = RequestorHandle(RequestOut(graph_id, index, 0))
        elif isinstance(model, Interconnect):
            handle = InterconnectHandle(
                tuple(TargetIn(graph_id, index, i) for i in range(model.inputs)),
                tuple(RequestOut(graph_id, index, i) for i in range(len(model.ranges))),
            )
        else:
            handle = TargetHandle(TargetIn(graph_id, index, 0))
        self._nodes.append(node)
        return handle

    def connect(self, source: RequestOut, target: TargetIn) -> None:
        """Connect a request output to a target input."""
        if not isinstance(source, RequestOut) or not isinstance(target, TargetIn):
            raise TypeError("connect expects a request output and a target input")
        self._connections.append(
            {"source": _endpoint(source), "target": _endpoint(target)}
        )

    def connect_interrupt(self, source: InterruptOut, target: InterruptIn) -> None:
        """Connect a machine timer's interrupt level to a core."""
        if not isinstance(source, InterruptOut) or not isinstance(target, InterruptIn):
            raise TypeError("connect_interrupt expects an interrupt output and input")
        self._interrupt_connections.append(
            {"source": _endpoint(source), "target": _endpoint(target)}
        )

    def build(self) -> Machine:
        """Validate and snapshot the current topology."""
        graph = json.dumps(
            {
                "graph_id": self._graph_id,
                "nodes": self._nodes,
                "connections": self._connections,
                "interrupt_connections": self._interrupt_connections,
            }
        )
        return _Machine(_native.build(graph))


@dataclass(frozen=True, slots=True)
class Paused:
    events: int
    tick: Tick


@dataclass(frozen=True, slots=True)
class Simulation:
    _instance: _native.Simulation

    def checkpoint(self) -> bytes:
        return self._instance.checkpoint()

    def drain(self, *, events: int) -> Paused | RunResult:
        if not 0 <= events < 1 << 64:
            raise _native.ConfigurationError(
                "drain budget must fit an unsigned 64-bit count"
            )
        return self._outcome(self._instance.drain(events))

    def advance(self, *, events: int, until: Tick = MAX_TICK) -> Paused | RunResult:
        if not 0 <= events < 1 << 64 or not 0 <= until < 1 << 64:
            raise _native.ConfigurationError(
                "simulation bounds must fit unsigned 64-bit counts"
            )
        return self._outcome(self._instance.advance(events, until))

    @staticmethod
    def _outcome(state: tuple[int, int] | str) -> Paused | RunResult:
        if isinstance(state, str):
            return _result(state)
        return Paused(state[0], Tick(state[1]))

    def close(self) -> None:
        self._instance.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self.close()


class Machine(Protocol):
    """A validated topology; each run begins from its initial state."""

    def snapshot(self) -> dict[str, object]: ...

    def restore(self, data: bytes) -> Simulation: ...

    def start(
        self, *, trace: bool = True, drain_events: int = DEFAULT_DRAIN_EVENTS
    ) -> Simulation: ...

    def run(self, limit: RunLimit) -> RunResult:
        """Run until a model stops, events run out, or the budget is reached."""
        ...


@dataclass(frozen=True, slots=True)
class _Machine:
    _configuration: _native.Configuration

    def restore(self, data: bytes) -> Simulation:
        return Simulation(self._configuration.restore(data))

    def start(
        self, *, trace: bool = True, drain_events: int = DEFAULT_DRAIN_EVENTS
    ) -> Simulation:
        if not 0 <= drain_events < 1 << 64:
            raise _native.ConfigurationError(
                "drain_events must fit an unsigned 64-bit count"
            )
        return Simulation(self._configuration.start(trace, drain_events))

    def snapshot(self) -> dict[str, object]:
        value: object = json.loads(self._configuration.snapshot())
        if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
            raise _native.ConfigurationError("invalid configuration snapshot")
        return dict(value)

    def run(self, limit: RunLimit) -> RunResult:
        if not 0 <= limit.events <= (1 << 64) - 1:
            raise _native.ConfigurationError(
                "RunLimit.events must fit an unsigned 64-bit count"
            )
        if not 0 <= limit.ticks <= (1 << 64) - 1:
            raise _native.ConfigurationError(
                "RunLimit.ticks must fit an unsigned 64-bit count"
            )
        if not 0 <= limit.drain_events <= (1 << 64) - 1:
            raise _native.ConfigurationError(
                "RunLimit.drain_events must fit an unsigned 64-bit count"
            )
        payload = self._configuration.run(
            limit.events, limit.ticks, limit.trace, limit.drain_events
        )
        return _result(payload)


def _result(payload: str) -> RunResult:
    try:
        return decode_result(payload)
    except (KeyError, ValueError, TypeError) as error:
        raise _native.SimulationError("Invalid simulation result") from error
