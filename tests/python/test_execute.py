"""Black-box tests of ``execute``, the statements that change a workspace, in the installed
package."""

from __future__ import annotations

import threading
import unittest

import chronograph as cg


def people() -> cg.Snapshot:
    g = cg.Graph(directed=True)
    g.add_node("al", {"labels": ["Person"], "name": "Al"})
    g.add_node("bo", {"labels": ["Person"], "name": "Bo"})
    g.add_edge("al", "bo", 3, {"type": "KNOWS"})
    return g.commit("people", timestamp=1)


class Writes(unittest.TestCase):
    def test_create_returns_rows_and_counters(self) -> None:
        g = people().branch()
        r = cg.execute(
            g,
            "MATCH (a {name: $n}) CREATE (a)-[e:KNOWS {weight: 2, since: 2020}]->(c:Person:Admin {name: 'Cy'}) "
            "RETURN id(c) AS c, weight(e) AS w",
            {"n": "Al"},
        )
        self.assertIsInstance(r, cg.QueryResult)
        self.assertEqual((r.columns, list(r)), (("c", "w"), [{"c": "2", "w": 2}]))
        self.assertEqual(
            r.counters, cg.UpdateCounters(nodes_created=1, edges_created=1, properties_set=3, labels_added=2)
        )
        self.assertTrue(g.uncommitted)
        self.assertEqual(g.node_attrs("2"), {"labels": ["Person", "Admin"], "name": "Cy"})
        self.assertEqual((g.weight("al", "2"), g.edge_attrs("al", "2")), (2, {"type": "KNOWS", "since": 2020}))
        s = g.commit("cy")
        names = cg.query(s, "MATCH (:Person {name: 'Al'})-[:KNOWS]->(p) RETURN p.name AS p ORDER BY p")
        self.assertEqual(names.column("p"), ["Bo", "Cy"])

    def test_merge_set_remove_delete(self) -> None:
        g = people().branch()
        text = (
            "UNWIND ['Bo', 'Cy'] AS name MERGE (p:Person {name: name}) "
            "ON MATCH SET p.seen = true ON CREATE SET p.new = true RETURN id(p) AS p"
        )
        r = cg.execute(g, text)
        self.assertEqual(r.column("p"), ["bo", "2"])
        self.assertEqual(r.counters, cg.UpdateCounters(nodes_created=1, properties_set=3, labels_added=1))
        self.assertEqual(g.node_attrs("bo"), {"labels": ["Person"], "name": "Bo", "seen": True})
        self.assertEqual(g.node_attrs("2"), {"labels": ["Person"], "name": "Cy", "new": True})
        r = cg.execute(g, "MATCH (p:Person) SET p += {score: 1}, p:Member REMOVE p.new, p.seen")
        self.assertEqual((r.columns, r.rows), ((), ()))
        self.assertEqual(r.counters, cg.UpdateCounters(properties_set=5, labels_added=3))
        r = cg.execute(g, "MATCH (a)-[e:KNOWS]->(b) SET e.weight = weight(e) * 10, e.note = 'x' RETURN weight(e) AS w")
        self.assertEqual((r.value(), g.weight("al", "bo"), g.edge_attrs("al", "bo")["note"]), (30, 30, "x"))
        with self.assertRaisesRegex(cg.InvalidValueError, "DETACH"):
            cg.execute(g, "MATCH (p {name: 'Al'}) DELETE p")
        r = cg.execute(g, "MATCH (p {name: 'Al'}) DETACH DELETE p RETURN p")
        self.assertEqual((r.rows, r.counters), (((None,),), cg.UpdateCounters(nodes_deleted=1, edges_deleted=1)))
        self.assertEqual((g.has_node("al"), g.edge_count, g.node_count), (False, 0, 2))

    def test_errors_leave_the_workspace_unchanged(self) -> None:
        g, expected = people().branch(), people().branch()
        for w in (g, expected):
            w.add_node("pending", {"x": 1})
        failing: list[tuple[str, type[Exception]]] = [
            ("MATCH (a:Person), (b:Person) SET a.best = b.name", cg.InvalidValueError),
            ("CREATE (:Temp) WITH 1 AS one MATCH (n {name: 'Al'}) DELETE n", cg.InvalidValueError),
            ("MATCH (a {name: 'Al'}), (b {name: 'Bo'}) CREATE (a)-[:KNOWS]->(b)", cg.EdgeExistsError),
            ("CREATE (a:Temp) SET a.x = 1 / 0", cg.InvalidValueError),
            ("CREATE (a:Temp", cg.QuerySyntaxError),
            ("MERGE (n:Temp {x: null})", cg.InvalidValueError),
            ("MERGE (a:Temp)-[r:R {d: outDegree(a)}]->(b:Temp) RETURN id(a), r.d", cg.InvalidValueError),
        ]
        for text, error in failing:
            with self.subTest(text=text), self.assertRaises(error):
                cg.execute(g, text)
            self.assertEqual((g.node_count, g.edge_count, g.weight("al", "bo")), (3, 1, 3))
            self.assertEqual(g.node_attrs("al"), {"labels": ["Person"], "name": "Al"})
            self.assertEqual(g.node_attrs("pending"), {"x": 1})
        with self.assertRaises(cg.QuerySyntaxError) as caught:
            cg.execute(g, "MATCH (é) SET é.x = ")
        self.assertEqual(caught.exception.position, 20)
        with self.assertRaises(TypeError):
            cg.execute(g, "RETURN 1", {1: 2})  # type: ignore[dict-item]
        self.assertEqual(g.commit("c", timestamp=2).commit_id, expected.commit("c", timestamp=2).commit_id)

    def test_row_limit_rolls_back_writes_and_generated_ids(self) -> None:
        g, expected = people().branch(), people().branch()
        for work in (g, expected):
            work.set_node_attr("al", "pending", True)
        text = "CREATE (a:Temp) WITH a MATCH (p:Person) CREATE (a)-[:KNOWS]->(p) RETURN id(a)"
        with self.assertRaisesRegex(cg.LimitExceededError, "MATCH"):
            cg.execute(g, text, max_rows=1)
        self.assertEqual((g.node_count, g.edge_count), (2, 1))
        self.assertTrue(g.node_attrs("al")["pending"])
        self.assertEqual(cg.execute(g, text, max_rows=2).rows, cg.execute(expected, text).rows)
        self.assertEqual(g.commit("c", timestamp=2).commit_id, expected.commit("c", timestamp=2).commit_id)

    def test_nesting_is_limited(self) -> None:
        def nested(levels: int) -> str:
            return "".join(f"FOREACH (x{i} IN [1] | " for i in range(levels)) + "CREATE (:T)" + ")" * levels

        g = people().branch()
        self.assertEqual(cg.execute(g, nested(127)).counters.nodes_created, 1)
        for text in (nested(5_000), "CREATE (:T {k: " + "[" * 5_000 + "]" * 5_000 + "})"):
            with self.assertRaisesRegex(cg.QuerySyntaxError, "nested more than 128 levels deep"):
                cg.execute(g, text)
        self.assertEqual(cg.execute(g, " ".join(f"CREATE (n{i})" for i in range(5_000))).counters.nodes_created, 5_000)
        self.assertEqual(g.node_count, 5_003)

    def test_delete_takes_lists(self) -> None:
        s = cg.from_edges([("a", "b"), ("b", "c")], directed=True)
        for text, rows, deleted in [
            ("MATCH (n) WITH collect(n) AS ns DETACH DELETE ns RETURN ns", (([None] * 3,),), (3, 2)),
            ("MATCH (a)-[rs*2]->(b) DELETE rs RETURN rs, a", (([None, None], "a"),), (0, 2)),
            ("MATCH (a)-[r]->(b) DETACH DELETE [a, [null, a], r]", (), (2, 2)),
        ]:
            with self.subTest(text=text):
                g = s.branch()
                r = cg.execute(g, text)
                self.assertEqual((r.rows, (r.counters.nodes_deleted, r.counters.edges_deleted)), (rows, deleted))
                self.assertEqual((g.node_count, g.edge_count), (3 - deleted[0], 2 - deleted[1]))
        g = s.branch()
        g.add_node("pending")
        for text in (
            "MATCH (n) WITH collect(n) + [1] AS mixed DETACH DELETE mixed",
            "MATCH (n) WITH collect(n) AS ns DELETE ns",
            "MATCH (n) DELETE [1, 2]",
        ):
            with self.subTest(text=text), self.assertRaises(cg.InvalidValueError):
                cg.execute(g, text)
        self.assertEqual((g.node_count, g.edge_count), (4, 2))

    def test_foreach_forgets_what_its_iterations_delete(self) -> None:
        g = cg.Graph()
        g.add_node("a", {"old": 1})
        text = "MATCH (a) FOREACH (k IN [1, 2] | SET a.v = k DELETE CASE WHEN k = 1 THEN a END) RETURN a"
        r = cg.execute(g, text)
        self.assertEqual((r.rows, r.counters.nodes_deleted, g.node_count), (((None,),), 1, 0))
        g = cg.from_edges([("a", "b")]).branch()
        text = (
            "MATCH (a)-[r]->(b) WHERE id(a) = 'a' "
            "FOREACH (k IN [1] | DELETE r CREATE (a)-[:NEW]->(b)) SET r.note = 'old' RETURN r"
        )
        self.assertEqual(cg.execute(g, text).rows, ((None,),))
        self.assertEqual(g.commit("").edges(data=True), [("a", "b", 1, {"type": "NEW"})])

    def test_merge_matches_the_weighted_relationships_it_creates(self) -> None:
        g = cg.Graph(directed=True)
        text = "MERGE (a:A)-[r:T {weight: 3}]->(b:B) ON MATCH SET r.seen = true RETURN id(a), id(b), weight(r), r.seen"
        for seen, created in ((None, 1), (True, 0), (True, 0)):
            r = cg.execute(g, text)
            self.assertEqual((r.rows, r.counters.edges_created), ((("0", "1", 3, seen),), created))
        self.assertEqual(g.commit("").edges(data=True), [("0", "1", 3, {"type": "T", "seen": True})])
        ends = "MATCH (a:A), (b:B) "
        same = cg.execute(g, ends + "UNWIND [3, 3] AS w MERGE (a)-[r:T {weight: w}]->(b) RETURN weight(r)")
        self.assertEqual((same.rows, same.counters.edges_created), (((3,), (3,)), 0))
        with self.assertRaises(cg.EdgeExistsError):
            cg.execute(g, ends + "MERGE (a)-[:T {weight: 4}]->(b)")
        for w in (cg.Graph(), g):
            with self.assertRaisesRegex(cg.InvalidValueError, "give it once"):
                cg.execute(w, "MERGE (a:A)-[r:T {type: 'T'}]->(b:B) ON MATCH SET r.touched = true")
        self.assertNotIn("touched", g.edge_attrs("0", "1"))

    def test_replacing_maps_conflict_whatever_the_node_has(self) -> None:
        for attrs in ({}, {"x": 2}, {"y": 0, "z": 1}):
            g = cg.Graph()
            g.add_node("a", attrs)
            for text in ("UNWIND [{x: 1}, {y: 2}] AS v MATCH (n) SET n = v", "MATCH (n) SET n = {x: 1}, n.y = 2"):
                with self.subTest(attrs=attrs, text=text):
                    with self.assertRaisesRegex(cg.InvalidValueError, "conflicting SET"):
                        cg.execute(g, text)
                    self.assertEqual(g.node_attrs("a"), attrs)
            cg.execute(g, "UNWIND [{x: 1}, {x: 1}] AS v MATCH (n) SET n = v")
            self.assertEqual(g.node_attrs("a"), {"x": 1})
            cg.execute(g, "UNWIND [{y: 1}, {z: 2}] AS v MATCH (n) SET n += v")
            self.assertEqual(g.node_attrs("a"), {"x": 1, "y": 1, "z": 2})

    def test_relationship_copies_keep_the_weight(self) -> None:
        s = cg.from_edges([("a", "b", 4, {"type": "T", "weight": 7, "cost": 3})])
        for clause, weight, attrs, changes in [
            ("SET r = r", 4, {"type": "T", "weight": 7, "cost": 3}, 0),
            ("SET r += r", 4, {"type": "T", "weight": 7, "cost": 3}, 0),
            ("SET r = {cost: 2}", 4, {"type": "T", "weight": 7, "cost": 2}, 1),
            ("SET r = {weight: 5}", 5, {"type": "T", "weight": 7}, 2),
        ]:
            with self.subTest(clause=clause):
                g = s.branch()
                r = cg.execute(g, f"MATCH (a)-[r]->(b) WHERE id(a) = 'a' {clause} RETURN weight(r), r.weight")
                self.assertEqual(r.rows, ((weight, 7),))
                self.assertEqual((g.weight("a", "b"), g.edge_attrs("a", "b")), (weight, attrs))
                self.assertEqual(r.counters.properties_set, changes)
                self.assertEqual(g.uncommitted, changes > 0)

    def test_misplaced_aggregates_are_errors_whatever_the_graph(self) -> None:
        statements = [
            "MATCH (n {v: count(*)}) RETURN n",
            "MATCH (n) UNWIND collect(n) AS x RETURN x",
            "MATCH (n) SET n.v = count(*) RETURN n",
            "MATCH (n) CREATE (x {v: count(*)}) RETURN x",
            "MATCH (n) FOREACH (k IN collect(n) | DELETE k)",
        ]
        for nodes in ([], ["a"]):
            g = cg.Graph()
            g.add_nodes(nodes)
            for text in statements:
                with self.subTest(nodes=nodes, text=text), self.assertRaisesRegex(cg.InvalidValueError, "aggregate"):
                    cg.execute(g, text)
            self.assertEqual(list(g.commit("").nodes()), nodes)
            r = cg.execute(g, "MATCH (n) WITH collect(n) AS ns UNWIND ns AS x RETURN x")
            self.assertEqual(r.column("x"), nodes)

    def test_query_rejects_writes(self) -> None:
        s = people()
        for text, position in [("CREATE (n)", 0), ("MATCH (n) SET n.x = 1", 10), ("MATCH (é) DETACH DELETE é", 10)]:
            with self.subTest(text=text), self.assertRaisesRegex(cg.QuerySyntaxError, "execute") as caught:
                cg.query(s, text)
            self.assertEqual(caught.exception.position, position)

    def test_multigraph_creates_keyed_parallel_edges(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        g.add_nodes(["a", "b"])
        text = "MATCH (a {}), (b) WHERE id(a) = 'a' AND id(b) = 'b' CREATE (a)-[:R {weight: $w}]->(b)"
        for w in (4, 6):
            counters = cg.execute(g, text, {"w": w}).counters
            self.assertEqual(counters, cg.UpdateCounters(edges_created=1, properties_set=1))
        edges = g.parallel_edges("a", "b", data=True)
        self.assertEqual([(w, attrs) for _, _, _, w, attrs in edges], [(4, {"type": "R"}), (6, {"type": "R"})])
        self.assertEqual(len({key for _, _, key, _, _ in edges}), 2)
        with self.assertRaises(cg.GraphKindError):
            cg.execute(g, "MATCH (a), (b) MERGE (a)-[:R]->(b)")
        with self.assertRaises(cg.GraphKindError):
            cg.execute(g, "MATCH ()-[r]->() SET r.x = 1")
        r = cg.execute(g, "MATCH ()-[r]->() WITH DISTINCT r DELETE r")
        self.assertEqual((r.counters.edges_deleted, g.parallel_edges("a", "b")), (2, []))

    def test_same_statement_same_commit(self) -> None:
        base = people()
        text = (
            "UNWIND range(1, 5) AS i CREATE (n:T {i: i}) WITH n "
            "MATCH (p {name: 'Bo'}) MERGE (n)-[:OF]->(p) RETURN id(n)"
        )
        results, commits = [], []
        for _ in range(3):
            g = base.branch()
            results.append(cg.execute(g, text))
            s = g.commit("t", timestamp=2)
            commits.append((s.commit_id, s.content_digest()))
        self.assertEqual(results[0], results[1])
        self.assertEqual(results[0], results[2])
        self.assertEqual(len(set(commits)), 1)

    def test_concurrent_statements_are_serialized(self) -> None:
        g = cg.Graph()
        errors: list[BaseException] = []

        def work(worker: int) -> None:
            try:
                for _ in range(10):
                    cg.execute(g, "UNWIND range(1, 5) AS i CREATE (:T {worker: $w, i: i})", {"w": worker})
            except BaseException as e:  # pragma: no cover - reported below
                errors.append(e)

        threads = [threading.Thread(target=work, args=(w,)) for w in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])
        r = cg.query(g.commit(), "MATCH (n:T) RETURN count(*) AS c, count(DISTINCT id(n)) AS ids, min(id(n)) AS lo")
        self.assertEqual(r.rows, ((200, 200, "0"),))


if __name__ == "__main__":
    unittest.main()
