"""Black-box tests of chronograph.sparql in the installed package. rdflib's SPARQL engine is the
independent oracle: generated queries over generated RDF datasets must give the same solutions,
compared as multisets (up to a renaming of blank nodes, numeric literals by value), the same
boolean, or isomorphic graphs; generated updates must leave the same dataset.

rdflib 7.6 departs from the SPARQL 1.1 Recommendations in places, each found by these
comparisons, checked against the specification and pinned by
``AgainstRdflib.test_examples_of_each_deviation``. The comparisons stay clear of them:

- its eager join keeps the solutions of its right operand in a set, losing their multiplicity;
  a join with that multiplicity is registered in ``CUSTOM_EVALS``, rdflib's extension point;
- ``?x p* ?y`` and ``?x p? ?y`` match a term that an earlier pattern binds to itself, also if the
  active graph does not have it (18.4: such a path ranges over the nodes of the graph); another
  entry of ``CUSTOM_EVALS`` drops these solutions;
- zero-or-more and zero-or-one paths (``p*``, ``p?``) yield a node twice when the empty path
  and a cycle or loop both reach it, and a negated property set a pair of nodes once for every
  predicate that links them (all are sets of mappings, 18.4): queries with such paths are
  compared as sets of solutions, without them in aggregates, and ``CONSTRUCT`` (whose blank
  nodes are per solution) over distinct solutions; ``PathsAgainstTheDefinition`` compares their
  multiplicities with a transcription of the definitions;
- its property paths take a literal whose value is false (``0``, ``""``) for an unbound
  variable: the generated data has no such literal;
- ``E && false`` is an error instead of false when ``E`` is one (17.2): every filter atom is
  guarded by ``BOUND``, so that none raises an error;
- ``STR`` of a blank node returns its label (17.4.2.5: a type error) and ``isNumeric`` of an
  unbound variable is false (an error): the generated expressions avoid both;
- ``SELECT *`` without variables gives no row (instead of one empty solution per match): such
  queries are compared through ``ASK``;
- ``SELECT *`` also returns the variables that occur only in a ``FILTER`` or ``MINUS``, which are
  not in scope (18.2.1): these columns must be empty;
- ``CONSTRUCT`` keeps triples with a literal subject, which are not RDF and "not included in the
  output RDF graph" (16.2): they are dropped from rdflib's graph;
- ``!(^p)`` raises, and a subquery with ``GROUP BY`` over no solutions has one group: neither
  is generated (the W3C tests cover both);
- ``FROM`` and ``USING`` graphs are fetched from the web (with ``SPARQL_LOAD_GRAPHS`` off, they
  are added to the default graph of the dataset): rdflib runs queries with ``FROM`` without it,
  on the dataset ``FROM`` describes (two graphs merged into the default graph, with blank nodes
  of their own, or one and a named graph), and updates with ``USING`` are not generated;
- ``DELETE WHERE`` deletes while it still matches its pattern: rdflib runs it as the
  ``DELETE { P } WHERE { P }`` it abbreviates (Update 3.1.3.3);
- ``DELETE`` / ``INSERT`` templates are applied solution by solution, where the specification
  deletes for every solution first: insert templates use predicates no delete template has;
- the right operand of a join or ``OPTIONAL`` is evaluated with the bindings of the left one,
  so a ``FILTER``, ``BIND`` or ``MINUS`` in a nested group sees variables bound outside it
  (``BOUND(?x)`` is true there), and an ``OPTIONAL`` drops left solutions that bind a variable
  only through ``VALUES`` when its optional part would match without that binding: the
  filters, binds and ``MINUS`` of a nested group use only variables the group binds itself,
  and ``VALUES`` come last in their group;
- ``GRAPH ?g`` in an ``INSERT`` template with ``?g`` unbound inserts into a new graph named by
  a blank node (Update 3.1.3: not inserted), and a blank node of an ``INSERT`` template used
  inside and outside ``GRAPH`` becomes two blank nodes: templates use ``GRAPH ?g`` only where
  ``WHERE`` binds ``?g``, and each template part has its own blank node.
"""

from __future__ import annotations

import collections
import csv
import datetime
import decimal
import fractions
import io
import itertools
import json
import logging
import pathlib
import random
import re
import threading
import types
import unittest
from collections.abc import Callable, Iterable, Iterator, Mapping
from typing import Any, assert_type
from xml.etree import ElementTree

import chronograph as cg
from _cases import some
from chronograph import rdf, sparql
from test_arguments import overriding

try:
    import rdflib
    import rdflib.collection
    import rdflib.compare
    import rdflib.plugins.sparql
except ImportError:  # pragma: no cover - requirements-test.txt installs rdflib
    rdflib = None  # type: ignore[assignment]

EX = "http://example.org/"
XSD = rdf.XSD
RESULTS = "{http://www.w3.org/2005/sparql-results#}"
UTC = datetime.UTC
W3C = pathlib.Path(__file__).resolve().parents[2] / "crates" / "chronograph-core" / "tests" / "data" / "w3c-sparql"

DATA = f"""
@prefix : <{EX}> .
:alice :knows :bob ; :age 30 ; :name "Alice"@en .
:bob :knows :carol ; :age 25 ; :name "Bob" .
:carol :age 41 ; :knows [ :name "Dan" ] .
"""


def _snapshot() -> cg.Snapshot:
    return rdf.parse(DATA, "turtle")


def _solutions(result: sparql.QueryResult) -> sparql.Solutions:
    assert isinstance(result, sparql.Solutions), result
    return result


class Falsy(dict[str, Any]):
    """A mapping that is false whatever it holds."""

    def __bool__(self) -> bool:
        return False


class Ambiguous(Mapping[str, Any]):
    """A mapping that cannot be a condition, and is not a dict."""

    def __init__(self, entries: dict[str, Any]) -> None:
        self.entries = entries

    def __bool__(self) -> bool:
        raise ValueError("the truth value of this mapping is ambiguous")

    def __getitem__(self, key: str) -> Any:
        return self.entries[key]

    def __iter__(self) -> Iterator[str]:
        return iter(self.entries)

    def __len__(self) -> int:
        return len(self.entries)


class Queries(unittest.TestCase):
    def test_typed_queries(self) -> None:
        s = _snapshot()
        rows = sparql.select(s, "SELECT ?who { ?who <age> ?age }", {"age": 25}, base=EX)
        assert_type(rows, sparql.Solutions)
        self.assertEqual(rows.value(), EX + "bob")
        answer = sparql.ask(s, "ASK { <bob> <age> ?age }", {"age": 30}, base=EX)
        assert_type(answer, bool)
        self.assertIs(answer, False)
        graph = sparql.construct(s, "CONSTRUCT WHERE { ?who <age> ?age }", {"age": 25}, base=EX)
        assert_type(graph, sparql.Triples)
        self.assertEqual(graph.triples, (rdf.Triple(EX + "bob", EX + "age", rdf.literal(25)),))
        with self.assertRaises(cg.InvalidValueError):
            sparql.construct(s, "PREFIX ex: <http://ex/> DESCRIBE ex:bob")
        with self.assertRaises(cg.InvalidValueError):
            sparql.select(s, "ASK {}")
        with self.assertRaises(cg.InvalidValueError):
            sparql.ask(s, "SELECT * {}")
        with self.assertRaises(cg.InvalidValueError):
            sparql.construct(s, "ASK {}")

    def test_query_forms(self) -> None:
        s = _snapshot()
        rows = sparql.query(
            s, f"PREFIX : <{EX}> SELECT ?who ?age {{ :alice :knows+ ?who OPTIONAL {{ ?who :age ?age }} }} ORDER BY ?age"
        )
        assert isinstance(rows, sparql.Solutions)
        self.assertEqual(rows.variables, ("who", "age"))
        self.assertEqual(len(rows), 3)
        self.assertIsNone(rows.rows[0][1])
        self.assertTrue((rows.rows[0][0] or "").startswith("_:"))
        self.assertEqual(rows.rows[1:], ((EX + "bob", rdf.literal(25)), (EX + "carol", rdf.literal(41))))
        self.assertEqual([rdf.value(a or "") for a in rows.column("age")[1:]], [25, 41])
        self.assertEqual(next(iter(rows)), {"who": rows.rows[0][0]})
        with self.assertRaisesRegex(cg.NotFoundError, r"^no variable '\?who' among \['who', 'age'\]$") as missing:
            rows.column("?who")
        self.assertIsInstance(missing.exception, KeyError)
        with self.assertRaises(TypeError):
            rows.column(0)  # type: ignore[arg-type]
        count = sparql.query(s, f"SELECT (COUNT(*) AS ?n) {{ ?s <{EX}age> ?a }}")
        assert isinstance(count, sparql.Solutions)
        self.assertEqual(rdf.value(count.value() or ""), 3)
        with self.assertRaisesRegex(cg.InvalidValueError, "^expected one row and one variable, got 3 x 2$"):
            rows.value()
        self.assertIs(sparql.query(s, f"ASK {{ <{EX}bob> <{EX}knows> ?x }}"), True)
        self.assertIs(sparql.query(s, f"ASK {{ <{EX}dan> ?p ?o }}"), False)
        graph = sparql.query(s, f"CONSTRUCT {{ ?b <{EX}knownBy> ?a }} WHERE {{ ?a <{EX}knows> ?b }}")
        assert isinstance(graph, sparql.Triples)
        self.assertEqual(len(graph), 3)
        self.assertIn(rdf.Triple(EX + "bob", EX + "knownBy", EX + "alice"), list(graph))
        described = sparql.query(s, f"DESCRIBE <{EX}carol>")
        assert isinstance(described, sparql.Triples)
        # The concise bounded description follows the blank node Carol knows.
        self.assertEqual(len(described), 3)

    def test_construct_results_become_snapshots_and_documents(self) -> None:
        s = _snapshot()
        graph = sparql.query(s, f"CONSTRUCT {{ ?a <{EX}friend> [ <{EX}is> ?b ] }} WHERE {{ ?a <{EX}knows> ?b }}")
        assert isinstance(graph, sparql.Triples)
        self.assertEqual(len(graph), 6)
        t = graph.to_snapshot("constructed")
        self.assertEqual(t.message, "constructed")
        self.assertEqual(len(rdf.triples(t)), 6)
        for fmt in ("ntriples", "turtle"):
            self.assertEqual(rdf.parse(graph.serialize(fmt), fmt).content_digest(), t.content_digest())
        for wrong in (None, 1, b"turtle"):
            with self.assertRaisesRegex(TypeError, f"^format must be a str, not {type(wrong).__name__}$"):
                graph.serialize(wrong)  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            graph.serialize("n3")
        self.assertEqual(
            sparql.query(t, f"SELECT (COUNT(*) AS ?n) {{ ?a <{EX}friend> ?x . ?x <{EX}is> ?b }}").value(),  # type: ignore[union-attr]
            rdf.literal(3),
        )

    def test_parameters_are_the_initial_solution(self) -> None:
        s = _snapshot()
        q = f"SELECT ?who ?n {{ ?who <{EX}age> ?n }}"
        self.assertEqual(list(sparql.query(s, q, {"who": EX + "bob"})), [{"who": EX + "bob", "n": rdf.literal(25)}])  # type: ignore[arg-type]
        self.assertEqual(sparql.query(s, q, {"n": 41}).rows, ((EX + "carol", rdf.literal(41)),))  # type: ignore[union-attr]
        # Parameters are RDF terms: the decimal 41.0 is not the integer 41 of the data.
        self.assertEqual(len(_solutions(sparql.query(s, q, {"n": decimal.Decimal("41.0")}))), 0)
        by_value = f"SELECT ?who {{ ?who <{EX}age> ?a FILTER(?a = ?n) }}"
        self.assertEqual(len(_solutions(sparql.query(s, by_value, {"n": decimal.Decimal("41.0")}))), 1)
        # A parameter that the query does not mention is still part of every solution of SELECT *.
        star = sparql.query(s, f"SELECT * {{ <{EX}carol> <{EX}age> ?n }}", {"extra": True})
        assert isinstance(star, sparql.Solutions)
        self.assertEqual(star.variables, ("n", "extra"))
        self.assertEqual(star.rows, ((rdf.literal(41), rdf.literal(True)),))
        when = datetime.datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC)
        got = sparql.query(s, "SELECT ?y { BIND(YEAR(?t) AS ?y) }", {"t": when})
        self.assertEqual(rdf.value(got.value() or ""), 2026)  # type: ignore[union-attr]
        with self.assertRaises(TypeError):
            sparql.query(s, q, {"n": [1]})  # type: ignore[dict-item]
        with self.assertRaises(TypeError):
            sparql.query(s, q, {1: "x"})  # type: ignore[dict-item]
        with self.assertRaises(cg.InvalidValueError):
            sparql.query(s, q, {"n": "not a node id\n"})
        # Only names that a query can write: anything else could not be read back from a header of TSV.
        for name in ("変数", "0", "a\u0301"):
            for given in (name, "?" + name, "$" + name):
                self.assertEqual(_solutions(sparql.query(s, "SELECT * {}", {given: 1})).to_tsv(), f"?{name}\n1\n")
        for name in ("", "?", "x\ty", "x\ny", "x y", "x-y", "x,y", "??x", "_:x", "\u0301"):
            with self.subTest(name), self.assertRaises(cg.InvalidValueError):
                sparql.query(s, "SELECT * {}", {name: 1})

    def test_new_blank_nodes_are_none_of_those_in_parameters(self) -> None:
        s = _snapshot()
        inner = rdf.triple_term(EX + "s", EX + "p", "_:sparql1")
        for term in ("_:sparql1", inner, rdf.triple_term("_:sparql1", EX + "p", inner)):
            # Whatever looks into the parameter first.
            for look in ("", "BIND(SUBJECT(?t) AS ?a)", "BIND(OBJECT(?t) AS ?b) BIND(SUBJECT(?t) AS ?a)"):
                made = sparql.query(s, f"CONSTRUCT {{ [] <{EX}says> ?t }} WHERE {{ {look} }}", {"t": term})
                assert isinstance(made, sparql.Triples)
                self.assertEqual(list(made), [rdf.Triple("_:sparql2", EX + "says", term)])
            for part in ("?t", "SUBJECT(?t)", "OBJECT(?t)", "OBJECT(OBJECT(?t))"):
                for args in (f"BNODE(), {part}", f"{part}, BNODE()"):
                    with self.subTest(term=term, args=args):
                        self.assertIs(sparql.query(s, f"ASK {{ FILTER(sameTerm({args})) }}", {"t": term}), False)

    def test_a_parameter_may_have_any_number_of_digits(self) -> None:
        n = 10**5000  # more digits than Python converts by default
        s = rdf.parse(f"<{EX}a> <{EX}size> 1{'0' * 5000} . <{EX}b> <{EX}size> -1{'0' * 5000} .", "turtle")
        own = overriding(int, [])
        for value, who in ((n, "a"), (-n, "b"), (own(n), "a"), (own(-n), "b")):
            for text in (f"SELECT * {{ ?who <{EX}size> ?n }}", f"SELECT * {{ ?who <{EX}size> ?m FILTER(?m = ?n) }}"):
                with self.subTest(who=who, text=text):
                    found = sparql.query(s, text, {"n": value})
                    assert isinstance(found, sparql.Solutions)
                    self.assertEqual(found.column("who"), [EX + who])
                    self.assertTrue(rdf.value(found.column("n")[0] or "") == value)

    def test_mappings_count_by_their_entries(self) -> None:
        """Only ``None`` means that ``params`` or ``prefixes`` is absent: the truth value of a
        mapping says nothing about its entries."""
        s = _snapshot()
        made = sparql.query(s, "CONSTRUCT WHERE { ?s ?p ?o }")
        assert isinstance(made, sparql.Triples)
        params: list[Callable[[Any], object]] = [
            lambda given: sparql.query(s, f"ASK {{ ?who <{EX}age> ?n }}", given),
            lambda given: sparql.query(s, f"SELECT ?who ?n {{ ?who <{EX}age> ?n }}", given),
        ]
        prefixes: list[Callable[[Any], object]] = [
            lambda given: rdf.serialize(s, "turtle", prefixes=given),
            lambda given: made.serialize("turtle", prefixes=given),
            lambda given: rdf.expand("who:a", given),
            lambda given: rdf.compact(f"{EX}a", given),
        ]
        checks_only: list[Callable[[Any], object]] = [
            lambda given: rdf.serialize(s, "nquads", prefixes=given),
            lambda given: made.serialize("ntriples", prefixes=given),
        ]
        for calls, name, entries in [
            (params, "params", {"who": EX + "nobody"}),
            (params, "params", {"who": EX + "bob"}),
            (prefixes, "prefixes", {"who": EX}),
            (checks_only, "prefixes", {"who": EX}),
        ]:
            for i, call in enumerate(calls):
                expected = call(entries)
                for given in (Falsy(entries), Ambiguous(entries), types.MappingProxyType(entries)):
                    with self.subTest(name=name, call=i, kind=type(given).__name__):
                        self.assertEqual(call(given), expected)
                for wrong in ([], [("who", EX)], "", 0, 1, False):
                    message = f"^{name} must be a mapping, not {type(wrong).__name__}$"
                    with self.subTest(name=name, call=i, wrong=wrong), self.assertRaisesRegex(TypeError, message):
                        call(wrong)
        # The entries decide each of these answers.
        self.assertIs(params[0](Falsy(who=EX + "nobody")), False)
        self.assertIs(params[0]({}), True)
        self.assertEqual(prefixes[2](Falsy(who=EX)), EX + "a")
        self.assertIn("@prefix who:", str(prefixes[0](Ambiguous({"who": EX}))))

    def test_results_json_format(self) -> None:
        s = _snapshot()
        rows = sparql.query(s, f"SELECT ?s ?name ?none {{ ?s <{EX}name> ?name }}")
        assert isinstance(rows, sparql.Solutions)
        doc = json.loads(sparql.to_json(rows))
        self.assertEqual(doc["head"], {"vars": ["s", "name", "none"]})
        bindings = {b["name"]["value"]: b for b in doc["results"]["bindings"]}
        self.assertEqual(
            bindings["Alice"],
            {
                "s": {"type": "uri", "value": EX + "alice"},
                "name": {"type": "literal", "value": "Alice", "xml:lang": "en"},
            },
        )
        self.assertEqual(bindings["Bob"]["name"], {"type": "literal", "value": "Bob"})
        self.assertEqual(bindings["Dan"]["s"]["type"], "bnode")
        self.assertEqual(rows.to_json(), sparql.to_json(rows))
        ages = json.loads(sparql.to_json(sparql.query(s, f"SELECT ?a {{ <{EX}bob> <{EX}age> ?a }}")))  # type: ignore[arg-type]
        self.assertEqual(
            ages["results"]["bindings"], [{"a": {"type": "literal", "value": "25", "datatype": XSD + "integer"}}]
        )
        self.assertEqual(json.loads(sparql.to_json(True)), {"head": {}, "boolean": True})
        writers: list[Callable[[Any], str]] = [sparql.to_json, sparql.to_xml]
        for write in writers:
            with self.assertRaisesRegex(cg.InvalidValueError, "are graphs, not result sets"):
                write(sparql.query(s, "CONSTRUCT WHERE { ?s ?p ?o }"))
            for wrong in (123, 0, None, "true", rows.rows, s):
                with self.assertRaisesRegex(
                    TypeError, f"^result must be Solutions or a bool, not {type(wrong).__name__}$"
                ):
                    write(wrong)

    def test_csv_tsv_and_xml_formats_read_back(self) -> None:
        texts = ["", "plain", "a,b", 'say "hi"', "two\nlines\r\n", "tab\there", "<&>]]>", "=1+1", "ü 猫 \U0001f600"]
        lines = [f"<{EX}s{i}> <{EX}text> {rdf.literal(t)} .\n" for i, t in enumerate(texts)]
        lines += [f'<{EX}s{i}> <{EX}text> "chat"@fr .\n' for i in range(3)]
        numbers = [("7", "integer"), ("-1.50", "decimal"), ("5.", "decimal"), ("1E3", "double"), ("INF", "double")]
        lines += [f'<{EX}s{i}> <{EX}n> "{n}"^^<{XSD}{kind}> .\n' for i, (n, kind) in enumerate(numbers)]
        lines += [f"<{EX}s0> <{EX}to> _:b .\n"]
        s = rdf.parse("".join(lines), "nt")
        q = f"SELECT ?s ?t ?n ?b {{ ?s <{EX}text> ?t OPTIONAL {{ ?s <{EX}n> ?n }} OPTIONAL {{ ?s <{EX}to> ?b }} }}"
        rows = sparql.query(s, q)
        assert isinstance(rows, sparql.Solutions)
        self.assertEqual(len(rows), 12)

        header, *body = csv.reader(io.StringIO(rows.to_csv(), newline=""))
        self.assertEqual(header, ["s", "t", "n", "b"])
        self.assertTrue(rows.to_csv().endswith("\r\n"))

        def plain(node: str | None) -> str:
            if node is None:
                return ""
            t = rdf.term(node)
            return t.value if t.kind == "literal" else node

        self.assertEqual(body, [[plain(t) for t in row] for row in rows.rows])

        # TSV: every cell is a term of Turtle, on one line.
        first, *cells = rows.to_tsv().removesuffix("\n").split("\n")
        self.assertEqual(first, "?s\t?t\t?n\t?b")
        for line, row in zip(cells, rows.rows, strict=True):
            for cell, node in zip(line.split("\t"), row, strict=True):
                if node is None or node.startswith("_:"):
                    self.assertEqual(cell, node or "")
                    continue
                back = sparql.query(rdf.parse(f"<{EX}x> <{EX}y> {cell} .", "turtle"), "SELECT ?o { ?s ?p ?o }")
                assert isinstance(back, sparql.Solutions)
                self.assertEqual(back.value(), node)

        def value(e: ElementTree.Element) -> str:
            kind = e.tag.removeprefix(RESULTS)
            text = e.text or ""
            if kind == "literal":
                lang = e.get("{http://www.w3.org/XML/1998/namespace}lang")
                return rdf.literal(text, language=lang, datatype=e.get("datatype"))
            return {"uri": "", "bnode": "_:"}[kind] + text

        root = ElementTree.fromstring(rows.to_xml())
        self.assertEqual([v.get("name") for v in root.iter(RESULTS + "variable")], ["s", "t", "n", "b"])
        read = [{str(b.get("name")): value(b[0]) for b in r} for r in root.iter(RESULTS + "result")]
        self.assertEqual(read, list(rows))
        self.assertEqual(sparql.to_xml(rows), rows.to_xml())

        yes = ElementTree.fromstring(sparql.to_xml(True)).find(RESULTS + "boolean")
        assert yes is not None
        self.assertEqual(yes.text, "true")
        control = sparql.Solutions(("x",), ((rdf.literal("bell\x07"),),))
        with self.assertRaisesRegex(cg.InvalidValueError, r"U\+0007"):
            control.to_xml()
        self.assertEqual(control.to_csv(), "x\r\nbell\x07\r\n")

    def test_xml_declares_directions_where_a_literal_has_one(self) -> None:
        text = 'hello its:dir="rtl"'
        directed = rdf.literal(text, language="ar", direction="rtl")
        for value, declared in (
            (rdf.literal(text), False),
            (rdf.literal(text, language="ar"), False),
            (rdf.triple_term(EX + "s", EX + "p", rdf.literal(text)), False),
            (directed, True),
            (rdf.triple_term(EX + "s", EX + "p", directed), True),
        ):
            s = rdf.parse(f"<{EX}s> <{EX}p> {value} .", "nt")
            document = _solutions(sparql.query(s, "SELECT ?o { ?s ?p ?o }")).to_xml()
            with self.subTest(value):
                self.assertEqual('xmlns:its="http://www.w3.org/2005/11/its"' in document, declared)

    def test_formats_refuse_what_is_no_table_of_terms(self) -> None:
        for variables, rows in (
            (("a\tb",), ()),
            (("a", "a"), ()),
            (("a",), ((EX + "x", EX + "y"),)),
            (("a", "b"), ((EX + "x",),)),
            (("a",), (("no term",),)),
        ):
            table = sparql.Solutions(variables, rows)
            for write in (table.to_json, table.to_xml, table.to_csv, table.to_tsv):
                with self.subTest(table=table, format=write.__name__), self.assertRaises(cg.InvalidValueError):
                    write()

    def test_formats_hold_triple_terms(self) -> None:
        inner = rdf.triple_term("_:b", EX + "a,b", rdf.literal('say "hi"', language="en", direction="ltr"))
        terms = [
            rdf.triple_term(EX + "s", EX + "p", EX + "o"),
            rdf.triple_term(EX + "s", EX + "p", rdf.literal(7)),
            inner,
            rdf.triple_term(EX + "s", EX + "p", inner),
        ]
        rows = sparql.Solutions(("t",), tuple((t,) for t in terms))

        def of_json(t: dict[str, Any]) -> str:
            v = t["value"]
            if t["type"] == "triple":
                self.assertEqual(set(v), {"subject", "predicate", "object"})
                return rdf.triple_term(of_json(v["subject"]), of_json(v["predicate"]), of_json(v["object"]))
            if t["type"] == "literal":
                return rdf.literal(
                    v, language=t.get("xml:lang"), direction=t.get("its:dir"), datatype=t.get("datatype")
                )
            return {"uri": "", "bnode": "_:"}[t["type"]] + str(v)

        self.assertEqual([of_json(b["t"]) for b in json.loads(rows.to_json())["results"]["bindings"]], terms)

        def of_xml(e: ElementTree.Element) -> str:
            kind = e.tag.removeprefix(RESULTS)
            if kind == "triple":
                self.assertEqual([part.tag.removeprefix(RESULTS) for part in e], ["subject", "predicate", "object"])
                return rdf.triple_term(*(of_xml(part[0]) for part in e))
            if kind == "literal":
                language = e.get("{http://www.w3.org/XML/1998/namespace}lang")
                direction: Any = e.get("{http://www.w3.org/2005/11/its}dir")
                return rdf.literal(e.text or "", language=language, direction=direction, datatype=e.get("datatype"))
            return {"uri": "", "bnode": "_:"}[kind] + (e.text or "")

        bindings = ElementTree.fromstring(rows.to_xml()).iter(RESULTS + "binding")
        self.assertEqual([of_xml(b[0]) for b in bindings], terms)
        self.assertEqual(rows.to_tsv(), "?t\n" + "".join(f"{t}\n" for t in terms))
        # CSV: the parts are fields themselves, with the literal always in quotation marks.
        fields = [
            f"<<( {EX}s {EX}p {EX}o )>>",
            f'<<( {EX}s {EX}p "7" )>>',
            f'<<( _:b "{EX}a,b" "say ""hi""" )>>',
            f'<<( {EX}s {EX}p <<( _:b "{EX}a,b" "say ""hi""" )>> )>>',
        ]
        self.assertEqual([row[0] for row in csv.reader(io.StringIO(rows.to_csv(), newline=""))], ["t", *fields])

    def test_results_are_read_back(self) -> None:
        rows = sparql.Solutions(
            ("a", "b"),
            (
                ("http://ex/a", '"x"@en--rtl'),
                (None, "_:b"),
                ('<<( _:b <http://ex/p> "1"^^<http://ex/t> )>>', '"\u00e9"'),
            ),
        )
        for format, text in (("json", rows.to_json()), ("xml", rows.to_xml()), ("TSV", rows.to_tsv())):
            with self.subTest(format=format):
                self.assertEqual(sparql.read_results(text, format), rows)
                self.assertEqual(sparql.read_results(bytearray(text.encode()), format), rows)
        utf16 = rows.to_xml().replace("UTF-8", "UTF-16").encode("utf-16")
        self.assertEqual(sparql.read_results(utf16, "application/sparql-results+xml"), rows)
        for answer in (True, False):
            self.assertIs(sparql.read_results(sparql.to_json(answer), "json"), answer)
            self.assertIs(sparql.read_results(sparql.to_xml(answer), "xml"), answer)

    def test_results_that_cannot_be_read(self) -> None:
        with self.assertRaises(cg.RdfSyntaxError) as caught:
            sparql.read_results("?x\n1\n\u00e9\n", "tsv")
        error = caught.exception
        self.assertEqual((error.line, error.column), (3, 1))
        with self.assertRaises(cg.RdfSyntaxError):
            sparql.read_results(b"?x\n\xff\n", "tsv")
        with self.assertRaisesRegex(cg.InvalidValueError, "no types"):
            sparql.read_results("x\r\n1\r\n", "csv")
        with self.assertRaisesRegex(cg.InvalidValueError, "unknown results format"):
            sparql.read_results("", "yaml")
        wrong: Any = 1
        with self.assertRaises(TypeError):
            sparql.read_results(wrong, "json")
        with self.assertRaises(TypeError):
            sparql.read_results("{}", wrong)

    @unittest.skipIf(rdflib is None, "rdflib is not installed")
    def test_the_formats_of_rdflib_are_read(self) -> None:
        s = rdf.parse(
            """@prefix : <http://ex/> . :a :p "x"@en, "a & <b>\\n\\t\\"", 1.5, true, :b ; :q "2026-01-01"^^:day .""",
            "turtle",
        )
        text = "SELECT ?p ?o ?none { <http://ex/a> ?p ?o } ORDER BY ?p ?o"
        graph = rdflib.Graph().parse(data=rdf.serialize(s, "ntriples"), format="nt")
        want = collections.Counter(_solutions(sparql.query(s, text)).rows)
        self.assertEqual(sum(want.values()), 6)
        for format in ("json", "xml"):
            with self.subTest(format=format):
                written = graph.query(text).serialize(format=format)
                assert written is not None
                got = sparql.read_results(written, format)
                self.assertEqual(collections.Counter(_solutions(got).rows), want)
                answer = graph.query("ASK { ?s ?p 1.5 }").serialize(format=format)
                assert answer is not None
                self.assertIs(sparql.read_results(answer, format), True)

    @unittest.skipIf(rdflib is None, "rdflib is not installed")
    def test_rdflib_reads_the_formats(self) -> None:
        s = _snapshot()
        rows = sparql.query(s, "SELECT ?s ?p ?o ?none { ?s ?p ?o }")
        assert isinstance(rows, sparql.Solutions)
        want = [tuple(_rdflib_term(t) for t in row) for row in rows.rows]
        for format, text in (("xml", rows.to_xml()), ("tsv", rows.to_tsv()), ("json", rows.to_json())):
            with self.subTest(format):
                got: Any = rdflib.query.Result.parse(io.BytesIO(text.encode()), format=format)
                self.assertEqual([str(v) for v in got.vars], list(rows.variables))
                # rdflib renames blank nodes when it reads TSV.
                keep = [[None if isinstance(t, rdflib.BNode) else t for t in row] for row in (list(b) for b in got)]
                self.assertEqual(keep, [[None if isinstance(t, rdflib.BNode) else t for t in row] for row in want])

    def test_order_without_order_by_depends_only_on_content(self) -> None:
        lines = [f"<{EX}n{i % 7}> <{EX}p{i % 3}> <{EX}n{(i * 5) % 11}> .\n" for i in range(60)]
        lines += [f'<{EX}n{i}> <{EX}v> "{i}"^^<{XSD}integer> .\n' for i in range(11)]
        a = rdf.parse("".join(lines), "nt")
        b = rdf.parse("".join(reversed(lines)), "nt")
        g = cg.Graph(directed=True, multigraph=True)
        rdf.load_into(g, f"<{EX}junk> <{EX}p0> <{EX}n3> .\n" + "".join(lines[::2]), "nt")
        g.commit("first")
        rdf.load_into(g, "".join(random.Random(3).sample(lines, len(lines))), "nt")
        c = g.commit("second")
        self.assertEqual(a.content_digest(), c.content_digest())
        for q in (
            "SELECT * { ?s ?p ?o }",
            f"SELECT ?x ?y {{ ?x <{EX}p0>/<{EX}p1>* ?y }}",
            "SELECT ?s (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?s",
            f"SELECT DISTINCT ?o {{ ?s <{EX}p2>|^<{EX}p1> ?o }}",
        ):
            first = sparql.query(a, q).rows  # type: ignore[union-attr]
            self.assertGreater(len(first), 3)
            self.assertEqual(sparql.query(b, q).rows, first, q)  # type: ignore[union-attr]
            self.assertEqual(sparql.query(c, q).rows, first, q)  # type: ignore[union-attr]

    def test_named_graphs_and_datasets(self) -> None:
        s = rdf.parse(
            f"<{EX}a> <{EX}p> <{EX}b> .\n<{EX}a> <{EX}p> <{EX}c> <{EX}g1> .\n<{EX}b> <{EX}p> <{EX}c> <{EX}g2> .\n",
            "nquads",
        )
        self.assertEqual(len(_solutions(sparql.query(s, "SELECT * { ?s ?p ?o }"))), 1)
        named = sparql.query(s, "SELECT ?g ?s { GRAPH ?g { ?s ?p ?o } }")
        self.assertEqual(named.rows, ((EX + "g1", EX + "a"), (EX + "g2", EX + "b")))  # type: ignore[union-attr]
        merged = _solutions(sparql.query(s, f"SELECT ?s ?o FROM <{EX}g1> FROM <{EX}g2> {{ ?s ?p ?o }}"))
        self.assertEqual(len(merged), 2)
        named_g2 = f"SELECT * FROM NAMED <{EX}g2> {{ GRAPH ?g {{ ?s ?p ?o }} }}"
        self.assertEqual(len(_solutions(sparql.query(s, named_g2))), 1)

    def test_annotations_are_queried_as_reifier_triples(self) -> None:
        s = rdf.parse(f"PREFIX : <{EX}>\n:a :p :b {{| :source :survey ; :confidence 0.5 |}} .\n", "turtle")
        rows = sparql.query(
            s,
            f"SELECT ?r ?t ?src {{ ?r <{rdf.RDF}reifies> ?t ; <{EX}source> ?src ; "
            f"<{EX}confidence> ?c FILTER(?c < 1) }}",
        )
        assert isinstance(rows, sparql.Solutions)
        self.assertEqual(len(rows), 1)
        reifier, triple, source = rows.rows[0]
        self.assertEqual(source, EX + "survey")
        self.assertEqual(rdf.term(triple or "").kind, "triple")
        self.assertIn(f"{reifier} <{rdf.RDF}reifies> {triple} .", rdf.serialize(s, "ntriples"))

    def test_triple_terms_are_matched_built_and_taken_apart(self) -> None:
        data = f"""PREFIX : <{EX}>
            :a :p :b {{| :source :survey ; :confidence 0.5 |}} . :a :p :c .
            :r :says <<( :a :p <<( :b :q "hi"@en--ltr )>> )>> ."""
        s = rdf.parse(data, "turtle")
        prologue = f"PREFIX : <{EX}> PREFIX rdf: <{rdf.RDF}> "
        annotated = (EX + "a", EX + "p", EX + "b", EX + "survey")
        for pattern in (
            "?r rdf:reifies <<( ?s ?p ?o )>> ; :source ?source",
            "<< ?s ?p ?o >> :source ?source",
            "?s ?p ?o {| :source ?source |}",
            "?s ?p ?o ~ ?r {| :confidence ?c |} . ?r :source ?source FILTER(?c < 1)",
            "?r rdf:reifies ?t ; :source ?source "
            "BIND(SUBJECT(?t) AS ?s) BIND(PREDICATE(?t) AS ?p) BIND(OBJECT(?t) AS ?o)",
            "?s ?p ?o BIND(TRIPLE(?s, ?p, ?o) AS ?t) ?r rdf:reifies ?t ; :source ?source",
        ):
            with self.subTest(pattern):
                rows = sparql.query(s, f"{prologue} SELECT ?s ?p ?o ?source {{ {pattern} }}")
                self.assertEqual(_solutions(rows).rows, (annotated,))
        # A triple term inside another one, and the language and direction of a string.
        inner = rdf.triple_term(EX + "b", EX + "q", rdf.literal("hi", language="en", direction="ltr"))
        nested = f"""{prologue}
            SELECT ?o (LANG(?x) AS ?lang) (LANGDIR(?x) AS ?dir) (STRLANGDIR("a", "ar", "rtl") AS ?new)
            {{ :r :says <<( :a ?p ?o )>> , <<( ?s ?p <<( ?b ?q ?x )>> )>> FILTER(isTRIPLE(?o) && hasLANGDIR(?x)) }}"""
        new = rdf.literal("a", language="ar", direction="rtl")
        self.assertEqual(
            _solutions(sparql.query(s, nested)).rows, ((inner, rdf.literal("en"), rdf.literal("ltr"), new),)
        )
        # A triple term as the value of a parameter.
        said = sparql.query(s, "SELECT ?who { ?who ?p <<( ?s ?q ?inner )>> }", {"inner": inner})
        self.assertEqual(_solutions(said).column("who"), [EX + "r"])
        # Templates: a graph of statements, and an update that adds to an annotation.
        graph = sparql.query(s, f"{prologue} CONSTRUCT {{ << ?s ?p ?o >> :in :here }} WHERE {{ ?s :p ?o . ?s ?p ?o }}")
        assert isinstance(graph, sparql.Triples)
        expected = rdf.parse(f"{prologue} << :a :p :b >> :in :here . << :a :p :c >> :in :here .", "turtle")
        self.assertEqual(graph.to_snapshot().content_digest(), expected.content_digest())
        g = s.branch()
        update = f"""{prologue} INSERT {{ ?s ?p ?o ~ ?r {{| :checked true |}} }}
            WHERE {{ ?s ?p ?o ~ ?r {{| :source :survey |}} }}"""
        self.assertEqual(sparql.update(g, update).inserted, 1)
        expected = rdf.parse(data.replace("0.5", "0.5 ; :checked true"), "turtle")
        self.assertEqual(g.commit("checked").content_digest(), expected.content_digest())
        # An error inside one has a position.
        text = f"SELECT ?s {{ ?r <{rdf.RDF}reifies> <<( ?s ?p )>> }}"
        with self.assertRaises(cg.QuerySyntaxError) as caught:
            sparql.query(s, text)
        self.assertEqual(caught.exception.position, text.index(")>>"))

    def test_date_parts_and_casts(self) -> None:
        s = _snapshot()
        query = f"""PREFIX xsd: <{XSD}>
            SELECT (YEAR(?d) AS ?y) (MONTH(?d) AS ?m) (DAY(?d) AS ?day)
                   (TZ(?d) AS ?tz) (TIMEZONE(?d) AS ?offset)
                   (xsd:dateTime(?d) AS ?midnight) (xsd:date(?t) AS ?date)
                   (HOURS(?d) AS ?h) (MINUTES(?d) AS ?min) (SECONDS(?d) AS ?sec)
            WHERE {{ BIND(xsd:date(?text) AS ?d) BIND(xsd:dateTime(?timestamp) AS ?t) }}"""
        for zone, duration in (("", None), ("Z", "PT0S"), ("-03:30", "-PT3H30M"), ("+14:00", "PT14H")):
            text = "2024-02-29" + zone
            params = {"text": rdf.literal(" " + text + " "), "timestamp": rdf.literal("2024-02-28T24:00:00" + zone)}
            midnight = datetime.datetime.fromisoformat("2024-02-29T00:00:00" + zone)
            expected = (
                rdf.literal(midnight.year),
                rdf.literal(midnight.month),
                rdf.literal(midnight.day),
                rdf.literal(zone),
                rdf.literal(duration, datatype=XSD + "dayTimeDuration") if duration else None,
                rdf.literal(midnight.isoformat().replace("+00:00", "Z"), datatype=XSD + "dateTime"),
                rdf.literal(text, datatype=XSD + "date"),
                None,
                None,
                None,
            )
            self.assertEqual(_solutions(sparql.query(s, query, params=params)).rows, (expected,), zone)
        invalid = f"""PREFIX xsd: <{XSD}> SELECT (xsd:date("2023-02-29") AS ?d)
            (xsd:dateTime("2024-02-29") AS ?t) (YEAR("2024-02-29") AS ?y)
            (xsd:date("2024-02-29T12:00:00"^^xsd:dateTimeStamp) AS ?bad) {{}}"""
        self.assertEqual(_solutions(sparql.query(s, invalid)).rows, ((None, None, None, None),))

    def test_now_rand_and_uuid_are_options(self) -> None:
        s = _snapshot()
        with self.assertRaisesRegex(cg.InvalidValueError, "NOW"):
            sparql.query(s, "SELECT (NOW() AS ?t) {}")
        when = datetime.datetime(2026, 5, 6, 7, 8, 9, tzinfo=datetime.timezone(datetime.timedelta(hours=9)))
        for now in (when, when.isoformat()):
            got = sparql.query(s, "SELECT (NOW() AS ?t) {}", now=now)
            self.assertEqual(rdf.value(got.value() or ""), when)  # type: ignore[union-attr]
        naive = sparql.query(s, "SELECT (NOW() AS ?t) {}", now=datetime.datetime(2026, 5, 6))
        self.assertEqual(rdf.value(naive.value() or ""), datetime.datetime(2026, 5, 6))  # type: ignore[union-attr]
        q = "SELECT (RAND() AS ?r) (STRUUID() AS ?u) (UUID() AS ?i) { VALUES ?x { 1 2 3 } }"
        first = sparql.query(s, q, seed=7)
        assert isinstance(first, sparql.Solutions)
        self.assertEqual(sparql.query(s, q, seed=7), first)
        self.assertNotEqual(sparql.query(s, q, seed=8), first)
        self.assertEqual(len({row[0] for row in first.rows}), 3)
        self.assertTrue(all(0 <= float(rdf.value(row[0] or "")) < 1 for row in first.rows))  # type: ignore[arg-type]
        self.assertTrue(all((row[2] or "").startswith("urn:uuid:") for row in first.rows))

    def test_the_caller_answers_service(self) -> None:
        near = rdf.parse("<urn:a> <urn:p> <urn:b>, <urn:c> .", "turtle")
        far = rdf.parse("<urn:b> <urn:q> 1, 2 . <urn:z> <urn:q> 3 .", "turtle")
        asked = []

        def service(iri: str, text: str) -> sparql.Solutions:
            asked.append((iri, text))
            # What an endpoint sends, and a query within the query.
            result = _solutions(sparql.query(far, text))
            return _solutions(sparql.read_results(sparql.to_json(result), "json"))

        text = "SELECT ?o ?x { ?s <urn:p> ?o SERVICE <urn:far> { ?o <urn:q> ?x } }"
        result = _solutions(sparql.query(near, text, service=service))
        one = rdf.literal(1), rdf.literal(2)
        self.assertEqual(sorted(result.rows), [("urn:b", x) for x in one])
        values = "VALUES (?o) {\n  (<urn:b>)\n  (<urn:c>)\n}"
        self.assertEqual(asked, [("urn:far", "SELECT ?o ?x WHERE { ?o <urn:q> ?x }\n" + values)])

        class OwnError(Exception):
            pass

        def failing(error: BaseException) -> Callable[..., Any]:
            def function(*_: object) -> Any:
                raise error

            return function

        silent = text.replace("SERVICE", "SERVICE SILENT")
        error = OwnError("no route")
        with self.assertRaises(OwnError) as caught:
            sparql.query(near, text, service=failing(error))
        self.assertIs(caught.exception, error)
        ignored = _solutions(sparql.query(near, silent, service=failing(error)))
        self.assertEqual(ignored.rows, (("urn:b", None), ("urn:c", None)))
        with self.assertRaises(KeyboardInterrupt):
            sparql.query(near, silent, service=failing(KeyboardInterrupt()))

        # Python handles signals in str(), too, so that can raise anything.
        class Unreadable(Exception):
            def __init__(self, error: BaseException) -> None:
                self.error = error

            def __str__(self) -> str:
                raise self.error

        with self.assertRaises(KeyboardInterrupt):
            sparql.query(near, silent, service=failing(Unreadable(KeyboardInterrupt())))
        ignored = _solutions(sparql.query(near, silent, service=failing(Unreadable(OwnError()))))
        self.assertEqual(ignored.rows, (("urn:b", None), ("urn:c", None)))
        with self.assertRaisesRegex(TypeError, "service must return Solutions, not int"):
            sparql.query(near, silent, service=lambda *_: 1)  # type: ignore[arg-type]
        with self.assertRaisesRegex(TypeError, "service must be callable, not str"):
            sparql.query(near, text, service="urn:far")  # type: ignore[arg-type]

        token = cg.CancellationToken()

        def cancelling(iri: str, text: str) -> sparql.Solutions:
            token.cancel()
            return service(iri, text)

        with self.assertRaises(cg.ComputationCancelledError), cg.cancellation(token):
            sparql.query(near, silent, service=cancelling)

    def test_silent_does_not_hide_a_signal_while_an_error_is_told(self) -> None:
        """A signal can arrive in any call of ``__str__``, which may fail by itself as well."""

        class OwnError(Exception):
            def __init__(self, *outcomes: BaseException | None) -> None:
                self.outcomes = list(outcomes)

            def __str__(self) -> str:
                outcome = self.outcomes.pop(0) if len(self.outcomes) > 1 else self.outcomes[0]
                if outcome is not None:
                    raise outcome
                return "no route"

        s, silent = rdf.parse("", "nt"), "SELECT * { SERVICE SILENT <urn:f> {} }"
        fails = LookupError("no text")
        cases: dict[str, tuple[tuple[BaseException | None, ...], BaseException | None]] = {
            "none": ((None,), None),
            "none, and no text": ((fails,), None),
        }
        for signal in (KeyboardInterrupt("signal"), TimeoutError("signal")):
            for text in (None, fails):
                cases[f"{signal!r} at first, then {text!r}"] = (signal, text), signal
            cases[f"{signal!r} at the second attempt"] = (fails, signal, fails), signal
        for name, (outcomes, expected) in cases.items():

            def function(*_: object, outcomes: tuple[BaseException | None, ...] = outcomes) -> Any:
                raise OwnError(*outcomes)

            with self.subTest(name):
                if expected is None:
                    self.assertEqual(len(_solutions(sparql.query(s, silent, service=function))), 1)
                else:
                    with self.assertRaises(type(expected)) as caught:
                        sparql.query(s, silent, service=function)
                    self.assertIs(caught.exception, expected)

    def test_silent_does_not_hide_a_computation_that_the_function_stopped(self) -> None:
        s = rdf.parse("", "nt")

        def cancelled(*_: object) -> Any:
            token = cg.CancellationToken()
            token.cancel()
            with cg.cancellation(token):
                return sparql.select(s, "SELECT * {}")

        with self.assertRaises(cg.ComputationCancelledError):
            sparql.select(s, "SELECT * { SERVICE SILENT <urn:f> {} }", service=cancelled)
        g = s.branch()
        with self.assertRaises(cg.ComputationCancelledError):
            sparql.update(g, "INSERT DATA { <urn:x> <urn:p> 1 } ; LOAD SILENT <urn:d>", load=cancelled)
        self.assertEqual(g.edge_count, 0)

        enclosing = cg.CancellationToken()

        def cancelling(*_: object) -> Any:
            enclosing.cancel()
            return sparql.select(s, "SELECT * {}")

        with self.assertRaises(cg.ComputationCancelledError), cg.cancellation(enclosing):
            sparql.update(g, "LOAD SILENT <urn:d>", load=cancelling)
        self.assertEqual(g.edge_count, 0)

    def test_errors(self) -> None:
        s = _snapshot()
        text = f"SELECT ?x {{ ?x <{EX}名前> ?y ) }}"
        with self.assertRaises(cg.QuerySyntaxError) as caught:
            sparql.query(s, text)
        self.assertEqual(caught.exception.position, text.index(")"))
        with self.assertRaises(cg.QuerySyntaxError):
            sparql.query(s, "SELECT ?x { ?s ?p ?o } GROUP BY ?s")
        with self.assertRaises(cg.InvalidValueError):
            sparql.query(s, "SELECT * { SERVICE <http://example.org/sparql> { ?s ?p ?o } }")
        with self.assertRaises(cg.LimitExceededError):
            sparql.query(s, "SELECT * { ?a ?p ?b . ?c ?q ?d }", max_solutions=20)
        self.assertEqual(len(_solutions(sparql.query(s, "SELECT * { ?a ?p ?b }", max_solutions=20))), 9)
        with self.assertRaises(cg.GraphKindError):
            sparql.query(cg.Graph(directed=True).commit(), "SELECT * { ?s ?p ?o }")
        with self.assertRaises(cg.GraphKindError):
            sparql.query(cg.Graph(directed=False, multigraph=True).commit(), "SELECT * { ?s ?p ?o }")
        with self.assertRaises(cg.QuerySyntaxError):
            sparql.query(s, "INSERT DATA { <http://a> <http://b> <http://c> }")
        g = cg.Graph(directed=True, multigraph=True)
        with self.assertRaises(cg.QuerySyntaxError):
            sparql.update(g, "SELECT * {}")

    def test_operators_bind_as_in_the_grammar(self) -> None:
        # Texts without a hint of their structure; Python, whose operators have the same
        # precedence and associativity, is the oracle. Quotients terminate, so values are exact.
        rng = random.Random(432)

        def chain(part: Callable[[int], str], operators: str, depth: int, most: int = 3) -> str:
            out = part(depth)
            for _ in range(rng.randrange(most)):
                out += rng.choice(operators.split()).join("  ") + part(depth)
            return out

        def product(depth: int) -> str:
            return chain(factor, "*", depth) + rng.choice(["", "", " / 4", " / 2 / 5"])

        def factor(depth: int) -> str:
            if depth and rng.random() < 0.3:
                return rng.choice(["", "", "-", "+"]) + f"({chain(product, '+ -', depth - 1)})"
            return rng.choice(["", "", "", "-", "+", "- "]) + str(rng.randrange(1, 9))

        def comparison(depth: int) -> str:
            if depth and rng.random() < 0.4:
                return rng.choice(["", "!"]) + f"({chain(conjunction, '||', depth - 1)})"
            left, right = chain(product, "+ -", depth), chain(product, "+ -", depth)
            return f"{left} {rng.choice(['=', '!=', '<', '<=', '>', '>='])} {right}"

        def conjunction(depth: int) -> str:
            return chain(comparison, "&&", depth)

        s = _snapshot()
        for _ in range(150):
            number, truth = chain(product, "+ -", 3, 5), chain(conjunction, "||", 3, 4)
            python = re.sub(r"(\d+)", r"Fraction(\1)", number), re.sub(r"(\d+)", r"Fraction(\1)", truth)
            boolean = python[1].replace("||", "or").replace("&&", "and").replace("!(", "not (")
            boolean = re.sub(r" = ", " == ", boolean)
            want = eval(python[0], {"Fraction": fractions.Fraction}), eval(boolean, {"Fraction": fractions.Fraction})
            rows = _solutions(sparql.query(s, f"SELECT ({number} AS ?n) ({truth} AS ?t) {{}}")).rows
            n, t = (rdf.value(x or "") for x in rows[0])
            assert isinstance(n, (int, decimal.Decimal))
            self.assertEqual((fractions.Fraction(n), t), want, (number, truth))
        # A sign continues a sum; comparisons do not chain, and nothing but && and || follows IN.
        signed = sparql.query(s, "SELECT (1 -2 -3 AS ?a) (1 +2 *3 AS ?b) (2 IN (1 -2, 1 +1) AS ?c) {}")
        self.assertEqual([rdf.value(x or "") for x in _solutions(signed).rows[0]], [-4, 7, True])
        for bad in ("1 = 1 = 1", "1 < 2 < 3", "1 IN (1) = true", "1 = 1 IN (1)", "1 IN (1) + 1", "1 IN (1) -1"):
            with self.assertRaises(cg.QuerySyntaxError, msg=bad):
                sparql.query(s, f"SELECT ({bad} AS ?x) {{}}")

    def test_regex_and_replace(self) -> None:
        s = _snapshot()
        names = f"SELECT ?n {{ ?s <{EX}name> ?n FILTER(REGEX(?n, ?pattern, ?flags)) }} ORDER BY ?n"
        found = sparql.query(s, names, {"pattern": rdf.literal("^[ab]"), "flags": rdf.literal("i")})
        self.assertEqual([rdf.value(n or "") for n in found.column("n")], ["Bob", "Alice"])  # type: ignore[union-attr]
        # XML Schema syntax: \p{Lu} is an upper-case letter.
        upper = _solutions(
            sparql.query(s, f'SELECT ?n {{ ?s <{EX}name> ?n FILTER(REGEX(?n, "^\\\\p{{Lu}}[a-z]{{2}}$")) }}')
        )
        self.assertEqual(len(upper), 2)
        # An invalid pattern is an expression error: the filter rejects every solution.
        invalid = f'SELECT ?n {{ ?s <{EX}name> ?n FILTER(REGEX(?n, "(")) }}'
        self.assertEqual(len(_solutions(sparql.query(s, invalid))), 0)
        # So is one that nests too deep; it used to overflow the stack.
        for hostile in ("(" * 10_000 + "x" + ")" * 10_000, "[a-" * 20_000 + "[b]" + "]" * 20_000):
            deep = {"pattern": rdf.literal(hostile), "flags": rdf.literal("")}
            self.assertEqual(len(_solutions(sparql.query(s, names, deep))), 0)
        swapped = sparql.query(s, f'SELECT (REPLACE(?n, "^(.)(.*)$", "$2$1") AS ?r) {{ <{EX}alice> <{EX}name> ?n }}')
        self.assertEqual(swapped.value(), rdf.literal("liceA", language="en"))  # type: ignore[union-attr]
        # fn:replace refuses a pattern that matches the empty string: BIND leaves ?r unbound.
        empty = sparql.query(s, f'SELECT ?r {{ <{EX}alice> <{EX}name> ?n BIND(REPLACE(?n, "x*", "-") AS ?r) }}')
        self.assertEqual(empty.rows, ((None,),))  # type: ignore[union-attr]

    def test_concurrent_queries_share_a_snapshot(self) -> None:
        lines = "".join(f"<{EX}n{i}> <{EX}p> <{EX}n{i + 1}> .\n" for i in range(400))
        s = rdf.parse(lines, "nt")
        results: list[int] = []

        def work() -> None:
            got = sparql.query(s, f"SELECT (COUNT(*) AS ?n) {{ ?a <{EX}p>+ ?b }}")
            results.append(int(rdf.value(got.value() or "")))  # type: ignore[union-attr, arg-type]

        threads = [threading.Thread(target=work) for _ in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(results, [400 * 401 // 2] * 4)


class Plans(unittest.TestCase):
    def test_explain_takes_the_arguments_of_query(self) -> None:
        s = rdf.parse("<http://e/a> <http://e/p> <http://e/b> , <http://e/c> .", "turtle")
        text = "SELECT ?o { ?s <p> ?o }"
        plan = sparql.explain(s, text, {"s": "http://e/a"}, run=True, base="http://e/")
        step = next(step for step in plan.steps if step.kind == "triple")
        self.assertEqual((step.access, step.estimate, step.binds, step.rows, step.tried), ("subject", 2, ("o",), 2, 2))
        self.assertEqual(plan, sparql.explain(s, text, {"s": "http://e/a"}, run=True, base="http://e/"))
        now = "SELECT (NOW() AS ?t) {}"
        self.assertIsNone(sparql.explain(s, now).steps[-1].rows)
        with self.assertRaises(cg.InvalidValueError):
            sparql.explain(s, now, run=True)
        self.assertEqual(sparql.explain(s, now, run=True, now=datetime.datetime(2026, 1, 1)).steps[-1].rows, 1)
        with self.assertRaises(cg.LimitExceededError):
            sparql.explain(s, "SELECT * { ?s ?p ?o }", run=True, max_solutions=1)
        with self.assertRaises(cg.GraphKindError):
            sparql.explain(cg.Graph().commit(), "SELECT * { ?s ?p ?o }")
        self.assertIsInstance(plan, cg.QueryPlan)

    def test_a_service_inside_exists_gets_the_values_in_the_pattern(self) -> None:
        s = rdf.parse("<urn:a> <urn:p> <urn:b> . <urn:a> <urn:q> <urn:c> .", "turtle")

        def ask(_: str, query: str) -> sparql.Solutions:
            return sparql.select(s, query)

        for pattern in ("?a <urn:p> ?x MINUS { ?a <urn:q> ?y }", "FILTER(?a = <urn:a>)"):
            for group in (pattern, f"SERVICE <urn:f> {{ {pattern} }}"):
                for no, expected in (("", True), ("NOT ", False)):
                    where = f"VALUES ?a {{ <urn:a> }} FILTER {no}EXISTS {{ {group} }}"
                    with self.subTest(where=where):
                        self.assertIs(sparql.ask(s, f"ASK {{ {where} }}", service=ask), expected)
                        text = f"INSERT {{ ?a <urn:r> 1 }} WHERE {{ {where} }}"
                        done = sparql.update(s.branch(), text, service=ask)
                        self.assertEqual(done.inserted, int(expected))

    def test_explain_asks_a_service_only_in_a_run(self) -> None:
        near = rdf.parse("<urn:a> <urn:p> <urn:b>, <urn:c> .", "turtle")
        far = rdf.parse("<urn:b> <urn:q> 1, 2 .", "turtle")
        asked: list[str] = []

        def service(iri: str, text: str) -> sparql.Solutions:
            asked.append(iri)
            return sparql.select(far, text)

        text = "SELECT ?o ?x { ?s <urn:p> ?o SERVICE <urn:far> { ?o <urn:q> ?x } }"
        step = sparql.explain(near, text, service=service).steps[1]
        self.assertEqual(asked, [])
        self.assertEqual((step.kind, step.access, step.binds, step.tried), ("service", "service", ("x",), None))
        self.assertEqual(step.lookup, "asked for ?o ?x, with the values of ?o where they can be sent")
        step = sparql.explain(near, text, run=True, service=service).steps[1]
        self.assertEqual(step.lookup, "asked for ?o ?x, with the values of ?o")
        self.assertEqual((asked, step.rows, step.tried), (["urn:far"], 2, 1))
        with self.assertRaisesRegex(cg.InvalidValueError, "SERVICE <urn:far>"):
            sparql.explain(near, text)
        silent = sparql.explain(near, text.replace("SERVICE", "SERVICE SILENT"), run=True)
        self.assertEqual([step.rows for step in silent.steps if step.kind == "service"], [1])

        error = LookupError("no route")

        def failing(iri: str, text: str) -> sparql.Solutions:
            raise error

        with self.assertRaises(LookupError) as caught:
            sparql.explain(near, text, run=True, service=failing)
        self.assertIs(caught.exception, error)
        with self.assertRaisesRegex(TypeError, "service must be callable, not str"):
            sparql.explain(near, text, service="urn:far")  # type: ignore[arg-type]


class Updates(unittest.TestCase):
    def test_update_operations(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        rdf.load_into(g, DATA, "turtle")
        g.commit("data")
        result = sparql.update(
            g,
            f"""PREFIX : <{EX}>
            INSERT DATA {{ :dan :age 19 . GRAPH :people {{ :dan :knows :alice }} }} ;
            DELETE {{ ?p :age ?a }} INSERT {{ ?p :age ?b }} WHERE {{ ?p :age ?a BIND(?a + 1 AS ?b) }} ;
            DELETE WHERE {{ ?x :name "Bob" }}""",
        )
        self.assertEqual(result, sparql.UpdateResult(operations=3, deleted=5, inserted=6))
        self.assertTrue(g.uncommitted)
        s = g.commit("updated")
        ages = sparql.query(s, f"SELECT ?p ?a {{ ?p <{EX}age> ?a }} ORDER BY ?a")
        self.assertEqual([rdf.value(a or "") for a in ages.column("a")], [20, 26, 31, 42])  # type: ignore[union-attr]
        self.assertEqual(rdf.graphs(s), [EX + "people"])
        self.assertFalse(sparql.query(s, f'ASK {{ ?x <{EX}name> "Bob" }}'))
        sparql.update(g, f"COPY <{EX}people> TO DEFAULT ; CLEAR GRAPH <{EX}people>")
        s2 = g.commit("copied")
        self.assertEqual(rdf.graphs(s2), [])
        self.assertEqual([tuple(q) for q in rdf.quads(s2)], [(EX + "dan", EX + "knows", EX + "alice", None)])

    def test_updates_are_atomic(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        rdf.load_into(g, DATA, "turtle")
        base = g.commit("data")
        sparql.update(g, f"INSERT DATA {{ <{EX}x> <{EX}p> 1 }}")
        failing = [
            f"INSERT DATA {{ <{EX}y> <{EX}p> 2 }} ; DROP GRAPH <{EX}missing>",
            f"INSERT DATA {{ GRAPH <{EX}g> {{ <{EX}y> <{EX}p> 2 }} }} ; CREATE GRAPH <{EX}g>",
            f"INSERT DATA {{ <{EX}y> <{EX}p> 2 }} ; LOAD <{EX}document>",
            f"INSERT DATA {{ <{EX}y> <{EX}p> 2 }} ; INSERT DATA {{ <{EX}y> <{EX}p> 3 ",
        ]
        for text in failing:
            with self.assertRaises(cg.InvalidValueError, msg=text):
                sparql.update(g, text)
        expected = base.branch()
        sparql.update(expected, f"INSERT DATA {{ <{EX}x> <{EX}p> 1 }}")
        self.assertEqual(g.commit("after").content_digest(), expected.commit().content_digest())
        self.assertEqual(
            sparql.update(g, f"LOAD SILENT <{EX}document> ; CLEAR SILENT GRAPH <{EX}missing>"),
            sparql.UpdateResult(2, 0, 0),
        )
        self.assertFalse(g.uncommitted)

    def test_the_caller_answers_load(self) -> None:
        documents: dict[str, Any] = {
            EX + "dir/a": ("<> <p> _:x . _:x <p> <../b> .", "turtle"),
            EX + "utf16": (
                '<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"/>'.encode("utf-16"),
                "rdfxml",
            ),
            EX + "snapshot": _snapshot(),
            EX + "bad": ("<> <p> 1 .\n<> <p", "turtle"),
            EX + "wrong": 3,
        }
        g, expected = (cg.Graph(directed=True, multigraph=True) for _ in range(2))
        text = f"LOAD <{EX}dir/a> ; LOAD <{EX}dir/a> ; LOAD <{EX}utf16> ; LOAD <{EX}snapshot>"
        self.assertEqual(sparql.update(g, text, load=documents.__getitem__).operations, 4)
        for _ in range(2):
            rdf.append_into(expected, documents[EX + "dir/a"][0], "turtle", base=EX + "dir/a")
        rdf.append_into(expected, DATA, "turtle")
        before = g.commit()
        self.assertEqual(before.content_digest(), expected.commit().content_digest())
        # The function reads what needs more than a format, such as JSON-LD whose context is somewhere else.
        remote = {"http://far/context": {"@context": {"p": EX + "p"}}}
        named = '{"@context": "http://far/context", "@id": "", "p": 1}'
        far = cg.Graph(directed=True, multigraph=True)
        sparql.update(far, f"LOAD <{EX}far>", load=lambda iri: rdf.parse(named, "jsonld", base=iri, contexts=remote))
        plain = rdf.parse(f"<{EX}far> <{EX}p> 1 .", "turtle")
        self.assertEqual(far.commit().content_digest(), plain.content_digest())
        with self.assertRaises(cg.RdfSyntaxError):
            sparql.update(far, f"LOAD <{EX}far>", load=lambda _: (named, "jsonld"))
        for name, error in [("bad", cg.RdfSyntaxError), ("missing", KeyError), ("wrong", TypeError)]:
            request = f"CLEAR ALL ; LOAD <{EX}dir/a> ; LOAD <{EX}{name}>"
            with self.subTest(name), self.assertRaises(error):
                sparql.update(g, request, load=documents.__getitem__)
            self.assertFalse(g.uncommitted)
        silent = f"LOAD SILENT <{EX}bad> ; LOAD SILENT <{EX}missing>"
        self.assertEqual(sparql.update(g, silent, load=documents.__getitem__), sparql.UpdateResult(2, 0, 0))
        with self.assertRaisesRegex(RuntimeError, "in use"):
            sparql.update(g, f"LOAD <{EX}a>", load=lambda _: g.commit())

    def test_bytes_that_are_no_text_are_a_malformed_document(self) -> None:
        text = f"LOAD <{EX}d> ; INSERT DATA {{ <{EX}x> <{EX}p> 1 }}"
        silent = text.replace("LOAD", "LOAD SILENT")
        g = rdf.parse("", "nt").branch()

        def giving(answer: Any) -> Callable[[str], Any]:
            return lambda _: answer

        for data, offset in [((b"\xff", "nt"), 0), ((b"\xff\xfe\x00", "rdfxml"), 2)]:
            with self.subTest(data), self.assertRaises(cg.RdfSyntaxError) as caught:
                sparql.update(g, text, load=giving(data))
            self.assertEqual(caught.exception.offset, offset)
            self.assertEqual(g.edge_count, 0)
            result = sparql.update(g.commit().branch(), silent, load=giving(data))
            self.assertEqual((result.operations, result.deleted, result.inserted), (2, 0, 1))
        for wrong, error in [
            ((1, "nt"), TypeError),
            ((b"", 1), TypeError),
            ((b"\xff", "yaml"), cg.InvalidValueError),
        ]:
            with self.subTest(wrong), self.assertRaises(error):
                sparql.update(g, silent, load=giving(wrong))
            self.assertEqual(g.edge_count, 0)

    def test_the_caller_answers_service_in_updates(self) -> None:
        far = rdf.parse(f"<{EX}b> <{EX}q> 1 . <{EX}c> <{EX}q> 2 .", "turtle")
        asked = []

        def service(iri: str, text: str) -> sparql.Solutions:
            asked.append(text.partition("VALUES")[2].count(f"<{EX}"))
            if iri == EX + "down":
                raise error
            return _solutions(sparql.query(far, text))

        def load(iri: str) -> tuple[str, str]:
            if iri == EX + "down":
                raise unread
            return f"<a> <p> <{iri}> .", "turtle"

        # Two exceptions with the same text, of which the first is ignored.
        error, unread = KeyError("down"), KeyError("down")
        g = cg.Graph(directed=True, multigraph=True)
        pull = f"INSERT {{ ?o <{EX}r> ?x }} WHERE {{ ?s <{EX}p> ?o SERVICE <{EX}far> {{ ?o <{EX}q> ?x }} }}"
        text = f"LOAD <{EX}b> ; LOAD <{EX}c> ; {pull}"
        self.assertEqual(sparql.update(g, text, load=load, service=service), sparql.UpdateResult(3, 0, 4))
        self.assertEqual(asked, [2])
        rows = _solutions(sparql.query(g.commit(), f"SELECT ?o ?x {{ ?o <{EX}r> ?x }}")).rows
        self.assertEqual(sorted(rows), [(EX + "b", rdf.literal(1)), (EX + "c", rdf.literal(2))])
        failing = pull.replace(EX + "far", EX + "down")
        for request, expected in [
            (f"CLEAR ALL ; LOAD <{EX}b> ; LOAD SILENT <{EX}down> ; {failing}", error),
            (f"{failing.replace('SERVICE', 'SERVICE SILENT')} ; LOAD <{EX}down>", unread),
        ]:
            with self.assertRaises(KeyError) as caught:
                sparql.update(g, request, load=load, service=service)
            self.assertIs(caught.exception, expected)
            self.assertFalse(g.uncommitted)
        with self.assertRaisesRegex(cg.InvalidValueError, "SERVICE"):
            sparql.update(g, pull, load=load)
        with self.assertRaisesRegex(TypeError, "service must be callable, not str"):
            sparql.update(g, pull, service="urn:far")  # type: ignore[arg-type]
        with self.assertRaisesRegex(RuntimeError, "in use"):
            sparql.update(g, pull, service=lambda *_: g.commit())  # type: ignore[arg-type]

    def test_blank_nodes_keep_the_rdf_mapping(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        sparql.update(g, f"INSERT DATA {{ _:a <{EX}p> _:b . _:b <{EX}q> 1 }}")
        sparql.update(g, f"INSERT {{ ?x <{EX}r> [ <{EX}from> ?x ] }} WHERE {{ ?x <{EX}q> ?v }}")
        s = g.commit("blank")
        doc = rdf.serialize(s, "nquads")
        # The workspace holds what loading the resulting dataset gives: the same labels.
        self.assertEqual(rdf.parse(doc, "nquads").content_digest(), s.content_digest())
        self.assertEqual(rdf.serialize(rdf.parse(doc, "nquads"), "nquads"), doc)
        self.assertEqual(len(rdf.triples(s)), 4)
        with self.assertRaises(cg.GraphKindError):
            sparql.update(cg.Graph(directed=True), "INSERT DATA { <http://a> <http://b> <http://c> }")

    def test_updates_leave_alone_what_rdf_does_not_see(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        g.add_nodes(["urn:a", "urn:b", "urn:unused"])
        g.set_node_attr("urn:a", "v", 1)
        g.add_parallel_edge("urn:a", "urn:b", 42, key="urn:p")
        before = g.commit("a graph")
        result = sparql.update(g, "INSERT DATA { [] <urn:q> 1 }")
        self.assertEqual(result, sparql.UpdateResult(operations=1, deleted=0, inserted=1))
        after = g.commit("and a blank node")
        change = cg.diff(before, after)
        self.assertEqual((len(change.added_nodes), change.removed_nodes), (2, []))
        self.assertEqual((len(change.added_edges), change.removed_edges, change.weight_changes), (1, [], []))
        self.assertEqual(change.node_attr_changes, [])
        self.assertEqual((after.weight("urn:a", "urn:b"), after.node_attrs("urn:a")), (42, {"v": 1}))
        # A query sees the triple and nothing else, and what is more than RDF is not written as RDF.
        rows = sparql.query(before, "SELECT * { ?s ?p ?o }")
        self.assertEqual(_solutions(rows).rows, (("urn:a", "urn:p", "urn:b"),))
        with self.assertRaises(cg.InvalidValueError):
            rdf.serialize(before)


# --- rdflib oracle -----------------------------------------------------------------------------

P = [f"<{EX}p{i}>" for i in range(3)]
Q = [f"<{EX}q{i}>" for i in range(2)]
VARS = ["?a", "?b", "?c", "?d"]
INTEGER = XSD + "integer"
SET_PATH = re.compile(r"(?P<star>[>)])[*?]|!\((?=<)")
VARIABLE = re.compile(r"\?[a-d]\b")
FROM = f"FROM <{EX}g1> FROM NAMED <{EX}g2>"
MERGE = f"FROM <{EX}g1> FROM <{EX}g2>"
NUMERIC = {XSD + t for t in ("integer", "decimal", "double", "float", "int", "long")}


def gen_data(rng: random.Random) -> str:
    """5 to 25 quads over six IRIs, two blank nodes, a few literals and two named graphs, which
    always hold a quad each (graph management operations then act on graphs that exist)."""
    nodes = [f"<{EX}n{i}>" for i in range(6)] + ["_:b0", "_:b1"]
    lits = [f'"{i}"^^<{INTEGER}>' for i in range(1, 6)] + ['"a"', '"bc"', '"x"@en', f'"1.5"^^<{XSD}decimal>']
    lines = {f"<{EX}n0> {P[0]} <{EX}n1> <{EX}g1> .\n", f'<{EX}n1> {P[1]} "a" <{EX}g2> .\n'}
    for _ in range(rng.randint(5, 25)):
        s = rng.choice(nodes)
        p = rng.choice(P)
        o = rng.choice(nodes) if p == P[0] else rng.choice(lits) if p == P[2] else rng.choice(nodes + lits)
        g = rng.choice(["", "", "", f" <{EX}g1>", f" <{EX}g2>"])
        lines.add(f"{s} {p} {o}{g} .\n")
    return "".join(sorted(lines))


def gen_var(rng: random.Random, pool: list[str] | None = None) -> str:
    return rng.choice(pool or VARS)


def gen_node(rng: random.Random, pool: list[str] | None = None) -> str:
    return gen_var(rng, pool) if rng.random() < 0.85 else rng.choice([f"<{EX}n0>", f"<{EX}n1>", f"<{EX}n2>"])


def gen_path(rng: random.Random) -> str:
    def p() -> str:
        return rng.choice(P[:2])

    return rng.choice(
        [
            f"{p()}+",
            f"{p()}*",
            f"{p()}?",
            f"{p()}/{p()}",
            f"({p()}|{p()})",
            f"^{p()}",
            f"!({p()})",
            f"({p()}/^{p()})+",
            f"(^{p()}|{p()}/{p()})*",
        ]
    )


def gen_triple(rng: random.Random, pool: list[str] | None = None) -> str:
    s, o = gen_node(rng, pool), gen_node(rng, pool)
    k = rng.random()
    if k < 0.2:
        return f"{s} {gen_path(rng)} {o} ."
    if k < 0.3:
        return f"{s} ?pv {o} ."
    return f"{s} {rng.choice(P)} {o} ."


def is_num(v: str) -> str:
    return f"(BOUND({v}) && isNumeric({v}))"


def gen_filter(rng: random.Random, pool: list[str] | None = None, depth: int = 0) -> str:
    """A filter over the variables of ``pool`` whose atoms never raise an error (rdflib's
    ``&&`` gets errors wrong)."""
    v, w = gen_var(rng, pool), gen_var(rng, pool)
    k = rng.random()
    if depth < 2 and k < 0.15:
        return f"({gen_filter(rng, pool, depth + 1)} && {gen_filter(rng, pool, depth + 1)})"
    if depth < 2 and k < 0.25:
        return f"({gen_filter(rng, pool, depth + 1)} || {gen_filter(rng, pool, depth + 1)})"
    if depth < 2 and k < 0.3:
        return f"!({gen_filter(rng, pool, depth + 1)})"
    k = rng.random()
    if k < 0.1:
        return f"BOUND({v})"
    if k < 0.15:
        return f"EXISTS {{ {v} {rng.choice(P)} ?e{depth} }}"
    if k < 0.2:
        return f"NOT EXISTS {{ {v} {rng.choice(P)} {w} }}"
    if k < 0.27:
        # The solution also binds the variables of a subquery, projected or not.
        e, p = f"?e{depth}", rng.choice(P)
        subquery = rng.choice(
            [
                f"SELECT {v} {{ {v} {p} {e} }}",
                f"SELECT {e} {{ {v} {p} {e} OPTIONAL {{ {e} {rng.choice(P)} {w} }} }}",
                f"SELECT {v} {{ {v} {p} {e} }} GROUP BY {v} HAVING (COUNT({e}) > 1)",
            ]
        )
        return f"{rng.choice(['', 'NOT '])}EXISTS {{ {{ {subquery} }} }}"
    atom = rng.choice(
        [
            f"isIRI({v})",
            f"isBlank({v})",
            f"isLiteral({v})",
            f"isNumeric({v}) && {v} > 1",
            f"isNumeric({v}) && {v} * 2 <= 4",
            f"isNumeric({v}) && {v} / 2 < 1",
            f"({v} = <{EX}n1> || {v} = <{EX}n2>)",
            f"{v} IN (<{EX}n0>, <{EX}n3>)",
            f"{v} NOT IN (<{EX}n0>, 2)",
            f"isLiteral({v}) && STRLEN(STR({v})) = 1",
            f'isLiteral({v}) && CONTAINS(STR({v}), "c")',
            f'isLiteral({v}) && STRENDS(UCASE(STR({v})), "C")',
            f'isIRI({v}) && STRSTARTS(STR({v}), "{EX}n")',
            f'isIRI({v}) && STRAFTER(STR({v}), "{EX}") = "n2"',
            f"BOUND({w}) && sameTerm({v}, {w})",
            f"isNumeric({v}) && {is_num(w)} && {v} + {w} = 3",
            f'isLiteral({v}) && LANG({v}) = "en"',
            f'isLiteral({v}) && langMatches(LANG({v}), "*")',
            f"isLiteral({v}) && DATATYPE({v}) = <{INTEGER}>",
            f'isLiteral({v}) && REGEX(STR({v}), "^[ab1-3]")',
            f'isLiteral({v}) && REGEX({v}, "C|X", "i")',
            f'isIRI({v}) && REGEX(STR({v}), "n[0-2]$")',
            f'isLiteral({v}) && !REGEX(STR({v}), "^[0-9.]+$")',
        ]
    )
    return f"(BOUND({v}) && {atom})"


def gen_bind(rng: random.Random, pool: list[str] | None = None) -> str:
    v = gen_var(rng, pool)
    known = f'IF(isBlank({v}), "_", STR({v}))'
    return rng.choice(
        [
            f"COALESCE({v}, 0)",
            f"IF(BOUND({v}), 1, 0)",
            f"IF({is_num(v)}, {v} + 1, -1)",
            known,
            f'UCASE(IF(isLiteral({v}), STR({v}), ""))',
            f'CONCAT("<", COALESCE({known}, "-"), ">")',
            f'STRLEN(COALESCE({known}, ""))',
            f"IF({is_num(v)}, {v} * {v}, 0)",
            f"IF({is_num(v)}, ABS({v} - 3), 0)",
            f"IF({is_num(v)}, FLOOR({v} * 2) + CEIL({v} / 4), 0)",
            f'SUBSTR(COALESCE({known}, "abc"), 2, 2)',
            f"IF(isLiteral({v}), DATATYPE({v}), <{EX}none>)",
            f'STRDT(COALESCE({known}, "z"), <{EX}dt>)',
            f'STRLANG(COALESCE({known}, "z"), "de")',
            f'IF(isLiteral({v}), REPLACE(STR({v}), "([a-c])", "<$1>"), "-")',
            f'IF(isIRI({v}), REPLACE(STR({v}), "^.*/", ""), "-")',
        ]
    )


def gen_group(rng: random.Random, depth: int = 0, variables: list[str] | None = None) -> str:
    parts = [gen_triple(rng, variables) for _ in range(rng.randint(1, 2))]
    # The filters, binds and MINUS of a nested group use only variables the group binds
    # itself, and VALUES come last in their group (see the module docstring).
    pool = sorted(set(VARIABLE.findall(" ".join(parts)))) if depth else VARS
    values = []
    for i in range(rng.randint(0, 3)):
        k = rng.random()
        if depth < 2 and k < 0.15:
            parts.append(f"OPTIONAL {{ {gen_group(rng, depth + 1)} }}")
        elif depth < 2 and k < 0.25:
            parts.append(f"{{ {gen_group(rng, depth + 1)} }} UNION {{ {gen_group(rng, depth + 1)} }}")
        elif depth < 2 and k < 0.32:
            if pool:
                parts.append(f"MINUS {{ {gen_group(rng, depth + 1, pool if depth else None)} }}")
        elif k < 0.5:
            if pool:
                parts.append(f"FILTER({gen_filter(rng, pool)})")
        elif k < 0.6:
            if pool:
                parts.append(f"BIND({gen_bind(rng, pool)} AS ?z{depth}{i})")
        elif k < 0.68:
            values.append(f'VALUES {gen_var(rng)} {{ <{EX}n0> <{EX}n1> "a" 2 UNDEF }}')
        elif depth < 2 and k < 0.75:
            parts.append(f"GRAPH ?g{depth} {{ {gen_group(rng, depth + 1)} }}")
        elif depth < 1 and k < 0.8:
            parts.append(f"{{ SELECT DISTINCT {gen_var(rng)} WHERE {{ {gen_group(rng, depth + 1)} }} }}")
        else:
            parts.append(gen_triple(rng, variables))
    return " ".join(parts + values)


def without_set_paths(g: str) -> str:
    """``g`` without the paths rdflib gives duplicates for: ``p+`` for ``p*`` and ``p?``, and ``p``
    for ``!(p)``."""
    return SET_PATH.sub(lambda m: f"{m['star']}+" if m["star"] else "(", g)


def gen_query(rng: random.Random) -> str:
    g = gen_group(rng)
    k = rng.random()
    if k < 0.2 or 0.42 <= k < 0.46:
        g = without_set_paths(g)
    if k < 0.12:
        v = gen_var(rng)
        if k < 0.04:
            key = f"(IF(BOUND({v}) && !isBlank({v}), STRLEN(STR({v})), 0) AS ?k)"
            return f"SELECT ?k (SUM(?k) AS ?s) (COUNT({v}) AS ?n) WHERE {{ {g} }} GROUP BY {key} HAVING (SUM(?k) > 0)"
        return f"SELECT {v} (COUNT(*) AS ?n) (COUNT(DISTINCT ?b) AS ?m) WHERE {{ {g} }} GROUP BY {v}"
    if k < 0.2:
        return (
            f"SELECT ?s (SUM(?o) AS ?sum) (MIN(?o) AS ?min) (MAX(?o) AS ?max) (AVG(?o) AS ?avg) (COUNT(?o) AS ?n) "
            f"WHERE {{ ?s {P[2]} ?o FILTER(isNumeric(?o)) "
            f"{without_set_paths(gen_triple(rng))} }} "
            "GROUP BY ?s HAVING (COUNT(?o) > 1)"
        )
    if k < 0.26:
        return f"SELECT DISTINCT * WHERE {{ {g} }}"
    if k < 0.3:
        return f"ASK {{ {g} }}"
    if k < 0.36:
        return (
            f"SELECT DISTINCT ?o WHERE {{ ?s {P[2]} ?o FILTER(isNumeric(?o)) {gen_triple(rng)} }} "
            "ORDER BY DESC(?o) LIMIT 2"
        )
    if k < 0.42:
        # rdflib's duplicates of p*, p? and !(p) solutions would give extra blank nodes.
        where = f"{{ SELECT DISTINCT * WHERE {{ {g} }} }}" if SET_PATH.search(g) else g
        return f"CONSTRUCT {{ ?a <{EX}q> ?b . ?b <{EX}r> [ <{EX}v> ?c ] }} WHERE {{ {where} }}"
    if k < 0.46:
        return f"SELECT (COUNT(*) AS ?n) (COUNT(DISTINCT *) AS ?m) WHERE {{ {g} }}"
    if k < 0.52:
        return f"SELECT * {rng.choice([FROM, MERGE])} WHERE {{ {g} }}"
    return f"SELECT * WHERE {{ {g} }}"


def gen_template(rng: random.Random, insert: bool, graph: bool) -> str:
    """Triples over ?s, which every WHERE clause binds to a subject (no literal subjects), and
    ?o; with ``graph`` also in the graph ?g. Insert templates have fresh blank nodes and use the
    predicates ``q0`` and ``q1``, which no delete template mentions: rdflib applies the delete
    and insert templates solution by solution, where the specification deletes for every
    solution first."""
    out = []
    for i in range(rng.randint(1, 2)):
        new = f"_:new{i}"
        o = rng.choice(["?o", "?s", f"<{EX}n3>", '"t"', "7"] + ([new] if insert else []))
        t = f"?s {rng.choice(Q if insert else P[:2])} {o} ."
        if o == new:
            t += f" {new} {P[2]} ?o ."
        out.append(rng.choice([t, t, f"GRAPH <{EX}g1> {{ {t} }}"] + ([f"GRAPH ?g {{ {t} }}"] if graph else [])))
    return " ".join(out)


def gen_where(rng: random.Random) -> tuple[str, bool]:
    """A WHERE clause binding ?s and ?o, and whether it always binds ?g."""
    graph = rng.random() < 0.3
    core = (
        f"GRAPH ?g {{ ?s {rng.choice(P)} ?o }}"
        if graph
        else rng.choice(
            [
                f"?s {rng.choice(P)} ?o .",
                f"?s {rng.choice(P)} ?o . OPTIONAL {{ GRAPH ?g {{ ?s ?any ?o }} }}",
                f"?s {gen_path(rng)} ?o . FILTER(!isLiteral(?s))",
            ]
        )
    )
    renamed = gen_filter(rng).replace("?a", "?o").replace("?b", "?s").replace("?c", "?o").replace("?d", "?s")
    return f"{core} {rng.choice(['', f'FILTER({renamed})'])}", graph


def gen_ground(rng: random.Random, blanks: bool) -> str:
    # Two operations of one request may not share a blank node label in INSERT DATA.
    tag = rng.randrange(10**9)

    def term(objects: bool) -> str:
        pool = [f"<{EX}n{i}>" for i in range(6)] + (['"a"', "2", f'"1.5"^^<{XSD}decimal>', '"x"@en'] if objects else [])
        return rng.choice(pool + ([f"_:k{tag}", f"_:m{tag}"] if blanks else []))

    def triples() -> str:
        return " ".join(f"{term(False)} {rng.choice(P)} {term(True)} ." for _ in range(rng.randint(1, 3)))

    return rng.choice(
        [
            triples(),
            f"GRAPH <{EX}g{rng.randint(1, 3)}> {{ {triples()} }}",
            f"{triples()} GRAPH <{EX}g1> {{ {triples()} }}",
        ]
    )


def gen_operation(rng: random.Random) -> str:
    k = rng.random()
    if k < 0.15:
        return f"INSERT DATA {{ {gen_ground(rng, True)} }}"
    if k < 0.3:
        return f"DELETE DATA {{ {gen_ground(rng, False)} }}"
    if k < 0.4:
        return f"DELETE WHERE {{ ?s {rng.choice(P)} ?o . {rng.choice(['', f'?o {P[0]} ?x .'])} }}"
    if k < 0.55:
        where, graph = gen_where(rng)
        return (
            f"DELETE {{ {gen_template(rng, False, graph)} }} "
            f"INSERT {{ {gen_template(rng, True, graph)} }} WHERE {{ {where} }}"
        )
    if k < 0.65:
        where, graph = gen_where(rng)
        return f"INSERT {{ {gen_template(rng, True, graph)} }} WHERE {{ {where} }}"
    if k < 0.72:
        g = rng.choice(["g1", "g2"])
        return (
            f"WITH <{EX}{g}> DELETE {{ ?s {P[1]} ?o }} INSERT {{ ?o {P[0]} ?s }} "
            f"WHERE {{ ?s {P[1]} ?o FILTER(!isLiteral(?o)) }}"
        )
    if k < 0.77:
        return f"DELETE {{ GRAPH ?g {{ ?s ?p ?o }} }} WHERE {{ GRAPH ?g {{ ?s ?p ?o FILTER(?p != {P[2]}) }} ?o ?q ?s }}"
    return ""


def gen_management(rng: random.Random) -> str:
    """One graph management operation on graphs that exist (the default graph, ``g1``, ``g2``)."""
    g = rng.choice([f"GRAPH <{EX}g1>", f"GRAPH <{EX}g2>", "DEFAULT", "NAMED", "ALL"])

    def ref() -> str:
        return rng.choice([f"<{EX}g1>", f"<{EX}g2>", "DEFAULT"])

    return rng.choice(
        [
            f"CLEAR {g}",
            f"DROP {g}",
            f"ADD {ref()} TO {ref()}",
            f"COPY {ref()} TO {ref()}",
            f"MOVE {ref()} TO {ref()}",
            f"COPY {ref()} TO <{EX}g3>",
        ]
    )


def gen_update(rng: random.Random) -> str:
    if rng.random() < 0.2:
        return gen_management(rng)
    ops = [op for op in (gen_operation(rng) for _ in range(rng.randint(1, 3))) if op]
    return " ;\n".join(ops) or f"INSERT DATA {{ {gen_ground(rng, True)} }}"


TERMS = "urn:triple-terms"


def gen_statements(rng: random.Random) -> str:
    """Triples about triples: reifiers of triples, asserted or not, with triples of their own, and
    triple terms in triple terms."""

    def node() -> str:
        return rng.choice([f"<{EX}n0>", f"<{EX}n1>", "_:b0", "_:b1"])

    def value(depth: int) -> str:
        if depth and rng.random() < 0.3:
            return f"<<( {triple(depth - 1)} )>>"
        return rng.choice([node(), '"a"', "1", '"x"@en'])

    def triple(depth: int) -> str:
        return f"{node()} {rng.choice(P[:2])} {value(depth)}"

    lines = []
    for i in range(rng.randint(3, 9)):
        t = triple(2)
        if rng.random() < 0.7:
            lines.append(f"{t} .\n")
        if rng.random() < 0.6:
            r = rng.choice([node(), f"_:r{i}"])
            lines.append(f"{r} <{rdf.RDF}reifies> <<( {t} )>> .\n")
            lines += [f"{r} {rng.choice(P)} {value(1)} .\n" for _ in range(rng.randint(0, 2))]
    return "".join(lines) or f"<{EX}n0> {P[0]} <{EX}n1> .\n"


Triples = list[tuple[str, str, str]]


class Reifications:
    """Queries with triple terms that ``triples`` match (most of them), and the same for rdflib: a variable
    for every triple term, whose parts are in the graph ``urn:triple-terms``."""

    def __init__(self, rng: random.Random, triples: Triples) -> None:
        self.rng, self.triples = rng, triples
        self.names: dict[str, str] = {}
        self.new = itertools.count()

    def value(self, node_id: str, parts: list[str]) -> tuple[str, str]:
        """A term of the data, or what matches it."""
        t = rdf.term(node_id)
        if t.kind == "triple" and self.rng.random() < 0.8:
            text, _, variable = self.reified((str(t.subject), str(t.predicate), str(t.object)), parts)
            return f"<<( {text} )>>", variable
        if t.kind in ("iri", "literal") and self.rng.random() < 0.3:
            text = f"<{node_id}>" if t.kind == "iri" else node_id
        elif self.rng.random() < 0.1:
            text = self.rng.choice(VARS)
        else:
            text = self.names.setdefault(node_id, VARS[len(self.names) % len(VARS)])
        return text, text

    def predicate(self, iri: str) -> str:
        return self.rng.choice([f"<{iri}>", f"<{iri}>", "?p", "?q"])

    def reified(self, triple: tuple[str, str, str], parts: list[str]) -> tuple[str, str, str]:
        """A triple in both forms, and the variable for its triple term."""
        s, p, (o, v) = self.value(triple[0], parts)[0], self.predicate(triple[1]), self.value(triple[2], parts)
        term = f"?t{next(self.new)}"
        parts.append(f"{term} <urn:s> {s} ; <urn:p> {p} ; <urn:o> {v} .")
        return f"{s} {p} {o}", f"{s} {p} {v}", term

    def statement(self) -> tuple[str, str]:
        """A statement of SPARQL 1.2, and the triple patterns that it stands for."""
        parts: list[str] = []
        k = self.rng.random()
        reified = [t for t in self.triples if t[1] == rdf.RDF + "reifies"]
        if k < 0.3 or not reified:
            s, p, o = self.rng.choice(self.triples)
            s, p, (o, v) = self.value(s, [])[0], self.predicate(p), self.value(o, parts)
            ours, theirs = f"{s} {p} {o} .", f"{s} {p} {v} ."
        else:
            reifier, _, term_id = self.rng.choice(reified)
            t = rdf.term(term_id)
            text, triple, term = self.reified((str(t.subject), str(t.predicate), str(t.object)), parts)
            name, r = "", f"?r{next(self.new)}"
            if self.rng.random() < 0.5:
                r = self.value(reifier, [])[0]
                name = f"~ {r}"
            _, p, o = self.rng.choice([t for t in self.triples if t[0] == reifier])
            p, (o, v) = self.predicate(p), self.value(o, parts)
            theirs = f"{r} <{rdf.RDF}reifies> {term} . {r} {p} {v} ."
            if k < 0.65:
                ours = f"<< {text} {name} >> {p} {o} ."
            else:
                ours, theirs = f"{text} {name} {{| {p} {o} |}} .", f"{triple} . {theirs}"
        return ours, theirs + (f" GRAPH <{TERMS}> {{ {' '.join(parts)} }}" if parts else "")

    def query(self) -> tuple[str, str]:
        both = [self.statement() for _ in range(self.rng.randint(1, 2))]
        k = self.rng.random()
        if k < 0.6:
            (a, x), (b, y) = self.statement(), self.statement()
            forms = ["OPTIONAL {{ {0} }}", "MINUS {{ {0} }}", "FILTER EXISTS {{ {0} }}", "{{ {0} }} UNION {{ {1} }}"]
            form = self.rng.choice(forms)
            both.append((form.format(a, b), form.format(x, y)))
        elif k < 0.75:
            ours = "?a ?v ?w . FILTER(isTRIPLE(?w)) BIND(SUBJECT(?w) AS ?z)"
            both.append((ours, f"?a ?v ?w . GRAPH <{TERMS}> {{ ?w <urn:s> ?z }}"))
        elif k < 0.9:
            parts = "?w <urn:s> ?a ; <urn:p> ?v ; <urn:o> ?b"
            ours = "?a ?v ?b . BIND(TRIPLE(?a, ?v, ?b) AS ?w) ?z ?q ?w ."
            both.append((ours, f"?a ?v ?b . GRAPH <{TERMS}> {{ {parts} }} ?z ?q ?w ."))
        head = f"SELECT {' '.join([*VARS, '?p', '?q', '?v', '?w', '?z'])} WHERE "
        ours, theirs = (f"{head}{{ {' '.join(texts)} }}" for texts in zip(*both, strict=True))
        return ours, theirs


def _value(t: Any) -> Any:
    """An rdflib term as a comparable value: numeric literals by value, lexical forms otherwise
    (rdflib keeps ``"x"^^xsd:string`` apart from ``"x"`` and language tags in their case)."""
    if t is None or isinstance(t, (rdflib.URIRef, rdflib.BNode)):
        return t
    if t.language:
        return ("lang", str(t), t.language.lower())
    dt = str(t.datatype) if t.datatype else XSD + "string"
    if dt in NUMERIC:
        try:
            return ("num", decimal.Decimal(str(t)))
        except decimal.InvalidOperation:
            pass
    return ("lit", str(t), dt)


def _rdflib_term(node_id: str | None) -> Any:
    if node_id is None:
        return None
    t = rdf.term(node_id)
    if t.kind == "iri":
        return rdflib.URIRef(t.value)
    if t.kind == "blank":
        return rdflib.BNode(t.value)
    if t.language:
        return rdflib.Literal(t.value, lang=t.language)
    if t.datatype == XSD + "string":
        return rdflib.Literal(t.value)
    return rdflib.Literal(t.value, datatype=rdflib.URIRef(str(t.datatype)))


def same_rows(ours: list[tuple[Any, ...]], theirs: list[tuple[Any, ...]]) -> bool:
    """Whether two multisets of rows are equal under some bijection of their blank nodes (the
    generated data has two, or four in a merge, so every bijection is tried)."""
    if len(ours) != len(theirs):
        return False

    def blanks(rows: Iterable[tuple[Any, ...]]) -> list[Any]:
        return sorted({x for row in rows for x in row if isinstance(x, rdflib.BNode)})

    a, b = blanks(ours), blanks(theirs)
    if len(a) != len(b):
        return False
    want = collections.Counter(theirs)
    for perm in itertools.permutations(b):
        rename = dict(zip(a, perm, strict=True))
        if collections.Counter(tuple(rename.get(x, x) for x in row) for row in ours) == want:
            return True
    return False


def _quads_graph(quads: Iterable[tuple[Any, Any, Any, Any]]) -> Any:
    """A dataset as one graph (each quad a blank node with four properties) that rdflib's graph
    isomorphism compares like a dataset; literals as comparable values."""
    out = rdflib.Graph()
    ns = rdflib.Namespace("urn:x-quad:")
    for s, p, o, g in quads:
        q = rdflib.BNode()
        if isinstance(o, rdflib.Literal):
            o = rdflib.Literal(repr(_value(o)))
        for k, v in (("s", s), ("p", p), ("o", o), ("g", g if g is not None else rdflib.URIRef("urn:x-default"))):
            out.add((q, ns[k], v))
    return out


def _multiset_join(ctx: Any, part: Any) -> Any:
    """rdflib's eager join with the multiplicity of its right operand (rdflib keeps that operand
    in a set); registered in ``rdflib.plugins.sparql.CUSTOM_EVALS``, rdflib's extension point."""
    if part.name != "Join" or part.lazy:
        raise NotImplementedError
    from rdflib.plugins.sparql.evaluate import evalPart
    from rdflib.plugins.sparql.evalutils import _join

    return _join(evalPart(ctx, part.p1), list(evalPart(ctx, part.p2)))


def _paths_over_nodes(ctx: Any, part: Any) -> Any:
    """rdflib's basic graph patterns without the zero-length matches of ``?x p* ?y`` and
    ``?x p? ?y`` outside the active graph; registered like :func:`_multiset_join`."""
    ends = [
        (s, o)
        for s, p, o in (part.triples if part.name == "BGP" else ())
        if isinstance(p, rdflib.paths.MulPath)
        and p.zero
        and isinstance(s, rdflib.Variable)
        and isinstance(o, rdflib.Variable)
    ]
    if not ends:
        raise NotImplementedError
    from rdflib.plugins.sparql.evaluate import evalBGP

    nodes = ctx.graph.all_nodes()
    return (c for c in evalBGP(ctx, part.triples) if all(c[s] != c[o] or c[s] in nodes for s, o in ends))


DELETE_WHERE = re.compile(r"DELETE WHERE \{([^{}]*)\}")


@unittest.skipIf(rdflib is None, "rdflib is not installed")
class AgainstRdflib(unittest.TestCase):
    """Generated datasets, queries and updates compared with rdflib (see the module docstring)."""

    divisible = True  # among processes: what it prepares takes no time (scripts/parallel_unittest.py)
    QUERIES = some(700)
    TRIPLE_TERMS = some(250)
    UPDATES = some(250)
    JOIN = "chronograph-multiset-join"
    PATHS = "chronograph-paths-over-nodes"
    normalize: bool
    log_level: int
    union: bool
    load_graphs: bool

    @classmethod
    def setUpClass(cls) -> None:
        cls.normalize = rdflib.NORMALIZE_LITERALS
        rdflib.NORMALIZE_LITERALS = False
        cls.log_level = logging.getLogger("rdflib").level
        logging.getLogger("rdflib").setLevel(logging.ERROR)
        # The default graph of a dataset is its own graph, not the union of all graphs (and
        # rdflib's INSERT DATA fails on a Dataset otherwise).
        cls.union = rdflib.plugins.sparql.SPARQL_DEFAULT_GRAPH_UNION
        rdflib.plugins.sparql.SPARQL_DEFAULT_GRAPH_UNION = False
        # Never let rdflib fetch a graph from the web.
        cls.load_graphs = rdflib.plugins.sparql.SPARQL_LOAD_GRAPHS
        rdflib.plugins.sparql.SPARQL_LOAD_GRAPHS = False
        rdflib.plugins.sparql.CUSTOM_EVALS[cls.JOIN] = _multiset_join
        rdflib.plugins.sparql.CUSTOM_EVALS[cls.PATHS] = _paths_over_nodes

    @classmethod
    def tearDownClass(cls) -> None:
        rdflib.NORMALIZE_LITERALS = cls.normalize
        rdflib.plugins.sparql.SPARQL_DEFAULT_GRAPH_UNION = cls.union
        rdflib.plugins.sparql.SPARQL_LOAD_GRAPHS = cls.load_graphs
        rdflib.plugins.sparql.CUSTOM_EVALS.pop(cls.JOIN, None)
        rdflib.plugins.sparql.CUSTOM_EVALS.pop(cls.PATHS, None)
        logging.getLogger("rdflib").setLevel(cls.log_level)

    def _dataset(self, data: str) -> Any:
        ds = rdflib.Dataset()
        ds.parse(data=data, format="nquads")
        return ds

    def _check_query(self, data: str, q: str) -> str:
        """Compares one query; returns its form."""
        ours = sparql.query(rdf.parse(data, "nquads"), q)
        theirs_q = q
        g1, g2 = f" <{EX}g1> .\n", f" <{EX}g2> .\n"
        lines = data.splitlines(keepends=True)
        if FROM in q:
            # The dataset FROM describes: g1 as the default graph, g2 as the only named graph.
            data = "".join(
                line[: -len(g1)] + " .\n" if line.endswith(g1) else line for line in lines if line.endswith((g1, g2))
            )
        elif MERGE in q:
            # The merge of g1 and g2: triples of both, whose blank nodes are different ones.
            data = "".join(
                line.removesuffix(g).replace("_:", f"_:{prefix}") + " .\n"
                for g, prefix in ((g1, "one"), (g2, "two"))
                for line in lines
                if line.endswith(g)
            )
        theirs_q = q.replace(FROM, "").replace(MERGE, "")
        msg = f"\nquery: {q}\ndata:\n{data}"
        if isinstance(ours, sparql.Solutions) and not ours.variables:
            # rdflib gives no row for SELECT * without variables: compare whether there is one.
            theirs_q = "ASK " + theirs_q[theirs_q.index("WHERE") :]
            ours = bool(ours.rows)
        theirs = self._dataset(data).query(theirs_q)
        if isinstance(ours, bool):
            self.assertEqual(ours, theirs.askAnswer, msg)
            return "ask"
        if isinstance(ours, sparql.Triples):
            mine = rdflib.Graph()
            for t in ours:
                mine.add((_rdflib_term(t.subject), rdflib.URIRef(t.predicate), _rdflib_term(t.object)))
            other = rdflib.Graph()
            for t in theirs.graph:
                if not isinstance(t[0], rdflib.Literal):
                    other.add(t)
            self.assertTrue(
                rdflib.compare.isomorphic(mine, other), msg + f"\nours: {sorted(mine)}\nrdflib: {sorted(other)}"
            )
            return "construct"
        names = [str(v) for v in theirs.vars]
        self.assertLessEqual(set(ours.variables), set(names), msg)
        for v in set(names).difference(ours.variables):
            self.assertTrue(all(row[names.index(v)] is None for row in theirs), f"{v} is missing: {msg}")
        a = [tuple(_value(_rdflib_term(x)) for x in row) for row in ours.rows]
        b = [tuple(_value(row[names.index(v)] if v in names else None) for v in ours.variables) for row in theirs]
        if SET_PATH.search(q):
            a, b = list(dict.fromkeys(a)), list(dict.fromkeys(b))
        self.assertTrue(same_rows(a, b), msg + f"\nours: {sorted(map(repr, a))}\nrdflib: {sorted(map(repr, b))}")
        return "select"

    def _rdflib_update(self, data: str, text: str) -> list[tuple[Any, Any, Any, Any]]:
        ds = self._dataset(data)
        # rdflib deletes while it still matches the pattern of DELETE WHERE, the short form of
        # DELETE { P } WHERE { P } (Update 3.1.3.3), which it evaluates first.
        ds.update(DELETE_WHERE.sub(lambda m: f"DELETE {{{m.group(1)}}} WHERE {{{m.group(1)}}}", text))
        default = rdflib.graph.DATASET_DEFAULT_GRAPH_ID
        return [(s, p, o, None if c == default else c) for s, p, o, c in ds.quads((None, None, None, None))]

    def test_generated_queries(self) -> None:
        rng = random.Random(265)
        forms: collections.Counter[str] = collections.Counter()
        nonempty = 0
        for _ in range(self.QUERIES):
            data, q = gen_data(rng), gen_query(rng)
            forms[self._check_query(data, q)] += 1
            got = sparql.query(rdf.parse(data, "nquads"), q)
            nonempty += bool(got) if isinstance(got, bool) else len(got) > 0
        # The generator must exercise every form, and non-trivial results.
        self.assertEqual(set(forms), {"select", "ask", "construct"})
        self.assertGreater(nonempty, self.QUERIES // 4)

    def test_generated_queries_with_triple_terms(self) -> None:
        """rdflib has no triple terms. In its copy of the data each one is an IRI, whose parts are in a
        graph of their own."""
        rng = random.Random(450)
        nonempty = 0
        for _ in range(self.TRIPLE_TERMS):
            s = rdf.parse(gen_statements(rng), "turtle")
            ds: Any = rdflib.Dataset()
            back: dict[Any, str | None] = {None: None}

            def encoded(node_id: str) -> Any:
                t = rdf.term(node_id)
                if t.kind != "triple":
                    out = _rdflib_term(node_id)
                elif (out := rdflib.URIRef(f"urn:term:{node_id.encode().hex()}")) not in back:  # noqa: B023
                    parts = ds.graph(rdflib.URIRef(TERMS))  # noqa: B023
                    for name, part in (("s", t.subject), ("p", t.predicate), ("o", t.object)):
                        parts.add((out, rdflib.URIRef(f"urn:{name}"), encoded(str(part))))
                back[out] = node_id  # noqa: B023
                return out

            triples: Triples = []
            for line in rdf.serialize(s, "ntriples").splitlines():
                a, b, c = (x[1:-1] if re.match("<[^<]", x) else x for x in line.removesuffix(" .").split(" ", 2))
                triples.append((a, b, c))
                ds.add((encoded(a), encoded(b), encoded(c)))
            ours, theirs = Reifications(rng, triples).query()
            # rdflib gives no row for a solution that binds nothing.
            got = [row for row in _solutions(sparql.query(s, ours)).rows if any(row)]
            want = [tuple(back[x] for x in row) for row in ds.query(theirs)]
            msg = f"\nquery: {ours}\nrdflib: {theirs}\ndata:\n{rdf.serialize(s, 'ntriples')}"
            self.assertEqual(collections.Counter(got), collections.Counter(want), msg)
            nonempty += len(want) > 0
        self.assertGreater(nonempty, self.TRIPLE_TERMS // 4)

    def test_generated_updates(self) -> None:
        rng = random.Random(70)
        changed = 0
        for _ in range(self.UPDATES):
            data, text = gen_data(rng), gen_update(rng)
            g = cg.Graph(directed=True, multigraph=True)
            rdf.load_into(g, data, "nquads")
            before = g.commit("data")
            result = sparql.update(g, text)
            ours = rdf.quads(g.commit("updated"))
            theirs = self._rdflib_update(data, text)
            mine = [
                (_rdflib_term(q.subject), rdflib.URIRef(q.predicate), _rdflib_term(q.object), _rdflib_term(q.graph))
                for q in ours
            ]
            msg = (
                f"\nupdate: {text}\ndata:\n{data}\nours: {sorted(map(repr, mine))}\nrdflib: {sorted(map(repr, theirs))}"
            )
            self.assertTrue(rdflib.compare.isomorphic(_quads_graph(mine), _quads_graph(theirs)), msg)
            delta = len(ours) - len(rdf.quads(before))
            self.assertEqual(delta, result.inserted - result.deleted, msg)
            changed += bool(result.inserted or result.deleted)

            # The same on a graph that holds more than RDF: the same triples, and the rest stays.
            g = before.branch()
            for u, v, key, _ in before.parallel_edges():
                if rng.random() < 0.3:
                    g.set_parallel_edge(u, v, key, weight=rng.randint(2, 99))
            for n in before.nodes():
                if rng.random() < 0.2:
                    g.set_node_attr(n, "rank", rng.randint(0, 9))
            g.add_nodes(["urn:unused", "no term"])
            more = g.commit("more")
            self.assertEqual(sparql.update(g, text), result, msg)
            after = g.commit("updated")
            self.assertTrue(rdflib.compare.isomorphic(_quads_graph(self._quads(after)), _quads_graph(theirs)), msg)
            weights = {(u, v, key): w for u, v, key, w in more.parallel_edges()}
            for u, v, key, w in after.parallel_edges():
                self.assertEqual(w, weights.get((u, v, key), 1), f"{u} {key} {v}: {msg}")
            ranked = [{n: s.node_attrs(n) for n in s.nodes() if s.node_attrs(n)} for s in (more, after)]
            self.assertEqual(ranked[1], ranked[0], msg)
            self.assertTrue("urn:unused" in after and "no term" in after, msg)
        self.assertGreater(changed, self.UPDATES // 2)

    def _quads(self, s: cg.Snapshot) -> list[tuple[Any, Any, Any, Any]]:
        """The triples that queries see, with their graphs."""
        found = []
        for q in ("SELECT ?s ?p ?o ?g { ?s ?p ?o }", "SELECT ?s ?p ?o ?g { GRAPH ?g { ?s ?p ?o } }"):
            for a, b, c, d in _solutions(sparql.query(s, q)).rows:
                found.append((_rdflib_term(a), _rdflib_term(b), _rdflib_term(c), _rdflib_term(d)))
        return found

    def test_examples_of_each_deviation(self) -> None:
        """The deviations of rdflib listed in the module docstring, each pinned (our answer,
        rdflib's) so that a fixed rdflib shows up here and its generator guard can go."""
        data = (
            f'_:x <{EX}p> "1"^^<{INTEGER}> .\n<{EX}n0> <{EX}p> <{EX}n1> .\n<{EX}n1> <{EX}p> <{EX}n0> .\n'
            f'<{EX}n0> <{EX}q> "0"^^<{INTEGER}> .\n'
        )
        s = rdf.parse(data, "nquads")

        def bound(rows: Iterable[Any]) -> int:
            return sum(row[0] is not None for row in rows)

        queries: list[tuple[str, Callable[[Any], Any], Any]] = [
            (f"SELECT (STR(?x) AS ?y) {{ ?x <{EX}p> 1 }}", bound, (0, 1)),
            ("SELECT (IF(isNumeric(?u), 1, 0) AS ?y) {}", bound, (0, 1)),
            (
                "SELECT (COUNT(*) AS ?n) { { SELECT ?x (COUNT(*) AS ?c) { ?x <urn:none> ?o } GROUP BY ?x } }",
                lambda r: [int(x[0]) for x in r],
                ([0], [1]),
            ),
            (f"SELECT * {{ <{EX}n0> <{EX}p>* ?x }}", len, (2, 3)),
            (f"SELECT * {{ ?x <{EX}p> ?y FILTER(!(?u = 1 && false)) }}", len, (3, 0)),
            (f"SELECT * {{ <{EX}n0> <{EX}p> <{EX}n1> }}", len, (1, 0)),
        ]
        for q, summary, expected in queries:
            ours = sparql.query(s, q)
            assert isinstance(ours, sparql.Solutions)
            rows = [tuple(_rdflib_term(x) for x in row) for row in ours.rows]
            self.assertEqual((summary(rows), summary(list(self._dataset(data).query(q)))), expected, q)
        q = f"SELECT * {{ ?x <{EX}p> ?y FILTER(!BOUND(?u)) }}"
        self.assertEqual(_solutions(sparql.query(s, q)).variables, ("x", "y"))
        self.assertEqual({str(v) for v in self._dataset(data).query(q).vars}, {"x", "y", "u"})
        falsy = f'<{EX}s> <{EX}q> "0"^^<{INTEGER}> .\n'
        q = f"SELECT * {{ ?d <{EX}q>? ?b . ?b <{EX}q> ?d }}"
        self.assertEqual((len(sparql.query(rdf.parse(falsy, "nquads"), q)), len(self._dataset(falsy).query(q))), (0, 1))  # type: ignore[arg-type]
        scopes = f"<{EX}n0> <{EX}p> <{EX}n1> .\n<{EX}n2> <{EX}q> <{EX}n2> .\n"
        for q, expected in [
            (f"SELECT * {{ ?x <{EX}p> ?y {{ ?z <{EX}p> ?w FILTER(BOUND(?x)) }} }}", (0, 1)),
            (f"SELECT * {{ ?a <{EX}q> ?a . VALUES ?b {{ <{EX}n0> }} OPTIONAL {{ <{EX}n2> <{EX}q> ?b }} }}", (1, 0)),
        ]:
            got = (len(sparql.query(rdf.parse(scopes, "nquads"), q)), len(self._dataset(scopes).query(q)))  # type: ignore[arg-type]
            self.assertEqual(got, expected, q)
        construct = f"CONSTRUCT {{ ?o <{EX}r> ?x }} WHERE {{ ?x <{EX}p> ?o }}"
        self.assertEqual((len(sparql.query(s, construct)), len(self._dataset(data).query(construct).graph)), (2, 3))  # type: ignore[arg-type]
        parallel = f"<{EX}n0> <{EX}p> <{EX}n1> .\n<{EX}n0> <{EX}q> <{EX}n1> .\n"
        q = f"SELECT * {{ ?x !(<{EX}r>) ?y }}"
        got = (len(sparql.query(rdf.parse(parallel, "nquads"), q)), len(self._dataset(parallel).query(q)))  # type: ignore[arg-type]
        self.assertEqual(got, (1, 2))
        with self.assertRaisesRegex(Exception, "NegatedPath"):
            list(self._dataset(data).query(f"SELECT * {{ ?x !(^<{EX}p>) ?y }}"))
        chain = f"<{EX}n0> <{EX}p> <{EX}n1> .\n<{EX}n1> <{EX}p> <{EX}n2> .\n<{EX}n2> <{EX}p> <{EX}n3> .\n"
        # (quads, blank nodes) after each update: ours, then rdflib's.
        updates = [
            (
                f"INSERT {{ <{EX}n0> <{EX}r> _:b . GRAPH <{EX}g> {{ <{EX}n0> <{EX}r> _:b }} }} WHERE {{}}",
                "",
                ((2, 1), (2, 2)),
            ),
            (f"DELETE WHERE {{ ?a <{EX}p> ?b . ?b <{EX}p> ?c }}", chain, ((0, 0), (1, 0))),
            (
                f"DELETE {{ ?a <{EX}p> ?b }} INSERT {{ ?b <{EX}p> ?a }} WHERE {{ ?a <{EX}p> ?b FILTER(isIRI(?b)) }}",
                data,
                ((4, 1), (3, 1)),
            ),
            (f"INSERT {{ GRAPH ?g {{ <{EX}n0> <{EX}r> <{EX}n1> }} }} WHERE {{}}", data, ((4, 1), (5, 1))),
            (
                f"INSERT {{ ?a <{EX}r> [] }} WHERE {{ ?a <{EX}p> ?b "
                "{ SELECT ?c { VALUES ?c { 1 1 } } LIMIT 9 } }",
                data,
                ((10, 7), (7, 4)),
            ),
        ]
        joined = f"SELECT * {{ VALUES ?x {{ <urn:none> }} {{ ?x <{EX}p>* ?y }} }}"
        join, paths = (rdflib.plugins.sparql.CUSTOM_EVALS.pop(name) for name in (self.JOIN, self.PATHS))
        try:
            self.assertEqual((len(sparql.query(s, joined)), len(self._dataset(data).query(joined))), (0, 1))  # type: ignore[arg-type]
            for text, before, expected in updates:
                g = cg.Graph(directed=True, multigraph=True)
                rdf.load_into(g, before, "nquads")
                sparql.update(g, text)
                mine = rdf.quads(g.commit())
                ds = self._dataset(before)
                ds.update(text)
                theirs = list(ds.quads((None, None, None, None)))
                counts = (
                    (len(mine), len({x for q in mine for x in (q.subject, q.object) if x.startswith("_:")})),
                    (len(theirs), len({x for q in theirs for x in (q[0], q[2]) if isinstance(x, rdflib.BNode)})),
                )
                self.assertEqual(counts, expected, text)
        finally:
            rdflib.plugins.sparql.CUSTOM_EVALS.update({self.JOIN: join, self.PATHS: paths})


# --- property paths against section 18.4 --------------------------------------------------------

Solution = dict[str, str]
Bag = collections.Counter[frozenset[tuple[str, str]]]


def _join(a: Iterable[Solution], b: list[Solution]) -> list[Solution]:
    return [{**m, **n} for m in a for n in b if all(n.get(v, t) == t for v, t in m.items())]


def _solutions_of(bag: Bag) -> list[Solution]:
    return [dict(m) for m in bag.elements()]


class PathModel:
    """The definitions of section 18.4 of SPARQL 1.1, one method for each: the multiset of
    solution mappings of ``Path(X, path, Y)`` over a set of triples. A path is a tuple of its
    operator and its operands, a variable a string that starts with ``?``."""

    def __init__(self, triples: Iterable[tuple[str, str, str]]) -> None:
        self.triples = set(triples)
        self.nodes = {t for s, _, o in self.triples for t in (s, o)}
        self.fresh = itertools.count()

    def eval(self, x: str, path: Any, y: str) -> Bag:
        if x == y and x.startswith("?"):
            # One variable at both ends: the solutions that give both ends the same term.
            other = f"?end{next(self.fresh)}"
            both = _solutions_of(self.eval(x, path, other))
            return collections.Counter(frozenset({(x, m[x])}) for m in both if m[x] == m[other])
        return getattr(self, path[0])(x, y, *path[1:])  # type: ignore[no-any-return]

    def pairs(self, x: str, y: str, found: Iterable[tuple[str, str]]) -> Bag:
        """One mapping for every pair of ``found`` that agrees with the ends."""
        out: Bag = collections.Counter()
        for pair in found:
            if all(end.startswith("?") or end == t for end, t in zip((x, y), pair, strict=True)):
                out[frozenset((end, t) for end, t in zip((x, y), pair, strict=True) if end.startswith("?"))] += 1
        return out

    def link(self, x: str, y: str, iri: str) -> Bag:
        return self.pairs(x, y, ((s, o) for s, p, o in self.triples if p == iri))

    def inv(self, x: str, y: str, path: Any) -> Bag:
        return self.eval(y, path, x)

    def seq(self, x: str, y: str, p: Any, q: Any) -> Bag:
        v = f"?v{next(self.fresh)}"
        joined = _join(_solutions_of(self.eval(x, p, v)), _solutions_of(self.eval(v, q, y)))
        return collections.Counter(frozenset((k, t) for k, t in m.items() if k != v) for m in joined)

    def alt(self, x: str, y: str, p: Any, q: Any) -> Bag:
        return self.eval(x, p, y) + self.eval(x, q, y)

    def nps(self, x: str, y: str, iris: frozenset[str]) -> Bag:
        return self.pairs(x, y, {(s, o) for s, p, o in self.triples if p not in iris})

    def opt(self, x: str, y: str, path: Any) -> Bag:
        zero: set[tuple[str, str]] = {(n, n) for n in self.nodes}
        if not (x.startswith("?") and y.startswith("?")):
            zero = {(end, end) for end in (x, y) if not end.startswith("?")}
        return collections.Counter(set(self.pairs(x, y, zero)) | set(self.eval(x, path, y)))

    def step(self, x: str, path: Any) -> list[str]:
        return [m["?n"] for m in _solutions_of(self.eval(x, path, "?n"))]

    def alp(self, x: str, path: Any, visited: set[str]) -> None:
        if x not in visited:
            visited.add(x)
            for n in self.step(x, path):
                self.alp(n, path, visited)

    def star(self, x: str, y: str, path: Any) -> Bag:
        def reach(t: str) -> set[str]:
            visited: set[str] = set()
            self.alp(t, path, visited)
            return visited

        return self.closure(x, y, path, "star", reach)

    def plus(self, x: str, y: str, path: Any) -> Bag:
        def reach(t: str) -> set[str]:
            visited: set[str] = set()
            for n in self.step(t, path):
                self.alp(n, path, visited)
            return visited

        return self.closure(x, y, path, "plus", reach)

    def closure(self, x: str, y: str, path: Any, name: str, reach: Callable[[str], set[str]]) -> Bag:
        if x.startswith("?") and y.startswith("?"):
            return self.pairs(x, y, {(t, n) for t in self.nodes for n in reach(t)})
        if x.startswith("?"):
            return self.eval(y, (name, ("inv", path)), x)
        return self.pairs(x, y, {(x, n) for n in reach(x)})


class PathsAgainstTheDefinition(unittest.TestCase):
    IRIS = ("urn:p", "urn:q", "urn:r")
    OUTSIDE = ("urn:out", rdf.literal(7))

    def _path(self, rng: random.Random, depth: int) -> tuple[str, Any]:
        """A path as text and as the algebra has it."""
        k = rng.random()
        iri = rng.choice(self.IRIS)
        if k < 0.15 or depth == 0:
            return f"<{iri}>", ("link", iri)
        if k < 0.3:
            forward, inverse = (rng.sample(self.IRIS, rng.randrange(3)) for _ in range(2))
            text = f"!({'|'.join([f'<{i}>' for i in forward] + [f'^<{i}>' for i in inverse])})"
            backward = ("inv", ("nps", frozenset(inverse)))
            if not inverse:
                return text, ("nps", frozenset(forward))
            return text, ("alt", ("nps", frozenset(forward)), backward) if forward else backward
        text, path = self._path(rng, depth - 1)
        if k < 0.4:
            return f"^({text})", ("inv", path)
        if k < 0.75:
            mark, name = rng.choice([("*", "star"), ("+", "plus"), ("?", "opt")])
            return f"({text}){mark}", (name, path)
        second, other = self._path(rng, depth - 1)
        mark, name = rng.choice([("/", "seq"), ("|", "alt")])
        return f"({text}{mark}{second})", (name, path, other)

    def test_paths_are_the_multisets_of_section_18_4(self) -> None:
        rng = random.Random(315)
        kinds: collections.Counter[str] = collections.Counter()
        repeated = outside = 0
        for _ in range(500):
            nodes = [f"urn:n{i}" for i in range(rng.randint(1, 4))]
            triples = {(rng.choice(nodes), rng.choice(self.IRIS), rng.choice(nodes)) for _ in range(rng.randrange(8))}
            graph = rng.choice(["", " <urn:g>"]) if triples else ""
            noise = "" if graph else "<urn:out> <urn:p> <urn:n0> <urn:h> .\n"
            s = rdf.parse("".join(f"<{a}> <{p}> <{b}>{graph} .\n" for a, p, b in triples) + noise, "nquads")
            model = PathModel(triples)
            terms = [*nodes, *self.OUTSIDE]
            x, y = (rng.choice(["?x", "?y", "?x", rng.choice(terms)]) for _ in range(2))
            text, path = self._path(rng, 3)

            def show(t: str) -> str:
                return t if t.startswith(("?", '"')) else f"<{t}>"

            pattern = f"{show(x)} {text} {show(y)}"
            pattern = f"GRAPH <urn:g> {{ {pattern} }}" if graph else pattern
            found = _solutions_of(model.eval(x, path, y))
            # What binds the ends before: rows of terms and UNDEF.
            before = [
                {v: t for v in ("?x", "?y") if (t := rng.choice([*terms, None])) is not None}
                for _ in range(rng.randint(1, 4))
            ]
            rows = " ".join(f"({' '.join(show(m[v]) if v in m else 'UNDEF' for v in ('?x', '?y'))})" for m in before)
            values = f"VALUES (?x ?y) {{ {rows} }}"
            kind = rng.choice(["alone", "alone", "join", "values last", "optional", "exists"])
            if kind == "alone":
                q, expected = pattern, found
            elif kind == "join":
                q, expected = f"{values} {pattern}", _join(before, found)
            elif kind == "values last":
                q, expected = f"{pattern} {values}", _join(before, found)
            elif kind == "optional":
                q = f"{values} OPTIONAL {{ {pattern} }}"
                expected = [n for m in before for n in _join([m], found) or [m]]
            else:
                q = f"{values} FILTER EXISTS {{ {pattern} }}"
                expected = [m for m in before if model.eval(m.get(x, x), path, m.get(y, y))]
            got = _solutions(sparql.query(s, f"SELECT * {{ {q} }}"))
            key = [frozenset((f"?{v}", t) for v, t in zip(got.variables, r, strict=True) if t) for r in got.rows]
            want = [frozenset(m.items()) for m in expected]
            msg = f"\n{q}\n{sorted(triples)}\nours: {sorted(map(sorted, key))}\nmodel: {sorted(map(sorted, want))}"
            self.assertEqual(collections.Counter(key), collections.Counter(want), msg)
            kinds[kind] += len(want) > 0
            repeated += len(set(want)) < len(want)
            outside += any(t in self.OUTSIDE for m in want for _, t in m)
        self.assertTrue(all(kinds[k] > 10 for k in ("alone", "join", "values last", "optional", "exists")), kinds)
        self.assertGreater(min(repeated, outside), 30)


@unittest.skipIf(rdflib is None, "rdflib is not installed")
class W3CSuite(unittest.TestCase):
    def test_rdflib_counts_the_vendored_tests_like_the_rust_harness(self) -> None:
        # crates/chronograph-core/tests/sparql_w3c.rs pins the same numbers.
        mf = rdflib.Namespace("http://www.w3.org/2001/sw/DataAccess/tests/test-manifest#")
        pinned = {
            "sparql10": (
                29,
                {"NegativeSyntaxTest": 50, "PositiveSyntaxTest": 149, "QueryEvaluationTest": 285},
            ),
            "sparql11": (
                29,
                {
                    "CSVResultFormatTest": 4,
                    "NegativeSyntaxTest11": 49,
                    "NegativeUpdateSyntaxTest11": 13,
                    "PositiveSyntaxTest11": 68,
                    "PositiveUpdateSyntaxTest11": 42,
                    "QueryEvaluationTest": 254,
                    "UpdateEvaluationTest": 94,
                },
            ),
            "sparql12": (
                10,
                {
                    "NegativeSyntaxTest": 81,
                    "NegativeUpdateSyntaxTest": 2,
                    "PositiveSyntaxTest": 102,
                    "PositiveUpdateSyntaxTest": 18,
                    "QueryEvaluationTest": 65,
                    "UpdateEvaluationTest": 3,
                },
            ),
        }
        for suite, expected in pinned.items():
            counts: collections.Counter[str] = collections.Counter()
            manifests = sorted((W3C / suite).glob("*/manifest.ttl"))
            for manifest in manifests:
                g = rdflib.Graph()
                g.parse(manifest, format="turtle")
                for m in g.subjects(rdflib.RDF.type, mf.Manifest):
                    for entries in g.objects(m, mf.entries):
                        for test in rdflib.collection.Collection(g, entries):
                            for kind in g.objects(test, rdflib.RDF.type):
                                counts[str(kind).rsplit("#", 1)[1]] += 1
            self.assertEqual((len(manifests), dict(counts)), expected, suite)


if __name__ == "__main__":
    unittest.main()
