#!/usr/bin/env python3
"""Copies the W3C RDF test suites that the Rust tests run into
crates/chronograph-core/tests/data/w3c, from local clones of the two W3C repositories:

    git clone --depth 1 https://github.com/w3c/rdf-tests.git
    git clone --depth 1 https://github.com/w3c/rdf-canon.git
    python scripts/vendor_w3c_rdf.py path/to/rdf-tests path/to/rdf-canon

Only the manifests and the files they reference as test actions and results are copied, unchanged
(reports, HTML pages and templates are not). If one of them is missing or differs from the commit, or
if copying fails, the vendored suites stay as they are (scripts/vendoring.py). The suites are
distributed under both the W3C Test Suite License and the W3C 3-clause BSD License (rdf-canon also
under the W3C Software and Document License); tests/data/w3c/LICENSE.md records the licenses and the
source commits (update them with the commits this script prints), and THIRD-PARTY-NOTICES.txt quotes
it. Standard library and git only.
"""

from __future__ import annotations

import argparse
import re
import sys
from collections.abc import Mapping
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import vendoring

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "crates" / "chronograph-core" / "tests" / "data" / "w3c"

# (repository, directory of a top-level manifest)
SUITES = [
    ("rdf-tests", "rdf/rdf11/rdf-n-triples"),
    ("rdf-tests", "rdf/rdf11/rdf-n-quads"),
    ("rdf-tests", "rdf/rdf11/rdf-turtle"),
    ("rdf-tests", "rdf/rdf11/rdf-trig"),
    ("rdf-tests", "rdf/rdf11/rdf-xml"),
    ("rdf-tests", "rdf/rdf12/rdf-n-triples"),
    ("rdf-tests", "rdf/rdf12/rdf-n-quads"),
    ("rdf-tests", "rdf/rdf12/rdf-turtle"),
    ("rdf-tests", "rdf/rdf12/rdf-trig"),
    ("rdf-tests", "rdf/rdf12/rdf-xml"),
    ("rdf-canon", "tests"),
]

REFERENCE = re.compile(r"mf:(?:action|result)\s+<([^>]+)>")
INCLUDE = re.compile(r"mf:include\s*\(([^)]*)\)", re.DOTALL)


def files_of(manifest: Path) -> set[Path]:
    """The manifest, the manifests it includes and every file they reference."""
    out = {manifest}
    if manifest.is_file():
        text = vendoring.code(manifest)
        for block in INCLUDE.findall(text):
            for name in re.findall(r"<([^>]+)>", block):
                out |= files_of(manifest.parent / name)
        out |= {manifest.parent / name for name in REFERENCE.findall(text)}
    return out


def inventory(repos: Mapping[str, Path]) -> dict[str, frozenset[Path]]:
    """The files of the suites in each repository."""
    out: dict[str, set[Path]] = {name: set() for name in repos}
    for name, suite in SUITES:
        manifest = repos[name] / suite / "manifest.ttl"
        out[name] |= vendoring.with_tests(manifest, files_of(manifest))
    return {name: frozenset(files) for name, files in out.items()}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("rdf_tests", type=Path, help="clone of https://github.com/w3c/rdf-tests")
    ap.add_argument("rdf_canon", type=Path, help="clone of https://github.com/w3c/rdf-canon")
    args = ap.parse_args(argv)
    clones = [vendoring.Clone(args.rdf_tests, "rdf-tests"), vendoring.Clone(args.rdf_canon, "rdf-canon")]
    files = inventory({clone.name: clone.root for clone in clones})
    vendoring.refresh(DEST, [vendoring.Suite(c.name, c, c.root, files[c.name]) for c in clones])
    return 0


if __name__ == "__main__":
    sys.exit(main())
