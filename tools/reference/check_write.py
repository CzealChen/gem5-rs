from __future__ import annotations

import re
from pathlib import Path

from checklib import (
    ACCEPT_PATTERN,
    ARRIVE_PATTERN,
    DRAIN_TICK_PATTERN,
    REPLAY_TICK_PATTERN,
    RESPONSE_PATTERN,
    RESPONSE_TICK_PATTERN,
    expect_ticks,
    expect_triple,
    parse_args,
    ticks,
)
from fixture import Entry, Fixture, Op, load
from runner import run_gem5

EXPECTED_ACT = 10_000
EXPECTED_WR = 28_320
EXPECTED_DATA = 45_812
EXPECTED_RESPONSE = 10_000

ACT_PATTERN = re.compile(r"Activate bank \d+, rank \d+ at tick (\d+)")
WR_PATTERN = re.compile(r"Schedule RD/WR burst at tick (\d+)")
DATA_PATTERN = re.compile(r"Access to \S+, ready at (\d+)")
WRITE_QUEUE_PATTERN = re.compile(r"Adding to write queue")


def check(gem5: Path, fixture: Path, output: Path) -> None:
    expected = Fixture(
        entries=(Entry(0, 0, 0, Op.WRITE, 0, 8, bytes.fromhex("0123456789abcdef")),)
    )
    if load(fixture) != expected:
        raise AssertionError("checker requires the exact single-write fixture")
    stdout, debug_text = run_gem5(
        gem5,
        Path(__file__).resolve().with_name("run_write.py"),
        [str(fixture)],
        output,
    )
    if WRITE_QUEUE_PATTERN.search(debug_text) is None:
        raise AssertionError("write: missing write queue admission")
    expect_ticks(ACT_PATTERN, debug_text, EXPECTED_ACT, "ACT")
    expect_ticks(WR_PATTERN, debug_text, EXPECTED_WR, "WR")
    expect_ticks(DATA_PATTERN, debug_text, EXPECTED_DATA, "data")
    expect_ticks(RESPONSE_TICK_PATTERN, debug_text, EXPECTED_RESPONSE, "ack")
    expect_triple(ARRIVE_PATTERN, debug_text, (0, 0, 0), "arrive")
    expect_triple(ACCEPT_PATTERN, debug_text, (0, 0, 0), "accept")
    expect_triple(RESPONSE_PATTERN, debug_text, (EXPECTED_RESPONSE, 0, 0), "identity")
    expect_ticks(REPLAY_TICK_PATTERN, stdout, EXPECTED_RESPONSE, "replay end")
    drain = ticks(DRAIN_TICK_PATTERN, stdout)
    if len(drain) != 1 or drain[0] < EXPECTED_RESPONSE:
        raise AssertionError(
            f"drain: expected a tick at or after response, got {drain}"
        )


def main() -> None:
    check(*parse_args())


if __name__ == "__main__":
    main()
