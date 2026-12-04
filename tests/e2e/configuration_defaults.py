import json
from dataclasses import asdict

from gem5rs import PipelineConfig, Sv39Config, _native


def check_configuration_defaults() -> None:
    native: object = json.loads(_native.configuration_defaults())
    assert native == {
        "pipeline": asdict(PipelineConfig()),
        "sv39": asdict(Sv39Config()),
    }


if __name__ == "__main__":
    check_configuration_defaults()
