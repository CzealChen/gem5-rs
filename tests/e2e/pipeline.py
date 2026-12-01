from dataclasses import replace
from typing import assert_type

from am_benchmark import ROOT, prepare_guest
from gem5rs import PipelineStatistics, StageStatistics, Tick, am_test_platform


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
