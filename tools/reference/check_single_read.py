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

EXPECTED_ACT = 0
EXPECTED_RD = 28320
EXPECTED_READY = 45812
EXPECTED_RESPONSE = 65812

ACT_PATTERN = re.compile(r"Activate bank \d+, rank \d+ at tick (\d+)")
RD_PATTERN = re.compile(r"Schedule RD/WR burst at tick (\d+)")
READY_PATTERN = re.compile(r"^\s*(\d+): .*processRespondEvent", re.MULTILINE)


def check(gem5: Path, fixture: Path, output: Path) -> None:
    expected = Fixture(entries=(Entry(0, 0, 0, Op.READ, 0, 8, b""),))
    if load(fixture) != expected:
        raise AssertionError("checker requires the exact cold single-read fixture")
    stdout, debug_text = run_gem5(
        gem5,
        Path(__file__).resolve().with_name("d0_single_read.py"),
        [str(fixture)],
        output,
        66_000,
    )
    expect_ticks(ACT_PATTERN, debug_text, EXPECTED_ACT, "ACT")
    expect_ticks(RD_PATTERN, debug_text, EXPECTED_RD, "RD")
    expect_ticks(READY_PATTERN, debug_text, EXPECTED_READY, "ready")
    expect_ticks(RESPONSE_TICK_PATTERN, debug_text, EXPECTED_RESPONSE, "response")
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
