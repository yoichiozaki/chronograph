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
from pathlib import Path
from typing import Any

import chronograph as cg
from chronograph import algorithms as alg
from chronograph import ontology, rdf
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
        self.check(ontology.reasoner(rdf.parse("", "turtle")).stats, names.DatalogStats)

    def test_every_literal_is_accepted_and_no_other_text(self) -> None:
        s = cg.from_edges([("a", "b", 2), ("b", "c", 1), ("c", "a", 4), ("a", "d", 1), ("d", "b", 1)], directed=False)
        d = cg.from_edges([("a", "b", 2), ("b", "c", 1), ("a", "c", 4), ("c", "d", 1)], directed=True)
        uses: dict[str, Callable[[Any], object]] = {
            "Policy": lambda x: cg.sssp(s, "a", policy=x),
            "Direction": lambda x: cg.sssp(d, "a", direction=x),
            "DegreeKind": lambda x: alg.average_neighbor_degree(d, source=x),
            "ColoringStrategy": lambda x: alg.greedy_color(s, x),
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
