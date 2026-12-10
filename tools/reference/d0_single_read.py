from __future__ import annotations

from fixture import Fixture, Op, load
from workload import parse_fixture_arg, run_complete


def require_single_read(fixture: Fixture) -> None:
    if len(fixture.entries) != 1:
        raise ValueError("single-read slice requires exactly one entry")
    entry = fixture.entries[0]
    if entry.op is not Op.READ:
        raise ValueError("single-read slice only accepts reads")
    if entry.tick != 0:
        raise ValueError("single-read slice requires the request at tick 0")


def main() -> None:
    fixture = load(parse_fixture_arg())
    require_single_read(fixture)
    run_complete(fixture)


if __name__ == "__m5_main__":
    main()
