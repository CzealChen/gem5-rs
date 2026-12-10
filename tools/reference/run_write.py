from __future__ import annotations

from fixture import Fixture, Op, load
from workload import parse_fixture_arg, run_complete


def require_single_write(fixture: Fixture) -> None:
    if len(fixture.entries) != 1:
        raise ValueError("single-write slice requires exactly one entry")
    entry = fixture.entries[0]
    if entry.op is not Op.WRITE:
        raise ValueError("single-write slice only accepts writes")
    if entry.tick != 0:
        raise ValueError("single-write slice requires the request at tick 0")


def main() -> None:
    fixture = load(parse_fixture_arg())
    require_single_write(fixture)
    run_complete(fixture)


if __name__ == "__m5_main__":
    main()
