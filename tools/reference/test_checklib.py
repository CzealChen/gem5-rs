from __future__ import annotations

import re
import unittest

from checklib import RESPONSE_PATTERN, expect_groups, expect_triple

ADDRESS_PATTERN = re.compile(r"Command for (0x[0-9a-fA-F]+|\d+), issued at (\d+)")


class ChecklibTests(unittest.TestCase):
    def test_identity_requires_exactly_one_triple(self) -> None:
        expect_triple(
            RESPONSE_PATTERN,
            "EV RESP tick=10000 src=0 seq=0\n",
            (10_000, 0, 0),
            "identity",
        )
        with self.assertRaisesRegex(AssertionError, "identity"):
            expect_triple(
                RESPONSE_PATTERN,
                "EV RESP tick=10000 src=0 seq=0\nEV RESP tick=10000 src=0 seq=0\n",
                (10_000, 0, 0),
                "identity",
            )

    def test_expect_groups_parses_mixed_hex_and_decimal(self) -> None:
        text = "Command for 0x40, issued at 10000\nCommand for 64, issued at 20000\n"
        expect_groups(
            ADDRESS_PATTERN,
            text,
            [(0x40, 10_000), (64, 20_000)],
            "command",
            base=0,
        )

    def test_expect_groups_rejects_altered_value(self) -> None:
        text = "Command for 0x40, issued at 10000\n"
        with self.assertRaisesRegex(AssertionError, "command"):
            expect_groups(
                ADDRESS_PATTERN,
                text,
                [(0x41, 10_000)],
                "command",
                base=0,
            )


if __name__ == "__main__":
    unittest.main()
