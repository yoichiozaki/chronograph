"""The API reference of the documentation site (scripts/api_reference.py) against the installed package."""

from __future__ import annotations

import ast
import builtins
import dataclasses
import importlib
import importlib.util
import inspect
import re
import sys
import unittest
from pathlib import Path
from typing import Any

import chronograph as cg

ROOT = Path(__file__).resolve().parents[2]


def generator() -> Any:
    """The module, loaded from the checkout's scripts directory."""
    name = "chronograph_api_reference"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / "api_reference.py")
        assert spec is not None and spec.loader is not None
        sys.modules[name] = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(sys.modules[name])
    return sys.modules[name]


def words(text: str | None) -> list[str]:
    return inspect.cleandoc(text or "").split()


def public(page: Any) -> Any:
    """The module of the installed package that a page describes."""
    return importlib.import_module("chronograph" if page.name == "chronograph" else f"chronograph.{page.name}")


def parameters(signature: str) -> list[tuple[str, Any, object]]:
    """The name, kind and default of each parameter that a signature of the reference shows."""
    function = ast.parse(f"def {signature}: ...").body[0]
    assert isinstance(function, ast.FunctionDef)
    code = compile(ast.Module([strip(function)], []), "<reference>", "exec")
    scope: dict[str, Any] = {}
    exec(code, scope)
    return accepted(scope[function.name])


def strip(function: ast.FunctionDef) -> ast.FunctionDef:
    """The function without its annotations, whose names are those of other modules."""
    function.returns = None
    for node in ast.walk(function):
        if isinstance(node, ast.arg):
            node.annotation = None
    return function


def accepted(function: Any) -> list[tuple[str, Any, object]]:
    """The same of the parameters that a function or a class takes."""
    return [(p.name, p.kind, p.default) for p in inspect.signature(function).parameters.values()]


class ApiReference(unittest.TestCase):
    def test_constructors_take_the_calls_that_are_shown(self) -> None:
        pages = {page.name: page for page in generator().collect()}
        shown = {}
        for page in pages.values():
            for entry in page.entries:
                made = getattr(public(page), entry.name)
                name = f"{page.name}.{entry.name}"
                if entry.kind != "class":
                    continue
                with self.subTest(name):
                    self.assertFalse(issubclass(made, BaseException))
                    [signature] = entry.signatures
                    if signature != entry.name:
                        shown[name] = signature
                        self.assertEqual(parameters(signature), accepted(made))
                    else:
                        # Nobody constructs these: the package returns them.
                        self.assertFalse(dataclasses.is_dataclass(made) or hasattr(made, "_fields"))
                        self.assertRaises(TypeError, made)
        for name, expected in {
            "chronograph.UpdateCounters": "UpdateCounters(\n    nodes_created: int = 0,\n    nodes_deleted: int = 0,\n",
            "chronograph.ExecuteResult": "    columns: tuple[str, ...],\n    rows: tuple[tuple[AttrValue | None,",
            "rdf.Term": "    value: str,\n    datatype: str | None = None,\n    language: str | None = None,\n",
            "ontology.Correspondence": "    target: str,\n    relation: Literal['=', '<', '>'] = '=',\n",
        }.items():
            self.assertIn(expected, shown[name])
        self.assertGreater(len(shown), 25)

    def test_exceptions_show_what_catches_them(self) -> None:
        entries = {e.name: e for page in generator().collect() for e in page.entries if e.kind == "exception"}
        self.assertGreater(len(entries), 30)

        def details(name: str) -> set[str]:
            """The attributes of an exception, those that are described at its bases included."""
            entry = entries.get(name)
            if entry is None:
                self.assertTrue(issubclass(getattr(builtins, name), BaseException), name)
                return set()
            own, _, bases = entry.signatures[0].removesuffix(")").partition("(")
            self.assertEqual(own, name)
            for base in bases.split(", "):
                self.assertTrue(issubclass(getattr(cg, name), getattr(cg, base, None) or getattr(builtins, base)))
            return {m.name for m in entry.members}.union(*map(details, bases.split(", ")))

        for name, entry in entries.items():
            with self.subTest(name):
                self.assertLessEqual(set(re.findall(r":attr:`(\w+)`", entry.doc)), details(name))

    def test_types_lead_to_their_own_description(self) -> None:
        reference = generator()
        pages = reference.collect()
        qualified = 0
        for page in pages:
            body, _ = reference.render(page, pages, {}, {})
            # A link holds the whole name, with the module in front if the signature has one.
            self.assertEqual(re.findall(r"\w+\.<a [^>]*>\w+</a>", body), [], page.name)
            for target, name in re.findall(r'<a href="([^"]*)">((?:\w+\.)+\w+)</a>', body):
                self.assertEqual(target, f"{name.split('.')[0]}.html#{name}")
                qualified += 1
        self.assertGreater(qualified, 2)
        main, rdf = (reference.render(page, pages, {}, {})[0] for page in pages if page.name in ("chronograph", "rdf"))
        for body, outside, own in (
            (main, "nx.Graph", '<a href="#Graph">Graph</a>'),
            (main, "pa.Table", '<a href="#Snapshot">Snapshot</a>'),
            (rdf, "rdflib.Graph", '<a href="chronograph.html#Graph">Graph</a>'),
            (rdf, "rdflib.Dataset", '<a href="#rdf.Term">Term</a>'),
        ):
            with self.subTest(outside):
                self.assertRegex(body, rf"[ \[(]{re.escape(outside)}\b")
                self.assertIn(own, body)

    def assert_shown(self, taken: list[tuple[str, Any, object]], signatures: list[str]) -> None:
        """What a function takes is what its signature shows, or one of its overloads, which leave out defaults."""
        if len(signatures) == 1:
            self.assertEqual(parameters(signatures[0]), taken, signatures[0])
        else:
            overloads = [[p[:2] for p in parameters(signature)] for signature in signatures]
            self.assertIn([p[:2] for p in taken], overloads, signatures[0])

    def test_every_public_name_has_its_signature_and_description(self) -> None:
        api_reference = generator()
        for page in api_reference.collect():
            module = public(page)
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
                        self.assert_shown(accepted(shown), entry.signatures)
                    for member in entry.members:
                        if member.kind == "method" and not member.name.startswith("__"):
                            described = getattr(shown, member.name).__doc__
                            self.assertEqual(words(described), member.doc.split(), member.name)
                            self.assertTrue(member.doc, member.name)
                            static = isinstance(inspect.getattr_static(shown, member.name), staticmethod)
                            taken = accepted(getattr(shown, member.name))[0 if static else 1 :]
                            self.assert_shown(taken, member.signatures)


if __name__ == "__main__":
    unittest.main()
