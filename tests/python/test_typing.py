"""The public names for annotations (``chronograph.typing``) against what the library returns and accepts:
stubtest compares signatures, not the keys of a dict or the values of a literal."""

from __future__ import annotations

import ast
import subprocess
import sys
import types
import typing
import unittest
from collections.abc import Callable
from decimal import Decimal
from fractions import Fraction
from pathlib import Path
from typing import Any

import chronograph as cg
from chronograph import algorithms as alg
from chronograph import generators, ontology, rdf, shacl, sparql
from chronograph import typing as names


def fits(value: object, expected: object) -> bool:
    """Whether ``value`` has the type ``expected``: a class, a union or a literal type (a container is
    not looked into)."""
    origin = typing.get_origin(expected)
    if origin is typing.Literal:
        return value in typing.get_args(expected)
    if origin in (types.UnionType, typing.Union):
        return any(fits(value, one) for one in typing.get_args(expected))
    return type(value) is (origin or expected)


class Index:
    """Stands for an int, as the integers of NumPy do, without being one."""

    def __init__(self, value: int) -> None:
        self.value = value

    def __index__(self) -> int:
        return self.value


class Rate:
    """Stands for a float only."""

    def __float__(self) -> float:
        return 0.5


class Rounded:
    """Can become an int, but does not stand for one."""

    def __int__(self) -> int:
        return 1


class Types(unittest.TestCase):
    def check(self, value: object, expected: type) -> None:
        assert isinstance(value, dict)
        described = typing.get_type_hints(expected)
        self.assertEqual(set(value), set(described))
        for key, one in value.items():
            self.assertTrue(fits(one, described[key]), f"{key}: {one!r} is not of type {described[key]}")

    def test_the_stats_have_the_keys_and_types_of_their_dicts(self) -> None:
        # The stubs name the dict of every native class that has `stats`; here is a way to each class.
        assert cg.__file__ is not None
        stub = ast.parse((Path(cg.__file__).parent / "_native.pyi").read_text(encoding="utf-8"))
        described = {
            node.name: ast.unparse(member.returns)
            for node in stub.body
            if isinstance(node, ast.ClassDef) and not node.name.startswith("_")
            for member in node.body
            if isinstance(member, ast.FunctionDef) and member.name == "stats" and member.returns is not None
        }
        base = cg.from_edges([("a", "b", 2), ("b", "c", 1), ("a", "c", 4)], directed=True)
        roads = cg.from_edges([("a", "b", 2), ("b", "c", 1), ("a", "c", 4)], directed=False)
        ways: dict[str, tuple[cg.Snapshot, Callable[[cg.Snapshot], Any]]] = {
            "Paths": (base, lambda s: cg.sssp(s, "a")),
            "Components": (roads, cg.connectivity),
            "StrongComponents": (base, cg.strong_components),
            "Triangles": (roads, cg.triangles),
            "CoreNumbers": (roads, cg.core_numbers),
            "MaxFlow": (base, lambda s: cg.max_flow(s, "a", "c")),
            "SpanningForest": (roads, cg.spanning_forest),
            "Dominators": (base, lambda s: cg.dominators(s, "a")),
            "PageRankIndex": (base, cg.pagerank_index),
            "LocalIndex": (base, lambda s: cg.local_index(s, lambda version, node: len(version.neighbors(node)))),
            "Datalog": (base, lambda s: cg.datalog(s, "next(X, Y) :- edge(X, Y, _).")),
            "LinearProgramResult": (base, lambda s: alg.linear_program([1], [([1], "<=", 4)], maximize=True)),
            "MulticommodityFlowResult": (base, lambda s: alg.multicommodity_flow(s, [("a", "c", 3)])),
        }
        self.assertEqual(set(ways), set(described))
        for name, (version, build) in ways.items():
            with self.subTest(name):
                made = build(version)
                expected = getattr(names, described[name])
                self.check(made.stats, expected)
                if not hasattr(made, "at"):
                    continue
                self.assertEqual(made.stats["mode"], "build")
                work = version.branch()
                work.add_node("d")
                work.add_edge("c", "d", 1)
                moved = made.at(work.commit("another road"))
                self.check(moved.stats, expected)
                self.assertIn(moved.stats["mode"], ("incremental", "rebuild"))

        program = cg.datalog(base, "next(X, Y) :- edge(X, Y, _).\nway(X, Z) :- next(X, Y), next(Y, Z).\nstart(1).")
        for relation, fact in (("way", ("a", "c")), ("start", (1,))):
            for step in program.explain(relation, fact) or []:
                self.check(step, names.DatalogStep)
        self.check(cg.standing_query(base, "MATCH (n) RETURN n").stats, names.StandingStats)
        self.check(sparql.standing_query(rdf.parse("", "nt"), "ASK {}").stats, names.StandingSparqlStats)
        self.check(shacl.validator(rdf.parse("", "nt"), shacl.Shapes("")).stats, names.ShaclStats)
        self.check(ontology.reasoner(rdf.parse("", "turtle")).stats, names.DatalogStats)

    def test_every_literal_is_accepted_and_no_other_text(self) -> None:
        s = cg.from_edges([("a", "b", 2), ("b", "c", 1), ("c", "a", 4), ("a", "d", 1), ("d", "b", 1)], directed=False)
        d = cg.from_edges([("a", "b", 2), ("b", "c", 1), ("a", "c", 4), ("c", "d", 1)], directed=True)
        uses: dict[str, Callable[[Any], object]] = {
            "Policy": lambda x: cg.sssp(s, "a", policy=x),
            "Direction": lambda x: cg.sssp(d, "a", direction=x),
            "DegreeKind": lambda x: alg.average_neighbor_degree(d, source=x),
            "ColoringStrategy": lambda x: alg.greedy_color(s, x),
            "Times": lambda x: cg.rebase(s, s, times=x),
            "TspMethod": lambda x: alg.traveling_salesman_problem(s, method=x),
            "RelationKind": lambda x: alg.linear_program([1], [([1], x, 4)], bounds=(0, 9)),
            "FlowObjectiveKind": lambda x: alg.multicommodity_flow(d, [("a", "c", 1)], objective=x),
        }
        literals = {n for n in names.__all__ if typing.get_origin(getattr(names, n)) is typing.Literal}
        self.assertEqual(literals - {"Mode"}, set(uses))
        for name, use in uses.items():
            for value in typing.get_args(getattr(names, name)):
                with self.subTest(name, value=value):
                    use(value)
            with self.subTest(name), self.assertRaises(cg.InvalidValueError):
                use("another")

    def test_what_stands_for_a_number_has_a_type_that_says_so(self) -> None:
        """``mypy --strict`` reads this test, too: it accepts every call but those with a comment, where it
        finds an error like the one at run time, or it would say that the comment is of no use."""
        s = cg.from_edges([("a", "b", 1, {"time": 2})])
        zero, one, half, rounded = Index(0), Index(1), Rate(), Rounded()

        program = alg.LinearProgram([2, 0], [({zero: 1}, "<=", 1), ([one, 0], ">=", 0)], bounds=(zero, one))
        rows: dict[Index, Fraction] = {one: Fraction(1, 2)}
        plain: dict[int, int] = {0: 1}
        program.add_constraint(rows, "<=", one)
        program.add_constraint(plain, "<=", one)
        program.set_cost(zero, 3)
        program.set_bounds(zero, 0, one)
        program.set_rhs(one, 0)
        cost: Fraction = program.cost(zero)
        row: tuple[dict[int, Fraction], str, Fraction] = program.constraint(Index(2))
        self.assertEqual((cost, row), (3, ({1: Fraction(1, 2)}, "<=", 1)))
        self.assertEqual(alg.linear_program([1, one], [(rows, "<=", 1)], bounds=(0, 1), maximize=True).objective, 2)

        times: dict[str, int | float] = alg.earliest_arrival_times(s, "a", zero, end=2.5)
        self.assertEqual(times, {"a": 0, "b": 2})

        def estimate(u: str, v: str) -> Index:
            return zero

        length: int | None = alg.astar_path_length(s, "a", "b", estimate)
        self.assertEqual((length, alg.astar_path(s, "a", "b", lambda u, v: zero)), (1, ["a", "b"]))

        layers: dict[Index, list[str]] = {zero: ["a"], one: ["b"]}
        self.assertEqual(alg.multipartite_layout(s, layers), alg.multipartite_layout(s, {0: ["a"], 1: ["b"]}))
        self.assertEqual(alg.min_cost_flow(s, {"a": Index(-1), "b": 1}, {("a", "b"): one})[0], 1)
        self.assertEqual(generators.stochastic_block_model([one, 1], [[half, 1], (one, 0.0)], seed=zero).edge_count, 1)
        self.assertEqual(generators.complete_multipartite_graph(one, 1).edge_count, 1)
        for damping in (half, one, 0.5, Fraction(1, 2), Decimal("0.5")):
            self.assertEqual(cg.pagerank(s, damping=damping, max_iterations=one).iterations, 1)
        self.assertEqual(s.branch().commit(timestamp=one).timestamp, 1)

        refused: list[Callable[[], object]] = [
            lambda: program.cost(rounded),  # type: ignore[arg-type]
            lambda: program.set_cost(half, 1),  # type: ignore[arg-type]
            lambda: program.add_constraint({rounded: 1}, "<=", 1),  # type: ignore[arg-type]
            lambda: program.set_cost(0, rounded),  # type: ignore[arg-type]
            lambda: alg.earliest_arrival_times(s, "a", half),  # type: ignore[arg-type]
            lambda: alg.astar_path_length(s, "a", "b", lambda u, v: rounded),  # type: ignore[arg-type, return-value]
            lambda: alg.multipartite_layout(s, {rounded: ["a", "b"]}),  # type: ignore[type-var]
            lambda: cg.pagerank(s, damping=rounded),  # type: ignore[arg-type]
            lambda: cg.pagerank(s, max_iterations=half),  # type: ignore[arg-type]
            # A weight is an integer, and the numbers of attributes have to be plain ones.
            lambda: s.branch().set_weight("a", "b", half),  # type: ignore[arg-type]
            lambda: cg.from_edges([("a", "b")], default_weight=rounded),  # type: ignore[arg-type]
            lambda: s.branch().set_node_attr("a", "k", half),  # type: ignore[arg-type]
        ]
        for i, call in enumerate(refused):
            with self.subTest(i):
                self.assertRaises(TypeError, call)

    def test_connectivity_takes_both_ends_or_neither(self) -> None:
        s = cg.from_edges([("a", "b"), ("b", "c")], directed=False)
        numbers: list[int] = [alg.edge_connectivity(s), alg.edge_connectivity(s, "a", "c")]
        numbers += [alg.node_connectivity(s), alg.node_connectivity(s, s="a", t="c")]
        self.assertEqual(numbers, [1, 1, 1, 1])
        edges: list[tuple[str, str]] = alg.minimum_edge_cut(s, "a", "c")
        nodes: list[str] = alg.minimum_node_cut(s, "a", "c")
        self.assertEqual((len(edges), nodes), (1, ["b"]))
        self.assertEqual((len(alg.minimum_edge_cut(s)), alg.minimum_node_cut(s)), (1, ["b"]))
        refused: list[Callable[[], object]] = [
            lambda: alg.edge_connectivity(s, s="a"),  # type: ignore[call-overload]
            lambda: alg.node_connectivity(s, t="a"),  # type: ignore[call-overload]
            lambda: alg.minimum_edge_cut(s, "a"),  # type: ignore[call-overload]
            lambda: alg.minimum_node_cut(s, s="a"),  # type: ignore[call-overload]
        ]
        for i, call in enumerate(refused):
            with self.subTest(i):
                self.assertRaises(cg.InvalidValueError, call)

    def test_the_package_does_not_hide_the_module_of_the_standard_library(self) -> None:
        code = (
            "import typing\nfrom chronograph import *\nimport chronograph\n"
            "assert typing.__name__ == 'typing' and not hasattr(chronograph, 'typing')\n"
            "import chronograph.typing\nassert chronograph.typing.Policy.__args__ == ('conservative', 'dynamic')\n"
        )
        done = subprocess.run([sys.executable, "-I", "-c", code], capture_output=True, text=True, check=False)
        self.assertEqual((done.returncode, done.stderr), (0, ""))


if __name__ == "__main__":
    unittest.main()
