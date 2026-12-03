from pathlib import Path
from sys import argv

from am_benchmark import ROOT, prepare_guest
from gem5rs import DifftestConfig, PipelineConfig, StopReason, Tick, am_test_platform


def check(elf_path: Path, machine_mode: bool) -> None:
    elf = elf_path.read_bytes()
    reference = DifftestConfig(str(ROOT / "target/spike/adapter"))
    for five_stage in (False, True):
        for cached in (False, True):
            machine, limits = prepare_guest(
                elf,
                am_test_platform(),
                five_stage=five_stage,
                pipeline=PipelineConfig(fetch_depth=4, store_capacity=4)
                if five_stage
                else None,
                ram_latency=Tick(13_000),
                l1=cached,
                difftest=reference,
                trace=True,
                machine_mode=machine_mode,
            )
            result = machine.run(limits)
            assert result.stop_reason == StopReason.EXIT, (result.fault, result.failure)
            assert result.exit_code == 0 and result.drain_complete
            assert result.difftest is not None and result.difftest.passed
            assert result.difftest.compared == len(result.commits) - 1
            if machine_mode:
                assert result.difftest.traps > 0
                assert result.difftest.csr_compared >= len(result.commits)
            else:
                counters = result.layers.transactions
                assert counters["load_reserved"] == 8
                assert counters["store_conditional_success"] == 3
                assert counters["store_conditional_failure"] == 6
                assert counters["reservation_write_invalidations"] == 2
                assert counters["atomic_rmw"] == 20
                stalls = result.layers.cpus["cpu"].arithmetic_stall_ticks
                assert (stalls > 0) == five_stage
            print(
                f"{'five-stage' if five_stage else 'blocking'} "
                f"{'L1' if cached else 'uncached'}: "
                f"{result.difftest.compared} Spike steps, {result.final_tick} ticks"
            )


if __name__ == "__main__":
    check(Path(argv[1]), argv[2] == "privilege")
