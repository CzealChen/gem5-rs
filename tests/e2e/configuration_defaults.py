import json
from dataclasses import asdict
from pathlib import Path

from gem5rs import P6Boot, PipelineConfig, SupervisorPayload, Sv39Config, Tick, _native


def check_configuration_defaults() -> None:
    native: object = json.loads(_native.configuration_defaults())
    boot = P6Boot(
        firmware=Path("firmware"),
        dtb=Path("dtb"),
        payload=SupervisorPayload(Path("payload")),
        events=1,
        ticks=Tick(1),
        instructions=1,
    )
    assert boot.pipeline == PipelineConfig.performance()
    assert native == {
        "boot": {
            "cpu_period": boot.cpu_period,
            "ram_latency": boot.ram_latency,
            "pio_latency": boot.pio_latency,
            "ticks_per_second": boot.ticks_per_second,
        },
        "pipeline": asdict(PipelineConfig()),
        "performance_pipeline": asdict(PipelineConfig.performance()),
        "sv39": asdict(Sv39Config()),
    }


if __name__ == "__main__":
    check_configuration_defaults()
