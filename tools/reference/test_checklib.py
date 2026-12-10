from __future__ import annotations

import unittest

from checklib import RESPONSE_PATTERN, expect_triple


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


if __name__ == "__main__":
    unittest.main()
