"""Random queries of ``chronograph.query`` against a naive interpreter that follows docs/query.md, and what moves
through versions against a query on each of them.

``crates/chronograph-core/tests/query_model.rs`` does this for statements that change a graph. Here it is about reading:
three-valued logic, lists and their local names, patterns of any length, ``EXISTS``, grouping, and names that come back
or hide each other after a projection.
"""

from __future__ import annotations

import bisect
import collections
import random
import unittest
from collections.abc import Sequence
from typing import Any

import chronograph as cg
from _cases import seeds
from _cypher_model import (
    IDS,
    Generator,
    Model,
    PropertyGraph,
    QueryError,
    distinct,
    returned,
    write_query,
)


def stored(graph: PropertyGraph) -> cg.Graph:
    g = cg.Graph(directed=graph.directed, multigraph=graph.multigraph)
    for node, attributes in graph.nodes.items():
        g.add_node(node, attributes)
    for (u, v), (weight, attributes) in graph.edges.items():
        if graph.multigraph:
            g.add_parallel_edges([(u, v, key, edge["weight"], edge["attrs"]) for key, edge in attributes.items()])
        else:
            g.add_edge(u, v, weight, attributes)
    return g


def content(snapshot: cg.Snapshot) -> PropertyGraph:
    graph = PropertyGraph(snapshot.directed)
    graph.nodes = {node: snapshot.node_attrs(node) for node in snapshot.nodes()}
    for u, v, weight in snapshot.edges():
        graph.edges[graph.key(u, v)] = (weight, snapshot.edge_attrs(u, v))
    return graph


def exact(rows: Sequence[Sequence[Any]]) -> list[str]:
    """Rows in which ``1``, ``1.0`` and ``True`` differ."""
    return [repr([*row]) for row in rows]


def answer(snapshot: cg.Snapshot, text: str, max_rows: int | None = None) -> list[str] | tuple[type, str]:
    try:
        return exact(cg.query(snapshot, text, max_rows=max_rows).rows)
    except cg.ChronographError as e:
        return (type(e), str(e))


def enough(snapshot: cg.Snapshot, text: str, max_rows: int) -> bool:
    """Whether a query does not fail because of this row limit."""
    found = answer(snapshot, text, max_rows)
    return not (isinstance(found, tuple) and found[0] is cg.LimitExceededError)


def fruitful(generator: Generator, snapshot: cg.Snapshot) -> str:
    """The text of a random query, if possible one that returns rows."""
    for _ in range(4):
        text = write_query(generator.query())
        if answer(snapshot, text):
            break
    return text


def change(generator: Generator, work: cg.Graph) -> None:
    """One edit of the nodes, edges and attributes that the queries read."""
    rng = generator.rng
    nodes = [node for node in IDS if work.has_node(node)]
    what = generator.pick(node=20, drop=8, edge=30, cut=12, attribute=22, detail=10) if nodes else "node"
    u, v = (rng.choice(nodes), rng.choice(nodes)) if nodes else ("", "")
    if what == "node":
        new = [node for node in IDS if node not in nodes]
        if new:
            work.add_node(rng.choice(new), generator.node_attributes())
    elif what == "drop":
        work.remove_node(u)
    elif what == "attribute":
        key = rng.choice(["x", "y", "s", "l", "label", "labels"])
        value = generator.node_attributes().get(key)
        if value is not None:
            work.set_node_attr(u, key, value)
        elif key in work.node_attrs(u):
            work.del_node_attr(u, key)
    elif not work.has_edge(u, v):
        work.add_edge(u, v, rng.randint(0, 4), generator.edge_attributes())
    elif what == "cut":
        work.remove_edge(u, v)
    elif what == "detail":
        work.set_edge_attr(u, v, "x", rng.randint(0, 3))
    else:
        work.set_weight(u, v, rng.randint(0, 4))


def history(generator: Generator, length: int, *, branches: bool = True) -> list[tuple[cg.Snapshot, int]]:
    """Versions with random changes, each with the position of its parent (-1 for the first version)."""
    rng = generator.rng
    versions = [(stored(generator.graph()).commit(), -1)]
    for _ in range(length - 1):
        parent = rng.randrange(len(versions)) if branches and generator.chance(0.2) else len(versions) - 1
        work = versions[parent][0].branch()
        for _ in range(rng.choice([0, 1, 1, 2, 3, 6])):
            change(generator, work)
        versions.append((work.commit(), parent))
    return versions


class AgainstTheGuide(unittest.TestCase):
    def test_smallest_row_limit(self) -> None:
        for seed in seeds(1000):
            generator = Generator(random.Random(seed), exhaustive=True)
            graph = generator.graph()
            model = Model(graph)
            clauses = generator.query()
            text = write_query(clauses)
            try:
                rows = model.rows(clauses, [{}])
            except QueryError:
                continue
            peak = model.peak_rows
            snapshot = stored(graph).commit()
            want = exact([[returned(x) for x in row] for row in rows])
            with self.subTest(seed=seed, text=text, peak=peak):
                self.assertEqual(exact(cg.query(snapshot, text, max_rows=peak).rows), want)
                if peak:
                    with self.assertRaises(cg.LimitExceededError):
                        cg.query(snapshot, text, max_rows=peak - 1)

    def test_random_queries(self) -> None:
        kinds: collections.Counter[str] = collections.Counter()
        for seed in seeds(4000):
            generator = Generator(random.Random(seed))
            graph = generator.graph(multigraph=seed % 5 == 0)
            snapshot = stored(graph).commit()
            for _ in range(2):
                width = generator.rng.randint(1, 2) if generator.chance(0.12) else None
                parts = [generator.query(width) for _ in range(2 if width else 1)]
                union = generator.rng.choice(["UNION", "UNION ALL"])
                text = f" {union} ".join(map(write_query, parts))
                kind = f"directed={graph.directed}, multigraph={graph.multigraph}"
                context = f"seed {seed}, {kind}\n{graph.nodes}\n{graph.edges}\n{text}"
                try:
                    rows = [row for part in parts for row in Model(graph).rows(part, [{}])]
                except QueryError:
                    self.assertIsInstance(answer(snapshot, text), tuple, context)
                    kinds["error"] += 1
                    continue
                kinds["multigraph"] += graph.multigraph and bool(rows)
                if width and union == "UNION":
                    rows = distinct(rows)
                want = exact([[returned(x) for x in row] for row in rows])
                self.assertEqual(answer(snapshot, text), want, context)
                kinds["rows" if rows else "none"] += 1
        self.assertGreater(kinds["rows"], kinds["none"] // 3, kinds)
        self.assertTrue(kinds["multigraph"], kinds)

    def test_plans_count_what_the_model_counts(self) -> None:
        for seed in seeds(300):
            generator = Generator(random.Random(seed))
            graph = generator.graph()
            snapshot = stored(graph).commit()
            context = f"seed {seed}, directed={graph.directed}\n{graph.nodes}\n{graph.edges}"
            nodes = len(graph.nodes)
            plan = cg.explain(snapshot, "MATCH (a)-->(b)-->(c) RETURN a, b, c", run=True)
            match, _ = plan.steps
            hops = [(a, b, key) for a in graph.nodes for b, key in graph.neighbors(a, "out")]
            ends = [len(graph.neighbors(b, "out")) for _, b, _ in hops]
            paths = sum(key != other for _, b, key in hops for _, other in graph.neighbors(b, "out"))
            counts = [(step.rows, step.tried) for step in match.steps]
            self.assertEqual(counts, [(nodes, nodes), (len(hops), len(hops)), (paths, sum(ends))], context)
            self.assertEqual(match.rows, paths, context)

            text = write_query(generator.query())
            want = answer(snapshot, text)
            if isinstance(want, tuple):
                kind: type[Exception] = want[0]
                with self.assertRaises(kind) as caught:
                    cg.explain(snapshot, text, run=True)
                self.assertEqual(str(caught.exception), want[1], f"{context}\n{text}")
                continue
            # (On a version of its own: a query can leave an index, and then the plan is another one.)
            other = stored(graph).commit()
            planned = cg.explain(other, text)
            self.assertIsNone(planned.steps[-1].rows)
            self.assertEqual(cg.explain(other, text, run=True).steps[-1].rows, len(want), f"{context}\n{text}")
            # What explaining needed is not there for the queries after it.
            self.assertEqual(cg.explain(other, text), planned, f"{context}\n{text}")
            self.assertEqual(answer(other, text), want, f"{context}\n{text}")

    def follow(self, cases: int, *, failing: bool, limited: bool = False) -> collections.Counter[str]:
        """Moves standing queries through random histories, and counts how they got to the answers.

        With ``limited`` there is a row limit around what one of the versions needs."""
        kinds: collections.Counter[str] = collections.Counter()
        for seed in seeds(cases):
            generator = Generator(random.Random(seed), failing=failing, maintained=limited)
            versions = history(generator, 6)
            text = fruitful(generator, versions[-1][0])
            limit = None
            if limited:
                some = generator.rng.choice(versions)[0]
                least = bisect.bisect_left(range(1000), True, key=lambda n: enough(some, text, n))
                limit = max(least + generator.rng.choice([-1, 0, 0, 1, 4]), 0)
            fresh = [answer(snapshot, text, limit) for snapshot, _ in versions]
            followed: list[cg.StandingQuery | None] = []
            for i, (snapshot, parent) in enumerate(versions):
                policy = generator.rng.choice(["dynamic", "dynamic", "conservative"])
                context = f"seed {seed}, version {i}, {policy}, max_rows={limit}\n{text}"
                before = followed[parent] if parent >= 0 else None
                try:
                    if before is None:
                        now = cg.standing_query(snapshot, text, policy=policy, max_rows=limit)  # type: ignore[arg-type]
                    else:
                        now = before.with_policy(policy).at(snapshot)  # type: ignore[arg-type]
                except cg.ChronographError as e:
                    self.assertEqual((type(e), str(e)), fresh[i], context)
                    followed.append(None)
                    kinds["error"] += 1
                    continue
                followed.append(now)
                kinds[now.mode if now.maintained else "not maintained"] += 1
                self.assertEqual(exact(now.result.rows), fresh[i], context)
                j = generator.rng.randrange(i + 1)
                other = followed[j]
                if other is not None:
                    delta = other.changes(now)
                    old, new = (collections.Counter(fresh[k]) for k in (j, i))
                    self.assertEqual(collections.Counter(exact(delta.added.rows)), new - old, context)
                    self.assertEqual(collections.Counter(exact(delta.removed.rows)), old - new, context)
        return kinds

    def test_standing_queries_follow_random_histories(self) -> None:
        kinds = self.follow(500, failing=False)
        self.assertGreater(kinds["incremental"], kinds["rebuild"], kinds)

    def test_standing_queries_raise_the_errors_of_fresh_ones(self) -> None:
        kinds = self.follow(2000, failing=True)
        self.assertTrue(kinds["error"] and kinds["incremental"], kinds)

    def test_standing_queries_with_a_row_limit_follow_random_histories(self) -> None:
        kinds = self.follow(1000, failing=False, limited=True)
        self.assertGreater(kinds["incremental"], kinds["not maintained"], kinds)
        self.assertTrue(kinds["error"] and kinds["not maintained"], kinds)

    def test_standing_queries_are_maintained_exactly_within_the_row_limit(self) -> None:
        kinds: collections.Counter[str] = collections.Counter()
        for seed in seeds(500):
            generator = Generator(random.Random(seed), exhaustive=True, maintained=True)
            versions = history(generator, 6)
            clauses = generator.query()
            text = write_query(clauses)
            peaks = []
            try:
                for snapshot, _ in versions:
                    model = Model(content(snapshot))
                    model.rows(clauses, [{}])
                    peaks.append(model.peak_rows)
            except QueryError:
                continue
            # (Not 0: an aggregate of no rows gives a row, which counts here even if a SKIP drops it.)
            limit = max(generator.rng.choice(peaks), 1)
            followed: list[cg.StandingQuery | None] = []
            for i, (snapshot, parent) in enumerate(versions):
                context = f"seed {seed}, version {i}, max_rows={limit}, needed: {peaks}\n{text}"
                before = followed[parent] if parent >= 0 else None
                try:
                    if before is None:
                        now = cg.standing_query(snapshot, text, policy="dynamic", max_rows=limit)
                    else:
                        now = before.at(snapshot)
                except cg.LimitExceededError:
                    self.assertGreater(peaks[i], limit, context)
                    followed.append(None)
                    kinds["error"] += 1
                    continue
                self.assertLessEqual(peaks[i], limit, context)
                self.assertTrue(now.maintained, context)
                self.assertEqual(exact(now.result.rows), answer(snapshot, text), context)
                followed.append(now)
                kinds[now.mode] += 1
        self.assertGreater(kinds["incremental"], kinds["rebuild"], kinds)
        self.assertTrue(kinds["error"], kinds)

    def test_histories_are_the_answers_of_every_version(self) -> None:
        kinds: collections.Counter[str] = collections.Counter()
        for seed in seeds(500):
            generator = Generator(random.Random(seed), failing=seed % 2 == 1)
            versions = [snapshot for snapshot, _ in history(generator, generator.rng.randint(1, 8), branches=False)]
            text = fruitful(generator, versions[-1])
            answers = [answer(snapshot, text) for snapshot in versions]
            if any(isinstance(rows, tuple) for rows in answers):
                with self.assertRaises(cg.ChronographError):
                    cg.query_history(versions[-1], text)
                kinds["error"] += 1
                continue
            place = {snapshot.version_id: i for i, snapshot in enumerate(versions)}
            spans = cg.query_history(versions[-1], text).spans
            for i, rows in enumerate(answers):
                valid = [s.row for s in spans if place[s.since] <= i and (s.until is None or i < place[s.until])]
                self.assertEqual(collections.Counter(exact(valid)), collections.Counter(rows), f"seed {seed}\n{text}")
            # A span is as long as it can be: none begins where another one with the same row ends.
            ends = collections.Counter((repr([*s.row]), s.until) for s in spans)
            begins: collections.Counter[tuple[str, str | None]] = collections.Counter(
                (repr([*s.row]), s.since) for s in spans
            )
            self.assertFalse(ends & begins, f"seed {seed}\n{text}")
            kinds["spans" if spans else "none"] += 1
        self.assertGreater(kinds["spans"], kinds["none"], kinds)


if __name__ == "__main__":
    unittest.main()
