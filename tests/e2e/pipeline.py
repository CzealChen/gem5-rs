from dataclasses import replace
from typing import assert_type

from am_benchmark import ROOT, prepare_guest
from gem5rs import (
    OutOfOrderConfig,
    OutOfOrderStatistics,
    PipelineStatistics,
    StageStatistics,
    Tick,
    am_test_platform,
)
from gem5rs._wire import _ooo_histogram


def check_ooo_statistics() -> None:
    elf = (ROOT / "tests/baselines/p2/microbench-test.elf").read_bytes()
    config = OutOfOrderConfig()
    machine, limit = prepare_guest(
        elf,
        replace(am_test_platform(), cpu_period=Tick(1000)),
        out_of_order=config,
        l1=True,
        ram_latency=Tick(1000),
        cache_latency=Tick(1000),
    )
    result = machine.run(limit)
    assert result.exit_code == 0 and result.fault is None
    assert len(result.region_layers) == len(result.regions) == 10
    for port in result.transport_totals.ports.values():
        assert port.submitted == port.accepted + port.withdrawn
        assert port.accepted == port.completed == port.delivered
        assert port.invalidated == port.late_responses
        assert port.response_rejected == port.response_retries == 0
    for layers in (result.layers, *result.region_layers):
        assert {"cpu.0", "cpu.1"} <= layers.ports.keys()
        for port in layers.ports.values():
            assert (
                port.pending_begin + port.submitted
                == port.accepted + port.withdrawn + port.pending_end
            )
            assert (
                port.inflight_begin + port.accepted
                == port.delivered + port.inflight_end
            )
            assert (
                port.returning_begin + port.completed
                == port.delivered + port.returning_end
            )
        cpu = layers.cpus["cpu"]
        stats = cpu.out_of_order
        assert cpu.pipeline is None and stats is not None
        assert_type(stats, OutOfOrderStatistics)
        for histogram in (
            stats.rob_occupancy,
            stats.issue_queue_occupancy,
            stats.load_queue_occupancy,
            stats.store_queue_occupancy,
            stats.store_buffer_occupancy,
            stats.fetch_queue_occupancy,
        ):
            assert (
                sum(histogram.buckets.values())
                == histogram.total_cycles
                == stats.cycles
            )
        assert 0 < stats.alu_unit_cycles <= stats.cycles * config.alu_units
        assert (
            stats.multiply_divide_unit_cycles
            <= stats.cycles * config.multiply_divide_units
        )
        assert stats.memory_unit_cycles <= stats.cycles * config.memory_units
        sq = stats.store_queue_occupancy.buckets
        buffered = stats.store_buffer_occupancy.buckets
        assert config.store_queue_entries == 32
        assert sq["33_64"] == sq["65_plus"] == 0
        assert buffered["33_64"] == buffered["65_plus"] == 0
        assert sq["0"] <= buffered["0"]
        assert stats.issue_idle_cycles + stats.issue_stalled_cycles < stats.cycles
    for region, layers in zip(result.regions, result.region_layers, strict=True):
        stats = layers.cpus["cpu"].out_of_order
        assert stats is not None and stats.committed == region.committed
    stats = result.layers.cpus["cpu"].out_of_order
    assert stats is not None
    assert stats.loads_sent == stats.loads_completed + stats.loads_cancelled
    assert (
        stats.store_writes_completed
        <= stats.store_writes_sent
        <= stats.stores_committed
    )
    assert (
        stats.stores_committed - stats.store_writes_completed
        <= config.store_queue_entries
    )
    counters = {
        f"ooo.rob.{key}": value for key, value in stats.rob_occupancy.buckets.items()
    }
    counters.update({"ooo.cycles": stats.cycles, "ooo.rob_cycles": stats.cycles + 1})
    try:
        _ooo_histogram(counters, "rob")
    except ValueError:
        pass
    else:
        raise AssertionError("inconsistent sample count accepted")
    del counters["ooo.rob.0"]
    try:
        _ooo_histogram(counters, "rob")
    except KeyError as error:
        assert error.args == ("ooo.rob.0",)
    else:
        raise AssertionError("missing bucket accepted")
    print("OOO public statistics: whole run and ROI histograms passed")


def check_pipeline_statistics() -> None:
    elf = (ROOT / "tests/baselines/p2/microbench-test.elf").read_bytes()
    machine, limit = prepare_guest(
        elf,
        replace(am_test_platform(), cpu_period=Tick(1000)),
        five_stage=True,
        l1=True,
        ram_latency=Tick(1000),
        cache_latency=Tick(1000),
    )
    result = machine.run(limit)
    assert result.exit_code == 0 and result.fault is None
    assert len(result.region_layers) == len(result.regions) == 10
    for layers in (result.layers, *result.region_layers):
        pipeline = layers.cpus["cpu"].pipeline
        assert pipeline is not None
        assert_type(pipeline, PipelineStatistics)
        assert_type(pipeline.stages["ex"], StageStatistics)
        for stage in pipeline.stages.values():
            assert stage.valid + stage.idle == pipeline.edges
            assert stage.valid == (
                stage.advanced + stage.blocked + stage.waiting + stage.flushed
            )
        assert sum(pipeline.recovery.buckets.values()) == pipeline.recovery_completed
        assert pipeline.load_ready_blocked == 0
    for region, layers in zip(result.regions, result.region_layers, strict=True):
        pipeline = layers.cpus["cpu"].pipeline
        assert pipeline is not None
        assert sum(pipeline.commit_gap.buckets.values()) == region.committed - 1
    print("Pipeline public statistics: stage partitions and ROI histograms passed")


if __name__ == "__main__":
    check_pipeline_statistics()
    check_ooo_statistics()
