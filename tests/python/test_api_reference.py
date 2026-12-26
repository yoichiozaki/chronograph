"""The API reference of the documentation site (scripts/api_reference.py) against the installed package."""

from __future__ import annotations

import importlib
import inspect
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import api_reference  # noqa: E402


def words(text: str | None) -> list[str]:
    return inspect.cleandoc(text or "").split()


class ApiReference(unittest.TestCase):
    def test_every_public_name_has_its_signature_and_description(self) -> None:
        for page in api_reference.collect():
            module = importlib.import_module(
                "chronograph" if page.name == "chronograph" else f"chronograph.{page.name}"
            )
            entries = {e.name: e for e in page.entries}
            left_out = {"__version__", *api_reference.MODULES}
            self.assertEqual(set(module.__all__) - left_out, set(entries), page.name)
            self.assertEqual(words(module.__doc__), page.doc.split())
            for name, entry in entries.items():
                shown = getattr(module, name)
                with self.subTest(f"{page.name}.{name}"):
                    self.assertTrue(entry.signatures[0].startswith(name))
                    if entry.kind == "function" or (entry.kind == "class" and type(shown).__doc__ != shown.__doc__):
                        self.assertEqual(words(shown.__doc__), entry.doc.split())
                        self.assertTrue(entry.doc)
                    if entry.kind == "function":
                        for parameter in inspect.signature(shown).parameters:
                            self.assertRegex(entry.signatures[0], rf"[(*\s]{parameter}\b")
                    for member in entry.members:
                        if member.kind == "method" and not member.name.startswith("__"):
                            described = getattr(shown, member.name).__doc__
                            self.assertEqual(words(described), member.doc.split(), member.name)
                            self.assertTrue(member.doc, member.name)


if __name__ == "__main__":
    unittest.main()
