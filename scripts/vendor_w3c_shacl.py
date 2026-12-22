#!/usr/bin/env python3
"""Copies the SHACL Core tests of the W3C SHACL test suite into
crates/chronograph-core/tests/data/shacl, from a local clone of the W3C data-shapes repository:

    git clone --depth 1 https://github.com/w3c/data-shapes.git
    python scripts/vendor_w3c_shacl.py path/to/data-shapes

The directory data-shapes-test-suite/tests/core (its manifests and test files) is copied byte for
byte; the SHACL-SPARQL tests, reports and HTML pages are not. The repository is licensed under the
W3C Software and Document License; tests/data/shacl/LICENSE.md records it and the source commit
(update it with the commit this script prints), and THIRD-PARTY-NOTICES.txt quotes it. Standard
library only.
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "crates" / "chronograph-core" / "tests" / "data" / "shacl"
SUITE = Path("data-shapes-test-suite") / "tests" / "core"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("repo", type=Path, help="clone of https://github.com/w3c/data-shapes")
    args = ap.parse_args(argv)
    repo = args.repo.resolve()
    if not (repo / ".git").exists():
        raise SystemExit(f"{repo} is not a git clone of data-shapes")
    source = repo / SUITE
    target = DEST / "core"
    shutil.rmtree(target, ignore_errors=True)
    copied = 0
    size = 0
    for f in sorted(source.rglob("*")):
        if f.is_file():
            out = target / f.relative_to(source)
            out.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(f, out)
            copied += 1
            size += f.stat().st_size
    commit = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True, text=True, check=True)
    print(f"copied {copied} files ({size} bytes) into {target.relative_to(ROOT)}")
    print(f"data-shapes: {commit.stdout.strip()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
