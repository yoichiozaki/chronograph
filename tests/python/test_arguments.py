"""How the public functions, methods and constructors treat an argument of the wrong type, with a
TypeError, or a number out of range, with a LimitExceededError or the error that the documentation
names, and never with another exception or an answer.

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
from typing import Any, Literal, cast

import chronograph as cg
from chronograph import algorithms, generators, ontology, rdf, shacl, sparql
from test_api_reference import generator

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None
try:
    import pyarrow as pa
except ImportError:  # pragma: no cover - depends on the environment
    pa = None
try:
    import rdflib
except ImportError:  # pragma: no cover - requirements-test.txt installs rdflib
    rdflib = None  # type: ignore[assignment]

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
            "QueryResult": cg.query(s, "MATCH (n) RETURN n"),
            "PageRankResult": cg.pagerank(s),
            "LabelPropagationResult": cg.label_propagation(s),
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
            "LinearProgram": algorithms.LinearProgram([1, 1], [([1, 1], ">=", 1)]),
            "LinearProgramBasis": algorithms.LinearProgramBasis("B", ""),
        }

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
        elif ast.unparse(node) in ("list[str | int]", "list[str | int | Mapping[str, AttrInput] | None]"):
            return  # an edge as a list, which a tuple stands for as well
        elif name in ("Iterable", "Sequence", "list", "tuple", "Iterator"):
            yield from ([item] for item in self.values(items[0], leaf, wrong))
        elif ast.unparse(node.value) == "nx.Graph":
            if not leaf:
                yield nx.Graph([("a", "b")])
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
            chosen = value if p is replaced else self.argument(p)
            source = chosen if p.name == "source" else source
            if p.kind != "keyword" and p.required:
                positional.append(chosen)
            else:
                keywords[p.name] = chosen
        owner = module(call.module) if call.owner is None else self.objects[call.owner]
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
        """Every ``int`` parameter, also inside containers: a value that the native type cannot hold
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
                for value in too_large + too_small:
                    for _, run in self.wrong("int", [value], call, parameter):
                        found.add(place)
                        error = expected if expected and (value < 0 or expected[1]) else (cg.LimitExceededError, True)
                        with self.subTest(call.label, parameter=parameter.name, bits=value.bit_length()):
                            with self.assertRaises(cg.ChronographError) as caught:
                                run()
                            self.assertIs(type(caught.exception), error[0])
                            if error[0] is cg.LimitExceededError and not parameter.name.endswith("edges"):
                                self.assertRegex(str(caught.exception), " must be (in|at most) ")
                for wrong in (True, "1", 1.0, None, (1,)):
                    if wrong is None and "None" in ast.unparse(parameter.annotation):
                        continue
                    if type(wrong) is float and "Time" in ast.unparse(parameter.annotation):
                        continue
                    for _, run in self.wrong("int", [wrong], call, parameter):
                        with (
                            self.subTest(call.label, parameter=parameter.name, wrong=wrong),
                            self.assertRaises(TypeError),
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
            for value in (10**400, -(10**400), 10**5000):
                for parameter, run in self.wrong("float", [value], call):
                    found.add((call.label, parameter.name))
                    limit = self.assertRaisesRegex(cg.LimitExceededError, " must be in ")
                    with self.subTest(call.label, parameter=parameter.name, bits=value.bit_length()), limit:
                        run()
            for wrong in (True, "1", None, (1.0,)):
                for parameter, run in self.wrong("float", [wrong], call):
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
                            error = cg.InvalidValueError if place in REFUSED_FIRST else TypeError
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

    def test_objects_that_stand_for_an_int_are_read_as_one(self) -> None:
        class Index:
            def __init__(self, value: Any) -> None:
                self.value = value

            def __index__(self) -> int:
                if isinstance(self.value, Exception):
                    raise self.value
                return cast(int, self.value)

        calls: list[Callable[[Any], cg.Snapshot]] = [
            generators.path_graph,  # 64 bits
            lambda radius: algorithms.ego_graph(self.snapshot, "a", radius=radius),  # 128 bits
        ]
        for i, call in enumerate(calls):
            self.assertEqual(call(Index(2)).node_count, 2)
            for value in (-1, 2**128, -(2**200)):
                limit = self.assertRaisesRegex(cg.LimitExceededError, " must be in 0")
                with self.subTest(call=i, bits=value.bit_length()), limit:
                    call(Index(value))
            for wrong in ("2", 2.0, None, TypeError("an array of two")):
                with (
                    self.subTest(call=i, wrong=wrong),
                    self.assertRaisesRegex(TypeError, " must be an int, not Index$"),
                ):
                    call(Index(wrong))
            # Its own exceptions are not about the range, whatever their class.
            for own in (LookupError("own"), ValueError("own"), OverflowError("own")):
                with self.subTest(call=i, own=own), self.assertRaises(type(own)) as caught:
                    call(Index(own))
                self.assertIs(caught.exception, own)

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


RESULTS = {"ExecuteResult", "RepositoryServer"}
"""The classes that the sweeps leave out: a QueryResult, and a server that would have to run."""
SIGNED = {("", name) for name in ("timestamp", "start", "end", "demand", "subset_key")}
"""The integer parameters that take negative values."""
WIDE = {
    *(("", name) for name in ("capacity", "demand", "cutoff")),
    *(("ego_graph", "radius"), ("power", "k")),
}
"""The integer parameters of 128 bits, by function (or ``""``) and name."""
DOCUMENTED: dict[tuple[str, str], tuple[type[Exception], bool]] = {
    **{("", w): (cg.InvalidWeightError, False) for w in ("weight", "default_weight", "weights", "weight_changes")},
    **{("", w): (cg.InvalidWeightError, False) for w in ("edges", "added_edges", "removed_edges")},
    **{(f, "max_iterations"): (cg.InvalidValueError, True) for f in ("pagerank", "label_propagation")},
    ("havel_hakimi_graph", "degree_sequence"): (cg.InvalidValueError, True),
    # The index of a variable.
    **{(f, "constraints"): (cg.InvalidValueError, True) for f in ("linear_program", "LinearProgram")},
    ("add_constraint", "coefficients"): (cg.InvalidValueError, True),
}
"""Other errors that the documentation names for integers out of range, and whether they stand for
too large values too or for negative ones only."""
REFUSED_FIRST = {
    *((f, name) for f in ("rdf.canonicalize", "shacl.Shapes") for name in ("format", "base")),  # with a snapshot
    *(("rdf.literal", name) for name in ("datatype", "language")),  # with a value that is no str
    ("rdf.edge_key", "graph"),  # with a predicate that is no IRI
}
"""The parameters that do not go with the other arguments of the sweeps, which is said first."""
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
    "ArrowStream": pa and pa.table({"source": ["a"], "target": ["b"], "id": ["a"]}),
    "Hashable": "a",
    "Decimal": decimal.Decimal(1),
    "date": datetime.date(2026, 1, 1),
    "datetime": datetime.datetime(2026, 1, 1),
}

if __name__ == "__main__":
    unittest.main()
