from __future__ import annotations

import unittest
from pathlib import Path
from unittest.mock import patch

from checklib import ACCEPT_PATTERN, REFUSE_PATTERN, RETRY_PATTERN
from scenario import Identity, Retry, Scenario, check, load_fixture


def events_only(fixture: str) -> Scenario:
    loaded = load_fixture(fixture)
    return Scenario(
        entries=loaded.entries,
        refresh=loaded.refresh,
        stop_tick=loaded.stop_tick,
        accepts=loaded.accepts,
        refusals=loaded.refusals,
        retries=loaded.retries,
        responses=loaded.responses,
    )


def run_check(fixture: str, scenario: Scenario, debug: str) -> None:
    stdout = f"STOP_TICK {scenario.stop_tick}\n"
    with patch("scenario.run_gem5", return_value=(stdout, debug)):
        check(Path("gem5"), fixture, scenario, Path("unused"))


class ReadCapacityFixtureTests(unittest.TestCase):
    def test_refusal_and_retry_are_distinct_from_accept(self) -> None:
        scenario = load_fixture("read_capacity")
        self.assertEqual(scenario.accepts, (Identity(0, 0, 17),))
        self.assertEqual(scenario.refusals, (Identity(0, 1, 29),))
        self.assertEqual(scenario.retries, (Retry(45_812, 1, 29, True),))
        accepts = scenario.accepts
        assert accepts is not None
        accepted_sequences = {identity.sequence for identity in accepts}
        self.assertNotIn(29, accepted_sequences)

    def test_event_patterns_do_not_cross_match(self) -> None:
        accept = "EV ACCEPT tick=0 src=0 seq=17\n"
        retry = "EV RETRY tick=45812 ok=1 src=1 seq=29\n"
        refuse = "EV REFUSE tick=0 src=1 seq=29\n"
        self.assertIsNotNone(ACCEPT_PATTERN.search(accept))
        self.assertIsNone(RETRY_PATTERN.search(accept))
        self.assertIsNone(REFUSE_PATTERN.search(accept))
        self.assertEqual(RETRY_PATTERN.findall(retry), [("45812", "1", "1", "29")])
        self.assertIsNone(ACCEPT_PATTERN.search(retry))
        self.assertEqual(REFUSE_PATTERN.findall(refuse), [("0", "1", "29")])
        self.assertIsNone(ACCEPT_PATTERN.search(refuse))


class ReadCapacityCheckerTests(unittest.TestCase):
    def test_missing_retry_is_rejected(self) -> None:
        debug = (
            "EV ARRIVE tick=0 src=0 seq=17 addr=0 bytes=4096\n"
            "EV ARRIVE tick=0 src=1 seq=29 addr=0x1000 bytes=64\n"
            "EV ACCEPT tick=0 src=0 seq=17\n"
            "EV REFUSE tick=0 src=1 seq=29\n"
            "EV RESP tick=380812 src=0 seq=17\n"
            "EV RESP tick=385812 src=1 seq=29\n"
        )
        with self.assertRaisesRegex(AssertionError, "retry"):
            run_check("read_capacity", events_only("read_capacity"), debug)

    def test_failed_retry_is_rejected(self) -> None:
        debug = (
            "EV ARRIVE tick=0 src=0 seq=17 addr=0 bytes=4096\n"
            "EV ARRIVE tick=0 src=1 seq=29 addr=0x1000 bytes=64\n"
            "EV ACCEPT tick=0 src=0 seq=17\n"
            "EV REFUSE tick=0 src=1 seq=29\n"
            "EV RETRY tick=45812 ok=0 src=1 seq=29\n"
            "EV RESP tick=380812 src=0 seq=17\n"
            "EV RESP tick=385812 src=1 seq=29\n"
        )
        with self.assertRaisesRegex(AssertionError, "retry"):
            run_check("read_capacity", events_only("read_capacity"), debug)

    def test_tied_arrival_no_retry_is_required(self) -> None:
        debug = (
            "EV ARRIVE tick=0 src=0 seq=17 addr=0 bytes=4096\n"
            "EV ARRIVE tick=45812 src=1 seq=29 addr=0x1000 bytes=64\n"
            "EV ACCEPT tick=0 src=0 seq=17\n"
            "EV ACCEPT tick=45812 src=1 seq=29\n"
            "EV RETRY tick=45812 ok=1 src=1 seq=29\n"
            "EV RESP tick=380812 src=0 seq=17\n"
            "EV RESP tick=385812 src=1 seq=29\n"
        )
        with self.assertRaisesRegex(AssertionError, "retry"):
            run_check(
                "read_capacity_at_ready",
                events_only("read_capacity_at_ready"),
                debug,
            )


if __name__ == "__main__":
    unittest.main()
