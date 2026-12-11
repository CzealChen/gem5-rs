from __future__ import annotations

import argparse
from pathlib import Path

from scenario import check as check_scenario
from scenario import load_fixture

SCENARIOS = ("read_capacity", "read_capacity_at_ready", "write_capacity")
DEFAULT_SCENARIO = "read_capacity"


def parse_args() -> tuple[Path, str, Path]:
    parser = argparse.ArgumentParser()
    parser.add_argument("--gem5", required=True)
    parser.add_argument("--scenario", choices=SCENARIOS, default=DEFAULT_SCENARIO)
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
    check_scenario(gem5, scenario_name, load_fixture(scenario_name), output)


def main() -> None:
    check(*parse_args())


if __name__ == "__main__":
    main()
