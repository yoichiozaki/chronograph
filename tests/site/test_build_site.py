"""Tests of the site build (scripts/build_site.py). Needs the markdown package, like the build:

    python tests/site/test_build_site.py

Each test builds into a fresh directory under build/ with a stand-in engine; rustdoc is left out.
"""

from __future__ import annotations

import contextlib
import io
import re
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import build_site
import third_party_notices

ROOT = build_site.ROOT

# A WebAssembly header, then bytes no real build produces.
ENGINE = b"\0asm\x01\0\0\0 stand-in engine"


class SiteBuild(unittest.TestCase):
    def setUp(self) -> None:
        (ROOT / "build").mkdir(exist_ok=True)
        self.tmp = Path(tempfile.mkdtemp(prefix="test-site-", dir=ROOT / "build"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.out = self.tmp / "site"
        for data in ("demo/data.json", "demo/resilience/data.json"):
            (self.out / data).parent.mkdir(parents=True, exist_ok=True)
            (self.out / data).write_text("{}", encoding="utf-8")
        self.stale = self.out / "playground" / "chronograph.wasm"
        self.stale.parent.mkdir(parents=True)
        self.stale.write_bytes(b"\0asm\x01\0\0\0 engine of an earlier build")

    def build(self, engine: Path) -> tuple[int, str]:
        err = io.StringIO()
        with (
            mock.patch.object(build_site, "ENGINE", engine),
            mock.patch.object(build_site, "RUSTDOC", self.tmp / "no-rustdoc"),
            contextlib.redirect_stdout(io.StringIO()),
            contextlib.redirect_stderr(err),
        ):
            code = build_site.main(["--out", str(self.out)])
        return code, err.getvalue()

    def test_a_missing_engine_stops_the_build_before_it_writes(self) -> None:
        missing = self.tmp / "target" / "chronograph_wasm.wasm"
        code, err = self.build(missing)
        self.assertEqual(code, 1)
        self.assertIn(str(missing), err)
        self.assertEqual(self.stale.read_bytes(), b"\0asm\x01\0\0\0 engine of an earlier build")
        self.assertFalse((self.out / "index.html").exists())
        self.assertFalse((self.out / "playground" / "index.html").exists())

    def test_the_built_engine_replaces_an_earlier_one(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE)
        code, err = self.build(engine)
        self.assertEqual(code, 0, err)
        self.assertEqual(self.stale.read_bytes(), ENGINE)
        self.assertTrue((self.out / "playground" / "chronograph.js").is_file())
        self.assertTrue((self.out / "docs" / "wasm.html").is_file())

    def test_the_engine_ships_with_its_licenses_and_notices(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        # The standard library's crates, as the paths of its panic locations name them.
        engine.write_bytes(
            ENGINE
            + b"/cargo/registry/25cdd57fae9f0462/dlmalloc-0.2.14/src/dlmalloc.rs"
            + b"/rust/deps/hashbrown-0.17.1/src/raw.rs"
        )
        code, err = self.build(engine)
        self.assertEqual(code, 0, err)
        playground = self.out / "playground"
        for name in ("LICENSE-MIT", "LICENSE-APACHE"):
            self.assertEqual((playground / name).read_bytes(), (ROOT / name).read_bytes())
        text = (playground / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
        mit = third_party_notices.mit_permission()
        self.assertIn(f"Copyright (c) The Rust Project Developers\n\n{mit}", text)
        for component in (
            "compiler_builtins",
            "Jorge Aparicio",
            "Sun Microsystems",
            "Alex Crichton",
            "Amanieu",
            "Unicode Character Database",
        ):
            self.assertIn(component, text)
        self.assertNotIn("pyo3", text.lower())
        # The Playground links the three files next to it, so they resolve offline.
        page = (playground / "index.html").read_text(encoding="utf-8")
        links = set(re.findall(r'href="([^":#?]+)"', page))
        for name in ("LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES.txt"):
            self.assertIn(name, links)
            self.assertTrue((playground / name).is_file(), name)
        self.assertIn("playground/THIRD-PARTY-NOTICES.txt", (self.out / "docs" / "wasm.html").read_text("utf-8"))

    def test_an_engine_linking_an_unreviewed_crate_stops_the_build(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE + b"/cargo/registry/0123456789abcdef/left-pad-1.3.0/src/lib.rs")
        code, err = self.build(engine)
        self.assertEqual(code, 1)
        self.assertIn("left-pad 1.3.0", err)
        self.assertFalse((self.out / "playground" / "index.html").exists())


if __name__ == "__main__":
    unittest.main()
