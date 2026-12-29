#!/usr/bin/env python3
"""Copies the SHACL Core and SHACL-SPARQL tests of the W3C SHACL test suite into
crates/chronograph-core/tests/data/shacl, from a local clone of the W3C data-shapes repository:

    git clone --depth 1 https://github.com/w3c/data-shapes.git
    python scripts/vendor_w3c_shacl.py path/to/data-shapes

The directories core and sparql of data-shapes-test-suite/tests (their manifests and test files) are
copied byte for byte; reports and HTML pages are not. If a file that a manifest or a test names is
missing, if one differs from the commit, or if copying fails, the vendored tests stay as they are
(scripts/vendoring.py). The repository is licensed under the W3C Software and Document License;
tests/data/shacl/LICENSE.md records it and the source commit (update it with the commit this script
prints), and THIRD-PARTY-NOTICES.txt quotes it. Standard library and git only.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import vendoring

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "crates" / "chronograph-core" / "tests" / "data" / "shacl"
SUITE = Path("data-shapes-test-suite") / "tests"
PARTS = ("core", "sparql")
# test_vendoring.py checks that this proposed test is the only file no manifest names.
UNLISTED = Path("sparql") / "component" / "nodeValidator-001.ttl"

# A manifest includes others and the tests, and a test names its graphs (`<>`: the file itself).
REFERENCE = re.compile(r"(?:mf:include|sht:dataGraph|sht:shapesGraph)\s+<([^>]+)>")


def files_of(manifest: Path) -> set[Path]:
    """The manifest and every file that it, or a file it includes, names."""
    found, pending = {manifest}, [manifest]
    while pending:
        file = pending.pop()
        named = {file.parent / name for name in REFERENCE.findall(vendoring.code(file))} if file.is_file() else set()
        pending += named - found
        found |= named
    return found


def inventory(part: Path) -> frozenset[Path]:
    """Every file of a part of the suite, and those that its manifests and tests name."""
    manifest = part / "manifest.ttl"
    return frozenset(vendoring.with_tests(manifest, files_of(manifest)) | {f for f in part.rglob("*") if f.is_file()})


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("repo", type=Path, help="clone of https://github.com/w3c/data-shapes")
    args = ap.parse_args(argv)
    clone = vendoring.Clone(args.repo, "data-shapes")
    sources = {part: clone.root / SUITE / part for part in PARTS}
    vendoring.refresh(DEST, [vendoring.Suite(part, clone, s, inventory(s)) for part, s in sources.items()])
    return 0


if __name__ == "__main__":
    sys.exit(main())
