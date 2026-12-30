"""What a query has returned along a history: ``query_history``."""

from __future__ import annotations

import pickle
import random
import unittest
from collections import Counter
from collections.abc import Callable
from typing import Any

import chronograph as cg
from chronograph import ontology, shacl, sparql

BOSSES = "MATCH (e {name: $name})-[:REPORTS_TO]->(boss) RETURN boss.name AS boss"


def company() -> cg.Snapshot:
    """Ann reports to Ben, then to Cleo, then to Ben again; Dan always to Cleo."""
    g = cg.Graph(directed=True)
    for name in ("Ann", "Ben", "Cleo", "Dan"):
        g.add_node(name.lower(), {"name": name})
    g.add_edge("ann", "ben", attrs={"type": "REPORTS_TO"})
    g.add_edge("dan", "cleo", attrs={"type": "REPORTS_TO"})
    g.commit("founded", timestamp=2020)
    g.remove_edge("ann", "ben")
    g.add_edge("ann", "cleo", attrs={"type": "REPORTS_TO"})
    g.commit("reorganised", timestamp=2022)
    g.set_node_attr("ben", "phone", "555")
    g.commit("a phone")
    g.remove_edge("ann", "cleo")
    g.add_edge("ann", "ben", attrs={"type": "REPORTS_TO"})
    return g.commit("back", timestamp=2025)


class QueryHistories(unittest.TestCase):
    def test_rules_entailments_and_violations(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        sparql.update(g, "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> <urn:b> } }")
        first = g.commit(timestamp=1)
        sparql.update(g, "DELETE DATA { GRAPH <urn:g> { <urn:a> <urn:p> <urn:b> } }")
        second = g.commit(timestamp=2)
        sparql.update(g, "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> <urn:c> } }")
        last = g.commit(timestamp=3)
        program = "pairs(X, Y) :- edge(X, Y)."
        shapes = shacl.Shapes("""
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            <urn:s> sh:targetNode <urn:a> ; sh:path <urn:p> ; sh:minCount 1 .
        """)

        def check_timeline(build: Callable[[cg.Snapshot], Any]) -> None:
            start, mid, end = map(build, (first, second, last))
            self.assertEqual(
                start.timeline(iter([second, second, last])),
                [start.changes(mid), mid.changes(mid), mid.changes(end)],
            )
            with self.assertRaisesRegex(cg.LineageError, first.version_id):
                start.timeline([last, first])

        check_timeline(lambda s: cg.datalog(s, program))
        check_timeline(lambda s: ontology.reasoner(s, "rdfs", graph="urn:g"))
        check_timeline(lambda s: shacl.validator(s, shapes, graph="urn:g"))

        facts = cg.datalog_history(last, program, "pairs", since=second.version_id)
        self.assertEqual(facts.columns, ("0", "1"))
        self.assertEqual([(s.row, s.since_time) for s in facts.spans], [(("urn:a", "urn:c"), 3)])
        whole = cg.datalog_history(last, program, "pairs")
        for pattern in [("urn:a", None), (None, "urn:c"), ("urn:c", None), (None, None)]:
            fitting = [s for s in whole.spans if all(p in (None, v) for p, v in zip(pattern, s.row, strict=True))]
            some = cg.datalog_history(last, program, "pairs", pattern)
            self.assertEqual(list(some.spans), fitting)
        with self.assertRaisesRegex(cg.InvalidValueError, "2"):
            cg.datalog_history(last, program, "pairs", ("urn:a",))
        triples = ontology.history(last, "rdfs", predicate="urn:p", object="urn:b", graph="urn:g")
        self.assertEqual(triples.columns, ("subject", "predicate", "object"))
        self.assertEqual([(s.row, s.until_time) for s in triples.spans], [(("urn:a", "urn:p", "urn:b"), 2)])
        rule = "t(Y, <urn:back>, X) :- t(X, <urn:p>, Y)."
        back = ontology.history(last, "rdfs", predicate="urn:back", graph="urn:g", rules=rule)
        self.assertIn((("urn:b", "urn:back", "urn:a"), 2), [(s.row, s.until_time) for s in back.spans])
        with self.assertRaisesRegex(cg.QuerySyntaxError, "node"):
            ontology.history(last, rules="node(X) :- t(X, _, _).")
        violations = shacl.history(last, shapes, graph="urn:g", policy="dynamic")
        self.assertEqual(violations.columns, ("result",))
        (span,) = violations.spans
        self.assertIsInstance(span.row[0], shacl.ValidationResult)
        self.assertEqual(span.row, tuple(shacl.validator(second, shapes, graph="urn:g").results))
        self.assertEqual((span.since_time, span.until_time), (2, 3))

    def test_every_row_has_the_versions_that_have_it(self) -> None:
        now = company()
        history = cg.query_history(now, BOSSES, {"name": "Ann"})
        self.assertEqual(history.columns, ("boss",))
        spans = [(span.row, span.since_time, span.until_time) for span in history.spans]
        self.assertEqual(spans, [(("Ben",), 2020, 2022), (("Cleo",), 2022, 2025), (("Ben",), 2025, None)])
        versions = [version for version, _, _ in now.timeline()]
        self.assertEqual([s.since for s in history.spans], [versions[0], versions[1], versions[3]])
        self.assertEqual([s.until for s in history.spans], [versions[1], versions[3], None])
        stats = history.stats
        self.assertEqual((stats["versions"], stats["incremental"], stats["evaluated"]), (4, 3, 1))
        self.assertIsNone(stats["reason"])

    def test_a_part_of_a_history(self) -> None:
        now = company()
        second = now.timeline()[1][0]
        history = cg.query_history(now, BOSSES, {"name": "Ann"}, since=second)
        self.assertEqual([(s.row[0], s.since_time) for s in history.spans], [("Cleo", 2022), ("Ben", 2025)])
        self.assertEqual(history.stats["versions"], 3)
        alone = cg.query_history(now, BOSSES, {"name": "Dan"}, since=now.version_id)
        self.assertEqual((alone.stats["versions"], alone.spans[0].since), (1, now.version_id))

    def test_it_is_the_query_on_every_version(self) -> None:
        random.seed(4)
        g = cg.Graph(directed=True)
        g.add_nodes("abcdef")
        versions = [g.commit()]
        for _ in range(60):
            u, v = random.sample("abcdef", 2)
            if g.has_edge(u, v):
                g.remove_edge(u, v)
            else:
                g.add_edge(u, v, random.randrange(3))
            versions.append(g.commit())
        place = {version.version_id: i for i, version in enumerate(versions)}
        for text in (
            "MATCH (a)-[r]->(b) RETURN b, weight(r)",
            "MATCH (a)-->(b)-->(a) RETURN a, count(*)",
            "MATCH (a) WHERE NOT (a)-->() RETURN a",
            "MATCH (a) WHERE EXISTS { MATCH (a)-->(b) WHERE NOT (b)-->() } RETURN a",
            "MATCH (a) WHERE EXISTS { MATCH (a)-->(b) WITH b WHERE NOT (b)-->() RETURN b } RETURN a",
        ):
            history = cg.query_history(versions[-1], text)
            # (A subquery with a WITH is asked again for every version.)
            self.assertEqual(history.stats["evaluated"], 61 if "WITH" in text else 1)
            for i, version in enumerate(versions):
                there = Counter(
                    span.row
                    for span in history.spans
                    if place[span.since] <= i and (span.until is None or i < place[span.until])
                )
                self.assertEqual(there, Counter(cg.query(version, text).rows), (text, i))

    def test_solutions_of_sparql(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        for year, update in (
            (2020, "INSERT DATA { :ann :boss :ben . :dan :boss :cleo }"),
            (2022, "DELETE DATA { :ann :boss :ben } ; INSERT DATA { :ann :boss :cleo }"),
            (2023, "INSERT DATA { :ben :phone 555 }"),
            (2025, "DELETE DATA { :ann :boss :cleo } ; INSERT DATA { :ann :boss :ben }"),
        ):
            sparql.update(g, "PREFIX : <urn:> " + update)
            now = g.commit(timestamp=year)
        text = "PREFIX : <urn:> SELECT ?boss ?phone { ?who :boss ?boss OPTIONAL { ?boss :phone ?phone } }"
        history = sparql.query_history(now, text, {"who": "urn:ann"})
        self.assertEqual(history.columns, ("boss", "phone"))
        spans = [(*span.row, span.since_time, span.until_time) for span in history.spans]
        phone = '"555"^^<http://www.w3.org/2001/XMLSchema#integer>'
        self.assertEqual(
            spans, [("urn:ben", None, 2020, 2022), ("urn:cleo", None, 2022, 2025), ("urn:ben", phone, 2025, None)]
        )
        self.assertEqual((history.stats["incremental"], history.stats["evaluated"]), (3, 1))
        asked = sparql.query_history(now, "ASK { <urn:ann> <urn:boss> <urn:ben> }")
        times = [(s.row, s.since_time, s.until_time) for s in asked.spans]
        self.assertEqual(times, [((), 2020, 2022), ((), 2025, None)])
        since = now.timeline()[2][0]
        self.assertEqual(len(sparql.query_history(now, text, {"who": "urn:ann"}, since=since).spans), 2)
        with self.assertRaises(cg.LineageError):
            sparql.query_history(now, text, since=company().version_id)
        with self.assertRaises(cg.QuerySyntaxError):
            sparql.query_history(now, "SELECT")

    def test_errors(self) -> None:
        now = company()
        with self.assertRaises(cg.LineageError):
            cg.query_history(now, "RETURN 1", since=cg.Graph().commit().version_id)
        sibling = now.ancestor(now.timeline()[0][0]).branch().commit()
        with self.assertRaises(cg.LineageError):
            cg.query_history(now, "RETURN 1", since=sibling.version_id)
        with self.assertRaises(cg.InvalidValueError):
            cg.query_history(now, "RETURN 1", since="yesterday")
        with self.assertRaises(cg.QuerySyntaxError) as caught:
            cg.query_history(now, "MATCH (n RETURN n")
        self.assertEqual(caught.exception.position, 9)
        # One version is enough.
        self.assertEqual(cg.query(now, "MATCH (n) WHERE n.phone IS NULL RETURN 1 AS x").column("x"), [1, 1, 1])
        with self.assertRaises(cg.InvalidValueError):
            cg.query_history(now, "MATCH (n {name: 'Ben'}) RETURN 1 / size(coalesce(n.phone, ''))")

    def test_a_history_is_a_value(self) -> None:
        now = company()
        history = cg.query_history(now, BOSSES, {"name": "Ann"})
        self.assertEqual(pickle.loads(pickle.dumps(history)), history)
        # How it came about does not count, and a version that comes back from a file has its history.
        self.assertNotEqual(cg.query_history(now, BOSSES, {"name": "Dan"}), history)
        read = cg.query_history(pickle.loads(pickle.dumps(now)), BOSSES, {"name": "Ann"})
        self.assertEqual([s.row for s in read.spans], [("Ben",)])


if __name__ == "__main__":
    unittest.main()
