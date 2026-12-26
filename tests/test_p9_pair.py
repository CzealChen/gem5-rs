import gzip
import json
import subprocess
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory


class PairTest(unittest.TestCase):
    def test_different_o3_config_is_rejected_before_simulation(self) -> None:
        with TemporaryDirectory() as directory:
            archive = Path("docs/observations/p7-ooo.json.gz")
            raw = json.loads(gzip.decompress(archive.read_bytes()))["gem5"]["test"][
                "raw"
            ]
            raw["config.ini"] = raw["config.ini"].replace(
                "issueWidth=8", "issueWidth=4"
            )
            for name, text in raw.items():
                (Path(directory) / name).write_text(text)
            result = subprocess.run(
                [sys.executable, "tools/p9_pair.py", "--reference", directory],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("system.cpu.issuewidth", result.stderr)

    def test_frozen_test_matches_o3_counts_and_local_retirement_hashes(self) -> None:
        report = subprocess.check_output(
            [sys.executable, "tools/p9_pair.py"], text=True
        )
        data = json.loads(report)
        self.assertEqual(len(data["regions"]), 10)
        self.assertEqual(data["gem5"]["ticks"], 331917000)
        self.assertEqual(data["rust"]["committed"], 711905)
        self.assertIsNone(data["first_count_difference"])
        self.assertIsNone(data["first_local_hash_difference"])
        self.assertGreater(data["gem5"]["icache"], 0)
        self.assertGreater(data["rust"]["dcache"], 0)


if __name__ == "__main__":
    unittest.main()
