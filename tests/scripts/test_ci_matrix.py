"""Self-check of the wheel matrix in .github/workflows/ci.yml: every supported OS/architecture
builds and installs all three wheel families of the release checklist (cp311-abi3,
cp314-cp314t, cp315-abi3.abi3t) under a matching interpreter, and Linux x86_64 and Windows keep
every tested CPython version. A minimal reader of the matrix keeps this test dependency-free."""

from __future__ import annotations

import re
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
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


def python_legs(workflow: str) -> list[tuple[str, str]]:
    """(runner, CPython version) of every leg of the `python` job's matrix."""
    job = re.search(r"^  python:\n(.*?)(?=^  \S|\Z)", workflow, re.MULTILINE | re.DOTALL)
    assert job, "no `python` job in ci.yml"
    matrix = re.search(r"^      matrix:\n(.*?)(?=^    \S)", job.group(1), re.MULTILINE | re.DOTALL)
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
        self.legs = python_legs((ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8"))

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


if __name__ == "__main__":
    unittest.main()
