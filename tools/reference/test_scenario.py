from __future__ import annotations

import unittest
from dataclasses import replace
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
        host_ready=loaded.host_ready,
    )


def event_log(scenario: Scenario, *, include_host_ready: bool = True) -> str:
    addresses = {entry.sequence: entry.address for entry in scenario.entries.entries}
    lines = [
        f"EV ARRIVE tick={entry.tick} src={entry.source} seq={entry.sequence} "
        f"addr=0x{entry.address:x} bytes={entry.size}"
        for entry in scenario.entries.entries
    ]
    lines.extend(
        f"EV ACCEPT tick={identity.tick} src={identity.source} seq={identity.sequence}"
        for identity in scenario.accepts or ()
    )
    lines.extend(
        f"EV REFUSE tick={identity.tick} src={identity.source} seq={identity.sequence}"
        for identity in scenario.refusals or ()
    )
    lines.extend(
        f"EV RETRY tick={retry.tick} ok={int(retry.ok)} src={retry.source} "
        f"seq={retry.sequence}"
        for retry in scenario.retries or ()
    )
    lines.extend(
        f"EV RESP tick={identity.tick} src={identity.source} seq={identity.sequence}"
        for identity in scenario.responses or ()
    )
    if include_host_ready:
        lines.extend(
            f"EV HOST_READY tick={identity.tick} src={identity.source} "
            f"seq={identity.sequence} addr=0x{addresses[identity.sequence]:x}"
            for identity in scenario.host_ready or ()
        )
    return "\n".join(lines) + "\n"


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


class WriteCapacityFixtureTests(unittest.TestCase):
    def test_accept_retry_and_boundary_facts_are_canonical(self) -> None:
        scenario = load_fixture("write_capacity")
        self.assertEqual(scenario.accepts, (Identity(0, 0, 17),))
        self.assertEqual(scenario.refusals, (Identity(0, 1, 29),))
        self.assertEqual(scenario.retries, (Retry(0, 1, 29, True),))
        host_ready = scenario.host_ready
        assert host_ready is not None
        accepted_sequences = {identity.sequence for identity in scenario.accepts or ()}
        self.assertNotIn(29, accepted_sequences)
        self.assertNotEqual(host_ready, scenario.responses)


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


class HostReadyCheckerTests(unittest.TestCase):
    def scenario(self) -> Scenario:
        return events_only("write_capacity")

    def test_missing_host_ready_is_rejected_despite_matching_response(self) -> None:
        scenario = self.scenario()
        debug = event_log(scenario, include_host_ready=False)
        with self.assertRaisesRegex(AssertionError, "host ready"):
            run_check("write_capacity", scenario, debug)

    def test_host_ready_and_response_delivery_are_checked_against_fixture(self) -> None:
        scenario = self.scenario()
        run_check("write_capacity", scenario, event_log(scenario))

    def test_response_delivery_tick_is_not_host_ready(self) -> None:
        loaded = self.scenario()
        responses = loaded.responses
        assert responses is not None
        scenario = replace(loaded, host_ready=responses)
        with self.assertRaisesRegex(AssertionError, "host ready"):
            run_check("write_capacity", scenario, event_log(loaded))

    def test_duplicate_host_ready_observation_is_rejected(self) -> None:
        scenario = self.scenario()
        host_ready = scenario.host_ready
        assert host_ready is not None
        duplicate = host_ready[0]
        debug = event_log(scenario) + (
            f"EV HOST_READY tick={duplicate.tick} src={duplicate.source} "
            f"seq={duplicate.sequence} addr=0\n"
        )
        with self.assertRaisesRegex(AssertionError, "host ready"):
            run_check("write_capacity", scenario, debug)

    def test_wrong_host_ready_identity_is_rejected(self) -> None:
        scenario = self.scenario()
        host_ready = scenario.host_ready
        assert host_ready is not None
        original = host_ready[0]
        prefix = (
            f"EV HOST_READY tick={original.tick} src={original.source} "
            f"seq={original.sequence}"
        )
        lines = event_log(scenario).splitlines()
        index = next(
            position for position, line in enumerate(lines) if line.startswith(prefix)
        )
        lines[index] = lines[index].replace(
            f"seq={original.sequence}", f"seq={original.sequence + 1}", 1
        )
        with self.assertRaisesRegex(AssertionError, "host ready"):
            run_check("write_capacity", scenario, "\n".join(lines) + "\n")


if __name__ == "__main__":
    unittest.main()
