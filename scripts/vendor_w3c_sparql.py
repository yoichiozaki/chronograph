#!/usr/bin/env python3
"""Copies the W3C SPARQL 1.1 tests that the Rust tests run into
crates/chronograph-core/tests/data/w3c-sparql, from a local clone of the W3C repository:

    git clone --depth 1 https://github.com/w3c/rdf-tests.git
    python scripts/vendor_w3c_sparql.py path/to/rdf-tests

Only the manifests of the selected suites (the query, update, syntax and result-format tests;
not entailment, federation, the protocols or service descriptions) and the files they reference
with relative IRIs are copied, unchanged. The suites are distributed under both the W3C Test
Suite License and the W3C 3-clause BSD License; tests/data/w3c-sparql/LICENSE.md records the
licenses and the source commit (update it with the commit this script prints), and
THIRD-PARTY-NOTICES.txt quotes it. Standard library only.
"""

from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "crates" / "chronograph-core" / "tests" / "data" / "w3c-sparql"

# Directories of sparql/sparql11 that the harness runs.
SUITES = [
    "aggregates",
    "bind",
    "bindings",
    "cast",
    "construct",
    "csv-tsv-res",
    "exists",
    "functions",
    "grouping",
    "json-res",
    "negation",
    "project-expression",
    "property-path",
    "subquery",
    "syntax-fed",
    "syntax-query",
    "syntax-update-1",
    "syntax-update-2",
    "add",
    "basic-update",
    "clear",
    "copy",
    "delete",
    "delete-data",
    "delete-insert",
    "delete-where",
    "drop",
    "move",
    "update-silent",
]

IRI = re.compile(r"<([^<>\"{}|^`\\\s:]+)>")


def code_lines(text: str) -> str:
    """The manifest without comment lines."""
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def files_of(manifest: Path) -> list[Path]:
    """The manifest and every existing file it references with a relative IRI."""
    out = [manifest]
    for name in IRI.findall(code_lines(manifest.read_text(encoding="utf-8"))):
        path = manifest.parent / name
        if name and path.is_file() and path != manifest:
            out.append(path)
    return out


def commit(repo: Path) -> str:
    proc = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True, text=True, check=True)
    return proc.stdout.strip()


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("rdf_tests", type=Path, help="clone of https://github.com/w3c/rdf-tests")
    args = ap.parse_args(argv)
    repo = args.rdf_tests.resolve()
    if not (repo / ".git").exists():
        raise SystemExit(f"{repo} is not a git clone of rdf-tests")
    shutil.rmtree(DEST / "sparql11", ignore_errors=True)
    copied = 0
    size = 0
    for suite in SUITES:
        manifest = repo / "sparql" / "sparql11" / suite / "manifest.ttl"
        for f in sorted(set(files_of(manifest))):
            rel = f.relative_to(repo / "sparql")
            target = DEST / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(f, target)
            copied += 1
            size += f.stat().st_size
    print(f"copied {copied} files ({size} bytes) into {DEST.relative_to(ROOT)}")
    print(f"rdf-tests: {commit(repo)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
