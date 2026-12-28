"""Self-check of the jobs in .github/workflows/ci.yml and macos.yml: every supported
OS/architecture builds and installs all three wheel families of the release checklist (cp311-abi3,
cp314-cp314t, cp315-abi3.abi3t) under a matching interpreter, Linux x86_64 and Windows keep every
tested CPython version, and macOS runs all its checks on a single runner. The site is built and
checked in a browser for pull requests, and deployed from `main` only. A minimal reader of the
workflows keeps this test dependency-free."""

from __future__ import annotations

import re
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import mutation_controls
import verify

ROOT = Path(__file__).resolve().parents[2]
# Runner -> the platform the documentation promises wheels for.
PLATFORMS = {
    "ubuntu-latest": "Linux x86_64",
    "windows-latest": "Windows x86_64",
    "macos-latest": "macOS arm64",
    "ubuntu-24.04-arm": "Linux aarch64",
}
FAMILIES = {"abi3", "cp314t", "abi3t"}


def flow_list(text: str) -> list[str]:
    return [item.strip().strip('"') for item in text.split(",") if item.strip()]


def jobs(workflow: str) -> dict[str, str]:
    """The text of every job of a workflow file by its ID, without comments."""
    workflow = (ROOT / ".github" / "workflows" / workflow).read_text(encoding="utf-8")
    text = re.sub(r"^\s*#.*\n|\s+# .*$", "", workflow[workflow.index("\njobs:\n") + 7 :], flags=re.MULTILINE)
    return dict(re.findall(r"^  (\w+):\n(.*?)(?=^  \S|\Z)", text, re.MULTILINE | re.DOTALL))


def commands(job: str) -> set[str]:
    """Every command line of a job's `run` steps."""
    single = re.findall(r"^        run: (?!\|)(.+)$|^      - run: (?!\|)(.+)$", job, re.MULTILINE)
    blocks = re.findall(r"^        run: \|\n((?:          .*\n)+)", job, re.MULTILINE)
    return {a or b for a, b in single} | {line.strip() for block in blocks for line in block.splitlines()}


def macos_legs(job: str) -> list[tuple[str, str]]:
    """(runner, CPython version) of everything the `macos` job's dist profile tests."""
    runner = re.search(r"^    runs-on: (\S+)$", job, re.MULTILINE)
    dist = re.search(r"verify\.py --profile dist --pythons (\S+)$", job, re.MULTILINE)
    assert runner and dist, "the `macos` job lost its runner or its dist profile"
    return [(runner.group(1), version) for version in dist.group(1).split(",")]


def python_legs(job: str) -> list[tuple[str, str]]:
    """(runner, CPython version) of every leg of the `python` job's matrix."""
    matrix = re.search(r"^      matrix:\n(.*?)(?=^    \S)", job, re.MULTILINE | re.DOTALL)
    assert matrix, "no matrix in the `python` job"
    body = matrix.group(1)
    oses = re.search(r"^        os: \[(.*)\]$", body, re.MULTILINE)
    pythons = re.search(r"^        python: \[(.*)\]$", body, re.MULTILINE)
    assert oses and pythons, "the matrix lost its `os` or `python` list"
    legs = [(o, p) for o in flow_list(oses.group(1)) for p in flow_list(pythons.group(1))]
    included = re.findall(r"^          - os: (\S+)\n            python: \"([^\"]+)\"$", body, re.MULTILINE)
    entries = len(re.findall(r"^          - ", body, re.MULTILINE))
    assert len(included) == entries, "an `include` entry is not an `os` + `python` pair"
    return legs + included


class WheelMatrix(unittest.TestCase):
    def setUp(self) -> None:
        self.ci, self.macos = jobs("ci.yml"), jobs("macos.yml")
        self.legs = python_legs(self.ci["python"]) + macos_legs(self.macos["macos"])

    def test_every_platform_tests_every_wheel_family(self) -> None:
        self.assertEqual({runner for runner, _ in self.legs}, set(PLATFORMS))
        for runner, platform in PLATFORMS.items():
            families = {verify.wheel_family(p) for r, p in self.legs if r == runner}
            self.assertEqual(families, FAMILIES, f"{platform} ({runner})")

    def test_x86_64_linux_and_windows_keep_every_tested_version(self) -> None:
        for runner in ("ubuntu-latest", "windows-latest"):
            self.assertEqual({p for r, p in self.legs if r == runner}, set(verify.PYTHONS))

    def test_legs_are_unique(self) -> None:
        self.assertEqual(len(self.legs), len(set(self.legs)))

    def test_one_job_does_everything_on_macos(self) -> None:
        # Every job on macOS waits for one of GitHub's scarce arm64 runners, and fails its run when
        # none takes it: only the `macos` job may ask for one, and it does all that `native` does.
        self.assertEqual([name for name, job in self.ci.items() if "macos" in job], [])
        self.assertEqual(list(self.macos), ["macos"])
        self.assertLessEqual(commands(self.ci["native"]), commands(self.macos["macos"]))
        self.assertGreater(len(commands(self.ci["native"])), 3)

    def test_macos_installs_the_interpreters_it_tests(self) -> None:
        listed = re.search(
            r"^          python-version: \|\n((?:            \S+\n)+)", self.macos["macos"], re.MULTILINE
        )
        assert listed, "the `macos` job lost its list of interpreters"
        self.assertLessEqual({v for _, v in macos_legs(self.macos["macos"])}, set(listed.group(1).split()))


class Controls(unittest.TestCase):
    def test_the_parts_run_every_mutation_once(self) -> None:
        ci = jobs("ci.yml")
        self.assertIn("python scripts/verify.py --profile full --no-controls", commands(ci["full"]))
        parts = re.search(r"^        part: \[(.*)\]$", ci["controls"], re.MULTILINE)
        shard = re.search(
            r"mutation_controls\.py --shard \$\{\{ matrix\.part \}\}/(\d+)$", ci["controls"], re.MULTILINE
        )
        assert parts and shard, "the `controls` job lost its parts or its command"
        chosen = [i for part in flow_list(parts[1]) for i in mutation_controls.selected(f"{part}/{shard[1]}")]
        self.assertEqual(sorted(chosen), list(range(len(mutation_controls.MUTATIONS))))


class Limits(unittest.TestCase):
    """A step that hangs ends as an error long before its job, whose other steps, summary and artifact go on."""

    def minutes(self, text: str, indent: int) -> int:
        limit = re.search(rf"^ {{{indent}}}timeout-minutes: (\d+)$", text, re.MULTILINE)
        assert limit, f"no limit in\n{text}"
        return int(limit[1])

    def test_a_job_outlives_the_steps_that_hang(self) -> None:
        found = set()
        for workflow in ("ci.yml", "macos.yml"):
            for name, job in jobs(workflow).items():
                # GitHub gives a job without a limit six hours.
                limit = 60 * self.minutes(job, 4)
                with self.subTest(job=name):
                    if "scripts/mutation_controls.py" in job:
                        found.add("controls")
                        self.assertGreaterEqual(limit, 8 * mutation_controls.LIMIT)
                        self.assertGreaterEqual(limit, 16 * mutation_controls.MUTANT_LIMIT)
                    for profile in re.findall(r"scripts/verify\.py --profile (\w+)", job):
                        found.add(profile)
                        self.assertGreaterEqual(limit, 4 * verify.STEP_LIMIT)
                        self.assertGreaterEqual(limit, 2 * verify.LONG_STEP_LIMIT)
                    # What runs outside the profiles and takes long has a limit of its own.
                    for step in re.findall(
                        r"^      - name: Release-mode test suite\n(?:        .*\n)+", job, re.MULTILINE
                    ):
                        found.add("release")
                        self.assertLessEqual(2 * 60 * self.minutes(step, 8), limit)
        self.assertEqual(found, {"controls", "quick", "full", "dist", "release"})
        self.minutes(jobs("pages.yml")["build"], 4)


class Site(unittest.TestCase):
    def test_pull_requests_check_the_site_and_do_not_deploy_it(self) -> None:
        workflow = (ROOT / ".github" / "workflows" / "pages.yml").read_text(encoding="utf-8")
        self.assertRegex(workflow, r"(?m)^  pull_request:$")
        pages = jobs("pages.yml")
        self.assertEqual(set(pages), {"build", "deploy"})
        checks = {f"node tests/site/{p.name} build/site" for p in (ROOT / "tests" / "site").glob("*_browser.mjs")}
        self.assertGreaterEqual(len(checks), 3)
        # Some take more than the site.
        run = commands(pages["build"])
        self.assertLessEqual(checks, {" ".join(c.split()[:3]) for c in run})
        # A page that fails hides none of the others, and the step fails in the end.
        self.assertEqual({c for c in run if "_browser.mjs" in c and not c.endswith(" || failed=1")}, set())
        self.assertIn("exit $failed", run)
        # Code of a pull request runs without the rights that a deployment has.
        self.assertNotRegex(pages["build"], r"permissions:|environment:|if: github.event_name == 'pull_request'")
        self.assertIn("    if: github.event_name != 'pull_request'\n", pages["deploy"])


if __name__ == "__main__":
    unittest.main()
