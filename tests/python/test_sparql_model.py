"""Random queries of :mod:`chronograph.sparql` against a naive evaluator that follows the Recommendation, and what moves
through versions against a query on each of them.

rdflib, the judge of ``test_sparql.py``, has mistakes of its own in the corners of the language, so the comparison with
it stays clear of them. This one does not: errors, unbound variables, ill-typed literals, filters that see variables of
another group and values that are equal without looking alike are what the random queries are made of.
"""

from __future__ import annotations

import collections
import random
import unittest
from typing import Any

import chronograph as cg
from _cases import seeds
from _sparql_model import Dataset, Generator, Model, TooMuch, position, write_dataset, write_query, write_term
from chronograph import rdf, sparql

Rows = collections.Counter[tuple[Any, ...]]
TYPE = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type"


def stored(text: str) -> tuple[cg.Snapshot, Dataset]:
    """A snapshot of a document, and its content with the blank nodes as they are named there."""
    snapshot = rdf.parse(text, "nquads")
    data: Dataset = {}
    for quad in rdf.parse_dataset(rdf.serialize(snapshot, "nquads"), "nquads"):
        data.setdefault(quad.graph, set()).add((quad.subject, quad.predicate, quad.object))
    return snapshot, data


def comparable(query: dict[str, Any], rows: Any) -> Rows:
    """Rows as a multiset. ``MIN`` and ``MAX`` stand for their value: which of equal ones comes first is not defined."""
    values = {
        i for i, (_, e) in enumerate(query["items"]) if e is not None and e[0] == "aggregate" and e[1] in ("MIN", "MAX")
    }
    return collections.Counter(
        tuple(position(t) if t is not None and i in values else t for i, t in enumerate(row)) for row in rows
    )


def answer(snapshot: cg.Snapshot, text: str, options: dict[str, Any]) -> tuple[Any, ...]:
    """The rows of a query in order, or its error."""
    try:
        return rows_of(sparql.query(snapshot, text, **options))
    except cg.ChronographError as e:
        return (type(e), str(e))


def rows_of(result: Any) -> tuple[Any, ...]:
    return ((), ((),) * result) if isinstance(result, bool) else (result.variables, result.rows)


def fruitful(generator: Generator, snapshot: cg.Snapshot) -> str:
    """The text of a random query, if possible one that has solutions."""
    for _ in range(4):
        text = write_query(generator.query())
        if answer(snapshot, text, {})[1]:
            break
    return text


def history(generator: Generator, length: int, *, merges: bool = False) -> list[tuple[cg.Snapshot, int]]:
    """Versions with random changes, each with the position of its first parent (-1 for the first version)."""
    rng = generator.rng
    datasets = [generator.dataset(), generator.dataset()]
    facts = [(name, triple) for data in datasets for name, triples in data.items() for triple in sorted(triples)]
    work = cg.Graph(directed=True, multigraph=True)
    rdf.load_into(work, write_dataset(datasets[0]), "nquads")
    versions = [(work.commit("first", timestamp=100), -1)]

    def change(base: cg.Snapshot, message: str) -> cg.Snapshot:
        work = base.branch()
        for _ in range(rng.choice([0, 1, 1, 1, 2, 4])):
            name, triple = rng.choice(facts)
            pattern = " ".join(map(write_term, triple)) + " ."
            if name is not None:
                pattern = f"GRAPH {write_term(name)} {{ {pattern} }}"
            if "_:" in pattern:
                # Every request makes blank nodes of its own. A blank node cannot name a graph in an update.
                if name is None or not name.startswith("_:"):
                    sparql.update(work, f"INSERT DATA {{ {pattern} }}")
            else:
                sparql.update(work, f"{rng.choice(['INSERT', 'INSERT', 'DELETE'])} DATA {{ {pattern} }}")
        return work.commit(message, timestamp=rng.choice([None, 101 + len(versions)]))

    for i in range(1, length):
        parent = len(versions) - 1 if merges or rng.random() < 0.7 else rng.randrange(len(versions))
        version = change(versions[parent][0], f"change {i}")
        if merges and rng.random() < 0.2:
            side = change(rng.choice(versions)[0], f"beside {i}")
            version = cg.merge(version, side, "merge", implied_nodes=True, resolve="ours")
        versions.append((version, parent))
    return versions


class AgainstTheRecommendation(unittest.TestCase):
    def test_delete_where_keeps_empty_graph_conditions(self) -> None:
        data = "<urn:g> <urn:p> <urn:o> .\n<urn:h> <urn:p> <urn:o> .\n"
        for extra, expected in [("", 0), ("<urn:s> <urn:p> <urn:o> <urn:g> .", 2)]:
            snapshot = rdf.parse(data + extra, "nquads")
            for name, count in [("<urn:g>", expected), ("?g", min(expected, 1))]:
                pattern = f"{{ ?g ?p ?o . GRAPH {name} {{}} }}"
                for template in ["", pattern]:
                    g = snapshot.branch()
                    self.assertEqual(sparql.update(g, f"DELETE {template} WHERE {pattern}").deleted, count)
                    self.assertEqual(len(rdf.triples(g.commit())), 2 - count)

    def test_adjacent_strings(self) -> None:
        snapshot = rdf.parse("", "nt")
        for q in ["'", '"']:
            long = q * 3 + "a" + q * 3
            for text in ["", "b"]:
                query = f"SELECT ?v {{ VALUES ?v {{ {long}{q}{text}{q} }} }}"
                result = sparql.query(snapshot, query)
                assert isinstance(result, sparql.Solutions)
                self.assertEqual(result.rows, (('"a"',), (f'"{text}"',)))
            with self.assertRaises(cg.QuerySyntaxError):
                sparql.query(snapshot, f"SELECT ?v {{ VALUES ?v {{ {long}{q} }} }}")

    def test_graph_presence_needs_a_triple(self) -> None:
        query = "ASK { GRAPH <urn:g> {} }"
        selective = "ASK { GRAPH <urn:g> { ?s <urn:other> ?o } }"
        for subject, key in [("urn:s", "bad urn:g"), ('"literal"', "urn:p urn:g")]:
            g = cg.Graph(multigraph=True)
            g.add_node("urn:s")
            if subject != "urn:s":
                g.add_node(subject)
            base = g.commit()
            standing = sparql.standing_query(base, query)
            g.add_parallel_edge(subject, "urn:s", key=key)
            bad = g.commit()
            self.assertFalse(sparql.query(bad, selective))
            self.assertFalse(sparql.standing_query(base, selective).at(bad).result)
            with self.assertRaises(cg.InvalidValueError) as error:
                rdf.graphs(bad)
            with self.assertRaises(cg.InvalidValueError):
                sparql.query(bad, query)
            with self.assertRaises(cg.InvalidValueError):
                standing.at(bad)
            with self.assertRaises(cg.InvalidValueError) as create:
                sparql.update(g, "CREATE GRAPH <urn:g>")
            self.assertEqual(str(create.exception), str(error.exception))
            g.add_parallel_edge("urn:s", "urn:s", key="urn:other urn:g")
            valid = g.commit()
            self.assertTrue(sparql.query(valid, selective))
            self.assertTrue(sparql.standing_query(base, selective).at(valid).result)
            standing = standing.at(valid)
            self.assertTrue(standing.result)
            self.assertTrue(sparql.query(valid, query))
            g.remove_parallel_edge("urn:s", "urn:s", "urn:other urn:g")
            invalid = g.commit()
            with self.assertRaises(cg.InvalidValueError):
                standing.at(invalid)
            with self.assertRaises(cg.InvalidValueError):
                sparql.query(invalid, query)
            g.remove_parallel_edge(subject, "urn:s", key)
            empty = g.commit()
            self.assertFalse(standing.at(empty).result)
            self.assertFalse(sparql.query(empty, query))

    def test_unknown_function_checks_grouped_names(self) -> None:
        snapshot = rdf.parse("", "nt")
        query = "SELECT (<urn:f>(?x) AS ?v) { ?x ?y ?z } GROUP BY ?y"
        with self.assertRaises(cg.QuerySyntaxError):
            sparql.query(snapshot, query)
        result = sparql.query(snapshot, query.replace("(?x)", "(?y)"))
        assert isinstance(result, sparql.Solutions)
        self.assertEqual(result.rows, ())

    def test_silent_service_names_are_in_scope(self) -> None:
        snapshot = rdf.parse("", "nt")
        query = "SELECT ?v { SERVICE SILENT <urn:s> { ?v ?p ?o } BIND(1 AS ?v) }"
        with self.assertRaises(cg.QuerySyntaxError):
            sparql.query(snapshot, query)
        result = sparql.query(snapshot, query.replace("AS ?v", "AS ?w"))
        assert isinstance(result, sparql.Solutions)
        self.assertEqual(result.rows, ((None,),))

    def test_exists_path_end_depth(self) -> None:
        snapshot = rdf.parse("", "nt")
        term = "<<( <urn:s> <urn:p> ?x )>>"
        for left, right in [(term, "?z"), ("?z", term)]:
            query = f"ASK {{ FILTER EXISTS {{ {left} <urn:v>? {right} }} }}"
            x = "<<( <urn:a> <urn:p> " * 63 + "<urn:x>" + " )>>" * 63
            self.assertTrue(sparql.query(snapshot, query, {"x": x}))
            with self.assertRaises(cg.LimitExceededError):
                sparql.query(snapshot, query, {"x": f"<<( <urn:a> <urn:p> {x} )>>"})
        # No triple has an object that nests deeper, so a pattern with one matches nothing.
        for pattern in [f"?s ?q {term}", f"FILTER EXISTS {{ ?s ?q {term} }}"]:
            query, deep = f"ASK {{ {pattern} }}", {"x": f"<<( <urn:a> <urn:p> {x} )>>"}
            self.assertFalse(sparql.query(snapshot, query, deep))
            self.assertFalse(sparql.standing_query(snapshot, query, deep).result)

    def test_random_queries(self) -> None:
        kinds: collections.Counter[str] = collections.Counter()
        for seed in seeds(4000):
            rng = random.Random(seed)
            generator = Generator(rng)
            snapshot, data = stored(write_dataset(generator.dataset()))
            query = generator.query()
            text = write_query(query)
            try:
                solutions = Model(data).select(query)
            except TooMuch:
                kinds["too much"] += 1
                continue
            names = [name for name, _ in query["items"]]
            want = comparable(query, (tuple(map(s.get, names)) for s in solutions))
            result = sparql.query(snapshot, text)
            assert isinstance(result, sparql.Solutions)
            got = comparable(query, result.rows)
            self.assertEqual(got, want, f"seed {seed}\n{rdf.serialize(snapshot, 'nquads')}\n{text}")
            if "limit" in query:
                kinds["in order"] += 1
                self.assertEqual([*result.rows], [tuple(map(s.get, names)) for s in solutions], f"seed {seed}\n{text}")
            kinds["solutions" if want else "none"] += 1
        self.assertGreater(kinds["solutions"], sum(kinds.values()) // 5, kinds)
        self.assertLess(kinds["too much"], sum(kinds.values()) // 20, kinds)

    def test_plans_count_what_the_model_counts(self) -> None:
        compared = 0
        for seed in seeds(300):
            rng = random.Random(seed)
            generator = Generator(rng)
            snapshot, data = stored(write_dataset(generator.dataset()))
            facts = [f for f in sorted(data.get(None, ())) if not any(t.startswith(("_:", '"', "<<")) for t in f)]
            if facts:
                # Patterns that some triples fit, with variables that they may share.
                patterns: dict[str, Any] = {}
                for _ in range(3):
                    terms = [
                        ("var", rng.choice("xyz")) if rng.random() < 0.6 else ("const", t) for t in rng.choice(facts)
                    ]
                    patterns[" ".join(f"?{t}" if kind == "var" else f"<{t}>" for kind, t in terms)] = terms
                plan = sparql.explain(snapshot, f"SELECT * {{ {' . '.join(patterns)} }}", run=True)
                steps = [step for step in plan.steps if step.kind == "triple"]
                self.assertEqual({step.part.replace(" a ", f" <{TYPE}> ") for step in steps}, {*patterns})
                model, ordered = Model(data), []
                for step in steps:
                    ordered.append(patterns[step.part.replace(" a ", f" <{TYPE}> ")])
                    want = len(model.pattern(("triples", ordered), None))
                    self.assertEqual(step.rows, want, f"seed {seed}\n{plan}")
                    compared += want > 0
                    if want == 0:
                        break
                if steps[0].access == "all triples":
                    self.assertEqual(steps[0].tried, len(data[None]), f"seed {seed}\n{plan}")

            text = write_query(generator.query())
            before = answer(snapshot, text, {})
            planned, counted = sparql.explain(snapshot, text), sparql.explain(snapshot, text, run=True)
            self.assertEqual(counted.steps[-1].rows, len(before[1]), f"seed {seed}\n{text}\n{counted}")
            # What explaining needed is not there for the queries after it.
            self.assertEqual(answer(snapshot, text, {}), before, f"seed {seed}\n{text}")
            self.assertEqual(sparql.explain(snapshot, text), planned, f"seed {seed}\n{text}")
        self.assertGreater(compared, len(seeds(300)) // 2)

    def test_update_parameters_reuse_workspace_blank_nodes_in_triple_terms(self) -> None:
        snapshot = rdf.parse("_:b <urn:p> <urn:o> .", "turtle")
        node = rdf.triples(snapshot)[0].subject
        term = rdf.triple_term(node, "urn:p", "urn:o")
        work = snapshot.branch()
        result = sparql.update(
            work,
            """INSERT DATA { ?node <urn:says> ?term } ;
               DELETE DATA { ?node <urn:p> <urn:o> } ;
               INSERT { ?node <urn:also> ?term } WHERE { ?node <urn:says> ?term }""",
            params={"node": node, "term": term},
        )
        self.assertEqual(result, sparql.UpdateResult(3, 1, 2))
        expected = rdf.parse(
            "_:b <urn:says> <<( _:b <urn:p> <urn:o> )>> ; <urn:also> <<( _:b <urn:p> <urn:o> )>> .", "turtle"
        )
        self.assertEqual(work.commit().content_digest(), expected.content_digest())

    def test_update_parameters_against_written_terms(self) -> None:
        operations = [
            "INSERT DATA {{ GRAPH {g} {{ {s} {p} {o} }} }}",
            "DELETE DATA {{ GRAPH {g} {{ {s} {p} {o} }} }}",
            "INSERT DATA {{ {s} {p} {n} }}",
            "DELETE WHERE {{ {s} {p} ?x }}",
            "WITH {g} DELETE {{ {s} {p} ?x }} INSERT {{ {s} {p} {n} }} WHERE {{ {s} {p} ?x }}",
            "INSERT {{ ?x {p} {o} }} USING {g} WHERE {{ ?x {p} ?y FILTER(?y != {n}) }}",
            "COPY SILENT GRAPH {g} TO DEFAULT",
            "CLEAR SILENT GRAPH {g}",
        ]
        for seed in seeds(250):
            rng = random.Random(seed)
            generator = Generator(rng)
            snapshot = rdf.parse(write_dataset(generator.dataset()), "nquads")
            params = {
                "g": rng.choice(["http://ex/g1", "http://ex/g2"]),
                "s": rng.choice(generator.nodes),
                "p": rng.choice(generator.predicates),
                "o": rng.choice([*generator.nodes, *generator.literals, rdf.literal('"; DROP ALL; #')]),
            }
            n = rng.randrange(10)
            request = " ; ".join(rng.choices(operations, k=rng.randint(2, 6)))
            variables = request.format(**{name: f"?{name}" for name in params}, n="?n")
            terms = request.format(**{name: write_term(value) for name, value in params.items()}, n=str(n))
            got, want = snapshot.branch(), snapshot.branch()
            context = f"seed {seed}\n{variables}\n{terms}"
            self.assertEqual(sparql.update(got, variables, {**params, "?n": n}), sparql.update(want, terms), context)
            self.assertEqual(got.commit().content_digest(), want.commit().content_digest(), context)

    def test_standing_queries_follow_random_histories(self) -> None:
        kinds: collections.Counter[str] = collections.Counter()
        for seed in seeds(400):
            rng = random.Random(seed)
            generator = Generator(rng)
            versions = history(generator, rng.randint(2, 6))
            text = fruitful(generator, versions[-1][0])
            if rng.random() < 0.1 and " BY " not in text and "HAVING" not in text:
                text = "ASK " + text[text.index("{") :]
            options: dict[str, Any] = {}
            if rng.random() < 0.15:
                options["max_solutions"] = rng.choice([3, 10, 40])
            if rng.random() < 0.15:
                options["params"] = {
                    rng.choice(generator.variables): rng.choice([*generator.nodes, *generator.literals])
                }
            fresh = [answer(snapshot, text, options) for snapshot, _ in versions]
            for policy in ("conservative", "dynamic"):
                context = f"seed {seed}, {policy}, {options}\n{text}"
                followed: dict[int, sparql.StandingQuery] = {}
                for i, (snapshot, parent) in enumerate(versions):
                    while parent >= 0 and parent not in followed:
                        parent = versions[parent][1]
                    before = followed.get(parent)
                    try:
                        if before is None:
                            now = sparql.standing_query(snapshot, text, policy=policy, **options)
                        else:
                            now = before.at(snapshot)
                    except cg.ChronographError as e:
                        self.assertEqual((type(e), str(e)), fresh[i], context)
                        kinds["error"] += 1
                        continue
                    self.assertEqual(rows_of(now.result), fresh[i], context)
                    kinds[now.mode] += 1
                    followed[i] = now
                    for j in {parent, rng.choice([*followed])} & followed.keys():
                        change = followed[j].changes(now)
                        old, new = (collections.Counter(fresh[k][1]) for k in (j, i))
                        self.assertEqual(collections.Counter(change.added.rows), new - old, context)
                        self.assertEqual(collections.Counter(change.removed.rows), old - new, context)
        self.assertGreater(kinds["incremental"], kinds["rebuild"], kinds)

    def test_histories_are_the_answers_of_every_version(self) -> None:
        kinds: collections.Counter[str] = collections.Counter()
        for seed in seeds(400):
            rng = random.Random(seed)
            generator = Generator(rng)
            tip = history(generator, rng.randint(1, 8), merges=True)[-1][0]
            versions = [tip]
            while (parent := versions[0].parent()) is not None:
                versions.insert(0, parent)
            text = fruitful(generator, tip)
            first = rng.randrange(len(versions)) if rng.random() < 0.3 else 0
            since = versions[first].version_id if first else None
            answers = [answer(snapshot, text, {}) for snapshot in versions[first:]]
            if any(isinstance(a[0], type) for a in answers):
                with self.assertRaises(cg.ChronographError):
                    sparql.query_history(tip, text, since=since)
                kinds["error"] += 1
                continue
            want: Rows = collections.Counter()
            counts = [collections.Counter(rows) for _, rows in answers]
            ids = [v.version_id for v in versions[first:]]
            for row in set().union(*counts):
                # The n-th occurrence of a row holds as long as there are n.
                for n in range(1, max(c[row] for c in counts) + 1):
                    held = [c[row] >= n for c in counts]
                    for i, holds in enumerate(held):
                        if holds and not (i and held[i - 1]):
                            end = held.index(False, i) if False in held[i:] else None
                            want[row, ids[i], None if end is None else ids[end]] += 1
            result = sparql.query_history(tip, text, since=since)
            got = collections.Counter((tuple(s.row), s.since, s.until) for s in result.spans)
            self.assertEqual(got, want, f"seed {seed}\n{text}")
            kinds["spans" if want else "none"] += 1
        self.assertGreater(kinds["spans"], kinds["none"], kinds)


if __name__ == "__main__":
    unittest.main()
