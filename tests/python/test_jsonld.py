"""JSON-LD 1.1 in the installed package, including both directions across rdflib."""

from __future__ import annotations

import json
import random
import unittest
import warnings
from pathlib import Path
from typing import Any

import chronograph as cg
from _cases import some
from chronograph import rdf

try:
    import rdflib
    import rdflib.compare
except ImportError:  # pragma: no cover - requirements-test.txt installs rdflib
    rdflib = None  # type: ignore[assignment]

EX = "https://example.org/"
REMOTE = EX + "terms/context"
CONTEXTS: dict[str, rdf.JsonLdContext] = {
    REMOTE: {"@context": {"@import": "base", "label": "urn:name"}},
    EX + "terms/base": '{"@context":{"label":"urn:old","score":"urn:score"}}',
}


class Documents(unittest.TestCase):
    def test_expand_and_compact_without_rdf(self) -> None:
        data = b'{"@id":"_:original","@index":"slot","score":1.5}'
        expanded = [{"@id": "_:original", "@index": "slot", "urn:score": [{"@value": 1.5}]}]
        self.assertEqual(json.loads(rdf.jsonld_expand(data, contexts=CONTEXTS, expand_context=REMOTE)), expanded)
        ctx = {"score": {"@id": "urn:score", "@container": "@language"}}
        compact = rdf.jsonld_compact(data, ctx, contexts=CONTEXTS, expand_context=REMOTE)
        self.assertEqual(json.loads(compact)["urn:score"], 1.5)
        self.assertEqual(json.loads(rdf.jsonld_expand(compact)), expanded)
        with self.assertRaises(cg.RdfSyntaxError):
            rdf.jsonld_expand(data, expand_context=REMOTE)
        absolute = rdf.jsonld_compact(
            '{"@id":"s","score":2}',
            {"score": "urn:score"},
            base=EX,
            expand_context={"score": "urn:score"},
            compact_arrays=False,
            compact_to_relative=False,
        )
        self.assertEqual(json.loads(absolute)["@graph"], [{"@id": EX + "s", "score": [2]}])

    def test_compact_w3c_documents_from_paths(self) -> None:
        directory = (
            Path(__file__).resolve().parents[2] / "crates/chronograph-core/tests/data/w3c-jsonld/json-ld-api/compact"
        )
        for case in ("0001", "0002", "0003", "0004"):
            context = (directory / f"{case}-context.jsonld").read_text(encoding="utf8")
            expected = (directory / f"{case}-out.jsonld").read_text(encoding="utf8")
            actual = rdf.jsonld_compact(directory / f"{case}-in.jsonld", context)
            self.assertEqual(json.loads(actual), json.loads(expected), case)

    def test_language_maps_only_hold_strings(self) -> None:
        snapshot = rdf.parse(f"<{EX}s> <{EX}p> 1.5E0, true, 42 .", "ttl")
        for protected in (False, True):
            ctx = {"@protected": protected, "p": {"@id": EX + "p", "@container": "@language"}}
            text = rdf.serialize(snapshot, "jsonld", context=ctx, use_native_types=True)
            doc = json.loads(text)
            self.assertEqual(doc["@id"], EX + "s")
            self.assertCountEqual(doc[EX + "p"], [1.5, True, 42])
            self.assertEqual(rdf.canonicalize(text, "jsonld"), rdf.canonicalize(snapshot))

    def test_protected_prefix_shadows_the_subject(self) -> None:
        snapshot = rdf.parse(f'<urn:item:1> <{EX}p> "hello" .', "nt")
        ctx = {"@protected": True, "urn": {"@id": EX, "@prefix": True}}
        with self.assertRaisesRegex(cg.InvalidValueError, "@protected.*prefix.*IRI"):
            rdf.serialize(snapshot, "jsonld", context=ctx)

    def test_property_scope_can_unshadow_a_value(self) -> None:
        snapshot = rdf.parse(f"<{EX}s> <{EX}p> <urn:item:1> .", "nt")
        ctx = {
            "@protected": True,
            "urn": {"@id": EX + "urn/", "@prefix": True},
            "p": {"@id": EX + "p", "@context": None},
        }
        text = rdf.serialize(snapshot, "jsonld", context=ctx)
        self.assertEqual(json.loads(text)["p"], {"@id": "urn:item:1"})
        self.assertEqual(rdf.canonicalize(text, "jsonld"), rdf.canonicalize(snapshot))

    def test_dropped_statements(self) -> None:
        doc = '{\n  "@id":"urn:a", "urn:p":"é", "missing":1}'
        start = doc.index('"missing"')
        offset = len(doc[:start].encode())
        expected = {
            "reason": "unmapped_property",
            "value": "missing",
            "line": 2,
            "column": start - 1,
            "offset": offset,
            "count": 1,
        }
        reports: list[dict[str, str | int]] = []
        snapshot = rdf.parse(doc, "jsonld", dropped=reports.append)
        quads = [rdf.Quad("urn:a", "urn:p", '"é"', None)]
        self.assertEqual(rdf.quads(snapshot), quads)
        self.assertEqual(rdf.parse_dataset(doc, "jsonld", contexts={}, dropped=reports.append), quads)
        self.assertEqual(rdf.canonicalize(doc, "jsonld", dropped=reports.append), '<urn:a> <urn:p> "é" .\n')
        self.assertEqual(reports, [expected] * 3)
        with self.assertRaises(cg.RdfSyntaxError) as caught:
            rdf.parse(doc, "jsonld", contexts={}, dropped="error")
        error = caught.exception
        self.assertEqual((error.line, error.column, error.offset), (2, start - 1, offset))
        with self.assertRaisesRegex(cg.InvalidValueError, "dropped"):
            rdf.parse(doc, "jsonld", dropped="warn")  # type: ignore[arg-type]

        many = json.dumps([{"missing": n} for n in range(105)])
        reports.clear()
        self.assertEqual(rdf.parse_dataset(many, "jsonld", dropped=reports.append), [])
        self.assertEqual([item["count"] for item in reports], [105] * 100)

    def test_dropped_callback_can_abort_an_import(self) -> None:
        def reject(item: dict[str, str | int]) -> None:
            raise RuntimeError(item["value"])

        doc = '{"@id":"urn:a","urn:p":1,"missing":2}'
        before = rdf.parse('<urn:b> <urn:p> "old" .', "nt")
        work = before.branch()
        for method in (rdf.load_into, rdf.append_into):
            with self.assertRaisesRegex(RuntimeError, "missing"):
                method(work, doc, "jsonld", expand_context={}, dropped=reject)
            with self.assertRaises(cg.RdfSyntaxError):
                method(work, doc, "jsonld", dropped="error")
            self.assertEqual(rdf.quads(work.commit()), rdf.quads(before))

    def test_offline_contexts_paths_and_named_graphs(self) -> None:
        doc = '{"@context":"terms/context","@id":"g","@graph":[{"@id":"a","label":"Ann","score":2}]}'
        quads = [
            rdf.Quad(EX + "a", "urn:name", '"Ann"', EX + "g"),
            rdf.Quad(EX + "a", "urn:score", f'"2"^^<{rdf.XSD}integer>', EX + "g"),
        ]
        self.assertEqual(rdf.parse_dataset(doc, "json-ld", base=EX, contexts=CONTEXTS), quads)
        s = rdf.parse(doc.encode(), "APPLICATION/LD+JSON", contexts=CONTEXTS, base=EX, message="api")
        self.assertEqual((s.message, rdf.graphs(s)), ("api", [EX + "g"]))
        self.assertEqual(sorted(rdf.quads(s)), quads)
        self.assertEqual(
            rdf.canonicalize(doc, "JSONLD", base=EX, contexts=CONTEXTS),
            f'<{EX}a> <urn:name> "Ann" <{EX}g> .\n<{EX}a> <urn:score> "2"^^<{rdf.XSD}integer> <{EX}g> .\n',
        )
        path = (
            Path(__file__).resolve().parents[2]
            / "crates/chronograph-core/tests/data/w3c-jsonld/json-ld-api/toRdf/0001-in.jsonld"
        )
        expected = path.with_name("0001-out.nq").read_text(encoding="utf8")
        self.assertEqual(rdf.serialize(rdf.parse(path), "nq"), expected)
        with self.assertRaisesRegex(cg.RdfSyntaxError, REMOTE):
            rdf.parse(doc, "jsonld", base=EX)
        with self.assertRaisesRegex(cg.RdfSyntaxError, EX + "terms/base"):
            rdf.parse(doc, "jsonld", base=EX, contexts={REMOTE: CONTEXTS[REMOTE]})

    def test_versions_and_atomic_failure(self) -> None:
        doc = '{"@id":"urn:a","label":"Ann","score":1}'
        s = rdf.parse(doc, "jsonld", expand_context=REMOTE, contexts=CONTEXTS)
        work = s.branch()
        rdf.load_into(work, doc.replace("1", "2"), "jsonld", expand_context=REMOTE, contexts=CONTEXTS)
        changed = work.commit("changed")
        self.assertEqual(cg.diff(s, changed).removed_nodes, [rdf.literal(1)])
        self.assertEqual(cg.diff(s, changed).added_nodes, [rdf.literal(2)])
        for _ in range(2):
            rdf.append_into(work, '{"label":"Ben"}', "jsonld", expand_context=[{"label": "urn:name"}])
        for method in (rdf.load_into, rdf.append_into):
            with self.assertRaisesRegex(cg.RdfSyntaxError, "invalid @id value"):
                method(work, '[{"urn:p":"x"},{"@id":123}]', "jsonld")
            with self.assertRaisesRegex(cg.RdfSyntaxError, "cyclic IRI mapping"):
                method(work, doc, "jsonld", expand_context={"a": "b", "b": "a"})
            with cg.cancellation() as token:
                token.cancel()
                with self.assertRaises(cg.ComputationCancelledError):
                    method(work, doc, "jsonld", contexts=CONTEXTS, expand_context=REMOTE)
        combined = work.commit()
        labels = [q.subject for q in rdf.triples(combined) if q.object == '"Ben"']
        self.assertEqual((len(set(labels)), len(rdf.triples(combined))), (2, 4))

    def test_writer_options_and_direction(self) -> None:
        s = rdf.parse('<urn:s> a <urn:C>; <urn:p> 1, true, "01"^^<urn:code> .', "ttl")
        ordinary = json.loads(rdf.serialize(s, "jsonld"))[0]
        self.assertEqual(ordinary["@type"], ["urn:C"])
        self.assertIn({"@value": "1", "@type": rdf.XSD + "integer"}, ordinary["urn:p"])
        output = rdf.serialize(s, "json-ld", use_native_types=True, use_rdf_type=True)
        node = json.loads(output)[0]
        self.assertEqual(node[rdf.RDF + "type"], [{"@id": "urn:C"}])
        self.assertCountEqual(
            [json.dumps(v, sort_keys=True) for v in node["urn:p"]],
            ['{"@value": 1}', '{"@value": true}', '{"@type": "urn:code", "@value": "01"}'],
        )
        doc = '{"@id":"urn:s","urn:p":{"@value":"a","@language":"en","@direction":"rtl"}}'
        modes: tuple[rdf.RdfDirection, ...] = ("i18n-datatype", "compound-literal")
        for direction in modes:
            s = rdf.parse(doc, "jsonld", rdf_direction=direction)
            node = json.loads(rdf.serialize(s, "jsonld", rdf_direction=direction))[0]
            self.assertEqual(node["urn:p"], [json.loads(doc)["urn:p"]])
            if direction == "i18n-datatype":
                self.assertEqual(rdf.triples(s)[0].object, '"a"^^<https://www.w3.org/ns/i18n#en_rtl>')
            else:
                self.assertEqual(len(rdf.triples(s)), 4)

    def test_write_with_context(self) -> None:
        s = rdf.parse('<urn:s> <urn:name> "Ann" .', "nt")
        terms = {"label": "urn:name"}
        for context in (terms, json.dumps(terms), {"@context": terms}, REMOTE):
            with self.subTest(context=context):
                text = rdf.serialize(s, "jsonld", context=context, contexts=CONTEXTS)
                self.assertEqual(
                    json.loads(text),
                    {"@context": REMOTE if context == REMOTE else terms, "@id": "urn:s", "label": "Ann"},
                )
                self.assertEqual(rdf.parse_dataset(text, "jsonld", contexts=CONTEXTS), rdf.quads(s))
        text = rdf.serialize(s, "jsonld", context=[terms], compact_arrays=False)
        self.assertEqual(json.loads(text)["@graph"], [{"@id": "urn:s", "label": ["Ann"]}])
        with self.assertRaisesRegex(cg.RdfSyntaxError, REMOTE):
            rdf.serialize(s, "jsonld", context=REMOTE)
        with cg.cancellation() as token:
            token.cancel()
            with self.assertRaises(cg.ComputationCancelledError):
                rdf.serialize(s, "jsonld", context=terms)

    def test_compaction_of_mixed_datasets(self) -> None:
        context = {
            "@vocab": EX,
            "label": {"@container": "@language"},
            "link": {"@type": "@id"},
            "value": {"@type": "urn:code"},
        }
        objects = ['"plain"', '"chat"@fr', '"01"^^<urn:code>', "<urn:a>", "_:b"]
        for seed in range(some(40)):
            rng = random.Random(seed)
            lines = []
            for _ in range(20):
                subject = rng.choice(["<urn:a>", "<urn:b>", "_:b"])
                predicate = rng.choice(["label", "link", "value", "other"])
                graph = rng.choice(["", "<urn:g>", "_:g"])
                lines.append(f"{subject} <{EX}{predicate}> {rng.choice(objects)} {graph} .\n")
            with self.subTest(seed=seed):
                original = rdf.parse("".join(lines), "nq")
                compact = rdf.serialize(original, "jsonld", context=context)
                self.assertEqual(rdf.canonicalize(compact, "jsonld", dropped="error"), rdf.canonicalize(original))
                rng.shuffle(lines)
                reordered = rdf.parse("".join(lines), "nq")
                self.assertEqual(rdf.serialize(reordered, "jsonld", context=context), compact)

    def test_bad_options_and_syntax(self) -> None:
        doc = '\ufeff{"🍏": 1,\r\n "x": ]}'
        with self.assertRaises(cg.RdfSyntaxError) as raised:
            rdf.parse(doc, "jsonld")
        e = raised.exception
        self.assertEqual((e.line, e.column, e.offset), (2, 7, doc.encode().index(b"]")))
        with self.assertRaisesRegex(cg.RdfSyntaxError, "duplicate key"):
            rdf.parse(r'{"urn:p":1,"urn:\u0070":2}', "jsonld")
        bad: Any = 3
        for contexts in (bad, {REMOTE: bad}, {bad: "{}"}):
            with self.assertRaises(TypeError):
                rdf.parse("{}", "jsonld", contexts=contexts)
        with self.assertRaisesRegex(cg.InvalidValueError, "JSON-LD"):
            rdf.parse("", "trig", contexts=CONTEXTS)
        unknown: Any = "wrong"
        with self.assertRaisesRegex(cg.InvalidValueError, "rdf_direction"):
            rdf.parse("{}", "jsonld", rdf_direction=unknown)
        s = rdf.parse("", "nt")
        with self.assertRaises(TypeError):
            rdf.serialize(s, "jsonld", use_rdf_type=bad)
        with self.assertRaises(TypeError):
            rdf.serialize(s, "jsonld", context=bad)
        with self.assertRaises(TypeError):
            rdf.serialize(s, "jsonld", context={}, compact_arrays=bad)
        with self.assertRaisesRegex(cg.InvalidValueError, "JSON-LD"):
            rdf.serialize(s, "ttl", context={})
        with self.assertRaisesRegex(cg.InvalidValueError, "JSON-LD"):
            rdf.serialize(s, "ttl", use_native_types=True)
        with self.assertRaisesRegex(cg.InvalidValueError, "JSON-LD"):
            rdf.canonicalize(s, contexts=CONTEXTS)
        for term in ('"hello"@en--ltr', "<<( <urn:s> <urn:p> <urn:o> )>>"):
            with self.assertRaisesRegex(cg.InvalidValueError, "JSON-LD 1.1"):
                rdf.serialize(rdf.parse(f"<urn:x> <urn:y> {term} .", "nt"), "jsonld")

    def test_context_objects_are_bounded_before_encoding(self) -> None:
        context: dict[str, object] = {}
        context["cycle"] = context
        with self.assertRaisesRegex(cg.InvalidValueError, "nesting"):
            rdf.parse("{}", "jsonld", expand_context=context)
        tree: list[object] = ["x" * 8192]
        for _ in range(30):
            tree = [tree, tree]
        with self.assertRaisesRegex(cg.LimitExceededError, "context conversion"):
            rdf.parse("{}", "jsonld", expand_context=tree)


@unittest.skipIf(rdflib is None, "rdflib is not installed")
class AgainstRdflib(unittest.TestCase):
    def test_compact_input_and_each_others_writing(self) -> None:
        # rdflib uses native numbers even with use_native_types=False; only
        # canonical integers and booleans here, not doubles or padded numerals.
        context = {
            "@vocab": EX,
            "link": {"@type": "@id"},
            "tags": {"@container": "@list"},
            "name": {"@language": "en"},
        }
        with warnings.catch_warnings():
            warnings.filterwarnings("ignore", "ConjunctiveGraph is deprecated", DeprecationWarning)
            for seed in range(some(80)):
                rng = random.Random(seed)
                ids = [EX + str(i) for i in range(4)] + ["_:b", "_:abc"]
                nodes = [
                    {
                        "@id": node,
                        "@type": "Item",
                        "name": rng.choice(['x"y', "naïve", "東京", "A\nB"]),
                        "link": rng.sample(ids, 2),
                        "tags": rng.sample(["one", "two", "三", "😃"], rng.randrange(4)),
                        "count": rng.randint(-10000, 10000),
                        "active": bool(rng.getrandbits(1)),
                    }
                    for node in rng.sample(ids, rng.randrange(1, 7))
                ]
                document = json.dumps({"@context": context, "@graph": nodes})
                expected = rdflib.Graph().parse(data=document, format="json-ld")
                snapshot = rdf.parse(document, "jsonld")
                with self.subTest(seed=seed):
                    self.assertTrue(rdflib.compare.isomorphic(expected, rdf.to_rdflib(snapshot)))
                    written = rdf.serialize(snapshot, "jsonld")
                    read_back = rdflib.Graph().parse(data=written, format="json-ld")
                    self.assertTrue(rdflib.compare.isomorphic(expected, read_back))
                    compact = rdf.serialize(snapshot, "jsonld", context=context, compact_arrays=bool(seed % 2))
                    self.assertEqual(rdf.canonicalize(compact, "jsonld"), rdf.canonicalize(snapshot))
                    read_back = rdflib.Graph().parse(data=compact, format="json-ld")
                    self.assertTrue(rdflib.compare.isomorphic(expected, read_back))
                    # Its writer starts at IRIs and unreferenced blanks. Give it an
                    # entry point even into disconnected cycles of blank subjects.
                    for subject in list(expected.subjects(rdflib.RDF.type, rdflib.URIRef(EX + "Item"))):
                        if isinstance(subject, rdflib.BNode):
                            expected.add((rdflib.URIRef(EX + "index"), rdflib.URIRef(EX + "entry"), subject))
                    imported = rdf.parse(expected.serialize(format="json-ld"), "jsonld")
                    self.assertTrue(rdflib.compare.isomorphic(expected, rdf.to_rdflib(imported)))
