from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from pathlib import Path
from typing import Never

U64_MAX = (1 << 64) - 1
U32_MAX = (1 << 32) - 1


class Op(Enum):
    READ = "R"
    WRITE = "W"


@dataclass(frozen=True)
class Entry:
    tick: int
    source: int
    sequence: int
    op: Op
    address: int
    size: int
    payload: bytes


@dataclass(frozen=True)
class Fixture:
    entries: tuple[Entry, ...]

    @property
    def arrive(self) -> list[int]:
        return [entry.tick for entry in self.entries]

    @property
    def source(self) -> list[int]:
        return [entry.source for entry in self.entries]

    @property
    def sequence(self) -> list[int]:
        return [entry.sequence for entry in self.entries]

    @property
    def address(self) -> list[int]:
        return [entry.address for entry in self.entries]

    @property
    def byte_count(self) -> list[int]:
        return [entry.size for entry in self.entries]

    @property
    def write(self) -> list[bool]:
        return [entry.op is Op.WRITE for entry in self.entries]

    @property
    def payload_hex(self) -> list[str]:
        return [entry.payload.hex() for entry in self.entries]


def _reject(source: Path, line_number: int, message: str) -> Never:
    raise ValueError(f"{source}:{line_number}: {message}")


def _require_uint(
    source: Path, line_number: int, value: int, maximum: int, name: str
) -> None:
    if value < 0 or value > maximum:
        _reject(source, line_number, f"{name} out of range")


def parse(text: str, source: Path) -> Fixture:
    entries: list[Entry] = []
    sequences: set[int] = set()
    previous_tick = -1
    previous_sequence = -1

    for line_number, raw in enumerate(text.splitlines(), start=1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue

        fields = line.split()
        if len(fields) != 7:
            _reject(source, line_number, "expected 7 fields")

        tick_text, source_text, sequence_text, op_text = fields[:4]
        address_text, size_text, payload_text = fields[4:]

        try:
            tick = int(tick_text)
            source_id = int(source_text)
            sequence = int(sequence_text)
            address = int(address_text, 0)
            size = int(size_text)
        except ValueError as error:
            _reject(source, line_number, f"invalid integer: {error}")

        _require_uint(source, line_number, tick, U64_MAX, "tick")
        _require_uint(source, line_number, sequence, U64_MAX, "sequence")
        _require_uint(source, line_number, address, U64_MAX, "address")
        _require_uint(source, line_number, size, U32_MAX, "size")

        if source_id not in (0, 1):
            _reject(source, line_number, "source must be 0 or 1")
        if size == 0:
            _reject(source, line_number, "size must be positive")
        if address > U64_MAX - size:
            _reject(source, line_number, "address and size overflow")

        try:
            op = Op(op_text)
        except ValueError:
            _reject(source, line_number, f"unknown operation {op_text!r}")

        if payload_text == "-":
            payload = b""
        else:
            try:
                payload = bytes.fromhex(payload_text)
            except ValueError as error:
                _reject(source, line_number, f"invalid payload: {error}")
            if len(payload) != size:
                _reject(source, line_number, "payload length must equal size")

        if op is Op.READ and payload:
            _reject(source, line_number, "reads must not carry a payload")
        if op is Op.WRITE and not payload:
            _reject(source, line_number, "writes require a payload")

        if sequence in sequences:
            _reject(source, line_number, "duplicate sequence")
        if tick < previous_tick or (
            tick == previous_tick and sequence <= previous_sequence
        ):
            _reject(source, line_number, "entries must ascend by tick and sequence")

        sequences.add(sequence)
        previous_tick = tick
        previous_sequence = sequence
        entries.append(Entry(tick, source_id, sequence, op, address, size, payload))

    return Fixture(tuple(entries))


def load(path: Path) -> Fixture:
    return parse(path.read_text(encoding="ascii"), path)
