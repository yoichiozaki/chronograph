"""Self-tests of scripts/mutation_controls.py: every mutation still applies, and its test exists.

The mutations themselves take most of an hour and run in the full profile only. Whoever changes the
code that one of them replaces, or renames the test that catches it, learns that here instead."""

from __future__ import annotations

import re
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from mutation_controls import MUTATIONS, ROOT


class Mutations(unittest.TestCase):
    def test_every_mutation_applies_exactly_once_and_changes_something(self) -> None:
        for m in MUTATIONS:
            with self.subTest(m.name):
                self.assertEqual((ROOT / m.file).read_text(encoding="utf-8").count(m.old), 1, f"{m.file}: {m.old}")
                self.assertNotEqual(m.old, m.new)

    def test_every_mutation_names_a_test_that_exists(self) -> None:
        for m in MUTATIONS:
            with self.subTest(m.name):
                crate = ROOT / "crates" / m.package
                files = sorted((crate / "src").rglob("*.rs")) if m.target == "lib" else [crate / f"tests/{m.target}.rs"]
                test = re.compile(rf"\bfn {re.escape(m.test.rsplit('::', 1)[-1])}\(")
                self.assertTrue(any(test.search(f.read_text(encoding="utf-8")) for f in files), m.test)

    def test_the_documentation_lists_them(self) -> None:
        text = (ROOT / "docs" / "verification.md").read_text(encoding="utf-8")
        table = text.split("| Mutant | Caught by |\n|---|---|\n", 1)[1].split("\n\n", 1)[0].splitlines()
        listed = [re.search(r"\| `(?:\w+::)*(\w+)`[^|]*\|$", row) for row in table]
        self.assertEqual(sorted(m[1] for m in listed if m), sorted(m.test.rsplit("::", 1)[-1] for m in MUTATIONS))


if __name__ == "__main__":
    unittest.main()
