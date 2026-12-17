"""Check the assembly examples against the selected Python interpreter's package."""

import argparse
import re
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory


def _mypy(
    executable: str, interpreter: str, source: Path
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            executable,
            "--strict",
            "--no-incremental",  # Fixtures are rewritten in place between checks.
            "--python-executable",
            interpreter,
            "--no-error-summary",
            "--show-error-codes",
            str(source),
        ],
        capture_output=True,
        text=True,
        check=False,
    )


def _check_clean(run: subprocess.CompletedProcess[str]) -> None:
    if run.returncode != 0:
        raise SystemExit(run.stdout + run.stderr)


def _check_diagnostics(
    mypy: str,
    interpreter: str,
    filename: str,
    snippet: str,
    diagnostics: tuple[re.Pattern[str], ...],
    corrected: str,
) -> None:
    with TemporaryDirectory() as work:
        case = Path(work) / filename
        case.write_text(snippet, encoding="utf-8")
        run = _mypy(mypy, interpreter, case)
        lines = run.stdout.splitlines()
        if (
            run.returncode != 1
            or len(lines) != len(diagnostics)
            or any(
                pattern.fullmatch(line) is None
                for pattern, line in zip(diagnostics, lines, strict=True)
            )
            or run.stderr
        ):
            raise SystemExit(run.stdout + run.stderr)
        case.write_text(corrected, encoding="utf-8")
        _check_clean(_mypy(mypy, interpreter, case))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mypy", default="mypy")
    parser.add_argument("--python-executable", default=sys.executable)
    options = parser.parse_args()
    mypy: str = options.mypy
    interpreter: str = options.python_executable
    fixtures = Path(__file__).resolve().parent
    _check_clean(_mypy(mypy, interpreter, fixtures / "valid.py"))

    source = (fixtures / "connections.py.case").read_text(encoding="utf-8")
    expected: dict[int, tuple[str, str]] = {}
    for number, line in enumerate(source.splitlines(), start=1):
        if "# error: " not in line:
            continue
        match = re.search(r"# error: (.*?)\s+\[([a-z-]+)\]$", line)
        if match is None:
            raise SystemExit(f"Malformed diagnostic annotation on line {number}")
        expected[number] = (match[1], match[2])
    with TemporaryDirectory() as work:
        case = Path(work) / "connections.py"
        case.write_text(source, encoding="utf-8")
        run = _mypy(mypy, interpreter, case)
        remaining = expected.copy()
        for line in run.stdout.splitlines():
            match = re.fullmatch(
                r".*connections\.py:(\d+): error: (.*?)\s+\[([a-z-]+)\]", line
            )
            if match is None:
                raise SystemExit(run.stdout + run.stderr)
            number = int(match[1])
            if remaining.pop(number, None) != (match[2], match[3]):
                raise SystemExit(run.stdout + run.stderr)
        if run.returncode != 1 or remaining or run.stderr:
            raise SystemExit(
                f"Expected diagnostics on lines {list(expected)}:\n{run.stdout}{run.stderr}"
            )

        source = source.replace("ticks=Address(3)", "ticks=Tick(3)")
        source = source.replace(
            'memory="ddr4_2400r_1ch"', "memory=RamulatorPreset.DDR4_2400R_1CH"
        )
        source = source.replace("period=Address(1000)", "period=Tick(1000)")
        source = source.replace(
            "issue_interval=Address(1000)", "issue_interval=Tick(1000)"
        )
        corrected = source.replace("latency=Address(10)", "latency=Tick(10)")
        corrected = corrected.replace(
            "one.requests, two.requests", "one.requests, ram.input"
        )
        corrected = corrected.replace(
            "mover.input, ram.input", "mover.requests, ram.input"
        )
        corrected = corrected.replace(
            "mover.requests, core.machine_external_interrupt",
            "mover.interrupt, core.machine_external_interrupt",
        )
        corrected = corrected.replace(
            "dram.input, ram.input", "one.requests, dram.input"
        )
        corrected = corrected.replace(
            "router.inputs[0], banks.input", "router.outputs[0], banks.input"
        )
        corrected = corrected.replace(
            "one.requests, console)", "one.requests, console.input)"
        )
        corrected = corrected.replace('machine_mode="yes"', "machine_mode=True")
        corrected = corrected.replace(
            "connect_interrupt(core.ifetch,", "connect_interrupt(timer.interrupt,"
        )
        corrected = corrected.replace(
            "connect(timer.interrupt,", "connect(core.ifetch,"
        )
        corrected = corrected.replace(
            "split.ifetch, split.daccess", "split.ifetch, ram.input"
        )
        corrected = corrected.replace(
            "split.daccess, split.ifetch", "split.daccess, banks.input"
        )
        corrected = corrected.replace(
            "up.outputs[0], down.outputs[0]", "up.outputs[0], down.inputs[0]"
        )
        corrected = corrected.replace(
            "cache.input, ram.input", "cache.requests, ram.input"
        )
        corrected = corrected.replace(
            "split.daccess, cache.requests", "split.daccess, cache.input"
        )
        corrected = corrected.replace(
            "pipeline.ifetch, pipeline.daccess", "pipeline.ifetch, cache.input"
        )
        corrected = corrected.replace(
            "connect_interrupt(timer.interrupt, pipeline.daccess)",
            "connect_interrupt(timer.interrupt, pipeline.timer_interrupt)",
        )
        corrected = corrected.replace(
            "up.outputs[0], shared.requests", "up.outputs[0], shared.input"
        )
        case.write_text(corrected, encoding="utf-8")
        _check_clean(_mypy(mypy, interpreter, case))

    snippet = (
        "from gem5rs import Address, Board, NativeDram, Read, Tick, Traffic\n"
        "\n"
        "def assemble() -> None:\n"
        "    board = Board()\n"
        "    source = board.add(Traffic([Read(Tick(0), Address(0), 1)]))\n"
        "    dram = board.add(NativeDram(size_bytes=64, ticks_per_second=1_000_000_000_000))\n"
        "    board.connect(dram.input, source.requests)\n"
    )
    native_diagnostics = (
        re.compile(
            r".*native_dram\.py:7: error: Argument 1 to \"connect\" of \"Board\" has "
            r"incompatible type \"TargetIn\"; expected \"RequestOut\"  \[arg-type\]"
        ),
        re.compile(
            r".*native_dram\.py:7: error: Argument 2 to \"connect\" of \"Board\" has "
            r"incompatible type \"RequestOut\"; expected \"TargetIn\"  \[arg-type\]"
        ),
    )
    _check_diagnostics(
        mypy,
        interpreter,
        "native_dram.py",
        snippet,
        native_diagnostics,
        snippet.replace(
            "board.connect(dram.input, source.requests)",
            "board.connect(source.requests, dram.input)",
        ),
    )

    snippet = (
        "from pathlib import Path\n"
        "\n"
        "from gem5rs import LinuxPayload, NativeDram, P6Boot, P6FixedMemory, P6NativeMemory, Tick\n"
        "\n"
        "\n"
        "def boot() -> None:\n"
        "    P6Boot(\n"
        '        firmware=Path("fw"),\n'
        '        dtb=Path("dtb"),\n'
        '        payload=LinuxPayload(Path("Image"), Path("initramfs")),\n'
        "        events=1,\n"
        "        ticks=Tick(1),\n"
        "        instructions=1,\n"
        "        memory=NativeDram(size_bytes=64, ticks_per_second=1_000_000_000_000),\n"
        '        disk="root.ext4",\n'
        "    )\n"
        '    P6FixedMemory(latency=Path("x"))\n'
    )
    p6_diagnostics = (
        re.compile(
            r".*p6_memory\.py:14: error: Argument \"memory\" to \"P6Boot\" has "
            r"incompatible type \"NativeDram\"; expected "
            r"\"P6FixedMemory \| P6NativeMemory \| RamulatorPreset\"  \[arg-type\]"
        ),
        re.compile(
            r".*p6_memory\.py:15: error: Argument \"disk\" to \"P6Boot\" has "
            r"incompatible type \"str\"; expected \"Path \| None\"  \[arg-type\]"
        ),
        re.compile(
            r".*p6_memory\.py:17: error: Argument \"latency\" to \"P6FixedMemory\" "
            r"has incompatible type \"Path\"; expected \"Tick\"  \[arg-type\]"
        ),
    )
    _check_diagnostics(
        mypy,
        interpreter,
        "p6_memory.py",
        snippet,
        p6_diagnostics,
        snippet.replace(
            "memory=NativeDram(size_bytes=64, ticks_per_second=1_000_000_000_000),",
            "memory=P6NativeMemory(),",
        )
        .replace(
            'P6FixedMemory(latency=Path("x"))',
            "P6FixedMemory(latency=Tick(1))",
        )
        .replace('disk="root.ext4"', 'disk=Path("root.ext4")'),
    )

    snippet = (
        "from gem5rs import FixedPriorityQosPolicy, NativeDram\n"
        "\n"
        "def assemble() -> None:\n"
        "    NativeDram(\n"
        "        size_bytes=64,\n"
        "        ticks_per_second=1_000_000_000_000,\n"
        '        qos_policy=FixedPriorityQosPolicy({"traffic": "high"}),\n'
        "    )\n"
    )
    qos_policy_diagnostics = (
        re.compile(
            r".*qos_policy\.py:7: error: Dict entry 0 has incompatible type "
            r'"str": "str"; expected "str": "int"  \[dict-item\]'
        ),
    )
    _check_diagnostics(
        mypy,
        interpreter,
        "qos_policy.py",
        snippet,
        qos_policy_diagnostics,
        snippet.replace('"high"', "1"),
    )

    snippet = (
        "from gem5rs import DirectionPredictor, PipelineConfig\n"
        "\n"
        "def config() -> None:\n"
        '    PipelineConfig(direction_predictor="gshare")\n'
    )
    direction_predictor_diagnostics = (
        re.compile(
            r'.*direction_predictor\.py:4: error: Argument "direction_predictor" '
            r'to "PipelineConfig" has incompatible type "str"; expected '
            r'"DirectionPredictor"  \[arg-type\]'
        ),
    )
    _check_diagnostics(
        mypy,
        interpreter,
        "direction_predictor.py",
        snippet,
        direction_predictor_diagnostics,
        snippet.replace('"gshare"', "DirectionPredictor.GSHARE"),
    )

    print(
        f"Typing checks passed: assembly, {len(expected) + len(native_diagnostics) + len(p6_diagnostics) + len(qos_policy_diagnostics) + len(direction_predictor_diagnostics)} diagnostics, and corrected assembly"
    )


if __name__ == "__main__":
    main()
