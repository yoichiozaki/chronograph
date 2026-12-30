"""Black-box tests of ``chronograph.ontology`` in the installed package.

owlrl (the OWL 2 RL implementation on rdflib) is the independent oracle of the reasoner: on
randomly generated ontologies the RDFS and OWL 2 RL entailments, the inconsistencies, and the
types owlrl gives a fresh instance of each class must equal chronograph's. The comparisons
leave out what owlrl does differently by design or by mistake, each checked separately:

* owlrl applies rdfs4a/rdfs4b (``rdf:type rdfs:Resource``) only to the triples of its first
  round, so those triples are compared with a direct closure check instead;
* of the datatype rules (table 8) owlrl types the datatypes, gives literals the datatype they are
  written with and reports ill-typed literals, which one test compares; it does not know when two
  literals have the same value. The other tests give owlrl the triples of table 8 from a model of
  the value spaces in Python's own numbers and times and leave the rest of the rules to it;
* owlrl skips the last list member in prp-key, eq-diff2, eq-diff3 and prp-adp (``range(i + 1,
  len(zis) - 1)``), so the generator avoids those constructs and the tests check that
  chronograph's results are closed under the rules as the specification states them.

The change feeds between versions of a reasoner are the differences of owlrl's closures, and of
what the reasoners list.

The alignment, repair and integration tests use the seeded generator's reference alignments,
an enumeration of every subset of small alignments, and RDF round trips.
"""

from __future__ import annotations

import datetime
import decimal
import itertools
import logging
import math
import pathlib
import random
import re
import struct
import threading
import unittest
import warnings
from collections.abc import Callable, Iterable, Iterator
from collections.abc import Set as AbstractSet
from typing import Any, Literal

import chronograph as cg
from _cases import some
from chronograph import ontology, rdf, sparql
from test_arguments import overriding

try:
    import owlrl
    import rdflib
except ImportError:  # pragma: no cover - requirements-test.txt installs both
    owlrl = None
    rdflib = None  # type: ignore[assignment]

EX = "http://ex/"
RDF, RDFS, OWL, XSD = rdf.RDF, rdf.RDFS, rdf.OWL, rdf.XSD
TYPE = RDF + "type"
NNI = XSD + "nonNegativeInteger"
DOCS = pathlib.Path(__file__).resolve().parents[2] / "docs"

Triple3 = tuple[str, str, str]


def literal(value: str, datatype: str | None = None) -> str:
    return f'"{value}"' if datatype is None else f'"{value}"^^<{datatype}>'


def generate(seed: int, profile: str, *, values: bool = True, keys: bool = False) -> set[Triple3]:
    """A random ontology over a few classes, properties and individuals (IRIs only, so that
    both libraries see the same terms). ``values`` allows owl:hasValue; ``keys`` adds
    owl:hasKey, owl:AllDifferent and owl:AllDisjointProperties, which owlrl gets wrong."""
    rnd = random.Random(seed)
    nc, npr, ni = rnd.randint(3, 7), rnd.randint(2, 5), rnd.randint(2, 7)
    classes = [f"{EX}C{i}" for i in range(nc)]
    props = [f"{EX}p{i}" for i in range(npr)]
    inds = [f"{EX}i{i}" for i in range(ni)]
    t: set[Triple3] = set()
    counter = [0]

    def fresh(kind: str) -> str:
        counter[0] += 1
        return f"{EX}{kind}{counter[0]}"

    def lst(items: list[str]) -> str:
        head = cur = fresh("l")
        for k, item in enumerate(items):
            t.add((cur, RDF + "first", item))
            nxt = RDF + "nil" if k == len(items) - 1 else fresh("l")
            t.add((cur, RDF + "rest", nxt))
            cur = nxt
        return head

    if profile == "rdfs":
        for c in classes:
            if rnd.random() < 0.5:
                t.add((c, TYPE, RDFS + "Class"))
        for p in props:
            if rnd.random() < 0.5:
                t.add((p, TYPE, RDF + "Property"))
        for _ in range(rnd.randint(0, 2 * nc)):
            t.add((rnd.choice(classes), RDFS + "subClassOf", rnd.choice(classes)))
        for _ in range(rnd.randint(0, npr)):
            t.add((rnd.choice(props), RDFS + "subPropertyOf", rnd.choice(props)))
        for prop in ("domain", "range"):
            for _ in range(rnd.randint(0, npr)):
                t.add((rnd.choice(props), RDFS + prop, rnd.choice(classes)))
        if rnd.random() < 0.3:
            t.add((rnd.choice(props), TYPE, RDFS + "ContainerMembershipProperty"))
        if rnd.random() < 0.2:
            t.add((rnd.choice(classes), TYPE, RDFS + "Datatype"))
        for _ in range(rnd.randint(0, 2 * ni)):
            t.add((rnd.choice(inds), TYPE, rnd.choice(classes)))
        for _ in range(rnd.randint(0, 2 * ni)):
            t.add((rnd.choice(inds), rnd.choice(props), rnd.choice(inds)))
        for k in range(rnd.randint(0, 2)):
            t.add((rnd.choice(inds), RDFS + "label", literal(f"label{k}")))
        return t

    all_classes = list(classes)
    for c in classes:
        t.add((c, TYPE, OWL + "Class"))
    for p in props:
        t.add((p, TYPE, OWL + "ObjectProperty"))
    for _ in range(rnd.randint(0, nc)):
        t.add((rnd.choice(classes), RDFS + "subClassOf", rnd.choice(classes)))
    if rnd.random() < 0.4:
        t.add((rnd.choice(classes), OWL + "equivalentClass", rnd.choice(classes)))
    if rnd.random() < 0.5:
        x, y = rnd.sample(classes, 2)
        t.add((x, OWL + "disjointWith", y))
    if rnd.random() < 0.2:
        x, y = rnd.sample(classes, 2)
        t.add((x, OWL + "complementOf", y))
    if rnd.random() < 0.2:
        x = fresh("adc")
        t.add((x, TYPE, OWL + "AllDisjointClasses"))
        t.add((x, OWL + "members", lst(rnd.sample(classes, min(3, nc)))))
    for _ in range(rnd.randint(0, npr)):
        t.add((rnd.choice(props), RDFS + "subPropertyOf", rnd.choice(props)))
    if rnd.random() < 0.3:
        t.add((rnd.choice(props), OWL + "equivalentProperty", rnd.choice(props)))
    if rnd.random() < 0.3:
        t.add((rnd.choice(props), OWL + "inverseOf", rnd.choice(props)))
    for prop in ("domain", "range"):
        for _ in range(rnd.randint(0, npr)):
            t.add((rnd.choice(props), RDFS + prop, rnd.choice(classes)))
    for kind in (
        "TransitiveProperty",
        "SymmetricProperty",
        "FunctionalProperty",
        "InverseFunctionalProperty",
        "IrreflexiveProperty",
        "AsymmetricProperty",
    ):
        if rnd.random() < 0.15:
            t.add((rnd.choice(props), TYPE, OWL + kind))
    if rnd.random() < 0.2:
        x, y = rnd.sample(props, 2)
        t.add((x, OWL + "propertyDisjointWith", y))
    if rnd.random() < 0.3:
        chain = [rnd.choice(props) for _ in range(rnd.randint(1, 3))]
        t.add((rnd.choice(props), OWL + "propertyChainAxiom", lst(chain)))
    kinds = ["svf", "svf", "avf", "maxc", "maxqc", "int", "uni", "oo"] + (["hv"] if values else [])
    for _ in range(rnd.randint(0, 4)):
        r = fresh("r")
        t.add((r, TYPE, OWL + "Class"))
        kind = rnd.choice(kinds)
        p = rnd.choice(props)
        if kind == "svf":
            t.add((r, OWL + "someValuesFrom", rnd.choice([*all_classes, OWL + "Thing"])))
            t.add((r, OWL + "onProperty", p))
        elif kind == "avf":
            t.add((r, OWL + "allValuesFrom", rnd.choice(all_classes)))
            t.add((r, OWL + "onProperty", p))
        elif kind == "hv":
            t.add((r, OWL + "hasValue", rnd.choice(inds)))
            t.add((r, OWL + "onProperty", p))
        elif kind == "maxc":
            t.add((r, OWL + "maxCardinality", literal(rnd.choice("01"), NNI)))
            t.add((r, OWL + "onProperty", p))
        elif kind == "maxqc":
            t.add((r, OWL + "maxQualifiedCardinality", literal(rnd.choice("01"), NNI)))
            t.add((r, OWL + "onProperty", p))
            t.add((r, OWL + "onClass", rnd.choice([*all_classes, OWL + "Thing"])))
        elif kind in ("int", "uni"):
            members = rnd.sample(all_classes, min(len(all_classes), rnd.randint(1, 3)))
            t.add((r, OWL + ("intersectionOf" if kind == "int" else "unionOf"), lst(members)))
        else:
            t.add((r, OWL + "oneOf", lst(rnd.sample(inds, min(ni, rnd.randint(1, 3))))))
        c = rnd.choice(classes)
        how = rnd.random()
        if how < 0.4:
            t.add((c, RDFS + "subClassOf", r))
        elif how < 0.8:
            t.add((r, RDFS + "subClassOf", c))
        else:
            t.add((r, OWL + "equivalentClass", c))
        all_classes.append(r)
    for _ in range(rnd.randint(1, 2 * ni)):
        t.add((rnd.choice(inds), TYPE, rnd.choice(all_classes)))
    for _ in range(rnd.randint(0, 2 * ni)):
        t.add((rnd.choice(inds), rnd.choice(props), rnd.choice(inds)))
    if rnd.random() < 0.3:
        t.add((rnd.choice(inds), OWL + "sameAs", rnd.choice(inds)))
    if rnd.random() < 0.3:
        x, y = rnd.sample(inds, 2)
        t.add((x, OWL + "differentFrom", y))
    if rnd.random() < 0.15:
        x = fresh("npa")
        t.add((x, OWL + "sourceIndividual", rnd.choice(inds)))
        t.add((x, OWL + "assertionProperty", rnd.choice(props)))
        t.add((x, OWL + "targetIndividual", rnd.choice(inds)))
    if rnd.random() < 0.3:
        t.add((rnd.choice(inds), RDFS + "label", literal("x")))
    if keys:
        if rnd.random() < 0.6:
            c = rnd.choice(classes)
            t.add((c, OWL + "hasKey", lst(rnd.sample(props, min(npr, rnd.randint(1, 2))))))
        for kind, prop, pool in (
            ("AllDifferent", "members", inds),
            ("AllDifferent", "distinctMembers", inds),
            ("AllDisjointProperties", "members", props),
        ):
            if rnd.random() < 0.5:
                x = fresh("all")
                t.add((x, TYPE, OWL + kind))
                t.add((x, OWL + prop, lst(rnd.sample(pool, min(len(pool), rnd.randint(2, 3))))))
    return t


DATE_TIME = XSD + "dateTime"
LITERALS = [
    *(literal(x, XSD + "integer") for x in ("0", "1", "01", "300", "-0", "x")),
    *(literal(x, XSD + "decimal") for x in ("1.0", "0.00", "2.5", "300.")),
    *(literal(x, XSD + "unsignedByte") for x in ("1", "300")),
    *(literal(x, XSD + "double") for x in ("1", "1.0E0", "-0")),
    *(literal(x, XSD + "boolean") for x in ("1", "true")),
    *(literal(x, DATE_TIME) for x in ("2024-01-01T00:00:00Z", "2023-12-31T24:00:00Z", "2024-01-01T01:00:00+01:00")),
    literal("2024-01-01T00:00:00.0+00:00", XSD + "dateTimeStamp"),
    literal("2024-01-01T00:00:00", DATE_TIME),
    literal("1"),
    '"1"@en',
    *(literal(x, RDF + "PlainLiteral") for x in ("1@", "1@en", "1@EN", "1")),
    literal("1", XSD + "token"),
]
ILL_TYPED = {
    literal(x, d): d for x, d in (("x", XSD + "integer"), ("300", XSD + "unsignedByte"), ("1", RDF + "PlainLiteral"))
}
CARDINALITIES = [literal(x, XSD + d) for x, d in (("+1", "int"), ("1.0", "decimal"), ("00", "integer"), ("2", "byte"))]


def generate_literals(seed: int) -> set[Triple3]:
    """An ontology of ``generate`` with data properties, their values and restrictions on datatypes."""
    rnd = random.Random(seed)
    t = generate(seed, "owl-rl")
    data = [f"{EX}d{i}" for i in range(3)]
    ranges = [XSD + d for d in ("integer", "unsignedByte", "decimal", "double", "string", "dateTimeStamp", "token")]
    ranges += [RDFS + "Literal", RDF + "PlainLiteral", RDF + "langString"]

    def individual() -> str:
        return f"{EX}i{rnd.randint(0, 3)}"

    for p in data:
        if rnd.random() < 0.4:
            t.add((p, RDFS + "range", rnd.choice(ranges)))
        if rnd.random() < 0.3:
            t.add((p, TYPE, OWL + rnd.choice(["FunctionalProperty", "InverseFunctionalProperty"])))
    if rnd.random() < 0.2:
        t.add((data[0], OWL + "propertyDisjointWith", data[1]))
    for _ in range(rnd.randint(2, 7)):
        t.add((individual(), rnd.choice(data), rnd.choice(LITERALS)))
    for k in range(rnd.randint(0, 3)):
        r = f"{EX}dr{k}"
        t.add((r, OWL + "onProperty", rnd.choice(data)))
        how, values = rnd.choice(
            [
                ("someValuesFrom", ranges),
                ("allValuesFrom", ranges),
                ("hasValue", LITERALS),
                ("maxCardinality", CARDINALITIES),
            ]
        )
        t.add((r, OWL + how, rnd.choice(values)))
        t.add((individual(), TYPE, r) if rnd.random() < 0.6 else (r, RDFS + "subClassOf", EX + "C0"))
    if rnd.random() < 0.3:
        t.add((rnd.choice(ranges), RDFS + "subClassOf", EX + "C0"))
    if rnd.random() < 0.15:
        t.add((individual(), OWL + rnd.choice(["sameAs", "differentFrom"]), rnd.choice(LITERALS)))
    if rnd.random() < 0.4:
        t |= uses_of_different_from(rnd, data)
    return t


def uses_of_different_from(rnd: random.Random, data: list[str]) -> set[Triple3]:
    """Axioms that read owl:differentFrom like any other property, also between literals."""
    different = OWL + "differentFrom"
    how = rnd.choice(["itself", "subPropertyOf", "inverseOf", "hasValue", "domain", "range"])
    if how in ("itself", "subPropertyOf", "inverseOf"):
        # :unlike relates an individual to every literal that is not a value of the property.
        cells = [EX + "cell0", EX + "cell1", RDF + "nil"]
        members = [rnd.choice(data), different if how == "itself" else EX + "other"]
        t = {(EX + "unlike", OWL + "propertyChainAxiom", cells[0])}
        for k, member in enumerate(members):
            t |= {(cells[k], RDF + "first", member), (cells[k], RDF + "rest", cells[k + 1])}
        if how != "itself":
            t.add((different, (RDFS if how == "subPropertyOf" else OWL) + how, EX + "other"))
        return t
    # :Unlike are the individuals with a literal that differs from one, or from any.
    t = {(EX + "Unlike", OWL + "onProperty", rnd.choice(data)), (EX + "Unlike", OWL + "someValuesFrom", EX + "Other")}
    if how == "hasValue":
        return t | {(EX + "Other", OWL + "onProperty", different), (EX + "Other", OWL + how, rnd.choice(LITERALS))}
    return t | {(different, RDFS + how, EX + "Other")}


# The datatypes of OWL 2 RL (OWL 2 Profiles §4.2.1) and the three more that chronograph.rdf supports.
WIDTHS = (("long", 64), ("int", 32), ("short", 16), ("byte", 8))
INTEGERS: dict[str, tuple[int | None, int | None]] = {
    "integer": (None, None),
    "nonNegativeInteger": (0, None),
    "nonPositiveInteger": (None, 0),
    "positiveInteger": (1, None),
    "negativeInteger": (None, -1),
    **{name: (-(2 ** (bits - 1)), 2 ** (bits - 1) - 1) for name, bits in WIDTHS},
    **{f"unsigned{name.capitalize()}": (0, 2**bits - 1) for name, bits in WIDTHS},
}
RL_DATATYPES = [
    RDF + "PlainLiteral",
    RDF + "XMLLiteral",
    RDFS + "Literal",
    *(XSD + name for name in ("decimal", *INTEGERS, "float", "double", "string", "normalizedString", "token")),
    *(XSD + name for name in ("language", "Name", "NCName", "NMTOKEN", "boolean", "hexBinary", "base64Binary")),
    *(XSD + name for name in ("anyURI", "dateTime", "dateTimeStamp")),
]
MORE_DATATYPES = [XSD + "date", RDF + "langString", RDF + "dirLangString"]

# A data value as its value space and what identifies it there (OWL 2 Syntax §4).
Value = tuple[str, object]


def data_value(lexical: str, datatype: str, language: str | None = None) -> Value | None:
    """The data value of a literal; None for an ill-typed literal and for datatypes that
    chronograph.rdf does not support."""
    if language:
        return "langString", (lexical, language)
    if datatype == RDF + "PlainLiteral":
        text, at, tag = lexical.rpartition("@")
        if not tag:
            return ("string", text) if at else None
        return ("langString", (text, tag.lower())) if at and re.fullmatch(r"[A-Za-z]{2,3}", tag) else None
    name = datatype.removeprefix(XSD)
    if name == "string":
        return name, lexical
    if name == "boolean":
        truth = {"true": True, "1": True, "false": False, "0": False}
        return (name, truth[lexical]) if lexical in truth else None
    if name in ("float", "double"):
        if not re.fullmatch(r"[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?|[+-]?INF|NaN", lexical):
            return None
        return name, struct.pack("<f" if name == "float" else "<d", float(lexical))
    if name == "decimal" or name in INTEGERS:
        if not re.fullmatch(r"[+-]?\d+" if name in INTEGERS else r"[+-]?(\d+(\.\d*)?|\.\d+)", lexical):
            return None
        number: Value = "decimal", decimal.Decimal(lexical)
        return number if in_datatype(number, datatype) else None
    if name in ("dateTime", "dateTimeStamp"):
        m = re.fullmatch(r"(\d{4}-\d\d-\d\d)T(\d\d:\d\d:\d\d)(\.\d+)?(?:(Z)|([+-])(\d\d):(\d\d))?", lexical)
        if not m or (name == "dateTimeStamp" and not (m[4] or m[5])):
            return None
        midnight = m[2] == "24:00:00"
        try:
            local = datetime.datetime.fromisoformat(f"{m[1]} {'00:00:00' if midnight else m[2]}")
        except ValueError:
            return None
        local += datetime.timedelta(days=midnight)
        zone = 0 if m[4] else int(f"{m[5]}{int(m[6]) * 60 + int(m[7])}") if m[5] else None
        return "dateTime", (local, decimal.Decimal(m[3] or 0), zone)
    return None


def in_datatype(value: Value, datatype: str) -> bool | None:
    """Whether a value space has a value; None for a datatype that chronograph.rdf does not support."""
    space, x = value
    if datatype == RDFS + "Literal":
        return True
    if datatype == RDF + "PlainLiteral":
        return space in ("string", "langString")
    if datatype.startswith(RDF):
        return None if datatype == RDF + "XMLLiteral" else RDF + space == datatype
    name = datatype.removeprefix(XSD)
    if name in INTEGERS:
        low, high = INTEGERS[name]
        if not isinstance(x, decimal.Decimal) or x != int(x):
            return False
        return (low is None or low <= x) and (high is None or x <= high)
    if name == "dateTimeStamp":
        return isinstance(x, tuple) and space == "dateTime" and x[2] is not None
    if name in ("decimal", "float", "double", "string", "boolean", "dateTime", "date"):
        return space == name
    return None


def term(t: Any) -> str:
    """The node ID of an rdflib term (whose strings need no escapes here)."""
    if not isinstance(t, rdflib.Literal):
        return str(t)
    if t.language:
        return f'"{t}"@{t.language}'
    return literal(str(t), str(t.datatype) if t.datatype else None)


def value_of(t: Any) -> Value | None:
    return data_value(str(t), str(t.datatype or XSD + "string"), t.language)


def table_8(literals: Iterable[Any]) -> Iterator[tuple[Any, str, Any]]:
    """The triples that table 8 gives the literals of a graph. The recommendation speaks of all
    literals there are: two that the graph does not have show that some literals differ."""
    for d in RL_DATATYPES + MORE_DATATYPES:
        yield rdflib.URIRef(d), TYPE, rdflib.URIRef(RDFS + "Datatype")
    yield rdflib.Literal("this"), OWL + "differentFrom", rdflib.Literal("that")
    values = {t: v for t in literals if (v := value_of(t)) is not None}
    for t, v in values.items():
        for d in RL_DATATYPES + MORE_DATATYPES:
            if in_datatype(v, d):
                yield t, TYPE, rdflib.URIRef(d)
    for (a, v), (b, w) in itertools.product(values.items(), repeat=2):
        yield a, OWL + ("sameAs" if v == w else "differentFrom"), b


def ntriples(t: set[Triple3]) -> str:
    lines = []
    for s, p, o in sorted(t):
        obj = o if o.startswith('"') else f"<{o}>"
        lines.append(f"<{s}> <{p}> {obj} .")
    return "\n".join(lines) + "\n"


ERRORS = "http://www.daml.org/2002/03/agents/agent-ont#"


def owlrl_graph(text: str, profile: str) -> tuple[Any, list[str]]:
    """owlrl's closure without its error-message triples, and the messages. For OWL 2 RL, the
    triples of table 8 are those of ``table_8`` instead of owlrl's own."""
    g = rdflib.Graph()
    g.parse(data=text, format="nt")

    def datatype_rules(semantics: Any) -> None:
        for s, p, o in table_8({o for o in semantics.graph.objects() if isinstance(o, rdflib.Literal)}):
            semantics.store_triple((s, rdflib.URIRef(p), o))

    def class_rules(semantics: Any, t: Any, cycle: int) -> None:
        # owlrl reads the number in every cardinality, also where an individual that is the same as
        # the literal took its place.
        if isinstance(t[2], rdflib.Literal) or not str(t[1]).startswith(OWL + "max"):
            owlrl.OWLRL_Semantics._classes(semantics, t, cycle)

    semantics = owlrl.RDFS_Semantics
    if profile != "rdfs":
        rules = {"_one_time_rules_datatypes": datatype_rules, "_classes": class_rules}
        semantics = type("Table8", (owlrl.OWLRL_Semantics,), rules)
    owlrl.DeductiveClosure(semantics).expand(g)
    errors = [str(o) for o in g.objects(None, rdflib.URIRef(ERRORS + "error"))]
    for node in list(g.subjects(None, rdflib.URIRef(ERRORS + "ErrorMessage"))):
        g.remove((node, None, None))
    return g, errors


def rdf_triples(g: Any) -> set[Triple3]:
    """The triples of a closure that are RDF (no literal subjects, IRI predicates) as node IDs."""
    return {
        (term(s), term(p), term(o))
        for s, p, o in g
        if not isinstance(s, rdflib.Literal) and isinstance(p, rdflib.URIRef)
    }


def owlrl_closure(text: str, profile: str) -> tuple[set[Triple3], list[str]]:
    g, errors = owlrl_graph(text, profile)
    return rdf_triples(g), errors


def ours(text: str, profile: ontology.Profile) -> ontology.Reasoner:
    return ontology.reasoner(rdf.parse(text, "ntriples"), profile)


# owlrl's error messages, mapped to (rule family, terms) as chronograph reports them. owlrl's
# cls-com message names the second class where the individual should be, and its cardinality
# messages leave the individual out, so those compare without it.
MESSAGES: list[tuple[str, re.Pattern[str], Callable[[tuple[str, ...]], object]]] = [
    (
        "eq-diff1",
        re.compile(r"'sameAs' and 'differentFrom' cannot be used on the same subject-object pair: \((.*), (.*)\)$"),
        lambda m: frozenset(m),
    ),
    ("cls-nothing2", re.compile(r"(.*) is defined of type 'Nothing'$"), lambda m: m),
    ("prp-irp", re.compile(r"Irreflexive property used on (.*) with (.*)$"), lambda m: m),
    (
        "prp-asyp",
        re.compile(r"Erroneous usage of asymmetric property (.*) on (.*) and (.*)$"),
        lambda m: (m[1], m[0], m[2]),
    ),
    (
        "prp-pdw",
        re.compile(r"Erroneous usage of disjoint properties (.*) and (.*) on (.*) and (.*)$"),
        lambda m: (m[2], m[0], m[1], m[3]),
    ),
    (
        "prp-npa1",
        re.compile(r"Negative \(object\) property assertion violated for: \((.*), (.*), (.*)\)$"),
        lambda m: m,
    ),
    (
        "cls-com",
        re.compile(r"Violation of complementarity for classes (.*) and (.*) on element (.*)$"),
        lambda m: m[:2],
    ),
    (
        "cax-dw",
        re.compile(r"Disjoint classes (.*) and (.*) have a common individual (.*)$"),
        lambda m: (m[2], m[0], m[1]),
    ),
    ("cls-maxc1", re.compile(r"Erroneous usage of maximum cardinality with (.*) and (.*)$"), lambda m: m),
    (
        "cls-maxqc",
        re.compile(r"Erroneous usage of maximum qualified cardinality with (.*), (.*) and (.*)$"),
        lambda m: (m[0], m[2]),
    ),
]


def owlrl_inconsistencies(errors: list[str]) -> set[tuple[str, object]]:
    out: set[tuple[str, object]] = set()
    for e in errors:
        for name, pattern, terms in MESSAGES:
            m = pattern.match(e)
            if m:
                out.add((name, terms(m.groups())))
                break
        else:
            raise AssertionError(f"unknown owlrl message {e!r}")
    return out


def lexical_form(node: str) -> str:
    """A term as owlrl's messages write it."""
    return node[1 : node.rindex('"')] if node.startswith('"') else node


def our_inconsistencies(found: list[ontology.Inconsistency]) -> set[tuple[str, object]]:
    out: set[tuple[str, object]] = set()
    for rule, terms in found:
        t = terms if rule in ("eq-diff1", "dt-not-type") else tuple(map(lexical_form, terms))
        if rule == "eq-diff1":
            out.add((rule, frozenset(t)))
        elif rule in ("prp-npa1", "cls-com"):
            out.add((rule, t[1:]))
        elif rule in ("cax-dw", "cax-adc"):
            out.add(("cax-dw", t))
        elif rule == "cls-maxc1":
            out.add((rule, (t[1], t[3])))
        elif rule in ("cls-maxqc1", "cls-maxqc2"):
            out.add(("cls-maxqc", (t[1], t[3])))
        else:
            out.add((rule, t))
    return out


def resource_closed(r: ontology.Reasoner) -> bool:
    """rdfs4a and rdfs4b on chronograph's RDF triples: every subject, and every object that is
    not a literal, is typed rdfs:Resource."""
    triples = set(r.triples())
    for s, _, o in triples:
        if (s, TYPE, RDFS + "Resource") not in triples:
            return False
        if not o.startswith('"') and (o, TYPE, RDFS + "Resource") not in triples:
            return False
    return True


@unittest.skipIf(owlrl is None, "owlrl is not installed")
class AgainstOwlrl(unittest.TestCase):
    divisible = True  # among processes: what it prepares takes no time (scripts/parallel_unittest.py)
    normalize: bool
    log_level: int

    @classmethod
    def setUpClass(cls) -> None:
        cls.normalize = rdflib.NORMALIZE_LITERALS
        rdflib.NORMALIZE_LITERALS = False
        # rdflib logs or warns about each ill-typed literal, which are here on purpose.
        cls.log_level = logging.getLogger("rdflib").level
        logging.getLogger("rdflib").setLevel(logging.ERROR)
        cls.enterClassContext(warnings.catch_warnings())
        warnings.filterwarnings("ignore", message="Parsing weird boolean", category=UserWarning)

    @classmethod
    def tearDownClass(cls) -> None:
        rdflib.NORMALIZE_LITERALS = cls.normalize
        logging.getLogger("rdflib").setLevel(cls.log_level)

    def test_rdfs_entailments_equal_owlrl(self) -> None:
        resource = RDFS + "Resource"
        for seed in range(some(150)):
            text = ntriples(generate(seed, "rdfs"))
            theirs, errors = owlrl_closure(text, "rdfs")
            r = ours(text, "rdfs")
            mine = set(r.triples())
            self.assertEqual(errors, [])
            self.assertTrue(resource_closed(r), seed)
            not_resource = {t for t in mine if not (t[1] == TYPE and t[2] == resource)}
            self.assertEqual(not_resource, {t for t in theirs if not (t[1] == TYPE and t[2] == resource)}, seed)
            # owlrl types the terms of its first round's triples: those are ours too.
            self.assertLessEqual(theirs, mine, seed)

    def test_owl_rl_entailments_and_inconsistencies_equal_owlrl(self) -> None:
        inconsistent = 0
        for seed in range(some(150)):
            text = ntriples(generate(seed, "owl-rl"))
            theirs, errors = owlrl_closure(text, "owl-rl")
            r = ours(text, "owl-rl")
            self.assertEqual(set(r.triples()), theirs, seed)
            found = r.inconsistencies()
            self.assertEqual(our_inconsistencies(found), owlrl_inconsistencies(errors), seed)
            inconsistent += bool(found)
        # The generator makes both consistent and inconsistent ontologies.
        self.assertTrue(some(20) < inconsistent < some(130), inconsistent)

    def test_changes_equal_the_differences_of_owlrl_closures(self) -> None:
        resource = RDFS + "Resource"

        def theirs(text: str, profile: ontology.Profile) -> tuple[set[Triple3], set[tuple[str, object]]]:
            triples, errors = owlrl_closure(text, profile)
            if profile == "rdfs":  # owlrl types only the terms of its first round as resources
                triples = {t for t in triples if not (t[1] == TYPE and t[2] == resource)}
            return triples, owlrl_inconsistencies(errors)

        # The axioms and assertions that come and go. Declarations, lists and restrictions stay whole:
        # owlrl reads broken ones differently.
        axioms = {RDFS + name for name in ("subClassOf", "subPropertyOf", "domain", "range")}
        axioms |= {OWL + name for name in ("equivalentClass", "equivalentProperty", "inverseOf", "disjointWith")}
        axioms |= {OWL + "sameAs", OWL + "differentFrom"}
        listed = violations = 0
        for seed in range(12):
            profile: ontology.Profile = ("rdfs", "owl-rl")[seed % 2]
            rnd = random.Random(seed)
            whole = generate(seed, profile)
            pool = sorted(
                (s, p, o) for s, p, o in whole if p in axioms or p.startswith(EX) or (p == TYPE and o.startswith(EX))
            )
            model = whole.difference(rnd.sample(pool, len(pool) // 2))
            text = ntriples(model)
            r = ontology.reasoner(rdf.parse(text, "ntriples"), profile, policy="dynamic")
            versions = [(r, model, *theirs(text, profile))]
            for _ in range(4):
                parent, model, _, _ = rnd.choice(versions)
                model = model.symmetric_difference(rnd.sample(pool, min(3, len(pool))))
                text = ntriples(model)
                g = parent.snapshot.branch()
                rdf.load_into(g, text, "ntriples")
                versions.append((parent.at(g.commit()), model, *theirs(text, profile)))
                for old, new in ((rnd.choice(versions), versions[-1]), rnd.sample(versions, 2)):
                    changes = old[0].changes(new[0])
                    sides = ((changes.added, new, old), (changes.removed, old, new))
                    for part, here, there in sides:
                        triples = {t for t in part.triples if profile != "rdfs" or t[1:] != (TYPE, resource)}
                        self.assertEqual(triples, here[2] - there[2], seed)
                        # One of owlrl's messages can stand for several of the rules' inconsistencies.
                        found = our_inconsistencies(list(part.inconsistencies))
                        self.assertLessEqual(here[3] - there[3], found, seed)
                        self.assertLessEqual(found, here[3], seed)
                        listed += len(triples)
                        violations += len(found)
        self.assertGreater(listed, 500)
        self.assertGreater(violations, 10)

    def test_literals_belong_to_the_datatypes_that_have_their_value(self) -> None:
        # Every lexical form with every datatype, and for each datatype a class of what has one of
        # its values, so that RDF triples show the types of the literals.
        lexicals = ["0", "-0", "1", "+01", "-1", "127", "128", "-129", "65536", "-9223372036854775809", "1.", ".5"]
        lexicals += ["1e3", "INF", "NaN", "true", "TRUE", "", " 1", "abc", "2024-02-29", "2023-02-29T00:00:00Z"]
        lexicals += [f"2024-02-29T{x}" for x in ("23:59:59.5", "24:00:00Z", "00:00:00-05:00", "24:00:01Z")]
        spaces = [d for d in RL_DATATYPES + MORE_DATATYPES if in_datatype(("string", ""), d) is not None]
        known = [d for d in spaces if d.startswith(XSD) and d != XSD + "date"]
        nodes = [literal(x, d) for x in lexicals for d in [*known, XSD + "anyURI"]] + ['"1"', '"1"@fr']
        t = {(f"{EX}s{i}", EX + "p", node) for i, node in enumerate(nodes)}
        for i, d in enumerate(spaces):
            t |= {(f"{EX}has{i}", OWL + "onProperty", EX + "p"), (f"{EX}has{i}", OWL + "someValuesFrom", d)}

        def types(triples: Iterable[Triple3]) -> dict[str, set[str]]:
            out: dict[str, set[str]] = {node: set() for node in nodes}
            for s, p, o in triples:
                if p == TYPE and s.startswith(EX + "s") and o.startswith(EX + "has"):
                    out[nodes[int(s.removeprefix(EX + "s"))]].add(spaces[int(o.removeprefix(EX + "has"))])
            return out

        g = rdflib.Graph()
        g.parse(data=ntriples(t), format="nt")
        values = {term(o): value_of(o) for o in g.objects() if isinstance(o, rdflib.Literal)}
        r = ours(ntriples(t), "owl-rl")
        mine = types(r.triples())
        for node, v in values.items():
            self.assertEqual(mine[node], {d for d in spaces if v and in_datatype(v, d)}, node)
        ill = {(node, d) for node, v in values.items() if not v for d in known if node.endswith(f"<{d}>")}
        self.assertEqual(set(r.inconsistencies()), {ontology.Inconsistency("dt-not-type", x) for x in ill})
        self.assertGreater(len(ill), 200)
        datatypes = {s for s, p, o in r.triples() if (p, o) == (TYPE, RDFS + "Datatype")}
        self.assertEqual(datatypes, {*RL_DATATYPES, *MORE_DATATYPES})
        # What owlrl does itself: the datatypes, the datatype a literal is written with and its
        # supertypes, and ill-typed literals. An ill-typed xsd:decimal and an empty time stop it.
        stop = {x for x in ill if x[1] == XSD + "decimal" or x[0].startswith('""')}
        for o in list(g.objects()):
            if term(o) in dict(stop):
                g.remove((None, None, o))
        semantics = owlrl.OWLRL_Semantics(g, False, False)
        semantics.closure()
        self.assertLessEqual(set(RL_DATATYPES), {str(s) for s in g.subjects(rdflib.URIRef(TYPE), rdflib.RDFS.Datatype)})
        for node, theirs in types(rdf_triples(g)).items():
            if values[node]:
                self.assertLessEqual(theirs, mine[node], node)
                self.assertTrue(theirs or node.endswith(("#anyURI>", '"', "@fr")), node)
        message = re.compile(r"Lexical value of the literal '(.*)' does not match its datatype \((.*)\)")
        found = {m.groups() for e in semantics.error_messages if (m := message.fullmatch(e))}
        wrong = {(lexical_form(node), d) for node, d in ill - stop}
        # It accepts white space and capitals, and neither the zeros and special values of
        # floating-point types nor the end of a day.
        self.assertEqual({x for x, _ in wrong - found}, {" 1", "TRUE"})
        self.assertEqual({x for x, _ in found - wrong}, {"0", "-0", "INF", "NaN", "2024-02-29T24:00:00Z"})

    def test_literals_of_one_value_are_the_same_for_every_rule(self) -> None:
        inconsistent = literals_clash = unlike = 0
        for seed in range(some(80)):
            t = generate_literals(seed)
            closure, errors = owlrl_graph(ntriples(t), "owl-rl")
            r = ours(ntriples(t), "owl-rl")
            self.assertEqual(set(r.triples()), rdf_triples(closure), seed)
            unlike += any(p == EX + "unlike" or (p, o) == (TYPE, EX + "Unlike") for _, p, o in r.triples())
            same, differ = (set(closure.subject_objects(rdflib.URIRef(OWL + p))) for p in ("sameAs", "differentFrom"))
            theirs = {m for m in owlrl_inconsistencies(errors) if m[0] != "eq-diff1"}
            theirs |= {("eq-diff1", frozenset(map(term, pair))) for pair in same & differ}
            for x, d in closure.subject_objects(rdflib.URIRef(TYPE)):
                v = value_of(x) if isinstance(x, rdflib.Literal) else None
                if v and in_datatype(v, str(d)) is False:
                    theirs.add(("dt-not-type", (term(x), str(d))))
            for x, d in ILL_TYPED.items():
                if any(o == x for _, _, o in t):
                    theirs.add(("dt-not-type", (x, d)))
            mine = our_inconsistencies(r.inconsistencies())
            if any(isinstance(a, rdflib.Literal) and isinstance(b, rdflib.Literal) for a, b in same & differ):
                # Two different literals are the same: what follows for each datatype is not listed.
                self.assertLessEqual({rule for rule, _ in mine ^ theirs}, {"eq-diff1", "dt-not-type"}, seed)
                self.assertTrue(mine <= theirs, seed)
                literals_clash += 1
            else:
                self.assertEqual(mine, theirs, seed)
            inconsistent += bool(mine)
        self.assertTrue(some(20) < inconsistent < some(75), inconsistent)
        self.assertGreater(literals_clash, some(3))
        self.assertGreater(unlike, some(10))

    def fresh_individuals(
        self, t: set[Triple3], classes: list[str], *, required: bool = True
    ) -> tuple[dict[str, tuple[set[str], bool]], set[Triple3], list[str]]:
        """owlrl's types of a fresh instance of each class, and whether the class can have none,
        with the closure and its errors, for one fresh individual per class.

        OWL 2 RL creates no individuals, so owlrl does not see that a member of ``P some D`` has a
        value in ``D``. With ``required`` every fresh individual gets, for each such restriction
        that owlrl types it with, a fresh value of its own, and so do these values in turn. A
        value that cannot exist rules out the individual that requires it. A pair of
        ``P`` and ``D`` is followed twice along one path, not for ever: that a value has such a
        value itself says more about it. Every one of these individuals exists in every model with
        an instance of the class, so what owlrl finds is so in OWL 2. The values of one class are not those of another,
        so the fresh instances cannot interact, unless owl:hasValue gives them one in common."""
        some_values = [
            (x, p, d)
            for x, q, d in sorted(t)
            if q == OWL + "someValuesFrom"
            for y, r, p in sorted(t)
            if x == y and r == OWL + "onProperty"
        ]
        fresh = {c: f"{EX}fresh{k}" for k, c in enumerate(classes)}
        # The class that an individual is there for, and the pairs on the path to it.
        owner: dict[str, tuple[str, tuple[tuple[str, str], ...]]] = {f: (c, ()) for c, f in fresh.items()}
        added = {(f, TYPE, c) for c, f in fresh.items()}
        while True:
            closure, errors = owlrl_closure(ntriples(t | added), "owl-rl")
            size = len(owner)
            for x, (c, path) in list(owner.items()) if required else []:
                for k, (restriction, p, d) in enumerate(some_values):
                    value = f"{x}v{k}"
                    if (x, TYPE, restriction) in closure and value not in owner and path.count((p, d)) < 2:
                        owner[value] = (c, (*path, (p, d)))
                        added |= {(x, p, value), (value, TYPE, d)}
            if len(owner) == size:
                break
        types: dict[str, set[str]] = {x: set() for x in owner}
        for s, p, o in closure:
            if p == TYPE and s in types:
                types[s].add(o)
        apart = [(s, o) for s, p, o in closure if p in (OWL + "disjointWith", OWL + "complementOf")]
        for x, p, members in closure:
            if p == OWL + "members" and (x, TYPE, OWL + "AllDisjointClasses") in closure:
                listed = list_items(closure, members)
                apart += [(a, b) for i, a in enumerate(listed) for b in listed[i + 1 :]]
        empty = {
            owner[x][0]
            for x, its in types.items()
            if OWL + "Nothing" in its or any(a in its and b in its for a, b in apart)
        }
        return {c: (types[f], c in empty) for c, f in fresh.items()}, closure, errors

    def test_values_that_cannot_exist_make_a_class_unsatisfiable(self) -> None:
        # The class r3 of generate(4, "owl-rl"). In every model C0 is empty, as each of its members
        # would be in C3, which is disjoint with it. A member of r3 has a value in C0, so r3 is
        # empty too. The range of p2 alone shows the same: a value of p0 is one of p2, and so in C0
        # and in C3. Without the required value owlrl finds nothing wrong with a member of r3.
        def ex(*triples: str) -> set[Triple3]:
            names = {"a": TYPE, "sub": RDFS + "subClassOf", "range": RDFS + "range"}
            names |= {"subproperty": RDFS + "subPropertyOf", "Class": OWL + "Class", "Thing": OWL + "Thing"}
            names |= {n: OWL + n for n in ("disjointWith", "onProperty", "someValuesFrom")}
            s, p, o = zip(*(line.split() for line in triples), strict=True)
            return {tuple(names.get(x, EX + x) for x in line) for line in zip(s, p, o, strict=True)}  # type: ignore[misc]

        restriction = ("r3 a Class", "r3 onProperty p0", "C0 disjointWith C3")
        for t in (
            ex(*restriction, "r3 someValuesFrom C0", "C0 sub C3"),
            ex(*restriction, "r3 someValuesFrom Thing", "p0 subproperty p2", "p2 range C0", "p2 range C3"),
        ):
            r3 = EX + "r3"
            self.assertFalse(self.fresh_individuals(t, [r3], required=False)[0][r3][1])
            self.assertTrue(self.fresh_individuals(t, [r3])[0][r3][1])
            self.assertTrue(ours(ntriples(t), "owl-rl").is_unsatisfiable(r3))

    def test_class_level_reasoning_equals_fresh_individuals_in_owlrl(self) -> None:
        # In 93 and 373 the value of a restriction is a member of the restriction itself.
        checked = unsat = 0
        for seed in [*range(some(60)), 93, 373]:
            t = generate(seed, "owl-rl", values=False)
            r = ours(ntriples(t), "owl-rl")
            classes = [c for c in r.classes() if c != OWL + "Nothing"]
            for c, (types, clash) in self.fresh_individuals(t, classes)[0].items():
                self.assertEqual(r.is_unsatisfiable(c), clash, (seed, c))
                self.assertEqual(
                    {d for d in classes if r.is_subclass(c, d)}, {d for d in classes if d in types}, (seed, c)
                )
                checked += 1
                unsat += clash
        self.assertGreater(unsat, some(10))
        self.assertGreater(checked, some(300))

    def test_class_level_reasoning_is_sound_with_values(self) -> None:
        # With owl:hasValue a fresh instance has values, whose consequences the class-level rules
        # follow only in part: what they derive must hold for a fresh instance in owlrl.
        for seed in range(some(15)):
            t = generate(seed, "owl-rl")
            r = ours(ntriples(t), "owl-rl")
            _, base = owlrl_closure(ntriples(t), "owl-rl")
            for c in r.classes():
                if c == OWL + "Nothing":
                    continue
                fresh, closure, errors = self.fresh_individuals(t, [c])
                types, clash = fresh[c]
                if r.is_unsatisfiable(c):
                    self.assertTrue(clash or set(errors) - set(base) or cardinality_clash(closure), (seed, c))
                for d in r.superclasses(c):
                    self.assertIn(d, types, (seed, c, d))


def list_items(closure: AbstractSet[Triple3], head: str) -> list[str]:
    items = []
    while head != RDF + "nil":
        firsts = [o for s, p, o in closure if s == head and p == RDF + "first"]
        rests = [o for s, p, o in closure if s == head and p == RDF + "rest"]
        if not firsts or not rests:
            return []
        items.append(firsts[0])
        head = rests[0]
    return items


def cardinality_clash(closure: set[Triple3]) -> bool:
    """Whether owlrl's closure has a fresh individual with a value it may not have."""
    zero = literal("0", NNI)
    fresh = {s for s, _, _ in closure if s.startswith(EX + "fresh")}
    on = {s: o for s, p, o in closure if p == OWL + "onProperty"}
    for s, p, o in closure:
        if p in (OWL + "maxCardinality", OWL + "maxQualifiedCardinality") and o == zero:
            on_class = next((x for y, q, x in closure if y == s and q == OWL + "onClass"), OWL + "Thing")
            for f, q, v in closure:
                if (
                    f in fresh
                    and (f, TYPE, s) in closure
                    and q == on.get(s)
                    and (on_class == OWL + "Thing" or (v, TYPE, on_class) in closure)
                ):
                    return True
    return False


class RulesOwlrlGetsWrong(unittest.TestCase):
    """prp-key, eq-diff2, eq-diff3 and prp-adp as the specification states them, on random
    ontologies: the entailments are closed under the rules and every violation is reported."""

    def test_keys_and_all_different_follow_the_specification(self) -> None:
        clashes = sames = 0
        for seed in range(60):
            t = generate(seed, "owl-rl", keys=True)
            r = ours(ntriples(t), "owl-rl")
            triples = set(r.triples())
            found = set(r.inconsistencies())
            same = {(s, o) for s, p, o in triples if p == OWL + "sameAs"}
            for c, p, head in triples:
                if p != OWL + "hasKey":
                    continue
                keys = list_items(triples, head)
                members = [s for s, q, o in triples if q == TYPE and o == c]
                for x in members:
                    for y in members:
                        values = [
                            {o for s, q, o in triples if s == x and q == k}
                            & {o for s, q, o in triples if s == y and q == k}
                            for k in keys
                        ]
                        if keys and all(values):
                            self.assertIn((x, y), same, (seed, c, x, y))
                            sames += x != y
            for x, p, head in triples:
                if (x, TYPE, OWL + "AllDifferent") in triples and p in (OWL + "members", OWL + "distinctMembers"):
                    rule = "eq-diff2" if p == OWL + "members" else "eq-diff3"
                    items = list_items(triples, head)
                    for i, a in enumerate(items):
                        for b in items[i + 1 :]:
                            if (a, b) in same:
                                self.assertIn(ontology.Inconsistency(rule, (x, a, b)), found, seed)
                                clashes += 1
                if (x, TYPE, OWL + "AllDisjointProperties") in triples and p == OWL + "members":
                    items = list_items(triples, head)
                    for i, p1 in enumerate(items):
                        for p2 in items[i + 1 :]:
                            for u, q, v in triples:
                                if q == p1 and (u, p2, v) in triples:
                                    self.assertIn(ontology.Inconsistency("prp-adp", (u, p1, p2, v)), found, seed)
                                    clashes += 1
            # Every reported violation of these rules is a real one.
            for violation in found:
                if violation.rule in ("eq-diff2", "eq-diff3"):
                    self.assertIn((violation.terms[1], violation.terms[2]), same)
        self.assertGreater(clashes, 5)
        self.assertGreater(sames, 5)


class Reasoning(unittest.TestCase):
    def setUp(self) -> None:
        self.doc = f"""PREFIX : <{EX}>
PREFIX owl: <{OWL}>
PREFIX rdfs: <{RDFS}>
:Cat rdfs:subClassOf :Mammal . :Mammal rdfs:subClassOf :Animal .
:Cat owl:disjointWith :Dog . :CatDog rdfs:subClassOf :Cat, :Dog .
:tom a :Cat ; :owns :rex . :owns rdfs:range :Dog .
"""
        self.s = rdf.parse(self.doc, "turtle", message="v1")

    def test_literal_subjects_are_not_rdf_entailments(self) -> None:
        one = literal("1", XSD + "integer")
        r = ours(ntriples({(EX + "a", EX + "p", one)}), "owl-rl")
        triple = (one, OWL + "sameAs", one)
        self.assertNotIn(triple, r)
        self.assertIsNone(r.explain(triple))

    def test_queries_for_one_class_match_all_subsumptions(self) -> None:
        for profile in ("rdfs", "owl-rl"):
            r = ontology.reasoner(self.s, profile)
            pairs = r.subsumptions()
            for c in r.classes():
                self.assertEqual(r.superclasses(c), sorted([c] + [b for a, b in pairs if a == c]))
                self.assertEqual(r.subclasses(c), sorted([c] + [a for a, b in pairs if b == c]))
            for c in (EX + "tom", EX + "unknown"):
                self.assertEqual(r.superclasses(c), [])
                self.assertEqual(r.subclasses(c), [])

    def test_queries_explanations_and_materialization(self) -> None:
        r = ontology.reasoner(self.s)
        self.assertEqual((r.profile, r.mode, r.policy), ("owl-rl", "build", "conservative"))
        self.assertEqual(r.version_id, self.s.version_id)
        self.assertTrue(r.is_subclass(EX + "Cat", EX + "Animal"))
        self.assertFalse(r.is_subclass(EX + "Animal", EX + "Cat"))
        self.assertIn((EX + "tom", TYPE, EX + "Animal"), r)
        self.assertIn(rdf.Triple(EX + "rex", TYPE, EX + "Dog"), r.inferred())
        self.assertNotIn((EX + "tom", TYPE, EX + "Dog"), r)
        others: list[object] = ["not a triple", None, 3, (), (EX + "tom", TYPE), (EX + "tom", TYPE, None), (1, 2, 3)]
        others += [(EX + "tom", TYPE, EX + "Animal", None), [EX + "tom", TYPE, EX + "Animal"], cg.diff(self.s, self.s)]
        for other in others:
            self.assertNotIn(other, r)
        self.assertEqual(r.unsatisfiable_classes(), [EX + "CatDog"])
        self.assertEqual(r.inconsistencies(), [])
        self.assertEqual(r.superclasses(EX + "Cat"), [EX + "Animal", EX + "Cat", EX + "Mammal"])
        steps = r.explain((EX + "tom", TYPE, EX + "Animal"))
        assert steps is not None
        self.assertEqual(steps[0].fact, (EX + "tom", TYPE, EX + "Animal"))
        self.assertEqual(steps[0].rule, "cax-sco")
        self.assertTrue(all(s.kind in ("asserted", "axiom", "inferred") for s in steps))
        self.assertTrue(any(s.kind == "asserted" and s.fact == (EX + "tom", TYPE, EX + "Cat") for s in steps))
        self.assertIsNone(r.explain((EX + "tom", TYPE, EX + "Dog")))
        why = r.explain_unsatisfiable(EX + "CatDog")
        assert why is not None
        self.assertEqual((why[0].relation, why[0].rule), ("unsat", "class:cax-dw"))
        with self.assertRaises(TypeError):
            r.explain("abc")  # type: ignore[arg-type]
        m = r.materialize("materialized")
        self.assertEqual(m.parent_id, self.s.version_id)
        change = cg.diff(self.s, m)
        self.assertEqual(len(change.edge_attr_changes), len(r.inferred()))
        self.assertEqual(m.parallel_edge(EX + "rex", EX + "Dog", TYPE), (1, {"inferred": True}))
        self.assertIn("attr:inferred true", rdf.serialize(m, "turtle"))
        self.assertTrue(repr(r).startswith("Reasoner(profile='owl-rl'"))
        stats = r.stats
        self.assertEqual(stats["mode"], "build")
        self.assertGreater(stats["inserted_facts"], 0)
        rdfs = ontology.reasoner(self.s, "rdfs")
        self.assertIn((EX + "tom", TYPE, RDFS + "Resource"), rdfs)
        self.assertEqual(rdfs.unsatisfiable_classes(), [])
        self.assertIsNone(rdfs.explain_unsatisfiable(EX + "CatDog"))

    def test_inconsistencies_and_their_explanations(self) -> None:
        s = rdf.parse(self.doc + f":felix a <{EX}Cat>, <{EX}Dog> .", "turtle")
        r = ontology.reasoner(s)
        self.assertIn(ontology.Inconsistency("cax-dw", (EX + "felix", EX + "Cat", EX + "Dog")), r.inconsistencies())
        steps = r.explain_inconsistency(r.inconsistencies()[0])
        assert steps is not None
        self.assertEqual(steps[0].relation, "inconsistent")
        self.assertIsNone(r.explain_inconsistency(ontology.Inconsistency("cax-dw", (EX + "x",))))

    def test_versions_policies_and_errors(self) -> None:
        g = self.s.branch()
        rdf.load_into(g, self.doc + f":kitty a <{EX}Cat> .", "turtle")
        v2 = g.commit("v2")
        r = ontology.reasoner(self.s)
        moved = r.at(v2)
        self.assertEqual(moved.mode, "incremental")
        self.assertIn((EX + "kitty", TYPE, EX + "Animal"), moved)
        self.assertNotIn((EX + "kitty", TYPE, EX + "Animal"), r)
        rdf.load_into(g, self.doc.replace(":Mammal rdfs:subClassOf :Animal .", ""), "turtle")
        v3 = g.commit("v3")
        rebuilt = moved.at(v3)
        self.assertEqual(rebuilt.mode, "rebuild")
        self.assertIn("snapshot facts deleted", str(rebuilt.stats["reason"]))
        dynamic = moved.with_policy("dynamic").at(v3)
        self.assertEqual(dynamic.mode, "incremental")
        self.assertEqual(dynamic.triples(), ontology.reasoner(v3).triples())
        with self.assertRaises(cg.LineageError):
            r.at(rdf.parse(self.doc, "turtle"))
        with self.assertRaises(cg.LineageError):
            moved.at(self.s)
        # The feeds compare any two versions of one reasoner, whatever their policies.
        kitty = (EX + "kitty", TYPE, EX + "Animal")
        self.assertIn(kitty, r.changes(moved).added.triples)
        self.assertEqual(moved.changes(dynamic), moved.changes(rebuilt))
        self.assertIn(kitty, moved.changes(dynamic).removed.triples)
        nothing = ontology.Entailments((), (), ())
        self.assertEqual(dynamic.changes(rebuilt), ontology.EntailmentChanges(v3.version_id, nothing, nothing))
        for other in (ontology.reasoner(self.s, "rdfs"), ontology.reasoner(self.s, graph="urn:other")):
            with self.assertRaisesRegex(cg.IndexMismatchError, "different profiles or read different graphs"):
                r.changes(other)
        with self.assertRaises(cg.LineageError):
            r.changes(ontology.reasoner(rdf.parse(self.doc, "turtle")))
        with self.assertRaisesRegex(TypeError, "other must be a Reasoner, not Snapshot"):
            r.changes(v3)  # type: ignore[arg-type]
        simple = cg.Graph(directed=True)
        simple.add_node("a")
        with self.assertRaises(cg.GraphKindError):
            ontology.reasoner(simple.commit())
        with self.assertRaisesRegex(cg.InvalidValueError, "profile"):
            ontology.reasoner(self.s, "owl-dl")  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            ontology.reasoner(self.s, policy="eager")  # type: ignore[arg-type]
        with self.assertRaises(cg.LimitExceededError):
            ontology.reasoner(self.s, max_facts=10)

    def test_ontology_and_data_in_the_graphs_of_a_dataset(self) -> None:
        def kb(data: str) -> str:
            prefixes, axioms = self.doc.split(":Cat", 1)
            onto, _ = axioms.split(":tom")
            return f"{prefixes} <urn:onto> {{ :Cat{onto} }} <urn:data> {{ {data} }} :rex a :Dog ."

        g = cg.Graph(directed=True, multigraph=True)
        rdf.load_into(g, kb(":tom a :Cat ."), "trig")
        v1 = g.commit("v1")
        rdf.load_into(g, kb(":tom a :Cat . :kitty a :Cat ."), "trig")
        v2 = g.commit("v2")
        animal = EX + "Animal"
        onto = ontology.reasoner(v1, graph="urn:onto")
        self.assertEqual(onto.graph, "urn:onto")
        self.assertTrue(onto.is_subclass(EX + "Cat", animal))
        self.assertNotIn((EX + "tom", TYPE, EX + "Cat"), onto)
        self.assertEqual(onto.at(v2).stats["changed_facts"], 0)
        both = ontology.reasoner(v1, graph=["urn:onto", "urn:data"])
        self.assertEqual(both.graph, ("urn:data", "urn:onto"))
        self.assertIn((EX + "tom", TYPE, animal), both)
        self.assertNotIn((EX + "rex", TYPE, EX + "Dog"), both)
        moved = both.at(v2)
        self.assertEqual((moved.mode, moved.graph), ("incremental", both.graph))
        self.assertIn((EX + "kitty", TYPE, animal), moved)
        self.assertEqual(moved.triples(), ontology.reasoner(v2, graph=both.graph).triples())
        self.assertIsNone(ontology.reasoner(v1).graph)
        # Inferred triples go to the graph that is read, or to a given one.
        made = onto.materialize("closure")
        self.assertEqual({q.graph for q in rdf.quads(made)}, {None, "urn:onto", "urn:data"})
        self.assertEqual(rdf.triples(made, "urn:data"), rdf.triples(v1, "urn:data"))
        self.assertEqual(len(rdf.triples(made, "urn:onto")), len(onto.triples()))
        with self.assertRaisesRegex(cg.InvalidValueError, "several graphs"):
            both.materialize()
        for graph in ("urn:closure", None):
            made = both.materialize("closure", graph=graph)
            self.assertEqual({*rdf.triples(v1, graph), *both.inferred()}, {*rdf.triples(made, graph)})
            self.assertEqual(made.message, "closure")
        with self.assertRaisesRegex(cg.InvalidValueError, "a graph name must be"):
            ontology.reasoner(v1, graph=["urn:onto", '"urn:data"'])
        with self.assertRaisesRegex(cg.InvalidValueError, "at least one graph"):
            ontology.reasoner(v1, graph=())

    def assert_changes(self, old: ontology.Reasoner, new: ontology.Reasoner) -> None:
        """The feed lists what only one of the versions lists, in its order."""
        changes = old.changes(new)
        self.assertEqual(changes.version_id, new.version_id)
        for part, here, there in ((changes.added, new, old), (changes.removed, old, new)):
            for listed, mine, others in (
                (part.triples, here.triples(), set(there.triples())),
                (part.unsatisfiable_classes, here.unsatisfiable_classes(), set(there.unsatisfiable_classes())),
                (part.inconsistencies, here.inconsistencies(), set(there.inconsistencies())),
            ):
                self.assertEqual(listed, tuple(x for x in mine if x not in others))

    def test_incremental_reasoning_equals_fresh_reasoning(self) -> None:
        rnd = random.Random(5)
        pool = sorted(generate_literals(3) | generate_literals(4))
        for profile in ("rdfs", "owl-rl"):
            current: set[Triple3] = set(rnd.sample(pool, min(30, len(pool))))
            base = rdf.parse(ntriples(current), "ntriples")
            dynamic = ontology.reasoner(base, profile, policy="dynamic")
            conservative = ontology.reasoner(base, profile)
            tip = base
            versions = [dynamic]
            for _ in range(8):
                for _ in range(3):
                    if rnd.random() < 0.6:
                        current.add(rnd.choice(pool))
                    elif current:
                        current.discard(rnd.choice(sorted(current)))
                g = tip.branch()
                rdf.load_into(g, ntriples(current), "ntriples")
                tip = g.commit()
                fresh = ontology.reasoner(tip, profile)
                dynamic, conservative = dynamic.at(tip), conservative.at(tip)
                for old in (versions[-1], rnd.choice(versions)):
                    self.assert_changes(old, dynamic)
                    self.assert_changes(conservative, old)
                # A version on another branch.
                g = tip.branch()
                rdf.load_into(g, ntriples(set(rnd.sample(sorted(current), len(current) // 2))), "ntriples")
                self.assert_changes(dynamic.at(g.commit()), rnd.choice(versions))
                versions.append(dynamic)
                for r in (dynamic, conservative):
                    self.assertEqual(r.triples(), fresh.triples())
                    self.assertEqual(r.unsatisfiable_classes(), fresh.unsatisfiable_classes())
                    self.assertEqual(r.inconsistencies(), fresh.inconsistencies())
                    self.assertEqual(r.equivalent_classes(), fresh.equivalent_classes())

    def test_rules_table(self) -> None:
        owl = ontology.rules("owl-rl")
        names = [r.name for r in owl]
        for table, rules in {
            "OWL 2 RL table 4": [
                "eq-ref",
                "eq-sym",
                "eq-trans",
                "eq-rep-s",
                "eq-rep-p",
                "eq-rep-o",
                "eq-diff1",
                "eq-diff2",
                "eq-diff3",
            ],
            "OWL 2 RL table 8": ["dt-type1", "dt-type2", "dt-eq", "dt-diff", "dt-not-type"],
        }.items():
            self.assertEqual([r.name for r in owl if r.table == table], rules)
        self.assertEqual(len([n for n in names if not n.startswith("class:")]), 78)
        self.assertEqual([r.name for r in owl if not r.covered], [])
        rdfs = ontology.rules("rdfs")
        self.assertEqual([r.name for r in rdfs if not r.covered], ["rdfD1", "rdfs1", "axiomatic triples"])
        # The documentation lists every rule with the same coverage.
        doc = (DOCS / "ontology.md").read_text(encoding="utf-8")
        rows = dict(re.findall(r"^\| `([^`]+)` \| ([^|]+) \|", doc, flags=re.MULTILINE))
        for rule in owl + rdfs:
            self.assertIn(rule.name, rows, rule.name)
            self.assertEqual(rows[rule.name].strip().startswith("covered"), rule.covered, rule.name)

    def test_reasoners_are_shared_across_threads(self) -> None:
        r = ontology.reasoner(self.s)
        expected = r.triples()
        results: list[bool] = []

        def work() -> None:
            for _ in range(20):
                results.append(r.triples() == expected and r.is_subclass(EX + "Cat", EX + "Animal"))

        threads = [threading.Thread(target=work) for _ in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(results, [True] * 80)


def coherent(a: cg.Snapshot, b: cg.Snapshot, kept: list[ontology.Correspondence]) -> bool:
    """Whether the kept correspondences make no class unsatisfiable that a and b leave
    satisfiable, from fresh reasoners."""
    union = rdf.serialize(a, "ntriples") + rdf.serialize(b, "ntriples")
    before = set(ontology.reasoner(rdf.parse(union, "ntriples")).unsatisfiable_classes())
    extra = "".join(f"<{s}> <{p}> <{o}> .\n" for s, p, o in (c.triple() for c in kept))
    after = set(ontology.reasoner(rdf.parse(union + extra, "ntriples")).unsatisfiable_classes())
    return after <= before


class Alignment(unittest.TestCase):
    def test_generated_pairs_are_aligned_and_scored(self) -> None:
        pair = ontology.generate_pair(11, classes=50)
        again = ontology.generate_pair(11, classes=50)
        self.assertEqual(
            (pair.a.content_digest(), pair.b.content_digest(), pair.reference),
            (again.a.content_digest(), again.b.content_digest(), again.reference),
        )
        self.assertNotEqual(pair.b.content_digest(), ontology.generate_pair(12, classes=50).b.content_digest())
        found = ontology.align(pair.a, pair.b)
        self.assertEqual(found, ontology.align(pair.a, pair.b))
        e = ontology.evaluate(found, pair.reference)
        self.assertGreaterEqual(e.f1, 0.8, e)
        self.assertEqual(e.true_positives + e.false_negatives, len(pair.reference))
        self.assertTrue(all(c.source.startswith("http://example.org/a/") for c in found))
        self.assertTrue(all(c.matcher in ("label", "synonym", "lexical", "structural") for c in found))
        self.assertTrue(all(0.6 <= c.confidence <= 1.0 for c in found))
        clean = ontology.generate_pair(11, classes=50, label_noise=0.0)
        self.assertGreaterEqual(ontology.evaluate(ontology.align(clean.a, clean.b), clean.reference).f1, 0.97)
        self.assertEqual(ontology.evaluate([], []), ontology.Evaluation(1.0, 1.0, 1.0, 0, 0, 0))
        self.assertEqual(ontology.evaluate([("x:a", "x:b")], [("x:a", "x:b", "=", 0.2)]).f1, 1.0)
        with self.assertRaises(cg.InvalidValueError):
            ontology.generate_pair(1, label_noise=2.0)
        with self.assertRaises(cg.InvalidValueError):
            ontology.align(pair.a, pair.b, threshold=1.5)

    def test_correspondences_are_triples(self) -> None:
        c = ontology.Correspondence("http://a/x", "http://b/y")
        self.assertEqual(c.triple(), rdf.Triple("http://a/x", OWL + "equivalentClass", "http://b/y"))
        narrower = c._replace(relation="<", kind="property")
        self.assertEqual(narrower.triple(), rdf.Triple("http://a/x", RDFS + "subPropertyOf", "http://b/y"))
        broader = c._replace(relation=">")
        self.assertEqual(broader.triple(), rdf.Triple("http://b/y", RDFS + "subClassOf", "http://a/x"))
        self.assertEqual(broader.triple("skos").predicate, "http://www.w3.org/2004/02/skos/core#narrowMatch")
        # A typo is an error, not another axiom.
        relations: list[dict[str, Any]] = [{"relation": r} for r in ("==", "!=", "x", "", "≡", None)]
        kinds: list[dict[str, Any]] = [{"kind": k} for k in ("Class", "individual", "", None)]
        vocabularies: list[Any] = ["owl", "skos"]
        for wrong in relations + kinds:
            for vocabulary in vocabularies:
                with self.subTest(wrong=wrong, vocabulary=vocabulary), self.assertRaises(cg.InvalidValueError):
                    c._replace(**wrong).triple(vocabulary)
            if None not in wrong.values():
                with self.subTest(wrong=wrong), self.assertRaises(cg.InvalidValueError):
                    ontology.evaluate([c._replace(**wrong)], [])
        for other in ("rdf", "OWL", "", None):
            with self.subTest(vocabulary=other), self.assertRaises(cg.InvalidValueError):
                c.triple(other)  # type: ignore[arg-type]

    def test_correspondences_are_checked_wherever_they_are_given(self) -> None:
        empty = rdf.parse("", "nt")
        uses: list[Callable[[Any], object]] = [
            lambda alignment: ontology.evaluate(alignment, []),
            lambda alignment: ontology.evaluate([], alignment),
            lambda alignment: ontology.repair(empty, empty, alignment),
            lambda alignment: ontology.integrate(empty, empty, alignment),
        ]
        for i, use in enumerate(uses):
            # Some of these have no float, and some no decimal text.
            for confidence in (math.nan, math.inf, -math.inf, 10**400, -(10**400), 10**5000, -(10**5000)):
                message = r"^a confidence is in \[0, 1\], not (nan|-?inf)$"
                with self.subTest(use=i, message=message), self.assertRaisesRegex(cg.InvalidValueError, message):
                    use([("x:a", "x:b", "=", confidence)])
            for wrong in ([("x:a", "x:b", "=", True)], [("x:a", "x:b", "=", "1")], [("x:a", 1)], ["ab"], "ab", [1], 1):
                with self.subTest(use=i, wrong=wrong), self.assertRaises(TypeError):
                    use(wrong)

    def test_correspondences_relate_absolute_iris(self) -> None:
        a = rdf.parse(f"<urn:A> a <{OWL}Class> .", "turtle")
        b = rdf.parse(f"<urn:B> a <{OWL}Class> .", "turtle")
        vocabularies: tuple[Literal["owl", "skos"], ...] = ("owl", "skos")

        def next_version() -> int:
            return int(a.branch().commit().version_id.split(":")[1])

        before = next_version()
        for end in ("", "relative", "urn:A<", "urn:A B", "urn:A\n", "_:b", '"x"', "<<( urn:a urn:p urn:b )>>"):
            for c in (ontology.Correspondence(end, "urn:B"), ontology.Correspondence("urn:A", end)):
                with self.subTest(end=end, source=c.source), self.assertRaises(cg.InvalidValueError):
                    ontology.repair(a, b, [c])
                for vocabulary in vocabularies:
                    with self.subTest(end=end, vocabulary=vocabulary), self.assertRaises(cg.InvalidValueError):
                        c.triple(vocabulary)
                    for fix in (True, False):
                        with self.subTest(end=end, repair=fix), self.assertRaises(cg.InvalidValueError):
                            ontology.integrate(a, b, [c], vocabulary=vocabulary, repair=fix)
        self.assertEqual(next_version(), before + 1)  # nothing was committed
        # An absolute IRI may be one that no ontology mentions.
        merged = ontology.integrate(a, b, [("urn:unknown", "urn:B")])
        self.assertEqual(merged.report["written"], 1)
        self.assertIn("urn:unknown", rdf.serialize(merged.snapshot, "turtle"))

    def test_ontologies_with_an_edge_that_is_no_triple_are_refused(self) -> None:
        good = rdf.parse(f"<urn:A> a <{OWL}Class> .", "turtle")
        g = good.branch()
        g.add_node("Penguin")
        g.add_parallel_edge("urn:A", "Penguin", key=RDFS + "subClassOf")
        bad = g.commit()
        for a, b in ((good, bad), (bad, good)):
            for use in (
                lambda a, b: ontology.align(a, b),
                lambda a, b: ontology.repair(a, b, []),
                lambda a, b: ontology.integrate(a, b, []),
                lambda a, b: ontology.integrate(a, b, [], repair=False),
            ):
                with self.assertRaisesRegex(cg.InvalidValueError, '"Penguin" is not an RDF term'):
                    use(a, b)

    def test_a_confidence_of_a_subclass_is_the_number_it_stores(self) -> None:
        called: list[str] = []
        own_int, own_float = overriding(int, called), overriding(float, called)
        source = rdf.parse(f"PREFIX : <{EX}> PREFIX owl: <{OWL}>\n:A a owl:Class .", "turtle")
        target = rdf.parse(f"PREFIX : <{EX}> PREFIX owl: <{OWL}>\n:B a owl:Class .", "turtle")

        def written(confidence: float) -> object:
            c = ontology.Correspondence(EX + "A", EX + "B", "=", confidence)
            s, p, o = c.triple()
            return ontology.integrate(source, target, [c]).snapshot.parallel_edge(s, o, p)[1]["confidence"]

        for own, plain in ((own_float(0.75), 0.75), (own_int(1), 1), (own_int(0), 0)):
            with self.subTest(plain=plain):
                self.assertEqual(written(own), plain)
        for own, shown in ((own_int(10**400), "inf"), (own_int(-(10**400)), "-inf"), (own_float("nan"), "nan")):
            message = rf"^a confidence is in \[0, 1\], not {shown}$"
            with self.subTest(shown), self.assertRaisesRegex(cg.InvalidValueError, message):
                written(own)
        self.assertEqual(called, [])


class Repairs(unittest.TestCase):
    def setUp(self) -> None:
        self.a = rdf.parse(
            f"PREFIX : <{EX}> PREFIX owl: <{OWL}>\n"
            ":X1 a owl:Class ; owl:disjointWith :X2, :X3 . :X2 a owl:Class . :X3 a owl:Class .",
            "turtle",
        )
        self.b = rdf.parse(f"PREFIX : <{EX}> PREFIX owl: <{OWL}>\n:Z a owl:Class .", "turtle")
        self.alignment = [
            ontology.Correspondence(EX + "X1", EX + "Z", "=", 0.9),
            ontology.Correspondence(EX + "X2", EX + "Z", "=", 0.5),
            ontology.Correspondence(EX + "X3", EX + "Z", "=", 0.5),
        ]

    def test_exact_and_greedy_repairs(self) -> None:
        exact = ontology.repair(self.a, self.b, self.alignment)
        self.assertEqual((exact.method, exact.optimal, exact.loss), ("exact", True, 0.9))
        self.assertEqual([r.correspondence for r in exact.removed], [self.alignment[0]])
        self.assertEqual(sorted(exact.unsatisfiable), [EX + "X1", EX + "X2", EX + "X3", EX + "Z"])
        for removal in exact.removed:
            self.assertTrue(removal.conflicts)
            for conflict in removal.conflicts:
                self.assertIn(removal.correspondence, conflict.correspondences)
                self.assertEqual(conflict.explanation[0].relation, "unsat")
                self.assertIn(removal.correspondence.triple(), [s.fact for s in conflict.explanation])
        self.assertTrue(coherent(self.a, self.b, list(exact.kept)))
        greedy = ontology.repair(self.a, self.b, self.alignment, method="greedy")
        self.assertEqual((greedy.method, greedy.optimal, greedy.loss), ("greedy", False, 1.0))
        self.assertTrue(coherent(self.a, self.b, list(greedy.kept)))
        auto = ontology.repair(self.a, self.b, self.alignment, exact_limit=1)
        self.assertEqual(auto.method, "greedy")
        self.assertIn("exact_limit", str(auto.reason))
        with self.assertRaises(cg.LimitExceededError):
            ontology.repair(self.a, self.b, self.alignment, method="exact", exact_limit=1)
        with self.assertRaises(cg.InvalidValueError):
            ontology.repair(self.a, self.b, [(EX + "X1", EX + "Z", "=", 1.5)])
        with self.assertRaises(cg.InvalidValueError):
            ontology.repair(self.a, self.b, [(EX + "X1", EX + "Z", "~")])
        with self.assertRaises(TypeError):
            ontology.repair(self.a, self.b, [(EX + "X1", EX + "Z", "=", "high")])
        with self.assertRaises(cg.InvalidValueError):
            ontology.repair(self.a, self.b, self.alignment, method="optimal")  # type: ignore[arg-type]

    def test_limits_of_the_reasoner_and_of_its_updates(self) -> None:
        def integrated(*args: Any, **limits: Any) -> Any:
            return ontology.integrate(*args, **limits).repair

        updates = ontology.repair(self.a, self.b, self.alignment).updates
        for run in (ontology.repair, integrated):
            enough = run(self.a, self.b, self.alignment, max_updates=updates)
            self.assertEqual((enough.method, enough.updates, enough.reason), ("exact", updates, None))
            fewer = run(self.a, self.b, self.alignment, max_updates=updates - 1)
            self.assertEqual((fewer.method, fewer.loss), ("greedy", 1.0))
            self.assertEqual(fewer.reason, f"the exact search exceeded max_updates ({updates - 1})")
            refused: tuple[dict[str, Any], ...] = (
                {"max_facts": 1},
                {"max_work": 1},
                {"max_updates": updates - 1, "method": "exact"},
            )
            for limits in refused:
                with self.subTest(limits), self.assertRaises(cg.LimitExceededError):
                    run(self.a, self.b, self.alignment, **limits)

    def test_exact_repairs_are_minimal_against_enumeration(self) -> None:
        rnd = random.Random(2)
        repaired = 0
        for _ in range(6):
            names = [f"{EX}a{i}" for i in range(4)] + [f"{EX}b{i}" for i in range(3)]
            sides = (names[:4], names[4:])
            docs = []
            for side in sides:
                lines = [f"<{c}> <{TYPE}> <{OWL}Class> ." for c in side]
                for k in range(1, len(side)):
                    lines.append(f"<{side[k]}> <{RDFS}subClassOf> <{side[rnd.randrange(k)]}> .")
                x, y = rnd.sample(side, 2)
                lines.append(f"<{x}> <{OWL}disjointWith> <{y}> .")
                docs.append(rdf.parse("\n".join(lines), "ntriples"))
            a, b = docs
            alignment: list[ontology.Correspondence] = []
            while len(alignment) < 5:
                c = ontology.Correspondence(
                    rnd.choice(sides[0]), rnd.choice(sides[1]), rnd.choice(["=", "=", "<", ">"]), rnd.randint(1, 9) / 10
                )
                if all(d.triple() != c.triple() for d in alignment):
                    alignment.append(c)
            r = ontology.repair(a, b, alignment)
            self.assertTrue(r.optimal)
            best: tuple[float, int] | None = None
            for mask in range(1 << len(alignment)):
                removed = [c for i, c in enumerate(alignment) if mask >> i & 1]
                kept = [c for i, c in enumerate(alignment) if not mask >> i & 1]
                key = (round(sum(c.confidence for c in removed), 6), len(removed))
                if (best is None or key < best) and coherent(a, b, kept):
                    best = key
            assert best is not None
            self.assertEqual((round(r.loss, 6), len(r.removed)), best)
            self.assertTrue(coherent(a, b, list(r.kept)))
            repaired += bool(r.removed)
        self.assertGreater(repaired, 1)


class Integrations(unittest.TestCase):
    def test_two_ontologies_in_the_graphs_of_a_dataset(self) -> None:
        pair = ontology.generate_pair(4, classes=30, disjointness=0.8)
        a, b = (rdf.serialize(s, "ntriples") for s in (pair.a, pair.b))
        rest = "<urn:x> <urn:p> <urn:y> ."
        s = rdf.parse(f"<urn:a> {{ {a} }} <urn:b> {{ {b} }} <urn:other> {{ {rest} }} {rest}", "trig")
        graphs: dict[str, Any] = {"left_graph": "urn:a", "right_graph": "urn:b"}
        found = ontology.align(s, s, threshold=0.4, **graphs)
        self.assertEqual(found, ontology.align(pair.a, pair.b, threshold=0.4))
        self.assertEqual(ontology.align(s, s), [])
        self.assertEqual(ontology.align(s, s, left_graph="urn:a", right_graph="urn:none"), [])
        several = ontology.align(s, s, left_graph=[None, "urn:a"], right_graph=("urn:b", "urn:other"), threshold=0.4)
        self.assertEqual(several, found)
        fix = ontology.repair(s, s, found, **graphs)
        self.assertEqual(fix, ontology.repair(pair.a, pair.b, found))
        self.assertTrue(fix.removed)

        expected = ontology.integrate(pair.a, pair.b, found)
        everything = set(rdf.triples(expected.snapshot))
        for graph, held in (("urn:a", set(rdf.triples(pair.a))), ("urn:new", set()), (None, set(rdf.triples(s)))):
            out = ontology.integrate(s, s, found, graph=graph, **graphs)
            self.assertEqual(set(rdf.triples(out.snapshot, graph)), everything | held)
            self.assertEqual(out.snapshot.parent_id, s.version_id)
            self.assertEqual((out.repair, out.correspondences), (expected.repair, expected.correspondences))
            for other in {None, "urn:a", "urn:b", "urn:other"} - {graph}:
                self.assertEqual(rdf.triples(out.snapshot, other), rdf.triples(s, other))
            if graph is not None:
                self.assertEqual(out.taxonomy.content_digest(), expected.taxonomy.content_digest())
                self.assertEqual({**out.report, "triples": 0}, {**expected.report, "triples": 0})
        # The graph of the first ontology is the default.
        self.assertEqual(
            ontology.integrate(s, s, found, **graphs).snapshot.content_digest(),
            ontology.integrate(s, s, found, graph="urn:a", **graphs).snapshot.content_digest(),
        )
        with self.assertRaisesRegex(cg.InvalidValueError, "several graphs"):
            ontology.integrate(s, s, found, left_graph=[None, "urn:a"], right_graph="urn:b")
        # Without right_graph, the named graphs of b come along; with None, they do not.
        for options, others in ((dict[str, Any](), {"urn:a", "urn:b", "urn:other"}), ({"right_graph": None}, set())):
            both = ontology.integrate(pair.a, s, [], **options).snapshot
            self.assertEqual({q.graph for q in rdf.quads(both)}, {None} | others)
        wrong: Any
        for wrong, message in (("", "a graph name must be"), ([], "at least one graph")):
            for name in ("left_graph", "right_graph"):
                with self.assertRaisesRegex(cg.InvalidValueError, message):
                    ontology.align(s, s, **{name: wrong})
                with self.assertRaisesRegex(cg.InvalidValueError, message):
                    ontology.repair(s, s, [], **{name: wrong})
                with self.assertRaisesRegex(cg.InvalidValueError, message):
                    ontology.integrate(s, s, [], **{name: wrong})
        with self.assertRaisesRegex(cg.InvalidValueError, "a graph name must be"):
            ontology.integrate(s, s, [], graph='"text"')

    def test_integration_keeps_provenance_through_rdf(self) -> None:
        pair = ontology.generate_pair(4, classes=30)
        found = ontology.align(pair.a, pair.b)
        out = ontology.integrate(pair.a, pair.b, found, provenance="unit test", message="merged")
        self.assertEqual(out.snapshot.parent_id, pair.a.version_id)
        self.assertEqual(out.snapshot.message, "merged")
        assert out.repair is not None
        self.assertEqual(len(out.correspondences) + len(out.repair.removed), len(found))
        self.assertEqual(out.report["written"], len(out.correspondences))
        self.assertEqual(out.report["unsatisfiable"], [])
        c = out.correspondences[0]
        s, p, o = c.triple()
        _, attrs = out.snapshot.parallel_edge(s, o, p)
        self.assertEqual(attrs, {"confidence": c.confidence, "matcher": c.matcher, "provenance": "unit test"})
        # SPARQL finds each correspondence with its provenance, as one pattern.
        attr = "PREFIX attr: <https://yoichiozaki.github.io/chronograph/attr#>"
        about = "attr:confidence ?confidence ; attr:matcher ?matcher ; attr:provenance ?from"
        rows = sparql.query(out.snapshot, f"{attr} SELECT * {{ ?a ?relation ?b {{| {about} |}} }}")
        assert isinstance(rows, sparql.Solutions)
        self.assertEqual(rows.variables, ("a", "relation", "b", "confidence", "matcher", "from"))
        expected = {(*c.triple(), rdf.literal(c.confidence), rdf.literal(c.matcher)) for c in out.correspondences}
        self.assertEqual({row[:5] for row in rows.rows}, expected)
        self.assertEqual((len(rows), set(rows.column("from"))), (len(expected), {rdf.literal("unit test")}))
        # The annotations survive Turtle and N-Triples.
        for fmt in ("turtle", "ntriples"):
            text = rdf.serialize(out.snapshot, fmt)
            self.assertEqual(rdf.parse(text, fmt).content_digest(), out.snapshot.content_digest())
        self.assertIn('attr:provenance "unit test"', rdf.serialize(out.snapshot, "turtle"))
        # The taxonomy is a DAG without transitive edges whose nodes hold their members.
        t = out.taxonomy
        self.assertEqual(cg.algorithms.transitive_reduction(t).edges(), t.edges())
        members = [m for n in t.nodes() for m in t.node_attrs(n)["members"]]  # type: ignore[union-attr]
        self.assertEqual(len(members), len(set(members)))
        self.assertEqual(out.report["groups"], t.node_count)
        merged = [n for n in t.nodes() if t.node_attrs(n)["ontologies"] == ["a", "b"]]
        self.assertEqual(len(merged), out.report["merged_groups"])
        r = ontology.reasoner(out.snapshot)
        for n in merged:
            group = t.node_attrs(n)["members"]
            assert isinstance(group, list)
            self.assertIn(sorted(group), r.equivalent_classes())
        skos = ontology.integrate(pair.a, pair.b, found, vocabulary="skos", repair=False)
        self.assertIsNone(skos.repair)
        self.assertEqual(skos.report["merged_groups"], 0)
        with self.assertRaises(cg.InvalidValueError):
            ontology.integrate(pair.a, pair.b, found, vocabulary="rdf")  # type: ignore[arg-type]

    @unittest.skipIf(rdflib is None, "rdflib is not installed")
    def test_ontologies_are_merged_as_rdflib_merges_documents(self) -> None:
        from rdflib.compare import isomorphic

        forms = [
            "[] a :Person .",
            "[] a :Person ; :knows [ a :Person ] .",
            ":Cat rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :eats ; owl:someValuesFrom :Fish ] .",
            ":Pet owl:unionOf ( :Cat [ owl:complementOf :Wild ] ) .",
            "_:x :knows _:x .",
            ":Cat :eats :Fish .",
        ]
        prefixes = f"PREFIX : <{EX}> PREFIX owl: <{OWL}> PREFIX rdfs: <{RDFS}> "
        rnd = random.Random(436)
        shared = 0
        for _ in range(20):
            docs = [prefixes + "\n".join(rnd.choices(forms, k=rnd.randrange(1, 6))) for _ in range(2)]
            merged = rdflib.Graph()  # every document has blank nodes of its own
            for doc in docs:
                merged.parse(data=doc, format="turtle")
            a, b = (rdf.parse(doc, "turtle") for doc in docs)
            out = ontology.integrate(a, b, [])
            ours = rdflib.Graph().parse(data=rdf.serialize(out.snapshot, "ntriples"), format="nt")
            self.assertTrue(isomorphic(ours, merged), docs)
            self.assertEqual(out.report["triples"], len(merged))
            labels = [{n for n in s.nodes() if n.startswith("_:")} for s in (a, b)]
            shared += len(labels[0] & labels[1])
        self.assertGreater(shared, 20)

    def test_a_class_and_a_property_correspondence_never_lose_evidence(self) -> None:
        # The IRIs are classes and properties at once, which SKOS does not tell apart.
        a, b = (
            rdf.parse(
                f'<http://ex/{x}> a <{rdf.OWL}Class>, <{rdf.OWL}ObjectProperty> ; <{rdf.RDFS}label> "Unit" .',
                "turtle",
            )
            for x in "AB"
        )
        cls, prop = ontology.align(a, b)
        self.assertEqual((cls.kind, prop.kind), ("class", "property"))
        for vocabulary, written in (("owl", 2), ("skos", 1)):
            out = ontology.integrate(a, b, [cls, prop], vocabulary=vocabulary)  # type: ignore[arg-type]
            self.assertEqual(out.report["written"], written)
            self.assertEqual(len(out.snapshot.edge_attrs("http://ex/A", "http://ex/B")), written)
        reviewed = prop._replace(confidence=0.7, matcher="manual")
        self.assertEqual(ontology.integrate(a, b, [cls, reviewed]).report["written"], 2)
        with self.assertRaisesRegex(cg.InvalidValueError, "different evidence.*0.700, manual"):
            ontology.integrate(a, b, [cls, reviewed], vocabulary="skos")

    def test_rules_of_ones_own_take_part_in_the_fixpoint(self) -> None:
        doc = f"""PREFIX : <{EX}> PREFIX owl: <{OWL}> PREFIX rdfs: <{RDFS}>
            :ann :parent :bob . :bob :brother :carl . :uncle rdfs:range :Uncle .
            :Uncle owl:disjointWith :Child ."""
        rules = f"""@prefix e: <{EX}>.
            @rule "uncle" t(X, e:uncle, Z) :- t(X, e:parent, Y), t(Y, e:brother, Z).
            t(X, rdf:type, e:Child) :- triple(X, e:parent, _)."""
        s = rdf.parse(doc, "turtle")
        r = ontology.reasoner(s, rules=rules)
        self.assertEqual((r.own_rules, ontology.reasoner(s).own_rules), (rules, None))
        self.assertIn((EX + "carl", TYPE, EX + "Uncle"), r)
        steps = r.explain((EX + "carl", TYPE, EX + "Uncle"))
        assert steps is not None
        self.assertEqual(steps[0].rule, "prp-rng")
        self.assertIn("uncle", [x.rule for x in steps])
        child = r.explain((EX + "ann", TYPE, EX + "Child"))
        assert child is not None
        self.assertEqual((child[0].relation, child[0].rule), ("triple", "rule 2"))
        self.assertEqual(ontology.reasoner(r.materialize()).triples(), r.triples())
        # A violation of the profile that only the rules together with it make.
        g = s.branch()
        rdf.load_into(g, doc + " :carl :parent :dora .", "turtle")
        for policy in ("conservative", "dynamic"):
            moved = r.with_policy(policy).at(g.commit("Carl is a child"))
            self.assertEqual(moved.mode, "incremental")
            self.assertEqual([i.rule for i in moved.inconsistencies()], ["cax-dw"])
            self.assertEqual(moved.triples(), ontology.reasoner(moved.snapshot, rules=rules).triples())
        with self.assertRaisesRegex(cg.IndexMismatchError, "different rules of one's own"):
            r.changes(ontology.reasoner(s))
        # Positions are characters of the rules.
        with self.assertRaisesRegex(cg.QuerySyntaxError, 'Datalog syntax error at position 5: .*"node"') as e:
            ontology.reasoner(s, rules="//é\n node(X) :- t(X, _, _).")
        self.assertEqual(e.exception.position, 5)
        with self.assertRaisesRegex(cg.QuerySyntaxError, "not stratifiable"):
            ontology.reasoner(s, rules="t(X, <urn:q>, X) :- t(X, _, _), not t(X, <urn:q>, _).")
        with self.assertRaises(TypeError):
            ontology.reasoner(s, rules=["t(X, X, X) :- t(X, _, _)."])  # type: ignore[arg-type]

    def test_rules_of_ones_own_read_types_and_differences_of_literals(self) -> None:
        prefixes = f"PREFIX owl: <{OWL}> PREFIX xsd: <{rdf.XSD}> "
        number = "t(X, <urn:is>, <urn:num>) :- triple(X, <urn:p>, V), t(V, rdf:type, xsd:integer)."
        two = """t(X, <urn:is>, <urn:two>) :- triple(X, <urn:p>, V), triple(X, <urn:p>, W),
            t(V, owl:differentFrom, W)."""
        # Data, the rule, what it derives, and a triple that does not matter.
        note = "xsd:integer <urn:note> <urn:x>"
        inverse = "owl:differentFrom owl:inverseOf <urn:r>"
        for values, rule, made, expected, unrelated in (
            ("1", number, "urn:num", True, note),
            ('"1"^^xsd:byte', number, "urn:num", True, note),
            ("1.5", number, "urn:num", False, note),
            ("1, 2", two, "urn:two", True, inverse),
            ("1, 1.0", two, "urn:two", False, inverse),
        ):
            s = rdf.parse(f"{prefixes} <urn:a> <urn:p> {values} .", "turtle")
            for policy in ("dynamic", "conservative"):
                with self.subTest(values=values, policy=policy):
                    r = ontology.reasoner(s, rules=rule, policy=policy)
                    self.assertEqual(("urn:a", "urn:is", made) in r, expected)
                    g = s.branch()
                    for edit in ("INSERT", "DELETE"):
                        sparql.update(g, f"{prefixes} {edit} DATA {{ {unrelated} }}")
                        r = r.at(g.commit())
                        self.assertEqual(("urn:a", "urn:is", made) in r, expected)
        # From one value to two, and back.
        g = rdf.parse("<urn:a> <urn:p> 1, 1.0 .", "turtle").branch()
        r = ontology.reasoner(g.commit(), rules=two, policy="dynamic")
        for old, new, expected in (("1.0", "2.0", True), ("2.0", "1.0", False)):
            sparql.update(g, f"DELETE DATA {{ <urn:a> <urn:p> {old} }}; INSERT DATA {{ <urn:a> <urn:p> {new} }}")
            r = r.at(g.commit())
            self.assertEqual((r.mode, ("urn:a", "urn:is", "urn:two") in r), ("incremental", expected))


if __name__ == "__main__":
    unittest.main()
