"""Standing SPARQL on installed snapshots, with rdflib as an independent oracle."""

from __future__ import annotations

import collections
import copy
import datetime
import pickle
import random
import unittest
from concurrent.futures import ThreadPoolExecutor
from typing import Any, cast

import chronograph as cg
from _cases import some
from chronograph import rdf, sparql

try:
    import rdflib
except ImportError:
    rdflib = None  # type: ignore[assignment]


def change(base: cg.Snapshot, text: str) -> cg.Snapshot:
    work = base.branch()
    sparql.update(work, text)
    return work.commit()


class Standing(unittest.TestCase):
    def test_parameters_projection_and_versions(self) -> None:
        now = datetime.datetime(2026, 12, 29, tzinfo=datetime.UTC)
        root = rdf.parse("<urn:a> <urn:age> 41 .", "turtle")
        text = "SELECT ?who (YEAR(NOW()) AS ?year) { ?who <age> ?n FILTER(?n > ?min) } ORDER BY ?who"
        base = "http://example.org/"
        q = sparql.standing_query(root, text, {"min": 30}, base=base, now=now, policy="dynamic")
        self.assertIsInstance(q, sparql.StandingQuery)
        self.assertEqual((q.mode, q.policy, len(q), q.text), ("build", "dynamic", 0, text))
        self.assertEqual(q.params, {"min": rdf.literal(30)})
        child = change(root, "INSERT DATA { <urn:b> <http://example.org/age> 38 }")
        next_query = q.at(child)
        self.assertEqual(next_query.variables, ("who", "year"))
        self.assertEqual(next_query.result, sparql.query(child, text, q.params, base=base, now=now))
        self.assertEqual(next_query.result, sparql.Solutions(("who", "year"), (("urn:b", rdf.literal(2026)),)))
        self.assertEqual(next_query.version_id, next_query.snapshot.version_id)
        self.assertIs(next_query.result, next_query.result)
        self.assertEqual(next_query.mode, "incremental")
        self.assertEqual(next_query.stats["added_rows"], 1)
        self.assertIsNone(next_query.stats["reason"])
        off = change(child, "DELETE DATA { <urn:b> <http://example.org/age> 38 }")
        line = q.timeline(v for v in [child, child, off])
        self.assertEqual(line[0].added, line[2].removed)
        self.assertEqual(line[1].added.rows, ())
        self.assertEqual(q.changes(next_query), line[0])
        self.assertEqual(next_query.at(off).result, q.result)
        rebuilt = next_query.with_policy("conservative").at(off)
        self.assertEqual(rebuilt.mode, "rebuild")
        self.assertIn("removed", rebuilt.stats["reason"] or "")
        self.assertEqual(next_query.policy, "dynamic")
        self.assertRegex(
            repr(q), r"^sparql\.StandingQuery\(version_id='[^']+', rows=0, mode='build', policy='dynamic', "
        )
        self.assertIs(copy.copy(q), q)
        self.assertIs(copy.deepcopy([q])[0], q)
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            with self.assertRaisesRegex(TypeError, "^cannot pickle 'StandingQuery' object$"):
                pickle.dumps(q, protocol)

    def test_ask_and_fallbacks(self) -> None:
        base = rdf.parse("", "nt")
        target = change(base, "INSERT DATA { <urn:a> <urn:p> 1 }")
        live = sparql.standing_query(base, "ASK { ?s <urn:p> ?o }")
        self.assertIs(live.result, False)
        before, after = live, live.at(target)
        self.assertIs(after.result, True)
        self.assertEqual(before.changes(after).added, sparql.Solutions((), ((),)))
        self.assertEqual(after.changes(before).removed, sparql.Solutions((), ((),)))
        for query in ("SELECT * { ?x <urn:p>* ?y }", "SELECT (RAND() AS ?r) {}"):
            q = sparql.standing_query(base, query, seed=72)
            self.assertFalse(q.maintained)
            next_query = q.at(target)
            self.assertEqual(next_query.result, sparql.query(target, query, seed=72))
            self.assertEqual(next_query.mode, "rebuild")
            self.assertTrue(next_query.stats["reason"])

    def test_errors_and_reuse(self) -> None:
        base = rdf.parse("<urn:a> <urn:p> 1 .", "turtle")
        text = "SELECT * { ?s ?p ?o }"
        limited = sparql.standing_query(base, text, max_solutions=1)
        child = change(base, "INSERT DATA { <urn:b> <urn:p> 2 }")
        with self.assertRaises(cg.LimitExceededError):
            limited.at(child)
        self.assertEqual(limited.result, sparql.query(base, text))
        same = limited.changes(sparql.standing_query(base, text))
        self.assertEqual((same.added.rows, same.removed.rows), ((), ()))
        with self.assertRaises(cg.IndexMismatchError):
            limited.changes(sparql.standing_query(base, text, max_solutions=1, now="2026-01-01T00:00:00Z"))
        with self.assertRaises(cg.LineageError):
            limited.at(rdf.parse("", "nt"))
        with self.assertRaises(cg.InvalidValueError):
            limited.with_policy(cast(Any, "later"))
        with self.assertRaises(TypeError):
            limited.changes(cast(Any, cg.standing_query(base, "RETURN 1")))
        with self.assertRaises(cg.GraphKindError):
            sparql.standing_query(cg.Graph().commit(), text)
        with self.assertRaises(cg.InvalidValueError):
            sparql.standing_query(base, "DESCRIBE <urn:a>")
        with self.assertRaises(TypeError):
            sparql.standing_query(base, "ASK {}", seed=True)
        for query in ("# 雨\nSELECT ?x { ?x", "SELECT ?x { ?x ?p ?o } GROUP BY ?o"):
            with self.assertRaises(cg.QuerySyntaxError) as first:
                sparql.query(base, query)
            with self.assertRaises(cg.QuerySyntaxError) as second:
                sparql.standing_query(base, query)
            self.assertEqual(first.exception.position, second.exception.position)
            self.assertEqual(str(first.exception), str(second.exception))

    def test_branches_can_advance_concurrently(self) -> None:
        base = rdf.parse("<urn:a> <urn:p> <urn:b> .", "nt")
        q = sparql.standing_query(base, "SELECT ?s (COUNT(*) AS ?n) { ?s <urn:p> ?o } GROUP BY ?s")
        children = [change(base, f"INSERT DATA {{ <urn:{n}> <urn:p> <urn:a> }}") for n in range(24)]
        with ThreadPoolExecutor(max_workers=4) as pool:
            siblings = list(pool.map(q.at, children))
        for i, index in enumerate(siblings):
            self.assertEqual(index.result, sparql.query(children[i], q.text))
            self.assertEqual(index.changes(siblings[i - 1]).removed.column("s"), [f"urn:{i}"])
        self.assertEqual(len(q), 1)

    @unittest.skipIf(rdflib is None, "rdflib is not installed")
    def test_against_rdflib_on_changing_graphs(self) -> None:
        rng = random.Random(724)
        data = [f"<urn:{i}> <urn:{p}> <urn:{j}> ." for i in range(6) for p in "pq" for j in range(6)]
        queries = [
            "SELECT ?x ?z { ?x <urn:p> ?y . ?y <urn:q> ?z }",
            "SELECT ?x ?z { ?x <urn:p> ?y OPTIONAL { ?y <urn:q> ?z FILTER(?z != ?x) } }",
            "SELECT ?x { ?x <urn:p> ?y FILTER NOT EXISTS { ?y <urn:q> ?x } }",
            "SELECT DISTINCT ?x { { ?x <urn:p> ?y } UNION { ?y <urn:q> ?x } }",
            "SELECT ?x (COUNT(*) AS ?n) { ?x <urn:q> ?y } GROUP BY ?x",
        ]
        v = rdf.parse("", "nt")
        standing = [sparql.standing_query(v, q, policy="dynamic") for q in queries]
        for _ in range(some(30)):
            text = "\n".join(rng.sample(data, 18))
            other = rdflib.Graph()
            other.parse(data=text, format="nt")
            g = v.branch()
            rdf.load_into(g, text, "nt")
            v = g.commit()
            for i, previous in enumerate(standing):
                index = previous.at(v)
                self.assertEqual(index.mode, "incremental")
                actual = index.result
                assert isinstance(actual, sparql.Solutions)
                want: collections.Counter[tuple[str | None, ...]] = collections.Counter()
                for row in other.query(queries[i]):
                    assert not isinstance(row, bool)
                    want[tuple(None if t is None else str(t) for t in row)] += 1
                got = collections.Counter(
                    tuple(None if t is None else str(rdf.value(t)) if t.startswith('"') else t for t in row)
                    for row in actual.rows
                )
                self.assertEqual(got, want, queries[i])
                standing[i] = index
