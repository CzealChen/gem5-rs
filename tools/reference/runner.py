from __future__ import annotations

import os
import subprocess
from collections.abc import Sequence
from pathlib import Path


def run_gem5(
    gem5: Path,
    script: Path,
    script_args: Sequence[str],
    output: Path,
    debug_end: int | None = None,
) -> tuple[str, str]:
    output.mkdir(parents=True, exist_ok=True)
    debug = output / "debug.log"
    if debug.exists():
        debug.unlink()
    environment = os.environ.copy()
    reference = str(script.parent)
    existing = environment.get("PYTHONPATH")
    environment["PYTHONPATH"] = (
        reference if not existing else f"{reference}{os.pathsep}{existing}"
    )
    command = [
        str(gem5),
        f"--outdir={output}",
        "--debug-flags=Replay,DRAM,MemCtrl,DRAMState",
        f"--debug-file={debug.name}",
    ]
    if debug_end is not None:
        command.append(f"--debug-end={debug_end}")
    command.extend([str(script), *script_args])
    completed = subprocess.run(
        command,
        check=False,
        text=True,
        capture_output=True,
        env=environment,
    )
    (output / "stdout.log").write_text(completed.stdout, encoding="utf-8")
    (output / "stderr.log").write_text(completed.stderr, encoding="utf-8")
    completed.check_returncode()
    return completed.stdout, debug.read_text(encoding="utf-8")
