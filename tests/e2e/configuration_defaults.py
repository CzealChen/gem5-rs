import json
from dataclasses import asdict, replace

from am_benchmark import ROOT, prepare_guest
from gem5rs import (
    Address,
    AddressRange,
    Cache,
    ConfigurationError,
    OutOfOrderConfig,
    PipelineConfig,
    Sv39Config,
    _native,
    am_test_platform,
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
        "minimal_out_of_order": asdict(OutOfOrderConfig.minimal()),
        "pipeline": asdict(PipelineConfig()),
        "performance_pipeline": asdict(PipelineConfig.performance()),
        "sv39": asdict(Sv39Config()),
    }


def check_out_of_order_positional_arguments() -> None:
    frontend = (8, 16, 8, 4, 4, 4, 4)
    delays = (1, 1, 2, 1, 1, 1)
    execution = (3, 2, 1, True, 1, 3, True, 20, False, 2, 2, 2)
    window = (32, 16, 8, 8, 64, 4, 2)
    args = frontend + delays + execution + window + (128,)
    config = OutOfOrderConfig(*args)
    assert config.wb_width == 3
    assert config.btb_entries == 128
    assert (config.trap_latency, config.fetch_trap_latency) == (13, 1)
    assert config.squash_width is None
    assert config.lsq_dep_check_shift == 4
    assert OutOfOrderConfig.minimal().lsq_dep_check_shift == 0
    for preset, delay in ((config, 1), (OutOfOrderConfig.minimal(), 0)):
        assert (
            preset.rename_to_rob_delay,
            preset.iew_to_rename_delay,
            preset.commit_to_rename_delay,
            preset.commit_to_iew_delay,
            preset.issue_to_execute_delay,
        ) == (delay, delay, delay, delay, delay)


def check_out_of_order_boundaries() -> None:
    elf = (ROOT / "tests/baselines/p2/microbench-test.elf").read_bytes()
    platform = am_test_platform()
    valid = OutOfOrderConfig(
        divide_units=2,
        physical_registers=33,
        squash_width=1,
        rename_to_rob_delay=0,
        iew_to_rename_delay=2,
        commit_to_rename_delay=3,
        commit_to_iew_delay=4,
        issue_to_execute_delay=5,
        trap_latency=3,
        fetch_trap_latency=2,
        fetch_buffer_bytes=4,
        direction_entries=8,
        history_bits=2,
        lsq_dep_check_shift=63,
        ssit_entries=8,
        ssit_assoc=2,
    )
    machine, _ = prepare_guest(elf, platform, out_of_order=valid)
    instances = machine.snapshot()["instances"]
    assert isinstance(instances, dict)
    assert instances["cpu"]["out_of_order"] == asdict(valid)
    for field, invalid in (
        ("divide_units", replace(valid, divide_units=0)),
        ("physical_registers", replace(valid, physical_registers=32)),
        ("fetch_buffer_bytes", replace(valid, fetch_buffer_bytes=3)),
        ("history_bits", replace(valid, direction_entries=0)),
        ("rename_to_rob_delay", replace(valid, rename_to_rob_delay=2**63)),
        ("iew_to_rename_delay", replace(valid, iew_to_rename_delay=2**63)),
        ("commit_to_rename_delay", replace(valid, commit_to_rename_delay=2**63)),
        ("commit_to_iew_delay", replace(valid, commit_to_iew_delay=2**63)),
        ("issue_to_execute_delay", replace(valid, issue_to_execute_delay=2**63)),
        ("trap_latency", replace(valid, trap_latency=2**63)),
        ("fetch_trap_latency", replace(valid, fetch_trap_latency=2**63)),
        ("squash_width", replace(valid, squash_width=0)),
        ("ssit_assoc", replace(valid, ssit_assoc=3)),
        ("lsq_dep_check_shift", replace(valid, lsq_dep_check_shift=64)),
    ):
        try:
            prepare_guest(elf, platform, out_of_order=invalid)
        except ConfigurationError as exc:
            assert field in str(exc), exc
        else:
            raise AssertionError(field)


if __name__ == "__main__":
    check_configuration_defaults()
    check_out_of_order_positional_arguments()
    check_out_of_order_boundaries()
