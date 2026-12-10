from __future__ import annotations

import json
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import ClassVar

from . import _defaults, _native
from ._types import PipelineConfig, RamulatorPreset, RunResult, Sv39Config, Tick
from ._wire import decode_result


@dataclass(frozen=True, slots=True)
class LinuxPayload:
    image: Path
    initramfs: Path


@dataclass(frozen=True, slots=True)
class SupervisorPayload:
    elf: Path


@dataclass(frozen=True, slots=True, kw_only=True)
class P6Boot:
    ticks_per_second: ClassVar[int] = _defaults.BOOT_TICKS_PER_SECOND
    firmware: Path
    dtb: Path
    payload: LinuxPayload | SupervisorPayload
    events: int
    ticks: Tick
    instructions: int
    cpu_period: Tick = field(default_factory=lambda: Tick(_defaults.BOOT_CPU_PERIOD))
    ram_latency: Tick = field(default_factory=lambda: Tick(_defaults.BOOT_RAM_LATENCY))
    pio_latency: Tick = field(default_factory=lambda: Tick(_defaults.BOOT_PIO_LATENCY))
    rx: bytes = b""
    rx_after_tx: bytes = b""
    pipeline: PipelineConfig = field(default_factory=PipelineConfig.performance)
    sv39: Sv39Config = field(default_factory=Sv39Config)
    ramulator: RamulatorPreset | None = None

    def configuration_json(self) -> str:
        payload: dict[str, object]
        if isinstance(self.payload, LinuxPayload):
            payload = {
                "linux": {
                    "image": str(self.payload.image),
                    "initramfs": str(self.payload.initramfs),
                }
            }
        else:
            payload = {"supervisor_elf": str(self.payload.elf)}
        memory: dict[str, object]
        if self.ramulator is None:
            memory = {"ram_latency": self.ram_latency}
        else:
            if self.ram_latency != _defaults.BOOT_RAM_LATENCY:
                raise ValueError("ram_latency applies to the fixed RAM backend")
            memory = {"ramulator": self.ramulator.value}
        return json.dumps(
            {
                "firmware": str(self.firmware),
                "dtb": str(self.dtb),
                "payload": payload,
                "cpu_period": self.cpu_period,
                **memory,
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
