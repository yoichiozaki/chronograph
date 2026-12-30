"""Black-box tests of SHACL validation (``chronograph.shacl``) in the installed package.

pyshacl is the independent oracle: random data graphs validated against shapes that use every
SHACL Core component must give the same multiset of results (focus node, path, value, source
shape, component, severity) and the same ``conforms``, and the change feed between two of them the
difference of pyshacl's reports. For SHACL-SPARQL, where pyshacl reports equal solutions once and
some results without their value, the sets are compared. Random version histories check that a
validator moved with ``at`` (both policies, from the root and from the previous version) always
equals a fresh validation, and that the feed between any two versions is the difference of their
results. A validator of a reasoner's entailments is compared with pyshacl on owlrl's closure, and
with a validation of the snapshot that has the entailments written down.
"""

from __future__ import annotations

import collections
import copy
import json
import logging
import pathlib
import random
import tempfile
import threading
import unittest
import unittest.mock
from collections.abc import Iterable
from typing import Any, cast

import chronograph as cg
from _cases import ONE_IN, some
from chronograph import ontology, rdf, shacl, sparql

try:
    import pyshacl
    import rdflib
    import rdflib.collection
except ImportError:  # pragma: no cover - requirements-test.txt installs both
    pyshacl = None  # type: ignore[assignment]
    rdflib = None  # type: ignore[assignment]

EX = "http://example.org/"
RDF_TYPE = rdf.RDF + "type"
PREFIXES = """
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
"""

# Every shape that can be a source of results has an IRI, so that results compare across
# implementations. Property pairs compare literals only: pyshacl orders IRIs by their text,
# while SHACL compares with SPARQL's operators, for which two IRIs are incomparable.
SHAPES = (
    PREFIXES
    + r"""
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property ex:Name , ex:Age , ex:Knows , ex:KnowsName , ex:Known , ex:Ancestors , ex:Label ,
    ex:Span , ex:Likes , ex:Nick , ex:Email , ex:Friends , ex:Reach , ex:Works , ex:Works2 ,
    ex:Tag ;
  sh:or ( [ sh:path ex:email ; sh:minCount 1 ] [ sh:path ex:nick ; sh:minCount 1 ] ) ;
  sh:xone ( [ sh:class ex:Student ] [ sh:path ex:age ; sh:minCount 1 ] ) ;
  sh:not [ sh:class ex:Company ] .
ex:Name sh:path ex:name ; sh:minCount 1 ; sh:maxCount 1 ; sh:datatype xsd:string ;
  sh:pattern "^[A-Z][a-z]+$" ; sh:minLength 2 .
ex:Age sh:path ex:age ; sh:datatype xsd:integer ; sh:minInclusive 0 ; sh:maxExclusive 150 .
ex:Knows sh:path ex:knows ; sh:class ex:Person ; sh:nodeKind sh:IRI .
ex:KnowsName sh:path ( ex:knows ex:name ) ; sh:maxCount 2 ; sh:severity sh:Warning .
ex:Known sh:path [ sh:inversePath ex:knows ] ; sh:maxCount 2 .
ex:Ancestors sh:path [ sh:oneOrMorePath ex:parent ] ; sh:disjoint ex:knows .
ex:Label sh:path ex:label ; sh:languageIn ( "en" ) ; sh:uniqueLang true .
ex:Span sh:path ex:start ; sh:lessThan ex:end ; sh:lessThanOrEquals ex:end .
ex:Likes sh:path ex:likes ; sh:equals ex:friend .
ex:Nick sh:path [ sh:alternativePath ( ex:nick ex:name ) ] ; sh:maxLength 5 ; sh:pattern "^b" ;
  sh:flags "i" .
ex:Email sh:path ex:email ; sh:pattern "^[a-z]+@[a-z]+\\.org$" ; sh:nodeKind sh:Literal .
ex:Friends sh:path ex:friend ; sh:node ex:Named .
ex:Reach sh:path [ sh:zeroOrMorePath ex:knows ] ; sh:class ex:Person ; sh:severity sh:Info .
ex:Works sh:path ex:worksFor ; sh:qualifiedValueShape [ sh:class ex:Company ] ;
  sh:qualifiedMinCount 1 ; sh:qualifiedValueShapesDisjoint true .
ex:Works2 sh:path ex:worksFor ; sh:qualifiedValueShape [ sh:class ex:Thing ] ;
  sh:qualifiedMaxCount 1 ; sh:qualifiedValueShapesDisjoint true .
ex:Tag sh:path ex:tag ; sh:in ( "a" "b" ex:x ) ; sh:languageIn ( "en" "fr" ) .
ex:Named a sh:NodeShape ; sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:datatype xsd:string ] .
ex:CompanyShape a sh:NodeShape ; sh:targetSubjectsOf ex:employs ; sh:closed true ;
  sh:ignoredProperties ( rdf:type ) ; sh:property ex:Employs , ex:CLabel .
ex:Employs sh:path ex:employs ; sh:class ex:Person ; sh:minLength 20 .
ex:CLabel sh:path ex:label ; sh:hasValue "ACME" .
ex:EmployeeShape a sh:NodeShape ; sh:targetObjectsOf ex:employs ; sh:property ex:EAge .
ex:EAge sh:path ex:age ; sh:minCount 1 ; sh:datatype xsd:integer ; sh:maxInclusive 99 ;
  sh:minExclusive 17 .
ex:Student a rdfs:Class , sh:NodeShape ; sh:property ex:School .
ex:School sh:path ex:school ; sh:minCount 1 .
ex:TagShape a sh:NodeShape ; sh:targetNode ex:p0 , "lit" ; sh:property ex:TagNode ;
  sh:and ( [ sh:nodeKind sh:BlankNodeOrIRI ] [ sh:not [ sh:datatype xsd:string ] ] ) .
ex:TagNode sh:path ex:tag ; sh:hasValue "a" ; sh:uniqueLang true .
ex:Off a sh:NodeShape ; sh:targetClass ex:Person ; sh:deactivated true ;
  sh:property [ sh:path ex:name ; sh:maxCount 0 ] .
"""
)

# Constraints and components that are SPARQL queries, over the same data.
SPARQL_SHAPES = (
    PREFIXES
    + r"""
ex:voc sh:declare [ sh:prefix "ex" ; sh:namespace "http://example.org/"^^xsd:anyURI ] .
ex:Query sh:prefixes ex:voc .

ex:People a sh:NodeShape ; sh:targetClass ex:Person ; sh:sparql ex:SameName , ex:NoEmail , ex:Popular ,
    ex:Likes , ex:Late , ex:OwnAncestor , ex:Minor , ex:Unknown ;
  ex:mustHave ex:name ; sh:property ex:English , ex:NamesOfOthers , ex:Lengths , ex:Known , ex:Colleague .
ex:SameName sh:prefixes ex:voc ; sh:message "{?value} is also the name of {?other}" ; sh:select '''
    SELECT DISTINCT $this (ex:name AS ?path) ?value ?other
    WHERE { $this ex:name ?value . ?other ex:name ?value . FILTER(?other != $this) }''' .
ex:NoEmail sh:prefixes ex:voc ; sh:select '''
    SELECT $this WHERE { $this a ex:Person . OPTIONAL { $this ex:email ?mail } FILTER(!BOUND(?mail)) }''' .
ex:Popular sh:prefixes ex:voc ; sh:select '''
    SELECT $this (COUNT(?x) AS ?value) WHERE { ?x ex:knows $this } GROUP BY $this HAVING(COUNT(?x) > 1)''' .
ex:Likes sh:prefixes ex:voc ; sh:select '''
    SELECT DISTINCT $this ?value
    WHERE { { $this ex:likes ?value } UNION { ?value ex:likes $this }
      FILTER NOT EXISTS { $this ex:friend ?value } }''' .
ex:Late sh:prefixes ex:voc ; sh:select '''
    SELECT $this ?value WHERE { { SELECT $this (MAX(?n) AS ?value) { $this ex:start|ex:end ?n } GROUP BY $this }
      FILTER(?value > 1) }''' .
ex:OwnAncestor sh:prefixes ex:voc ; sh:select "SELECT $this WHERE { $this ex:parent+ $this }" .
ex:Minor sh:prefixes ex:voc ; sh:select '''
    SELECT $this ?value WHERE { $this ex:age ?age . BIND(IF(?age < 18, "minor", "adult") AS ?value)
      FILTER(?value = "minor") }''' .
ex:Unknown sh:prefixes ex:voc ; sh:deactivated true ; sh:select "SELECT $this WHERE { $this ?p ?o }" .

ex:English sh:path ex:label ; ex:lang "en" ; sh:severity sh:Warning .
ex:NamesOfOthers sh:path ( ex:knows ex:name ) ; sh:sparql [ sh:prefixes ex:voc ; sh:select '''
    SELECT DISTINCT $this ?value
    WHERE { $this $PATH ?value . FILTER NOT EXISTS { $this ex:friend/ex:name ?value } }''' ] .
ex:Lengths sh:path ex:name ; ex:shortest 3 ; ex:longest 5 .
ex:Known sh:path [ sh:inversePath ex:knows ] ; ex:shortest 22 .
ex:Colleague sh:path ex:friend ; sh:node ex:Works .
ex:Works a sh:NodeShape ; sh:sparql [ sh:prefixes ex:voc ;
    sh:select "SELECT $this WHERE { FILTER NOT EXISTS { $this ex:worksFor ?company } }" ] .
ex:Tagged a sh:NodeShape ; sh:targetNode ex:p0 , "lit" , ex:absent ; ex:shortest 20 ; ex:mustHave ex:tag ;
  sh:not ex:Works .

ex:Lang a sh:ConstraintComponent ; sh:parameter [ sh:path ex:lang ; sh:datatype xsd:string ; sh:minLength 2 ] ;
  sh:propertyValidator [ a sh:SPARQLSelectValidator ; sh:select '''
    SELECT DISTINCT $this ?value
    WHERE { $this $PATH ?value . FILTER(!isLiteral(?value) || !langMatches(lang(?value), $lang)) }''' ] .
ex:Length a sh:ConstraintComponent ;
  sh:parameter [ sh:path ex:shortest ; sh:datatype xsd:integer ] , [ sh:path ex:longest ; sh:optional true ] ;
  sh:validator [ a sh:SPARQLAskValidator ; sh:ask '''
    ASK { FILTER(!isBlank($value) && STRLEN(STR($value)) >= $shortest
                 && (!BOUND($longest) || STRLEN(STR($value)) <= $longest)) }''' ] .
ex:Must a sh:ConstraintComponent ; sh:parameter [ sh:path ex:mustHave ; sh:nodeKind sh:IRI ] ;
  sh:nodeValidator [ a sh:SPARQLSelectValidator ;
    sh:select "SELECT $this ($mustHave AS ?path) WHERE { FILTER NOT EXISTS { $this $mustHave ?o } }" ] .
"""
)

INTEGER = "<http://www.w3.org/2001/XMLSchema#integer>"

# Shapes graphs that are well-formed or not, one named graph each (the Rust tests compare them with
# the W3C's shapes graph for shapes graphs).
SYNTAX_CASES = pathlib.Path(__file__).resolve().parents[2] / "crates/chronograph-core/tests/data/shapes_graphs.trig"
# Those that pyshacl accepts although they break a rule.
PYSHACL_ACCEPTS = {
    "beyond/not-node",  # a literal is no shape
    "beyond/and-members-node",
    "beyond/node-node-literal",
    "beyond/flags-unknown",  # not a flag of SPARQL's REGEX
    "beyond/flags-unknown-without-pattern",
    "beyond/NodeShape-path-maxCount-subclass",  # an instance of a subclass of sh:NodeShape
    "beyond/path-non-recursive-in-a-list",
    # It looks at a constraint component when a shape uses it, at a query when it runs it, and there
    # only for the restrictions of appendix A, by regular expressions.
    "beyond/ConstraintComponent",
    "beyond/SPARQLConstraint-deactivated-and-ill-formed",
    "beyond/SPARQLConstraint-deactivated-maxCount",
    "beyond/SPARQLConstraint-select-datatype",
    "beyond/SPARQLSelectValidator-PATH-position",
    "beyond/SPARQLSelectValidator-select-count",
    "beyond/ask-count",
    "beyond/ask-datatype",
    "beyond/ask-sparql",
    "beyond/labelTemplate-datatype",
    "beyond/nodeValidator-class",
    "beyond/parameter-name-VARNAME",
    "beyond/parameter-name-not-in",
    "beyond/parameter-name-unique",
    "beyond/pre-binding-limitations-parameter",
    "beyond/pre-binding-limitations-value",
    "beyond/propertyValidator-class",
    "beyond/validator-class",
    "beyond/PATH-position-filter",
    "beyond/PATH-position-object",
    "beyond/pre-binding-deterministic",
    "beyond/prefix-datatype",
    "beyond/prefixes-duplicates",
    "beyond/prefixes-nodeKind",
    "beyond/select-query-this",
    "beyond/select-query-this-star",
    "beyond/select-query-valid-ask",
    "beyond/select-query-valid-from",
}
# Those that pyshacl rejects although they are well-formed.
PYSHACL_REJECTS = {
    "well-formed/PATH-position",  # ?PATHS is another variable
    "well-formed/components",  # a component without a validator is ignored
    "well-formed/pre-binding-limitations",  # MINUS, VALUES and SERVICE in a string
    "well-formed/pre-binding-limitations-shapesGraph",  # pyshacl has no $shapesGraph
    "well-formed/sparql-constraints",  # the empty prefix
}


def random_triples(rnd: random.Random) -> list[str]:
    """N-Triples lines of a random data graph over six people and two companies."""
    people = [f"{EX}p{i}" for i in range(6)]
    companies = [f"{EX}c0", f"{EX}c1"]
    lines: list[str] = []

    def add(s: str, p: str, o: str) -> None:
        lines.append(f"<{s}> <{EX}{p}> {o} .")

    for s in people + companies:
        for t in ("Person", "Student", "Company", "Thing"):
            if rnd.random() < 0.3:
                lines.append(f"<{s}> <{RDF_TYPE}> <{EX}{t}> .")
    if rnd.random() < 0.5:
        lines.append(f"<{EX}Student> <{rdf.RDFS}subClassOf> <{EX}Person> .")
    if rnd.random() < 0.5:
        lines.append(f"<{EX}Company> <{rdf.RDFS}subClassOf> <{EX}Thing> .")
    for p in people:
        for n in rnd.sample(['"Ann"', '"bob"', '"Bo"', '"Dorothea"', '"b"@en', '"C"'], rnd.randrange(3)):
            add(p, "name", n)
        for n in rnd.sample(['"Bill"', '"x"', '"BOB"'], rnd.randrange(2)):
            add(p, "nick", n)
        for e in rnd.sample(['"ann@ex.org"', '"Bad@ex.org"', '"a@b.com"', f"<{EX}mail>"], rnd.randrange(2)):
            add(p, "email", e)
        for q in rnd.sample(people, rnd.randrange(3)):
            add(p, "friend", f"<{q}>")
        for q in rnd.sample(people[:3], rnd.randrange(3)):
            add(p, "likes", f"<{q}>")
        for q in rnd.sample([*people, '"someone"'], rnd.randrange(4)):
            add(p, "knows", q if q.startswith('"') else f"<{q}>")
        for q in rnd.sample(people, rnd.randrange(2)):
            if q != p:
                add(p, "parent", f"<{q}>")
        for c in rnd.sample(companies, rnd.randrange(3)):
            add(p, "worksFor", f"<{c}>")
        for t in rnd.sample(['"a"', '"b"', '"c"@en', '"a"@fr', f"<{EX}x>", '"d"@en'], rnd.randrange(3)):
            add(p, "tag", t)
        for lab in rnd.sample(['"hi"@en', '"ho"@en', '"salut"@fr', '"plain"'], rnd.randrange(3)):
            add(p, "label", lab)
        for k in ("start", "end"):
            if rnd.random() < 0.5:
                add(p, k, f'"{rnd.choice(["1", "5"])}"^^{INTEGER}')
        if rnd.random() < 0.6:
            add(p, "age", f'"{rnd.choice(["30", "17", "99", "100", "-1", "200", "x"])}"^^{INTEGER}')
        if rnd.random() < 0.3:
            add(p, "school", f"<{EX}s>")
    for c in companies:
        for q in rnd.sample(people, rnd.randrange(3)):
            add(c, "employs", f"<{q}>")
        if rnd.random() < 0.7:
            add(c, "label", rnd.choice(['"ACME"', '"Other"']))
        if rnd.random() < 0.3:
            add(c, "founded", '"1999"')
    return lines


def axiom(s: str, p: str, o: str) -> str:
    return f"<{EX}{s}> <{p}> <{o if ':' in o else EX + o}> ."


# Axioms by which the triples of random_triples entail more types and more triples, some under
# OWL 2 RL only.
AXIOMS = [
    axiom("Student", rdf.RDFS + "subClassOf", "Person"),
    axiom("worksFor", rdf.RDFS + "domain", "Person"),
    axiom("worksFor", rdf.RDFS + "range", "Company"),
    axiom("knows", rdf.RDFS + "range", "Person"),  # also of a literal, which is no focus node
    axiom("friend", rdf.RDFS + "subPropertyOf", "knows"),
    axiom("nick", rdf.RDFS + "subPropertyOf", "label"),
    axiom("Human", rdf.OWL + "equivalentClass", "Person"),
    axiom("p1", RDF_TYPE, "Human"),
    axiom("employs", rdf.OWL + "inverseOf", "worksFor"),
    axiom("parent", RDF_TYPE, rdf.OWL + "TransitiveProperty"),
    axiom("friend", RDF_TYPE, rdf.OWL + "SymmetricProperty"),
]
PROFILES: tuple[ontology.Profile, ...] = ("rdfs", "owl-rl")

Row = tuple[str, str | None, str | None, str, str, str]


def rows_of(results: Iterable[shacl.ValidationResult]) -> collections.Counter[Row]:
    return collections.Counter(
        (r.focus_node, r.path, r.value, r.source_shape, r.constraint_component, r.severity) for r in results
    )


def ours(v: shacl.Validator) -> collections.Counter[Row]:
    return rows_of(v.results)


def assert_fresh(case: unittest.TestCase, v: shacl.Validator, what: str) -> None:
    fresh = shacl.validator(v.snapshot, v.shapes, policy=v.policy, graph=v.graph)
    case.assertEqual(v.results, fresh.results, f"{what}: {v.stats}")
    case.assertEqual(v.focus_node_count, fresh.focus_node_count, what)
    case.assertEqual(v.focus_node_counts, fresh.focus_node_counts, what)
    case.assertEqual(sum(v.focus_node_counts.values()), v.focus_node_count, what)
    case.assertEqual(v.severity_counts, fresh.severity_counts, what)
    case.assertEqual(v.severity_counts, collections.Counter(r.severity for r in v.results), what)
    case.assertEqual(v.conforms, fresh.conforms, what)


def assert_changes(case: unittest.TestCase, old: shacl.Validator, new: shacl.Validator) -> shacl.ValidationChanges:
    """The feed is the multiset difference of the results, in their order."""
    changes = old.changes(new)
    before, after = collections.Counter(old.results), collections.Counter(new.results)
    case.assertEqual(changes.version_id, new.version_id)
    for listed, rest, order in ((changes.added, after - before, new), (changes.removed, before - after, old)):
        case.assertEqual(collections.Counter(listed), rest)
        case.assertEqual(sorted(listed, key=order.results.index), list(listed))
    return changes


class ShaclApiTests(unittest.TestCase):
    def setUp(self) -> None:
        self.shapes = shacl.Shapes(
            PREFIXES
            + """
            ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
              sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:pattern "^[A-Z]" ;
                            sh:message "needs a capitalized name"@en ] ;
              sh:property [ sh:path [ sh:inversePath ex:knows ] ; sh:maxCount 1 ;
                            sh:severity sh:Warning ] ."""
        )

    def test_validation_results_report_and_updates(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        rdf.load_into(g, PREFIXES + 'ex:a a ex:Person ; ex:name "ann" . ex:b ex:knows ex:a .', "turtle")
        v1 = shacl.validator(g.commit("v1"), self.shapes, policy="dynamic")
        self.assertFalse(v1.conforms)
        self.assertEqual(v1.mode, "build")
        self.assertEqual(v1.focus_node_count, 1)
        self.assertEqual(v1.result_count, 1)
        (r,) = v1.results
        self.assertIsInstance(r, shacl.ValidationResult)
        self.assertEqual(r.focus_node, EX + "a")
        self.assertEqual(r.path, EX + "name")
        self.assertEqual(r.value, '"ann"')
        self.assertEqual(r.constraint_component, shacl.SH + "PatternConstraintComponent")
        self.assertEqual(r.severity, shacl.VIOLATION)
        self.assertEqual(r.messages, ('"needs a capitalized name"@en',))
        self.assertTrue(r.source_shape.startswith("_:"))
        self.assertEqual(v1.results_for(EX + "a"), [r])
        self.assertEqual(v1.results_for(EX + "b"), [])
        # The report as RDF: one result with its path and message.
        report = v1.report()
        turtle = rdf.serialize(report, "turtle", prefixes={"ex": EX, "sh": shacl.SH})
        self.assertIn("sh:ValidationReport", turtle)
        self.assertIn("sh:PatternConstraintComponent", turtle)
        self.assertEqual(len([t for t in rdf.triples(report) if t.predicate == shacl.SH + "result"]), 1)
        # A second person who knows the first one: a warning through the inverse path.
        rdf.load_into(
            g,
            PREFIXES + 'ex:a a ex:Person ; ex:name "Ann" . ex:b ex:knows ex:a . ex:c ex:knows ex:a .',
            "turtle",
        )
        v2 = v1.at(g.commit("v2"))
        self.assertEqual(v2.mode, "incremental")
        self.assertEqual(
            [(x.constraint_component, x.path, x.severity) for x in v2.results],
            [(shacl.SH + "MaxCountConstraintComponent", f"^<{EX}knows>", shacl.WARNING)],
        )
        stats = v2.stats
        self.assertEqual(stats["mode"], "incremental")
        self.assertEqual(stats["changed_triples"], 3)
        self.assertEqual(stats["affected_focus_nodes"], 1)
        self.assertEqual((stats["inserted_results"], stats["removed_results"]), (1, 1))
        self.assertEqual(
            set(stats),
            {
                "mode",
                "reason",
                "version_steps",
                "changed_triples",
                "affected_focus_nodes",
                "validated_focus_nodes",
                "inserted_results",
                "removed_results",
                "search_steps",
                "work",
                "copied_blocks",
            },
        )
        assert_fresh(self, v2, "v2")
        self.assertIn("Validator(", repr(v2))
        self.assertIs(copy.copy(v2), v2)
        self.assertIs(copy.deepcopy(v2), v2)
        # The violation is resolved, and the warning is new.
        changes = v1.changes(v2)
        self.assertEqual(changes, shacl.ValidationChanges(v2.version_id, tuple(v2.results), (r,)))
        self.assertEqual(v2.changes(v1), shacl.ValidationChanges(v1.version_id, (r,), tuple(v2.results)))
        self.assertEqual(v2.changes(v2), shacl.ValidationChanges(v2.version_id, (), ()))

    def test_counts_checks_and_explanations(self) -> None:
        shapes = shacl.Shapes(
            PREFIXES
            + """
            ex:S sh:targetClass ex:Person ; sh:property ex:Knows . ex:Typo sh:targetClass ex:Persn ; sh:class ex:C .
            ex:Knows sh:path ex:knows ; sh:node ex:Named ; sh:severity sh:Warning .
            ex:Named sh:property ex:Name . ex:Name sh:path ex:name ; sh:minCount 1 .
            ex:Off sh:deactivated true ; sh:targetNode ex:a ; sh:class ex:C ."""
        )
        data = rdf.parse(PREFIXES + "ex:a a ex:Person ; ex:knows ex:b , ex:c . ex:c ex:name 1 .", "turtle")
        v = shacl.validator(data, shapes)
        self.assertEqual(v.focus_node_counts, {EX + "S": 1, EX + "Typo": 0})
        self.assertEqual(v.severity_counts, {shacl.WARNING: 1})
        self.assertEqual(v.severity_counts[shacl.VIOLATION], 0)
        (r,) = v.results
        self.assertEqual((r.source_shape, r.value), (EX + "Knows", EX + "b"))
        missing = v.check(EX + "b", EX + "Named")
        self.assertIsInstance(missing, tuple)
        self.assertEqual([(x.focus_node, x.path, x.value) for x in missing], [(EX + "b", EX + "name", None)])
        self.assertEqual(v.explain(r), missing)
        self.assertEqual(v.explain(missing[0]), ())
        self.assertEqual(v.check(EX + "c", EX + "Named"), ())
        self.assertEqual(v.check(EX + "a", EX + "Off"), ())
        self.assertEqual(v.check('"text"', EX + "Typo")[0].value, '"text"')
        for node, shape in ((EX + "a", EX + "None"), (EX + "a", EX + "Person"), ("no term", EX + "Named")):
            with self.assertRaises(cg.InvalidValueError):
                v.check(node, shape)
        with self.assertRaises(cg.InvalidValueError):
            v.explain(r._replace(source_shape=EX + "None"))
        with self.assertRaisesRegex(TypeError, "ValidationResult"):
            v.explain(tuple(r))  # type: ignore[arg-type]
        for details, expected in ((False, 0), (True, 1)):
            triples = rdf.triples(v.report(details=details))
            self.assertEqual(sum(t.predicate == shacl.SH + "detail" for t in triples), expected)
            (formed,) = [t.object for t in triples if t.predicate == shacl.SH + "shapesGraphWellFormed"]
            self.assertEqual(rdf.term(formed).value, "true")

    def test_imports_equal_one_document_with_all_of_them(self) -> None:
        a = "<urn:a> owl:imports <urn:b>, <urn:c> . ex:A sh:targetClass ex:P ; sh:node ex:B , ex:C ; sh:property ex:D ."
        b = "<urn:b> owl:imports <urn:d> . ex:B sh:property [ sh:path ex:b ; sh:minCount 1 ] ."
        c = "<> owl:imports <urn:d> , <urn:a> . ex:C sh:property [ sh:path ex:c ; sh:minCount 1 ] ."
        d = "ex:D sh:path ex:d ; sh:minCount 1 ."
        prefixes = f"{PREFIXES} @prefix owl: <{rdf.OWL}> .\n"
        data = rdf.parse(PREFIXES + "ex:x a ex:P . ex:y a ex:P ; ex:b 1 . ex:z a ex:P ; ex:d 1 .", "turtle")
        whole = shacl.Shapes(prefixes + "".join(part[part.find("ex:") :] for part in (a, b, c, d)))
        self.assertEqual(whole.missing_imports, [])
        expected = ours(shacl.validator(data, whole))
        self.assertGreater(len(expected), 0)
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "d.nt"
            path.write_text(rdf.serialize(rdf.parse(prefixes + d, "turtle"), "ntriples"), encoding="utf-8")
            imports: dict[str, Any] = {
                "urn:b": rdf.parse(prefixes + b, "turtle"),
                "urn:c": (prefixes + c).encode(),
                "urn:d": path,
                "urn:unused": shacl.Shapes(""),
            }
            joined = shacl.Shapes(prefixes + a, imports=imports)
            from_snapshot = shacl.Shapes(rdf.parse(prefixes + a, "turtle"), imports=imports)
        # An import that brings its own along.
        own = shacl.Shapes(prefixes + b, imports={"urn:d": prefixes + d})
        with_own = shacl.Shapes(prefixes + a, imports={"urn:b": own, "urn:c": prefixes + c})
        for shapes in (joined, from_snapshot, with_own):
            self.assertEqual(shapes.missing_imports, [])
            self.assertEqual(shapes.targeted_shapes, whole.targeted_shapes)
            self.assertEqual(shapes.shape_count, whole.shape_count)
            self.assertEqual(ours(shacl.validator(data, shapes)), expected)
        self.assertEqual(shacl.Shapes(prefixes + b).missing_imports, ["urn:d"])
        with self.assertRaisesRegex(cg.InvalidValueError, r"imports that were not given: urn:b, urn:c"):
            shacl.Shapes(prefixes + a)
        # With a base the document is the graph that its imports import back, whatever it says of itself.
        listed = prefixes + "[] owl:imports <urn:b> . ex:A sh:targetNode ex:x ; sh:path (ex:b ex:c) ; sh:minCount 1 ."
        back = prefixes + "<urn:b> owl:imports <urn:a> ."
        for given in ({"urn:b": back}, {"urn:a": listed, "urn:b": back}):
            shapes = shacl.Shapes(listed, base="urn:a", imports=given)
            self.assertEqual((shapes.missing_imports, shapes.shape_count), ([], 1))
        with self.assertRaisesRegex(cg.InvalidValueError, "not an absolute IRI"):
            shacl.Shapes(prefixes + d, imports={"b": prefixes + b})
        with self.assertRaises(cg.RdfSyntaxError):
            shacl.Shapes(prefixes + d, imports={"urn:b": "ex:"})
        wrong: Any
        for wrong in ([("urn:b", b)], {1: b}, {"urn:b": 1}):
            with self.assertRaises(TypeError):
                shacl.Shapes(prefixes + d, imports=wrong)

    def test_query_limit_survives_moves_and_a_failed_update(self) -> None:
        shapes = shacl.Shapes(
            PREFIXES
            + f"""ex:S sh:targetSubjectsOf ex:p ;
                sh:sparql [ sh:select "SELECT $this ?value {{ $this <{EX}p> ?value }}" ] ."""
        )
        g = cg.Graph(directed=True, multigraph=True)
        start = g.commit()
        rdf.load_into(g, PREFIXES + "ex:a ex:p ex:x . ex:b ex:p ex:y .", "turtle")
        one_each = g.commit()
        rdf.load_into(g, PREFIXES + "ex:a ex:p ex:x, ex:z . ex:b ex:p ex:y .", "turtle")
        two = g.commit()
        for source in (start, ontology.reasoner(start)):
            with self.assertRaisesRegex(TypeError, "max_solutions"):
                shacl.validator(source, shapes, max_solutions=True)
            limited = shacl.validator(source, shapes, max_solutions=1)
            moved = copy.deepcopy(limited.with_policy("dynamic")).at(one_each)
            self.assertCountEqual([r.value for r in moved.results], [EX + "x", EX + "y"])
            with self.assertRaisesRegex(cg.LimitExceededError, EX + "S"):
                moved.at(two)
            self.assertEqual(moved.results, shacl.validator(one_each, shapes).results)
        self.assertEqual(shacl.validator(two, shapes).result_count, 3)
        with self.assertRaisesRegex(cg.LimitExceededError, EX + "S"):
            shacl.history(two, shapes, max_solutions=1)
        self.assertEqual(len(shacl.history(two, shapes, max_solutions=2).spans), 3)

    def test_queries_report_values_messages_and_failures(self) -> None:
        def shapes(select: str) -> str:
            return (
                PREFIXES
                + f"""ex:voc sh:declare [ sh:prefix "ex" ; sh:namespace "{EX}"^^xsd:anyURI ] .
                ex:S sh:targetSubjectsOf ex:p ; sh:sparql ex:Q .
                ex:Q sh:prefixes ex:voc ; sh:message "{{$this}} has {{?value}}"@en ; sh:select "{select}" ."""
            )

        g = cg.Graph(directed=True, multigraph=True)
        rdf.load_into(g, f"<{EX}a> <{EX}p> 1 , 2 .", "turtle")
        v = shacl.validator(
            g.commit(), shacl.Shapes(shapes("SELECT $this ?value { $this ex:p ?value FILTER(?value > 1) }"))
        )
        (r,) = v.results
        self.assertEqual(
            r,
            shacl.ValidationResult(
                focus_node=EX + "a",
                path=None,
                value=f'"2"^^{INTEGER}',
                source_shape=EX + "S",
                constraint_component=shacl.SH + "SPARQLConstraintComponent",
                severity=shacl.VIOLATION,
                messages=(f'"{EX}a has 2"@en',),
                source_constraint=EX + "Q",
            ),
        )
        report = [(p, o) for _, p, o in rdf.triples(v.report())]
        self.assertIn((shacl.SH + "sourceConstraint", EX + "Q"), report)
        failing = shacl.Shapes(shapes("SELECT $this (?value > 2 AS ?failure) { $this ex:p ?value }"))
        v = shacl.validator(v.snapshot, failing, policy="dynamic")
        self.assertEqual(v.result_count, 2)
        rdf.load_into(g, f"<{EX}a> <{EX}p> 1 , 2 , 3 .", "turtle")
        with self.assertRaisesRegex(
            cg.InvalidValueError, "the validation failed: for the focus node http://example.org/a"
        ):
            v.at(g.commit())
        # A nested shape has failed already when the query signals its failure, or not yet: the names of
        # the constraints do not matter.
        for name in ("a", "z"):
            nested = shacl.Shapes(
                PREFIXES
                + f"""ex:Gate sh:targetNode ex:a ; sh:not ex:Inner . ex:Inner sh:sparql _:{name} , _:fail .
                _:{name} sh:select "SELECT $this WHERE {{}}" .
                _:fail sh:select "SELECT $this ?failure {{ $this <{EX}bad> ?failure }}" ."""
            )
            v = shacl.validator(rdf.parse(f"<{EX}a> <{EX}bad> false .", "turtle"), nested, policy="dynamic")
            self.assertTrue(v.conforms)
            with self.assertRaisesRegex(cg.InvalidValueError, "the query of _:fail .* has true as its"):
                shacl.validator(rdf.parse(f"<{EX}a> <{EX}bad> true .", "turtle"), nested)
        for select, why in (
            ("SELECT $this { $this ex:p }", "is not valid"),
            ("SELECT $this { $this foo:p ?o }", "foo"),
            ("SELECT ?value { $this ex:p ?value }", r"does not select \$this"),
            ("SELECT $this { $this ex:p ?o MINUS { $this ex:q ?o } }", "MINUS"),
            ("SELECT $this { $this ex:p ?o FILTER(?o < NOW()) }", "NOW"),
        ):
            with self.subTest(select), self.assertRaisesRegex(cg.InvalidValueError, f"shape {EX}S.*{why}"):
                shacl.Shapes(shapes(select))

    def test_reports_keep_the_nodes_of_values_apart(self) -> None:
        # A value with a blank node of the data and one of the shapes graph. The label of the first one
        # begins with the last character that a label can have.
        node = rdf.blank("\U000effffg")
        term = rdf.triple_term(node, EX + "p", EX + "o")
        g = cg.Graph(directed=True, multigraph=True)
        g.add_nodes([node, term, EX + "T"])
        g.add_parallel_edge(node, EX + "T", 1, key=RDF_TYPE)
        g.add_parallel_edge(node, term, 1, key=EX + "has")
        data = g.commit()
        for shape, parameter in (("_:g", "_:n"), ("ex:Shape", "_:g"), ("_:g", "_:g")):
            shapes = shacl.Shapes(
                PREFIXES
                + f"""ex:Of a sh:ConstraintComponent ; sh:parameter [ sh:path ex:param ] ;
                    sh:nodeValidator [ a sh:SPARQLSelectValidator ; sh:select \'\'\'
                        SELECT $this ?value {{ $this <{EX}has> ?term
                            BIND(TRIPLE(SUBJECT(?term), <{EX}q>, $param) AS ?value) }}\'\'\' ] .
                {shape} a sh:NodeShape ; sh:targetClass ex:T ; ex:param {parameter} ."""
            )
            validator = shacl.validator(data, shapes)
            (result,) = validator.results
            self.assertEqual(result.focus_node, node)
            solutions = sparql.query(
                validator.report(),
                f"""PREFIX sh: <{shacl.SH}>
                SELECT (SUBJECT(?value) = ?focus AS ?subject_is_focus) (OBJECT(?value) = ?focus AS ?object_is_focus)
                       (OBJECT(?value) = ?shape AS ?object_is_shape) (?focus = ?shape AS ?one)
                {{ ?r sh:focusNode ?focus ; sh:value ?value ; sh:sourceShape ?shape }}""",
            )
            assert isinstance(solutions, sparql.Solutions)
            (row,) = solutions
            same = {name: rdf.value(value) for name, value in row.items()}
            expected = {"subject_is_focus": True, "object_is_shape": shape == parameter}
            self.assertEqual(same, {**expected, "object_is_focus": False, "one": False}, (shape, parameter))

    def test_policies_lineages_and_errors(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        rdf.load_into(g, PREFIXES + 'ex:a a ex:Person ; ex:name "Ann" .', "turtle")
        base = g.commit("base")
        v = shacl.validator(base, self.shapes)
        self.assertEqual(v.policy, "conservative")
        removed = base.branch()
        rdf.load_into(removed, PREFIXES + "ex:a a ex:Person .", "turtle")
        moved = v.at(removed.commit("removed"))
        self.assertEqual(moved.mode, "rebuild")
        reason = moved.stats["reason"]
        assert reason is not None
        self.assertIn("removed", reason)
        self.assertEqual(v.with_policy("dynamic").at(moved.snapshot).mode, "incremental")
        sibling = base.branch().commit("sibling")
        with self.assertRaises(cg.LineageError):
            moved.at(sibling)
        # Versions of one validation compare on any branch and under any policy.
        self.assertEqual(len(moved.changes(v.with_policy("dynamic").at(sibling)).removed), 1)
        with self.assertRaisesRegex(cg.IndexMismatchError, "different shapes"):
            moved.changes(shacl.validator(base, shacl.Shapes("")))
        with self.assertRaisesRegex(cg.IndexMismatchError, "different graphs"):
            moved.changes(shacl.validator(base, self.shapes, graph="urn:other"))
        with self.assertRaises(cg.LineageError):
            moved.changes(shacl.validator(rdf.parse("", "turtle"), self.shapes))
        with self.assertRaisesRegex(TypeError, "other must be a Validator, not Snapshot"):
            moved.changes(sibling)  # type: ignore[arg-type]
        with self.assertRaises(cg.LineageError):
            v.at(rdf.parse("<http://a> <http://b> <http://c> .", "ntriples"))
        with self.assertRaises(cg.GraphKindError):
            shacl.validator(cg.Graph().commit(""), self.shapes)
        with self.assertRaises(cg.InvalidValueError):
            shacl.validator(base, self.shapes, policy="eager")  # type: ignore[arg-type]
        # With or without a target, and beside a shape that has one.
        for target in ("", "ex:A sh:targetNode ex:x .", "ex:B sh:targetNode ex:x ; sh:nodeKind sh:IRI ."):
            for wrong, message in [
                ("ex:A sh:not ex:A .", "recursive through .*#not> .http://example.org/A -> "),
                ('ex:A sh:pattern "a{2" .', "shape http://example.org/A: invalid regular expression"),
                ('ex:A sh:path ex:p ; sh:minCount "wrong" .', "shape http://example.org/A: .* integer"),
            ]:
                with self.assertRaisesRegex(cg.InvalidValueError, message):
                    shacl.Shapes(PREFIXES + target + wrong)
        with self.assertRaises(cg.RdfSyntaxError):
            shacl.Shapes("ex:A sh:targetNode ex:x .")
        # Shapes from a snapshot, bytes or a path compile alike.
        text = PREFIXES + "ex:A sh:targetNode ex:x ; sh:nodeKind sh:IRI ."
        from_snapshot = shacl.Shapes(rdf.parse(text, "turtle"))
        self.assertEqual(from_snapshot.targeted_shapes, [EX + "A"])
        documents: list[dict[str, Any]] = [{"format": "turtle"}, {"base": EX}]
        for options in documents:
            with self.assertRaisesRegex(cg.InvalidValueError, "for documents, and a snapshot is given"):
                shacl.Shapes(rdf.parse(text, "turtle"), **options)
        self.assertEqual(shacl.Shapes(text.encode()).targeted_shapes, [EX + "A"])
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "shapes.ttl"
            path.write_text(text, encoding="utf-8")
            self.assertEqual(shacl.Shapes(path).shape_count, 1)
        self.assertEqual(repr(from_snapshot), "Shapes(shapes=1, targeted=1)")
        # A snapshot is accepted in place of compiled shapes.
        self.assertEqual(shacl.validator(base, rdf.parse(text, "turtle")).focus_node_count, 1)

    def test_shapes_read_utf16_rdfxml_like_rdf_parse(self) -> None:
        xml = (
            '<?xml version="1.0" encoding="UTF-16"?>'
            '<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" '
            f'xmlns:sh="{shacl.SH}"><sh:NodeShape rdf:about="{EX}S">'
            f'<sh:targetNode rdf:resource="{EX}a"/></sh:NodeShape></rdf:RDF>'
        )
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "shapes.owl"
            for encoding in ("utf-16-le", "utf-16-be"):
                data = ("\ufeff" + xml).encode(encoding)
                expected = shacl.Shapes(rdf.parse(data, "rdfxml")).targeted_shapes
                self.assertEqual(shacl.Shapes(data, "rdfxml").targeted_shapes, expected)
                path.write_bytes(data)
                self.assertEqual(shacl.Shapes(path).targeted_shapes, expected)
        formats = '"ntriples", "nquads", "turtle", "trig", "rdfxml" or "jsonld"'
        with self.assertRaisesRegex(cg.InvalidValueError, formats):
            shacl.Shapes(b"\xff", "nope")

    def test_shapes_in_json_ld_take_their_contexts_and_a_base(self) -> None:
        data = rdf.parse(
            '@prefix ex: <http://example.org/> . ex:a a ex:P ; ex:says "x"@ar--rtl . ex:b a ex:P ; ex:says "x"@ar .',
            "turtle",
        )
        body = {
            "@id": "http://example.org/S",
            "target": "http://example.org/P",
            "property": {"@id": "_:p", "path": "http://example.org/says", "value": {"@value": "x", "@language": "ar"}},
        }
        terms: dict[str, object] = {
            "@vocab": shacl.SH,
            "target": {"@id": "targetClass", "@type": "@id"},
            "path": {"@type": "@id"},
            "value": "hasValue",
        }
        named = json.dumps({"@context": "../shapes", **body})
        url, base = "http://example.org/shapes", "http://example.org/a/b"
        turtle = """@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://example.org/> .
            ex:S sh:targetClass ex:P ; sh:property _:p . _:p sh:path ex:says ; sh:hasValue "x"@ar ."""
        expected = shacl.validator(data, shacl.Shapes(turtle)).results
        self.assertEqual([r.focus_node for r in expected], ["http://example.org/a"])
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory, "shapes.jsonld")
            path.write_text(named, encoding="utf-8")
            for shapes in (
                shacl.Shapes(named, "jsonld", base=base, contexts={url: {"@context": terms}}),
                shacl.Shapes(path, base=base, contexts={url: json.dumps({"@context": terms})}),
                shacl.Shapes(json.dumps(body), "jsonld", expand_context=terms),
                shacl.Shapes(json.dumps(body), "jsonld", expand_context=url, contexts={url: {"@context": terms}}),
            ):
                self.assertEqual(shacl.validator(data, shapes).results, expected)
            with self.assertRaisesRegex(cg.RdfSyntaxError, "loading remote context failed"):
                shacl.Shapes(path, base=base)
            # The options are for the import if the shapes graph is a snapshot.
            importing = rdf.parse(f"<urn:a> <{rdf.OWL}imports> <{base}> .", "turtle")
            shapes = shacl.Shapes(importing, contexts={url: {"@context": terms}}, imports={base: path})
            self.assertEqual(shacl.validator(data, shapes).results, expected)

        # The direction of a text is lost, or a part of its datatype.
        directed = json.dumps(body).replace('"@language": "ar"', '"@language": "ar", "@direction": "rtl"')
        found = []
        for direction in (None, "i18n-datatype"):
            shapes = shacl.Shapes(directed, "jsonld", expand_context=terms, rdf_direction=direction)
            found.append([r.focus_node for r in shacl.validator(data, shapes).results])
        self.assertEqual(found, [["http://example.org/a"], ["http://example.org/a", "http://example.org/b"]])

        options: list[dict[str, Any]] = [{"contexts": {}}, {"expand_context": {}}, {"rdf_direction": "i18n-datatype"}]
        for option in options:
            with self.assertRaisesRegex(cg.InvalidValueError, "a snapshot is given"):
                shacl.Shapes(rdf.parse(turtle, "turtle"), **option)
            with self.assertRaisesRegex(cg.InvalidValueError, "JSON-LD options require the jsonld format"):
                shacl.Shapes(turtle, **option)

    def test_named_graphs(self) -> None:
        doc = (
            f"<{EX}a> <{RDF_TYPE}> <{EX}Person> <{EX}g> .\n"
            f'<{EX}b> <{RDF_TYPE}> <{EX}Person> .\n<{EX}b> <{EX}name> "Bob" .\n'
        )
        data = rdf.parse(doc, "nquads")
        self.assertTrue(shacl.validator(data, self.shapes).conforms)
        named = shacl.validator(data, self.shapes, graph=EX + "g")
        self.assertEqual(named.graph, EX + "g")
        self.assertEqual([r.focus_node for r in named.results], [EX + "a"])
        self.assertEqual(shacl.validator(data, self.shapes, graph=EX + "absent").focus_node_count, 0)
        for wrong in (EX + "g ", f'"{EX}g"', "_:bad?", rdf.triple_term(EX + "a", EX + "p", EX + "b")):
            with self.assertRaisesRegex(cg.InvalidValueError, "a graph name must be"):
                shacl.validator(data, self.shapes, graph=wrong)

    def test_ontology_shapes_and_data_in_the_graphs_of_a_dataset(self) -> None:
        kb = (
            PREFIXES
            + """
            <urn:onto> { ex:Employee rdfs:subClassOf ex:Person . }
            <urn:shapes> { ex:S sh:targetClass ex:Person ; sh:property [ sh:path ex:name ; sh:minCount 1 ] . }
            <urn:data> { ex:a a ex:Employee . }
            ex:b a ex:Person ."""
        )
        g = cg.Graph(directed=True, multigraph=True)
        rdf.load_into(g, kb, "trig")
        v1 = g.commit("v1")
        rdf.load_into(g, kb.replace("ex:a a ex:Employee .", 'ex:a a ex:Employee ; ex:name "A" .'), "trig")
        v2 = g.commit("a has a name")
        both = ("urn:data", "urn:onto")
        selections: list[tuple[rdf.GraphSelection, object, list[str]]] = [
            ("urn:data", "urn:data", []),  # no triple there says that employees are persons
            (both[::-1], both, ["a"]),
            (["urn:onto", None], (None, "urn:onto"), ["b"]),
            ({None, *both}, (None, *both), ["a", "b"]),
        ]
        for shapes in (shacl.Shapes(v1, graph="urn:shapes"), shacl.Shapes(kb, "trig", graph=["urn:shapes"])):
            self.assertEqual(shapes.targeted_shapes, [EX + "S"])
            for graph, read, unnamed in selections:
                v = shacl.validator(v1, shapes, graph=graph, policy="dynamic")
                self.assertEqual(v.graph, read)
                self.assertEqual([r.focus_node for r in v.results], [EX + n for n in unnamed])
                moved = v.at(v2)
                self.assertEqual(moved.mode, "incremental")
                self.assertEqual(moved.stats["changed_triples"], "urn:data" in (graph or ()))
                self.assertEqual([r.focus_node for r in moved.results], [EX + n for n in unnamed if n != "a"])
                assert_fresh(self, moved, str(read))
        self.assertEqual(shacl.Shapes(v1).shape_count, 0)

        def shapes_of(graph: rdf.GraphSelection) -> object:
            return shacl.Shapes(v1, graph=graph)

        def validator_of(graph: rdf.GraphSelection) -> object:
            return shacl.validator(v1, shapes, graph=graph)

        for call in (shapes_of, validator_of):
            with self.assertRaisesRegex(cg.InvalidValueError, "at least one graph"):
                call([])
            with self.assertRaisesRegex(cg.InvalidValueError, "a graph name must be"):
                call([None, "no graph"])
            with self.assertRaises(TypeError):
                call([1])  # type: ignore[list-item]

    def test_a_key_that_is_no_predicate_is_an_error_and_not_a_path(self) -> None:
        closed = shacl.Shapes(f"<{EX}S> <{shacl.SH}targetNode> <{EX}a> ; <{shacl.SH}closed> true .")
        for graph in (None, "urn:g"):
            for predicate in (EX + "knows", "knows"):
                g = cg.Graph(multigraph=True)
                g.add_nodes([EX + "a", EX + "b"])
                g.add_parallel_edge(EX + "a", EX + "b", key=predicate if graph is None else f"{predicate} {graph}")
                s = g.commit()
                if predicate == "knows":
                    with self.assertRaisesRegex(cg.InvalidValueError, "its key is not a predicate IRI"):
                        shacl.validator(s, closed, graph=graph)
                    self.assertTrue(shacl.validator(s, closed, graph="urn:other").conforms)
                    continue
                v = shacl.validator(s, closed, graph=graph)
                self.assertEqual([(r.path, r.value) for r in v.results], [(EX + "knows", EX + "b")])
                paths = [t.object for t in rdf.triples(v.report()) if t.predicate == shacl.SH + "resultPath"]
                self.assertEqual(paths, [EX + "knows"])

        shape = f"<{EX}S> <{shacl.SH}targetNode> <{EX}a> ; <{shacl.SH}path> <{EX}knows> ; <{shacl.SH}minCount> 1 ."
        g = rdf.parse(shape, "turtle").branch()
        self.assertEqual(shacl.Shapes(g.commit()).shape_count, 1)
        g.remove_parallel_edge(EX + "S", EX + "knows", shacl.SH + "path")
        g.add_node("knows")
        g.add_parallel_edge(EX + "S", "knows", key=shacl.SH + "path")
        with self.assertRaisesRegex(cg.InvalidValueError, '"knows" is not an RDF term'):
            shacl.Shapes(g.commit())

    def test_a_triple_leaves_a_union_with_the_last_graph_that_has_it(self) -> None:
        def change(s: cg.Snapshot, removed: str, added: str = "") -> cg.Snapshot:
            g = s.branch()
            for name in removed:
                g.remove_parallel_edge(EX + "a", EX + "b", rdf.edge_key(EX + "p", f"urn:{name}"))
            for name in added:
                g.add_parallel_edge(EX + "a", EX + "b", key=rdf.edge_key(EX + "p", f"urn:{name}"))
            return g.commit()

        start = rdf.parse(f"PREFIX : <{EX}> <urn:g> {{ :a :p :b }} <urn:h> {{ :a :p :b }}", "trig")
        withdrawn = change(start, "g")
        moved = change(withdrawn, "h", "g")
        gone = change(moved, "g")
        back = change(gone, "", "h")
        graphs = ["urn:g", "urn:h"]
        closed = shacl.Shapes(f"<{EX}S> <{shacl.SH}targetNode> <{EX}a> ; <{shacl.SH}closed> true .")
        first = [ontology.reasoner(start, profile, graph=graphs) for profile in PROFILES]
        checked = shacl.validator(start, closed, graph=graphs)
        for target, there, lost in (
            (withdrawn, True, False),
            (moved, True, False),
            (gone, False, True),
            (back, True, True),  # in between it was gone
        ):
            for r in first:
                now = r.at(target)
                self.assertEqual((EX + "a", EX + "p", EX + "b") in now, there)
                self.assertEqual(now.mode, "rebuild" if lost else "incremental")
                self.assertEqual((now.stats["changed_facts"] > 0), not there)
                self.assertEqual(f"in version {gone.version_id} " in (now.stats["reason"] or ""), lost)
            v = checked.at(target)
            self.assertEqual((v.result_count, v.stats["changed_triples"]), (1, 0) if there else (0, 1))
            self.assertEqual(v.mode, "rebuild" if lost else "incremental")
            self.assertEqual(f"in version {gone.version_id} " in (v.stats["reason"] or ""), lost)

    def test_validators_are_shared_by_threads(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        doc = "".join(f"ex:n{i} a ex:Person .\n" for i in range(200))
        rdf.load_into(g, PREFIXES + doc, "turtle")
        v = shacl.validator(g.commit(""), self.shapes, policy="dynamic")
        errors: list[BaseException] = []

        def work(i: int) -> None:
            try:
                b = v.snapshot.branch()
                rdf.load_into(b, PREFIXES + doc + f'ex:n{i} ex:name "N" .', "turtle")
                moved = v.at(b.commit(""))
                assert moved.result_count == 199, moved.result_count
                assert v.result_count == 200
            except BaseException as e:  # pragma: no cover - reported below
                errors.append(e)

        threads = [threading.Thread(target=work, args=(i,)) for i in range(8)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])


class ShaclIncrementalTests(unittest.TestCase):
    def test_random_histories_equal_fresh_validation(self) -> None:
        for name, text, incremental, listed in (("core", SHAPES, 80, 250), ("sparql", SPARQL_SHAPES, 40, 100)):
            with self.subTest(name):
                counts = self.follow(shacl.Shapes(text))
                self.assertGreater(counts["incremental"], incremental, counts)
                self.assertGreater(counts["listed"], listed, counts)

    def follow(self, shapes: shacl.Shapes) -> collections.Counter[str]:
        rnd = random.Random(20261222)
        others = random.Random(20261227)
        listed = 0
        modes: collections.Counter[str] = collections.Counter()
        for _ in range(6):
            pool = random_triples(rnd) + random_triples(rnd)
            root = cg.Graph(directed=True, multigraph=True).commit("empty")
            snapshots = [root]
            models: list[set[str]] = [set()]
            validators = [
                (shacl.validator(root, shapes, policy="dynamic"), shacl.validator(root, shapes)),
            ]
            for step in range(12):
                parent = rnd.randrange(len(snapshots)) if rnd.random() < 0.25 else len(snapshots) - 1
                model = set(models[parent])
                for _ in range(1 + rnd.randrange(20 if step < 2 else 4)):
                    line = rnd.choice(pool)
                    model.symmetric_difference_update({line})
                g = snapshots[parent].branch()
                rdf.load_into(g, "\n".join(sorted(model)) + "\n", "ntriples")
                snap = g.commit(str(step))
                moved = tuple(v.at(snap) for v in validators[parent])
                for v in moved:
                    assert_fresh(self, v, f"step {step}")
                    modes[v.mode] += 1
                assert_fresh(self, validators[0][0].at(snap), f"step {step} from the root")
                snapshots.append(snap)
                models.append(model)
                validators.append(cast(tuple[shacl.Validator, shacl.Validator], moved))
                # From the parent, and between any two versions, on one branch or on two.
                pairs = [(validators[parent], moved), (others.choice(validators), others.choice(validators))]
                for old, new in pairs:
                    changes = assert_changes(self, others.choice(old), others.choice(new))
                    listed += len(changes.added) + len(changes.removed)
        modes["listed"] = listed
        return modes

    def test_updates_fail_where_a_query_of_a_new_validation_fails(self) -> None:
        # Nothing connects the new triple to the focus node, but the branch that reads it is evaluated on
        # its own.
        branches = ["{ ?x ex:q ?o . BIND(TRIPLE(?x, ex:a, ?o) AS ?t) }", "{ ?x ex:other ?o }"]
        deep = EX + "o"
        for _ in range(64):
            deep = rdf.triple_term(EX + "u", EX + "p", deep)
        start = rdf.parse(f"<{EX}a> <{EX}r> <{EX}x> .", "turtle")
        for order in (branches, branches[::-1]):
            shapes = shacl.Shapes(
                PREFIXES
                + f"""ex:S sh:targetNode ex:a ; sh:sparql [ sh:select \"\"\"PREFIX ex: <{EX}>
                    SELECT $this {{ {" UNION ".join(order)} $this ex:r ?x }}\"\"\" ] ."""
            )
            for value, error in ((deep, cg.LimitExceededError), ("bad", cg.InvalidValueError), (EX + "o", None)):
                g = start.branch()
                g.add_nodes([EX + "y", value])
                g.add_parallel_edge(EX + "y", value, 1, key=EX + "q")
                version = g.commit()
                validator = shacl.validator(start, shapes)
                for old in (validator, validator.with_policy("dynamic")):
                    if error is None:
                        moved = old.at(version)
                        self.assertEqual((moved.mode, moved.conforms), ("incremental", True))
                        continue
                    with self.assertRaises(error):
                        shacl.validator(version, shapes)
                    with self.assertRaises(error):
                        old.at(version)

    def test_recursive_shapes_have_their_greatest_solution(self) -> None:
        shapes = shacl.Shapes(
            PREFIXES
            + """
            ex:Known sh:property [ sh:path ex:name ; sh:minCount 1 ] , [ sh:path ex:p ; sh:node ex:Linked ] .
            ex:Linked sh:or ( ex:Known
              [ sh:property [ sh:path ex:q ; sh:qualifiedMinCount 1 ; sh:qualifiedValueShape ex:Linked ] ] ) .
            ex:A sh:targetSubjectsOf ex:is ; sh:node ex:Known .
            ex:B sh:targetSubjectsOf ex:is ; sh:not ex:Linked .
            """
        )
        rnd = random.Random(269)
        nodes = range(8)
        failed = moved = 0
        for case in range(25):
            named: set[int] = set(rnd.sample(nodes, 4))
            edges: set[tuple[int, str, int]] = set()
            g = cg.Graph(directed=True, multigraph=True)
            v = shacl.validator(g.commit(), shapes, policy="dynamic")
            for step in range(6):
                for _ in range(12 if step == 0 else 2):
                    edges ^= {(rnd.choice(nodes), rnd.choice("pq"), rnd.choice(nodes))}
                named ^= {rnd.choice(nodes)}
                doc = [f"<{EX}n{n}> <{EX}is> <{EX}node> ." for n in nodes]
                doc += [f'<{EX}n{n}> <{EX}name> "n" .' for n in sorted(named)]
                doc += [f"<{EX}n{s}> <{EX}{p}> <{EX}n{o}> ." for s, p, o in sorted(edges)]
                rdf.load_into(g, "\n".join(doc) + "\n", "ntriples")
                v = v.at(g.commit())
                moved += v.mode == "incremental"
                # All nodes conform until something shows that one does not.
                values = {(n, p): {o for s, q, o in edges if (s, q) == (n, p)} for n in nodes for p in "pq"}
                known, linked = set(nodes), set(nodes)
                while True:
                    kept = (
                        {n for n in nodes if n in named and values[n, "p"] <= linked},
                        {n for n in nodes if n in known or values[n, "q"] & linked},
                    )
                    if kept == (known, linked):
                        break
                    known, linked = kept
                expected = {(EX + "A", f"{EX}n{n}") for n in set(nodes) - known}
                expected |= {(EX + "B", f"{EX}n{n}") for n in linked}
                self.assertEqual({(r.source_shape, r.focus_node) for r in v.results}, expected, f"{case}, {step}")
                assert_fresh(self, v, f"case {case}, step {step}")
                failed += len(set(nodes) - linked)
        self.assertGreater(failed, 200)
        self.assertGreater(moved, 100)


class EntailmentTests(unittest.TestCase):
    def test_validators_of_reasoners(self) -> None:
        shapes = shacl.Shapes(
            PREFIXES + "ex:S sh:targetClass ex:Person ; sh:property [ sh:path ex:name ; sh:minCount 1 ] ."
        )
        doc = f"{PREFIXES} ex:teaches rdfs:domain ex:Person . ex:ann ex:teaches ex:logic ."
        first = rdf.parse(doc, "turtle")
        self.assertTrue(shacl.validator(first, shapes).conforms)  # no triple says that Ann is a person
        r = ontology.reasoner(first, "rdfs", policy="dynamic")
        v = shacl.validator(r, shapes, policy="dynamic")
        self.assertEqual([x.focus_node for x in v.results], [EX + "ann"])
        assert v.reasoner is not None
        self.assertEqual((v.reasoner.profile, v.reasoner.triples()), ("rdfs", r.triples()))
        self.assertEqual((v.version_id, v.snapshot.version_id, v.graph), (first.version_id, first.version_id, None))
        self.assertEqual(shacl.validator(r.materialize(), shapes).results, v.results)
        # The validator moves its reasoner along, or follows one that has moved already.
        g = first.branch()
        rdf.load_into(g, doc + 'ex:ann ex:name "Ann" . ex:bob ex:teaches ex:law .', "turtle")
        second = g.commit("a name, and another teacher")
        moved = v.at(second)
        self.assertEqual([x.focus_node for x in moved.results], [EX + "bob"])
        self.assertEqual((moved.mode, moved.stats["affected_focus_nodes"]), ("incremental", 2))
        assert moved.reasoner is not None
        self.assertEqual((moved.reasoner.version_id, moved.reasoner.mode), (second.version_id, "incremental"))
        ahead = r.at(second)
        self.assertEqual(moved.stats["changed_triples"], len(r.changes(ahead).added.triples))
        followed = v.at(ahead)
        self.assertEqual((followed.results, followed.stats), (moved.results, moved.stats))
        self.assertEqual([x.focus_node for x in v.changes(followed).removed], [EX + "ann"])
        # So does a history, from the first version of the reasoner's snapshot.
        past = shacl.history(ahead, shapes, policy="dynamic")
        self.assertEqual(
            [(s.row, s.since, s.until) for s in past.spans],
            [
                (tuple(v.results), first.version_id, second.version_id),
                (tuple(moved.results), second.version_id, None),
            ],
        )
        self.assertEqual((past.stats["versions"], past.stats["incremental"]), (2, 1))
        self.assertEqual(shacl.history(second, shapes).spans, ())
        (late,) = shacl.history(ahead, shapes, since=second.version_id).spans
        self.assertEqual(late.row, tuple(moved.results))
        needy = shacl.Shapes(PREFIXES + "ex:shapes sh:entailment <http://www.w3.org/ns/entailment/RDFS> .")
        self.assertEqual(shacl.history(ahead, needy).spans, ())
        with self.assertRaisesRegex(cg.InvalidValueError, "entailment"):
            shacl.history(second, needy)
        # With another policy the reasoner of the same version takes the place of the first one.
        kept = v.at(r.with_policy("conservative")).reasoner
        assert kept is not None
        self.assertEqual(kept.policy, "conservative")

        asserted = shacl.validator(first, shapes)
        self.assertIsNone(asserted.reasoner)
        with self.assertRaisesRegex(cg.IndexMismatchError, "only one of them"):
            asserted.at(ahead)
        with self.assertRaisesRegex(cg.IndexMismatchError, "only one of them"):
            asserted.changes(v)
        with self.assertRaisesRegex(cg.IndexMismatchError, "different profiles"):
            v.at(ontology.reasoner(second, "owl-rl"))
        with self.assertRaisesRegex(cg.IndexMismatchError, "different graphs"):
            v.at(ontology.reasoner(second, "rdfs", graph="urn:g"))
        with self.assertRaises(cg.LineageError):
            moved.at(r)
        with self.assertRaises(cg.LineageError):
            v.at(ontology.reasoner(rdf.parse(doc, "turtle"), "rdfs"))
        with self.assertRaisesRegex(cg.InvalidValueError, "leave graph out"):
            shacl.validator(r, shapes, graph="urn:g")
        with self.assertRaisesRegex(cg.InvalidValueError, "leave graph out"):
            shacl.history(r, shapes, graph="urn:g")
        with self.assertRaises(cg.InvalidValueError):
            shacl.validator(r, shapes, policy="eager")  # type: ignore[arg-type]
        for wrong in (v, shapes, None):
            with self.assertRaises(TypeError):
                v.at(wrong)  # type: ignore[arg-type]
            with self.assertRaises(TypeError):
                shacl.validator(wrong, shapes)  # type: ignore[arg-type]

    def test_validators_see_what_rules_of_ones_own_derive(self) -> None:
        shapes = shacl.Shapes(
            PREFIXES + "ex:S sh:targetClass ex:Tutor ; sh:property [ sh:path ex:name ; sh:minCount 1 ] ."
        )
        # No profile can say that only who is not retired counts.
        rules = f"""@prefix ex: <{EX}>.
            t(X, rdf:type, ex:Tutor) :- t(X, ex:teaches, _), not triple(X, rdf:type, ex:Retired)."""
        start = rdf.parse(f"{PREFIXES} ex:ann ex:teaches ex:logic . ex:bob ex:teaches ex:law .", "turtle")
        for policy in ("conservative", "dynamic"):
            r = ontology.reasoner(start, "rdfs", policy=policy, rules=rules)
            v = shacl.validator(r, shapes, policy=policy)
            self.assertEqual([x.focus_node for x in v.results], [EX + "ann", EX + "bob"])
            g = start.branch()
            rdf.load_into(
                g, f"{PREFIXES} ex:ann ex:teaches ex:logic . ex:bob ex:teaches ex:law ; a ex:Retired .", "turtle"
            )
            moved = v.at(g.commit("Bob retires"))
            self.assertEqual([x.focus_node for x in moved.results], [EX + "ann"])
            assert moved.reasoner is not None
            self.assertEqual(shacl.validator(moved.reasoner.materialize(), shapes).results, moved.results)
            for other in (ontology.reasoner(start, "rdfs"), ontology.reasoner(start, "rdfs", rules=rules + " ")):
                with self.assertRaisesRegex(cg.IndexMismatchError, "different rules of one's own"):
                    v.at(other)

    def test_random_histories_equal_the_validation_of_materialized_snapshots(self) -> None:
        shapes = shacl.Shapes(SHAPES)
        rnd = random.Random(452)
        modes: collections.Counter[str] = collections.Counter()
        listed = 0
        for profile in PROFILES * 2:
            pool = random_triples(rnd) + random_triples(rnd)
            root = cg.Graph(directed=True, multigraph=True).commit("empty")
            versions: list[tuple[shacl.Validator, set[str]]] = []
            for policy in ("dynamic", "conservative"):
                r = ontology.reasoner(root, profile, policy=policy)
                versions.append((shacl.validator(r, shapes, policy=policy), set()))
            for step in range(12):
                old, model = rnd.choice(versions[-3:])
                model = model.symmetric_difference(rnd.sample(pool + AXIOMS, 12 if step < 4 else 3))
                g = old.snapshot.branch()
                rdf.load_into(g, "\n".join(sorted(model)) + "\n", "ntriples")
                v = old.at(g.commit(str(step)))
                assert v.reasoner is not None
                written = shacl.validator(v.reasoner.materialize(), shapes)
                self.assertEqual(v.results, written.results, (profile, step, v.stats))
                self.assertEqual(v.focus_node_count, written.focus_node_count)
                versions.append((v, model))
                modes[v.mode] += 1
                for other in (old, rnd.choice(versions)[0]):
                    changes = assert_changes(self, other, v)
                    listed += len(changes.added) + len(changes.removed)
        self.assertGreater(modes["incremental"], 20, modes)
        self.assertGreater(listed, 200)


def _term(t: object) -> str:
    assert rdflib is not None
    if isinstance(t, rdflib.URIRef):
        return str(t)
    if isinstance(t, rdflib.BNode):
        return "_:" + str(t)
    assert isinstance(t, rdflib.Literal)
    return t.n3()


def _path_text(g: rdflib.Graph, p: object, nested: bool = False) -> str:
    """A path of pyshacl's report in the syntax of :attr:`shacl.ValidationResult.path`."""
    assert rdflib is not None
    sh = rdflib.Namespace(shacl.SH)

    def group(q: object) -> str:
        return f"<{q}>" if isinstance(q, rdflib.URIRef) else "(" + _path_text(g, q) + ")"

    if isinstance(p, rdflib.URIRef):
        return f"<{p}>"
    assert isinstance(p, rdflib.BNode)
    alternative = g.value(p, sh.alternativePath)
    if (p, rdflib.RDF.first, None) in g or alternative is not None:
        head = p if alternative is None else alternative
        items = list(rdflib.collection.Collection(g, cast(rdflib.BNode, head)))
        parts = []
        for item in items:
            compound = (item, rdflib.RDF.first, None) in g or g.value(item, sh.alternativePath) is not None
            parts.append(group(item) if compound else _path_text(g, item, True))
        text = ("/" if alternative is None else "|").join(parts)
        return f"({text})" if nested else text
    for predicate, suffix in (
        (sh.inversePath, None),
        (sh.zeroOrMorePath, "*"),
        (sh.oneOrMorePath, "+"),
        (sh.zeroOrOnePath, "?"),
    ):
        inner = g.value(p, predicate)
        if inner is not None:
            return "^" + group(inner) if suffix is None else group(inner) + suffix
    raise AssertionError(f"not a path: {p}")


@unittest.skipIf(pyshacl is None, "pyshacl is not installed")
class PyshaclOracleTests(unittest.TestCase):
    def oracle(
        self, data: str, shapes_graph: rdflib.Graph, inference: str = "none"
    ) -> tuple[bool, collections.Counter[Row]]:
        assert rdflib is not None and pyshacl is not None
        sh = rdflib.Namespace(shacl.SH)
        g = rdflib.Graph()
        g.parse(data=data, format="nt")
        conforms, report, _ = pyshacl.validate(
            g, shacl_graph=shapes_graph, inference=inference, allow_infos=True, allow_warnings=True
        )
        assert isinstance(report, rdflib.Graph)
        root = report.value(predicate=rdflib.RDF.type, object=sh.ValidationReport)
        rows: collections.Counter[Row] = collections.Counter()
        for r in report.objects(root, sh.result):
            path = report.value(r, sh.resultPath)
            value = report.value(r, sh.value)
            rows[
                (
                    _term(report.value(r, sh.focusNode)),
                    None
                    if path is None
                    else str(path)
                    if isinstance(path, rdflib.URIRef)
                    else _path_text(report, path),
                    None if value is None else _term(value),
                    str(report.value(r, sh.sourceShape)),
                    str(report.value(r, sh.sourceConstraintComponent)),
                    str(report.value(r, sh.resultSeverity)),
                )
            ] += 1
        return bool(conforms), rows

    def test_pyshacl_agrees_on_the_syntax_rules(self) -> None:
        assert rdflib is not None and pyshacl is not None
        logging.disable(logging.CRITICAL)  # pyshacl logs a report for every ill-formed one
        self.addCleanup(logging.disable, logging.NOTSET)
        cases = rdflib.Dataset()
        with unittest.mock.patch.object(rdflib, "NORMALIZE_LITERALS", False):  # "1" is not true
            cases.parse(SYNTAX_CASES, format="trig")
        counts: collections.Counter[tuple[str, bool]] = collections.Counter()
        for case in cases.graphs():
            if not str(case.identifier).startswith(EX):
                continue  # the default graph, which is empty
            name = str(case.identifier).removeprefix(EX)
            graph = rdflib.Graph()
            for triple in case:
                graph.add(triple)
            try:
                shacl.Shapes(SYNTAX_CASES, graph=str(case.identifier))
                accepted = True
            except cg.InvalidValueError:
                accepted = False
            self.assertEqual(accepted, name.startswith("well-formed/"), name)
            try:
                outcome = pyshacl.validate(rdflib.Graph(), shacl_graph=graph, meta_shacl=True)[1]
                theirs = not isinstance(outcome, Exception)
            except Exception:
                theirs = False
            differs = name in (PYSHACL_REJECTS if accepted else PYSHACL_ACCEPTS)
            self.assertEqual(theirs, accepted != differs, name)
            counts[name.split("/")[0], theirs] += 1
        self.assertEqual(sum(counts.values()), 183)
        self.assertEqual((counts["ill-formed", True], counts["beyond", True]), (0, len(PYSHACL_ACCEPTS)))
        self.assertEqual(counts["well-formed", False], len(PYSHACL_REJECTS))

    def test_pyshacl_agrees_on_random_data(self) -> None:
        assert rdflib is not None
        logging.getLogger("rdflib").setLevel(logging.CRITICAL)  # ill-typed literals on purpose
        shapes_graph = rdflib.Graph()
        shapes_graph.parse(data=SHAPES, format="turtle")
        shapes = shacl.Shapes(SHAPES)
        rnd = random.Random(11)
        results = 0
        components: set[str] = set()
        for i in range(60):
            data = "\n".join(random_triples(rnd)) + "\n"
            v = shacl.validator(rdf.parse(data, "ntriples"), shapes)
            conforms, expected = self.oracle(data, shapes_graph)
            self.assertEqual(ours(v), expected, f"graph {i}:\n{data}")
            self.assertEqual(v.conforms, conforms, f"graph {i}")
            results += v.result_count
            components.update(r.constraint_component for r in v.results)
        self.assertGreater(results, 1000)
        # Every component of SHACL Core but sh:property (whose results are its shapes') occurs.
        self.assertEqual(len(components), 28, sorted(components))

    def test_pyshacl_agrees_on_why_nested_shapes_fail(self) -> None:
        """pyshacl gives details of ``sh:node`` only, and those of details."""
        assert rdflib is not None and pyshacl is not None
        logging.getLogger("rdflib").setLevel(logging.CRITICAL)  # ill-typed literals on purpose
        sh = rdflib.Namespace(shacl.SH)
        text = (
            SHAPES
            + """
            ex:Outer sh:targetSubjectsOf ex:friend , ex:knows ; sh:property ex:Mates ; sh:node ex:Friendly .
            ex:Mates sh:path ex:knows ; sh:node ex:Friendly .
            ex:Friendly sh:property ex:Friends , ex:Age , ex:Known .
        """
        )
        shapes_graph = rdflib.Graph().parse(data=text, format="turtle")
        shapes = shacl.Shapes(text)
        rnd = random.Random(29)
        Why = tuple[str, str, str, frozenset[Any]]
        node = shacl.SH + "NodeConstraintComponent"
        seen = nested = 0

        def why(v: shacl.Validator, r: shacl.ValidationResult) -> Why:
            nonlocal nested
            inside = frozenset(why(v, x) for x in v.explain(r)) if r.constraint_component == node else frozenset()
            nested += any(x[3] for x in inside)
            shape = "" if r.source_shape.startswith("_:") else r.source_shape
            return r.focus_node + " " + (r.value or ""), shape, r.constraint_component, inside

        def theirs(report: rdflib.Graph, r: rdflib.term.Node) -> Why:
            value, shape = report.value(r, sh.value), report.value(r, sh.sourceShape)
            return (
                _term(report.value(r, sh.focusNode)) + " " + ("" if value is None else _term(value)),
                "" if isinstance(shape, rdflib.BNode) else str(shape),
                str(report.value(r, sh.sourceConstraintComponent)),
                frozenset(theirs(report, x) for x in report.objects(r, sh.detail)),
            )

        for i in range(some(30)):
            data = "\n".join(random_triples(rnd)) + "\n"
            v = shacl.validator(rdf.parse(data, "ntriples"), shapes)
            g = rdflib.Graph().parse(data=data, format="nt")
            _, report, _ = pyshacl.validate(g, shacl_graph=shapes_graph, allow_infos=True, allow_warnings=True)
            assert isinstance(report, rdflib.Graph)
            root = report.value(predicate=rdflib.RDF.type, object=sh.ValidationReport)
            expected = {theirs(report, r) for r in report.objects(root, sh.result)}
            self.assertEqual({why(v, r) for r in v.results}, expected, f"graph {i}:\n{data}")
            seen += sum(bool(x[3]) for x in expected)
        self.assertGreater(seen, some(100))
        self.assertGreater(nested, some(20))

    def test_pyshacl_agrees_on_the_entailments_of_random_data(self) -> None:
        """pyshacl extends the data by owlrl's closure and validates that."""
        assert rdflib is not None
        logging.getLogger("rdflib").setLevel(logging.CRITICAL)  # ill-typed literals on purpose
        shapes_graph = rdflib.Graph()
        shapes_graph.parse(data=SHAPES, format="turtle")
        shapes = shacl.Shapes(SHAPES)
        rnd = random.Random(13)
        more = 0
        for profile, inference in zip(PROFILES, ("rdfs", "owlrl"), strict=True):
            for _ in range(3):
                pool = random_triples(rnd)
                model = set(rnd.sample(pool, len(pool) // 2)).union(rnd.sample(AXIOMS, 8))
                v: shacl.Validator | None = None
                snapshot = cg.Graph(directed=True, multigraph=True).commit("empty")
                for _ in range(3):
                    data = "\n".join(sorted(model)) + "\n"
                    g = snapshot.branch()
                    rdf.load_into(g, data, "ntriples")
                    snapshot = g.commit("")
                    if v is None:
                        r = ontology.reasoner(snapshot, profile, policy="dynamic")
                        v = shacl.validator(r, shapes, policy="dynamic")
                    else:
                        v = v.at(snapshot)
                    theirs = self.oracle(data, shapes_graph, inference)[1]
                    # The range of ex:knows gives a literal a class in owlrl's graph, but a triple with a
                    # literal as its subject is no RDF.
                    theirs = collections.Counter({row: n for row, n in theirs.items() if row[0] != '"someone"'})
                    self.assertEqual(ours(v), theirs, f"{profile}\n{data}")
                    more += v.results != shacl.validator(snapshot, shapes).results
                    model = model.symmetric_difference(rnd.sample(pool + AXIOMS, 5))
        self.assertGreater(more, 15)  # the entailments matter

    def test_pyshacl_agrees_on_blank_nodes_in_constraints(self) -> None:
        """A blank node of a constraint is a node of the data if both are graphs of one dataset."""
        assert rdflib is not None and pyshacl is not None
        prefixes = f"PREFIX sh: <{shacl.SH}> PREFIX : <{EX}> "
        component = """
            :Is a sh:ConstraintComponent ; sh:parameter [ sh:path :is ] ; sh:validator [
                a sh:SPARQLAskValidator ; sh:ask "ASK { FILTER ($value = $is) }" ] .
        """

        def count(data: rdflib.Graph, shapes: rdflib.Graph) -> int:
            conforms, report, _ = pyshacl.validate(data, shacl_graph=shapes)
            assert isinstance(report, rdflib.Graph)
            results = len(list(report.subjects(rdflib.RDF.type, rdflib.URIRef(shacl.SH + "ValidationResult"))))
            self.assertEqual(conforms, results == 0)
            return results

        for constraint, expected in (
            ("sh:hasValue _:n", (1, 0)),
            ("sh:in ( :c _:n )", (1, 0)),
            ("sh:not [ sh:hasValue _:n ]", (0, 1)),
            (":is _:n", (1, 0)),
        ):
            # The blank node is described alike in both documents, which gives it one label.
            alike = f":x :p _:n . :S {constraint} . "
            shape = f"{component} :S sh:targetNode :x ; sh:path :p . "
            data = rdf.parse(prefixes + alike, "turtle")
            shapes = rdf.parse(prefixes + alike + shape, "turtle")
            blank = [{n for n in s.nodes() if n.startswith("_:")} for s in (data, shapes)]
            self.assertTrue(blank[0] and blank[0] < blank[1], constraint)
            theirs = [rdflib.Graph().parse(data=prefixes + text, format="turtle") for text in (alike, alike + shape)]
            self.assertEqual(count(*theirs), expected[0], constraint)
            renamed = (prefixes + alike + shape).replace("_:n", "_:m")
            for source in (prefixes + alike + shape, shapes, renamed, rdf.parse(renamed, "turtle")):
                v = shacl.validator(data, shacl.Shapes(source))
                self.assertEqual(v.result_count, expected[0], constraint)

            one = f"{prefixes} :shapes {{ :S {constraint} . {shape} }} :data {{ :x :p _:n . }}"
            dataset = rdflib.Dataset()
            dataset.parse(data=one, format="trig")
            graphs = [dataset.graph(rdflib.URIRef(EX + name)) for name in ("data", "shapes")]
            self.assertEqual(count(*graphs), expected[1], constraint)
            s = rdf.parse(one, "trig")
            v = shacl.validator(s, shacl.Shapes(s, graph=EX + "shapes"), graph=EX + "data")
            self.assertEqual(v.result_count, expected[1], constraint)

    def test_changes_equal_the_differences_of_pyshacl_reports(self) -> None:
        assert rdflib is not None
        logging.getLogger("rdflib").setLevel(logging.CRITICAL)  # ill-typed literals on purpose
        shapes_graph = rdflib.Graph()
        shapes_graph.parse(data=SHAPES, format="turtle")
        rnd = random.Random(12)
        listed = 0
        for _ in range(4):
            lines = set(random_triples(rnd))
            pool = sorted(lines.union(random_triples(rnd)))
            root = cg.Graph(directed=True, multigraph=True)
            rdf.load_into(root, "\n".join(sorted(lines)) + "\n", "ntriples")
            v = shacl.validator(root.commit(""), shacl.Shapes(SHAPES), policy="dynamic")
            versions = [(v, lines, self.oracle("\n".join(sorted(lines)) + "\n", shapes_graph)[1])]
            for _ in range(6):
                old, model, _ = rnd.choice(versions)  # the last one, or another branch
                model = model.symmetric_difference(rnd.sample(pool, 6))
                g = old.snapshot.branch()
                data = "\n".join(sorted(model)) + "\n"
                rdf.load_into(g, data, "ntriples")
                versions.append((old.at(g.commit("")), model, self.oracle(data, shapes_graph)[1]))
                for (a, _, before), (b, _, after) in ((rnd.choice(versions), versions[-1]), rnd.sample(versions, 2)):
                    changes = a.changes(b)
                    self.assertEqual(rows_of(changes.added), after - before)
                    self.assertEqual(rows_of(changes.removed), before - after)
                    listed += len(changes.added) + len(changes.removed)
        self.assertGreater(listed, 300)

    def test_pyshacl_agrees_on_queries(self) -> None:
        assert rdflib is not None
        logging.getLogger("rdflib").setLevel(logging.CRITICAL)  # ill-typed literals on purpose
        shapes_graph = rdflib.Graph()
        shapes_graph.parse(data=SPARQL_SHAPES, format="turtle")
        shapes = shacl.Shapes(SPARQL_SHAPES)
        rnd = random.Random(23)
        found: collections.Counter[str] = collections.Counter()

        def comparable(rows: collections.Counter[Row]) -> set[Row]:
            # An ASK validator reports value nodes, which pyshacl leaves out for property shapes.
            return {
                (f, p, None if c == EX + "Length" and p is not None else v, s, c, sev) for f, p, v, s, c, sev in rows
            }

        for i in range(some(40)):
            data = "\n".join(random_triples(rnd)) + "\n"
            v = shacl.validator(rdf.parse(data, "ntriples"), shapes)
            conforms, expected = self.oracle(data, shapes_graph)
            self.assertEqual(comparable(ours(v)), comparable(expected), f"graph {i}:\n{data}")
            self.assertEqual(v.conforms, conforms, f"graph {i}")
            found.update(r.source_constraint or r.constraint_component for r in v.results)
        # Every query finds something, most of them often: 7 constraints with a name and one without,
        # 3 components, and 2 shapes that refer to one with a query.
        if ONE_IN == 1:
            self.assertEqual(len(found), 13, found)
        self.assertGreater(sum(found.values()), 900 if ONE_IN == 1 else 150)


if __name__ == "__main__":
    unittest.main()
