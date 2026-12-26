"""How the public functions, methods and constructors treat an argument of the wrong type: with a
TypeError, and never with another exception or an answer.

The calls come from the API reference (``scripts/api_reference.py``), which reads the stubs, and
their arguments from the annotations, so that everything the package exports is covered.
"""

from __future__ import annotations

import ast
import contextlib
import dataclasses
import datetime
import decimal
import importlib
import itertools
import tempfile
import unittest
from collections.abc import Callable, Iterator
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType
from typing import Any, Literal

import chronograph as cg
from chronograph import ontology, rdf, shacl, sparql
from test_api_reference import generator

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None

PAGES = generator().collect()
"""The public names of every module, with their signatures."""
ALIASES = {
    name: ast.parse(text, mode="eval").body
    for page in PAGES
    for name, text in [
        *page.aliases.items(),
        *((e.name, e.signatures[0].partition(" = ")[2]) for e in page.entries if e.kind == "type"),
    ]
}
"""The type aliases that the signatures use, by name."""


@dataclass(frozen=True)
class Parameter:
    name: str
    kind: Literal["positional", "variadic", "keyword"]
    annotation: ast.expr
    required: bool


@dataclass(frozen=True)
class Call:
    """A public function, a constructor or a method (of ``owner``, a class)."""

    label: str
    module: str
    owner: str | None
    parameters: tuple[Parameter, ...]


def parameters(signature: str) -> tuple[Parameter, ...]:
    definition = ast.parse(f"def {signature}: ...").body[0]
    assert isinstance(definition, ast.FunctionDef)
    args = definition.args
    positional = [*args.posonlyargs, *args.args]
    without_default = len(positional) - len(args.defaults)
    kinds: list[tuple[Literal["positional", "variadic", "keyword"], ast.arg, bool]] = [
        *(("positional", a, i < without_default) for i, a in enumerate(positional)),
        *(("variadic", a, True) for a in [args.vararg] if a is not None),
        *(("keyword", a, d is None) for a, d in zip(args.kwonlyargs, args.kw_defaults, strict=True)),
    ]
    out = []
    for kind, a, required in kinds:
        assert a.annotation is not None, signature
        out.append(Parameter(a.arg, kind, a.annotation, required))
    return tuple(out)


def module(name: str) -> ModuleType:
    return importlib.import_module("chronograph" if name == "chronograph" else f"chronograph.{name}")


def calls() -> Iterator[Call]:
    """Every public function, constructor and method, once per overload."""
    for page in PAGES:
        prefix = "" if page.name == "chronograph" else f"{page.name}."
        for entry in page.entries:
            shown = getattr(module(page.name), entry.name)
            # Dataclasses keep what they are given, and the constructors of the classes that wrap
            # a native object are for the package only.
            if entry.kind == "function" or (entry.kind == "class" and not dataclasses.is_dataclass(shown)):
                for signature in entry.signatures:
                    if "(" in signature and "native: _" not in signature:
                        yield Call(prefix + entry.name, page.name, None, parameters(signature))
            if entry.kind == "class":
                for member in entry.members:
                    if member.kind == "method" and not member.name.startswith("__"):
                        for signature in member.signatures:
                            label = f"{prefix}{entry.name}.{member.name}"
                            yield Call(label, page.name, entry.name, parameters(signature))


class Imposter:
    """An object with the methods that a duck would need."""

    multigraph = directed = has_attributes = False
    node_count = edge_count = 0

    def to_bytes(self) -> bytes:
        return b"quack"

    def nodes(self, data: bool = False) -> list[str]:
        return []

    def edges(self, data: bool = False) -> list[Any]:
        return []

    def items(self) -> list[Any]:
        return []


class Arguments(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        self.numbers = itertools.count()
        self.snapshot = s = cg.from_edges([("a", "b", 1), ("b", "a", 1)])
        self.workspace = s.branch()
        # An object of every class whose methods are called or that is an argument.
        undirected = cg.from_edges([("a", "b", 1)], directed=False)
        repository = cg.Repository.init(self.directory / "repository.cgr")
        zoo = rdf.parse("<http://ex/a> <http://ex/p> <http://ex/b> .", "ntriples")
        shapes = shacl.Shapes("<http://ex/S> <http://www.w3.org/ns/shacl#targetNode> <http://ex/a> .", "ntriples")
        solutions = sparql.query(zoo, "SELECT ?s { ?s ?p ?o }")
        triples = sparql.query(zoo, "CONSTRUCT WHERE { ?s ?p ?o }")
        reasoner = ontology.reasoner(zoo)
        self.objects: dict[str, Any] = {
            "Snapshot": s,
            "Graph": self.workspace,
            "Diff": cg.diff(s, s),
            "Paths": cg.sssp(s, "a"),
            "StrongComponents": cg.strong_components(s),
            "Components": cg.connectivity(undirected),
            "CoreNumbers": cg.core_numbers(undirected),
            "Triangles": cg.triangles(undirected),
            "SpanningForest": cg.spanning_forest(undirected),
            "MaxFlow": cg.max_flow(s, "a", "b"),
            "Dominators": cg.dominators(s, "a"),
            "PageRankIndex": cg.pagerank_index(s),
            "LocalIndex": cg.local_index(s, lambda snapshot, node: node),
            "Datalog": cg.datalog(s, "r(X) :- node(X)."),
            "StandingQuery": cg.standing_query(s, "MATCH (n) RETURN n"),
            "Repository": repository,
            "RemoteRepository": cg.RemoteRepository("http://127.0.0.1:1/"),
            "Solutions": solutions,
            "Triples": triples,
            "Shapes": shapes,
            "Validator": shacl.validator(zoo, shapes),
            "Reasoner": reasoner,
            "Correspondence": ontology.Correspondence("http://ex/a", "http://ex/b"),
            "Triple": rdf.Triple("http://ex/a", "http://ex/p", "http://ex/b"),
            "Inconsistency": ontology.Inconsistency("rule", ("http://ex/a",)),
        }

    def make(self, annotation: ast.expr) -> Any:
        """A value of the annotated type."""
        return next(self.values(annotation, "", None))

    def argument(self, parameter: Parameter) -> Any:
        """A value for ``parameter``: one of its type, except where the type says too little."""
        annotation = ast.unparse(parameter.annotation)
        if parameter.name == "path" and "PathLike" in annotation:
            return self.directory / f"file-{next(self.numbers)}"
        if annotation == "Iterable[Sequence[Any]]":  # the edges of from_edges
            return [("a", "b", 1)]
        return self.make(parameter.annotation)

    def values(self, node: ast.expr, leaf: str, wrong: object) -> Iterator[Any]:
        """Values of the annotated type, except that ``wrong`` takes the place of one part whose type is
        ``leaf``. Without a leaf (``""``): one value of the type."""
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            yield from self.values(ast.parse(node.value, mode="eval").body, leaf, wrong)
        elif isinstance(node, ast.BinOp):
            options = [node.left, node.right]
            yield from self.values(options[0], leaf, wrong)
            if leaf:
                yield from self.values(options[1], leaf, wrong)
        elif isinstance(node, ast.Subscript):
            yield from self.generic(node, leaf, wrong)
        elif isinstance(node, ast.Constant):
            if not leaf:
                yield node.value
        else:
            name = node.attr if isinstance(node, ast.Attribute) else ast.unparse(node)
            if name in VALUES:
                if not leaf:
                    yield 1
            elif name in ALIASES:
                yield from self.values(ALIASES[name], leaf, wrong)
            elif name == leaf:
                yield wrong
            elif not leaf:
                yield self.objects[name] if name in self.objects else SIMPLE[name]

    def generic(self, node: ast.Subscript, leaf: str, wrong: object) -> Iterator[Any]:
        """:meth:`values` of a generic type."""
        name = ast.unparse(node.value).rpartition(".")[2]
        items = node.slice.elts if isinstance(node.slice, ast.Tuple) else [node.slice]
        if name == "Literal":
            if not leaf:
                yield ast.literal_eval(items[0])
        elif name == "Callable":
            if not leaf:
                result = self.make(items[-1])
                yield lambda *_: result
        elif name == "PathLike":
            if not leaf:
                yield self.directory / "file"
        elif name in ("Mapping", "dict"):
            key, value = items
            if not leaf:
                yield {self.make(key): self.make(value)}
            else:
                yield from ({bad: self.make(value)} for bad in self.values(key, leaf, wrong))
                yield from ({self.make(key): bad} for bad in self.values(value, leaf, wrong))
        elif name == "tuple" and not (len(items) == 2 and ast.unparse(items[1]) == "..."):
            if not leaf:
                yield tuple(self.make(item) for item in items)
            for i, item in enumerate(items) if leaf else ():
                for bad in self.values(item, leaf, wrong):
                    yield tuple(bad if i == j else self.make(other) for j, other in enumerate(items))
        elif name in ("Iterable", "Sequence", "list", "tuple", "Iterator"):
            yield from ([item] for item in self.values(items[0], leaf, wrong))
        elif ast.unparse(node.value) == "nx.Graph":
            if not leaf:
                yield nx.Graph()
        else:
            raise NotImplementedError(ast.unparse(node))

    def arguments(self, call: Call, replaced: Parameter | None = None, value: object = None) -> Callable[[], object]:
        """The call with the required arguments, one of which (or an optional one) has ``value``."""
        positional: list[Any] = []
        keywords: dict[str, Any] = {}
        for p in call.parameters:
            if p is not replaced and not p.required and (call.label, p.name) != ("rdf.load_into", "format"):
                continue
            chosen = value if p is replaced else self.argument(p)
            if p.kind != "keyword" and p.required:
                positional.append(chosen)
            else:
                keywords[p.name] = chosen
        owner = module(call.module) if call.owner is None else self.objects[call.owner]
        function = getattr(owner, call.label.rpartition(".")[2])
        return lambda: function(*positional, **keywords)

    def wrong(self, leaf: str, values: list[Any], call: Call) -> Iterator[tuple[Parameter, Callable[[], object]]]:
        """The calls with one of ``values`` where the annotation of a parameter says ``leaf``."""
        for parameter in call.parameters:
            for value in values:
                for argument in self.values(parameter.annotation, leaf, value):
                    yield parameter, self.arguments(call, parameter, argument)

    def test_every_call_takes_arguments_of_the_annotated_types(self) -> None:
        """What the other tests rely on: their TypeErrors come from the wrong argument."""
        found = 0
        for call in calls():
            if call.owner in RESULTS or call.owner == "RemoteRepository":
                continue
            found += 1
            with self.subTest(call.label), contextlib.suppress(cg.ChronographError, KeyError, FileNotFoundError):
                self.arguments(call)()
        self.assertGreater(found, 600)

    def test_only_snapshots_and_workspaces_are_taken_for_one(self) -> None:
        found = set()
        for call in calls():
            if call.owner in RESULTS:
                continue
            for leaf, other in (("Snapshot", self.workspace), ("Graph", self.snapshot)):
                values = [other, 0, 3, True, 0.5, [], object(), Imposter()]
                for parameter, run in self.wrong(leaf, values, call):
                    found.add(call.label)
                    with self.subTest(call.label, parameter=parameter.name), self.assertRaises(TypeError):
                        run()
        self.assertGreater(len(found), 350)
        self.assertLessEqual({"save", "to_networkx", "query", "execute", "rdf.serialize", "ontology.repair"}, found)


RESULTS = {"ExecuteResult", "LabelPropagationResult", "PageRankResult", "QueryResult", "RepositoryServer"}
"""The classes that the sweeps leave out: their methods take nothing but a name, or nothing."""
VALUES = {"AttrInput", "DatalogInput", "ExactNumber", "Param", "NativeValue"}
"""The unions that stand for a value of the user's: every int is one."""
SIMPLE: dict[str, Any] = {
    "_D": "a",
    "_L": "a",
    "Buffer": b"a",
    "str": "a",
    "int": 1,
    "float": 0.5,
    "bool": False,
    "bytes": b"a",
    "object": "a",
    "Any": "a",
    "Hashable": "a",
    "Decimal": decimal.Decimal(1),
    "date": datetime.date(2026, 1, 1),
    "datetime": datetime.datetime(2026, 1, 1),
}

if __name__ == "__main__":
    unittest.main()
