from __future__ import annotations

import json
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import ClassVar

from . import _defaults, _native
from ._board import Simulation
from ._types import (
    DEFAULT_DRAIN_EVENTS,
    DramControllerConfig,
    PipelineConfig,
    RamulatorPreset,
    RunResult,
    Sv39Config,
    Tick,
)
from ._wire import decode_result


@dataclass(frozen=True, slots=True)
class LinuxPayload:
    image: Path
    initramfs: Path | None = None


@dataclass(frozen=True, slots=True)
class SupervisorPayload:
    elf: Path


@dataclass(frozen=True, slots=True, kw_only=True)
class P6FixedMemory:
    latency: Tick = field(default_factory=lambda: Tick(_defaults.BOOT_RAM_LATENCY))


@dataclass(frozen=True, slots=True, kw_only=True)
class P6NativeMemory:
    controller: DramControllerConfig | None = None


@dataclass(frozen=True, slots=True, kw_only=True)
class P6Boot:
    ticks_per_second: ClassVar[int] = _defaults.BOOT_TICKS_PER_SECOND
    firmware: Path
    dtb: Path
    payload: LinuxPayload | SupervisorPayload
    events: int
    ticks: Tick
    instructions: int
    disk: Path | None = None
    cpu_period: Tick = field(default_factory=lambda: Tick(_defaults.BOOT_CPU_PERIOD))
    memory: P6FixedMemory | P6NativeMemory | RamulatorPreset = field(
        default_factory=P6FixedMemory
    )
    pio_latency: Tick = field(default_factory=lambda: Tick(_defaults.BOOT_PIO_LATENCY))
    rx: bytes = b""
    rx_after_tx: bytes = b""
    pipeline: PipelineConfig = field(default_factory=PipelineConfig.performance)
    sv39: Sv39Config = field(default_factory=Sv39Config)

    def configuration_json(self) -> str:
        payload: dict[str, object]
        if isinstance(self.payload, LinuxPayload):
            payload = {
                "linux": {
                    "image": str(self.payload.image),
                    "initramfs": str(self.payload.initramfs)
                    if self.payload.initramfs is not None
                    else None,
                }
            }
        else:
            payload = {"supervisor_elf": str(self.payload.elf)}
        memory: dict[str, object]
        if isinstance(self.memory, P6FixedMemory):
            memory = {"kind": "fixed", "latency": self.memory.latency}
        elif isinstance(self.memory, RamulatorPreset):
            memory = {"kind": "ramulator", "preset": self.memory.value}
        elif self.memory.controller is None:
            memory = {"kind": "native_dram"}
        else:
            memory = {
                "kind": "native_dram",
                "controller": asdict(self.memory.controller),
            }
        return json.dumps(
            {
                "firmware": str(self.firmware),
                "dtb": str(self.dtb),
                "disk": str(self.disk) if self.disk is not None else None,
                "payload": payload,
                "cpu_period": self.cpu_period,
                "memory": memory,
                "pio_latency": self.pio_latency,
                "events": self.events,
                "ticks": self.ticks,
                "instructions": self.instructions,
                "pipeline": asdict(self.pipeline),
                "sv39": asdict(self.sv39),
                "rx": list(self.rx),
                "rx_after_tx": list(self.rx_after_tx),
            }
        )

    def run(self) -> RunResult:
        return decode_result(_native.p6_boot(self.configuration_json()))

    def start(self, *, trace: bool = False) -> Simulation:
        machine = _native.p6_configure(self.configuration_json())
        return Simulation(machine.start(trace, DEFAULT_DRAIN_EVENTS))

    def restore(self, data: bytes) -> Simulation:
        machine = _native.p6_configure(self.configuration_json())
        return Simulation(machine.restore(data))
