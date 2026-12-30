"""Runs every ``python`` code block of the README, of ``docs/*.md`` and of the page on PyPI
(``python/README.md``) against the installed package. The blocks of one file share a namespace and run
in order, like a notebook, so a page can build on its earlier examples. Those of the page on PyPI stand
alone. A ``text`` block right behind one is what it prints. Tracebacks point at the Markdown line of the
failing statement.

Blocks that need a package that is not installed (NetworkX, rdflib, PyArrow, Polars, pandas, SciPy and other
graph libraries) are left out, unless ``CHRONOGRAPH_REQUIRE_NETWORKX=1``, ``..._ARROW=1``, ``..._SCIPY=1`` or
``..._ALTERNATIVES=1`` (set by ``scripts/verify.py`` and CI) demands it. So the blocks after them must not
build on them.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import os
import re
import unittest
from collections.abc import Callable
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
PAGES = [ROOT / "README.md", ROOT / "python" / "README.md", *sorted((ROOT / "docs").glob("*.md"))]
FENCE = re.compile(r"^```python\n(.*?)^```$(?:\n\n```text\n(.*?)^```$)?", re.MULTILINE | re.DOTALL)
#: The optional packages, how a block that needs one is told by a name in it, and the variable that
#: demands the package.
OPTIONAL = {
    "networkx": (re.compile(r"networkx\b"), "CHRONOGRAPH_REQUIRE_NETWORKX"),
    "rdflib": (re.compile(r"rdflib\b"), "CHRONOGRAPH_REQUIRE_NETWORKX"),
    "pyarrow": (re.compile(r"\b(pyarrow|from_arrow|to_arrow)\b"), "CHRONOGRAPH_REQUIRE_ARROW"),
    "polars": (re.compile(r"\bpolars\b"), "CHRONOGRAPH_REQUIRE_ARROW"),
    "pandas": (re.compile(r"\bpandas\b"), "CHRONOGRAPH_REQUIRE_ARROW"),
    "scipy": (re.compile(r"\bscipy\b"), "CHRONOGRAPH_REQUIRE_SCIPY"),
    "igraph": (re.compile(r"\bigraph\b"), "CHRONOGRAPH_REQUIRE_ALTERNATIVES"),
    "rustworkx": (re.compile(r"\brustworkx\b"), "CHRONOGRAPH_REQUIRE_ALTERNATIVES"),
    "networkit": (re.compile(r"\bnetworkit\b"), "CHRONOGRAPH_REQUIRE_ALTERNATIVES"),
    "owlrl": (re.compile(r"\bowlrl\b"), "CHRONOGRAPH_REQUIRE_ALTERNATIVES"),
}


def blocks(path: Path) -> list[tuple[int, str, str | None]]:
    """The line where each block begins, its code, and what it prints if the page says so."""
    text = path.read_text(encoding="utf-8")
    return [(text.count("\n", 0, m.start()) + 2, m.group(1), m.group(2)) for m in FENCE.finditer(text)]


class Documentation(unittest.TestCase):
    def test_pages_have_examples(self) -> None:
        counts = {path.relative_to(ROOT).as_posix(): len(blocks(path)) for path in PAGES}
        for page, least in {
            "README.md": 2,
            "python/README.md": 1,
            "docs/python-api.md": 2,
            "docs/recipes.md": 2,
        }.items():
            self.assertGreaterEqual(counts[page], least, counts)

    def test_library_page_lists_every_function(self) -> None:
        from chronograph import algorithms, generators

        text = (ROOT / "docs" / "library.md").read_text(encoding="utf-8")
        missing = [name for name in [*algorithms.__all__, *generators.__all__] if f"`{name}`" not in text]
        self.assertEqual(missing, [])

    def test_error_table_lists_every_core_error(self) -> None:
        source = (ROOT / "crates" / "chronograph-core" / "src" / "error.rs").read_text(encoding="utf-8")
        body = source.split("pub enum Error {", 1)[1].split("\n}\n", 1)[0]
        variants = re.findall(r"^    ([A-Z]\w+)", body, re.MULTILINE)
        text = (ROOT / "docs" / "semantics.md").read_text(encoding="utf-8")
        rows = "\n".join(line for line in text.split("\n## Errors\n", 1)[1].splitlines() if line.startswith("|"))
        self.assertGreater(len(variants), 40)
        self.assertEqual([v for v in variants if not re.search(rf"`{v}\b", rows)], [])

    def test_api_reference_names_the_real_parameters(self) -> None:
        # Every signature (or example call with keywords) written as `name(params)` in the Python
        # API reference must fit a member of that name: its parameter names exist in that order,
        # keyword-only exactly when they follow a `*`.
        import inspect

        import chronograph as cg

        def fits(documented: list[tuple[str, bool]], found: list[tuple[str, bool]]) -> bool:
            rest = iter(found)
            return all(any(item == candidate for candidate in rest) for item in documented)

        owners: list[object] = [cg, cg.Graph, cg.Snapshot, cg.Diff, cg.Paths, cg.Components, cg.StrongComponents]
        owners += [cg.Triangles, cg.CoreNumbers, cg.MaxFlow, cg.PageRankIndex, cg.LocalIndex, cg.PageRankResult]
        owners += [cg.LabelPropagationResult, cg.QueryResult, cg.Repository, cg.RemoteRepository, cg.RepositoryServer]
        owners += [cg.SpanningForest, cg.Dominators]
        text = (ROOT / "docs" / "python-api.md").read_text(encoding="utf-8")
        checked = 0
        for name, params in re.findall(r"`(?:cg\.)?(\w+)\(([^`()]*)\)`", text):
            documented: list[tuple[str, bool]] = []
            keyword_only = False
            for part in (p.strip() for p in params.split(",")):
                if part == "*":
                    keyword_only = True
                elif part:
                    documented.append((part.split("=")[0].strip(), keyword_only))
            if not all(n.isidentifier() for n, _ in documented):
                continue  # an example call with positional values
            members = [getattr(owner, name) for owner in owners if callable(getattr(owner, name, None))]
            if not members:
                continue  # a built-in such as len(s)
            actual = []
            for member in members:
                parameters = [p for p in inspect.signature(member).parameters.values() if p.name != "self"]
                actual.append([(p.name, p.kind is inspect.Parameter.KEYWORD_ONLY) for p in parameters])
            with self.subTest(signature=f"{name}({params})"):
                self.assertTrue(any(fits(documented, found) for found in actual), actual)
            checked += 1
        self.assertGreater(checked, 80)

    def test_linear_program_extension_signatures(self) -> None:
        import inspect

        from chronograph import algorithms as alg

        text = (ROOT / "docs" / "linear-programming.md").read_text(encoding="utf-8")
        table = text.split("| Member |", 1)[1].split("\n\n", 1)[0]
        lp = alg.LinearProgram([])
        for method in (lp.add_variable, lp.add_constraint):
            with self.subTest(method=method.__name__):
                self.assertIn(f"`{method.__name__}{inspect.signature(method)}`", table)

    def test_the_error_tables_have_every_error(self) -> None:
        import chronograph as cg

        def table(page: str) -> str:
            text = (ROOT / "docs" / page).read_text(encoding="utf-8")
            return text.split("\n## Errors\n")[1].split("\n## ")[0]

        source = (ROOT / "crates" / "chronograph-core" / "src" / "error.rs").read_text(encoding="utf-8")
        body = source.split("pub enum Error {\n")[1].split("\n}\n")[0]
        variants = re.findall(r"^    (\w+)[,({ ]", body, re.MULTILINE)
        self.assertGreater(len(variants), 40)
        self.assertEqual([v for v in variants if not re.search(rf"`{v}\b", table("semantics.md"))], [])
        members = {name: getattr(cg, name) for name in cg.__all__}
        errors = [n for n, member in members.items() if isinstance(member, type) and issubclass(member, Exception)]
        self.assertGreater(len(errors), 30)
        for page in ("semantics.md", "python-api.md"):
            self.assertEqual([name for name in errors if f"{name}`" not in table(page)], [], page)

    def test_faq_says_where_every_index_can_move(self) -> None:
        # The FAQ lists the factories whose indexes move to descendants only, and those whose indexes
        # move everywhere. Here every public class with `at` has its factory, and is tried.
        import inspect

        import chronograph as cg
        from chronograph import ontology, rdf, shacl, sparql

        def root(directed: bool) -> cg.Snapshot:
            return cg.from_edges([("a", "b", 1), ("b", "c", 2)], directed=directed)

        shapes = "@prefix sh: <http://www.w3.org/ns/shacl#> . [] a sh:NodeShape ; sh:targetClass <http://e/A> ."
        roads, arcs = root(False), root(True)
        triples = rdf.parse("<http://e/a> a <http://e/A> .", "turtle")
        indexes: dict[str, tuple[cg.Snapshot, Callable[[cg.Snapshot], Any]]] = {
            "sssp": (roads, lambda s: cg.sssp(s, "a")),
            "connectivity": (roads, cg.connectivity),
            "strong_components": (arcs, cg.strong_components),
            "triangles": (roads, cg.triangles),
            "core_numbers": (roads, cg.core_numbers),
            "max_flow": (arcs, lambda s: cg.max_flow(s, "a", "c")),
            "spanning_forest": (roads, cg.spanning_forest),
            "dominators": (arcs, lambda s: cg.dominators(s, "a")),
            "datalog": (arcs, lambda s: cg.datalog(s, "next(X, Y) :- edge(X, Y, _).")),
            "standing_query": (arcs, lambda s: cg.standing_query(s, "MATCH (a)-->(b) RETURN a, b")),
            "sparql.standing_query": (triples, lambda s: sparql.standing_query(s, "SELECT * { ?s ?p ?o }")),
            "ontology.reasoner": (triples, ontology.reasoner),
            "shacl.validator": (triples, lambda s: shacl.validator(s, shacl.Shapes(shapes))),
            "pagerank_index": (arcs, cg.pagerank_index),
            "local_index": (arcs, lambda s: cg.local_index(s, lambda version, node: len(version.neighbors(node)))),
        }
        public = [getattr(module, name) for module in (cg, ontology, shacl, sparql) for name in module.__all__]
        classes = {member for member in public if inspect.isclass(member) and hasattr(member, "at")}
        everywhere: set[str] = set()
        onward: set[str] = set()
        for name, (base, build) in indexes.items():
            index = build(base.branch().commit("left"))
            classes.discard(type(index))
            moves = []
            for target in (base.branch().commit("right"), base):
                try:
                    moves.append(index.at(target).snapshot.version_id == target.version_id)
                except cg.LineageError:
                    moves.append(False)
            self.assertEqual(len(set(moves)), 1, name)
            (everywhere if moves[0] else onward).add(name)
        self.assertEqual(classes, set(), "a public index class that this test and the FAQ do not know")

        answer = re.search(
            r"\*\*Can I move an index to a sibling.*?\n\n", (ROOT / "docs" / "faq.md").read_text("utf-8"), re.S
        )
        assert answer is not None
        listed = re.search(r"persistent\s+indexes \((.*?)\)", answer[0], re.S)
        assert listed is not None
        self.assertEqual(set(re.findall(r"`([\w.]+)`", listed[1])), onward)
        self.assertEqual({name for name in everywhere if f"`{name}`" in answer[0]}, everywhere)

    def test_python_blocks_run(self) -> None:
        for path in PAGES:
            found = blocks(path)
            if not found:
                continue
            with self.subTest(page=path.name):
                start: dict[str, object] = {"__name__": f"docs_{path.stem.replace('-', '_')}"}
                namespace = dict(start)
                for line, code, printed in found:
                    if path.parent.name == "python":
                        namespace = dict(start)
                    needed = [package for package, (name, _) in OPTIONAL.items() if name.search(code)]
                    missing = [package for package in needed if importlib.util.find_spec(package) is None]
                    for package in missing:
                        if os.environ.get(OPTIONAL[package][1]) == "1":
                            self.fail(f"{path.name}:{line} needs {package}, which is not installed")
                    if missing:
                        continue
                    with contextlib.redirect_stdout(io.StringIO()) as out:
                        exec(compile("\n" * (line - 1) + code, str(path), "exec"), namespace)
                    if printed is not None:
                        with self.subTest(page=path.name, line=line):
                            self.assertEqual(out.getvalue().rstrip(), printed.rstrip())


if __name__ == "__main__":
    unittest.main()
