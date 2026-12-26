#!/usr/bin/env python3
"""Copies the W3C SPARQL 1.1 and SPARQL 1.2 tests that the Rust tests run into
crates/chronograph-core/tests/data/w3c-sparql, from a local clone of the W3C repository:

    git clone --depth 1 https://github.com/w3c/rdf-tests.git
    python scripts/vendor_w3c_sparql.py path/to/rdf-tests

Only the manifests of the selected suites (the query, update, syntax and result-format tests of
SPARQL 1.1; not entailment, federation, the protocols or service descriptions; everything that the
manifest of SPARQL 1.2 includes) and the files they reference with relative IRIs are copied, unchanged.
If one of them is missing or differs from the commit, or if copying fails, the vendored tests stay as
they are (scripts/vendoring.py). The suites are distributed
under both the W3C Test Suite License and the W3C 3-clause BSD License; tests/data/w3c-sparql/LICENSE.md
records the licenses and the source commit (update it with the commit this script prints), and
THIRD-PARTY-NOTICES.txt quotes it. Standard library and git only.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import vendoring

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

# Directories of sparql/sparql12: all that its manifest includes.
SUITES_12 = [
    "codepoint-escapes",
    "eval-triple-terms",
    "expression",
    "grouping",
    "lang-basedir",
    "rdf11",
    "syntax",
    "syntax-triple-terms-negative",
    "syntax-triple-terms-positive",
    "version",
]

IRI = re.compile(r"<([^<>\"{}|^`\\\s:]+)>")


def files_of(manifest: Path) -> set[Path]:
    """The manifest and every file it references with a relative IRI (`<#test>` names no file)."""
    iris = IRI.findall(vendoring.code(manifest)) if manifest.is_file() else []
    return {manifest, *(manifest.parent / iri.partition("#")[0] for iri in iris if not iri.startswith("#"))}


def inventory(source: Path, suites: list[str] = SUITES) -> frozenset[Path]:
    """The files of the selected suites, which are directories of ``source``."""
    manifests = [source / suite / "manifest.ttl" for suite in suites]
    return frozenset().union(*(vendoring.with_tests(m, files_of(m)) for m in manifests))


def inventory_12(source: Path) -> frozenset[Path]:
    """The files of the SPARQL 1.2 tests. The manifest that includes the others has their license, and
    it must include the suites that the harness runs, no more and no less."""
    manifest = source / "manifest.ttl"
    files = vendoring.with_tests(manifest, files_of(manifest))
    included = {file.parent.name for file in files - {manifest}}
    if manifest.is_file() and included != set(SUITES_12):
        raise SystemExit(f"{manifest} includes {sorted(included)}, not SUITES_12. Nothing was changed.")
    return files | inventory(source, SUITES_12)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("rdf_tests", type=Path, help="clone of https://github.com/w3c/rdf-tests")
    args = ap.parse_args(argv)
    clone = vendoring.Clone(args.rdf_tests, "rdf-tests")
    source = clone.root / "sparql"
    vendoring.refresh(
        DEST,
        [
            vendoring.Suite("sparql11", clone, source / "sparql11", inventory(source / "sparql11")),
            vendoring.Suite("sparql12", clone, source / "sparql12", inventory_12(source / "sparql12")),
        ],
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
