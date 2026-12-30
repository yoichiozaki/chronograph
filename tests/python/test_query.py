"""Black-box tests of the query language in the installed package, with NetworkX and plain
Python as oracles."""

from __future__ import annotations

import dataclasses
import hashlib
import math
import os
import pickle
import random
import statistics
import struct
import sys
import unittest
from decimal import Decimal, localcontext
from fractions import Fraction
from itertools import permutations
from typing import Any

import chronograph as cg

try:
    import networkx as nx
except ImportError:  # pragma: no cover - CI installs networkx
    nx = None

REQUIRE = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"


def random_graph(seed: int, directed: bool) -> tuple[cg.Snapshot, Any]:
    rng = random.Random(seed)
    nodes = [f"v{i}" for i in range(rng.randrange(3, 9))]
    oracle = nx.DiGraph() if directed else nx.Graph()
    oracle.add_nodes_from(nodes)
    for _ in range(rng.randrange(20)):
        u, v = rng.sample(nodes, 2)
        oracle.add_edge(u, v, weight=rng.randrange(1, 6))
    for n in nodes:
        oracle.nodes[n]["group"] = rng.choice(["red", "blue"])
    return cg.from_networkx(oracle, attributes=True), oracle


@unittest.skipIf(nx is None and not REQUIRE, "networkx is not installed")
class AgainstNetworkX(unittest.TestCase):
    def test_edge_filters_and_degrees(self) -> None:
        for seed in range(20):
            for directed in (True, False):
                with self.subTest(seed=seed, directed=directed):
                    s, oracle = random_graph(seed, directed)
                    got = cg.query(s, "MATCH (a)-[e]->(b) WHERE weight(e) >= $w RETURN a, b ORDER BY a, b", {"w": 3})
                    arcs = {(u, v) for u, v, w in oracle.edges(data="weight") if w >= 3}
                    if not directed:
                        arcs |= {(v, u) for u, v in arcs}
                    self.assertEqual(list(got.rows), sorted(arcs))
                    degrees = cg.query(s, "MATCH (n) RETURN id(n) AS n, degree(n) AS d")
                    self.assertEqual({r["n"]: r["d"] for r in degrees}, dict(oracle.degree()))

    def test_triangles_and_groups(self) -> None:
        for seed in range(20):
            with self.subTest(seed=seed):
                s, oracle = random_graph(100 + seed, False)
                got = cg.query(s, "MATCH (a)--(b)--(c)--(a) WHERE id(a) < id(b) < id(c) RETURN count(*)")
                self.assertEqual(got.value(), sum(nx.triangles(oracle).values()) // 3)
                groups = cg.query(s, "MATCH (n) RETURN n.group AS g, count(*) AS c ORDER BY g")
                expected: dict[str, int] = {}
                for _, g in oracle.nodes(data="group"):
                    expected[g] = expected.get(g, 0) + 1
                self.assertEqual(dict(groups.rows), expected)  # type: ignore[arg-type]


class Basics(unittest.TestCase):
    def setUp(self) -> None:
        g = cg.Graph(directed=True)
        g.add_node("Tokyo", {"label": "City", "pop": 37})
        g.add_node("Osaka", {"labels": ["City", "Port"], "pop": 19})
        g.add_node("Fuji", {"label": "Mountain"})
        g.add_edge("Tokyo", "Osaka", 500, {"type": "RAIL"})
        g.add_edge("Tokyo", "Fuji", 100, {"type": "ROAD"})
        self.v1 = g.commit("v1", timestamp=1)
        g.add_edge("Osaka", "Fuji", 300, {"type": "ROAD"})
        self.v2 = g.commit("v2", timestamp=2)

    def test_result_object(self) -> None:
        r = cg.query(self.v2, "MATCH (c:City)-[r:ROAD]->(m) RETURN c, m, weight(r) AS w ORDER BY w")
        self.assertEqual(r.columns, ("c", "m", "w"))
        self.assertEqual(len(r), 2)
        self.assertEqual(list(r), [{"c": "Tokyo", "m": "Fuji", "w": 100}, {"c": "Osaka", "m": "Fuji", "w": 300}])
        self.assertEqual(r.column("w"), [100, 300])
        with self.assertRaisesRegex(cg.NotFoundError, r"^no column 'missing' among \['c', 'm', 'w'\]$") as missing:
            r.column("missing")
        self.assertIsInstance(missing.exception, KeyError)
        with self.assertRaises(TypeError):
            r.column(0)  # type: ignore[arg-type]
        with self.assertRaisesRegex(cg.InvalidValueError, "^expected one row and one column, got 2 x 3$"):
            r.value()
        edges = cg.query(self.v2, "MATCH ()-[r]->() RETURN r ORDER BY r")
        self.assertEqual(edges.column("r"), [["Osaka", "Fuji"], ["Tokyo", "Fuji"], ["Tokyo", "Osaka"]])
        paths = cg.query(self.v2, "MATCH (a {pop: 37})-[p*2]->(b) RETURN p, b")
        self.assertEqual(list(paths.rows), [([["Tokyo", "Osaka"], ["Osaka", "Fuji"]], "Fuji")])

    def test_parameters_and_time_travel(self) -> None:
        text = "MATCH (a)-[r]->(b) WHERE b.label = $label RETURN count(*)"
        self.assertEqual(cg.query(self.v2, text, {"label": "Mountain"}).value(), 2)
        old = self.v2.as_of(1)
        assert old is not None
        self.assertEqual(cg.query(old, text, {"label": "Mountain"}).value(), 1)
        self.assertEqual(cg.query(self.v2, "RETURN $x IS NULL AS n", {"x": None}).value(), True)
        self.assertEqual(
            cg.query(self.v2, "RETURN $x AS x", {"x": [1, (2, 3), {"k": None}]}).value(), [1, [2, 3], {"k": None}]
        )
        with self.assertRaises(TypeError):
            cg.query(self.v2, "RETURN 1", {1: 2})  # type: ignore[dict-item]
        with self.assertRaises(TypeError):
            cg.query(self.v2, "RETURN 1", [("x", 1)])  # type: ignore[arg-type]

    def test_errors(self) -> None:
        with self.assertRaises(cg.QuerySyntaxError) as caught:
            cg.query(self.v2, "MATCH (é RETURN é")
        self.assertEqual(caught.exception.position, 9)
        self.assertIn("position 9", str(caught.exception))
        self.assertIsInstance(caught.exception, ValueError)
        for text in ("MATCH (a) RETURN b", "RETURN 1 / 0", "RETURN $missing", "RETURN nope(1)", "DELETE (a)"):
            with self.subTest(text=text), self.assertRaises(cg.InvalidValueError):
                cg.query(self.v2, text)

    def test_read_pipeline(self) -> None:
        text = (
            "MATCH (c:City) OPTIONAL MATCH (c)-[:RAIL]->(m) "
            "WITH c, m, CASE WHEN c.pop > 20 THEN 'big' ELSE 'small' END AS size "
            "RETURN c, m, size, [x IN labels(c) WHERE x <> 'City' | toLower(x)] AS other, "
            "EXISTS { MATCH (c)<-[:RAIL]-() } AS reached ORDER BY c"
        )
        self.assertEqual(
            list(cg.query(self.v2, text).rows),
            [("Osaka", None, "small", ["port"], True), ("Tokyo", "Osaka", "big", [], False)],
        )
        union = "UNWIND [1, null, [2]] AS x RETURN x UNION ALL RETURN {k: null} AS x UNION ALL RETURN 1 AS x"
        self.assertEqual(cg.query(self.v2, union).column("x"), [1, None, [2], {"k": None}, 1])
        self.assertEqual(len(cg.query(self.v2, union.replace("UNION ALL", "UNION"))), 4)

    def test_row_limit_counts_only_rows_needed_by_the_page(self) -> None:
        self.assertEqual(cg.query(self.v2, "MATCH (n) RETURN n LIMIT 0", max_rows=0).rows, ())
        page = "MATCH (n) WITH n SKIP 1 LIMIT 1 RETURN n"
        self.assertEqual(cg.query(self.v2, page, max_rows=2).rows, (("Osaka",),))
        with self.assertRaisesRegex(cg.LimitExceededError, "MATCH.*max_rows=1"):
            cg.query(self.v2, page, max_rows=1)
        for projection in ("n ORDER BY n", "DISTINCT 1", "count(*)"):
            text = f"MATCH (n) RETURN {projection} LIMIT 1"
            with self.subTest(text=text), self.assertRaises(cg.LimitExceededError):
                cg.query(self.v2, text, max_rows=2)
        with self.assertRaisesRegex(cg.LimitExceededError, "UNWIND"):
            cg.query(self.v2, "UNWIND [1, 0] AS x RETURN 1 / x", max_rows=1)

    def test_row_limit_counts_trails_even_when_none_pass_the_filter(self) -> None:
        # Three direct trips from the two cities, plus Tokyo to Fuji via Osaka.
        text = "MATCH (c:City)-[p*1..2]->(d) WHERE size(p) > 2 RETURN c"
        self.assertEqual(cg.query(self.v2, text, max_rows=4).rows, ())
        with self.assertRaises(cg.LimitExceededError):
            cg.query(self.v2, text, max_rows=3)
        first = "MATCH (c:City)-[*1..2]->(d) RETURN d LIMIT 1"
        self.assertEqual(cg.query(self.v2, first, max_rows=1).rows, (("Fuji",),))

    def test_row_limit_inside_exists(self) -> None:
        first = "RETURN EXISTS { MATCH (n) }"
        self.assertIs(cg.query(self.v2, first, max_rows=1).value(), True)
        for body in ("MATCH (n) MATCH (:Missing)", "MATCH (n) RETURN n ORDER BY n LIMIT 1"):
            with self.subTest(body=body), self.assertRaises(cg.LimitExceededError):
                cg.query(self.v2, f"RETURN EXISTS {{ {body} }}", max_rows=2)


class Plans(unittest.TestCase):
    def test_lookup_operands_must_be_bound_before_the_step(self) -> None:
        s = cg.from_edges([("a", "b", 1)])
        for run in (False, True):
            for condition in ("id(n) = id(n)", "n.x = n.y", "n.x = size([(n)-->(m) | m])"):
                text = f"MATCH (n) WHERE {condition} RETURN n"
                start = cg.explain(s, text, run=run).steps[0].steps[0]
                self.assertEqual((start.access, start.lookup), ("all nodes", "all nodes"))
                self.assertEqual(start.tried, 2 if run else None)
            text = "UNWIND ['a'] AS k MATCH (n) WHERE id(n) = k RETURN n"
            start = cg.explain(s, text, run=run).steps[1].steps[0]
            self.assertEqual((start.access, start.lookup), ("id", "id = k"))
            self.assertEqual(start.tried, 1 if run else None)

    def test_only_a_condition_that_can_fail_waits_for_those_before_it(self) -> None:
        g = cg.Graph()
        g.add_node("b", {"x": 1})
        for i in range(20):
            g.add_node(f"a{i}", {"name": i, "zero": 0})
            g.add_edge(f"a{i}", "b", 1)
        s = g.commit()
        text = "MATCH (a)-[r]->(b) WHERE b.x = $x AND "
        start = cg.explain(s, text + "a.name = 3 RETURN a", {"x": 1}, run=True).steps[0].steps[0]
        self.assertEqual((start.lookup, start.tried, start.rows), ("attribute name = 3", 1, 1))
        self.assertEqual(cg.query(s, text + "1 / a.zero = 1 RETURN a", {"x": 2}).rows, ())
        with self.assertRaisesRegex(cg.InvalidValueError, "division by zero"):
            cg.query(s, text + "1 / a.zero = 1 RETURN a", {"x": 1})

    def test_lookup_names_beyond_64_checks(self) -> None:
        g = cg.Graph()
        for n in "ab":
            g.add_node(n, {"x": 1, "y": int(n == "a")})
        s = g.commit()
        for count in (63, 64, 65):
            prefix = "MATCH (n) WHERE " + "n.x = 1 AND " * count
            for condition, kind, lookup in (
                ("id(n) = 'a'", "id", 'id = "a"'),
                ("n.y = 1", "attribute", "attribute y = 1"),
            ):
                start = cg.explain(s, prefix + condition + " RETURN n", run=True).steps[0].steps[0]
                self.assertEqual((start.access, start.lookup, start.estimate, start.tried), (kind, lookup, 1, 1))
            text = prefix + "n.y >= 1 AND n.y < 2 RETURN n"
            start = cg.explain(s, text, run=True).steps[0].steps[0]
            self.assertIn("attribute y >= 1 and attribute y < 2", start.lookup or "")

    def test_a_plan_is_a_frozen_value(self) -> None:
        g = cg.Graph()
        g.add_node("a", {"label": "City"})
        g.add_node("b")
        g.add_edge("a", "b", 1)
        s = g.commit()
        text = "MATCH (x:City)-->(y) RETURN id(y) AS y"
        plan = cg.explain(s, text)
        start, hop = plan.steps[0].steps
        self.assertEqual((start.access, start.lookup, start.estimate, start.binds), ("label", "label City", 1, ("x",)))
        self.assertEqual((hop.access, hop.rows, hop.tried), ("neighbors", None, None))
        self.assertEqual((plan.maintained, plan.reason), (True, None))
        self.assertEqual(str(plan).splitlines()[-1], "standing query: maintained")
        self.assertEqual(pickle.loads(pickle.dumps(plan)), plan)
        self.assertEqual(hash(cg.explain(s, text)), hash(plan))
        with self.assertRaises(dataclasses.FrozenInstanceError):
            plan.maintained = False  # type: ignore[misc]
        self.assertNotEqual(cg.explain(s, text, run=True), plan)
        self.assertEqual(plan.rebuilds, ())
        inside = "EXISTS { MATCH (y) WHERE y.k = x.k }"
        plan = cg.explain(s, f"MATCH (x) WHERE {inside} RETURN x")
        self.assertEqual((plan.maintained, plan.rebuilds), (True, (f"(y) in {inside}",)))
        self.assertEqual(str(plan).splitlines()[-1], f"  (y) in {inside}")

    def test_explain_takes_the_arguments_of_query(self) -> None:
        g = cg.Graph()
        g.add_nodes("abc")
        s = g.commit()
        text = "MATCH (n) WHERE id(n) = $id RETURN n"
        self.assertEqual(cg.explain(s, text, {"id": "b"}, run=True).steps[-1].rows, 1)
        with self.assertRaises(cg.InvalidValueError):
            cg.explain(s, text)
        # A standing query is maintained within its limit.
        self.assertTrue(cg.explain(s, "MATCH (n) RETURN n", max_rows=2).maintained)
        with self.assertRaises(cg.LimitExceededError):
            cg.explain(s, "MATCH (n) RETURN n", run=True, max_rows=2)
        with self.assertRaises(cg.QuerySyntaxError) as caught:
            cg.explain(s, "MATCH (n) RETURN 'é' +")
        self.assertEqual(caught.exception.position, 22)
        merge = "MERGE (n {k: $k}) RETURN n"
        self.assertEqual([step.kind for step in cg.explain(s, merge, {"$k": 1}).steps], ["merge", "return"])
        with self.assertRaisesRegex(cg.InvalidValueError, "changes nothing"):
            cg.explain(s, merge, {"k": 1}, run=True)


class Semantics(unittest.TestCase):
    """Regression tests of expression and result semantics."""

    def test_relationship_guard_precedes_division(self) -> None:
        g = cg.Graph()
        g.add_node("a", {"price": 0})
        g.add_node("b")
        g.add_edge("a", "b", 1, {"type": "Free"})
        free = g.commit()
        g.set_edge_attr("a", "b", "type", "Paid")
        paid = g.commit()
        guard = "r:Paid AND 1/a.price > 0"
        for condition in (guard, f"({guard}) OR false"):
            text = f"MATCH (a)-[r]->() WHERE {condition} RETURN a"
            self.assertEqual(cg.query(free, text).rows, ())
            standing = cg.standing_query(free, text)
            self.assertEqual(standing.result.rows, ())
            self.assertFalse(cg.query_history(free, text).spans)
            for run in (cg.query, cg.standing_query, cg.query_history):
                with self.assertRaisesRegex(cg.InvalidValueError, "division by zero"):
                    run(paid, text)
            with self.assertRaisesRegex(cg.InvalidValueError, "division by zero"):
                standing.at(paid)

    def test_signed_literals_checked_before_short_circuit(self) -> None:
        s = cg.Graph().commit()
        for left in ("false AND", "true OR"):
            for sign in ("+", "-"):
                for number in ("0x1", "0o7", "1", "1.5"):
                    with self.assertRaisesRegex(cg.InvalidValueError, "needs a boolean"):
                        cg.query(s, f"RETURN {left} {sign}{number}")

    def setUp(self) -> None:
        self.empty = cg.Graph().commit()

    def rows(self, text: str, params: dict[str, Any] | None = None) -> tuple[tuple[Any, ...], ...]:
        return cg.query(self.empty, text, params).rows

    def test_numbers_compare_exactly_at_the_64_bit_limits(self) -> None:
        self.assertEqual(
            self.rows(
                "RETURN 9223372036854775807 = 9223372036854775808.0, 9223372036854775807 < 9223372036854775808.0, "
                "9223372036854775808.0 > 9223372036854775807, -9223372036854775808 = -9223372036854775808.0"
            ),
            ((False, True, True, True),),
        )
        self.assertEqual(
            self.rows("RETURN toInteger(9.2e18), toInteger(-9223372036854775808.0), toInteger(9223372036854775808.0)"),
            ((9_200_000_000_000_000_000, -(2**63), None),),
        )
        g = cg.Graph()
        for n, x in [("a", 2**63 - 1), ("b", float(2**63)), ("c", float(2**63 + 2048))]:
            g.add_node(n, {"x": x})
        s = g.commit()
        self.assertEqual(cg.query(s, "MATCH (n) RETURN count(DISTINCT n.x)").value(), 3)
        self.assertEqual(cg.query(s, "MATCH (n) RETURN n ORDER BY n.x DESC").column("n"), ["c", "b", "a"])

    def test_decimal_strings_convert_to_integers_exactly(self) -> None:
        texts = ["9007199254740993.0", "1.99999999999999999", "-1.99999999999999999", "0.1e1", "123456789012.5e6"]
        for limit in (2**63, -(2**63)):
            for x in range(limit - 2, limit + 3):
                sign, digits = ("-" if x < 0 else ""), str(abs(x))
                texts += [str(x), f"{x}.0", f"{x}.9", f"{sign}{digits[0]}.{digits[1:]}e18", f"{x}000E-3"]
        rows = self.rows("UNWIND $xs AS x RETURN x, toInteger(x)", {"xs": texts})
        for text, got in rows:
            exact = int(Decimal(text))
            with self.subTest(text=text):
                self.assertEqual(got, exact if -(2**63) <= exact < 2**63 else None)

    def test_predicates_bind_tighter_than_comparisons(self) -> None:
        texts = [
            "1 IN [] IS NOT NULL",
            "(1 IN []) IS NOT NULL",
            "1 IN [null] IS NULL",
            "(1 IN [null]) IS NULL",
            "false = 1 IN [2]",
            "false = (1 IN [2])",
            "'ab' STARTS WITH 'a' = true",
        ]
        self.assertEqual(self.rows("RETURN " + ", ".join(texts)), ((True,) * len(texts),))
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        s = g.commit()
        for text in texts:
            with self.subTest(text=text):
                self.assertEqual(cg.query(s, f"MATCH (n) WHERE {text} RETURN count(*)").value(), 2)

    def test_subqueries_read_the_variables_of_comprehensions(self) -> None:
        s = cg.from_edges([("a", "b")], nodes=["a", "b", "c"])
        for test in ("EXISTS { MATCH (x)-->() }", "exists((x)-->())", "(x)-->()"):
            with self.subTest(test=test):
                r = cg.query(
                    s,
                    f"MATCH (n) WITH collect(n) AS ns RETURN [x IN ns WHERE {test} | id(x)], "
                    f"all(x IN ns WHERE {test}), any(x IN ns WHERE {test}), single(x IN ns WHERE {test})",
                )
                self.assertEqual(r.rows, ((["a"], False, True, True),))

    def test_column_names_are_unique(self) -> None:
        for text in ("RETURN 1 AS c, 2 AS c", "RETURN 1, 1", "MATCH (n) RETURN n, n.x AS n"):
            with self.subTest(text=text), self.assertRaisesRegex(cg.InvalidValueError, "named `"):
                cg.query(self.empty, text)
        g = cg.Graph()
        g.add_node("a", {"x": 1})
        g.add_node("b", {"x": 2})
        r = cg.query(g.commit(), "MATCH (n) RETURN n, n.x AS x, n.x, 1 AS c")
        self.assertEqual(r.columns, ("n", "x", "n.x", "c"))
        for name in r.columns:
            self.assertEqual(r.column(name), [row[name] for row in r])

    def test_implicit_column_names_ignore_trailing_comments(self) -> None:
        for q in ["RETURN 42", "RETURN 42;", "RETURN 42 //note", "RETURN 42 /*note*/"]:
            with self.subTest(q=q):
                r = cg.query(self.empty, q)
                self.assertEqual((r.columns, r.column("42")), (("42",), [42]))

    def test_malformed_calls_are_rejected(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        for s in (self.empty, g.commit()):
            with self.assertRaises(cg.QuerySyntaxError):
                cg.query(s, "MATCH (n) RETURN count(DISTINCT *), count(*)")
            with self.assertRaises(cg.InvalidValueError) as caught:
                cg.query(s, "MATCH (n) RETURN coalesce()")
            self.assertNotIsInstance(caught.exception, cg.QuerySyntaxError)
        self.assertEqual(self.rows("RETURN coalesce(null, 1), count(*)"), ((1, 1),))

    def test_unicode_escapes_take_exactly_four_hex_digits(self) -> None:
        self.assertEqual(self.rows(r"RETURN '\u0041', '\u00e9\u00E9'"), (("A", "éé"),))
        for q, position in [(r"RETURN '\u+041'", 8), (r"RETURN '\u-041'", 8), (r"RETURN 'é\u+041'", 9)]:
            with self.subTest(q=q), self.assertRaises(cg.QuerySyntaxError) as caught:
                cg.query(self.empty, q)
            self.assertEqual(caught.exception.position, position)

    def test_grouped_results_read_only_grouping_keys(self) -> None:
        for xs in ([3, 2, 1], [1, 2, 3]):
            g = cg.Graph()
            for n, x in zip("abc", xs, strict=True):
                g.add_node(n, {"x": x})
            s = g.commit()
            for text in ("MATCH (n) RETURN n.x + count(*)", "MATCH (n) RETURN DISTINCT n.x % 2 AS p ORDER BY n.x"):
                with self.subTest(xs=xs, text=text), self.assertRaises(cg.InvalidValueError):
                    cg.query(s, text)
            grouped = cg.query(s, "MATCH (n) RETURN n.x AS x, n.x + count(*) AS y ORDER BY x")
            self.assertEqual(grouped.rows, ((1, 2), (2, 3), (3, 4)))
            parity = cg.query(s, "MATCH (n) RETURN DISTINCT n.x % 2 AS p ORDER BY p")
            self.assertEqual(parity.column("p"), [0, 1])

    def test_projected_items_inside_lists(self) -> None:
        start = "UNWIND [2,1] AS a "
        for v in ("x", "a", "b"):
            order = f"RETURN DISTINCT a AS b ORDER BY [{v} IN [a] | {v}]"
            where = f"WITH DISTINCT a AS b WHERE any({v} IN [a] WHERE {v}=1) RETURN b"
            self.assertEqual(cg.query(self.empty, start + order).rows, ((1,), (2,)))
            self.assertEqual(cg.query(self.empty, start + where).rows, ((1,),))
        order = "RETURN DISTINCT a AS b ORDER BY [x IN [0] WHERE a>0 | [y IN [x] | a+y]]"
        self.assertEqual(cg.query(self.empty, start + order).rows, ((1,), (2,)))
        order = "RETURN DISTINCT a AS b ORDER BY [a IN [0] | -a]"
        self.assertEqual(cg.query(self.empty, start + order).rows, ((2,), (1,)))
        with self.assertRaisesRegex(cg.InvalidValueError, "`a`"):
            cg.query(self.empty, start + "RETURN DISTINCT a AS b ORDER BY [b IN [0] | a]")
        prefix = start + "RETURN DISTINCT a+2 AS b ORDER BY "
        self.assertEqual(cg.query(self.empty, prefix + "[x IN [0] | a+2+x]").rows, ((3,), (4,)))
        self.assertEqual(cg.query(self.empty, prefix + "[a IN [0] | a+2+1]").rows, ((4,), (3,)))
        s = cg.from_edges([("a", "b")])
        exists = "EXISTS { MATCH (a)-->() }"
        text = f"MATCH (a) RETURN DISTINCT {exists} AS k ORDER BY [a IN [null] | {exists}]"
        self.assertEqual(cg.query(s, text).rows, ((True,), (False,)))

    def test_locals_hide_grouping_keys(self) -> None:
        for xs in ("[1,2]", "[2,1]"):
            start = f"UNWIND {xs} AS a WITH a,3-a AS b RETURN a+b, "
            for item in (
                "[a IN [0] | a+b] + [count(*)]",
                "[x IN [0] | x+b] + [count(*)]",
                "[a IN [0] | a+b+1] + [count(*)]",
                "CASE WHEN any(a IN [10] WHERE a+b=11) THEN count(*) ELSE 0 END",
            ):
                for run in (cg.query, cg.standing_query):
                    with (
                        self.subTest(xs=xs, item=item, run=run),
                        self.assertRaisesRegex(cg.InvalidValueError, "`b` is not a grouping key"),
                    ):
                        run(self.empty, start + item)

    def test_page_counts_check_even_unread_names(self) -> None:
        for text, name in (
            ("RETURN 1 LIMIT CASE WHEN true THEN 1 ELSE missing END", "missing"),
            ("MATCH (n) RETURN n SKIP CASE WHEN true THEN 0 ELSE typo END", "typo"),
            ("RETURN 1 LIMIT size([x IN [] | bad])", "bad"),
        ):
            with self.assertRaisesRegex(cg.InvalidValueError, f"unknown variable `{name}`"):
                cg.query(self.empty, text)
        self.assertEqual(cg.query(self.empty, "RETURN 1 LIMIT size([x IN [1] | x])").value(), 1)

    def test_pattern_property_subquery_can_bind_its_own_relationship(self) -> None:
        g = cg.Graph()
        cg.execute(g, "CREATE ()-[:T {x:0}]->()")
        text = (
            "MATCH (v)-->(c) WHERE (v)-[{x: CASE WHEN EXISTS { MATCH (v)-[w]->() } "
            "THEN 0 ELSE 7 END}]->(c) RETURN count(*)"
        )
        self.assertEqual(cg.query(g.commit(), text).value(), 1)

    def test_missing_names_fail_without_rows(self) -> None:
        g = cg.Graph()
        g.add_node("a", {"x": 1})
        for s in (self.empty, g.commit()):
            for q in (
                "MATCH (n) RETURN $missing",
                "MATCH (n {x: $missing}) RETURN count(*)",
                "MATCH (n) RETURN n ORDER BY missing",
                "MATCH (n) RETURN n ORDER BY $missing",
            ):
                with self.subTest(q=q, nodes=s.node_count), self.assertRaises(cg.InvalidValueError):
                    cg.query(s, q)
            self.assertEqual(cg.query(s, "MATCH (n {x: $x}) RETURN count(*)", {"x": None}).value(), 0)
            self.assertEqual(cg.query(s, "MATCH (n) RETURN n.x AS y ORDER BY y").columns, ("y",))

    def test_list_inequalities_propagate_null(self) -> None:
        self.assertEqual(
            self.rows("RETURN [1, 2] >= [1, null], [1, 2] >= [3, null], [1, null] >= [1]"), ((None, False, True),)
        )
        self.assertEqual(self.rows("RETURN [1, null] > [1, 2], [1, null] < [1, 2]"), ((None, None),))
        self.assertEqual(self.rows("RETURN [[1, null]] < [[1, 2]], [[1], 2] < [[1], 3]"), ((None, True),))
        g = cg.Graph()
        g.add_node("a", {"x": [1, None]})
        g.add_node("b", {"x": [1, 2]})
        s = g.commit()
        self.assertEqual(cg.query(s, "MATCH (n) WHERE n.x > [1, 2] RETURN n").rows, ())
        self.assertEqual(cg.query(s, "MATCH (n) RETURN n ORDER BY n.x").column("n"), ["b", "a"])

    def test_inequalities_with_nan_are_false(self) -> None:
        nan = {"v": float("nan")}
        text = "RETURN $v > 1, $v >= 1, $v < 1, $v <= 1, NOT ($v > 1)"
        self.assertEqual(self.rows(text, nan), ((False, False, False, False, True),))
        self.assertEqual(self.rows("RETURN 1 < $v, $v < $v, $v >= 1.5, $v = $v", nan), ((False,) * 4,))
        self.assertEqual(self.rows("RETURN $v < 'a', $v < null", nan), ((None, None),))

    def test_nesting_is_limited(self) -> None:
        """Text that nests deeply is refused; it used to end the process with a stack overflow."""
        shapes = [
            ("(", "1", ")"),
            ("[", "1", "]"),
            ("{k: ", "1", "}"),
            ("NOT ", "true", ""),
            ("abs(", "1", ")"),
            ("CASE WHEN true THEN ", "1", " END"),
            ("EXISTS { RETURN ", "1", " }"),
        ]
        for start, middle, end in shapes:
            with self.subTest(start=start):
                self.assertEqual(len(self.rows(f"RETURN {start * 128}{middle}{end * 128}")), 1)
                for levels in (129, 5_000):
                    with self.assertRaisesRegex(cg.QuerySyntaxError, "nested more than 128 levels deep") as caught:
                        self.rows(f"RETURN {start * levels}{middle}{end * levels}")
                    level = len("RETURN ") + len(start) * 129
                    self.assertLessEqual(abs(caught.exception.position - level), len(start))
        with self.assertRaisesRegex(cg.QuerySyntaxError, "nested more than 128 levels deep"):
            self.rows("WITH {} AS m RETURN m" + ".k" * 5_000)
        with self.assertRaisesRegex(cg.InvalidValueError, "nest at most 128 levels"):
            self.rows("WITH 1 AS x " + "WITH [x] AS x " * 5_000 + "RETURN x")
        # Operands and clauses are not nested, however many there are.
        n = 100_000
        self.assertEqual(self.rows("RETURN " + " + ".join(["1"] * n)), ((n,),))
        self.assertEqual(self.rows("RETURN " + " AND ".join(["1 < 2 < 3"] * n)), ((True,),))
        self.assertEqual(self.rows("WITH 0 AS x " + "WITH x + 1 AS x " * 5_000 + "RETURN x"), ((5_000,),))

    def test_exp_and_log_give_the_same_bits_on_every_platform(self) -> None:
        # tests/wasm/smoke.mjs checks the WebAssembly build against the same digest.
        query = (
            "UNWIND range(1, 4000) AS i RETURN exp(i * 0.3625 - 742), log(i * 0.731), exp(1.0 / i), log(1 + 1.0 / i)"
        )
        rows = cg.query(cg.Graph().commit(), query).rows
        digest = hashlib.sha256(b"".join(struct.pack("<4d", *row) for row in rows)).hexdigest()
        self.assertEqual(digest, "43e7776fd3b0a0000162d002602ee19fa0e58b00e0512c7e17f84c3197b13add")
        for i, row in enumerate(rows, 1):
            exact = (math.exp(i * 0.3625 - 742), math.log(i * 0.731), math.exp(1 / i), math.log(1 + 1 / i))
            for x, y in zip(row, exact, strict=True):
                assert isinstance(x, float)
                self.assertLessEqual(abs(x - y), 2 * math.ulp(y))

    def test_discrete_percentile_rank(self) -> None:
        s = cg.Graph().commit()
        for p in (1 / 3, math.nextafter(1 / 3, 1.0)):
            rank = cg.query(s, "UNWIND [1,2,3] AS x RETURN percentileDisc(x,$p)", {"p": p}).value()
            assert isinstance(rank, int)
            self.assertLess(Fraction(rank - 1, 3), Fraction(p))
            self.assertLessEqual(Fraction(p), Fraction(rank, 3))

    def test_continuous_percentile_interpolates_before_rounding(self) -> None:
        s = cg.Graph().commit()
        for a, b in ((3.0, math.nextafter(3.0, 4.0)), (-(2**62), 2**62 + 1)):
            previous = float(a)
            for p in (0.0, 0.01, 0.5, math.nextafter(0.5, 1.0), 1.0):
                x = cg.query(s, "UNWIND [$a,$b] AS x RETURN percentileCont(x,$p)", {"a": a, "b": b, "p": p}).value()
                assert isinstance(x, float)
                self.assertTrue(previous <= x <= float(b))
                self.assertEqual(x, float(Fraction(a) + (Fraction(b) - Fraction(a)) * Fraction(p)))
                previous = x

    def test_deviations_round_only_the_root(self) -> None:
        for name, values, variance in (
            ("stDev", (0, 0, 5), Fraction(25, 3)),
            ("stDevP", (0, 0, 0, 5, 7), Fraction(226, 25)),
        ):
            with localcontext() as ctx:
                ctx.prec = 150
                expected = float((Decimal(variance.numerator) / variance.denominator).sqrt())
            text = f"MATCH (n) RETURN {name}(n.x)"
            for xs in sorted(set(permutations(values))):
                g = cg.Graph()
                for i, x in enumerate(xs[:-1]):
                    g.add_node(str(i), {"x": x})
                standing = cg.standing_query(g.commit(), text)
                g.add_node("last", {"x": xs[-1]})
                s = g.commit()
                self.assertEqual(cg.query(s, text).value(), expected)
                self.assertEqual(standing.at(s).result.value(), expected)

    def test_averages_are_exact(self) -> None:
        for xs in ([2**62 + 1, -(2**62)], [1e308, 1e308], [2**53, 1, -(2**53)], [2**53, -(2**53), 1]):
            g = cg.Graph()
            for i, x in enumerate(xs):
                g.add_node(str(i), {"x": x})
            g.add_node("no value")
            with self.subTest(xs=xs):
                self.assertEqual(cg.query(g.commit(), "MATCH (n) RETURN avg(n.x)").value(), statistics.mean(xs))
        # The nearest float to the exact mean, also in a standing query that an update moves.
        top = sys.float_info.max
        rng = random.Random(330)
        groups: list[list[int | float]] = [[x] * n for x in (top, -top, 0.1, 5e-324) for n in (2, 3, 9, 11)]
        groups += [[top, top, -top], [top, -top, 1e-300], [top, -top, top, 3], [2**63 - 1, 1e300, -1e300, 0.5]]
        for _ in range(60):
            n = rng.randrange(1, 9)
            groups.append(
                [
                    rng.choice([rng.randrange(-(2**63), 2**63), rng.uniform(-1, 1) * 10.0 ** rng.randrange(-300, 300)])
                    for _ in range(n)
                ]
            )
        text = "MATCH (n) RETURN avg(n.x)"
        for xs in groups:
            g = cg.Graph()
            for i, x in enumerate(xs):
                g.add_node(str(i), {"x": x})
            s = g.commit()
            g.add_node("one more", {"x": xs[0]})
            t = g.commit()
            standing = cg.standing_query(s, text)
            for snapshot, values, moved in ((s, xs, standing), (t, [*xs, xs[0]], standing.at(t))):
                exact = float(sum(map(Fraction, values)) / len(values))
                with self.subTest(xs=values):
                    self.assertEqual(cg.query(snapshot, text).value(), exact)
                    self.assertEqual(moved.result.value(), exact)
                    self.assertTrue(float(min(values)) <= exact <= float(max(values)))


if __name__ == "__main__":
    unittest.main()
