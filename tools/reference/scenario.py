from __future__ import annotations

import json
import re
from dataclasses import dataclass
from pathlib import Path

from checklib import (
    ACCEPT_PATTERN,
    ARRIVE_PATTERN,
    HOST_READY_PATTERN,
    REFUSE_PATTERN,
    RESPONSE_PATTERN,
    RETRY_PATTERN,
    expect_all_ticks,
    expect_groups,
)
from fixture import Entry, Fixture, Op, load
from runner import run_gem5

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
class Retry:
    tick: int
    source: int
    sequence: int
    ok: bool


@dataclass(frozen=True)
class Scenario:
    entries: Fixture
    refresh: tuple[int, ...]
    stop_tick: int
    accepts: tuple[Identity, ...] | None = None
    refusals: tuple[Identity, ...] | None = None
    retries: tuple[Retry, ...] | None = None
    responses: tuple[Identity, ...] | None = None
    host_ready: tuple[Identity, ...] | None = None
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


def _boolean(record: dict[str, object], key: str) -> bool:
    value = record.get(key)
    if not isinstance(value, bool):
        raise TypeError(f"{key} must be a boolean")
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


def _retry_record(record: dict[str, object]) -> Retry:
    return Retry(
        _integer(record, "tick"),
        _integer(record, "source"),
        _integer(record, "sequence"),
        _boolean(record, "ok"),
    )


def load_fixture(name: str) -> Scenario:
    document = _record(
        json.loads((FIXTURES / f"{name}.json").read_text(encoding="utf-8")),
        name,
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
        stop_tick=_integer(document, "stop_tick"),
        accepts=tuple(
            _identity_record(record) for record in _records(document, "accepts")
        ),
        refusals=tuple(
            _identity_record(record) for record in _records(document, "refuses")
        ),
        retries=tuple(
            _retry_record(record) for record in _records(document, "retries")
        ),
        responses=tuple(
            _identity_record(record) for record in _records(document, "responses")
        ),
        host_ready=tuple(
            _identity_record(record) for record in _records(document, "host_ready")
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


def check(gem5: Path, scenario_name: str, scenario: Scenario, output: Path) -> None:
    fixture = FIXTURES / f"{scenario_name}.txt"
    if load(fixture) != scenario.entries:
        raise AssertionError(f"{scenario_name}: unexpected fixture contents")
    stdout, debug_text = run_gem5(
        gem5,
        Path(__file__).resolve().with_name("run_refresh.py"),
        [str(fixture), str(scenario.stop_tick)],
        output / scenario_name,
        scenario.stop_tick,
    )
    expect_all_ticks(
        STOP_TICK_PATTERN, stdout, (scenario.stop_tick,), f"{scenario_name} stop"
    )
    expect_all_ticks(
        REFRESH_PATTERN, debug_text, scenario.refresh, f"{scenario_name} REF"
    )
    expect_groups(
        ARRIVE_PATTERN,
        debug_text,
        [
            (entry.tick, entry.source, entry.sequence)
            for entry in scenario.entries.entries
        ],
        f"{scenario_name} arrive",
    )
    if scenario.accepts is not None:
        expect_groups(
            ACCEPT_PATTERN,
            debug_text,
            [(item.tick, item.source, item.sequence) for item in scenario.accepts],
            f"{scenario_name} accept",
        )
    if scenario.refusals is not None:
        expect_groups(
            REFUSE_PATTERN,
            debug_text,
            [(item.tick, item.source, item.sequence) for item in scenario.refusals],
            f"{scenario_name} refuse",
        )
    if scenario.retries is not None:
        expect_groups(
            RETRY_PATTERN,
            debug_text,
            [
                (item.tick, int(item.ok), item.source, item.sequence)
                for item in scenario.retries
            ],
            f"{scenario_name} retry",
        )
    if scenario.responses is not None:
        expect_groups(
            RESPONSE_PATTERN,
            debug_text,
            [(item.tick, item.source, item.sequence) for item in scenario.responses],
            f"{scenario_name} response",
        )
    if scenario.host_ready is not None:
        expect_groups(
            HOST_READY_PATTERN,
            debug_text,
            [(item.tick, item.source, item.sequence) for item in scenario.host_ready],
            f"{scenario_name} host ready",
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
