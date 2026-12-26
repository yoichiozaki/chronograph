"""What the documents state about the repository, against the repository."""

from __future__ import annotations

import re
import unittest
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def page(name: str) -> str:
    return (ROOT / name).read_text(encoding="utf-8")


def release() -> str:
    """The section of the changelog about the current release."""
    return page("CHANGELOG.md").split("\n## ")[1]


class Conformance(unittest.TestCase):
    def test_the_counts_of_the_opencypher_suite(self) -> None:
        # Its runner (crates/chronograph-core/tests/tck.rs) fails unless exactly the listed scenarios fail.
        place = "crates/chronograph-core/tests/data/tck"
        features = [file.read_text(encoding="utf-8") for file in (ROOT / place / "features").rglob("*.feature")]
        scenarios = sum(len(re.findall(r"^\s*Scenario(?: Outline)?:", text, re.MULTILINE)) for text in features)
        reasons = Counter(re.findall(r"^[^#\n]+ => ([^:\n]+):", page(f"{place}/exclusions.txt"), re.MULTILINE))
        listed = reasons.total()
        passing = scenarios - listed

        found = re.findall(r"passes\s+(\d+) of its (\d+) scenarios and lists the (\d+)", release())
        self.assertEqual(found, [(str(passing), str(scenarios), str(listed))])
        self.assertIn(f"`{place}`", release())

        section = page("docs/query.md").split("\n## Conformance\n")[1].split("\n## ")[0]
        for statement in (
            f"the {len(features)} feature files",
            f"{scenarios} scenarios (",
            f"{passing} pass. The other {listed} are\n",
        ):
            self.assertIn(statement, section)
        rows = [int(count) for count in re.findall(r"^\| .* \| (\d+) \|$", section, re.MULTILINE)]
        self.assertEqual(sorted(rows), sorted(reasons.values()))

        inventory = f"({scenarios} scenarios: {passing} pass, {listed} listed with reasons;"
        self.assertIn(inventory, page("docs/verification.md"))
        self.assertIn(f"{len(features)} files, {scenarios} scenarios", page(f"{place}/README.md"))


if __name__ == "__main__":
    unittest.main()
