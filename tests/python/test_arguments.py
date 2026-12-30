"""How the public functions, methods and constructors treat an argument of the wrong type, with a
TypeError, or a number out of range, with a LimitExceededError or the error that the documentation
names, and never with another exception or an answer.

The calls come from the API reference (``scripts/api_reference.py``), which reads the stubs, and
their arguments from the annotations, so that everything the package exports is covered.
"""

from __future__ import annotations

import array
import ast
import collections
import contextlib
import dataclasses
import datetime
import decimal
import enum
import fractions
import importlib
import itertools
import math
import operator
import tempfile
import unittest
import warnings
import weakref
from collections.abc import Callable, Iterator, Mapping, Sequence
from dataclasses import dataclass
from importlib.util import find_spec
from numbers import Integral
from pathlib import Path
from types import ModuleType
from typing import Any, Literal, TypeVar, cast
from unittest import mock

import chronograph as cg
from chronograph import algorithms, generators, ontology, rdf, shacl, sparql
from test_api_reference import generator

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None
np: Any = None
with contextlib.suppress(ImportError):  # depends on the environment
    np = importlib.import_module("numpy")
try:
    import pyarrow as pa
except ImportError:  # pragma: no cover - depends on the environment
    pa = None
try:
    import rdflib
except ImportError:  # pragma: no cover - requirements-test.txt installs rdflib
    rdflib = None  # type: ignore[assignment]
SCIPY = find_spec("scipy") is not None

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


def written_out(annotation: ast.expr) -> str:
    """``annotation`` and the types that the aliases in it stand for."""
    names = {node.id for node in ast.walk(annotation) if isinstance(node, ast.Name)}
    return " | ".join([ast.unparse(annotation), *(written_out(ALIASES[name]) for name in sorted(names & {*ALIASES}))])


def module(name: str) -> ModuleType:
    return importlib.import_module("chronograph" if name == "chronograph" else f"chronograph.{name}")


def calls() -> Iterator[Call]:
    """Every public function, constructor and method, once per overload, if what it needs is installed."""
    for page in PAGES:
        prefix = "" if page.name == "chronograph" else f"{page.name}."
        for entry in page.entries:
            if (pa is None and entry.name in ("from_arrow", "to_arrow")) or (
                rdflib is None and entry.name in ("from_rdflib", "to_rdflib")
            ):
                continue
            shown = getattr(module(page.name), entry.name)
            # Dataclasses and named tuples keep what they are given.
            record = dataclasses.is_dataclass(shown) or hasattr(shown, "_fields")
            if entry.kind == "function" or (entry.kind == "class" and not record):
                for signature in entry.signatures:
                    if "(" in signature:
                        yield Call(prefix + entry.name, page.name, None, parameters(signature))
            if entry.kind == "class":
                for member in entry.members:
                    if member.name == "to_scipy" and not SCIPY:
                        continue
                    if member.kind == "method" and not member.name.startswith("__"):
                        for signature in member.signatures:
                            label = f"{prefix}{entry.name}.{member.name}"
                            yield Call(label, page.name, entry.name, parameters(signature))


N = TypeVar("N")


def overriding(base: type[N], called: list[str], *inherited: str) -> type[N]:
    """A subclass of a class of numbers with methods of its own, which note their name in ``called``,
    but not for those that are ``inherited``."""
    kept = {
        *inherited,
        *("__new__", "__init__", "__init_subclass__", "__subclasshook__", "__class__", "__dir__", "__doc__"),
        *("__getattribute__", "__setattr__", "__delattr__", "__sizeof__", "__getformat__"),
        *("__hash__", "__eq__", "__reduce__", "__reduce_ex__", "__getnewargs__", "__getstate__"),
        *("from_bytes", "fromhex", "from_number", "from_float"),
    }

    def method(name: str) -> Callable[..., object]:
        def run(*args: object, **kwargs: object) -> object:
            called.append(name)
            raise AssertionError(f"{name} of a subclass of {base.__name__}")

        return run

    names = [name for name in dir(base) if name not in kept and callable(getattr(base, name))]
    return cast(type[N], type(f"Own{base.__name__.title()}", (base,), {name: method(name) for name in names}))


def noting(called: list[str]) -> type[str]:
    """A subclass of ``str`` whose methods note their name in ``called``. It is equal to nothing and prints
    as another text, as the texts of other packages do that have a class."""

    def method(name: str, result: object = None) -> Callable[..., object]:
        def run(self: str, *args: Any) -> object:
            called.append(name)
            return getattr(str, name)(self, *args) if result is None else result

        return run

    kept = {"__new__", "__init__", "__init_subclass__", "__subclasshook__", "__class__", "__dir__", "__doc__"}
    kept |= {"__getattribute__", "__setattr__", "__delattr__", "__sizeof__", "__repr__", "maketrans"}
    kept |= {"__reduce__", "__reduce_ex__", "__getnewargs__", "__getstate__"}
    methods = {name: method(name) for name in dir(str) if name not in kept and callable(getattr(str, name))}
    methods |= {"__eq__": method("__eq__", False), "__ne__": method("__ne__", True)}
    methods |= {name: method(name, "another text") for name in ("__str__", "__format__", "lower")}
    return type("OwnStr", (str,), methods)


def parts(x: object) -> Iterator[object]:
    """``x`` and everything in it, if it is an exception, a record or a container."""
    yield x
    inner: Iterator[object] = iter(())
    if isinstance(x, BaseException):
        inner = iter(x.args)
    elif dataclasses.is_dataclass(x):
        inner = iter(vars(x).values())
    elif isinstance(x, dict):
        inner = itertools.chain(x, x.values())
    elif isinstance(x, (list, tuple, set)):
        inner = iter(x)
    for item in inner:
        yield from parts(item)


class ForObjects:
    """A descriptor with a method for the objects of a class and none for the class itself."""

    def __init__(self, result: object) -> None:
        self.result = result

    def __get__(self, obj: object, cls: type | None = None) -> Callable[[], object]:
        if obj is None:
            raise AttributeError("only objects have it")
        return lambda: self.result


def odd_classes(**methods: Any) -> list[type]:
    """Classes with these methods, which Python finds in all of them although a look at the attributes of
    the class does not, or finds something else."""

    def closed(cls: type, name: str) -> Any:
        if name in ("__dict__", "__mro__", *methods):
            raise LookupError(name)
        return type.__getattribute__(cls, name)

    metaclasses: dict[str, dict[str, object]] = {
        "Silent": {"__dict__": property(lambda cls: {})},
        "Rootless": {"__mro__": property(lambda cls: ())},
        "Closed": {"__getattribute__": closed},
    }
    slots = {name: ForObjects(method(None)) for name, method in methods.items()}
    return [
        *(type(name, (type,), own)(name, (), dict(methods)) for name, own in metaclasses.items()),
        type("Slots", (), slots),
        type("Base", (type("Slots", (), slots),), {}),
    ]


class Number:
    """Stands for a number that can become another one."""

    value: Any = 0

    def __index__(self) -> int:
        return cast(int, self.value)

    def __str__(self) -> str:
        return str(self.value)


class Reusing:
    """Makes its values as they are asked for, all in the same objects: one that stands for the numbers, and
    one more like this for the containers. Attributes and parameters need plain numbers."""

    def __init__(self, content: Any, numbers: bool) -> None:
        self.content, self.numbers = content, numbers
        self.number = Number()
        self.within: dict[type, Any] = {}

    def __len__(self) -> int:
        return len(self.content)

    def __iter__(self) -> Iterator[Any]:
        return iter(self.content) if type(self.content) is dict else (self[i] for i in range(len(self.content)))

    def __getitem__(self, key: Any) -> Any:
        value = self.content[key]
        if type(value) in REUSED:
            container = self.within.get(type(value)) or self.within.setdefault(
                type(value), reusing(value, self.numbers)
            )
            container.content = value
            return container
        if type(value) is int and self.numbers:
            self.number.value = value
            return self.number
        return value


class ReusingMapping(Reusing, Mapping[Any, Any]):
    pass


class ReusingSequence(Reusing, Sequence[Any]):
    pass


REUSED: dict[type, type[Reusing]] = {dict: ReusingMapping, list: ReusingSequence}


def reusing(content: Any, numbers: bool = False) -> Any:
    """A mapping or a sequence with the content of a dict or a list."""
    return REUSED[type(content)](content, numbers)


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
        self.own: type[str] | None = None
        """A class that, as a wrong value, stands for the right one as an object of this class."""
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
            "Conflict": cg.Conflict("edge", ("a", "b"), ours=1, theirs=2),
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
            "sparql.StandingQuery": sparql.standing_query(zoo, "SELECT * { ?s ?p ?o }"),
            "QueryResult": cg.query(s, "MATCH (n) RETURN n"),
            "PageRankResult": cg.pagerank(s),
            "LabelPropagationResult": cg.label_propagation(s),
            "Repository": repository,
            "RemoteRepository": cg.RemoteRepository("http://127.0.0.1:1/"),
            "Solutions": solutions,
            "Triples": triples,
            "Shapes": shapes,
            "Validator": shacl.validator(zoo, shapes),
            "ValidationResult": shacl.ValidationResult(
                "http://ex/a", None, None, "http://ex/S", f"{shacl.SH}NodeConstraintComponent", shacl.VIOLATION, ()
            ),
            "Reasoner": reasoner,
            "CsrArrays": cg.to_csr(s),
            "Correspondence": ontology.Correspondence("http://ex/a", "http://ex/b"),
            "Triple": rdf.Triple("http://ex/a", "http://ex/p", "http://ex/b"),
            "Inconsistency": ontology.Inconsistency("rule", ("http://ex/a",)),
            "LinearProgram": algorithms.LinearProgram([1, 1], [([1, 1], ">=", 1)]),
            "LinearProgramResult": algorithms.linear_program([1], [([1], ">=", 1)]),
            "LinearProgramBasis": algorithms.LinearProgramBasis("B", ""),
            "MulticommodityFlowResult": algorithms.multicommodity_flow(s, [("a", "b")]),
            "CancellationToken": cg.CancellationToken(),
        }

    def test_sequences_are_not_keys_or_sets(self) -> None:
        facts = cg.datalog(self.snapshot, "p(X, Y) :- edge(X, Y).")
        lp = algorithms.linear_program
        standing = self.objects["sparql.StandingQuery"]
        cases: dict[str, tuple[Callable[[Any], object], tuple[Any, ...]]] = {
            "objective": (lambda x: lp(x), (0, 1)),
            "constraints": (lambda x: lp([1], x), (((1,), "<=", 2),)),
            "bounds": (lambda x: lp([1], bounds=x), ((0, 1),)),
            "commodities": (lambda x: algorithms.multicommodity_flow(self.snapshot, x), (("a", "b"),)),
            "fact": (lambda x: facts.contains("p", x), ("a", "b")),
            "correspondence": (lambda x: ontology.evaluate([x], []), ("a", "b")),
            "edge": (lambda x: cg.from_edges([x]), ("a", "b")),
            "timeline": (self.objects["StandingQuery"].timeline, (self.snapshot,)),
            "SPARQL timeline": (standing.timeline, (standing.snapshot,)),
            "simple path": (lambda x: algorithms.is_simple_path(self.snapshot, x), ("a", "b")),
            "path weight": (lambda x: algorithms.path_weight(self.snapshot, x), ("a", "b")),
            "degree sequence": (generators.havel_hakimi_graph, (0,)),
            "graphical": (generators.is_graphical, (0, 1, 2)),
            "sizes": (lambda x: generators.stochastic_block_model(x, [[1]]), (1,)),
            "probabilities": (lambda x: generators.stochastic_block_model([1], x), ((1,),)),
            "probability row": (lambda x: generators.stochastic_block_model([1], [x]), (1,)),
            "keep_commits": (lambda x: self.objects["Repository"].gc(keep_commits=x, dry_run=True), ()),
        }
        for name, (read, keys) in cases.items():
            for value in (dict.fromkeys(keys, 1), set(keys), frozenset(keys), b"", bytearray(), ""):
                with self.subTest(name, value=value), self.assertRaises(TypeError):
                    read(value)
        with self.assertRaises(TypeError):
            lp([1, 0], [({3, 1}, "<=", 6)])
        self.assertEqual(lp([1, 0], [({0: 3, 1: 1}, "<=", 6)], maximize=True).x, [2, 0])

    def test_from_edges_does_not_discard_mapping_values(self) -> None:
        with self.assertRaises(TypeError):
            cg.from_edges({("a", "b"): 5})
        self.assertEqual(cg.from_edges({("a", "b")}).edges(), [("a", "b", 1)])

    def test_same_characters_cannot_replace_a_value(self) -> None:
        class Name(str):
            __eq__ = object.__eq__
            __hash__ = object.__hash__

        values = {Name("k"): 1, "k": 2}
        self.assertEqual(len(values), 2)
        with self.assertRaises(cg.InvalidValueError):
            self.workspace.set_node_attr("a", "m", values)
        with self.assertRaises(cg.InvalidValueError):
            cg.query(self.snapshot, "RETURN $k", values)
        with self.assertRaises(cg.InvalidValueError):
            rdf.serialize(rdf.parse("", "turtle"), prefixes={Name("k"): "http://a/", "k": "http://b/"})

    def test_array_attributes_are_lists_of_values(self) -> None:
        numbers = array.array("i", [1, 257])
        self.workspace.set_node_attr("a", "array", numbers)
        numbers[0] = 3
        self.assertEqual(self.workspace.node_attrs("a")["array"], [1, 257])

    def test_weak_references(self) -> None:
        repo = self.objects["Repository"]
        with repo.serve() as server:
            objects = dict(self.objects, RepositoryServer=server, Transaction=repo.transaction("main"))
            for name in (
                "Diff",
                "PageRankIndex",
                "LocalIndex",
                "StandingQuery",
                "sparql.StandingQuery",
                "Validator",
                "Shapes",
                "Reasoner",
                "RemoteRepository",
                "RepositoryServer",
                "Transaction",
            ):
                with self.subTest(name):
                    self.assertIs(weakref.ref(objects[name])(), objects[name])

    def make(self, annotation: ast.expr) -> Any:
        """A value of the annotated type."""
        return next(self.values(annotation, "", None))

    def argument(self, parameter: Parameter) -> Any:
        """A value for ``parameter``: one of its type, except where the type says too little."""
        annotation = ast.unparse(parameter.annotation)
        if parameter.name == "path" and "PathLike" in annotation:
            return self.directory / f"file-{next(self.numbers)}"
        if annotation == "Iterable[Sequence[Any]]":  # the edges of from_edges, without a weight
            return [("a", "b")]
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
        elif ast.unparse(node) == "rdflib.Graph":  # not the Graph of this package
            if not leaf:
                yield rdflib.Graph()
        else:
            name = node.attr if isinstance(node, ast.Attribute) else ast.unparse(node)
            name = BOUNDS.get(name, name)
            if name == leaf:
                yield self.own(SIMPLE[name]) if self.own and wrong is self.own else wrong
            elif name in VALUES:
                if not leaf:
                    yield 1
            elif name in ALIASES and name not in SIMPLE:
                yield from self.values(ALIASES[name], leaf, wrong)
            elif not leaf:
                yield self.objects[name] if name in self.objects else SIMPLE[name]

    def generic(self, node: ast.Subscript, leaf: str, wrong: object) -> Iterator[Any]:
        """:meth:`values` of a generic type."""
        name = ast.unparse(node.value).rpartition(".")[2]
        items = node.slice.elts if isinstance(node.slice, ast.Tuple) else [node.slice]
        if ast.unparse(node.value) == "nx.Graph":  # not the Graph of this package
            if not leaf:
                yield nx.Graph([("a", "b")])
            return
        if name == leaf:
            yield wrong
        if name == "Literal":
            if not leaf:
                yield ast.literal_eval(items[0])
            elif self.own and wrong is self.own and isinstance(text := ast.literal_eval(items[0]), str):
                yield self.own(text)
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
        elif ast.unparse(node) in (
            "list[str | SupportsIndex]",
            "list[str | SupportsIndex | Mapping[str, AttrInput] | None]",
        ):
            return  # an edge as a list, which a tuple stands for as well
        elif name in ("Iterable", "Sequence", "list", "tuple", "Iterator"):
            yield from ([item] for item in self.values(items[0], leaf, wrong))
        else:
            raise NotImplementedError(ast.unparse(node))

    def arguments(self, call: Call, replaced: Parameter | None = None, value: object = None) -> Callable[[], object]:
        """The call with the required arguments, one of which (or an optional one) has ``value``."""
        positional: list[Any] = []
        keywords: dict[str, Any] = {}
        source: object = None
        for p in call.parameters:
            # Text needs a format, although a path does not and a snapshot takes none.
            formatted = call.module == "rdf" and p.name == "format" and type(source) is not cg.Snapshot
            if p is not replaced and not p.required and not formatted:
                continue
            qualified = f"{call.module}.{ast.unparse(p.annotation)}"
            if p is replaced:
                chosen = value
            elif qualified in self.objects:
                chosen = self.objects[qualified]
            else:
                chosen = self.argument(p)
            source = chosen if p.name == "source" else source
            if p.kind != "keyword" and p.required:
                positional.append(chosen)
            else:
                keywords[p.name] = chosen
        owner = (
            module(call.module)
            if call.owner is None
            else self.objects.get(f"{call.module}.{call.owner}", self.objects[call.owner])
        )
        if call.owner == "Graph":
            owner = self.snapshot.branch()  # comparing two edits needs the same starting state
        function = getattr(owner, call.label.rpartition(".")[2])
        return lambda: function(*positional, **keywords)

    def wrong(
        self, leaf: str, values: list[Any], call: Call, only: Parameter | None = None
    ) -> Iterator[tuple[Parameter, Callable[[], object]]]:
        """The calls with one of ``values`` where the annotation of a parameter says ``leaf``."""
        for parameter in call.parameters if only is None else [only]:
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
            with self.subTest(call.label), contextlib.suppress(cg.ChronographError, FileNotFoundError):
                self.arguments(call)()
        self.assertGreater(found, 600)

    def test_integers_out_of_range_are_limit_exceeded_errors(self) -> None:
        """Every parameter for integers, also inside containers: a value that the native type cannot hold
        raises the class of the library that the documentation names, not a bare OverflowError."""
        found = set()
        for call in calls():
            if call.owner in RESULTS:
                continue
            for parameter in call.parameters:
                place = (call.label.rpartition(".")[2], parameter.name)
                if place == ("is_graphical", "sequence"):
                    continue  # answers for every int, below
                expected = DOCUMENTED.get(place) or DOCUMENTED.get(("", parameter.name))
                too_large = [2**128, 2**200, 10**5000]
                if place not in WIDE and ("", parameter.name) not in WIDE:
                    too_large.append(2**64)
                too_small = [-(2**128), -(10**5000)]
                if ("", parameter.name) not in SIGNED:
                    too_small.append(-1)
                if place in UNBOUNDED:
                    too_large, too_small = [], []
                for value, leaf in itertools.product(too_large + too_small, INTEGERS):
                    for _, run in self.wrong(leaf, [value], call, parameter):
                        found.add(place)
                        error = expected if expected and (value < 0 or expected[1]) else (cg.LimitExceededError, True)
                        with self.subTest(call.label, parameter=parameter.name, bits=value.bit_length()):
                            with self.assertRaises(cg.ChronographError) as caught:
                                run()
                            self.assertIs(type(caught.exception), error[0])
                            if error[0] is cg.LimitExceededError and not parameter.name.endswith("edges"):
                                self.assertRegex(str(caught.exception), " must be (in|at most) ")
                for wrong, leaf in itertools.product((True, "1", 1.0, None, (1,)), INTEGERS):
                    if wrong is None and "None" in ast.unparse(parameter.annotation):
                        continue
                    if type(wrong) is float and "Time" in ast.unparse(parameter.annotation):
                        continue
                    error_class = cg.InvalidValueError if wrong == "1" and place in NAMED else TypeError
                    for _, run in self.wrong(leaf, [wrong], call, parameter):
                        with (
                            self.subTest(call.label, parameter=parameter.name, wrong=wrong),
                            self.assertRaises(error_class),
                        ):
                            run()
        self.assertGreater(len(found), 150)
        for degree in (-1, 2**64, -(10**5000), 10**5000):
            self.assertIs(generators.is_graphical([1, degree]), False)

    def test_numbers_beyond_floats_are_limit_exceeded_errors(self) -> None:
        """An int is a ``float`` for the type checkers, whatever its size."""
        found = set()
        for call in calls():
            if call.owner in RESULTS:
                continue
            for value, leaf in itertools.product((10**400, -(10**400), 10**5000), FLOATS):
                for parameter, run in self.wrong(leaf, [value], call):
                    found.add((call.label, parameter.name))
                    if call.label == "algorithms.numeric_assortativity_coefficient" and parameter.name == "values":
                        # One plain integer is exact but leaves no edge with two measurements.
                        self.assertTrue(math.isnan(cast(float, run())))
                        run = self.arguments(call, parameter, {"a": value, "b": 0.0})
                    limit = self.assertRaisesRegex(cg.LimitExceededError, " must be in ")
                    with self.subTest(call.label, parameter=parameter.name, bits=value.bit_length()), limit:
                        run()
            for wrong, leaf in itertools.product((True, "1", None, (1.0,)), FLOATS):
                for parameter, run in self.wrong(leaf, [wrong], call):
                    if wrong is None and "None" in ast.unparse(parameter.annotation):
                        continue
                    with self.subTest(call.label, parameter=parameter.name, wrong=wrong), self.assertRaises(TypeError):
                        run()
        self.assertGreater(len(found), 60)

    def test_only_a_bool_is_a_switch_and_only_a_str_is_a_text(self) -> None:
        """The truth of another value says nothing about what was meant (``"false"`` is true), and a
        name that is no ``str`` names nothing that a graph can have."""
        found: dict[str, set[tuple[str, str]]] = {"bool": set(), "str": set()}
        mistakes: dict[str, list[Any]] = {
            "bool": ["false", 1, 0, 0.0, [], {}, None],
            "str": [123, 1.5, b"a", ("a",), None],
        }
        every = [call for call in calls() if call.owner not in RESULTS]
        # The overloads of a function together: what one of them takes is not wrong for another.
        taken: dict[tuple[str, str], str] = {}
        for call in every:
            for parameter in call.parameters:
                place = (call.label, parameter.name)
                taken[place] = f"{taken.get(place, '')} | {written_out(parameter.annotation)}"
        for call in every:
            for parameter in call.parameters:
                place = (call.label, parameter.name)
                types = taken[place]
                for leaf, values in mistakes.items():
                    for value in values:
                        if (
                            (value is None and "None" in types)
                            or (isinstance(value, bytes) and "bytes" in types)
                            or (isinstance(value, tuple) and "Iterable[str" in types)
                        ):
                            continue
                        for _, run in self.wrong(leaf, [value], call, parameter):
                            found[leaf].add(place)
                            error: Any = cg.InvalidValueError if place in REFUSED_FIRST else TypeError
                            if value == 123 and (call.label.rpartition(".")[2], parameter.name) in NAMED:
                                error = (cg.InvalidValueError, TypeError)  # a position, unless only names go there
                            with self.subTest(call.label, parameter=parameter.name, wrong=value):
                                self.assertRaises(error, run)
        self.assertGreater(len(found["bool"]), 80)
        self.assertGreater(len(found["str"]), 400)

    def test_errors_of_numbers_name_the_argument(self) -> None:
        s, zoo = self.snapshot, self.objects["Validator"].snapshot
        repository: cg.Repository = self.objects["Repository"]
        too_far: list[tuple[Callable[[], object], str]] = [
            (lambda: repository.transaction("main", timestamp=2**63), "timestamp must be in -2**63..=2**63 - 1"),
            (lambda: repository.serve(port=65536), "port must be in 0..=2**16 - 1"),
            (lambda: cg.datalog(s, "r(X) :- node(X).", max_facts=-1), "max_facts must be in 0..=2**64 - 1"),
            (lambda: rdf.parse("", "nt", work_limit=2**64), "work_limit must be in 0..=2**64 - 1"),
            (lambda: sparql.update(zoo.branch(), "CLEAR ALL", seed=-1), "seed must be in 0..=2**64 - 1"),
            (lambda: ontology.generate_pair(classes=-1), "classes must be in 0..=2**64 - 1"),
            (lambda: generators.path_graph(-1), "n must be in 0..=2**64 - 1"),
            (
                lambda: algorithms.all_pairs_dijkstra_path_length(s, cutoff=10**400),
                "cutoff must be in the range of a float",
            ),
            (lambda: algorithms.min_cost_flow(s, {"a": 2**127}), "a demand must be in -2**127..=2**127 - 1"),
            (
                lambda: algorithms.circular_layout(s, center=(0, 10**400)),
                "an item of center must be in the range of a float",
            ),
        ]
        for call, message in too_far:
            with self.subTest(message), self.assertRaises(cg.LimitExceededError) as caught:
                call()
            self.assertEqual(str(caught.exception), message)
        mistaken: list[tuple[Callable[[], object], str]] = [
            (lambda: sparql.query(zoo, "ASK {}", seed=True), "seed must be an int, not bool"),
            (lambda: generators.path_graph("3"), "n must be an int, not str"),  # type: ignore[arg-type]
            (lambda: cg.pagerank(s, damping="1"), "damping must be a number, not str"),  # type: ignore[arg-type]
        ]
        for call, message in mistaken:
            with self.subTest(message), self.assertRaises(TypeError) as wrong:
                call()
            self.assertEqual(str(wrong.exception), message)

    def test_weights_are_read_with_index_as_each_edge_arrives(self) -> None:
        weight = Number()
        expected: list[tuple[str, str, int]] = []

        def edges() -> Iterator[tuple[str, str, Number]]:
            for node, value in (("b", 3), ("c", 2**64 - 1)):
                weight.value = value
                expected.append(("a", node, operator.index(weight)))
                yield "a", node, weight

        self.assertEqual(cg.from_edges(edges()).edges(), expected)
        if np is not None:
            graph = cg.Graph()
            graph.add_nodes(["a", "b"])
            graph.add_edge("a", "b", np.int64(3))
            self.assertEqual(graph.weight("a", "b"), 3)
        for value, error in ((-1, cg.InvalidWeightError), (2**64, cg.LimitExceededError)):
            weight.value = value
            with self.assertRaises(error) as plain:
                cg.from_edges([], default_weight=value)
            with self.assertRaises(error) as indexed:
                cg.from_edges([], default_weight=weight)
            self.assertEqual(str(indexed.exception), str(plain.exception))

    def test_objects_that_stand_for_an_int_are_read_as_python_reads_them(self) -> None:
        """``operator.index`` is the oracle: ``__index__`` is a method of the type, not of the object."""

        class Index:
            def __init__(self, value: Any) -> None:
                self.value = value

            def __index__(self) -> int:
                if isinstance(self.value, BaseException):
                    raise self.value
                return cast(int, self.value)

        class Bare:
            pass

        class Proxy:
            def __getattr__(self, name: str) -> object:
                return getattr(3, name)

        class Meta(type):
            def __index__(cls) -> int:
                return 4

        class Class(metaclass=Meta):
            def __index__(self) -> int:
                return 5

        shadowed, on_the_object = Index(2), Bare()
        shadowed.__index__ = lambda: 7  # type: ignore[method-assign]
        on_the_object.__index__ = lambda: 3  # type: ignore[attr-defined]
        own_int = overriding(int, [])
        path, alternating = generators.path_graph(20), cg.from_edges([("a", "b"), ("b", "a")])
        # Each returns the number that it is given.
        calls: dict[str, Callable[[Any], int | None]] = {
            "64 bits": lambda n: generators.path_graph(n).node_count,
            "64 signed bits": lambda timestamp: self.snapshot.branch().commit(timestamp=timestamp).timestamp,
            "128 bits": lambda radius: algorithms.ego_graph(path, "0", radius=radius).node_count - 1,
            "a count": lambda n: cg.pagerank(path, max_iterations=n, tolerance=0.0).iterations,
            "another count": lambda n: cg.label_propagation(alternating, max_iterations=n).iterations,
            "a variable": lambda j: int(algorithms.LinearProgram(range(20)).cost(j)),
            "a sparse row": lambda j: next(
                iter(algorithms.LinearProgram([0] * 20, [({j: 1}, ">=", 0)]).constraint(0)[0])
            ),
            "a time": lambda start: cast(int, algorithms.earliest_arrival_times(path, "0", start)["0"]),
        }
        too_far = {
            "a count": (cg.InvalidValueError, " must lie in "),
            "another count": (cg.InvalidValueError, " must lie in "),
            "a sparse row": (cg.InvalidValueError, "^constraint 0: unknown variable index beyond 64 bits$"),
        }
        ints: list[Any] = [Index(2), shadowed, Class, Class(), own_int(6), Index(own_int(8)), Index(True)]
        ints += [cls() for cls in odd_classes(__index__=lambda self: 10)]
        if np is not None:
            ints.append(np.int64(9))

        boasting = type("Boasting", (type,), {"__dict__": property(lambda cls: {"__index__": None, "__float__": None})})
        empty = boasting("Empty", (), {})()

        class Refusing(Index):
            __index__ = None  # type: ignore[assignment]

        def once(error: Exception) -> Any:
            """An object whose method is gone when it has raised."""

            class Once:
                def __index__(self) -> int:
                    del type(self).__index__
                    raise error

            return Once()

        others: list[object] = [on_the_object, Proxy(), Index, "2", 2.0, object(), empty]
        for name, call in calls.items():
            for x in ints:
                # Python itself deprecates an ``__index__`` that returns a bool or another subclass.
                with self.subTest(name, x=type(x).__name__), warnings.catch_warnings():
                    warnings.simplefilter("ignore", DeprecationWarning)
                    self.assertEqual(call(x), operator.index(x))
            for x in others:
                if name == "a time" and type(x) is float:
                    continue
                if name in ("a variable", "a sparse row") and type(x) is str:
                    with self.subTest(name, x="str"), self.assertRaisesRegex(cg.InvalidValueError, "unknown variable"):
                        call(x)  # a name
                    continue
                with self.subTest(name, x=type(x).__name__):
                    self.assertRaises(TypeError, operator.index, x)
                    message = f" must be an int( or a (float|str))?, not {type(x).__name__}$"
                    with self.assertRaisesRegex(TypeError, message):
                        call(x)
            error, message = too_far.get(name, (cg.LimitExceededError, " must be in "))
            for value in (2**128, -(2**200), 10**5000):
                with self.subTest(name, bits=value.bit_length()), self.assertRaisesRegex(error, message):
                    call(Index(value))
            for wrong in ("2", 2.0, None):
                with self.subTest(name, returned=wrong):
                    with self.assertRaises(TypeError) as expected:
                        operator.index(Index(wrong))
                    with self.assertRaises(TypeError) as caught:
                        call(Index(wrong))
                    self.assertEqual(str(caught.exception), str(expected.exception))
            # Its own exceptions are about neither the type nor the range, whatever their class.
            for own in (LookupError("own"), ValueError("own"), OverflowError("own"), TypeError("own")):
                for x in (Index(own), once(own)):
                    with self.subTest(name, own=own, x=type(x).__name__), self.assertRaises(type(own)) as raised:
                        call(x)
                    self.assertIs(raised.exception, own)
                    self.assertEqual(raised.exception.args, ("own",))
            with self.subTest(name), self.assertRaises(TypeError) as expected:
                operator.index(cast(Any, Refusing(1)))
            with self.subTest(name), self.assertRaises(TypeError) as caught:
                call(Refusing(1))
            self.assertEqual(str(caught.exception), str(expected.exception))

    def test_objects_that_stand_for_a_float_are_read_as_python_reads_them(self) -> None:
        """``math.fsum`` is the oracle: ``__float__`` of the type, or else ``__index__``."""

        class Index:
            def __init__(self, value: Any) -> None:
                self.value = value

            def __index__(self) -> int:
                if isinstance(self.value, BaseException):
                    raise self.value
                return cast(int, self.value)

        class Float:
            def __init__(self, value: Any) -> None:
                self.value = value

            def __float__(self) -> float:
                if isinstance(self.value, BaseException):
                    raise self.value
                return cast(float, self.value)

            def __index__(self) -> int:
                raise AssertionError("__float__ comes first")

        class Rate(int):
            def __float__(self) -> float:
                return int(self) / 100

        class Bare:
            pass

        shadowed, on_the_object = Float(0.25), Bare()
        shadowed.__float__ = lambda: 7.0  # type: ignore[method-assign]
        on_the_object.__float__ = lambda: 3.0  # type: ignore[attr-defined]
        called: list[str] = []
        own_int, own_float = overriding(int, called, "__float__"), overriding(float, called)
        single = generators.path_graph(1)

        def read(x: Any) -> float:
            return algorithms.circular_layout(single, center=(x, 0.0))["0"][0]

        numbers: list[Any] = [Float(0.1), shadowed, Rate(3), Index(3), Index(own_int(4)), own_int(5), own_float(0.6)]
        numbers += [cls() for cls in odd_classes(__float__=lambda self: 0.7, __index__=lambda self: 7)]
        numbers += [cls() for cls in odd_classes(__index__=lambda self: 8)]
        numbers += [7, 0.1, -(10**300), 2**53 + 1, fractions.Fraction(1, 3), decimal.Decimal("0.1")]
        if np is not None:
            numbers += [np.float32(0.1), np.float64(0.1), np.int64(3), np.array(0.5)]
        for x in numbers:
            with self.subTest(x=type(x).__name__), warnings.catch_warnings():
                warnings.simplefilter("ignore", DeprecationWarning)  # an __index__ that returns a subclass
                self.assertEqual(read(x), math.fsum((x,)))
        self.assertEqual(called, [])
        for other in (on_the_object, Float, "2", 1j, None, [1.0], object()):
            message = f"^an item of center must be a number, not {type(other).__name__}$"
            with self.subTest(x=type(other).__name__), self.assertRaisesRegex(TypeError, message):
                read(other)
        for large in (10**400, -(10**400), own_int(10**400), Index(10**400), Index(-(10**5000))):
            message = "^an item of center must be in the range of a float$"
            with self.subTest(x=type(large).__name__), self.assertRaisesRegex(cg.LimitExceededError, message):
                read(large)
        s = cg.from_edges([("a", "b"), ("b", "b")])
        for cls in odd_classes(__float__=lambda self: 0.5, __index__=lambda self: 0):
            self.assertEqual(cg.pagerank(s, damping=cls()).scores, cg.pagerank(s, damping=0.5).scores)
        # What the type of the object says about it is not replaced.
        borrowed = type("Borrowed", (Index,), {"__float__": int.__float__})  # which only an int can call
        wrong: list[Any] = [Float("2"), Float(2), Float(None), Index("2"), Index(2.0), fractions.Fraction(10**400)]
        wrong.append(borrowed(1))
        for x in wrong:
            with self.subTest(x=type(x).__name__, value=type(getattr(x, "value", None)).__name__):
                with self.assertRaises((TypeError, OverflowError)) as expected:
                    math.fsum((x,))
                with self.assertRaises(type(expected.exception)) as caught:
                    read(x)
                self.assertEqual(str(caught.exception), str(expected.exception))
        for shape, got in ((1.0, "float"), ([1.0, 2.0], "list"), ((1.0,), "one of 1"), ((1, 2, 3), "one of 3")):
            message = f"^center must be a tuple of two numbers, not {got}$"
            with self.subTest(got), self.assertRaisesRegex(TypeError, message):
                algorithms.circular_layout(single, center=shape)  # type: ignore[arg-type]

    def test_the_annotation_says_which_objects_stand_for_a_number(self) -> None:
        """``SupportsIndex`` where ``__index__`` is asked, ``FloatInput`` where ``__float__`` is, too."""

        class Index:
            def __index__(self) -> int:
                return 1

        class Float:
            def __float__(self) -> float:
                return 0.5

        class Int:
            def __int__(self) -> int:
                return 1

        def outcome(run: Callable[[], object]) -> type:
            try:
                return type(run())
            except Exception as exc:
                return type(exc)

        stand_for: dict[str, dict[type, object]] = {
            "SupportsIndex": {Index: 1},
            "FloatInput": {Index: 1, Float: 0.5},
            "ExactNumber": {Index: 1},
            "int": {},
            "float": {Index: 1},  # of a bound in time, where an integer is possible as well
        }
        found: collections.Counter[tuple[str, type]] = collections.Counter()
        for call in calls():
            if call.owner in RESULTS or call.owner == "RemoteRepository":
                continue
            for (leaf, plain), kind in itertools.product(stand_for.items(), (Index, Float, Int)):
                right = self.wrong(leaf, [plain.get(kind)], call)
                for (parameter, run), (_, expected) in zip(self.wrong(leaf, [kind()], call), right, strict=True):
                    found[leaf, kind] += 1
                    with self.subTest(call.label, parameter=parameter.name, leaf=leaf, kind=kind.__name__):
                        if kind in plain:
                            self.assertEqual(outcome(run), outcome(expected))
                        else:
                            self.assertRaises(TypeError, run)
        # No public integer argument is restricted to plain ints any more.
        self.assertEqual(set(found), set(itertools.product(stand_for.keys() - {"int"}, (Index, Float, Int))))
        self.assertGreater(min(found["SupportsIndex", Index], 2 * found["FloatInput", Index]), 200)

    def test_exceptions_of_the_callers_code_come_through(self) -> None:
        """Whatever a method of an argument raises is what the caller gets, whatever its class: that a
        number is out of range or no number is for the package to say, not for the argument."""
        raised: list[Exception] = []
        found: collections.Counter[str] = collections.Counter()
        kinds: list[type[Exception]] = [LookupError, OverflowError, TypeError, ValueError]
        container = ("__getitem__", "__iter__", "__len__")
        for kind in kinds:

            def fail(*_: object, kind: type[Exception] = kind, **__: object) -> object:
                raised.append(kind("own"))
                raise raised[-1]

            def raising(*methods: str, base: type = object) -> Any:
                return type("Raising", (base,), dict.fromkeys(methods, fail))()

            def nameless(base: type, fail: Callable[..., object] = fail) -> Any:
                """Fails when an abstract class looks at it, as it does if a signal arrives just then."""
                methods = dict.fromkeys((*container, "items", "keys"), fail)
                return type("Nameless", (base,), {**methods, "__class__": property(fail)})()

            # Python itself replaces a TypeError of two methods: pathlib since 3.12, dict since 3.14.
            replaced = kind is TypeError
            arguments: dict[str, list[Any]] = {
                "SupportsIndex": [raising("__index__")],
                "FloatInput": [raising("__float__"), raising("__index__")],
                "ExactNumber": [type("Raising", (), {"numerator": property(fail)})()],
                "Mapping": [raising(*container, "items", "keys", base=Mapping), nameless(Mapping)],
                "Iterable": [raising("__iter__")],
                "Sequence": [raising(*container, base=Sequence), nameless(Sequence)],
                "Callable": [raising("__call__")],
                "Hashable": [] if replaced else [raising("__hash__")],
                "PathLike": [] if replaced else [raising("__fspath__")],
            }
            for call in calls():
                if call.owner in RESULTS:
                    continue
                for leaf, values in arguments.items():
                    for parameter, run in self.wrong(leaf, values, call):
                        raised.clear()
                        caught: Exception | None = None
                        try:
                            run()
                        except Exception as exc:
                            caught = exc
                        if raised:
                            found[leaf] += 1
                            with self.subTest(call.label, parameter=parameter.name, leaf=leaf, kind=kind):
                                self.assertIn(caught, raised)
        self.assertEqual(found.keys(), arguments.keys())
        self.assertGreater(found.total(), 1500)

    @unittest.skipIf(nx is None, "networkx is not installed")
    def test_exceptions_of_distances_come_through_the_backend(self) -> None:
        """NetworkX computes the answer itself if a backend raises NotImplementedError: nothing else may become one."""

        class OwnError(Exception):
            pass

        def standing_for(result: Callable[[], int]) -> Any:
            methods = {"__index__": lambda _: result(), "__lt__": lambda *_: False, "__gt__": lambda *_: False}
            return Integral.register(type("Distance", (), methods))()  # What is no Integral is refused before.

        graph = nx.DiGraph([("a", "b", {"weight": 5})])
        for error in (KeyboardInterrupt, OwnError, OverflowError, TypeError):

            def fail(error: type[BaseException] = error) -> int:
                raise error("own")

            for kind, g in {"DiGraph": graph, "Snapshot": cg.from_networkx(graph)}.items():
                distance = standing_for(fail)
                calls: dict[str, Callable[[], object]] = {
                    "cutoff": lambda g=g, d=distance: nx.single_source_dijkstra_path_length(
                        g, "a", cutoff=d, backend="chronograph"
                    ),
                    "heuristic": lambda g=g, d=distance: nx.astar_path(
                        g, "a", "b", heuristic=lambda *_: d, backend="chronograph"
                    ),
                }
                for name, call in calls.items():
                    with (
                        self.subTest(name, kind=kind, error=error.__name__),
                        self.assertRaisesRegex(error, "own"),
                    ):
                        call()
        snapshot = cg.from_networkx(graph)
        for limit, found in ((5, {"a": 0, "b": 5}), (4, {"a": 0})):
            cutoff = standing_for(lambda limit=limit: limit)
            self.assertEqual(nx.single_source_dijkstra_path_length(snapshot, "a", cutoff=cutoff), found)
        for beyond in (standing_for(lambda: 2**127), 2**127, decimal.Decimal(5)):
            with self.assertRaises(NotImplementedError):
                nx.single_source_dijkstra_path_length(snapshot, "a", cutoff=beyond)

    def test_a_container_may_make_its_values_in_one_object(self) -> None:
        """Whatever reads a mapping or a sequence converts each value before it asks for the next one.
        The oracle is the answer for a dict or a list that has them all."""
        s, u = cg.from_edges([("a", "b", 1), ("b", "c", 2), ("c", "a", 3)]), generators.path_graph(3)
        path = cg.from_edges([("a", "b"), ("b", "c")])
        multigraph = cg.from_edges([("a", "b", 1)], multigraph=True)
        lists = cg.datalog(cg.from_edges([("a", "b", 1, {"x": [1], "y": [2]})]), LISTS)

        def edited(start: cg.Snapshot, change: Callable[[cg.Graph], object]) -> list[object]:
            graph = start.branch()
            change(graph)
            after = graph.commit()
            return [
                after.nodes(data=True),
                after.parallel_edges(data=True) if after.multigraph else after.edges(data=True),
            ]

        def personalized(name: str) -> Callable[[Any], object]:
            return lambda x: algorithms.personalized_pagerank(path, **{name: x}, max_iter=2, tol=9)

        def settled(value: Any) -> object:
            sides = [s.branch(), s.branch()]
            for i, graph in enumerate(sides):
                graph.set_node_attr("a", "k", i)
            ours, theirs = (graph.commit() for graph in sides)
            return cg.merge(ours, theirs, resolve=lambda conflict: conflict.settle(value)).node_attrs("a")

        def jsonld(method: str, name: str) -> Callable[[Any], object]:
            context = '"@context":["urn:first","urn:second"],' if name == "contexts" else ""
            doc = "{" + context + '"@id":"urn:s","p":1,"q":2}'

            def read(value: Any) -> object:
                options: dict[str, Any] = {name: value}
                if method == "parse":
                    return rdf.quads(rdf.parse(doc, "jsonld", **options))
                if method == "parse_dataset":
                    return rdf.parse_dataset(doc, "jsonld", **options)
                if method == "canonicalize":
                    return rdf.canonicalize(doc, "jsonld", **options)
                if method == "jsonld_expand":
                    return rdf.jsonld_expand(doc, **options)
                if method == "jsonld_compact":
                    return rdf.jsonld_compact(doc, {}, **options)
                graph = cg.Graph(multigraph=True)
                getattr(rdf, method)(graph, doc, "jsonld", **options)
                return rdf.quads(graph.commit())

            return read

        def shapes(name: str) -> Callable[[Any], object]:
            context = '"@context":["urn:first","urn:second"],' if name == "contexts" else ""
            doc = "{" + context + '"@id":"urn:s","p":{"@id":"urn:c"},"q":{"@id":"urn:d"}}'

            def read(value: Any) -> object:
                made = shacl.Shapes(doc, "jsonld", **{name: value})
                return [
                    shacl.validator(rdf.parse(f"<urn:n> a <{kind}> .", "ttl"), made).results
                    for kind in ("urn:c", "urn:d")
                ]

            return read

        attrs = {"x": [1, {"y": [2], "z": [3]}, {"y": [4]}], "y": [[5], [6]], "z": {"x": [7], "y": [8]}}
        numbers = {"a": 1, "b": 3, "c": 7}
        definitions = {"p": {"@id": "urn:p"}, "q": {"@id": "urn:q"}}
        contexts = {
            "urn:first": {"@context": {"p": definitions["p"]}},
            "urn:second": {"@context": {"q": definitions["q"]}},
        }
        constraints = {"p": {"@id": f"{shacl.SH}targetClass"}, "q": {"@id": f"{shacl.SH}class"}}
        named = rdf.parse('<urn:s> <urn:p> "p"; <urn:q> "q" .', "ttl")
        cases: dict[tuple[str, str], tuple[Callable[[Any], object], Any]] = {
            ("rdf.serialize", "context"): (lambda x: rdf.serialize(named, "jsonld", context=x), definitions),
            ("rdf.serialize", "contexts"): (
                lambda x: rdf.serialize(named, "jsonld", context=list(contexts), contexts=x),
                contexts,
            ),
            **{
                (f"rdf.{method}", name): (jsonld(method, name), content)
                for method in (
                    *("parse", "parse_dataset", "canonicalize", "append_into", "load_into"),
                    *("jsonld_expand", "jsonld_compact"),
                )
                for name, content in (("contexts", contexts), ("expand_context", definitions))
            },
            ("rdf.jsonld_compact", "context"): (
                lambda x: rdf.jsonld_compact('{"@id":"urn:s","urn:p":1,"urn:q":2}', x),
                definitions,
            ),
            ("shacl.Shapes", "contexts"): (
                shapes("contexts"),
                {url: {"@context": {k: v}} for url, (k, v) in zip(contexts, constraints.items(), strict=True)},
            ),
            ("shacl.Shapes", "expand_context"): (shapes("expand_context"), constraints),
            ("Graph.add_node", "attrs"): (lambda x: edited(s, lambda g: g.add_node("n", x)), attrs),
            ("Graph.add_edge", "attrs"): (lambda x: edited(s, lambda g: g.add_edge("a", "c", 1, x)), attrs),
            ("Graph.set_node_attr", "value"): (lambda x: edited(s, lambda g: g.set_node_attr("a", "k", x)), attrs),
            ("Graph.set_edge_attr", "value"): (lambda x: edited(s, lambda g: g.set_edge_attr("a", "b", "k", x)), attrs),
            ("Graph.update_node_attrs", "attrs"): (lambda x: edited(s, lambda g: g.update_node_attrs("a", x)), attrs),
            ("Graph.update_edge_attrs", "attrs"): (
                lambda x: edited(s, lambda g: g.update_edge_attrs("a", "b", x)),
                attrs,
            ),
            ("Graph.set_node_attributes", "values"): (
                lambda x: edited(s, lambda g: g.set_node_attributes(x)),
                {"a": attrs, "b": {"x": [9]}},
            ),
            ("Graph.set_edge_attributes", "values"): (
                lambda x: edited(s, lambda g: g.set_edge_attributes(x)),
                {("a", "b"): attrs, ("b", "c"): {"x": [9]}},
            ),
            ("Graph.add_parallel_edge", "attrs"): (
                lambda x: edited(multigraph, lambda g: g.add_parallel_edge("a", "b", 1, x)),
                attrs,
            ),
            ("Graph.add_parallel_edges", "edges"): (
                lambda x: edited(multigraph, lambda g: g.add_parallel_edges([("a", "b", None, 1, x)])),
                attrs,
            ),
            ("Graph.set_parallel_edge", "attrs"): (
                lambda x: edited(multigraph, lambda g: g.set_parallel_edge("a", "b", "0", attrs=x)),
                attrs,
            ),
            ("Diff", "node_attr_changes"): (
                lambda x: cg.Diff(node_attr_changes=[("a", "k", x, x)]).node_attr_changes,
                attrs,
            ),
            ("Diff", "edge_attr_changes"): (
                lambda x: cg.Diff(edge_attr_changes=[("a", "b", "k", x, x)]).edge_attr_changes,
                attrs,
            ),
            ("from_edges", "edges"): (lambda x: cg.from_edges([("a", "b", 1, x)]).edges(data=True), attrs),
            ("local_index", "function"): (lambda x: cg.local_index(s, lambda *_: x).values(), attrs),
            ("query", "params"): (lambda x: cg.query(s, "RETURN $x, $y, $z", x).rows, attrs),
            ("explain", "params"): (
                lambda x: cg.explain(s, "UNWIND [1, 2, 7] AS n WITH n WHERE n IN $z.x RETURN $y, n", x, run=True),
                attrs,
            ),
            ("query_history", "params"): (lambda x: cg.query_history(s, "RETURN $x, $y, $z", x).spans, attrs),
            ("Conflict.settle", "value"): (settled, attrs),
            ("execute", "params"): (lambda x: cg.execute(s.branch(), "RETURN $x, $y, $z", x).rows, attrs),
            ("standing_query", "params"): (lambda x: cg.standing_query(s, "RETURN $x, $y, $z", x).params, attrs),
            ("Datalog.contains", "fact"): (lambda x: lists.contains("r", x), [[1], [2]]),
            ("Datalog.count", "pattern"): (lambda x: lists.count("r", x), [[1], [2]]),
            ("Datalog.explain", "fact"): (lambda x: lists.explain("r", x), [[1], [2]]),
            **{
                (f"algorithms.{f.__name__}", name): (call, content)
                for f in (algorithms.linear_program, algorithms.LinearProgram)
                for name, call, content in (
                    ("objective", lambda x, f=f: program_text(f(x)), {"x": 1, "y": 2}),
                    ("bounds", lambda x, f=f: program_text(f([1, 2], bounds=x)), {0: (1, 4), 1: (2, 5)}),
                )
            },
            ("Datalog.relation", "pattern"): (lambda x: lists.relation("r", x), [[1], [2]]),
            ("datalog_history", "pattern"): (
                lambda x: cg.datalog_history(lists.snapshot, LISTS, "r", x).spans,
                [[1], [2]],
            ),
            ("algorithms.LinearProgram", "constraints"): (
                lambda x: algorithms.LinearProgram([1, 1], [(x, "<=", 2)]).constraint(0),
                {0: 1, 1: 2},
            ),
            ("algorithms.LinearProgram.add_constraint", "coefficients"): (
                lambda x: (lp := algorithms.LinearProgram([1, 1])).constraint(lp.add_constraint(x, "<=", 2)),
                {0: 1, 1: 2},
            ),
            ("algorithms.linear_program", "constraints"): (
                lambda x: algorithms.linear_program([1, 1], [(x, "<=", 2)], maximize=True).objective,
                {0: 1, 1: 2},
            ),
            ("algorithms.linear_sum_assignment", "cost"): (algorithms.linear_sum_assignment, [[1, 2, 3], [3, 2, 0]]),
            ("algorithms.is_proper_coloring", "coloring"): (
                lambda x: algorithms.is_proper_coloring(u, x),
                {"0": 0, "1": 1, "2": 2},
            ),
            ("algorithms.max_weight_clique", "weights"): (
                lambda x: algorithms.max_weight_clique(u, x),
                {"0": 1, "1": 2, "2": 3},
            ),
            ("algorithms.min_cost_flow", "demand"): (
                lambda x: algorithms.min_cost_flow(s, x),
                {"a": -1, "b": 0, "c": 1},
            ),
            ("algorithms.min_cost_flow", "capacity"): (
                lambda x: algorithms.min_cost_flow(s, {"a": -1, "b": 1}, x),
                {("a", "b"): 1, ("b", "c"): 0},
            ),
            ("algorithms.multipartite_layout", "subset_key"): (
                lambda x: algorithms.multipartite_layout(u, x),
                {0: ["0"], 1: ["1", "2"]},
            ),
            ("algorithms.numeric_assortativity_coefficient", "values"): (
                lambda x: algorithms.numeric_assortativity_coefficient(s, x),
                numbers,
            ),
            **{
                ("algorithms.personalized_pagerank", name): (personalized(name), numbers)
                for name in ("personalization", "nstart", "dangling")
            },
            ("algorithms.sweep_cut", "scores"): (lambda x: algorithms.sweep_cut(u, x), {"0": 1, "1": 3, "2": 7}),
            ("algorithms.weisfeiler_lehman_graph_hash", "node_labels"): (
                lambda x: algorithms.weisfeiler_lehman_graph_hash(u, node_labels=x),
                {"0": 0, "1": 1, "2": 2},
            ),
            ("algorithms.weisfeiler_lehman_subgraph_hashes", "node_labels"): (
                lambda x: algorithms.weisfeiler_lehman_subgraph_hashes(u, node_labels=x),
                {"0": 0, "1": 1, "2": 2},
            ),
        }
        for (label, parameter), (call, content) in cases.items():
            made = reusing(content, numbers=label.startswith("algorithms."))
            with self.subTest(label, parameter=parameter):
                expected = call(content)
                self.assertEqual(call(made), expected)
                # What stands for the numbers and containers has changed by now, and nothing else has.
                self.assertEqual(call(content), expected)
        # The others hold nothing that can change: names, plain integers, and labels, which the results hold.
        there = {
            (call.label, parameter.name)
            for call in calls()
            for parameter in call.parameters
            if any(name in written_out(parameter.annotation) for name in ("Mapping[", "Sequence["))
        }
        fixed = {(f"rdf.{f}", "prefixes") for f in ("compact", "expand", "serialize")}
        fixed |= {(f"ontology.{f}", "alignment") for f in ("integrate", "repair")}
        fixed |= {("ontology.evaluate", "found"), ("ontology.evaluate", "reference")}
        fixed |= {
            ("sparql.Triples.serialize", "prefixes"),
            ("sparql.query", "params"),
            ("sparql.select", "params"),
            ("sparql.ask", "params"),
            ("sparql.construct", "params"),
            ("sparql.explain", "params"),
            ("sparql.query_history", "params"),
            ("sparql.standing_query", "params"),
            ("sparql.update", "params"),
        }
        fixed |= {("algorithms.relabel_nodes", "mapping"), ("shacl.Shapes", "imports")}
        fixed |= {("Repository.serve", "tokens")}
        fixed |= {
            (f"algorithms.{f}", "matching")
            for f in ("is_matching", "is_maximal_matching", "is_perfect_matching", "bipartite_vertex_cover")
        }
        fixed |= {
            (f"algorithms.{f}", "labels")
            for f in ("attribute_assortativity_coefficient", "harmonic_function", "local_and_global_consistency")
        }
        self.assertEqual({*cases}, there - fixed)

    def test_a_mapping_is_what_its_items_are(self) -> None:
        """Also a ``dict`` whose class overrides them, but not one of whose keys has the name of the method."""

        class Twice(dict[Any, Any]):
            def items(self) -> Any:
                return ((k, 2 * v) for k, v in super().items())

        class Open(dict[str, Any]):
            def __init__(self, **entries: Any) -> None:
                super().__init__(entries)
                self.__dict__ = self

        class Failing(collections.UserDict[Any, Any]):
            @property
            def items(self) -> Any:
                raise failure

        failure = AttributeError("not now")
        for read in (
            lambda: cg.Graph().add_node("a", Failing(x=1)),
            lambda: algorithms.LinearProgram([1], [(Failing({0: 1}), "<=", 2)]),
        ):
            with self.assertRaises(AttributeError) as caught:
                read()
            self.assertIs(caught.exception, failure)
        for given, expected in ((Twice(x=1, y=2.5), {"x": 2, "y": 5.0}), (Open(items=1, x=2), {"items": 1, "x": 2})):
            g = cg.Graph()
            g.add_node("a", given)
            g.add_node("b", {"list": [given]})
            self.assertEqual((g.node_attrs("a"), g.node_attrs("b")), (expected, {"list": [expected]}))
        renamed = type("Renamed", (dict,), {"items": lambda self: [("ex", "http://ex/")]})(other="http://other/")
        self.assertEqual(rdf.expand("ex:a", renamed), "http://ex/a")
        self.assertRaises(cg.InvalidValueError, rdf.expand, "other:a", renamed)
        program = algorithms.LinearProgram([1, 1], [(Twice({0: 1, 1: 2}), "<=", 2)], maximize=True)
        self.assertEqual(program.constraint(0)[0], {0: 2, 1: 4})
        self.assertEqual(program.solve().objective, 1)

    def test_a_subclass_of_int_or_float_stands_for_what_it_stores(self) -> None:
        """Nothing reads a number through a method that a subclass overrides, except ``__float__`` of an
        int where Python asks for it, too."""
        called: list[str] = []
        own_int, own_float = overriding(int, called, "__float__"), overriding(float, called)
        own_decimal = overriding(decimal.Decimal, called)
        any_numbers = [own_int(1), own_int(-(10**700)), own_float(0.5), own_decimal("0.5")]
        numbers: dict[str, list[object]] = {
            **{leaf: [own_int(1), own_int(2**64), own_int(-1), own_int(2**200)] for leaf in INTEGERS},
            **{leaf: [own_float(0.5), own_int(1), own_int(10**400)] for leaf in FLOATS},
            **{union: any_numbers for union in VALUES},
        }
        found: dict[str, int] = dict.fromkeys(numbers, 0)
        for call in calls():
            if call.owner in RESULTS:
                continue
            for leaf, values in numbers.items():
                for parameter, run in self.wrong(leaf, values, call):
                    found[leaf] += 1
                    called.clear()
                    with self.subTest(call.label, parameter=parameter.name), contextlib.suppress(Exception):
                        run()
                    with self.subTest(call.label, parameter=parameter.name):
                        self.assertEqual(called, [])
        self.assertEqual(found.pop("int"), 0)
        self.assertGreater(min(found.values()), 0, found)

        def outcome(call: Callable[[Any], object], x: object) -> object:
            try:
                return call(x)
            except cg.ChronographError as exc:
                return type(exc), str(exc)

        s, undirected = self.snapshot, cg.from_edges([("a", "b", 1)], directed=False)
        rules = cg.datalog(cg.from_edges([("a", "b", 2)]), "r(W) :- edge(X, Y, W).")
        readers: dict[str, Callable[[Any], object]] = {
            "weight": lambda x: cg.from_edges([("a", "b", x)]).weight("a", "b"),
            "clique weight": lambda x: algorithms.max_weight_clique(undirected, {"a": x, "b": 1}),
            "heuristic": lambda x: algorithms.astar_path_length(s, "a", "b", lambda *_: x),
            "demand": lambda x: algorithms.min_cost_flow(s, {"a": -1, "b": x}),
            "cutoff": lambda x: algorithms.single_source_shortest_path_length(s, "a", cutoff=x),
            "fact": lambda x: rules.contains("r", (x,)),
            "objective": lambda x: algorithms.linear_program([x], bounds=(1, 1)).objective,
            "variable": lambda x: algorithms.linear_program([1, 2, 3], [({x: 1}, ">=", 1)]).objective,
            "attribute": lambda x: cg.from_edges([("a", "b", 1, {"k": x})]).edge_attr("a", "b", "k"),
        }
        for name, read in readers.items():
            for number in (0, 1, 2, -1, 2**63, 2**64 - 1, 2**64, -(2**63) - 1, 2**127, 2**128 - 1, 2**128, -(2**200)):
                with self.subTest(name, number=number):
                    self.assertEqual(outcome(read, own_int(number)), outcome(read, number))
        self.assertEqual(called, [])

    def test_a_subclass_of_str_stands_for_its_characters(self) -> None:
        """No text is read, compared or looked up by a method of its class, nor given back. ``rdflib``, for
        example, has classes for IRIs and variables that are not equal to a ``str``."""
        called: list[str] = []
        self.own = own = noting(called)
        found = set()
        for text in ("a", "http://ex/a"):
            with mock.patch.dict(SIMPLE, str=text):
                for call in calls():
                    if call.owner in RESULTS or call.owner == "RemoteRepository":
                        continue
                    for parameter, run in self.wrong("str", [own], call):
                        if parameter.name in ("path", "host"):  # Python reads the one, the network the other
                            continue
                        found.add((call.label, parameter.name))
                        called.clear()
                        result: object
                        try:
                            result = run()
                        except Exception as exc:
                            result = exc
                        with self.subTest(call.label, parameter=parameter.name, text=text):
                            self.assertEqual(called, [])
                            self.assertFalse(any(isinstance(part, own) for part in parts(result)), result)
        self.assertGreater(len(found), 400)

    def test_a_name_finds_what_its_characters_name(self) -> None:
        """The oracle is the plain text, for classes of texts with rules of their own: letters of either case
        are equal, or only texts of the same class are, or the text is a constant with another ``str()``."""

        class Folded(str):
            def __eq__(self, other: object) -> bool:
                return isinstance(other, str) and self.casefold() == other.casefold()

            def __hash__(self) -> int:
                return hash(self.casefold())

        class Identifier(str):
            def __eq__(self, other: object) -> bool:
                return type(other) is Identifier and str.__eq__(self, other)

            def __hash__(self) -> int:
                return ~str.__hash__(self)

        def constant(text: str) -> str:
            return cast(str, cast(Any, enum.Enum("Constant", {"MEMBER": text}, type=str)).MEMBER)

        kinds: list[Callable[[str], str]] = [Folded, Identifier, constant]
        if rdflib is not None:
            kinds += [rdflib.URIRef, rdflib.Variable]
        s, returning = cg.from_edges([("a", "A"), ("A", "A")]), "RETURN 1 AS a, 2 AS A"
        zoo = rdf.parse("<http://ex/a> <http://ex/p> <http://ex/A> .", "ntriples")
        select, construct = "SELECT (1 AS ?a) (2 AS ?A) {}", "CONSTRUCT WHERE { ?s ?p ?o }"
        triples = sparql.query(zoo, construct)
        assert isinstance(triples, sparql.Triples)
        readers: dict[str, Callable[[str], object]] = {
            "a score": lambda x: cg.pagerank(s).score(x),
            "a column": lambda x: cg.query(s, returning).column(x),
            "a column of a statement": lambda x: cg.execute(s.branch(), returning).column(x),
            "a column of a standing query": lambda x: cg.standing_query(s, returning).result.column(x),
            "a variable": lambda x: cast(Any, sparql.query(zoo, select)).column(x),
            "a predicate": rdf.edge_key,
            "a graph": lambda x: rdf.edge_key("http://ex/p", x),
            "a term": rdf.term,
            "an entity": lambda x: ontology.Correspondence(x, "http://ex/b").triple(),
            "a relation": lambda x: ontology.Correspondence("http://ex/a", "http://ex/b", cast(Any, x)).triple(),
            "a kind": lambda x: ontology.Correspondence("http://ex/a", "http://ex/b", kind=cast(Any, x)).triple(),
            "a vocabulary": lambda x: ontology.Correspondence("http://ex/a", "http://ex/b").triple(cast(Any, x)),
            "a format": triples.serialize,
            "a predicate to write": lambda x: sparql.Triples((rdf.Triple("_:b", x, x),)).serialize("nt"),
            "a node": s.neighbors,
        }

        def outcome(call: Callable[[Any], object], *args: Any) -> tuple[object, ...]:
            try:
                result = call(*args)
            except Exception as exc:
                return type(exc), exc.args, str(exc)
            return result, repr(result)

        texts = ["a", "A", "b", "http://ex/a", "http://ex/A", "=", "class", "CLASS", "skos", "SKOS", "nt", "NT"]
        for name, read in readers.items():
            self.assertGreater(len({outcome(read, text)[-1] for text in texts}), 1, name)
            for text, kind in itertools.product(texts, kinds):
                with self.subTest(name, text=text, kind=getattr(kind, "__name__", kind)):
                    self.assertEqual(outcome(read, kind(text)), outcome(read, text))

        class Pairs(Mapping[Any, Any]):
            """A mapping that has its keys apart, whatever their class says about them."""

            def __init__(self, *pairs: tuple[Any, Any]) -> None:
                self.pairs = pairs

            def __len__(self) -> int:
                return len(self.pairs)

            def __iter__(self) -> Iterator[Any]:
                return (key for key, _ in self.pairs)

            def __getitem__(self, key: Any) -> Any:
                for own, value in self.pairs:
                    if own is key:
                        return value
                raise KeyError(key)

        def imported(data: Mapping[Any, Any]) -> object:
            graph = nx.DiGraph([("a", "b")])
            graph._adj["a"]["b"] = data
            return cg.from_networkx(graph, attributes=True).edges(data=True)

        def edited(data: Mapping[Any, Any]) -> object:
            graph = cg.from_edges([], nodes=["a", "b"]).branch()
            graph.add_edge("a", "b", 1, data)
            return graph.commit().edges(data=True)

        def updated(data: Mapping[Any, Any]) -> object:
            graph = cg.Graph(multigraph=True)
            sparql.update(graph, "INSERT DATA { <http://ex/s> <http://ex/p> ?a, ?A }", data)
            return rdf.serialize(graph.commit())

        iris = {"a": "http://ex/1#", "A": "http://ex/2#", "RDF": "http://ex/3#"}
        mappings: list[tuple[str, Callable[[Any], object], dict[str, Any]]] = [
            ("expand a", lambda x: rdf.expand("a:x", x), iris),
            ("expand rdf", lambda x: rdf.expand("rdf:type", x), iris),
            ("compact", lambda x: [rdf.compact(iri + "x", x) for iri in iris.values()], iris),
            ("serialize", lambda x: rdf.serialize(zoo, prefixes=x), {"a": "http://ex/", "A": "http://ex/A"}),
            ("query", lambda x: list(cast(Any, sparql.query(zoo, "SELECT ?a ?A {}", x))), {"a": 1, "A": 2}),
            ("standing", lambda x: sparql.standing_query(zoo, "SELECT ?a ?A {}", x).result, {"a": 1, "A": 2}),
            ("history", lambda x: sparql.query_history(zoo, "SELECT ?a ?A {}", x).spans, {"a": 1, "A": 2}),
            ("update", updated, {"a": 1, "A": 2}),
            ("add_edge", edited, {"k": 1, "K": {"k": 1, "K": 2}}),
            ("from_edges", lambda x: cg.from_edges([("a", "b", 1, x)]).edges(data=True), {"k": 1, "K": 2}),
            ("within", lambda x: cg.from_edges([("a", "b", 1, {"x": [x]})]).edges(data=True), {"k": 1, "K": 2}),
        ]
        if nx is not None:
            mappings.append(("from_networkx", imported, {"k": 1, "K": 2}))
        for name, read, content in mappings:
            for kind in kinds:
                with self.subTest(name, kind=getattr(kind, "__name__", kind)):
                    self.assertEqual(read(Pairs(*((kind(k), v) for k, v in content.items()))), read(content))
        # A name that comes twice is no less an error than in a direct edit.
        twice = Pairs((Folded("k"), 1), ("k", 2), (Folded("k"), 3))
        for name, read, _ in mappings:
            if name in ("add_edge", "from_edges", "from_networkx"):
                with self.subTest(name), self.assertRaises(cg.DuplicateAttributeError):
                    read(twice)
        with self.assertRaisesRegex(cg.InvalidValueError, "is bound twice"):
            sparql.query(zoo, "ASK {}", twice)
        if nx is not None:
            # One that is only called equal to the name of the weight is another attribute.
            found = imported(Pairs((Folded("WEIGHT"), 9), ("weight", 2), ("tag", "ok")))
            self.assertEqual(found, [("a", "b", 2, {"WEIGHT": 9, "tag": "ok"})])
            inner = type("Own", (dict,), {"items": lambda self: Pairs((Folded("a"), 1), (Folded("A"), 2)).items()})()
            self.assertEqual(imported({"m": inner}), [("a", "b", 1, {"m": {"a": 1, "A": 2}})])
        # The names of a result can come from elsewhere, too.
        for kind in kinds:
            result = sparql.Solutions((kind("a"), kind("A")), (("http://ex/1", "http://ex/2"),))
            with self.subTest("elsewhere", kind=getattr(kind, "__name__", kind)):
                self.assertEqual([dict(row.items()) for row in result], [{"a": "http://ex/1", "A": "http://ex/2"}])
                self.assertEqual((result.column("a"), result.column("A")), (["http://ex/1"], ["http://ex/2"]))
                ranks = cg.PageRankResult({kind("A"): 1.0}, 1, True)
                self.assertEqual((ranks.score("A"), ranks.score(kind("A")), ranks.scores), (1.0, 1.0, {"A": 1.0}))
                for other in ("a", kind("a")):
                    self.assertRaises(cg.NodeNotFoundError, ranks.score, other)
        with self.assertRaisesRegex(cg.InvalidValueError, "the same ID"):
            cg.PageRankResult(cast(Any, Pairs((Folded("a"), 1.0), ("a", 0.0))), 1, True)

    def test_numbers_at_the_limits_are_taken(self) -> None:
        s = self.snapshot
        for timestamp in (-(2**63), 2**63 - 1):
            self.assertEqual(s.branch().commit(timestamp=timestamp).timestamp, timestamp)
        largest = 2**64 - 1
        self.assertEqual(generators.random_labeled_tree(3, seed=largest).edge_count, 2)
        self.assertEqual(cg.datalog(s, "r(X) :- node(X).", max_facts=largest, max_work=largest).count("r"), 2)
        self.assertEqual(algorithms.single_source_shortest_path_length(s, "a", cutoff=2**128 - 1), {"a": 0, "b": 1})
        self.assertEqual(algorithms.ego_graph(s, "a", radius=2**128 - 1).node_count, 2)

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


def program_text(made: algorithms.LinearProgram | algorithms.LinearProgramResult) -> object:
    """What tells two programs apart, or what their results have."""
    if isinstance(made, algorithms.LinearProgramResult):
        return made.x, made.by_name()
    variables = range(made.variable_count)
    return [(made.cost(j), made.bounds(j), made.is_integer(j)) for j in variables], made.variable_names


LISTS = 'r(X, Y) :- eattr(U, V, "x", X), eattr(U, V, "y", Y).'
"""A Datalog program whose facts hold the lists of a snapshot."""
RESULTS = {"ExecuteResult", "RepositoryServer"}
"""The classes that the sweeps leave out: a QueryResult, and a server that would have to run."""
SIGNED = {("", name) for name in ("timestamp", "start", "end", "demand", "subset_key")}
"""The integer parameters that take negative values."""
WIDE = {
    *(("", name) for name in ("capacity", "demand", "cutoff")),
    *(("ego_graph", "radius"), ("power", "k")),
}
"""The integer parameters of 128 bits, by function (or ``""``) and name."""
UNBOUNDED = {("circulant_graph", "offsets")}
"""The integer parameters that take every int."""
DOCUMENTED: dict[tuple[str, str], tuple[type[Exception], bool]] = {
    **{("", w): (cg.InvalidWeightError, False) for w in ("weight", "default_weight", "weights", "weight_changes")},
    **{("", w): (cg.InvalidWeightError, False) for w in ("edges", "added_edges", "removed_edges")},
    **{(f, "max_iterations"): (cg.InvalidValueError, True) for f in ("pagerank", "label_propagation")},
    ("havel_hakimi_graph", "degree_sequence"): (cg.InvalidValueError, True),
    # The index of a variable.
    **{
        (f, name): (cg.InvalidValueError, True)
        for f in ("linear_program", "LinearProgram")
        for name in ("constraints", "integers")
    },
    ("add_constraint", "coefficients"): (cg.InvalidValueError, True),
    ("linear_program", "bounds"): (cg.InvalidValueError, True),
    ("LinearProgram", "bounds"): (cg.InvalidValueError, True),
}
"""Other errors that the documentation names for integers out of range, and whether they stand for
too large values too or for negative ones only."""
NAMED = {
    *((f, name) for f in ("linear_program", "LinearProgram") for name in ("constraints", "bounds", "integers")),
    *(("add_constraint", "coefficients"), ("constraint", "constraint"), ("set_rhs", "constraint")),
    *((f, "variable") for f in ("cost", "bounds", "is_integer", "set_cost", "set_bounds", "set_integer", "cost_range")),
    ("rhs_range", "constraint"),
}
"""The parameters with a position or a name, by function and name: a str there is a name that nothing has, and
an int a position."""
REFUSED_FIRST = {
    *((f, name) for f in ("rdf.canonicalize", "shacl.Shapes") for name in ("format", "base")),  # with a snapshot
    *(("rdf.literal", name) for name in ("datatype", "language")),  # with a value that is no str
    ("rdf.edge_key", "graph"),  # with a predicate that is no IRI
}
"""The parameters that do not go with the other arguments of the sweeps, which is said first."""
INTEGERS, FLOATS = ("SupportsIndex", "int"), ("FloatInput", "float")
"""The annotations of numbers: of all that can stand for one, and of plain ones."""
BOUNDS = {"_Layer": "SupportsIndex", "_Index": "SupportsIndex"}
"""The type variables that stand for a number, and what it has to be."""
VALUES = {"AttrInput", "ExactNumber", "Param", "NativeValue"}
"""The unions that stand for a value of the user's: every int is one."""
SIMPLE: dict[str, Any] = {
    "_D": "a",
    "_L": "a",
    "Buffer": b"a",
    "str": "a",
    "int": 1,
    "SupportsIndex": 1,
    "float": 0.5,
    "FloatInput": 0.5,
    "bool": False,
    "bytes": b"a",
    "object": "a",
    "Any": "a",
    "ArrowStream": pa and pa.table({"source": ["a"], "target": ["b"], "id": ["a"]}),
    "Hashable": "a",
    "Decimal": decimal.Decimal(1),
    "date": datetime.date(2026, 1, 1),
    "datetime": datetime.datetime(2026, 1, 1),
}

if __name__ == "__main__":
    unittest.main()
