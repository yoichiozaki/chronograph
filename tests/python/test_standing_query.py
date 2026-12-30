"""Black-box tests of standing queries (``cg.standing_query``) of the installed package.

Random version histories (insertions, deletions, weight, attribute and label changes,
branches) move standing queries of several shapes along every branch under both policies and
compare each version with a fresh ``cg.query``, row for row; every change feed is compared with
a multiset difference of fresh results computed here with ``collections.Counter`` over exact
(type-tagged) values, and checked to be in the documented order. Then the API, its errors,
copies, pickling and threads.
"""

from __future__ import annotations

import copy
import pickle
import random
import struct
import threading
import unittest
from collections import Counter
from collections.abc import Callable, Hashable
from typing import assert_type

import chronograph as cg

QUERIES = [
    "MATCH (a)-->(b)-->(c)-->(a) RETURN a, b, c",
    "MATCH (a)-[r]->(b) WHERE weight(r) >= 2 RETURN a, b, weight(r) AS w ORDER BY w DESC, a",
    "MATCH (a:A)-->(b)<--(c:B) RETURN DISTINCT b, a.k AS k",
    "MATCH (a)-->(b) RETURN a, count(*) AS n, sum(b.k) AS s, collect(b) AS l ORDER BY n DESC SKIP 1 LIMIT 3",
    "MATCH (a)--(b) WHERE a.k > 0 RETURN count(*) AS n, min(b.k) AS low, avg(a.k) AS mean",
    "MATCH (a) MATCH (a)-->(b) WHERE degree(b) > 1 RETURN a, labels(a) AS l, b",
    "MATCH (a) OPTIONAL MATCH (a)-->(b:A) RETURN a, b",
    "MATCH (a)-->(b) RETURN b AS a, count(*) AS n ORDER BY sum(a.k), id(a) LIMIT 2",
    "MATCH (a)-[p*1..2]-(b) WHERE b.k > 1 RETURN a, b, [r IN p | weight(r)] AS w",
    "MATCH (a)-->(b) WITH b, count(*) AS n WHERE n > 1 OPTIONAL MATCH (b)-->(c) RETURN b, n, collect(c) AS cs",
    "MATCH (a) UNWIND [a.k, 1] AS k WITH a, k ORDER BY k DESC, a LIMIT 4 MATCH (a)-->(b) RETURN a, k, b",
    "MATCH (a:A) RETURN a UNION MATCH (a)<--(b:A) RETURN a",
    "MATCH (a) WHERE NOT (a)-->() RETURN a",
]


def strict(v: object) -> Hashable:
    """A value as a hashable, type-tagged key: equal exactly when the values are identical (1 and
    1.0 and True differ, floats compare by their bits)."""
    if v is None:
        return ("n",)
    if isinstance(v, bool):
        return ("b", v)
    if isinstance(v, int):
        return ("i", v)
    if isinstance(v, float):
        return ("f", struct.pack(">d", v))
    if isinstance(v, str):
        return ("s", v)
    if isinstance(v, list):
        return ("l", tuple(strict(x) for x in v))
    assert isinstance(v, dict)
    return ("m", tuple((k, strict(x)) for k, x in sorted(v.items())))


def order_key(v: object) -> tuple[object, ...]:
    """The documented order of change feeds: by type (None, booleans, integers, floats, strings,
    lists, dicts), then by value (floats in IEEE 754 total order)."""
    if v is None:
        return (0,)
    if isinstance(v, bool):
        return (1, v)
    if isinstance(v, int):
        return (2, v)
    if isinstance(v, float):
        bits = struct.unpack(">q", struct.pack(">d", v))[0]
        return (3, bits ^ ((bits >> 63) & 0x7FFF_FFFF_FFFF_FFFF))
    if isinstance(v, str):
        return (4, v)
    if isinstance(v, list):
        return (5, [order_key(x) for x in v])
    assert isinstance(v, dict)
    return (6, [(k, order_key(x)) for k, x in sorted(v.items())])


def row_key(row: tuple[object, ...]) -> tuple[Hashable, ...]:
    return tuple(strict(v) for v in row)


def check_changes(test: unittest.TestCase, changes: cg.QueryChanges, old: cg.QueryResult, new: cg.QueryResult) -> None:
    before, after = Counter(map(row_key, old.rows)), Counter(map(row_key, new.rows))
    test.assertEqual(Counter(map(row_key, changes.added.rows)), after - before)
    test.assertEqual(Counter(map(row_key, changes.removed.rows)), before - after)
    for rows in (changes.added.rows, changes.removed.rows):
        keys = [[order_key(v) for v in row] for row in rows]
        test.assertEqual(keys, sorted(keys))
    test.assertEqual(changes.added.columns, new.columns)


def random_edit(g: cg.Graph, rng: random.Random) -> None:
    nodes = [f"n{i}" for i in range(7)]
    u, v = rng.choice(nodes), rng.choice(nodes)
    kind = rng.randrange(9)
    try:
        if kind == 0:
            g.add_node(u)
        elif kind == 1:
            g.remove_node(u)
        elif kind in (2, 3, 4):
            g.add_edge(u, v, rng.randrange(1, 5))
        elif kind == 5:
            g.remove_edge(u, v)
        elif kind == 6:
            g.set_weight(u, v, rng.randrange(1, 5))
        elif kind == 7:
            g.set_node_attr(u, "k", rng.choice([0, 1, 2, 3, 2.5]))
        else:
            g.set_node_attr(u, "label", rng.choice(["A", "B"]))
    except cg.ChronographError:
        pass


class StandingQueryTest(unittest.TestCase):
    def test_random_histories_match_fresh_queries(self) -> None:
        rng = random.Random(266)
        checked = incremental = 0
        for directed in (True, False):
            for text in QUERIES:
                for _ in range(4):
                    g = cg.Graph(directed=directed)
                    g.add_nodes([f"n{i}" for i in range(5)])
                    for i in range(5):
                        g.add_edge(f"n{i}", f"n{(i + 1) % 5}", 1 + i % 3)
                    g.set_node_attr("n0", "label", "A")
                    g.set_node_attr("n1", "k", 1)
                    root = g.commit("root")
                    versions = [
                        (
                            root,
                            cg.query(root, text),
                            cg.standing_query(root, text, policy="dynamic"),
                            cg.standing_query(root, text),
                        )
                    ]
                    for _ in range(10):
                        s, old, dyn, cons = versions[rng.randrange(len(versions))]
                        w = s.branch()
                        for _ in range(rng.randrange(1, 5)):
                            random_edit(w, rng)
                        t = w.commit("")
                        fresh = cg.query(t, text)
                        d, c, jump = dyn.at(t), cons.at(t), versions[0][2].at(t)
                        for moved in (d, c, jump):
                            self.assertEqual(moved.result, fresh, text)
                            self.assertEqual(len(moved), len(fresh))
                            if moved.mode == "rebuild":
                                self.assertIsNotNone(moved.stats["reason"])
                        check_changes(self, dyn.changes(d), old, fresh)
                        check_changes(self, d.changes(dyn), fresh, old)
                        other = versions[rng.randrange(len(versions))]
                        check_changes(self, other[3].changes(c), other[1], fresh)
                        incremental += d.mode == "incremental"
                        checked += 1
                        versions.append((t, fresh, d, c))
        self.assertEqual(checked, 2 * len(QUERIES) * 4 * 10)
        self.assertGreater(incremental, checked // 2)

    def test_api(self) -> None:
        g = cg.Graph(directed=True)
        g.add_node("a", {"label": "City", "pop": 3})
        g.add_node("b", {"label": "City", "pop": 5})
        g.add_edge("a", "b", 4)
        base = g.commit("base")
        sq = cg.standing_query(base, "MATCH (c:City) WHERE c.pop > $min RETURN c, c.pop AS pop", {"min": 2})
        assert_type(sq, cg.StandingQuery)
        assert_type(sq.result, cg.QueryResult)
        self.assertEqual(sq.result.rows, (("a", 3), ("b", 5)))
        self.assertEqual((sq.columns, len(sq), sq.text, sq.params), (("c", "pop"), 2, sq.text, {"min": 2}))
        self.assertEqual(
            (sq.mode, sq.policy, sq.maintained, sq.version_id), ("build", "conservative", True, base.version_id)
        )
        self.assertEqual(sq.snapshot.version_id, base.version_id)
        stats = sq.stats
        self.assertEqual(
            set(stats),
            {
                "mode",
                "reason",
                "version_steps",
                "changed_nodes",
                "changed_edges",
                "seeds",
                "delta_rows",
                "added_rows",
                "removed_rows",
                "affected_groups",
                "work",
                "copied_blocks",
            },
        )
        stats["work"] = -1
        self.assertNotEqual(sq.stats["work"], -1, "stats is a new dict on every access")
        w = base.branch()
        w.add_node("c", {"label": "City", "pop": 9})
        w.set_node_attr("a", "pop", 1)
        t = w.commit("")
        conservative = sq.at(t)
        self.assertEqual(conservative.mode, "rebuild")
        self.assertIn('attribute "pop" of node "a" changed', conservative.stats["reason"] or "")
        dynamic = sq.with_policy("dynamic").at(t)
        self.assertEqual((dynamic.mode, dynamic.policy), ("incremental", "dynamic"))
        self.assertEqual(dynamic.result.rows, (("b", 5), ("c", 9)))
        changes = sq.changes(dynamic)
        self.assertEqual(changes.version_id, t.version_id)
        self.assertEqual((changes.added.rows, changes.removed.rows), ((("c", 9),), (("a", 3),)))
        self.assertEqual(list(changes.added), [{"c": "c", "pop": 9}])
        same = sq.at(base)
        self.assertEqual((same.version_id, same.mode), (sq.version_id, "build"))
        self.assertEqual(sq.changes(same).added.rows, ())
        line = sq.timeline([t, t])
        self.assertEqual([len(x.added) + len(x.removed) for x in line], [2, 0])
        self.assertIn("StandingQuery(version_id=", repr(sq))
        self.assertIs(copy.copy(sq), sq)
        self.assertIs(copy.deepcopy(sq), sq)
        with self.assertRaises(TypeError):
            pickle.dumps(sq)

    def test_row_limit_follows_the_query_not_just_its_result(self) -> None:
        g = cg.Graph()
        g.add_node("a")
        base = g.commit()
        g.add_node("b")
        larger = g.commit()
        g.remove_node("b")
        back = g.commit()

        text = "MATCH (n) RETURN count(*) AS total"
        limited = cg.standing_query(base, text, max_rows=1)
        with self.assertRaises(cg.LimitExceededError):
            cg.standing_query(larger, text, max_rows=1)
        for watch in (limited, limited.with_policy("dynamic"), copy.copy(limited), copy.deepcopy(limited)):
            with self.assertRaises(cg.LimitExceededError):
                watch.at(larger)
            self.assertEqual(watch.result.rows, ((1,),))
        other = cg.standing_query(larger, text, max_rows=2)
        roomy = cg.standing_query(base, text, max_rows=2).at(larger)
        self.assertEqual((roomy.maintained, roomy.mode, roomy.result.rows), (True, "incremental", ((2,),)))
        changes = limited.changes(other)
        self.assertEqual((changes.added.rows, changes.removed.rows), (((2,),), ((1,),)))
        with self.assertRaises(cg.LimitExceededError):
            cg.query_history(back, text, max_rows=1)
        recent = cg.query_history(back, text, since=back.version_id, max_rows=1)
        self.assertEqual([span.row for span in recent.spans], [(1,)])

        page = cg.standing_query(base, "MATCH (n) RETURN n LIMIT 1", max_rows=1)
        self.assertTrue(page.maintained)
        # Two nodes are more than one, but a fresh query stops at the first.
        over = page.with_policy("dynamic").at(larger)
        self.assertEqual((over.maintained, over.mode, over.result.rows), (False, "rebuild", (("a",),)))
        self.assertIn("more than 1 rows (max_rows)", over.stats["reason"] or "")
        within = over.at(back)
        self.assertEqual((within.maintained, within.result.rows), (True, (("a",),)))

    def test_subqueries_are_maintained(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b", "c"])
        g.add_edge("a", "b", 1)
        base = g.commit("")
        g.add_edge("b", "c", 1)
        g.remove_edge("a", "b")
        target = g.commit("")
        for text in (
            "MATCH (n) WHERE NOT (n)-->() RETURN n",
            "MATCH (n) WHERE EXISTS { MATCH (n)<--(m) } RETURN n",
            "MATCH (n) RETURN n, COUNT { MATCH (n)-->(m) } AS out",
            "MATCH (n) RETURN n, [(n)-->(m) | m] AS out",
            "MATCH (n) WHERE EXISTS { MATCH (n)-->(m) WHERE NOT (m)-->(n) } RETURN n",
            "MATCH (n) RETURN n, COUNT { MATCH (n)-->(m) RETURN DISTINCT m } AS out",
        ):
            sq = copy.deepcopy(cg.standing_query(base, text, policy="dynamic"))
            moved = sq.at(target)
            self.assertEqual((sq.maintained, moved.maintained, moved.mode), (True, True, "incremental"), text)
            self.assertEqual(moved.result, cg.query(target, text))
            changes = sq.changes(moved)
            self.assertEqual(len(changes.added.rows), len(changes.removed.rows), text)
            self.assertEqual(copy.copy(moved).result, moved.result)
            self.assertEqual(cg.query_history(target, text).stats["incremental"], 1)

    def test_recomputed_queries(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b"])
        base = g.commit("")
        text = "MATCH (a) WHERE EXISTS { MATCH (a)-->(b) WITH b WHERE NOT (b)-->() RETURN b } RETURN a"
        sq = cg.standing_query(base, text, policy="dynamic")
        self.assertFalse(sq.maintained)
        w = base.branch()
        w.add_edge("a", "b", 1)
        moved = sq.at(w.commit(""))
        self.assertEqual((moved.mode, moved.result.rows), ("rebuild", (("a",),)))
        self.assertIn("a WITH in a subquery", moved.stats["reason"] or "")
        # The matcher of standing queries recurses once per step, so long patterns are recomputed.
        long = cg.standing_query(base, "MATCH (a)" + "-->()" * 5_000 + " RETURN count(*) AS n", policy="dynamic")
        self.assertFalse(long.maintained)
        self.assertEqual(long.at(moved.snapshot).result.rows, ((0,),))

    def test_errors(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 1)
        base = g.commit("")
        with self.assertRaises(cg.QuerySyntaxError) as cm:
            cg.standing_query(base, "MATCH (a RETURN a")
        self.assertEqual(cm.exception.position, 9)
        with self.assertRaises(cg.QuerySyntaxError):
            cg.standing_query(base, "CREATE (a)")
        with self.assertRaisesRegex(cg.QuerySyntaxError, "nested more than 128 levels deep"):
            cg.standing_query(base, "MATCH (a) RETURN " + "(" * 5_000 + "a" + ")" * 5_000)
        with self.assertRaises(cg.InvalidValueError):
            cg.standing_query(base, "RETURN $missing")
        with self.assertRaises(cg.InvalidValueError):
            cg.standing_query(base, "MATCH (a) RETURN a", policy="eager")  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            cg.standing_query(base, "MATCH (a) RETURN a", [1])  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            cg.StandingQuery(object())  # type: ignore[arg-type]
        sq = cg.standing_query(base, "MATCH (a)-->(b) WHERE 10 / b.k > 1 RETURN a, b", policy="dynamic")
        w = base.branch()
        w.set_node_attr("b", "k", 0)
        bad = w.commit("")
        with self.assertRaises(cg.InvalidValueError) as raised:
            sq.at(bad)
        with self.assertRaises(cg.InvalidValueError) as fresh:
            cg.query(bad, sq.text)
        self.assertEqual(str(raised.exception), str(fresh.exception))
        other = cg.Graph(directed=True).commit("")
        with self.assertRaises(cg.LineageError):
            sq.at(other)
        w = base.branch()
        w.add_node("c")
        child = sq.at(w.commit(""))
        with self.assertRaises(cg.LineageError):
            child.at(base)
        with self.assertRaises(cg.IndexMismatchError):
            sq.changes(cg.standing_query(base, "MATCH (a) RETURN a"))
        with self.assertRaises(cg.LineageError):
            sq.changes(cg.standing_query(cg.Graph(directed=True).commit(""), sq.text))
        with self.assertRaises(TypeError):
            sq.changes(base)  # type: ignore[arg-type]

    def test_threads_share_a_standing_query(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes([f"n{i}" for i in range(40)])
        g.add_edges([(f"n{i}", f"n{i + 1}", 1) for i in range(39)])
        base = g.commit("")
        sq = cg.standing_query(base, "MATCH (a)-->(b)-->(c) RETURN count(*) AS paths", policy="dynamic")
        results: list[object] = []
        errors: list[BaseException] = []

        def work(k: int) -> Callable[[], None]:
            def run() -> None:
                try:
                    w = base.branch()
                    w.remove_edge(f"n{k}", f"n{k + 1}")
                    moved = sq.at(w.commit(""))
                    results.append((k, moved.result.value(), len(sq.changes(moved).removed)))
                except BaseException as e:  # pragma: no cover - reported below
                    errors.append(e)

            return run

        threads = [threading.Thread(target=work(k)) for k in range(8)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])
        # Cutting edge k of a chain removes the two-hop paths through it: one at each end.
        self.assertEqual(sorted(results), [(k, 38 - (1 if k == 0 else 2), 1) for k in range(8)])
        self.assertEqual(sq.result.value(), 38)


if __name__ == "__main__":
    unittest.main()
