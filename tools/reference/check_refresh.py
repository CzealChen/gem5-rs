from __future__ import annotations

import argparse
from pathlib import Path

from fixture import Entry, Fixture, Op
from scenario import Identity, Scenario, load_fixture
from scenario import check as check_scenario

STOP_TICK = 16_000_000

SCENARIOS: dict[str, Scenario] = {
    "idle": Scenario(Fixture(entries=()), (7_785_840, 15_571_680), STOP_TICK),
    "reopen": Scenario(
        Fixture(
            entries=(
                Entry(0, 0, 0, Op.READ, 0, 8, b""),
                Entry(12_000_000, 1, 1, Op.READ, 0, 8, b""),
            )
        ),
        (7_800_000, 15_585_840),
        STOP_TICK,
    ),
    "busy_read": Scenario(
        Fixture(
            entries=(
                Entry(7_780_000, 0, 0, Op.READ, 0, 8, b""),
                Entry(7_800_000, 1, 1, Op.READ, 0x2000, 8, b""),
            )
        ),
        refresh=(7_826_160, 15_585_840),
        stop_tick=STOP_TICK,
        accepts=(Identity(7_780_000, 0, 0), Identity(7_800_000, 1, 1)),
        responses=(Identity(7_831_652, 0, 0), Identity(8_227_812, 1, 1)),
        activate=((0, 7_780_000), (1, 8_176_160)),
        precharge=((0, 7_812_000), (1, 15_571_680)),
        column=(7_794_160, 8_190_320),
        ready=(7_811_652, 8_207_812),
        refresh_prepare=(7_785_840, 15_571_680),
        refresh_done=(8_176_160, 15_935_840),
    ),
    "busy_write": load_fixture("busy_write"),
}


def parse_args() -> tuple[Path, str, Path]:
    parser = argparse.ArgumentParser()
    parser.add_argument("--gem5", required=True)
    parser.add_argument("--scenario", required=True, choices=tuple(SCENARIOS))
    parser.add_argument("--output", required=True)
    values: dict[str, object] = vars(parser.parse_args())
    gem5 = values.get("gem5")
    scenario = values.get("scenario")
    output = values.get("output")
    if (
        not isinstance(gem5, str)
        or not isinstance(scenario, str)
        or not isinstance(output, str)
    ):
        raise TypeError("gem5, scenario and output must be strings")
    return Path(gem5), scenario, Path(output)


def check(gem5: Path, scenario_name: str, output: Path) -> None:
    check_scenario(gem5, scenario_name, SCENARIOS[scenario_name], output)


def main() -> None:
    check(*parse_args())


if __name__ == "__main__":
    main()
