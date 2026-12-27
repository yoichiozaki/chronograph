"""Self-tests of scripts/mutation_controls.py: every mutation still applies, and its test exists.

The mutations themselves take more than an hour and run in the full profile only. Whoever changes the
code that one of them replaces, or renames the test that catches it, learns that here instead."""

from __future__ import annotations

import contextlib
import io
import os
import re
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import mutation_controls
import verify
from mutation_controls import MUTATIONS, ROOT, selected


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

    def test_parts_and_texts_select_mutations(self) -> None:
        everything = list(range(len(MUTATIONS)))
        self.assertEqual(selected(), everything)
        self.assertEqual(sorted(i for k in (1, 2, 3) for i in selected(f"{k}/3")), everything)
        matching = selected(match="SYMBOLS.rs")
        self.assertEqual({MUTATIONS[i].file.rsplit("/")[-1] for i in matching}, {"symbols.rs"})
        self.assertEqual(selected(match="no such mutation"), [])
        for shard in ("0/4", "5/4", "1/0", "4", "a/b"):
            with self.subTest(shard), self.assertRaises(ValueError):
                selected(shard)

    def test_the_documentation_lists_them(self) -> None:
        text = (ROOT / "docs" / "verification.md").read_text(encoding="utf-8")
        table = text.split("| Mutant | Caught by |\n|---|---|\n", 1)[1].split("\n\n", 1)[0].splitlines()
        listed = [re.search(r"\| `(?:\w+::)*(\w+)`[^|]*\|$", row) for row in table]
        self.assertEqual(sorted(m[1] for m in listed if m), sorted(m.test.rsplit("::", 1)[-1] for m in MUTATIONS))


class Script(mutation_controls.Mutation):
    """A mutant whose test is a Python program, the text that replaces the old one."""

    def binary(self) -> list[str]:
        return [sys.executable, "-c", "print('test result: ok. 1 passed; 0 failed; 0 ignored')"]

    def command(self) -> list[str]:
        return [sys.executable, self.file]


class Runs(unittest.TestCase):
    def test_a_mutant_that_loops_forever_is_not_caught(self) -> None:
        failure = "print('test t ... FAILED', flush=True)\n"
        programs = {
            "fails": f"{failure}exit(101)\n",
            "passes": "print('test t ... ok')\n",
            "does not compile": "exit(101)\n",
            # Its test failed, but something else goes on: what the run would show is not known.
            "loops": f"import time\n{failure}time.sleep(600)\n",
        }
        with (
            tempfile.TemporaryDirectory() as tmp,
            mock.patch.object(verify, "ROOT", Path(tmp)),
            mock.patch.object(verify, "EVIDENCE_ROOT", Path(tmp) / "evidence"),
            mock.patch.object(mutation_controls, "ROOT", Path(tmp)),
            mock.patch.object(mutation_controls, "MUTANT_LIMIT", 5),
            mock.patch.object(mutation_controls, "CAMPAIGN_MUTANT", None),
            mock.patch.object(mutation_controls, "copy_sources", lambda dest: (dest / "t.py").write_text("old\n")),
            mock.patch.object(
                mutation_controls, "MUTATIONS", [Script(name, "t.py", "old\n", p, "t") for name, p in programs.items()]
            ),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            runner = verify.Runner("mutants", dict(os.environ), "fixture", limit=mutation_controls.LIMIT)
            code = mutation_controls.run_mutants(runner, runner.env, Path(tmp), range(len(programs)))
        self.assertEqual(code, 1)
        caught = {m["mutation"]: m["caught"] for m in runner.extra["mutations"]}  # type: ignore[attr-defined]
        self.assertEqual(caught, {"fails": True, "passes": False, "does not compile": False, "loops": False})
        self.assertRegex(runner.results[-1].note, r"^ended after \d+\.\d+s without a result")
        self.assertEqual([r.status for r in runner.results if r.mandatory], ["PASS", "PASS", "FAIL", "FAIL", "FAIL"])


if __name__ == "__main__":
    unittest.main()
