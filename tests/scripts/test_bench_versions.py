"""Self-tests of scripts/bench_versions.py (no package needed, no timing): what the table says about two builds."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import bench_versions


class Table(unittest.TestCase):
    def test_a_verdict_needs_every_round(self) -> None:
        old: list[dict[str, float | None]] = [{"a": 1.0, "b": 1.0, "c": 2.0, "gone": 1.0, "new": None}] * 3
        new: list[dict[str, float | None]] = [
            {"a": 1.2, "b": 1.5, "c": 1.0, "gone": None, "new": 1.0},
            {"a": 1.1, "b": 1.5, "c": 1.2, "gone": None, "new": 1.0},
            {"a": 1.3, "b": 1.02, "c": 1.4, "gone": None, "new": 1.0},
        ]
        table = bench_versions.compare(old, new, 0.05)
        rows = [[cell.strip() for cell in line.split("|")[1:-1]] for line in table.splitlines()[2:-2]]
        self.assertEqual(
            rows,
            [
                ["b", "1e+03", "1.5e+03", "1.50", "1.02 to 1.50", ""],
                ["a", "1e+03", "1.2e+03", "1.20", "1.10 to 1.30", "slower"],
                ["c", "2e+03", "1.2e+03", "0.60", "0.50 to 0.70", "faster"],
            ],
        )
        self.assertEqual(
            table.splitlines()[-1],
            "3 operations: 1 slower, 1 faster, by more than 5% in every round. 2 are not in both builds.",
        )


if __name__ == "__main__":
    unittest.main()
