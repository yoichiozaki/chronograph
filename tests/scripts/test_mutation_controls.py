"""Self-tests of scripts/mutation_controls.py: every mutation still applies, and its test exists.

The mutants themselves run in the full profile only. Whoever changes the code that one of them
replaces, or renames the test that catches it, learns that here instead."""

from __future__ import annotations

import contextlib
import io
import json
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
from mutation_controls import MUTATIONS, ROOT, Mutation, read_build, selected, switched


class Mutations(unittest.TestCase):
    def test_every_mutation_applies_exactly_once_and_changes_something(self) -> None:
        for m in MUTATIONS:
            with self.subTest(m.name):
                text = (ROOT / m.file).read_text(encoding="utf-8")
                self.assertEqual(text.count(m.old), 1, f"{m.file}: {m.old}")
                modules = sorted((ROOT / m.file).with_suffix("").rglob("*.rs")) if m.about else []
                text += "".join(module.read_text(encoding="utf-8") for module in modules)
                for part in m.about:
                    self.assertEqual(text.count(part), 1, f"{m.file}: {part}")
                self.assertNotEqual(m.old, m.new)

    def test_every_mutation_names_a_test_that_exists(self) -> None:
        for m in MUTATIONS:
            with self.subTest(m.name):
                crate = ROOT / "crates" / m.package
                files = sorted((crate / "src").rglob("*.rs")) if m.target == "lib" else [crate / f"tests/{m.target}.rs"]
                test = re.compile(rf"\bfn {re.escape(m.test.rsplit('::', 1)[-1])}\(")
                self.assertTrue(any(test.search(f.read_text(encoding="utf-8")) for f in files), m.test)

    def test_a_text_selects_mutations(self) -> None:
        self.assertEqual(selected(), list(range(1, len(MUTATIONS) + 1)))
        matching = selected("SYMBOLS.rs")
        self.assertEqual({MUTATIONS[number - 1].file.rsplit("/")[-1] for number in matching}, {"symbols.rs"})
        self.assertEqual(selected("no such mutation"), [])

    def test_nearly_all_of_them_share_one_build(self) -> None:
        # Every other one costs a build of half a minute.
        alone = []
        for file in {m.file for m in MUTATIONS}:
            mutations = {number: m for number, m in enumerate(MUTATIONS, 1) if m.file == file}
            original = (ROOT / file).read_text(encoding="utf-8")
            text, lines = switched(original, mutations)
            alone += [m.name for number, m in mutations.items() if number not in lines]
            for number, within in lines.items():
                body = "\n".join(text.split("\n")[within.start - 1 : within.stop - 1])
                self.assertIn(mutations[number].change(original)[2], body)
        self.assertLessEqual(len(alone), 5, alone)

    def test_the_campaign_has_the_mutant_that_it_must_detect(self) -> None:
        self.assertIn("skipped decrease propagation", MUTATIONS[mutation_controls.CAMPAIGN_MUTANT - 1].name)

    def test_the_documentation_lists_them(self) -> None:
        text = (ROOT / "docs" / "verification.md").read_text(encoding="utf-8")
        table = text.split("| Mutant | Caught by |\n|---|---|\n", 1)[1].split("\n\n", 1)[0].splitlines()
        listed = [re.search(r"\| `(?:\w+::)*(\w+)`[^|]*\|$", row) for row in table]
        self.assertEqual(sorted(m[1] for m in listed if m), sorted(m.test.rsplit("::", 1)[-1] for m in MUTATIONS))


SOURCE = """\
pub const LIMIT: u32 = 3;

pub fn small(x: u32) -> bool {
    x < LIMIT
}

pub const fn twice(x: u32) -> u32 {
    x * 2
}

pub fn both(x: u32) -> bool {
    small(x) && x != 1
}
"""


def mutation(old: str, new: str, name: str = "") -> Mutation:
    return Mutation(name or new, "x.rs", old, new, "t")


class Switched(unittest.TestCase):
    def test_a_function_gets_a_body_for_each_of_its_mutants(self) -> None:
        text, lines = switched(
            SOURCE,
            {
                1: mutation("x < LIMIT", "x <= LIMIT"),
                # What the old and the new text have in common does not count, not even a signature.
                2: mutation("pub fn small(x: u32) -> bool {\n", "pub fn small(x: u32) -> bool {\n    return true;\n"),
                7: mutation("&& x != 1", ""),
            },
        )
        expected = """\
pub const LIMIT: u32 = 3;

pub fn small(x: u32) -> bool { if crate::is_mutant(1) {
    x <= LIMIT
} else if crate::is_mutant(2) {
    return true;
    x < LIMIT
} else {
    x < LIMIT
} }

pub const fn twice(x: u32) -> u32 {
    x * 2
}

pub fn both(x: u32) -> bool { if crate::is_mutant(7) {
    small(x)\x20
} else {
    small(x) && x != 1
} }
"""
        self.assertEqual(text, expected)
        self.assertEqual(lines, {1: range(3, 6), 2: range(5, 9), 7: range(16, 19)})

    def test_what_is_not_in_one_body_needs_a_build_of_its_own(self) -> None:
        alone = {
            1: mutation("LIMIT: u32 = 3", "LIMIT: u32 = 4"),
            2: mutation("small(x: u32) -> bool {\n    x <", "small(y: u32) -> bool {\n    y <"),
            3: mutation("x * 2", "x * 3"),  # the compiler may evaluate it
            4: mutation("LIMIT\n}\n\npub const fn", "LIMIT + 1\n}\n\nconst fn"),
        }
        self.assertEqual(switched(SOURCE, alone), (SOURCE, {}))


class Messages(unittest.TestCase):
    def test_a_build_names_its_test_binaries_and_errors(self) -> None:
        def artifact(target: str, kind: str, executable: str | None, *, test: bool = True) -> dict[str, object]:
            return {
                "reason": "compiler-artifact",
                "manifest_path": "/tmp/a b/crates/chronograph-core/Cargo.toml",
                "target": {"name": target, "kind": [kind]},
                "profile": {"test": test},
                "executable": executable,
            }

        spans = [{"file_name": "crates\\chronograph-core\\src\\sssp.rs", "line_start": 7}]
        messages = [
            artifact("chronograph_core", "lib", None, test=False),
            artifact("chronograph_core", "lib", "/t/core-1"),
            artifact("controls", "test", "/t/controls-2"),
            {"reason": "compiler-message", "message": {"level": "warning", "spans": spans}},
            {"reason": "compiler-message", "message": {"level": "error", "spans": spans}},
            {"reason": "build-finished", "success": False},
        ]
        built = read_build(
            "   Compiling x\n" + "\n".join(json.dumps(m) for m in messages) + "\nerror: could not compile\n"
        )
        self.assertEqual(
            built.binaries,
            {("chronograph-core", "lib"): "/t/core-1", ("chronograph-core", "controls"): "/t/controls-2"},
        )
        self.assertEqual(built.errors, [("crates/chronograph-core/src/sssp.rs", 7)])


# What stands for cargo: the fifth mutant does not compile together with the others.
CARGO = """\
import json, os, pathlib, sys
source = pathlib.Path("x.rs").read_text(encoding="utf-8")
if "--no-run" not in sys.argv:
    assert "is_mutant" not in source and "new 5" in source and "new 1" not in source, source
    print("test t ... FAILED")
    sys.exit(101)
if "is_mutant(5)" in source:
    line = source[: source.index("new 5")].count("\\n") + 1
    error = {"level": "error", "spans": [{"file_name": "x.rs", "line_start": line}]}
    print(json.dumps({"reason": "compiler-message", "message": error}))
    sys.exit(101)
artifact = {"reason": "compiler-artifact", "manifest_path": "crates/chronograph-core/Cargo.toml"}
artifact |= {"target": {"name": "controls", "kind": ["test"]}, "profile": {"test": True}}
print(json.dumps(artifact | {"executable": os.environ["TEST_BINARY"]}))
"""
# What stands for the test binary, which learns from the environment which mutant it is.
BINARY = """\
import os, sys, time
mutant = os.environ.get("CHRONOGRAPH_MUTANT")
failed = mutant in ("1", "4")
print(f"test t ... {'FAILED' if failed else 'ok'}", flush=True)
if mutant == "4":
    time.sleep(600)
print(f"test result: {'FAILED' if failed else 'ok'}. {int(not failed)} passed; {int(failed)} failed; 0 ignored")
sys.exit(101 if failed or mutant == "3" else 0)
"""


def command(directory: Path, name: str, program: str) -> Path:
    """A command that runs a Python program."""
    script = directory / f"{name}.py"
    script.write_text(program, encoding="utf-8")
    launcher = directory / (f"{name}.cmd" if os.name == "nt" else name)
    if os.name == "nt":
        launcher.write_text(f'@"{sys.executable}" "{script}" %*\n', encoding="utf-8")
    else:
        launcher.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{script}" "$@"\n', encoding="utf-8")
        launcher.chmod(0o755)
    return launcher


class Runs(unittest.TestCase):
    def test_a_mutant_is_caught_if_its_test_fails_within_the_limit(self) -> None:
        mutations = [
            mutation(f"old {number}", f"new {number}", name)
            for number, name in enumerate(["fails", "passes", "crashes", "goes on forever", "does not compile"], 1)
        ]
        source = "".join(f"fn f{number}() {{\n    old {number}\n}}\n" for number in range(1, 6))

        def copy_sources(dest: Path) -> None:
            (dest / "crates" / "chronograph-core" / "src").mkdir(parents=True)
            (dest / "x.rs").write_text(source, encoding="utf-8", newline="\n")

        with (
            tempfile.TemporaryDirectory() as tmp,
            mock.patch.object(verify, "ROOT", Path(tmp)),
            mock.patch.object(verify, "EVIDENCE_ROOT", Path(tmp) / "evidence"),
            mock.patch.object(mutation_controls, "ROOT", Path(tmp)),
            mock.patch.object(mutation_controls, "MUTANT_LIMIT", 5),
            mock.patch.object(mutation_controls, "CAMPAIGN_MUTANT", None),
            mock.patch.object(mutation_controls, "copy_sources", copy_sources),
            mock.patch.object(mutation_controls, "MUTATIONS", mutations),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            command(Path(tmp), "cargo", CARGO)
            env = {**os.environ, "PATH": f"{tmp}{os.pathsep}{os.environ['PATH']}"}
            env["TEST_BINARY"] = str(command(Path(tmp), "binary", BINARY))
            runner = verify.Runner("mutants", env, "fixture", limit=mutation_controls.LIMIT)
            code = mutation_controls.run_mutants(runner, env, Path(tmp), range(1, 6), jobs=4)
            self.assertEqual((Path(tmp) / "x.rs").read_text(encoding="utf-8"), source)
        self.assertEqual(code, 1)
        self.assertEqual(runner.extra["built_together"], 4)
        caught = {m["mutation"]: m["caught"] for m in runner.extra["mutations"]}  # type: ignore[attr-defined]
        self.assertEqual(
            caught,
            # The last one has failed in a build of its own.
            {"fails": True, "passes": False, "crashes": False, "goes on forever": False, "does not compile": True},
        )
        self.assertEqual(runner.extra["baselines"], {"chronograph-core controls": "PASS"})
        notes = {r.note.split(" log=")[0].split(" after ")[0] for r in runner.results if r.name.startswith("caught by")}
        self.assertEqual(notes, {"exit=101", "exit=0", "ended"})


if __name__ == "__main__":
    unittest.main()
