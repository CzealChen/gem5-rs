from __future__ import annotations

import json
from dataclasses import asdict, dataclass, field
from pathlib import Path

from . import _native
from ._types import PipelineConfig, RunResult, Sv39Config, Tick
from ._wire import decode_result

_ONE_TICK = Tick(1)


@dataclass(frozen=True, slots=True)
class LinuxPayload:
    image: Path
    initramfs: Path


@dataclass(frozen=True, slots=True)
class SupervisorPayload:
    elf: Path


@dataclass(frozen=True, slots=True, kw_only=True)
class P6Boot:
    firmware: Path
    dtb: Path
    payload: LinuxPayload | SupervisorPayload
    events: int
    ticks: Tick
    instructions: int
    cpu_period: Tick = _ONE_TICK
    ram_latency: Tick = _ONE_TICK
    pio_latency: Tick = _ONE_TICK
    rx: bytes = b""
    rx_after_tx: bytes = b""
    pipeline: PipelineConfig = field(default_factory=PipelineConfig)
    sv39: Sv39Config = field(default_factory=Sv39Config)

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
        return json.dumps(
            {
                "firmware": str(self.firmware),
                "dtb": str(self.dtb),
                "payload": payload,
                "cpu_period": self.cpu_period,
                "ram_latency": self.ram_latency,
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
