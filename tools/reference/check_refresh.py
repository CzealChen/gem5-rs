from __future__ import annotations

import argparse
import json
import re
from dataclasses import dataclass
from pathlib import Path

from checklib import (
    ACCEPT_PATTERN,
    RESPONSE_PATTERN,
    expect_all_ticks,
    expect_groups,
)
from fixture import Entry, Fixture, Op, load
from runner import run_gem5

STOP_TICK = 16_000_000
FIXTURES = Path(__file__).resolve().with_name("fixtures")
REFRESH_PATTERN = re.compile(r"^\s*(\d+): .*Refreshing[ \t]*$", re.MULTILINE)
REFRESH_PREPARE_PATTERN = re.compile(r"^\s*(\d+): .*Refresh due", re.MULTILINE)
REFRESH_DONE_PATTERN = re.compile(r"Refresh done at (\d+)")
STOP_TICK_PATTERN = re.compile(r"^STOP_TICK (\d+)$", re.MULTILINE)
ACTIVATE_PATTERN = re.compile(r"Activate bank (\d+), rank \d+ at tick (\d+)")
PRECHARGE_PATTERN = re.compile(r"Precharging bank (\d+), rank \d+ at tick (\d+)")
COLUMN_PATTERN = re.compile(r"Schedule RD/WR burst at tick (\d+)")
READY_PATTERN = re.compile(r"Access to \S+, ready at (\d+)")
SCHEDULED_PATTERN = re.compile(r"Command for (0x[0-9a-fA-F]+|\d+), issued at (\d+)")
READY_ADDRESS_PATTERN = re.compile(r"Access to (0x[0-9a-fA-F]+|\d+), ready at (\d+)")


@dataclass(frozen=True)
class Identity:
    tick: int
    source: int
    sequence: int


@dataclass(frozen=True)
class Scenario:
    entries: Fixture
    refresh: tuple[int, ...]
    accepts: tuple[Identity, ...] | None = None
    responses: tuple[Identity, ...] | None = None
    activate: tuple[tuple[int, int], ...] | None = None
    precharge: tuple[tuple[int, int], ...] | None = None
    column: tuple[int, ...] | None = None
    ready: tuple[int, ...] | None = None
    scheduled: tuple[tuple[int, int], ...] | None = None
    ready_addresses: tuple[tuple[int, int], ...] | None = None
    refresh_prepare: tuple[int, ...] | None = None
    refresh_done: tuple[int, ...] | None = None


def _record(value: object, label: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise TypeError(f"{label} must be an object")
    return value


def _integer(record: dict[str, object], key: str) -> int:
    value = record.get(key)
    if not isinstance(value, int) or isinstance(value, bool):
        raise TypeError(f"{key} must be an integer")
    return value


def _records(record: dict[str, object], key: str) -> list[dict[str, object]]:
    value = record.get(key)
    if not isinstance(value, list):
        raise TypeError(f"{key} must be a list")
    return [_record(item, key) for item in value]


def _integers(record: dict[str, object], key: str) -> list[int]:
    value = record.get(key)
    if not isinstance(value, list):
        raise TypeError(f"{key} must be a list")
    result: list[int] = []
    for item in value:
        if not isinstance(item, int) or isinstance(item, bool):
            raise TypeError(f"{key} must contain integers")
        result.append(item)
    return result


def _identity_record(record: dict[str, object]) -> Identity:
    return Identity(
        _integer(record, "tick"),
        _integer(record, "source"),
        _integer(record, "sequence"),
    )


def load_busy_write() -> Scenario:
    document = _record(
        json.loads((FIXTURES / "busy_write.json").read_text(encoding="utf-8")),
        "busy_write",
    )
    entries: list[Entry] = []
    for arrival in _records(document, "arrivals"):
        op = arrival.get("op")
        if op == "write":
            operation = Op.WRITE
        elif op == "read":
            operation = Op.READ
        else:
            raise TypeError("arrival op must be read or write")
        size = _integer(arrival, "size")
        payload = (
            bytes([_integer(arrival, "payload_fill")]) * size
            if operation is Op.WRITE
            else b""
        )
        entries.append(
            Entry(
                _integer(arrival, "tick"),
                _integer(arrival, "source"),
                _integer(arrival, "sequence"),
                operation,
                _integer(arrival, "address"),
                size,
                payload,
            )
        )
    refreshes = _records(document, "refreshes")
    return Scenario(
        Fixture(entries=tuple(entries)),
        refresh=tuple(_integer(refresh, "refresh_at") for refresh in refreshes),
        accepts=tuple(
            _identity_record(record) for record in _records(document, "accepts")
        ),
        responses=tuple(
            _identity_record(record) for record in _records(document, "responses")
        ),
        activate=tuple(
            (_integer(record, "bank"), _integer(record, "at"))
            for record in _records(document, "activate")
        ),
        precharge=tuple(
            (bank, _integer(refresh, "precharge_at"))
            for refresh in refreshes
            for bank in _integers(refresh, "precharge_banks")
        ),
        scheduled=tuple(
            (_integer(record, "address"), _integer(record, "issued_at"))
            for record in _records(document, "columns")
        ),
        ready_addresses=tuple(
            (_integer(record, "address"), _integer(record, "ready_at"))
            for record in _records(document, "ready")
        ),
        refresh_prepare=tuple(_integer(refresh, "due") for refresh in refreshes),
        refresh_done=tuple(_integer(refresh, "done_at") for refresh in refreshes),
    )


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
    "busy_read": Scenario(
        Fixture(
            entries=(
                Entry(7_780_000, 0, 0, Op.READ, 0, 8, b""),
                Entry(7_800_000, 1, 1, Op.READ, 0x2000, 8, b""),
            )
        ),
        refresh=(7_826_160, 15_585_840),
        accepts=(Identity(7_780_000, 0, 0), Identity(7_800_000, 1, 1)),
        responses=(Identity(7_831_652, 0, 0), Identity(8_227_812, 1, 1)),
        activate=((0, 7_780_000), (1, 8_176_160)),
        precharge=((0, 7_812_000), (1, 15_571_680)),
        column=(7_794_160, 8_190_320),
        ready=(7_811_652, 8_207_812),
        refresh_prepare=(7_785_840, 15_571_680),
        refresh_done=(8_176_160, 15_935_840),
    ),
    "busy_write": load_busy_write(),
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
    expect_all_ticks(STOP_TICK_PATTERN, stdout, (STOP_TICK,), f"{scenario_name} stop")
    expect_all_ticks(
        REFRESH_PATTERN, debug_text, scenario.refresh, f"{scenario_name} REF"
    )
    if scenario.accepts is not None:
        expect_groups(
            ACCEPT_PATTERN,
            debug_text,
            [(item.tick, item.source, item.sequence) for item in scenario.accepts],
            f"{scenario_name} accept",
        )
    if scenario.responses is not None:
        expect_groups(
            RESPONSE_PATTERN,
            debug_text,
            [(item.tick, item.source, item.sequence) for item in scenario.responses],
            f"{scenario_name} response",
        )
    if scenario.activate is not None:
        expect_groups(
            ACTIVATE_PATTERN, debug_text, scenario.activate, f"{scenario_name} ACT"
        )
    if scenario.precharge is not None:
        expect_groups(
            PRECHARGE_PATTERN, debug_text, scenario.precharge, f"{scenario_name} PRE"
        )
    if scenario.column is not None:
        expect_all_ticks(
            COLUMN_PATTERN, debug_text, scenario.column, f"{scenario_name} column"
        )
    if scenario.ready is not None:
        expect_all_ticks(
            READY_PATTERN, debug_text, scenario.ready, f"{scenario_name} ready"
        )
    if scenario.scheduled is not None:
        expect_groups(
            SCHEDULED_PATTERN,
            debug_text,
            scenario.scheduled,
            f"{scenario_name} command",
            base=0,
        )
    if scenario.ready_addresses is not None:
        expect_groups(
            READY_ADDRESS_PATTERN,
            debug_text,
            scenario.ready_addresses,
            f"{scenario_name} ready address",
            base=0,
        )
    if scenario.refresh_prepare is not None:
        expect_all_ticks(
            REFRESH_PREPARE_PATTERN,
            debug_text,
            scenario.refresh_prepare,
            f"{scenario_name} refresh prepare",
        )
    if scenario.refresh_done is not None:
        expect_all_ticks(
            REFRESH_DONE_PATTERN,
            debug_text,
            scenario.refresh_done,
            f"{scenario_name} refresh done",
        )


def main() -> None:
    check(*parse_args())


if __name__ == "__main__":
    main()
