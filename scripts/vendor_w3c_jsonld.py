#!/usr/bin/env python3
"""Refresh the W3C JSON-LD 1.1 toRdf, fromRdf and compact suites from a clean local clone.

    git -c core.autocrlf=false clone --depth 1 https://github.com/w3c/json-ld-api.git
    python scripts/vendor_w3c_jsonld.py path/to/json-ld-api

Keep the manifests, inputs, expected results and remote contexts unchanged. Record the
printed commit in tests/data/w3c-jsonld/LICENSE.md and regenerate THIRD-PARTY-NOTICES.txt.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import vendoring

DEST = Path(__file__).resolve().parents[1] / "crates" / "chronograph-core" / "tests" / "data" / "w3c-jsonld"


def inventory(root: Path) -> frozenset[Path]:
    files = {root / "LICENSE.md", root / "context.jsonld"}
    for suite in ("toRdf", "fromRdf", "compact"):
        manifest = root / f"{suite}-manifest.jsonld"
        entries = {manifest}
        if manifest.is_file():
            for case in json.loads(manifest.read_bytes())["sequence"]:
                entries.add(root / case["input"])
                if "expect" in case:
                    entries.add(root / case["expect"])
                if "context" in case:
                    entries.add(root / case["context"])
                if context := case.get("option", {}).get("expandContext"):
                    entries.add(root / context)
        files.update(vendoring.with_tests(manifest, entries))
    # Some of these refer in turn to a context relative to the remote document.
    files.update((root / "toRdf").rglob("*-context*.jsonld"))
    return frozenset(files)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("clone", type=Path, help="clone of https://github.com/w3c/json-ld-api")
    args = ap.parse_args(argv)
    clone = vendoring.Clone(args.clone, "json-ld-api")
    source = clone.root / "tests"
    vendoring.refresh(DEST, [vendoring.Suite(clone.name, clone, source, inventory(source))])
    return 0


if __name__ == "__main__":
    sys.exit(main())
