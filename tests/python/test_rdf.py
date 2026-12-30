"""Black-box tests of chronograph.rdf in the installed package. rdflib is the independent oracle:
graphs read or written by chronograph must be isomorphic to rdflib's reading of the same
documents (the vendored W3C evaluation inputs and randomized graphs)."""

from __future__ import annotations

import array
import datetime
import decimal
import hashlib
import itertools
import logging
import math
import pathlib
import pickle
import random
import re
import sys
import tempfile
import unittest
import warnings
from collections.abc import Callable
from typing import Any

import chronograph as cg
from _cases import some
from _modules import replaced_modules
from chronograph import ontology, rdf, shacl, sparql
from chronograph._native import _rdf_check
from test_arguments import overriding

try:
    import rdflib
    import rdflib.collection
    import rdflib.compare
except ImportError:  # pragma: no cover - requirements-test.txt installs rdflib
    rdflib = None  # type: ignore[assignment]

EX = "http://example.org/"
XSD = rdf.XSD
W3C = pathlib.Path(__file__).resolve().parents[2] / "crates" / "chronograph-core" / "tests" / "data" / "w3c"
TOKYO = datetime.timezone(datetime.timedelta(hours=9))


class Parsing(unittest.TestCase):
    def test_sources_and_formats(self) -> None:
        doc = f'PREFIX : <{EX}>\n:a :p :b ; :q "x"@EN, 1 .\n'
        s = rdf.parse(doc, "turtle", message="v1")
        self.assertTrue(s.directed)
        self.assertTrue(s.multigraph)
        self.assertEqual(s.message, "v1")
        self.assertEqual(
            sorted(rdf.triples(s)),
            [
                rdf.Triple(EX + "a", EX + "p", EX + "b"),
                rdf.Triple(EX + "a", EX + "q", f'"1"^^<{XSD}integer>'),
                rdf.Triple(EX + "a", EX + "q", '"x"@en'),
            ],
        )
        digest = s.content_digest()
        for source in (doc.encode(), bytearray(doc.encode()), memoryview(doc.encode())):
            self.assertEqual(rdf.parse(source, "ttl").content_digest(), digest)
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "doc.TTL"
            path.write_bytes(b"\xef\xbb\xbf" + doc.encode())
            self.assertEqual(rdf.parse(path).content_digest(), digest)
            xml_text = rdf.serialize(s, "rdfxml", prefixes={"ex": EX})
            for ext in (".rdf", ".OWL", ".xml"):
                xml_path = pathlib.Path(tmp) / f"ont{ext}"
                xml_path.write_text(xml_text, encoding="utf-8")
                self.assertEqual(rdf.parse(xml_path).content_digest(), digest)
            for encoding, bom in (("utf-16-le", b"\xff\xfe"), ("utf-16-be", b"\xfe\xff")):
                u16_text = xml_text.replace('encoding="utf-8"', 'encoding="UTF-16"', 1)
                u16_bytes = bom + u16_text.encode(encoding)
                self.assertEqual(rdf.parse(u16_bytes, "rdfxml").content_digest(), digest)
                u16_path = pathlib.Path(tmp) / f"ont-{encoding}.rdf"
                u16_path.write_bytes(u16_bytes)
                self.assertEqual(rdf.parse(u16_path).content_digest(), digest)
            for alias in ("rdfxml", "rdf/xml", "rdf-xml", "xml", "application/rdf+xml", "RDF/XML"):
                self.assertEqual(rdf.parse(xml_text, alias).content_digest(), digest)
            other = pathlib.Path(tmp) / "doc.txt"
            other.write_text(doc, encoding="utf-8")
            with self.assertRaisesRegex(cg.InvalidValueError, "extension"):
                rdf.parse(other)
            self.assertEqual(rdf.parse(other, "text/turtle").content_digest(), digest)
        with self.assertRaisesRegex(cg.InvalidValueError, "format is required"):
            rdf.parse(doc)
        with self.assertRaisesRegex(cg.InvalidValueError, "unknown RDF format"):
            rdf.parse(doc, "rdfa")
        with self.assertRaises(TypeError):
            rdf.parse(42, "turtle")  # type: ignore[arg-type]

    def test_what_is_no_document_is_a_type_error(self) -> None:
        reads: list[Callable[..., object]] = [rdf.parse, rdf.parse_dataset, rdf.canonicalize]
        for wrong in (3, None, ["<a> <b> <c> ."], cg.Graph()):
            for fmt in (None, "turtle"):
                for read in reads:
                    with self.subTest(wrong=wrong, format=fmt, read=read.__name__), self.assertRaises(TypeError):
                        read(wrong, fmt)
        # Text and bytes-like data have no extension that would tell the format.
        for text in ("", b"", memoryview(b""), array.array("B")):
            with self.assertRaisesRegex(cg.InvalidValueError, "format is required"):
                rdf.parse(text)  # type: ignore[arg-type]

    def test_every_format_round_trips(self) -> None:
        doc = (
            f'PREFIX : <{EX}>\n:a :p :b , [ :q ( 1 2.5 "three" ) ] ; :r "x"@en--ltr .\n'
            f':b :p << :a :p :b >> .\n:a :p :b {{| :source "W3C" |}} .\n'
        )
        s = rdf.parse(doc, "turtle")
        for fmt in ("ntriples", "nquads", "turtle", "trig", "rdfxml"):
            with self.subTest(fmt=fmt):
                text = rdf.serialize(s, fmt)
                self.assertEqual(rdf.parse(text, fmt).content_digest(), s.content_digest())
        # Also at the limit of 64 levels, where a blank node cannot be written in brackets.
        for levels in (63, 64):
            term = "<<( <urn:s> <urn:p> " * levels + "<urn:o>" + " )>>" * levels
            deep = rdf.parse(f"_:x <urn:p> {term} .", "ntriples")
            for fmt in ("ntriples", "nquads", "turtle", "trig", "rdfxml"):
                with self.subTest(fmt=fmt, levels=levels):
                    text = rdf.serialize(deep, fmt)
                    self.assertEqual(rdf.parse(text, fmt).content_digest(), deep.content_digest())
        nt = rdf.serialize(s, "ntriples")
        self.assertEqual(nt.splitlines(), sorted(nt.splitlines()))
        self.assertEqual(rdf.serialize(rdf.parse(nt, "ntriples"), "ntriples"), nt)

    def test_named_graphs_are_qualified_keys_of_one_snapshot(self) -> None:
        trig = f'PREFIX : <{EX}>\n:a :p :b .\n:g1 {{ :a :p :b . :c :p "1" }}\n_:g {{ :a :q :b }}\n'
        s = rdf.parse(trig, "trig")
        names = rdf.graphs(s)
        self.assertEqual(len(names), 2)
        self.assertIn(EX + "g1", names)
        self.assertEqual(rdf.triples(s), [rdf.Triple(EX + "a", EX + "p", EX + "b")])
        self.assertEqual(
            rdf.triples(s, EX + "g1"),
            [rdf.Triple(EX + "a", EX + "p", EX + "b"), rdf.Triple(EX + "c", EX + "p", '"1"')],
        )
        self.assertEqual(len(rdf.quads(s)), 4)
        key = rdf.edge_key(EX + "p", EX + "g1")
        self.assertEqual(key, f"{EX}p {EX}g1")
        self.assertEqual(s.parallel_edge(EX + "a", EX + "b", key), (1, {}))
        with self.assertRaises(cg.InvalidValueError):
            rdf.edge_key(EX + "p", '"literal"')
        with self.assertRaises(cg.InvalidValueError):
            rdf.edge_key("not an IRI")
        with self.assertRaisesRegex(cg.InvalidValueError, "N-Quads or TriG"):
            rdf.serialize(s, "ntriples")
        with self.assertRaisesRegex(cg.InvalidValueError, "N-Quads or TriG"):
            rdf.serialize(s, "turtle")
        with self.assertRaisesRegex(cg.InvalidValueError, "N-Quads or TriG"):
            rdf.serialize(s, "rdfxml")

    def test_parse_dataset_keeps_the_document(self) -> None:
        quads = rdf.parse_dataset(f"PREFIX : <{EX}>\n:s :p [ :q _:x ] .\n:g {{ :s :p :o }}\n", "trig")
        self.assertEqual(
            quads,
            [
                rdf.Quad("_:g0", EX + "q", "_:x", None),
                rdf.Quad(EX + "s", EX + "p", "_:g0", None),
                rdf.Quad(EX + "s", EX + "p", EX + "o", EX + "g"),
            ],
        )
        # A label of the document is never given to another blank node, in either order.
        anonymous = "[] <urn:p> [] ."
        named = "_:g0 { _:g0 <urn:q> _:g2, _:g0 } _:g2 <urn:q> <<( _:g0 <urn:q> _:g2 )>> ."
        expected = [
            rdf.Quad("_:g1", "urn:p", "_:g3", None),
            rdf.Quad("_:g0", "urn:q", "_:g2", "_:g0"),
            rdf.Quad("_:g0", "urn:q", "_:g0", "_:g0"),
            rdf.Quad("_:g2", "urn:q", "<<( _:g0 <urn:q> _:g2 )>>", None),
        ]
        self.assertEqual(rdf.parse_dataset(f"{anonymous} {named}", "trig"), expected)
        self.assertEqual(rdf.parse_dataset(f"{named} {anonymous}", "trig"), expected[1:] + expected[:1])

    def test_syntax_errors_have_positions(self) -> None:
        with self.assertRaises(cg.RdfSyntaxError) as ctx:
            rdf.parse('<http://a> <http://b> <http://c> .\n<http://a> <http://b> "x .\n', "nt")
        e = ctx.exception
        self.assertEqual((e.line, e.column, e.offset), (2, 27, 61))
        self.assertIn("line 2, column 27", str(e))
        self.assertIsInstance(e, cg.InvalidValueError)
        self.assertIsInstance(e, ValueError)
        copy = pickle.loads(pickle.dumps(e))
        self.assertEqual((type(copy), copy.line, copy.column, copy.offset), (cg.RdfSyntaxError, 2, 27, 61))
        with self.assertRaises(cg.RdfSyntaxError) as ctx:
            rdf.parse(b'<http://a> <http://b> "\xff" .', "nt")
        self.assertEqual((ctx.exception.line, ctx.exception.column, ctx.exception.offset), (1, 24, 23))
        self.assertIn("UTF-8", str(ctx.exception))
        # Columns count characters, offsets bytes.
        with self.assertRaises(cg.RdfSyntaxError) as ctx:
            rdf.parse('<http://a> <http://b> "é" x', "nt")
        self.assertEqual((ctx.exception.column, ctx.exception.offset), (27, 27))
        # They are the bytes of the input, also in UTF-16.
        for value in ("", "\U0001f600"):
            text = f'<e:A xmlns:e="urn:" e:p="{value}"></e:B>'
            before = text[: text.index("</")]
            graph = cg.Graph(directed=True, multigraph=True)
            readers = (
                lambda data: rdf.parse(data, "xml"),
                lambda data: rdf.parse_dataset(data, "xml"),
                lambda data: rdf.canonicalize(data, "xml"),
                lambda data, graph=graph: rdf.load_into(graph, data, "xml"),
            )
            for encoding in ("utf-16-le", "utf-16-be"):
                data = ("\ufeff" + text).encode(encoding)
                expected = len(("\ufeff" + before).encode(encoding))
                for read in readers:
                    with self.assertRaises(cg.RdfSyntaxError) as ctx:
                        read(data)
                    self.assertEqual((ctx.exception.column, ctx.exception.offset), (len(before) + 1, expected))

    def test_dropped_property_has_the_input_byte_offset(self) -> None:
        before = f'<rdf:Description xmlns:rdf="{rdf.RDF}" xmlns:e="urn:e:"><!--😀-->\r\n<e:p '
        data = (before + 'rdf:parseType="Triple"/></rdf:Description>').encode("utf-16")
        reports: list[dict[str, str | int]] = []
        self.assertEqual(rdf.parse_dataset(data, "xml", dropped=reports.append), [])
        self.assertEqual(
            reports,
            [
                {
                    "reason": "unknown_parse_type",
                    "value": "Triple",
                    "line": 2,
                    "column": 6,
                    "offset": len(before.encode("utf-16")),
                    "count": 1,
                }
            ],
        )

    def test_random_and_malformed_input_fails_cleanly(self) -> None:
        rng = random.Random(259)
        pieces = [
            *"<>\"'.:@()[]{}|~,;ab\\#1e-é \n",
            *("_:", "^^", "<http://x/>", "PREFIX", "@base", "<<", ">>", "<<(", ")>>", "{|", "|}", '"""'),
            *("VERSION", "GRAPH", "\\u00", "true", "<?xml", "<!ENTITY", "<rdf:RDF", "</rdf:RDF>", "&amp;"),
        ]
        for _ in range(400):
            text = "".join(rng.choice(pieces) for _ in range(rng.randrange(30)))
            for fmt in ("ntriples", "nquads", "turtle", "trig", "rdfxml"):
                try:
                    rdf.parse(text, fmt, base="http://base/")
                except cg.RdfSyntaxError as e:
                    self.assertGreaterEqual(e.line, 1)
                    self.assertGreaterEqual(e.column, 1)
                    self.assertLessEqual(e.offset, len(text.encode()))
        for _ in range(200):
            data = bytes(rng.randrange(256) for _ in range(rng.randrange(40)))
            try:
                rdf.parse(data, "trig")
            except cg.RdfSyntaxError as e:
                self.assertLessEqual(e.offset, len(data))

    def test_work_limit_stops_poison_graphs(self) -> None:
        nodes = [f"_:n{i}" for i in range(6)]
        doc = "".join(f"{u} <http://ex/p> {v} .\n" for u in nodes for v in nodes if u != v)
        with self.assertRaisesRegex(cg.LimitExceededError, "work limit"):
            rdf.parse(doc, "nt", work_limit=10)
        with self.assertRaisesRegex(cg.LimitExceededError, "work limit"):
            rdf.canonicalize(doc, "nt", work_limit=10)
        self.assertEqual(len(rdf.triples(rdf.parse(doc, "nt"))), 30)


class Mapping(unittest.TestCase):
    def test_annotations_become_edge_attributes(self) -> None:
        doc = (
            f"PREFIX : <{EX}>\nPREFIX attr: <{rdf.ATTRIBUTE_NAMESPACE}>\n"
            ':flu :causedBy :virus {| attr:source "ICD-11" ; attr:confidence 9.0E-1 ; attr:rank 2 ;'
            ' attr:checked true ; attr:note "nota"@it ;'
            f' <http://purl.org/dc/terms/date> "2024-01-02"^^<{XSD}date> |}} .\n'
        )
        s = rdf.parse(doc, "turtle")
        self.assertEqual(len(s), 2)
        weight, attrs = s.parallel_edge(EX + "flu", EX + "virus", rdf.edge_key(EX + "causedBy"))
        self.assertEqual(weight, 1)
        self.assertEqual(
            attrs,
            {
                "source": "ICD-11",
                "confidence": 0.9,
                "rank": 2,
                "checked": True,
                "note": {"@value": "nota", "@language": "it"},
                "http://purl.org/dc/terms/date": {"@value": "2024-01-02", "@type": XSD + "date"},
            },
        )
        text = rdf.serialize(s, "turtle", prefixes={"": EX})
        self.assertIn(":flu :causedBy :virus {| ", text)
        self.assertEqual(rdf.parse(text, "turtle").content_digest(), s.content_digest())

    def test_reifiers_are_new_blank_nodes(self) -> None:
        # The reifier's label is `r` and 32 digits of the hash of the triple; here another blank
        # node, which occurs only inside a triple term, has that label already.
        s, p, o = EX + "s", EX + "p", EX + "o"
        label = "_:r" + hashlib.sha256(f"<{s}> <{p}> <{o}> .\n".encode()).hexdigest()[:32]
        term = f"<<( {label} <{p}> <{o}> )>>"
        g = cg.Graph(directed=True, multigraph=True)
        g.add_nodes([s, o, term])
        g.add_parallel_edge(s, o, key=p, attrs={"k": "v"})
        g.add_parallel_edge(s, term, key=p)
        snapshot = g.commit()
        text = rdf.serialize(snapshot, "nquads")
        self.assertIn(f"\n{label}x1 <{rdf.RDF}reifies>", text)
        back = rdf.parse(text, "nquads")
        self.assertEqual(back.parallel_edge_count, 2)
        self.assertEqual(back.parallel_edge(s, o, p), (1, {"k": "v"}))
        reifiers = sparql.query(snapshot, f"SELECT ?r {{ ?r <{rdf.RDF}reifies> ?t }}")
        assert isinstance(reifiers, sparql.Solutions)
        self.assertEqual(reifiers.rows, ((f"{label}x1",),))

    def test_snapshots_of_the_graph_api_round_trip(self) -> None:
        label = rdf.literal("x", language="en")
        g = cg.Graph(directed=True, multigraph=True)
        g.add_nodes([EX + "a", EX + "b", label])
        g.add_parallel_edge(EX + "a", EX + "b", attrs={"source": "manual", "confidence": 0.5}, key=EX + "p")
        g.add_parallel_edge(EX + "a", label, key=EX + "label")
        s = g.commit("built")
        for fmt in ("nquads", "turtle"):
            self.assertEqual(rdf.parse(rdf.serialize(s, fmt), fmt).content_digest(), s.content_digest())

        def rejected(edit: Any, message: str) -> None:
            w = s.branch()
            edit(w)
            with self.assertRaisesRegex(cg.InvalidValueError, message):
                rdf.serialize(w.commit(), "nquads")

        rejected(lambda w: w.set_node_attr(EX + "a", "color", "red"), "node attribute")
        rejected(lambda w: w.add_node(EX + "lonely"), "isolated")
        rejected(lambda w: w.set_parallel_edge(EX + "a", EX + "b", EX + "p", weight=2), "weight")
        rejected(lambda w: w.add_parallel_edge(EX + "a", EX + "b", key="no IRI"), "no IRI")
        rejected(lambda w: w.set_parallel_edge(EX + "a", EX + "b", EX + "p", attrs={"tags": ["x"]}), "tags")
        reifies = rdf.RDF + "reifies"
        rejected(lambda w: w.set_parallel_edge(EX + "a", EX + "b", EX + "p", attrs={reifies: 1}), "reserved")
        rejected(lambda w: w.add_parallel_edge(label, EX + "b", key=EX + "p"), "subject")
        simple = cg.Graph(directed=True)
        simple.add_nodes(["http://a", "http://b"])
        simple.add_edge("http://a", "http://b")
        with self.assertRaises(cg.GraphKindError):
            rdf.serialize(simple.commit(), "nquads")
        with self.assertRaises(cg.GraphKindError):
            rdf.serialize(cg.Graph(directed=False, multigraph=True).commit(), "nquads")

    def test_whether_a_version_is_rdf_is_told_without_writing_it(self) -> None:
        def told(call: Callable[[], object]) -> tuple[type, str] | None:
            try:
                call()
            except cg.ChronographError as exc:
                return type(exc), str(exc)
            return None

        deep = "<<( <urn:s> <urn:p> " * 64 + "<urn:o>" + " )>>" * 64
        good = [EX + "a", EX + "b", EX + "c", "_:x"]
        nodes = [*good, *good, rdf.literal(1), rdf.literal("x", language="en"), rdf.term(deep).node_id, "no term"]
        keys = [EX + "p", EX + "q", f"{EX}p {EX}g", f"{EX}p _:g"]
        attrs: list[dict[str, Any]] = [{}, {}, {"k": "v"}, {"k": ["x"]}, {rdf.RDF + "reifies": 1}]
        messages: list[str] = []
        followed = 0
        for seed in range(100):
            rng = random.Random(seed)
            g = cg.Graph(directed=True, multigraph=True)
            version, held = g.commit(), None
            for _ in range(25):
                # Mostly what is RDF, and back to that after most versions that are not.
                version = held if held is not None and rng.random() < 0.7 else version
                for _ in range(rng.randrange(1, 4)):
                    odd = rng.random() < 0.25
                    u, v = rng.choice(nodes if odd else good), rng.choice(nodes if odd else nodes[:-2])
                    present = [e for a, b, *_ in version.edges() for e in version.parallel_edges(a, b)]
                    work = version.branch()
                    what = rng.random()
                    if what < 0.65 or not present:
                        key = rng.choice([*keys, "no IRI", f"{EX}p no graph"] if odd else keys)
                        if any(e[:3] == (u, v, key) for e in present):
                            continue
                        work.add_nodes([n for n in {u, v} if not work.has_node(n)])
                        weight = 2 if odd and rng.random() < 0.3 else 1
                        work.add_parallel_edge(u, v, weight, key=key, attrs=rng.choice(attrs if odd else attrs[:3]))
                    elif what < 0.8:
                        a, b, key, _ = rng.choice(present)
                        work.remove_parallel_edge(a, b, key)
                        for node in {a, b}:
                            alone = not any(node in e[:2] for e in present if e[:3] != (a, b, key))
                            if alone and rng.random() < 0.8:
                                work.remove_node(node)
                    elif what < 0.9:
                        a, b, key, _ = rng.choice(present)
                        work.set_parallel_edge(a, b, key, weight=rng.choice([1, 1, 3]), attrs=rng.choice(attrs))
                    elif odd:
                        work.set_node_attr(rng.choice(list(version.nodes())), "color", "red")
                    else:
                        work.remove_node(rng.choice(list(version.nodes())))
                    version = work.commit()
                if rng.random() < 0.1:
                    version = version.without_history()
                expected = told(lambda version=version: rdf.serialize(version, "nquads"))
                self.assertEqual(told(lambda version=version: _rdf_check(version)), expected)
                if held is not None:
                    followed += 1
                    asked = told(lambda version=version, held=held: _rdf_check(version, held))
                    self.assertEqual(asked, expected, seed)
                if expected is None:
                    held = version
                else:
                    messages.append(expected[1])
        self.assertGreater(followed, 1000)
        for why in (
            "is not an RDF term",
            "has attributes",
            "has no triples",
            "has outgoing edges",
            "has weight",
            "is not a predicate IRI",
            "is not an IRI or a blank node",
            "levels deep",
            "is reserved",
            "cannot be written as an RDF annotation",
        ):
            self.assertTrue(any(why in message for message in messages), why)
        for other in (cg.Graph(multigraph=True, directed=False), cg.Graph()):
            version = other.commit()
            expected = told(lambda version=version: rdf.serialize(version, "nquads"))
            self.assertIsNotNone(expected)
            self.assertEqual(told(lambda version=version: _rdf_check(version)), expected)

    def test_load_into_commits_the_triple_level_change(self) -> None:
        common = f'PREFIX : <{EX}>\n:flu :label "Influenza"@en ; :causedBy :virus ; :sub [ :q 1 ] .\n'
        release1 = common + ':cold :label "Cold"@en .\n'
        release2 = common + ':covid :label "COVID-19"@en .\n'
        g = cg.Graph(directed=True, multigraph=True)
        rdf.load_into(g, release1, "turtle")
        v1 = g.commit("release 1")
        rdf.load_into(g, release2, "turtle")
        v2 = g.commit("release 2")
        self.assertEqual(v2.content_digest(), rdf.parse(release2, "turtle").content_digest())
        d = cg.diff(v1, v2)
        self.assertEqual(sorted(d.added_nodes), ['"COVID-19"@en', EX + "covid"])
        self.assertEqual(sorted(d.removed_nodes), ['"Cold"@en', EX + "cold"])
        self.assertEqual((len(d.added_edges), len(d.removed_edges)), (1, 1))
        blank_triples = [t for t in rdf.triples(v1) if t.subject.startswith("_:")]
        self.assertEqual(len(blank_triples), 1)
        self.assertEqual(blank_triples, [t for t in rdf.triples(v2) if t.subject.startswith("_:")])
        with self.assertRaises(cg.RdfSyntaxError):
            rdf.load_into(g, release1 + ":bad", "turtle")
        self.assertFalse(g.uncommitted)
        rdf.load_into(g, release2, "turtle")
        self.assertFalse(g.uncommitted)
        with self.assertRaises(cg.GraphKindError):
            rdf.load_into(cg.Graph(directed=True), release1, "turtle")

    def test_append_into_adds_a_document_with_its_own_blank_nodes(self) -> None:
        a, b = (f'_:person <urn:{p}> "v" . <urn:lab> <urn:staff> _:person .\n' for p in ("name", "role"))
        g = cg.Graph(directed=True, multigraph=True)
        rdf.append_into(g, a, "turtle")
        v1 = g.commit("name")
        self.assertEqual(v1.content_digest(), rdf.parse(a, "turtle").content_digest())
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "role.ttl"
            path.write_text(b, encoding="utf-8")
            rdf.append_into(g, path)
        v2 = g.commit("role")
        self.assertEqual({t.predicate for t in rdf.triples(v2)}, {"urn:name", "urn:role", "urn:staff"})
        self.assertEqual((len(rdf.triples(v2)), len([n for n in v2 if n.startswith("_:")])), (4, 2))
        apart = a.replace("person", "p1") + b.replace("person", "p2")
        self.assertEqual(v2.content_digest(), rdf.parse(apart, "turtle").content_digest())
        change = cg.diff(v1, v2)
        self.assertEqual((change.removed_nodes, change.removed_edges), ([], []))
        self.assertTrue(all(before is None for _, _, _, before, _ in change.edge_attr_changes))
        # The base is that of the document, and ground triples are a set.
        rdf.append_into(g, "<doc> <urn:p> <#part> .", "turtle", base="http://one/")
        rdf.append_into(g, "<http://one/doc> <urn:p> <http://one/#part> .", "nt")
        rdf.append_into(g, "<doc> <urn:p> <#part> .", "turtle", base="http://two/")
        v3 = g.commit("bases")
        self.assertEqual(len(rdf.triples(v3)), 6)
        self.assertTrue(v3.has_edge("http://two/doc", "http://two/#part"))

    def test_a_failed_append_keeps_the_uncommitted_changes(self) -> None:
        def pending() -> cg.Graph:
            g = rdf.parse("<urn:a> <urn:p> _:x .", "nt").branch()
            g.add_node("urn:b")
            g.add_parallel_edge("urn:a", "urn:b", key="urn:q", attrs={"k": 1})
            return g

        expected = pending().commit().content_digest()
        nodes = [f"_:n{i}" for i in range(6)]
        clique = "".join(f"{u} <urn:p> {v} .\n" for u in nodes for v in nodes if u != v)
        g = pending()
        with self.assertRaises(cg.RdfSyntaxError) as ctx:
            rdf.append_into(g, "<urn:a> <urn:p> <urn:c> .\n<urn:a> <urn:p> .\n", "nt")
        self.assertEqual(ctx.exception.line, 2)
        with self.assertRaisesRegex(cg.LimitExceededError, "work limit"):
            rdf.append_into(g, clique, "nt", work_limit=10)
        self.assertTrue(g.uncommitted)
        self.assertEqual(g.commit().content_digest(), expected)
        # What RDF does not see stays, also on a node that gets a triple.
        g.add_node("urn:alone")
        g.set_node_attr("urn:b", "level", 1)
        rdf.append_into(g, "<urn:b> <urn:p> _:x .", "nt")
        self.assertIn("urn:alone", g)
        self.assertEqual(g.commit().node_attrs("urn:b"), {"level": 1})
        with self.assertRaises(cg.GraphKindError):
            rdf.append_into(cg.Graph(directed=True), "", "nt")

    def test_canonicalization_identifies_isomorphic_documents(self) -> None:
        a = '_:x <http://ex/p> _:y .\n_:y <http://ex/p> "1" .\n'
        b = '_:b2 <http://ex/p> "1" .\n_:b1 <http://ex/p> _:b2 .\n'
        canonical = rdf.canonicalize(a, "nt")
        self.assertEqual(canonical, '_:c14n0 <http://ex/p> "1" .\n_:c14n1 <http://ex/p> _:c14n0 .\n')
        self.assertEqual(rdf.canonicalize(b, "nt"), canonical)
        self.assertEqual(rdf.parse(a, "nt").content_digest(), rdf.parse(b, "nt").content_digest())
        self.assertEqual(rdf.canonicalize(rdf.parse(b, "nt")), canonical)
        self.assertEqual(len(rdf.canonicalize(a, "nt", hash="sha384").splitlines()), 2)
        with self.assertRaisesRegex(cg.InvalidValueError, "hash"):
            rdf.canonicalize(a, "nt", hash="md5")  # type: ignore[arg-type]
        # A snapshot has no format to read it in and no IRIs to resolve.
        for options in ({"format": "nt"}, {"base": EX}):
            with self.assertRaisesRegex(cg.InvalidValueError, "for documents, and a snapshot is given"):
                rdf.canonicalize(rdf.parse(b, "nt"), **options)  # type: ignore[arg-type]

    def test_snapshot_has_no_dropped_statements_to_report(self) -> None:
        snapshot = rdf.parse("", "nt")
        with self.assertRaisesRegex(cg.InvalidValueError, "dropped is for documents"):
            rdf.canonicalize(snapshot, dropped="error")
        with self.assertRaisesRegex(cg.InvalidValueError, "dropped is for documents"):
            rdf.canonicalize(snapshot, dropped=lambda entry: None)
        with self.assertRaises(TypeError):
            rdf.canonicalize(snapshot, dropped=1)  # type: ignore[arg-type]

    def test_write_selected_graphs_as_one(self) -> None:
        doc = "PREFIX : <urn:> :s :p :o . :g { :s :p :o ; :q :o } :h { :s :r :o }"
        s = rdf.parse(doc, "trig")
        cases: list[tuple[rdf.GraphSelection, set[str | None]]] = [
            (None, {None}),
            ("urn:g", {"urn:g"}),
            ("urn:absent", set()),
            ([None, "urn:g", "urn:g"], {None, "urn:g"}),
            ("union", {None, "urn:g", "urn:h"}),
        ]
        for graph, names in cases:
            lines = {f"<{a}> <{p}> <{b}> .\n" for a, p, b, g in rdf.quads(s) if g in names}
            expected = rdf.parse("".join(lines), "nt")
            self.assertEqual(rdf.canonicalize(s, graph=graph), rdf.canonicalize(expected))
            self.assertEqual(rdf.canonicalize(doc, "trig", graph=graph), rdf.canonicalize(expected))
            for fmt in ("ttl", "xml", "nq", "jsonld"):
                text = rdf.serialize(s, fmt, graph=graph)
                self.assertEqual(rdf.quads(rdf.parse(text, fmt)), rdf.quads(expected))
        for bad in (list[str](), "relative", ["union"]):
            with self.assertRaises(cg.InvalidValueError):
                rdf.serialize(s, graph=bad)

    def test_triples_reads_only_what_can_be_a_graph(self) -> None:
        s = rdf.parse(f"<{EX}a> <{EX}p> <{EX}b> <{EX}g> .\n<{EX}a> <{EX}p> <{EX}c> _:g .\n", "nquads")
        self.assertEqual([t.object for t in rdf.triples(s, EX + "g")], [EX + "b"])
        self.assertEqual([t.object for t in rdf.triples(s, next(g for g in rdf.graphs(s) if g[0] == "_"))], [EX + "c"])
        self.assertEqual((rdf.triples(s), rdf.triples(s, EX + "absent")), ([], []))
        for wrong in ("g", "", f'"{EX}g"', EX + "g ", rdf.triple_term(EX + "a", EX + "p", EX + "b")):
            with self.subTest(wrong), self.assertRaises(cg.InvalidValueError):
                rdf.triples(s, wrong)

    def test_what_reads_an_edge_that_is_no_triple_fails(self) -> None:
        shapes = shacl.Shapes(f"@prefix sh: <{shacl.SH}> . <urn:S> sh:targetSubjectsOf <urn:p> .", "turtle")
        insert = "INSERT { <urn:new> <urn:p> 1 } WHERE { ?s <urn:p> ?o }"
        # By a letter, whatever reads triples.
        readers: dict[str, Callable[[cg.Snapshot], object]] = {
            "t": rdf.triples,
            "g": lambda s: rdf.triples(s, "urn:g"),
            "q": rdf.quads,
            "n": rdf.graphs,
            "a": lambda s: sparql.query(s, "ASK { ?s ?p ?o }"),
            "c": lambda s: sparql.query(s, "SELECT (COUNT(*) AS ?n) { ?s <urn:p> ?o }"),
            "o": lambda s: sparql.query(s, "SELECT ?o { ?s <urn:p> ?o }"),
            "u": lambda s: sparql.update(s.branch(), insert),
            "s": lambda s: shacl.validator(s, shapes),
            "r": ontology.reasoner,
            "d": lambda s: shacl.Shapes(s),
        }
        for edge, fail in {
            ("bad id", "urn:b", "urn:p"): "tqacousrd",
            ('"text"', "urn:b", "urn:p"): "tqacousrd",
            (rdf.triple_term("urn:a", "urn:p", "urn:b"), "urn:b", "urn:p"): "tqacousrd",
            ("urn:a", "bad id", "urn:p"): "tqacousrd",
            ("urn:a", '"text"@EN', "urn:p"): "tqacousrd",
            ("urn:a", "urn:b", "knows"): "tqard",
            ("urn:a", "bad id", "urn:p urn:g"): "gqn",
            ("urn:a", "urn:b", "urn:p bad"): "qn",
            ("urn:a", "urn:b", 'urn:p "g"'): "qn",
            ("urn:a", "urn:b", "urn:p urn:g"): "",
        }.items():
            g = cg.Graph(multigraph=True)
            g.add_nodes([*edge[:2], "alone"])
            g.set_node_attr("alone", "rank", 1)
            g.add_parallel_edge(*edge[:2], 7, key=edge[2])
            s = g.commit()
            for name, read in readers.items():
                with self.subTest(edge=edge, reader=name):
                    if name not in fail:
                        read(s)
                        continue
                    with self.assertRaisesRegex(cg.InvalidValueError, "is read as a triple, but "):
                        read(s)


class Terms(unittest.TestCase):
    def test_terms_decode_node_ids(self) -> None:
        self.assertEqual(rdf.term(EX + "a"), rdf.Term(EX + "a", "iri", EX + "a"))
        self.assertEqual((rdf.term("_:b1").kind, rdf.term("_:b1").value), ("blank", "b1"))
        t = rdf.term('"x\\ny"@ar--rtl')
        self.assertEqual(
            (t.kind, t.value, t.language, t.direction, t.datatype),
            ("literal", "x\ny", "ar", "rtl", rdf.RDF + "dirLangString"),
        )
        self.assertEqual(rdf.term(f'"42"^^<{XSD}integer>').datatype, XSD + "integer")
        self.assertEqual(rdf.term('"plain"').datatype, XSD + "string")
        tt = rdf.triple_term(EX + "s", EX + "p", rdf.literal(1))
        self.assertEqual(tt, f'<<( <{EX}s> <{EX}p> "1"^^<{XSD}integer> )>>')
        t = rdf.term(tt)
        self.assertEqual((t.kind, t.subject, t.predicate, t.object), ("triple", EX + "s", EX + "p", rdf.literal(1)))
        self.assertEqual(rdf.iri(EX + "a"), EX + "a")
        self.assertEqual(rdf.blank("b1"), "_:b1")
        for bad in ['"x"@EN', f'"1"^^<{XSD}string>', "relative", "_:", f"<{EX}a>", '"x" ']:
            with self.subTest(bad=bad), self.assertRaises(cg.InvalidValueError):
                rdf.term(bad)
        with self.assertRaises(cg.InvalidValueError):
            rdf.iri("relative/iri")
        with self.assertRaises(cg.InvalidValueError):
            rdf.blank("a b")
        with self.assertRaises(cg.InvalidValueError):
            rdf.triple_term('"lit"', EX + "p", EX + "o")

    def test_literals_and_native_values(self) -> None:
        cases: list[tuple[rdf.NativeValue, str]] = [
            ("plain", '"plain"'),
            (True, f'"true"^^<{XSD}boolean>'),
            (10**30, f'"{10**30}"^^<{XSD}integer>'),
            (-7, f'"-7"^^<{XSD}integer>'),
            (decimal.Decimal("1.50"), f'"1.5"^^<{XSD}decimal>'),
            (0.1, f'"1.0E-1"^^<{XSD}double>'),
            (datetime.date(2024, 1, 2), f'"2024-01-02"^^<{XSD}date>'),
            (datetime.datetime(2024, 1, 2, 3, 4, 5, 600000, TOKYO), f'"2024-01-02T03:04:05.6+09:00"^^<{XSD}dateTime>'),
            (datetime.datetime(2024, 1, 2, 3, 4, 5, tzinfo=datetime.UTC), f'"2024-01-02T03:04:05Z"^^<{XSD}dateTime>'),
            (datetime.datetime(2024, 1, 2, 3, 4, 5), f'"2024-01-02T03:04:05"^^<{XSD}dateTime>'),
        ]
        for native, node_id in cases:
            with self.subTest(native=native):
                self.assertEqual(rdf.literal(native), node_id)
                back = rdf.value(node_id)
                self.assertEqual(back, native)
                self.assertIs(type(back), type(native))
        self.assertEqual(rdf.literal("hi", language="EN"), '"hi"@en')
        self.assertEqual(rdf.literal("hi", language="ar", direction="rtl"), '"hi"@ar--rtl')
        self.assertEqual(rdf.value('"hi"@ar--rtl'), "hi")
        self.assertEqual(rdf.literal("x", XSD + "string"), '"x"')
        self.assertEqual(rdf.literal("01", XSD + "integer"), f'"01"^^<{XSD}integer>')
        self.assertEqual(rdf.value(f'"01"^^<{XSD}integer>'), 1)
        self.assertEqual(rdf.value(f'"INF"^^<{XSD}float>'), float("inf"))
        self.assertEqual(rdf.value(f'"0.1"^^<{XSD}float>'), 0.10000000149011612)
        for bad in [
            f'"x"^^<{XSD}integer>',
            f'"300"^^<{XSD}byte>',
            '"x"^^<http://ex/dt>',
            f'"2024-01-02Z"^^<{XSD}date>',
            f'"0000-01-01"^^<{XSD}date>',
            f'"2024-01-02T00:00:00.1234567"^^<{XSD}dateTime>',
            EX + "a",
        ]:
            with self.subTest(bad=bad), self.assertRaises(cg.InvalidValueError):
                rdf.value(bad)
        bad_literals: list[tuple[tuple[Any, ...], dict[str, Any]]] = [
            ((1, XSD + "int"), {}),
            (("x", XSD + "string"), {"language": "en"}),
            (("x",), {"direction": "ltr"}),
            (("x",), {"language": "not a tag"}),
            (("x", rdf.RDF + "langString"), {}),
            ((decimal.Decimal("NaN"),), {}),
        ]
        for args, kwargs in bad_literals:
            with self.subTest(args=args, kwargs=kwargs), self.assertRaises(cg.InvalidValueError):
                rdf.literal(*args, **kwargs)
        with self.assertRaises(TypeError):
            rdf.literal(object())  # type: ignore[arg-type]

    def test_integers_of_any_size_cross_whatever_the_digit_limit(self) -> None:
        """Python refuses to convert ints of more digits than a setting of the process allows. An instance
        of a subclass is the number it stores, whatever its methods say."""
        called: list[str] = []
        own = overriding(int, called)
        texts = ["0", "7", "600", "1" + "0" * 639]
        # Numbers of 2,048 bits have 617 digits.
        for digits in (50, 599, 600, 601, 616, 617, 618, 640, 641, 1199, 1200, 1201, 1800, 4300, 4301, 5001, 30000):
            texts += ["9" * digits, "1" + "0" * (digits - 1), ("1234567890" * 3001)[:digits]]
        limit = sys.get_int_max_str_digits()
        self.addCleanup(sys.set_int_max_str_digits, limit)
        for setting in (limit, 640, 0):
            sys.set_int_max_str_digits(setting)
            for text in texts:
                n = 0
                for i in range(0, len(text), 500):
                    n = n * 10 ** len(text[i : i + 500]) + int(text[i : i + 500])
                negative = "-" + text if n else text
                for value, lexical in ((n, text), (-n, negative), (own(n), text), (own(-n), negative)):
                    with self.subTest(setting=setting, digits=len(text), start=lexical[:8], type=type(value)):
                        node_id = rdf.literal(value)
                        self.assertTrue(node_id == f'"{lexical}"^^<{XSD}integer>')
                        back = rdf.value(node_id)
                        self.assertTrue(type(back) is int and back == value)
            self.assertEqual(sys.get_int_max_str_digits(), setting)
        self.assertTrue(rdf.value(f'"+{"0" * 5000}{"8" * 5000}"^^<{XSD}integer>') == 8 * (10**5000 - 1) // 9)
        self.assertEqual(called, [])

    def test_literals_of_subclasses_of_float_and_decimal_have_the_stored_number(self) -> None:
        called: list[str] = []
        own_float, own_decimal = overriding(float, called), overriding(decimal.Decimal, called)
        for x in (0.0, -0.5, 1e300, math.inf, math.nan):
            with self.subTest(x=x):
                self.assertEqual(rdf.literal(own_float(x)), rdf.literal(x))
        for text in ("0", "-1.50", "1E+30", "0.1234567890123456789012345678901234567890"):
            with self.subTest(text):
                self.assertEqual(rdf.literal(own_decimal(text)), rdf.literal(decimal.Decimal(text)))
        for text in ("NaN", "sNaN", "Infinity"):
            message = f"^xsd:decimal has no value {text}$"
            with self.subTest(text), self.assertRaisesRegex(cg.InvalidValueError, message):
                rdf.literal(own_decimal(text))
        self.assertEqual(called, [])

    def test_well_formedness_and_value_order(self) -> None:
        self.assertIs(rdf.is_well_formed(f'"300"^^<{XSD}byte>'), False)
        self.assertIs(rdf.is_well_formed(f'"12"^^<{XSD}byte>'), True)
        self.assertIsNone(rdf.is_well_formed('"x"^^<http://ex/dt>'))
        self.assertIs(rdf.is_well_formed('"x"@en'), True)
        with self.assertRaises(cg.InvalidValueError):
            rdf.is_well_formed(EX + "a")
        one, one_double = rdf.literal(1), rdf.literal(1.0)
        self.assertEqual(rdf.compare(one, one_double), 0)
        self.assertEqual(rdf.compare(rdf.literal(decimal.Decimal("0.5")), one), -1)
        self.assertEqual(rdf.compare(rdf.literal(10**30), one_double), 1)
        self.assertIsNone(rdf.compare(one, rdf.literal("1")))
        self.assertIsNone(rdf.compare(rdf.literal(float("nan")), one_double))
        self.assertIsNone(rdf.compare(EX + "a", one))
        utc = rdf.literal(datetime.datetime(2024, 1, 1, tzinfo=datetime.UTC))
        self.assertEqual(rdf.compare(utc, rdf.literal(datetime.datetime(2024, 1, 1, 9, tzinfo=TOKYO))), 0)
        self.assertIsNone(rdf.compare(utc, rdf.literal(datetime.datetime(2024, 1, 1, 1))))
        self.assertEqual(rdf.compare(utc, rdf.literal(datetime.datetime(2024, 1, 2, 1))), -1)

    def test_years_at_their_limits(self) -> None:
        zero, signed = rdf.literal("0000-01-01", XSD + "date"), rdf.literal("-0000-01-01", XSD + "date")
        self.assertIs(rdf.is_well_formed(signed), True)
        self.assertEqual(rdf.compare(signed, zero), 0)
        midnight = rdf.literal("999999999999999999-12-31T24:00:00Z", XSD + "dateTime")
        same = rdf.literal("1000000000000000000-01-01T00:00:00Z", XSD + "dateTime")
        self.assertIs(rdf.is_well_formed(same), True)
        self.assertEqual(rdf.compare(midnight, same), 0)
        # A year that needs more than 64 bits is well-formed, and its value is not known.
        beyond = rdf.literal(f"{2**63}-01-01", XSD + "date")
        self.assertIs(rdf.is_well_formed(beyond), True)
        self.assertIsNone(rdf.compare(beyond, zero))
        for node in (zero, signed, midnight, beyond):
            with self.subTest(node), self.assertRaisesRegex(cg.InvalidValueError, "the year is outside 1 to 9999"):
                rdf.value(node)

    def test_prefixed_names(self) -> None:
        self.assertEqual(rdf.expand("xsd:integer"), XSD + "integer")
        self.assertEqual(rdf.expand("ex:a", {"ex": EX}), EX + "a")
        self.assertEqual(rdf.compact(XSD + "integer"), "xsd:integer")
        self.assertEqual(rdf.compact(EX + "a", {"ex": EX}), "ex:a")
        self.assertIsNone(rdf.compact(EX + "a/b", {"ex": EX}))
        self.assertIsNone(rdf.compact(EX + "a"))
        # One that is known already gets another meaning, or the same one again.
        self.assertEqual(rdf.expand("owl:a", {"owl": EX}), EX + "a")
        self.assertEqual(rdf.compact(EX + "a", {"owl": EX}), "owl:a")
        self.assertEqual(rdf.compact(XSD + "integer", rdf.PREFIXES), "xsd:integer")
        for curie, prefixes in [("nope:x", None), ("noprefix", None), ("x:a", {"x y": EX})]:
            with self.subTest(curie=curie), self.assertRaises(cg.InvalidValueError):
                rdf.expand(curie, prefixes)
        s = rdf.parse(f"<{EX}a> <{EX}p> <{EX}b> .", "nt")
        self.assertEqual(
            rdf.serialize(s, "turtle", prefixes={"ex": EX}), "@prefix ex: <http://example.org/> .\n\nex:a ex:p ex:b .\n"
        )
        self.assertEqual(rdf.PREFIXES["attr"], rdf.ATTRIBUTE_NAMESPACE)


def _same_term(o: Any) -> Any:
    """`o` as RDF 1.1+ defines it: ``"x"^^xsd:string`` is ``"x"`` (rdflib keeps them apart), and
    language tags are compared in lower case (chronograph stores them so; rdflib keeps them as
    written)."""
    if isinstance(o, rdflib.Literal):
        if o.language:
            return rdflib.Literal(str(o), lang=o.language.lower())
        if o.datatype == rdflib.namespace.XSD.string:
            return rdflib.Literal(str(o))
    return o


def _normalized(graph: Any) -> Any:
    out = rdflib.Graph()
    for s, p, o in graph:
        out.add((s, p, _same_term(o)))
    return out


def _rdflib_graph(data: str | bytes, fmt: str, base: str | None = None) -> Any:
    g = rdflib.Graph()
    g.parse(data=data, format=fmt, publicID=base)
    return _normalized(g)


def _rdflib_dataset(data: str | bytes) -> Any:
    """An N-Quads document as rdflib reads it (see :func:`_as_graph`)."""
    ds = rdflib.Dataset()
    ds.parse(data=data, format="nquads")
    return _as_graph(ds)


def _as_graph(ds: Any) -> Any:
    """A dataset as one graph that rdflib's graph isomorphism compares like a dataset: every quad
    becomes a fresh blank node with its subject, predicate, object and graph name
    (``urn:x-default`` for the default graph)."""
    out = rdflib.Graph()
    ns = rdflib.Namespace("urn:x-quad:")
    for s, p, o, g in ds.quads((None, None, None, None)):
        q = rdflib.BNode()
        name = g.identifier if g is not None and hasattr(g, "identifier") else g
        if name is None or name == rdflib.graph.DATASET_DEFAULT_GRAPH_ID:
            name = rdflib.URIRef("urn:x-default")
        for k, v in (("s", s), ("p", p), ("o", _same_term(o)), ("g", name)):
            out.add((q, ns[k], v))
    return out


class WithoutRdflib(unittest.TestCase):
    """What the conversions say where rdflib is not installed."""

    def test_errors(self) -> None:
        s = rdf.parse("", "nt")
        workspace: Any = s.branch()
        with replaced_modules({"rdflib": None}):  # importing it fails
            with self.assertRaisesRegex(ImportError, r"^to_rdflib requires rdflib \(pip install rdflib\)$"):
                rdf.to_rdflib(s)
            with self.assertRaisesRegex(TypeError, "^snapshot must be a Snapshot, not Graph"):
                rdf.to_rdflib(workspace)
            with self.assertRaisesRegex(TypeError, "^dataset must be a bool, not str$"):
                rdf.to_rdflib(s, dataset="false")  # type: ignore[call-overload]
            with self.assertRaisesRegex(TypeError, "^graph must be an rdflib Graph or Dataset, not Snapshot$"):
                rdf.from_rdflib(s)  # type: ignore[arg-type]


@unittest.skipIf(rdflib is None, "rdflib is not installed")
class AgainstRdflib(unittest.TestCase):
    divisible = True  # among processes: what it prepares takes no time (scripts/parallel_unittest.py)
    normalize: bool
    log_level: int

    @classmethod
    def setUpClass(cls) -> None:
        # Lexical forms must be compared as they are, not as rdflib's normalized values (and
        # rdflib logs a warning for every ill-typed literal it meets).
        cls.normalize = rdflib.NORMALIZE_LITERALS
        rdflib.NORMALIZE_LITERALS = False
        cls.log_level = logging.getLogger("rdflib").level
        logging.getLogger("rdflib").setLevel(logging.ERROR)

    @classmethod
    def tearDownClass(cls) -> None:
        rdflib.NORMALIZE_LITERALS = cls.normalize
        logging.getLogger("rdflib").setLevel(cls.log_level)

    def assert_isomorphic(self, ours: Any, theirs: Any, what: str) -> None:
        if not rdflib.compare.isomorphic(ours, theirs):
            _, only_ours, only_theirs = rdflib.compare.graph_diff(ours, theirs)
            self.fail(f"{what}: only chronograph {sorted(only_ours)}, only rdflib {sorted(only_theirs)}")

    def random_triples(self, seed: int) -> list[tuple[tuple[Any, Any, Any], bool]]:
        """Triples of all kinds of terms, and whether rdflib's Turtle writer keeps them."""
        xsd = rdflib.namespace.XSD
        # (literal, whether rdflib's Turtle writer keeps its lexical form: it rewrites doubles
        # and non-canonical numerals, so graphs read from its Turtle leave those out).
        literals: list[tuple[Any, bool]] = [
            (rdflib.Literal(""), True),
            (rdflib.Literal("x"), True),
            (rdflib.Literal("x", lang="en"), True),
            (rdflib.Literal("x", lang="en-gb"), True),
            (rdflib.Literal('tab\tquote"back\\slash\nnew line\r'), True),
            (rdflib.Literal("é ☃ \U0001f600 \u0000 \u007f"), True),
            (rdflib.Literal("1", datatype=xsd.integer), True),
            (rdflib.Literal("01", datatype=xsd.integer), False),
            (rdflib.Literal("-0", datatype=xsd.integer), False),
            (rdflib.Literal("1.5", datatype=xsd.decimal), True),
            (rdflib.Literal("1.50", datatype=xsd.decimal), False),
            (rdflib.Literal("1e0", datatype=xsd.double), False),
            (rdflib.Literal("9.0E-1", datatype=xsd.double), False),
            (rdflib.Literal("true", datatype=xsd.boolean), True),
            (rdflib.Literal("x", datatype=xsd.integer), True),
            (rdflib.Literal("2024-01-02", datatype=xsd.date), True),
            (rdflib.Literal("x", datatype=rdflib.URIRef(EX + "dt")), True),
        ]
        rng = random.Random(seed)
        resources: list[Any] = [rdflib.URIRef(f"{EX}n{i}") for i in range(5)]
        resources += [rdflib.URIRef("urn:x:%C3%A9#é"), *(rdflib.BNode(f"b{seed}x{i}") for i in range(4))]
        predicates = [rdflib.URIRef(f"{EX}p{i}") for i in range(3)] + [rdflib.RDF.type]
        objects: list[tuple[Any, bool]] = [(t, True) for t in resources] + literals
        triples = []
        for _ in range(rng.randrange(1, 30)):
            o, safe = rng.choice(objects)
            triples.append(((rng.choice(resources), rng.choice(predicates), o), safe))
        return triples

    def test_random_graphs(self) -> None:
        for seed in range(60):
            g, turtle_safe, xml_safe = rdflib.Graph(), rdflib.Graph(), rdflib.Graph()
            for triple, safe in self.random_triples(seed):
                g.add(triple)
                if safe:
                    turtle_safe.add(triple)
                if "\u0000" not in str(triple[2]):
                    xml_safe.add(triple)
            for source, fmt, name in ((g, "nt", "ntriples"), (turtle_safe, "turtle", "turtle")):
                snapshot = rdf.parse(source.serialize(format=fmt), name)
                for out, out_fmt in (("ntriples", "nt"), ("turtle", "turtle"), ("trig", "trig")):
                    with self.subTest(seed=seed, read=fmt, write=out):
                        back = rdflib.Graph()
                        back.parse(data=rdf.serialize(snapshot, out), format=out_fmt)
                        self.assert_isomorphic(_normalized(back), source, f"seed {seed}")
            # Bidirectional RDF/XML oracle: rdflib -> chronograph and chronograph -> rdflib.
            if seed % 3 == 0:
                head = rdflib.BNode(f"list{seed}")
                rdflib.collection.Collection(xml_safe, head, [rdflib.URIRef(f"{EX}item1"), rdflib.BNode(f"in{seed}")])
                xml_safe.add((rdflib.URIRef(f"{EX}n0"), rdflib.URIRef(f"{EX}list"), head))
            with self.subTest(seed=seed, format="rdfxml"):
                rdflib_xml = xml_safe.serialize(format="xml")
                from_theirs = rdf.parse(rdflib_xml, "rdfxml")
                self.assert_isomorphic(rdf.to_rdflib(from_theirs), _normalized(xml_safe), f"rdflib->cg {seed}")
                ours_xml = rdf.serialize(from_theirs, "rdfxml", prefixes={"ex": EX})
                theirs_back = _rdflib_graph(ours_xml, "xml")
                self.assert_isomorphic(theirs_back, _normalized(xml_safe), f"cg->rdflib {seed}")

    def test_graphs_and_datasets_cross_without_text(self) -> None:
        # The oracle is TriG, which the terms of rdflib write themselves.
        for seed in range(60):
            rng = random.Random(seed)
            names = [
                None,
                rdflib.URIRef(EX + "g"),
                rdflib.URIRef("urn:g"),
                rdflib.BNode(f"b{seed}x0"),
                rdflib.BNode("g"),
            ]
            graph, dataset = rdflib.Graph(), rdflib.Dataset()
            lines, quads = [], []
            for (s, p, o), _ in self.random_triples(seed):
                name = rng.choice(names)
                graph.add((s, p, o))
                (dataset if name is None else dataset.graph(name)).add((s, p, o))
                line = f"{s.n3()} {p.n3()} {o.n3()} ."
                lines.append(line)
                quads.append(line if name is None else f"GRAPH {name.n3()} {{ {line} }}")
            with self.subTest(seed=seed):
                snapshot = rdf.from_rdflib(graph, message="m")
                self.assertEqual((snapshot.message, snapshot.parent_id), ("m", None))
                self.assertEqual(snapshot.content_digest(), rdf.parse("\n".join(lines), "turtle").content_digest())
                back = rdf.to_rdflib(snapshot)
                self.assertIs(type(back), rdflib.Graph)
                self.assert_isomorphic(back, _normalized(graph), "to_rdflib")
                self.assertEqual(rdf.from_rdflib(back).content_digest(), snapshot.content_digest())
                snapshot = rdf.from_rdflib(dataset)
                self.assertEqual(snapshot.content_digest(), rdf.parse("\n".join(quads), "trig").content_digest())
                named = rdf.to_rdflib(snapshot, dataset=True)
                self.assertIs(type(named), rdflib.Dataset)
                self.assert_isomorphic(_as_graph(named), _as_graph(dataset), "to_rdflib")
                self.assertEqual(rdf.from_rdflib(named).content_digest(), snapshot.content_digest())

    def test_only_a_bool_asks_for_a_dataset(self) -> None:
        plain, named = (rdf.parse(f'<{EX}a> <{EX}p> "v" {name}.', "nq") for name in ("", f"<{EX}g> "))
        others: list[Any] = ["false", "", 1, 0, [], {}, None]
        for wrong in others:
            for s in (plain, named):
                with (
                    self.subTest(wrong=wrong, named=s is named),
                    self.assertRaisesRegex(TypeError, f"^dataset must be a bool, not {type(wrong).__name__}$"),
                ):
                    rdf.to_rdflib(s, dataset=wrong)
        self.assertIs(type(rdf.to_rdflib(plain, dataset=False)), rdflib.Graph)
        self.assertEqual(rdf.quads(rdf.from_rdflib(rdf.to_rdflib(named, dataset=True))), rdf.quads(named))
        with self.assertRaisesRegex(cg.InvalidValueError, "pass dataset=True$"):
            rdf.to_rdflib(named, dataset=False)

    def test_no_named_graph_becomes_the_default_graph(self) -> None:
        triple = f"<{EX}a> <{EX}p> <{EX}b>"
        taken = str(rdflib.Dataset().default_graph.identifier)
        for document in (f"{triple} <{taken}> .", f"{triple} .\n{triple} <{taken}> .\n{triple} <{EX}g> ."):
            s = rdf.parse(document, "nq")
            message = f"^rdflib cannot hold the named graph .*{re.escape(taken)}'\\): that is what it calls the "
            with self.subTest(document=document), self.assertRaisesRegex(cg.InvalidValueError, message):
                rdf.to_rdflib(s, dataset=True)
        # Other names cross, those that look alike too.
        names = ["", f"<{taken}s>", f"<{taken.upper()}>", "<urn:x-rdflib>", f"<{EX}g>", "_:default", "_:g"]
        s = rdf.parse("".join(f"{triple} {name} .\n" for name in names), "nq")
        back = rdf.from_rdflib(rdf.to_rdflib(s, dataset=True))
        self.assertEqual((len(rdf.quads(s)), rdf.quads(back)), (len(names), rdf.quads(s)))

    def test_terms_cross_as_they_are(self) -> None:
        a, p = f"{EX}a", f"{EX}p"
        g = rdflib.Graph()
        # Any string is a label in rdflib, and "x"^^xsd:string is the term "x" in RDF.
        g.add((rdflib.BNode("no label"), rdflib.URIRef(p), rdflib.Literal("x", lang="en-GB")))
        for literal in (rdflib.Literal("x"), rdflib.Literal("x", datatype=rdflib.XSD.string)):
            g.add((rdflib.URIRef(a), rdflib.URIRef(p), literal))
        g.add((rdflib.URIRef(a), rdflib.URIRef(p), rdflib.Literal("007", datatype=rdflib.XSD.integer)))
        s = rdf.from_rdflib(g)
        first, *rest = rdf.triples(s)
        self.assertRegex(first.subject, "^_:b[0-9a-f]{32}$")
        self.assertEqual(first[1:], (p, '"x"@en-gb'))
        self.assertEqual(rest, [(a, p, rdf.literal("007", f"{XSD}integer")), (a, p, '"x"')])
        # Back with the labels of the snapshot and with the lexical forms.
        texts = {tuple(term.n3() for term in triple) for triple in rdf.to_rdflib(s)}
        self.assertEqual(
            texts,
            {
                (first.subject, f"<{p}>", '"x"@en-gb'),
                (f"<{a}>", f"<{p}>", f'"007"^^<{XSD}integer>'),
                (f"<{a}>", f"<{p}>", '"x"'),
            },
        )

    def test_every_kind_of_rdflib_graph(self) -> None:
        a, p, name = f"{EX}a", f"{EX}p", rdflib.URIRef(EX + "g")
        for kind in (rdflib.Dataset, rdflib.ConjunctiveGraph):
            with self.subTest(kind=kind.__name__), warnings.catch_warnings():
                warnings.simplefilter("ignore", DeprecationWarning)  # of ConjunctiveGraph
                whole = kind()
                whole.add((rdflib.URIRef(a), rdflib.URIRef(p), rdflib.Literal("default")))
                whole.get_context(name).add((rdflib.URIRef(a), rdflib.URIRef(p), rdflib.Literal("named")))
                quads = [(a, p, '"default"', None), (a, p, '"named"', f"{EX}g")]
                self.assertEqual(rdf.quads(rdf.from_rdflib(whole)), quads)
                # One graph of a dataset is a graph like any other.
                self.assertEqual(rdf.quads(rdf.from_rdflib(whole.get_context(name))), [(a, p, '"named"', None)])
        self.assertEqual(rdf.from_rdflib(rdflib.Graph()).node_count, 0)
        self.assertEqual(len(rdf.to_rdflib(cg.Graph(multigraph=True).commit())), 0)

    def test_what_rdflib_takes_and_rdf_does_not(self) -> None:
        a, p = rdflib.URIRef(EX + "a"), rdflib.URIRef(EX + "p")
        formulas = rdflib.Graph().parse(data=f"{{ <{a}> <{p}> 1 }} => {{ }} .", format="n3")
        cases: list[tuple[Any, str]] = [
            ((rdflib.URIRef("a"), p, a), '"a" is not an absolute IRI'),
            ((a, p, rdflib.URIRef(EX + "a b")), '"http://example.org/a b" is not an absolute IRI'),
            ((a, p, rdflib.Literal("x", datatype=rdflib.URIRef("dt"))), '"dt" is not an absolute IRI'),
            ((rdflib.Literal("x"), p, a), "the subject of a triple must be an IRI or a blank node"),
            ((a, rdflib.BNode("p"), a), "the predicate is not an IRI"),
            (
                (a, p, rdflib.Variable("x")),
                "rdflib.term.Variable('x') is neither an IRI nor a blank node nor a literal",
            ),
            ((a, p, rdflib.Literal("\ud800")), "a string has an unpaired surrogate"),
            ((a, p, rdflib.Literal("x", datatype=rdflib.RDF.langString)), "needs a language tag"),
            (next(iter(formulas)), "is neither an IRI nor a blank node nor a literal"),
        ]
        for triple, message in cases:
            g = rdflib.Graph()
            g.add(triple)
            expected = "^" + re.escape(f"invalid argument: {triple!r} is not RDF: ") + ".*" + re.escape(message)
            with self.subTest(message=message), self.assertRaisesRegex(cg.InvalidValueError, expected):
                rdf.from_rdflib(g)
        limited = rdflib.Graph()
        for i, j in itertools.permutations(range(5), 2):
            limited.add((rdflib.BNode(f"b{i}"), p, rdflib.BNode(f"b{j}")))
        with self.assertRaises(cg.LimitExceededError):
            rdf.from_rdflib(limited, work_limit=10)

    def test_what_rdf_holds_and_rdflib_does_not(self) -> None:
        triple = f"<{EX}a> <{EX}p> <{EX}b>"
        cases = [
            (f"<{EX}g> {{ {triple} . }}", "^the snapshot has named graphs, such as .*/g'\\): pass dataset=True$"),
            (f'<{EX}a> <{EX}p> "x"@en--ltr .', 'no string with a base direction, such as "x"@en--ltr$'),
            (f"<{EX}a> <{EX}p> <<( {triple} )>> .", "no triple terms .*, such as <<\\( .* \\)>>$"),
            (
                f'{triple} {{| <{EX}source> "x" |}} .',
                "no triple terms .the annotations of triples are written with them., such as",
            ),
            (
                f'<{EX}a> <{EX}p> " x"^^<{XSD}token> .',
                "^rdflib cannot hold the literal ' x' of type .*#token: it makes it",
            ),
        ]
        for text, message in cases:
            with self.subTest(message=message), self.assertRaisesRegex(cg.InvalidValueError, message):
                rdf.to_rdflib(rdf.parse(text, "trig"))
        with self.assertRaises(cg.InvalidValueError):
            rdf.to_rdflib(cg.from_edges([("a", "b")], multigraph=True))
        with self.assertRaises(cg.GraphKindError):
            rdf.to_rdflib(cg.from_edges([("a", "b")]))

    def test_appended_documents_are_merged_as_rdflib_merges_them(self) -> None:
        # rdflib gives every document it parses its own blank nodes, so parsing several into one
        # graph is their RDF merge.
        for seed in range(60):
            rng = random.Random(seed)
            resources = [f"<{EX}n{i}>" for i in range(4)] + [f"_:b{i}" for i in range(4)]
            objects = [*resources, '"x"', '"x"@en', f'"1"^^<{XSD}integer>']
            workspace, merged = cg.Graph(directed=True, multigraph=True), rdflib.Graph()
            for _ in range(3):
                lines = [
                    f"{rng.choice(resources)} <{EX}p{rng.randrange(2)}> {rng.choice(objects)} .\n"
                    for _ in range(rng.randrange(1, 9))
                ]
                rdf.append_into(workspace, "".join(lines), "ntriples")
                merged.parse(data="".join(lines), format="nt")
            ours = _rdflib_graph(rdf.serialize(workspace.commit(), "ntriples"), "nt")
            with self.subTest(seed=seed):
                self.assert_isomorphic(ours, _normalized(merged), f"seed {seed}")

    def test_versions_are_merged_as_sets_of_triples(self) -> None:
        """The oracle is the three-way rule on Python's sets of the triples that rdflib reads."""

        def triples(snapshot: cg.Snapshot) -> set[Any]:
            read = _rdflib_graph(rdf.serialize(snapshot, "ntriples"), "nt")
            terms = {rdf.term(node).value for node in snapshot.nodes()}
            self.assertEqual(terms, {str(term) for s, _, o in read for term in (s, o)})
            return set(read)

        def three_way(ours: set[Any], before: set[Any], after: set[Any]) -> set[Any]:
            return ours - (before - after) | (after - before)

        def replayed(on: set[Any], tip: cg.Snapshot, base: str) -> set[Any]:
            """``on`` with the commits after ``base`` up to ``tip``, one after the other."""
            if tip.version_id == base:
                return on
            parent = tip.parent()
            assert parent is not None
            return three_way(replayed(on, parent, base), read[parent.version_id], read[tip.version_id])

        def apply(on: cg.Snapshot, changes: cg.Diff) -> cg.Snapshot:
            work = on.branch()
            work.apply_diff(changes, implied_nodes=True)
            return work.commit()

        every = [
            f"<{EX}{s}> <{EX}p> {o} ."
            for s in ("a", "b", "c")
            for o in (f"<{EX}a>", f"<{EX}b>", '"1"', '"2"@en', f'"3"^^<{XSD}integer>')
        ]
        refused = 0
        for seed in range(some(80)):
            rng = random.Random(seed)
            versions = [rdf.parse("\n".join(rng.sample(every, 5)), "ntriples")]
            for _ in range(5):
                work = rng.choice(versions).branch()
                gone, new = rng.sample(every, 3), rng.sample(every, 2)
                sparql.update(work, f"DELETE DATA {{ {' '.join(gone)} }} ; INSERT DATA {{ {' '.join(new)} }}")
                versions.append(work.commit())
            root, *others = versions
            read = {v.version_id: triples(v) for v in versions}
            for a, b in itertools.permutations(others, 2):
                (base,) = cg.merge_bases(a, b)
                ours, theirs = read[a.version_id], read[b.version_id]
                expected = three_way(ours, read[base], theirs)
                with self.subTest(seed=seed, ours=a.version_id, theirs=b.version_id):
                    merged = cg.merge(a, b, implied_nodes=True)
                    self.assertEqual(triples(merged), expected)
                    self.assertEqual(triples(apply(a, cg.merge_changes(a, b, implied_nodes=True))), expected)
                    self.assertEqual(triples(apply(a, cg.diff(a, b))), theirs)
                    # Commits that are made again, undone or corrected.
                    self.assertEqual(triples(cg.rebase(b, a, implied_nodes=True)), replayed(ours, b, base))
                    self.assertEqual(triples(cg.revert(merged, merged.version_id, implied_nodes=True)), ours)
                    parent = b.parent()
                    assert parent is not None
                    undone = three_way(expected, theirs, read[parent.version_id])
                    self.assertEqual(triples(cg.revert(merged, b.version_id, implied_nodes=True)), undone)
                    amended = cg.amend(b, root.version_id, cg.diff(root, a), implied_nodes=True)
                    self.assertEqual(triples(amended), replayed(ours, b, root.version_id))
                    try:
                        triples(cg.merge(a, b))
                    except (cg.MergeConflictError, cg.InvalidValueError):
                        refused += 1
        self.assertGreater(refused, some(100))  # merges that the engine refuses, or rdf does, without the option

    def _manifest_entries(self, suite: str, kind: str) -> list[tuple[str, pathlib.Path, pathlib.Path | None]]:
        base = f"https://w3c.github.io/rdf-tests/{suite}/"
        folder = W3C / "rdf-tests" / suite
        manifest = rdflib.Graph()
        manifest.parse(folder / "manifest.ttl", format="turtle", publicID=base + "manifest.ttl")
        mf = rdflib.Namespace("http://www.w3.org/2001/sw/DataAccess/tests/test-manifest#")
        test_type = rdflib.URIRef("http://www.w3.org/ns/rdftest#" + kind)
        entries = []
        for test in manifest.subjects(rdflib.RDF.type, test_type):
            action = str(manifest.value(test, mf.action))
            result = manifest.value(test, mf.result)
            entries.append(
                (
                    action,
                    folder / action.removeprefix(base),
                    None if result is None else folder / str(result).removeprefix(base),
                )
            )
        return sorted(entries)

    def test_w3c_turtle_evaluation_tests(self) -> None:
        compared = 0
        for action, path, result in self._manifest_entries("rdf/rdf11/rdf-turtle", "TestTurtleEval"):
            with self.subTest(test=path.name):
                assert result is not None
                ours = rdf.serialize(rdf.parse(path, base=action), "ntriples")
                expected = _rdflib_graph(result.read_bytes(), "nt", action)
                self.assert_isomorphic(_rdflib_graph(ours, "nt"), expected, "expected result")
                compared += 1
        self.assertEqual(compared, 145)

    def test_w3c_trig_evaluation_tests(self) -> None:
        compared = 0
        for action, path, result in self._manifest_entries("rdf/rdf11/rdf-trig", "TestTrigEval"):
            with self.subTest(test=path.name):
                assert result is not None
                ours = rdf.serialize(rdf.parse(path, base=action), "nquads")
                self.assert_isomorphic(_rdflib_dataset(ours), _rdflib_dataset(result.read_bytes()), "expected result")
                compared += 1
        self.assertEqual(compared, 143)

    def test_w3c_rdfxml_evaluation_tests(self) -> None:
        compared = 0
        for action, path, result in self._manifest_entries("rdf/rdf11/rdf-xml", "TestXMLEval"):
            with self.subTest(test=f"{path.parent.name}/{path.name}"):
                assert result is not None
                ours = rdf.serialize(rdf.parse(path, base=action), "ntriples")
                expected = _rdflib_graph(result.read_bytes(), "nt", action)
                self.assert_isomorphic(_rdflib_graph(ours, "nt"), expected, "expected result")
                compared += 1
        self.assertEqual(compared, 126)

    def test_w3c_n_triples_inputs_read_by_rdflib(self) -> None:
        compared, unreadable = 0, []
        for _, path, _ in self._manifest_entries("rdf/rdf11/rdf-n-triples", "TestNTriplesPositiveSyntax"):
            with self.subTest(test=path.name):
                try:
                    theirs = _rdflib_graph(path.read_bytes(), "nt")
                except Exception:  # rdflib rejects a valid document without spaces between terms
                    unreadable.append(path.name)
                    continue
                ours = _rdflib_graph(rdf.serialize(rdf.parse(path), "turtle"), "turtle")
                self.assert_isomorphic(ours, theirs, "rdflib's reading")
                compared += 1
        self.assertEqual((compared, unreadable), (40, ["minimal_whitespace.nt"]))


if __name__ == "__main__":
    unittest.main()
