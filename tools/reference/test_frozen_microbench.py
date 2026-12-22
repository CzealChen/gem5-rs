from __future__ import annotations

import json
import unittest
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

from frozen_microbench import reference_input


class FrozenMicroBenchTests(unittest.TestCase):
    def test_frozen_inputs_use_their_own_digest_and_shared_markers(self) -> None:
        root = Path(__file__).resolve().parents[2]
        for name in ("test", "train"):
            with self.subTest(name=name):
                elf, digest, count = reference_input(root, name)
                self.assertEqual(elf.name, f"microbench-{name}.elf")
                self.assertEqual(digest, sha256(elf.read_bytes()).hexdigest())
                self.assertEqual(count, 10)

    def test_train_rejects_invalid_shared_item_manifest(self) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            elf = root / "tests/baselines/p5/microbench-train.elf"
            elf.parent.mkdir(parents=True)
            elf.write_bytes(b"train")
            elf.with_suffix(".json").write_text(
                json.dumps({"elf_sha256": sha256(b"train").hexdigest()})
            )
            shared = root / "tests/baselines/p2/microbench-test.json"
            shared.parent.mkdir(parents=True)
            invalid: object
            for invalid in ([], {}, {"expected_items": []}, {"expected_items": [1]}):
                with self.subTest(invalid=invalid):
                    shared.write_text(json.dumps(invalid))
                    with self.assertRaisesRegex(ValueError, "MicroBench"):
                        reference_input(root, "train")
