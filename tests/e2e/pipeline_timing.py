from dataclasses import replace
from pathlib import Path
from time import perf_counter

from am_benchmark import ROOT, prepare_guest, validate
from bare_metal import architectural_trace, build
from gem5rs import (
    ConfigurationError,
    PipelineConfig,
    RunLimit,
    StopReason,
    Tick,
    am_test_platform,
)
from memory_experiments import reference_models
from spike_trace import compare_trace, run_spike

DYNAMIC = PipelineConfig(fetch_depth=4, btb_entries=64, store_capacity=4)


def probes(directory: Path) -> None:
    elf = (directory / "rv64i.elf").read_bytes()
    for depth in (0, (1 << 64) - 1):
        try:
            build(
                elf,
                Tick(1),
                five_stage=True,
                pipeline=PipelineConfig(fetch_depth=depth),
            )
        except ConfigurationError:
            pass
        else:
            raise AssertionError(f"unsupported request window accepted: {depth}")
    for name in (
        "rv64i",
        "loop",
        "branch_pattern",
        "ifetch_squash",
        "load_use",
        "fence_i",
    ):
        path = directory / f"{name}.elf"
        elf = path.read_bytes()
        spike = run_spike(path)
        configs = (PipelineConfig(), DYNAMIC, replace(DYNAMIC, suspend_idle=True))
        results = [
            build(elf, Tick(17), five_stage=True, l1=True, l2=True, pipeline=c).run(
                RunLimit(100_000)
            )
            for c in configs
        ]
        for result in results:
            assert result.stop_reason == StopReason.EXIT and result.drain_complete
            assert compare_trace(spike, architectural_trace(result)) is None
        if name == "fence_i":
            blocking = build(elf, Tick(17), l1=True, l2=True).run(RunLimit(100_000))
            assert compare_trace(spike, architectural_trace(blocking)) is None
            for result in [blocking, *results]:
                assert result.exit_code == 0
                assert result.layers.cpus["core"].instruction_syncs == 1
                assert result.layers.cpus["core"].instruction_sync_ticks > 0
        awake, asleep = results[1:]
        assert awake.commits == asleep.commits and awake.final_tick == asleep.final_tick
        assert awake.layers == asleep.layers
        assert asleep.stats.events < awake.stats.events
        for limit in (RunLimit(80), RunLimit(100_000, ticks=Tick(31))):
            bounded = build(elf, Tick(17), five_stage=True, pipeline=configs[2]).run(
                limit
            )
            if limit.events == 80:
                assert (
                    bounded.stop_reason == StopReason.EVENT_LIMIT
                    and bounded.stats.events == 80
                )
            else:
                reference = build(elf, Tick(17), five_stage=True, pipeline=DYNAMIC).run(
                    limit
                )
                assert reference.commits == bounded.commits
                assert reference.layers == bounded.layers
    print("P4 ELF traces, response-driven wakeups and hard budgets passed")


def microbench() -> None:
    elf = (ROOT / "tests/baselines/p2/microbench-test.elf").read_bytes()
    platform = am_test_platform()
    model = reference_models(platform)["five-stage"]
    capped = []
    for capped_config in (DYNAMIC, replace(DYNAMIC, suspend_idle=True)):
        machine, limit = prepare_guest(
            elf,
            replace(platform, cpu_period=model.period, instruction_budget=30),
            pipeline=capped_config,
            five_stage=True,
            trace=True,
            ram_latency=Tick(50_000),
        )
        capped.append(machine.run(limit))
    assert all(run.stop_reason == StopReason.INSTRUCTION_LIMIT for run in capped)
    assert capped[0].commits == capped[1].commits and len(capped[0].commits) == 30
    assert capped[0].measurement_end == capped[1].measurement_end
    assert capped[0].layers == capped[1].layers
    previous_work: list[int] | None = None
    awake = None
    for label, config in (
        ("blocking", None),
        ("reference", PipelineConfig()),
        ("sequential", replace(DYNAMIC, btb_entries=0)),
        ("dynamic", DYNAMIC),
        ("suspended", replace(DYNAMIC, suspend_idle=True)),
    ):
        machine, limit = prepare_guest(
            elf,
            replace(platform, cpu_period=model.period),
            five_stage=config is not None,
            pipeline=config,
            resources=model.resources,
            l1=model.l1,
            l2=model.l2,
            ram_latency=model.ram_latency,
            cache_latency=model.cache_latency,
            cache_sets=model.cache_sets,
            cache_line_bytes=model.cache_line_bytes,
            interconnect_capacity=model.interconnect_capacity,
            bus_bandwidth=model.bus_bandwidth,
            memory_bus_bandwidth=model.memory_bus_bandwidth,
        )
        start = perf_counter()
        result = machine.run(limit)
        elapsed = perf_counter() - start
        assert (
            result.exit_code == 0 and result.drain_complete and result.failure is None
        )
        validate(result, "microbench")
        work = [region.committed for region in result.regions]
        assert len(work) == 10
        assert previous_work is None or previous_work == work
        previous_work = work
        stats = result.layers.cpus["cpu"].pipeline
        if config is not None:
            assert stats is not None and stats.store_completed == stats.store_retired
            if config.btb_entries:
                assert stats.btb_hits > 0
            if config.store_capacity:
                assert stats.store_retired > 0
        if label == "dynamic":
            awake = result
        elif label == "suspended":
            assert awake is not None
            assert result.measurement_end == awake.measurement_end
            assert (
                result.regions == awake.regions
                and result.region_layers == awake.region_layers
            )
            assert (
                result.layers == awake.layers
                and result.stats.events < awake.stats.events
            )
        roi = sum(region.end_tick - region.begin_tick for region in result.regions)
        print(
            label,
            result.measurement_end,
            roi,
            result.stats.events,
            round(elapsed, 3),
            flush=True,
        )


if __name__ == "__main__":
    import sys

    probes(Path(sys.argv[1]))
    microbench()
