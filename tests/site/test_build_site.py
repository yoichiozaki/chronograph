"""Tests of the site build (scripts/build_site.py). Needs the markdown package, like the build:

    python tests/site/test_build_site.py

Each test builds into a fresh directory under build/ with a stand-in engine; rustdoc is left out.
"""

from __future__ import annotations

import contextlib
import io
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import build_site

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


if __name__ == "__main__":
    unittest.main()
