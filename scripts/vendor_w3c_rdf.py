#!/usr/bin/env python3
"""Copies the W3C RDF test suites that the Rust tests run into
crates/chronograph-core/tests/data/w3c, from local clones of the two W3C repositories:

    git clone --depth 1 https://github.com/w3c/rdf-tests.git
    git clone --depth 1 https://github.com/w3c/rdf-canon.git
    python scripts/vendor_w3c_rdf.py path/to/rdf-tests path/to/rdf-canon

Only the manifests and the files they reference as test actions and results are copied, unchanged
(reports, HTML pages and templates are not). The suites are distributed under both the W3C Test
Suite License and the W3C 3-clause BSD License (rdf-canon also under the W3C Software and Document
License); tests/data/w3c/LICENSE.md records the licenses and the source commits (update them with
the commits this script prints), and THIRD-PARTY-NOTICES.txt quotes it. Standard library only.
"""

from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "crates" / "chronograph-core" / "tests" / "data" / "w3c"

# (repository, directory of a top-level manifest)
SUITES = [
    ("rdf-tests", "rdf/rdf11/rdf-n-triples"),
    ("rdf-tests", "rdf/rdf11/rdf-n-quads"),
    ("rdf-tests", "rdf/rdf11/rdf-turtle"),
    ("rdf-tests", "rdf/rdf11/rdf-trig"),
    ("rdf-tests", "rdf/rdf12/rdf-n-triples"),
    ("rdf-tests", "rdf/rdf12/rdf-n-quads"),
    ("rdf-tests", "rdf/rdf12/rdf-turtle"),
    ("rdf-tests", "rdf/rdf12/rdf-trig"),
    ("rdf-canon", "tests"),
]

REFERENCE = re.compile(r"mf:(?:action|result)\s+<([^>]+)>")
INCLUDE = re.compile(r"mf:include\s*\(([^)]*)\)", re.DOTALL)


def code_lines(text: str) -> str:
    """The manifest without comment lines."""
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def files_of(manifest: Path) -> list[Path]:
    """The manifest, the manifests it includes and every file they reference."""
    text = code_lines(manifest.read_text(encoding="utf-8"))
    out = [manifest]
    for block in INCLUDE.findall(text):
        for name in re.findall(r"<([^>]+)>", block):
            out.extend(files_of(manifest.parent / name))
    for name in REFERENCE.findall(text):
        out.append(manifest.parent / name)
    return out


def commit(repo: Path) -> str:
    proc = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True, text=True, check=True)
    return proc.stdout.strip()


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("rdf_tests", type=Path, help="clone of https://github.com/w3c/rdf-tests")
    ap.add_argument("rdf_canon", type=Path, help="clone of https://github.com/w3c/rdf-canon")
    args = ap.parse_args(argv)
    repos = {"rdf-tests": args.rdf_tests.resolve(), "rdf-canon": args.rdf_canon.resolve()}
    for name, repo in repos.items():
        if not (repo / ".git").exists():
            raise SystemExit(f"{repo} is not a git clone of {name}")
    for sub in ("rdf-tests", "rdf-canon"):
        shutil.rmtree(DEST / sub, ignore_errors=True)
    copied = 0
    size = 0
    for repo_name, suite in SUITES:
        repo = repos[repo_name]
        manifest = repo / suite / "manifest.ttl"
        for f in sorted(set(files_of(manifest))):
            rel = f.relative_to(repo)
            target = DEST / repo_name / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(f, target)
            copied += 1
            size += f.stat().st_size
    print(f"copied {copied} files ({size} bytes) into {DEST.relative_to(ROOT)}")
    for name, repo in repos.items():
        print(f"{name}: {commit(repo)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
