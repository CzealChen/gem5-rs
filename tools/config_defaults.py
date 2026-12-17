import argparse
import json
from pathlib import Path

from gem5rs import _native


def render() -> str:
    groups: object = json.loads(_native.configuration_defaults())
    if not isinstance(groups, dict):
        raise TypeError("configuration defaults must be named records")
    lines: list[str] = []
    for group, values in sorted(groups.items()):
        if not isinstance(group, str) or not isinstance(values, dict):
            raise TypeError("configuration defaults must be named records")
        for name, value in sorted(values.items()):
            if not isinstance(name, str) or type(value) not in (
                int,
                bool,
                str,
                type(None),
            ):
                raise TypeError("configuration defaults must be scalar values")
            identifier = f"{group}_{name}".upper()
            if not identifier.isidentifier():
                raise ValueError(f"invalid default name: {identifier}")
            rendered = json.dumps(value) if isinstance(value, str) else repr(value)
            lines.append(f"{identifier} = {rendered}\n")
    return "".join(lines)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    expected = render()
    output: Path = args.output
    if args.check:
        if output.read_text() != expected:
            raise SystemExit(f"regenerate {output} with tools/config_defaults.py")
    else:
        output.write_text(expected)


if __name__ == "__main__":
    main()
