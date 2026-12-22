from __future__ import annotations

import json
from hashlib import sha256
from pathlib import Path

FROZEN_INPUTS = {
    "test": "p2/microbench-test.elf",
    "train": "p5/microbench-train.elf",
}


def frozen_elf(root: Path, name: str) -> Path:
    return root / "tests/baselines" / FROZEN_INPUTS[name]


def manifest(elf: Path) -> dict[str, object]:
    path = elf.with_suffix(".json")
    value: object = json.loads(path.read_text())
    if not isinstance(value, dict) or not all(isinstance(key, str) for key in value):
        raise ValueError(f"invalid MicroBench manifest: {path}")
    return dict(value)


def reference_input(root: Path, name: str) -> tuple[Path, str, int]:
    elf = frozen_elf(root, name)
    selected = manifest(elf)
    digest = sha256(elf.read_bytes()).hexdigest()
    if selected.get("elf_sha256") != digest:
        raise ValueError("frozen MicroBench ELF digest mismatch")
    shared = selected if name == "test" else manifest(frozen_elf(root, "test"))
    items = shared.get("expected_items")
    if (
        not isinstance(items, list)
        or not items
        or not all(isinstance(item, str) for item in items)
    ):
        raise ValueError("invalid MicroBench item list")
    return elf, digest, len(items)
