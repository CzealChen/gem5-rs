from __future__ import annotations

import argparse
from pathlib import Path

import m5
import m5.ticks
from fixture import load
from workload import configure


def parse_args() -> tuple[Path, int]:
    parser = argparse.ArgumentParser()
    parser.add_argument("fixture")
    parser.add_argument("stop_tick", type=int)
    values: dict[str, object] = vars(parser.parse_args())
    fixture = values.get("fixture")
    stop_tick = values.get("stop_tick")
    if not isinstance(fixture, str):
        raise TypeError("fixture path must be a string")
    if not isinstance(stop_tick, int):
        raise TypeError("stop tick must be an integer")
    if stop_tick <= 0:
        raise ValueError("stop tick must be positive")
    return Path(fixture), stop_tick


def main() -> None:
    fixture, stop_tick = parse_args()
    m5.ticks.setGlobalFrequency("1THz")
    _root = configure(load(fixture), exit_on_complete=False)
    m5.instantiate()
    m5.simulate(stop_tick)
    print(f"STOP_TICK {m5.curTick()}")


if __name__ == "__m5_main__":
    main()
