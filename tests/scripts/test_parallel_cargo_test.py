"""Self-tests of scripts/parallel_cargo_test.py: it runs the programs that cargo would run, several at a time, and says
what they say."""

from __future__ import annotations

import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import parallel_cargo_test
import verify
from parallel_cargo_test import Program, programs, run_all

# Two of these end only if both run at the same time.
MEETS = """
import pathlib, sys, time
print("begin", sys.argv[1], flush=True)
pathlib.Path(sys.argv[1]).touch()
end = time.monotonic() + 60
while not pathlib.Path(sys.argv[2]).exists():
    assert time.monotonic() < end
    time.sleep(0.01)
print("end", sys.argv[1])
"""
# Stands for cargo: says which programs there are, and notes how it was called.
CARGO = """
import pathlib, sys
here = pathlib.Path(__file__).parent
with open(here / "calls", "a") as calls:
    print(*sys.argv[1:], file=calls)
if "--no-run" in sys.argv:
    print((here / "messages").read_text())
else:
    print("test result: ok. 3 passed; 0 failed; 0 ignored")
sys.exit("--broken" in sys.argv)
"""


def artifact(directory: Path, target: str, kind: str, executable: str | None, *, test: bool = True) -> str:
    message = {
        "reason": "compiler-artifact",
        "manifest_path": str(directory / "Cargo.toml"),
        "target": {"name": target, "kind": [kind]},
        "profile": {"test": test},
        "executable": executable,
    }
    return json.dumps(message)


class CargoTest(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()

    def script(self, name: str, *lines: str, code: int = 0) -> str:
        """An executable file that prints these lines and ends with this code."""
        file = self.root / (f"{name}.bat" if os.name == "nt" else name)
        if os.name == "nt":
            file.write_text("\n".join(["@echo off", *(f"echo {line}" for line in lines), f"exit /b {code}"]))
        else:
            file.write_text("\n".join(["#!/bin/sh", *(f"echo '{line}'" for line in lines), f"exit {code}"]))
            file.chmod(0o755)
        return str(file)

    def python(self, name: str, code: str, *arguments: str) -> Program:
        return Program("package", name, (sys.executable, "-c", code, *arguments), self.root)

    def test_the_programs_are_those_that_run_tests(self) -> None:
        crate = self.root / "crate"
        messages = [
            artifact(crate, "crate", "lib", None, test=False),
            artifact(crate, "crate", "lib", "/t/crate-1"),
            artifact(crate, "tool", "bin", "/t/tool", test=False),
            artifact(crate, "an_example", "example", "/t/an_example", test=False),
            artifact(crate, "paths", "test", "/t/paths-2"),
            '{"reason": "build-finished", "success": true}',
            "not a message",
        ]
        expected = [
            Program("crate", "lib", ("/t/crate-1",), crate),
            Program("crate", "paths", ("/t/paths-2",), crate),
        ]
        self.assertEqual(programs("\n".join(messages)), expected)

    def test_programs_run_side_by_side_and_print_in_one_piece(self) -> None:
        tests = [self.python("a", MEETS, "a", "b"), self.python("b", MEETS, "b", "a")]
        printed = {run.program.target: (run.code, text) for run, text in run_all(tests, 2)}
        self.assertEqual(printed, {name: (0, f"begin {name}\nend {name}\n") for name in "ab"})

    def test_what_takes_long_is_named_with_what_it_has_printed(self) -> None:
        go_on = self.root / "go on"

        class Shown(io.StringIO):
            def write(self, text: str) -> int:
                if "so far" in text:
                    go_on.touch()
                return super().write(text)

        code = """
import pathlib, sys, time
print("so far", flush=True)
while not pathlib.Path(sys.argv[1]).exists():
    time.sleep(0.01)
print("the rest")
"""
        shown = Shown()
        with mock.patch.object(parallel_cargo_test, "PATIENCE", 0.05), contextlib.redirect_stdout(shown):
            ((run, rest),) = run_all([self.python("slow", code, str(go_on))], 1)
        self.assertRegex(shown.getvalue(), r"\[package slow has been running for \d+ s\]\n")
        # (It can end between a look at it and the look at what it has printed.)
        lines = [line for line in (shown.getvalue() + rest).splitlines() if line and not line.startswith("[")]
        self.assertEqual((run.code, lines), (0, ["so far", "the rest"]))

    def run_main(self, *arguments: str) -> tuple[int, str, list[str]]:
        """Runs the script with the cargo from above. Returns its code, its output and the calls of cargo."""
        cargo = self.root / "cargo.py"
        cargo.write_text(CARGO)
        main = f"import sys, parallel_cargo_test as p; sys.exit(p.main(sys.argv[1:], [sys.executable, {str(cargo)!r}]))"
        done = subprocess.run(
            [sys.executable, "-c", main, *arguments],
            env=dict(os.environ, PYTHONPATH=str(Path(parallel_cargo_test.__file__).parent)),
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.assertEqual(done.stderr, "")
        return done.returncode, done.stdout, (self.root / "calls").read_text().splitlines()

    def test_a_program_that_fails_is_named_and_all_others_run(self) -> None:
        def result(passed: int, failed: int) -> str:
            return f"test result: {'FAILED' if failed else 'ok'}. {passed} passed; {failed} failed; 1 ignored"

        names = {"good": (5, 0), "bad": (4, 2), "ugly": (0, 1), "last": (7, 0)}
        for wrong in (True, False):
            with self.subTest(wrong=wrong):
                (self.root / "calls").unlink(missing_ok=True)
                chosen = {name: counts for name, counts in names.items() if wrong or not counts[1]}
                messages = [
                    artifact(self.root, name, "test", self.script(name, result(*counts), code=101 if counts[1] else 0))
                    for name, counts in chosen.items()
                ]
                (self.root / "messages").write_text("\n".join(messages))
                code, output, calls = self.run_main("--locked", "--profile", "fast")
                self.assertEqual(code, 101 if wrong else 0)
                counts = verify.cargo_test_counts(output)
                self.assertEqual(counts["passed"], 3 + sum(passed for passed, _ in chosen.values()))
                self.assertEqual((counts["failed"], counts["suites"]), (3 if wrong else 0, 1 + len(chosen)))
                self.assertEqual("error: 2 of 4 test programs failed: " in output, wrong)
                if wrong:
                    named = output.partition("programs failed: ")[2]
                    self.assertEqual(named.count("(exit code 101)"), 2)
                    self.assertTrue(" bad (" in named and " ugly (" in named, named)
                build = "test --locked --profile fast --no-run --message-format=json-render-diagnostics"
                self.assertEqual(calls, [build, "test --locked --profile fast --doc"])

    def test_filters_and_harness_arguments_reach_only_the_selected_targets(self) -> None:
        message = artifact(self.root, "tool", "bin", sys.executable)
        package = ["-p", "crate", "--profile", "fast"]
        harness = ["--", "--ignored"]
        for target in ([], ["--test", "merge"], ["--lib"], ["--bin=tool"], ["--doc"]):
            with (
                self.subTest(target=target),
                mock.patch("subprocess.run", return_value=subprocess.CompletedProcess([], 0, message)) as cargo,
                mock.patch.object(parallel_cargo_test, "run_all", return_value=[]) as run,
                mock.patch.dict(os.environ),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                args = [*package, *target, "only_this_test"]
                self.assertEqual(parallel_cargo_test.main([*args, *harness]), 0)
                calls = [call.args[0] for call in cargo.call_args_list]
                if target == ["--doc"]:
                    self.assertEqual(calls, [["cargo", "test", *args, *harness]])
                    run.assert_not_called()
                    continue
                (program,) = run.call_args.args[0]
                self.assertEqual(program.command, (sys.executable, "only_this_test", "--ignored"))
                self.assertEqual(program.target, "tool")
                self.assertIn("--no-run", calls[0])
                self.assertNotIn("--", calls[0])
                self.assertEqual(calls[1:], [] if target else [["cargo", "test", *args, "--doc", *harness]])

    def test_nothing_runs_after_a_build_that_fails(self) -> None:
        (self.root / "messages").write_text(artifact(self.root, "good", "test", self.script("good", "I run")))
        code, output, calls = self.run_main("--broken")
        self.assertEqual((code, output, len(calls)), (1, "", 1))


if __name__ == "__main__":
    unittest.main()
