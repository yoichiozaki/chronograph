"""Self-check of the jobs in .github/workflows: the parts of the full and the dist profile run in jobs side by side
(ci.yml), and in one job on macOS (macos.yml). Together they run every part, none of them twice on a system. Every
supported OS/architecture builds and installs all three wheel families of the release checklist (cp311-abi3,
cp314-cp314t, cp315-abi3.abi3t) under a matching interpreter, and Linux x86_64 and Windows test every CPython version.
The site is built and checked in a browser for pull requests, and deployed from `main` only. A minimal reader of the
workflows keeps this test dependency-free."""

from __future__ import annotations

import hashlib
import json
import re
import sys
import unittest
from collections import Counter
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import mutation_controls
import release_candidate as candidate
import release_checks
import release_ready
import verify
from _helpers import temporary_directory

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
# Runner -> the platform the documentation promises wheels for.
PLATFORMS = {
    "ubuntu-latest": "Linux x86_64",
    "windows-latest": "Windows x86_64",
    "macos-latest": "macOS arm64",
    "ubuntu-24.04-arm": "Linux aarch64",
}
FAMILIES = {"abi3", "cp314t", "abi3t"}
# What has the same result on every system, so that Linux does it alone; and what no job needs to do, because the
# wheel for CPython 3.13 is tested in the same way, with more packages to compare with (`numpy` in verify.python_tests).
LINUX_ONLY = {"campaigns", "controls", "smoke", "alternatives", "coverage", "dependencies", "crate-tests"}
IN_WHEELS = {"ffi"}
# What two jobs of a system do. On Windows the four versions of this wheel would take longer than anything else.
TWICE = {("windows-latest", "build abi3")}
# How many jobs GitHub runs at a time for an account of the free plan.
AT_A_TIME = 20


def flow_list(text: str) -> list[str]:
    return [item.strip().strip('"') for item in text.strip("[]").split(",") if item.strip()]


def jobs(workflow: str) -> dict[str, str]:
    """The text of every job of a workflow file by its ID, without comments."""
    text = (WORKFLOWS / workflow).read_text(encoding="utf-8")
    text = re.sub(r"^\s*#.*\n|\s+# .*$", "", text[text.index("\njobs:\n") + 7 :], flags=re.MULTILINE)
    return dict(re.findall(r"^  (\w+):\n(.*?)(?=^  \S|\Z)", text, re.MULTILINE | re.DOTALL))


def commands(job: str) -> set[str]:
    """Every command line of a job's `run` steps."""
    single = re.findall(r"^        run: (?!\|)(.+)$|^      - run: (?!\|)(.+)$", job, re.MULTILINE)
    blocks = re.findall(r"^        run: \|\n((?:          .*\n)+)", job, re.MULTILINE)
    return {a or b for a, b in single} | {line.strip() for block in blocks for line in block.splitlines()}


class Leg:
    """What a job does on its runner: the parts of the full and of the dist profile, and the CPython versions."""

    def __init__(self, fields: dict[str, str]) -> None:
        self.fields = fields
        self.os = fields["os"]
        self.full = flow_list(fields.get("full", ""))
        self.dist = flow_list(fields.get("dist", ""))
        self.pythons = flow_list(fields.get("pythons", ""))
        self.wheels = self.pythons if "wheels" in self.dist else []


def matrix(job: str) -> list[Leg]:
    """The entries of the matrix of a job, which are all in its `include` list."""
    found = re.search(r"^      matrix:\n        include:\n(.*?)(?=^    \S)", job, re.MULTILINE | re.DOTALL)
    assert found, "the matrix is no list of its entries"
    entries = re.split(r"^          - ", found[1], flags=re.MULTILINE)[1:]
    return [Leg(dict(re.findall(r"^\s*(\w+): (.+)$", entry, re.MULTILINE))) for entry in entries]


def macos(job: str) -> Leg:
    """What the job of macos.yml does."""
    runner = re.search(r"^    runs-on: (\S+)$", job, re.MULTILINE)
    full = re.search(r"verify\.py --profile full --parts (\S+)$", job, re.MULTILINE)
    dist = re.search(r"verify\.py --profile dist --parts (\S+) --pythons (\S+)$", job, re.MULTILINE)
    assert runner and full and dist, "the `macos` job lost its runner or one of its profiles"
    return Leg({"os": runner[1], "full": full[1], "dist": dist[1], "pythons": dist[2]})


class Parts(unittest.TestCase):
    def setUp(self) -> None:
        self.ci, self.macos = jobs("ci.yml"), jobs("macos.yml")
        self.legs = [*matrix(self.ci["verify"]), macos(self.macos["macos"])]

    def on(self, runner: str) -> list[Leg]:
        return [leg for leg in self.legs if leg.os == runner]

    def test_every_part_runs_where_its_result_can_be_another_one(self) -> None:
        everything = set(verify.FULL) | set(verify.DIST)
        self.assertLessEqual(LINUX_ONLY | IN_WHEELS, everything)
        for runner in ("ubuntu-latest", "windows-latest", "macos-latest"):
            with self.subTest(runner):
                done = {part for leg in self.on(runner) for part in (*leg.full, *leg.dist)}
                self.assertEqual(done, everything - IN_WHEELS - (set() if runner == "ubuntu-latest" else LINUX_ONLY))
        self.assertIn(verify.NUMPY_PYTHON, [v for leg in self.on("ubuntu-latest") for v in leg.wheels])

    def test_nothing_is_done_twice_on_a_system(self) -> None:
        done: Counter[tuple[str, str]] = Counter()
        for leg in self.legs:
            done.update((leg.os, part) for part in (*leg.full, *leg.dist) if part != "wheels")
            done.update((leg.os, version) for version in leg.wheels)
            done.update((leg.os, f"build {family}") for family in {verify.wheel_family(v) for v in leg.wheels})
        self.assertEqual({what: times for what, times in done.items() if times > 1}, dict.fromkeys(TWICE, 2))

    def test_every_platform_tests_every_wheel_family(self) -> None:
        self.assertEqual({leg.os for leg in self.legs}, set(PLATFORMS))
        for runner, platform in PLATFORMS.items():
            families = {verify.wheel_family(v) for leg in self.on(runner) for v in leg.wheels}
            self.assertEqual(families, FAMILIES, f"{platform} ({runner})")

    def test_x86_64_linux_and_windows_keep_every_tested_version(self) -> None:
        for runner in ("ubuntu-latest", "windows-latest"):
            self.assertEqual({v for leg in self.on(runner) for v in leg.wheels}, set(verify.PYTHONS))

    def test_the_jobs_run_what_the_matrix_says(self) -> None:
        self.assertLessEqual(
            {
                "python scripts/verify.py --profile full --parts ${{ matrix.full }}",
                "python scripts/verify.py --profile dist --parts ${{ matrix.dist }}"
                " --pythons ${{ join(matrix.pythons) || '3.13' }}",
            },
            commands(self.ci["verify"]),
        )
        # Two jobs with one name would overwrite each other's evidence.
        names = Counter((leg.fields["id"], leg.os) for leg in matrix(self.ci["verify"]))
        self.assertEqual(max(names.values()), 1, names)
        self.assertIn("name: evidence-${{ matrix.id }}-${{ matrix.os }}", self.ci["verify"])

    def test_no_job_of_a_push_waits_for_another_one(self) -> None:
        legs = matrix(self.ci["verify"])
        others = [name for name in self.ci if name != "verify"]
        # The site is deployed after its build.
        together = len(legs) + len(others) + len(self.macos) + len(set(jobs("pages.yml")) - {"deploy"})
        self.assertLessEqual(together, AT_A_TIME)

    def test_one_job_does_everything_on_macos(self) -> None:
        # Every job on macOS waits for one of GitHub's scarce arm64 runners, and fails its run when
        # none takes it: only the `macos` job may ask for one.
        self.assertEqual([name for name, job in self.ci.items() if "macos" in job], [])
        self.assertEqual(list(self.macos), ["macos"])

    def test_macos_installs_the_interpreters_it_tests(self) -> None:
        listed = re.search(
            r"^          python-version: \|\n((?:            \S+\n)+)", self.macos["macos"], re.MULTILINE
        )
        assert listed, "the `macos` job lost its list of interpreters"
        self.assertLessEqual(set(macos(self.macos["macos"]).pythons), set(listed.group(1).split()))


class ReleaseCandidate(unittest.TestCase):
    def test_manual_read_only_build_and_install_on_every_release_platform(self) -> None:
        workflow = "release-candidate.yml"
        text = (WORKFLOWS / workflow).read_text(encoding="utf-8")
        self.assertIn("\non:\n  workflow_dispatch:\n\npermissions:\n  contents: read\n\n", text)
        self.assertNotRegex(text, r"secrets|: write|publish|twine upload|gh release")
        for action in re.findall(r"uses: (\S+)", text):
            self.assertRegex(action, r"@[a-f0-9]{40}$")
        stages = jobs(workflow)
        self.assertEqual(set(stages), {"source", "wheels", "install", "collect"})
        expected = {
            "manylinux_2_28_x86_64": ("ubuntu-24.04", "ubuntu-24.04"),
            "manylinux_2_28_aarch64": ("ubuntu-24.04-arm", "ubuntu-24.04-arm"),
            "musllinux_1_2_x86_64": ("ubuntu-24.04", "ubuntu-24.04"),
            "musllinux_1_2_aarch64": ("ubuntu-24.04-arm", "ubuntu-24.04-arm"),
            "macosx_11_0_arm64": ("macos-26", "macos-15"),
            "macosx_11_0_x86_64": ("macos-26-intel", "macos-15-intel"),
            "win_amd64": ("windows-2025", "windows-2022"),
            "win_arm64": ("windows-11-arm", "windows-11-arm"),
        }
        legs = matrix(stages["wheels"])
        self.assertCountEqual((leg.fields["platform"] for leg in legs), candidate.PLATFORMS)
        self.assertEqual({leg.fields["platform"]: (leg.os, leg.fields["test"]) for leg in legs}, expected)
        self.assertEqual(set(candidate.PYTHONS), FAMILIES)
        for family, version in candidate.PYTHONS.items():
            self.assertEqual(verify.wheel_family(version), family)
        self.assertIn("strategy: &platforms", stages["wheels"])
        self.assertIn("strategy: *platforms", stages["install"])
        for stage, runner, command in (("wheels", "os", "build"), ("install", "test", "check")):
            self.assertIn("runs-on: ${{ matrix." + runner + " }}", stages[stage])
            self.assertTrue(
                any(
                    c.endswith(f"release_candidate.py {command} " + "${{ matrix.platform }}")
                    for c in commands(stages[stage])
                )
            )
        self.assertIn("needs: install", stages["collect"])
        self.assertIn("name: release-candidate", stages["collect"])

    def test_every_container_is_pinned(self) -> None:
        images = [candidate.builder(name) for name in candidate.IMAGES]
        for image in (*images, candidate.UV, candidate.SLIM, candidate.ALMA, candidate.DEBIAN, candidate.ALPINE):
            self.assertRegex(image, r"@sha256:[a-f0-9]{64}$")

    def test_a_clean_runner_downloads_regular_315_before_selecting_it_alongside_315t(self) -> None:
        with (
            mock.patch.object(candidate, "run") as run,
            mock.patch.object(verify, "check_interpreter", return_value=(True, "")),
        ):
            candidate.smoke("win_amd64")
        commands = [call.args for call in run.call_args_list]
        self.assertEqual(commands[0], ("uv", "python", "install", candidate.GIL_315))
        requests = [cmd[4] for cmd in commands if cmd[:2] == ("uv", "venv")]
        self.assertCountEqual(requests, [*candidate.PYTHONS.values(), candidate.GIL_315 + "+gil"])

    def test_bundle_checks_the_build_hashes_and_lists_only_the_distributions_and_provenance(self) -> None:
        root = temporary_directory(self)
        parts = root / "build" / "candidate"
        source = parts / "source"
        self.enterContext(mock.patch.multiple(candidate, ROOT=root, PARTS=parts, SOURCE=source))
        self.enterContext(mock.patch.object(candidate, "output", return_value="commit"))
        self.enterContext(mock.patch.object(release_checks, "check_wheel"))
        run = self.enterContext(mock.patch.object(candidate, "run"))
        release = verify.release_name()
        names = [f"{release}.tar.gz", f"chronograph-core-{verify.project_version()}.crate"]
        for target in ("source", *candidate.PLATFORMS):
            directory = parts / target
            directory.mkdir(parents=True)
            files = (
                names
                if target == "source"
                else [f"{release}-{tags}-{target}.whl" for tags in ("cp311-abi3", "cp314-cp314t", "cp315-abi3.abi3t")]
            )
            for name in files:
                (directory / name).write_bytes(name.encode())
            record = {
                "commit": "commit",
                "sdist": hashlib.sha256(names[0].encode()).hexdigest(),
                "files": {name: hashlib.sha256(name.encode()).hexdigest() for name in files},
            }
            (directory / "build.json").write_text(json.dumps(record), encoding="utf-8")
            if target != "source":
                names.extend(files)
        wheel = parts / candidate.PLATFORMS[-1] / names[-1]
        wheel.write_bytes(b"another build")
        with self.assertRaisesRegex(ValueError, "files differ"):
            candidate.collect()
        run.assert_not_called()
        wheel.write_bytes(wheel.name.encode())
        candidate.collect()
        audit, twine = run.call_args_list
        self.assertCountEqual([p.name for p in audit.args if isinstance(p, Path)], [n for n in names if "abi3" in n])
        self.assertCountEqual(
            [p.name for p in twine.args if isinstance(p, Path)], [n for n in names if not n.endswith(".crate")]
        )
        bundle = root / "build" / "release-candidate"
        names.append("provenance.json")
        sums = (bundle / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
        self.assertCountEqual(sums, [f"{hashlib.sha256((bundle / n).read_bytes()).hexdigest()}  {n}" for n in names])
        self.assertCountEqual([p.name for p in bundle.iterdir()], [*names, "SHA256SUMS"])


class Publish(unittest.TestCase):
    def test_nothing_is_uploaded_without_a_checked_candidate_and_an_approval(self) -> None:
        text = (WORKFLOWS / "publish.yml").read_text(encoding="utf-8")
        self.assertRegex(text, r"\non:\n  workflow_dispatch:\n    inputs:\n(    .*\n)+\npermissions: \{\}\n")
        for action in re.findall(r"uses: (\S+)", text):
            self.assertRegex(action, r"@[a-f0-9]{40}$")
        stages = jobs("publish.yml")
        self.assertEqual(set(stages), {"check", "pypi", "crates", "release"})
        self.assertIn("    if: github.ref == 'refs/heads/main'\n", stages["check"])
        self.assertNotRegex(stages["check"], r": write|secrets")
        for name, environment in (("pypi", "pypi"), ("crates", "crates-io")):
            self.assertIn("    needs: check\n", stages[name])
            self.assertIn(f"    environment:\n      name: {environment}\n", stages[name])
        self.assertIn("for name in pypi crates-io; do", commands(stages["check"]))
        self.assertIn("          skip-existing: true\n", stages["pypi"])
        self.assertIn("needs.pypi.result == 'success' || needs.crates.result == 'success'", stages["release"])
        for workflow in set(WORKFLOWS.glob("*.yml")) - {WORKFLOWS / "publish.yml"}:
            uploads = r"secrets\.|contents: write|pypi-publish|(cargo|uv) publish|twine upload|gh release create"
            self.assertNotRegex(workflow.read_text(encoding="utf-8"), uploads, workflow.name)

    def test_only_the_files_that_were_checked_can_be_published(self) -> None:
        bundle = temporary_directory(self)
        names = [*release_ready.python_files(), release_ready.crate_file()]
        self.assertEqual(len(set(names)), 2 + 3 * len(candidate.PLATFORMS))
        for name in names:
            (bundle / name).write_bytes(name.encode())
        (bundle / "provenance.json").write_text('{"commit": "this"}', encoding="utf-8")
        sums = "".join(f"{candidate.digest(p)}  {p.name}\n" for p in bundle.iterdir())
        (bundle / "SHA256SUMS").write_text(sums, encoding="utf-8")
        self.assertEqual(release_ready.wrong_files(bundle, "this"), [])
        self.assertEqual(release_ready.wrong_files(bundle, "that"), ["built from this, but this is that"])
        changed, gone = names[3], names[5]
        (bundle / changed).write_bytes(b"another build")
        (bundle / gone).unlink()
        (bundle / "other.whl").write_bytes(b"")
        self.assertCountEqual(
            release_ready.wrong_files(bundle, "this"),
            [
                f"{gone}: missing",
                f"{changed}: not the file that was checked",
                "other.whl: does not belong to this version",
                "other.whl: not the file that was checked",
            ],
        )

    def test_an_interrupted_upload_goes_on(self) -> None:
        files = {"a.whl": "1", "b.whl": "2"}
        for there, expected in (
            ({}, "open"),
            ({"a.whl": "1"}, "open"),
            (files, "done"),
            ({**files, "c.whl": "3"}, "done"),
        ):
            self.assertEqual(release_ready.state(files, there), expected)
        with self.assertRaisesRegex(SystemExit, r"\Ab\.whl: the registry has another file"):
            release_ready.state(files, {"a.whl": "1", "b.whl": "3"})

    def test_a_release_calls_itself_one(self) -> None:
        root, version = temporary_directory(self), verify.project_version()

        def write(name: str, text: str) -> None:
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(text, encoding="utf-8")

        def changelog(state: str) -> str:
            introduction = "New:\n[a](docs/a.md#b), [c](https://c.example/).\n\n- One\n  item.\n- Another."
            return f"# Changelog\n\n## {version} — {state}\n\n{introduction}\n\n### Added\n\n## 0.1.0 — unreleased\n"

        for page in release_ready.PAGES:
            write(page, "`pip install` it.\n")
        manifest = "crates/chronograph-core/Cargo.toml"
        write(manifest, '[package]\npublish = ["crates-io"]\n')
        write("CHANGELOG.md", changelog("2027-01-02"))
        self.assertEqual(release_ready.wrong_texts(root), [])
        files = f"https://github.com/yoichiozaki/chronograph/blob/v{version}/"
        self.assertEqual(
            release_ready.notes(root),
            f"New: [a]({files}docs/a.md#b), [c](https://c.example/).\n\n- One\n  item.\n- Another.\n\n"
            f"[All changes]({files}CHANGELOG.md)\n",
        )
        write("CHANGELOG.md", changelog("unreleased"))
        write("SECURITY.md", "\nNothing is published yet.\n")
        write(manifest, "[package]\npublish.workspace = true\n")
        wrong = [line.split(": ")[0] for line in release_ready.wrong_texts(root)]
        self.assertEqual(wrong, ["CHANGELOG.md", "SECURITY.md:2", manifest])


class Limits(unittest.TestCase):
    """A step that hangs ends as an error long before its job, whose other steps, summary and artifact go on."""

    def minutes(self, text: str) -> int:
        limit = re.search(r"^    timeout-minutes: (\d+)$", text, re.MULTILINE)
        assert limit, f"no limit in\n{text}"
        return int(limit[1])

    def test_a_job_outlives_the_steps_that_hang(self) -> None:
        for workflow, name in (("ci.yml", "verify"), ("macos.yml", "macos")):
            with self.subTest(workflow):
                # GitHub gives a job without a limit six hours.
                limit = 60 * self.minutes(jobs(workflow)[name])
                self.assertGreaterEqual(limit, 3 * verify.STEP_LIMIT)
                self.assertGreaterEqual(limit, verify.LONG_STEP_LIMIT + verify.STEP_LIMIT)
        # The controls are one step of their job, and have steps of their own.
        self.assertGreaterEqual(
            verify.LONG_STEP_LIMIT, 3 * mutation_controls.LIMIT + 10 * mutation_controls.MUTANT_LIMIT
        )
        for workflow in WORKFLOWS.glob("*.yml"):
            for name, job in jobs(workflow.name).items():
                if name not in ("deploy", "retry"):
                    self.minutes(job)


class Site(unittest.TestCase):
    def test_pull_requests_check_the_site_and_do_not_deploy_it(self) -> None:
        workflow = (WORKFLOWS / "pages.yml").read_text(encoding="utf-8")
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
        self.assertIn(
            "    if: github.event_name != 'pull_request' && github.ref == 'refs/heads/main'\n", pages["deploy"]
        )

    def test_manual_runs_off_main_upload_only_a_preview(self) -> None:
        pages = jobs("pages.yml")
        publish = "github.event_name != 'pull_request' && github.ref == 'refs/heads/main'"
        preview = "always() && (github.event_name == 'pull_request' || github.ref != 'refs/heads/main')"
        self.assertIn(f"- if: {preview}\n        uses: actions/upload-artifact@", pages["build"])
        self.assertIn(f"- if: {publish}\n        uses: actions/upload-pages-artifact@", pages["build"])

    def test_it_runs_every_test_of_the_module_without_a_browser(self) -> None:
        run = {" ".join(c.split()[:2]) for c in commands(jobs("pages.yml")["build"])}
        for name in ("tests/wasm/smoke.mjs", "tests/site/constellation.mjs", "tests/site/demo_benchmarks.mjs"):
            self.assertIn(f"node {name}", run)


if __name__ == "__main__":
    unittest.main()
