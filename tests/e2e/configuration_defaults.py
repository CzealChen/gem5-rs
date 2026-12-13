import json
from dataclasses import asdict
from pathlib import Path

from gem5rs import (
    Address,
    AddressRange,
    Cache,
    DramControllerConfig,
    P6Boot,
    P6FixedMemory,
    P6NativeMemory,
    PipelineConfig,
    SupervisorPayload,
    Sv39Config,
    Tick,
    _defaults,
    _native,
)


def _boot(memory: P6FixedMemory | P6NativeMemory) -> P6Boot:
    return P6Boot(
        firmware=Path("firmware"),
        dtb=Path("dtb"),
        payload=SupervisorPayload(Path("payload")),
        events=1,
        ticks=Tick(1),
        instructions=1,
        memory=memory,
    )


def _memory(config: P6Boot) -> object:
    payload: object = json.loads(config.configuration_json())
    if not isinstance(payload, dict):
        raise TypeError("configuration must be an object")
    return payload["memory"]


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
    memory = boot.memory
    assert isinstance(memory, P6FixedMemory)
    assert memory == P6FixedMemory() and memory.latency == Tick(
        _defaults.BOOT_RAM_LATENCY
    )
    assert _memory(boot) == {"kind": "fixed", "latency": memory.latency}
    assert native == {
        "boot": {
            "cpu_period": boot.cpu_period,
            "ram_latency": memory.latency,
            "pio_latency": boot.pio_latency,
            "ticks_per_second": boot.ticks_per_second,
        },
        "cache": {
            "next_line_prefetch": Cache(
                AddressRange(Address(0), 4096)
            ).next_line_prefetch
        },
        "pipeline": asdict(PipelineConfig()),
        "performance_pipeline": asdict(PipelineConfig.performance()),
        "sv39": asdict(Sv39Config()),
    }
    explicit = _boot(P6FixedMemory(latency=Tick(1234)))
    assert _memory(explicit) == {"kind": "fixed", "latency": 1234}
    native_memory = _boot(P6NativeMemory())
    assert _memory(native_memory) == {"kind": "native_dram"}
    controller = DramControllerConfig(
        read_buffer=2,
        write_buffer=2,
        write_low_threshold=1,
        write_high_threshold=1,
        min_reads_per_switch=3,
        min_writes_per_switch=4,
        max_parent_requests=8,
        frontend_latency=Tick(10_000),
        backend_latency=Tick(20_000),
    )
    custom = _boot(P6NativeMemory(controller=controller))
    assert _memory(custom) == {
        "kind": "native_dram",
        "controller": asdict(controller),
    }


if __name__ == "__main__":
    check_configuration_defaults()
