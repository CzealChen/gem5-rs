from __future__ import annotations

import argparse
import re
from collections.abc import Sequence
from pathlib import Path

ARRIVE_PATTERN = re.compile(r"EV ARRIVE tick=(\d+) src=(\d+) seq=(\d+)")
ACCEPT_PATTERN = re.compile(r"EV ACCEPT tick=(\d+) src=(\d+) seq=(\d+)")
REFUSE_PATTERN = re.compile(r"EV REFUSE tick=(\d+) src=(\d+) seq=(\d+)")
RETRY_PATTERN = re.compile(r"EV RETRY tick=(\d+) ok=(\d+) src=(\d+) seq=(\d+)")
RESPONSE_PATTERN = re.compile(r"EV RESP tick=(\d+) src=(\d+) seq=(\d+)")
RESPONSE_TICK_PATTERN = re.compile(r"EV RESP tick=(\d+)")
HOST_READY_PATTERN = re.compile(
    r"EV HOST_READY tick=(\d+) src=(\d+) seq=(\d+) addr=(?:0x[0-9a-fA-F]+|\d+)"
)
REPLAY_TICK_PATTERN = re.compile(r"^REPLAY_TICK (\d+)$", re.MULTILINE)
DRAIN_TICK_PATTERN = re.compile(r"^DRAIN_TICK (\d+)$", re.MULTILINE)


def _value(values: dict[str, object], name: str) -> str:
    value = values.get(name)
    if not isinstance(value, str):
        raise TypeError(f"{name} must be a string")
    return value


def parse_args() -> tuple[Path, Path, Path]:
    parser = argparse.ArgumentParser()
    parser.add_argument("--gem5", required=True)
    parser.add_argument("--fixture", required=True)
    parser.add_argument("--output", required=True)
    values: dict[str, object] = vars(parser.parse_args())
    return (
        Path(_value(values, "gem5")),
        Path(_value(values, "fixture")),
        Path(_value(values, "output")),
    )


def ticks(pattern: re.Pattern[str], text: str) -> list[int]:
    return [int(value) for value in pattern.findall(text)]


def expect_all_ticks(
    pattern: re.Pattern[str], text: str, expected: Sequence[int], label: str
) -> None:
    actual = ticks(pattern, text)
    if actual != list(expected):
        raise AssertionError(f"{label}: expected {list(expected)}, got {actual}")


def expect_groups(
    pattern: re.Pattern[str],
    text: str,
    expected: Sequence[tuple[int, ...]],
    label: str,
    *,
    base: int = 10,
) -> None:
    actual = [
        tuple(int(group, base) for group in match.groups())
        for match in pattern.finditer(text)
    ]
    if actual != list(expected):
        raise AssertionError(f"{label}: expected {list(expected)}, got {actual}")


def expect_ticks(
    pattern: re.Pattern[str], text: str, expected: int, label: str
) -> None:
    expect_all_ticks(pattern, text, [expected], label)


def expect_triple(
    pattern: re.Pattern[str], text: str, expected: tuple[int, int, int], label: str
) -> None:
    expect_groups(pattern, text, [expected], label)
