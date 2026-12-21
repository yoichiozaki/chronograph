"""Tests of the evidence fingerprint of the verification driver (``scripts/verify.py``): it must
change with every input of the packages and of the installed-wheel tests, and only with those."""

from __future__ import annotations

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]


def load_verify() -> Any:
    name = "chronograph_verify"
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / "verify.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module  # dataclasses look their module up while the file runs
    spec.loader.exec_module(module)
    return module


PYPROJECT = '[project]\nname = "x"\nreadme = "README.md"\nlicense-files = ["LICENSE-*", "NOTICE.txt"]\n'


class Fingerprint(unittest.TestCase):
    def test_every_input_and_only_inputs_change_the_fingerprint(self) -> None:
        verify = load_verify()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = {
                "pyproject.toml": PYPROJECT,
                "README.md": "readme\n",
                "LICENSE-MIT": "mit\n",
                "LICENSE-APACHE": "apache\n",
                "NOTICE.txt": "notices\n",
                "requirements-test.txt": "networkx==3.7\n",
                "docs/page.md": "page\n",
                "python/x.py": "x = 1\n",
                "crates/a/src/lib.rs": "fn a() {}\n",
            }
            generated = ["target/release/out", "python/__pycache__/x.pyc", "build/evidence/log", "dist/x.whl"]
            for name, text in {**files, **dict.fromkeys(generated, "generated\n")}.items():
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(text, encoding="utf-8")
            listed = verify.fingerprint_inputs(root)
            self.assertTrue({"README.md", "LICENSE-MIT", "LICENSE-APACHE", "NOTICE.txt"} <= set(listed), listed)
            first = verify.source_fingerprint(root)
            self.assertNotIn("git_head", first)
            seen = {first["sha256"]}
            for name, text in files.items():
                with self.subTest(changed=name):
                    (root / name).write_text(text + "# changed\n", encoding="utf-8")
                    try:
                        changed = verify.source_fingerprint(root)["sha256"]
                    finally:
                        (root / name).write_text(text, encoding="utf-8")
                    self.assertNotIn(changed, seen)
                    seen.add(changed)
            self.assertEqual(verify.source_fingerprint(root), first)
            for name in generated:
                with self.subTest(changed=name):
                    (root / name).write_text("other output\n", encoding="utf-8")
                    self.assertEqual(verify.source_fingerprint(root), first)

    def test_the_repository_inputs_include_the_package_metadata_and_test_pages(self) -> None:
        listed = load_verify().fingerprint_inputs(ROOT)
        for name in ("README.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES.txt"):
            self.assertIn(name, listed)
        for name in ("requirements-test.txt", "docs", "tests", "pyproject.toml"):
            self.assertIn(name, listed)


if __name__ == "__main__":
    unittest.main()
