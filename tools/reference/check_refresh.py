from __future__ import annotations

import argparse
import re
from dataclasses import dataclass
from pathlib import Path

from fixture import Entry, Fixture, Op, load
from runner import run_gem5

STOP_TICK = 16_000_000
FIXTURES = Path(__file__).resolve().with_name("fixtures")
REFRESH_PATTERN = re.compile(r"^\s*(\d+): .*Refreshing[ \t]*$", re.MULTILINE)
STOP_TICK_PATTERN = re.compile(r"^STOP_TICK (\d+)$", re.MULTILINE)


@dataclass(frozen=True)
class Scenario:
    entries: Fixture
    expected_refresh: tuple[int, int]


SCENARIOS: dict[str, Scenario] = {
    "idle": Scenario(Fixture(entries=()), (7_785_840, 15_571_680)),
    "reopen": Scenario(
        Fixture(
            entries=(
                Entry(0, 0, 0, Op.READ, 0, 8, b""),
                Entry(12_000_000, 1, 1, Op.READ, 0, 8, b""),
            )
        ),
        (7_800_000, 15_585_840),
    ),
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
    scenario = SCENARIOS[scenario_name]
    fixture = FIXTURES / f"{scenario_name}.txt"
    if load(fixture) != scenario.entries:
        raise AssertionError(f"{scenario_name}: unexpected fixture contents")
    stdout, debug_text = run_gem5(
        gem5,
        Path(__file__).resolve().with_name("run_refresh.py"),
        [str(fixture), str(STOP_TICK)],
        output / scenario_name,
        STOP_TICK,
    )
    stop = [int(value) for value in STOP_TICK_PATTERN.findall(stdout)]
    if stop != [STOP_TICK]:
        raise AssertionError(f"{scenario_name}: expected stop {STOP_TICK}, got {stop}")
    actual = tuple(int(value) for value in REFRESH_PATTERN.findall(debug_text))
    if actual != scenario.expected_refresh:
        raise AssertionError(
            f"{scenario_name}: expected REF {scenario.expected_refresh}, got {actual}"
        )


def main() -> None:
    check(*parse_args())


if __name__ == "__main__":
    main()
