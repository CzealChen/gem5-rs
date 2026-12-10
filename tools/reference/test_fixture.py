from __future__ import annotations

import unittest
from pathlib import Path

from fixture import Fixture, Op, load, parse


class FixtureTests(unittest.TestCase):
    def test_single_read(self) -> None:
        fixture = parse("0 0 7 R 0x0 8 -\n", Path("inline"))
        self.assertEqual(len(fixture.entries), 1)
        entry = fixture.entries[0]
        self.assertEqual(entry.tick, 0)
        self.assertEqual(entry.source, 0)
        self.assertEqual(entry.sequence, 7)
        self.assertIs(entry.op, Op.READ)
        self.assertEqual(entry.address, 0)
        self.assertEqual(entry.size, 8)
        self.assertEqual(entry.payload, b"")

    def test_write_derived_vectors(self) -> None:
        fixture = parse(
            "0 0 0 R 0x0 8 -\n10 1 1 W 0x40 2 beef\n",
            Path("inline"),
        )
        self.assertEqual(fixture.write, [False, True])
        self.assertEqual(fixture.payload_hex, ["", "beef"])

    def test_vectors_preserve_order(self) -> None:
        fixture = parse(
            "0 0 0 R 0x0 8 -\n0 1 1 R 0x40 8 -\n10 0 2 R 0x80 8 -\n",
            Path("inline"),
        )
        self.assertEqual(fixture.arrive, [0, 0, 10])
        self.assertEqual(fixture.source, [0, 1, 0])
        self.assertEqual(fixture.sequence, [0, 1, 2])
        self.assertEqual(fixture.address, [0x0, 0x40, 0x80])
        self.assertEqual(fixture.byte_count, [8, 8, 8])

    def test_rejects_duplicate_sequence(self) -> None:
        with self.assertRaisesRegex(ValueError, "duplicate sequence"):
            parse(
                "0 0 0 R 0x0 8 -\n1 1 0 R 0x40 8 -\n",
                Path("inline"),
            )

    def test_rejects_decreasing_tick(self) -> None:
        with self.assertRaisesRegex(ValueError, "ascend by tick and sequence"):
            parse(
                "2 0 0 R 0x0 8 -\n1 1 1 R 0x40 8 -\n",
                Path("inline"),
            )

    def test_rejects_negative_tick(self) -> None:
        with self.assertRaisesRegex(ValueError, "tick out of range"):
            parse("-1 0 0 R 0x0 8 -\n", Path("inline"))

    def test_rejects_tick_overflow(self) -> None:
        with self.assertRaisesRegex(ValueError, "tick out of range"):
            parse(f"{1 << 64} 0 0 R 0x0 8 -\n", Path("inline"))

    def test_rejects_negative_sequence(self) -> None:
        with self.assertRaisesRegex(ValueError, "sequence out of range"):
            parse("0 0 -1 R 0x0 8 -\n", Path("inline"))

    def test_rejects_sequence_overflow(self) -> None:
        with self.assertRaisesRegex(ValueError, "sequence out of range"):
            parse(f"0 0 {1 << 64} R 0x0 8 -\n", Path("inline"))

    def test_rejects_negative_address(self) -> None:
        with self.assertRaisesRegex(ValueError, "address out of range"):
            parse("0 0 0 R -0x10 8 -\n", Path("inline"))

    def test_rejects_address_overflow(self) -> None:
        with self.assertRaisesRegex(ValueError, "address out of range"):
            parse(f"0 0 0 R {1 << 64} 8 -\n", Path("inline"))

    def test_rejects_oversized_size(self) -> None:
        with self.assertRaisesRegex(ValueError, "size out of range"):
            parse(f"0 0 0 R 0x0 {1 << 32} -\n", Path("inline"))

    def test_rejects_address_and_size_overflow(self) -> None:
        with self.assertRaisesRegex(ValueError, "address and size overflow"):
            parse(f"0 0 0 R {(1 << 64) - 8} 16 -\n", Path("inline"))

    def test_rejects_read_payload(self) -> None:
        with self.assertRaisesRegex(ValueError, "reads must not carry"):
            parse("0 0 0 R 0x0 2 0000\n", Path("inline"))

    def test_rejects_write_without_payload(self) -> None:
        with self.assertRaisesRegex(ValueError, "writes require"):
            parse("0 0 0 W 0x0 2 -\n", Path("inline"))

    def test_rejects_bad_field_count(self) -> None:
        with self.assertRaisesRegex(ValueError, "expected 7 fields"):
            parse("0 0 0 R 0x0 8\n", Path("inline"))

    def test_loads_write_fixture(self) -> None:
        fixture: Fixture = load(
            Path(__file__).resolve().parent / "fixtures" / "write.txt"
        )
        self.assertEqual(fixture.write, [True])
        self.assertEqual(fixture.payload_hex, ["0123456789abcdef"])

    def test_loads_single_read_fixture(self) -> None:
        fixture: Fixture = load(
            Path(__file__).resolve().parent / "fixtures" / "single_read.txt"
        )
        self.assertEqual(fixture.arrive, [0])
        self.assertEqual(fixture.sequence, [0])
        self.assertEqual(fixture.byte_count, [8])


if __name__ == "__main__":
    unittest.main()
