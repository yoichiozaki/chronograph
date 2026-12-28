"""Self-tests of scripts/parallel_unittest.py: it runs the same tests as unittest with the same results, whatever
happens to its processes."""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import unittest
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import parallel_unittest
import verify

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "parallel_unittest.py"
OUTCOMES = """
import os, unittest

class One(unittest.TestCase):
    def test_passes(self):
        pass

    def test_fails(self):
        self.assertEqual(1, 2)

    def test_is_an_error(self):
        raise RuntimeError("no luck")

    @unittest.skip("no time")
    def test_is_skipped(self):
        pass

    @unittest.expectedFailure
    def test_fails_as_expected(self):
        self.fail()

    @unittest.expectedFailure
    def test_passes_unexpectedly(self):
        pass

    def test_has_parts(self):
        for i in range(3):
            with self.subTest(i=i):
                self.assertNotEqual(i, 1)

class Prepared(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.process = os.getpid()

    def test_1(self):
        self.assertEqual(self.process, os.getpid())

    def test_2(self):
        self.assertEqual(self.process, os.getpid())
"""
TALKS = """
import subprocess, sys, unittest

class Talks(unittest.TestCase):
    def test_talks(self):
        print("said by the test")
        subprocess.run([sys.executable, "-c", "print('said by its child')"], check=True)
        print("the last word", end="", file=sys.stderr)
"""
TAKES_TIME = """
import time, unittest

class Takes(unittest.TestCase):
    def test_time(self):
        time.sleep(2)
"""
DOES_NOT_END = """
import threading, unittest

class Leaves(unittest.TestCase):
    def test_a_thread(self):
        threading.Thread(target=threading.Event().wait).start()

class Other(unittest.TestCase):
    def test_other(self):
        pass
"""
BREAKS_DOWN = """
import os, unittest

class Breaks(unittest.TestCase):
    def test_1(self):
        pass

    def test_2(self):
        print("last words", flush=True)
        os._exit(7)

    def test_3(self):
        pass

class Other(unittest.TestCase):
    def test_4(self):
        pass
"""


def run(arguments: list[object], files: dict[str, str]) -> tuple[int, str]:
    """The exit code and the output of Python with these arguments and the directory of these files."""
    with tempfile.TemporaryDirectory() as tmp:
        for name, text in files.items():
            (Path(tmp) / name).write_text(text, encoding="utf-8")
        argv = [str(a) for a in arguments]
        env = {**os.environ, "PYTHONUTF8": "1"}
        done = subprocess.run(
            [sys.executable, "-I", *argv, "-s", tmp], env=env, stdout=-1, stderr=-2, encoding="utf-8", timeout=120
        )
        return done.returncode, done.stdout


def outcomes(output: str) -> Counter[str]:
    """How often each line of a test occurs, without the numbers of the summary."""
    return Counter(line for line in output.splitlines() if " ... " in line or re.match("  ?test_", line))


class Results(unittest.TestCase):
    def test_they_are_those_of_unittest(self) -> None:
        files = {
            "test_outcomes.py": OUTCOMES,
            "test_missing.py": "import nothing_of_this_name\n",
            "test_skipped.py": "import unittest\nraise unittest.SkipTest('not here')\n",
            "helper.py": "raise RuntimeError('this is no test')\n",
        }
        code, output = run([SCRIPT, "-j", 3], files)
        expected_code, expected = run(["-m", "unittest", "discover", "-v"], files)
        self.assertEqual((code, expected_code), (1, 1))
        self.assertEqual(outcomes(output), outcomes(expected))
        self.assertEqual(verify.unittest_counts(output), verify.unittest_counts(expected))
        self.assertEqual(sorted(verify.skip_reasons(output)), sorted(verify.skip_reasons(expected)))
        for text in ("AssertionError: 1 != 2", "RuntimeError: no luck", "nothing_of_this_name", "(i=1)"):
            self.assertIn(text, output)

    def test_what_a_test_prints_follows_its_line(self) -> None:
        output = run([SCRIPT], {"test_x.py": TALKS})[1]
        line = "test_talks (test_x.Talks.test_talks) ... ok"
        self.assertTrue(output.startswith(f"{line}\nsaid by the test\nsaid by its child\nthe last word\n"), output)

    def impatient(self, files: dict[str, str]) -> tuple[int, str]:
        """A copy of the script that waits for less time."""
        text = SCRIPT.read_text(encoding="utf-8")
        text = text.replace("PATIENCE = 60.0\n", "PATIENCE = 0.5\n").replace("ENDING = 30.0\n", "ENDING = 1.0\n")
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "impatient.py").write_text(text, encoding="utf-8")
            return run([Path(tmp) / "impatient.py", "-j", 2], files)

    def test_a_process_that_does_not_end_is_an_error_and_holds_nobody_up(self) -> None:
        code, output = self.impatient({"test_x.py": DOES_NOT_END})
        self.assertEqual(code, 1)
        for test in ("Leaves.test_a_thread", "Other.test_other"):
            self.assertRegex(output, rf"\(test_x\.{test}\) \.\.\. ok")
        self.assertEqual(verify.unittest_counts(output), {"ran": 2, "summary": 1, "errors": 1, "failed": 1})
        self.assertRegex(output, r"test_x\.Leaves\.test_a_thread\nthe process ended with exit code 1 after this test")
        self.assertIn("Timeout", output)  # and where its threads are

    def test_it_says_what_runs_while_nothing_ends(self) -> None:
        output = self.impatient({"test_x.py": TAKES_TIME})[1]
        self.assertRegex(output, r"(?m)^\[test_x\.Takes\.test_time has been running for \d+ s\]$")
        self.assertIn("\nOK\n", output)

    def test_success_is_said_as_unittest_says_it(self) -> None:
        files = {"test_x.py": "import unittest\nclass X(unittest.TestCase):\n    def test_x(self): pass\n"}
        code, output = run([SCRIPT], files)
        self.assertEqual((code, output.splitlines()[-1]), (0, "OK"))
        self.assertRegex(output, r"(?m)^Ran 1 test in \d+\.\d+s$")
        self.assertEqual(run([SCRIPT, "-p", "nothing*.py"], files)[0], 5)

    def test_a_process_that_breaks_down_is_an_error_and_the_others_go_on(self) -> None:
        for jobs in (1, 4):
            with self.subTest(jobs=jobs):
                code, output = run([SCRIPT, "-j", jobs], {"test_x.py": BREAKS_DOWN})
                self.assertEqual(code, 1)
                self.assertEqual(verify.unittest_counts(output), {"ran": 4, "summary": 1, "errors": 1, "failed": 1})
                self.assertIn("test_x.Breaks.test_2 ... ERROR\nlast words\n", output)
                self.assertIn("the process ended with exit code 7", output)
                for test in ("Breaks.test_1", "Breaks.test_3", "Other.test_4"):
                    self.assertRegex(output, rf"\(test_x\.{test}\) \.\.\. ok")


class Plans(unittest.TestCase):
    def plan(self) -> parallel_unittest.Plan:
        def case(name: str, tests: int, **more: object) -> type[unittest.TestCase]:
            body = {f"test_{n}": lambda self: None for n in range(tests)}
            return type(name, (unittest.TestCase,), {**body, **more, "__module__": __name__, "__qualname__": name})

        prepares = classmethod(lambda cls: None)
        prepared = case("Prepared", 2, setUpClass=prepares)
        quick = case("Quick", 2, setUpClass=prepares, divisible=True)
        classes = (case("Small", 2), quick, prepared, case("Large", 4))
        return parallel_unittest.Plan(
            cls(f"test_{n}") for cls in classes for n in range(4) if hasattr(cls, f"test_{n}")
        )

    def test_a_process_stays_with_its_class_and_then_helps_with_the_largest(self) -> None:
        plan, seen = self.plan(), []
        groups: dict[str, list[list[str]] | None] = {"a": None, "b": None}
        for process in "abababababab":
            left = plan.next(groups[process])
            if left is not None:
                names, groups[process] = left
                seen.append((process, [name.split(".", 1)[1] for name in names]))
        self.assertEqual(
            seen,
            [
                ("a", ["Prepared.test_0", "Prepared.test_1"]),  # not divided, and first
                ("b", ["Quick.test_0"]),
                ("a", ["Large.test_0"]),
                ("b", ["Quick.test_1"]),
                ("a", ["Large.test_1"]),
                ("b", ["Small.test_0"]),
                ("a", ["Large.test_2"]),
                ("b", ["Small.test_1"]),
                ("a", ["Large.test_3"]),
            ],
        )


if __name__ == "__main__":
    unittest.main()
