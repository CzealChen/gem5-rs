import json
from dataclasses import asdict

from gem5rs import (
    Address,
    AddressRange,
    Cache,
    OutOfOrderConfig,
    PipelineConfig,
    Sv39Config,
    _native,
)


def check_configuration_defaults() -> None:
    native: object = json.loads(_native.configuration_defaults())
    assert native == {
        "cache": {
            "next_line_prefetch": Cache(
                AddressRange(Address(0), 4096)
            ).next_line_prefetch
        },
        "out_of_order": asdict(OutOfOrderConfig()),
        "pipeline": asdict(PipelineConfig()),
        "performance_pipeline": asdict(PipelineConfig.performance()),
        "sv39": asdict(Sv39Config()),
    }


if __name__ == "__main__":
    check_configuration_defaults()
