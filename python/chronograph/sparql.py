"""SPARQL 1.1 with the triple terms and annotations of SPARQL 1.2: queries over snapshots that
hold RDF, and updates of workspaces.

Queries read the RDF mapping of :mod:`chronograph.rdf` directly: terms are node IDs (an IRI as
it is, ``_:label`` for a blank node, the canonical N-Triples form of a literal or a triple term),
named graphs are the graph part of edge keys, and annotations stored as edge attributes are queried
as the reifier triples :func:`chronograph.rdf.serialize` writes for them
(``?s ?p ?o {| :source ?x |}`` matches both). Without ``ORDER BY`` the order of solutions is still
deterministic: it depends only on the query, its options and the content of the snapshot. See
``docs/sparql.md``.

Example::

    from chronograph import rdf, sparql

    s = rdf.parse('<http://ex/a> <http://ex/knows> <http://ex/b> .', "nt")
    rows = sparql.query(s, "SELECT ?who { <http://ex/a> <http://ex/knows>+ ?who }")
    assert list(rows) == [{"who": "http://ex/b"}]
"""

from __future__ import annotations

import datetime
import decimal
import json
import re
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from typing import Any, TypeAlias

from chronograph import rdf
from chronograph._errors import InvalidValueError
from chronograph._native import Graph, Snapshot, _sparql_query, _sparql_update
from chronograph._query import _index

__all__ = [
    "Param",
    "QueryResult",
    "Solutions",
    "Triples",
    "UpdateResult",
    "query",
    "to_json",
    "to_xml",
    "update",
]

Param: TypeAlias = str | rdf.NativeValue
"""A parameter value: a node ID (``str``), or a Python value that :func:`chronograph.rdf.literal`
turns into a literal (``int``, ``float``, ``bool``, :class:`~decimal.Decimal`,
:class:`~datetime.date`, :class:`~datetime.datetime`)."""


@dataclass(frozen=True)
class Solutions:
    """The solutions of a ``SELECT`` query: the projected variables (without ``?``) and one row
    per solution, each value the node ID of an RDF term or ``None`` for an unbound variable.
    Iterating yields one ``{variable: node ID}`` dict per row, without the unbound variables.
    :func:`chronograph.rdf.term` and :func:`chronograph.rdf.value` decode the values."""

    variables: tuple[str, ...]
    rows: tuple[tuple[str | None, ...], ...]

    def __len__(self) -> int:
        return len(self.rows)

    def __iter__(self) -> Iterator[dict[str, str]]:
        for row in self.rows:
            yield {v: t for v, t in zip(self.variables, row, strict=True) if t is not None}

    def column(self, variable: str) -> list[str | None]:
        """Every value of ``variable``, named without ``?`` (:class:`~chronograph.NotFoundError`, a
        ``KeyError``, if it is not projected)."""
        i = _index(self.variables, variable, "variable")
        return [row[i] for row in self.rows]

    def value(self) -> str | None:
        """The only value of a result with one row and one variable
        (:class:`~chronograph.InvalidValueError`, a ``ValueError``, otherwise)."""
        if len(self.rows) != 1 or len(self.variables) != 1:
            raise InvalidValueError(f"expected one row and one variable, got {len(self.rows)} x {len(self.variables)}")
        return self.rows[0][0]

    def to_json(self) -> str:
        """The solutions in the SPARQL 1.1 Query Results JSON Format."""
        bindings = [
            {v: _json_term(t) for v, t in zip(self.variables, row, strict=True) if t is not None} for row in self.rows
        ]
        return json.dumps(
            {"head": {"vars": list(self.variables)}, "results": {"bindings": bindings}},
            ensure_ascii=False,
            separators=(",", ":"),
        )

    def to_csv(self) -> str:
        """The solutions in the SPARQL 1.1 CSV format: a header line with the variables, then
        one line per solution, every line ending in CRLF. Values are plain strings: IRIs and
        lexical forms without datatype or language, ``_:label`` for a blank node,
        ``<<( s p "o" )>>`` for a triple term, nothing for an unbound variable. The format cannot
        tell them apart; :meth:`to_tsv` can."""
        lines = [self.variables, *(["" if t is None else _plain(t) for t in row] for row in self.rows)]
        return "".join(",".join(map(_csv_field, line)) + "\r\n" for line in lines)

    def to_tsv(self) -> str:
        """The solutions in the SPARQL 1.1 TSV format: a header line with the variables (with
        ``?``), then one line per solution, terms in the syntax of Turtle, nothing for an unbound
        variable. Every term can be read back exactly."""
        lines = [[f"?{v}" for v in self.variables], *(["" if t is None else _turtle(t) for t in r] for r in self.rows)]
        return "".join("\t".join(line) + "\n" for line in lines)

    def to_xml(self) -> str:
        """The solutions in the SPARQL Query Results XML Format.
        :class:`~chronograph.InvalidValueError` for a value with a character that no XML 1.0
        document can hold (most control characters)."""
        head = "".join(f'<variable name="{_xml(v, _ATTRIBUTE)}"/>' for v in self.variables)
        results = "".join(
            "\n<result>"
            + "".join(
                f'<binding name="{_xml(v, _ATTRIBUTE)}">{_xml_term(t)}</binding>'
                for v, t in zip(self.variables, row, strict=True)
                if t is not None
            )
            + "</result>"
            for row in self.rows
        )
        return _xml_document(head, f"<results>{results}\n</results>")


@dataclass(frozen=True)
class Triples:
    """The triples of a ``CONSTRUCT`` or ``DESCRIBE`` query, without duplicates, in the order
    they were first produced."""

    triples: tuple[rdf.Triple, ...]

    def __len__(self) -> int:
        return len(self.triples)

    def __iter__(self) -> Iterator[rdf.Triple]:
        return iter(self.triples)

    def to_snapshot(self, message: str = "") -> Snapshot:
        """The triples as the root snapshot of a new lineage, under the RDF mapping (stable
        blank node labels, annotations folded)."""
        return rdf.parse(self.serialize("ntriples"), "ntriples", message=message)

    def serialize(self, format: rdf.Format | str = "turtle", *, prefixes: Mapping[str, str] | None = None) -> str:
        """The triples as an RDF document (see :func:`chronograph.rdf.serialize`)."""
        rdf._entries("prefixes", prefixes)
        if not isinstance(format, str):
            raise TypeError(f"format must be a str, not {type(format).__name__}")
        if format.lower() in ("ntriples", "nt", "n-triples", "application/n-triples"):
            return "".join(f"{_nt(t.subject)} <{t.predicate}> {_nt(t.object)} .\n" for t in self.triples)
        return rdf.serialize(self.to_snapshot(), format, prefixes=prefixes)


QueryResult: TypeAlias = Solutions | bool | Triples
"""What :func:`query` returns: :class:`Solutions` for ``SELECT``, ``bool`` for ``ASK``,
:class:`Triples` for ``CONSTRUCT`` and ``DESCRIBE``."""


@dataclass(frozen=True)
class UpdateResult:
    """What an update request changed: the operations it ran, and the quads (triples in a graph)
    that each of them removed from the dataset and added to it, summed over the operations. A quad
    that one operation deletes and inserts again counts as neither."""

    operations: int
    deleted: int
    inserted: int


def _nt(node_id: str) -> str:
    """The N-Triples form of a term from its node ID."""
    if node_id.startswith(('"', "_:", "<<(")):
        return node_id
    return f"<{node_id}>"


def _json_term(node_id: str) -> dict[str, Any]:
    t = rdf.term(node_id)
    if t.kind == "iri":
        return {"type": "uri", "value": t.value}
    if t.kind == "blank":
        return {"type": "bnode", "value": t.value}
    if t.kind == "triple":
        assert t.subject is not None and t.predicate is not None and t.object is not None
        return {
            "type": "triple",
            "value": {
                "subject": _json_term(t.subject),
                "predicate": _json_term(t.predicate),
                "object": _json_term(t.object),
            },
        }
    out: dict[str, Any] = {"type": "literal", "value": t.value}
    if t.language is not None:
        out["xml:lang"] = t.language
        if t.direction is not None:
            out["its:dir"] = t.direction
    elif t.datatype != rdf.XSD + "string":
        out["datatype"] = t.datatype
    return out


def _plain(node_id: str) -> str:
    """A term as a string of the CSV format."""
    t = rdf.term(node_id)
    if t.kind != "triple":
        return t.value if t.kind == "literal" else node_id
    # The parts are fields of their own, and a literal is always in quotation marks there. A triple term
    # inside is not quoted again: `<<( )>>` holds it together.
    assert t.subject is not None and t.predicate is not None and t.object is not None
    kind, text = rdf.term(t.object).kind, _plain(t.object)
    last = _quoted(text) if kind == "literal" else text if kind == "triple" else _csv_field(text)
    return f"<<( {_csv_field(t.subject)} {_csv_field(t.predicate)} {last} )>>"


def _quoted(text: str) -> str:
    return '"' + text.replace('"', '""') + '"'


def _csv_field(text: str) -> str:
    return _quoted(text) if re.search('[",\r\n]', text) else text


_BARE = {
    rdf.XSD + "integer": re.compile(r"[+-]?[0-9]+"),
    rdf.XSD + "decimal": re.compile(r"[+-]?[0-9]*\.[0-9]+"),
    rdf.XSD + "double": re.compile(r"[+-]?([0-9]+(\.[0-9]*)?|\.[0-9]+)[eE][+-]?[0-9]+"),
}
"""The numbers that Turtle reads without quotes, by datatype."""


def _turtle(node_id: str) -> str:
    """A term in the syntax of Turtle, on one line."""
    t = rdf.term(node_id)
    if t.kind == "iri":
        return f"<{node_id}>"
    bare = _BARE.get(t.datatype or "") if t.kind == "literal" else None
    return t.value if bare and bare.fullmatch(t.value) else node_id


_TEXT = str.maketrans({"&": "&amp;", "<": "&lt;", ">": "&gt;", "\r": "&#13;"})
# XML readers turn white space in attributes into spaces.
_ATTRIBUTE = _TEXT | str.maketrans({'"': "&quot;", "\t": "&#9;", "\n": "&#10;"})
_NOT_XML = re.compile("[\x00-\x08\x0b\x0c\x0e-\x1f\ufffe\uffff]")


def _xml(text: str, table: dict[int, str]) -> str:
    if bad := _NOT_XML.search(text):
        raise InvalidValueError(
            f"XML 1.0 has no way to write the character U+{ord(bad[0]):04X}; use the JSON or the TSV results format"
        )
    return text.translate(table)


def _xml_term(node_id: str) -> str:
    t = rdf.term(node_id)
    if t.kind == "iri":
        return f"<uri>{_xml(t.value, _TEXT)}</uri>"
    if t.kind == "blank":
        return f"<bnode>{_xml(t.value, _TEXT)}</bnode>"
    if t.kind == "triple":
        assert t.subject is not None and t.predicate is not None and t.object is not None
        parts = (("subject", t.subject), ("predicate", t.predicate), ("object", t.object))
        return f"<triple>{''.join(f'<{name}>{_xml_term(part)}</{name}>' for name, part in parts)}</triple>"
    attributes = ""
    if t.language is not None:
        attributes = f' xml:lang="{t.language}"' + (f' its:dir="{t.direction}"' if t.direction else "")
    elif t.datatype is not None and t.datatype != rdf.XSD + "string":
        attributes = f' datatype="{_xml(t.datatype, _ATTRIBUTE)}"'
    return f"<literal{attributes}>{_xml(t.value, _TEXT)}</literal>"


def _xml_document(head: str, body: str) -> str:
    its = ' xmlns:its="http://www.w3.org/2005/11/its" its:version="2.0"' if ' its:dir="' in body else ""
    return (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        f'<sparql xmlns="http://www.w3.org/2005/sparql-results#"{its}>\n<head>{head}</head>\n{body}\n</sparql>\n'
    )


def _param(name: str, value: Param) -> tuple[str, str]:
    if not isinstance(name, str):
        raise TypeError(f"parameter names must be str, not {type(name).__name__}")
    if isinstance(value, str):
        return name, value
    if isinstance(value, bool | int | float | decimal.Decimal | datetime.date):
        return name, rdf.literal(value)
    raise TypeError(f"no RDF term for a parameter value of type {type(value).__name__}")


def query(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, Param] | None = None,
    *,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: int = 0,
    max_solutions: int | None = None,
) -> QueryResult:
    """Runs a SPARQL query on a snapshot that holds RDF (a directed multigraph, see
    :mod:`chronograph.rdf`).

    ``params`` binds variables (``x``, or ``?x`` as in a query) before evaluation: their values form
    the initial solution of the outermost group pattern, as if it started with ``VALUES``. A
    ``str`` value is a node ID; other values become literals (:func:`chronograph.rdf.literal`).
    ``base`` resolves relative IRIs. ``now`` is the value of ``NOW()`` (Chronograph never reads
    a clock, so ``NOW()`` without it is an error); a naive :class:`~datetime.datetime` has no
    time zone. ``seed`` makes ``RAND()``, ``UUID()`` and ``STRUUID()`` reproducible sequences.
    ``max_solutions`` bounds the solutions any step may produce
    (:class:`~chronograph.LimitExceededError` beyond it); a step stops when ``LIMIT``, ``ASK`` or
    ``EXISTS`` needs no more.

    Returns :class:`Solutions` (``SELECT``), ``bool`` (``ASK``) or :class:`Triples`
    (``CONSTRUCT``, ``DESCRIBE``). :class:`~chronograph.QuerySyntaxError` (with ``.position``,
    a character index) for malformed or invalid queries, :class:`~chronograph.GraphKindError`
    for a snapshot that is not a directed multigraph, :class:`~chronograph.InvalidValueError`
    for unsupported features (``SERVICE``), names in ``params`` that no query can write, and where a
    pattern reads a parallel edge that is no triple or attributes that are no annotation, whatever
    the query returns.
    """
    bindings = [_param(k, v) for k, v in rdf._entries("params", params).items()]
    if isinstance(now, datetime.datetime):
        now = now.isoformat()
    kind, a, b = _sparql_query(snapshot, text, bindings, base, now, seed, max_solutions)
    if kind == "select":
        return Solutions(tuple(a), tuple(b))
    if kind == "ask":
        return bool(a)
    return Triples(tuple(rdf.Triple(*t) for t in a))


def to_json(result: Solutions | bool) -> str:
    """The result of a ``SELECT`` or ``ASK`` query in the SPARQL 1.1 Query Results JSON
    Format. :class:`~chronograph.InvalidValueError` for :class:`Triples`, which are a graph (see
    :meth:`Triples.serialize`)."""
    if isinstance(result, bool):
        return json.dumps({"head": {}, "boolean": result}, separators=(",", ":"))
    if isinstance(result, Solutions):
        return result.to_json()
    raise _no_result_set(result)


def to_xml(result: Solutions | bool) -> str:
    """The result of a ``SELECT`` or ``ASK`` query in the SPARQL Query Results XML Format (see
    :meth:`Solutions.to_xml`). :class:`~chronograph.InvalidValueError` for :class:`Triples`,
    which are a graph (see :meth:`Triples.serialize`)."""
    if isinstance(result, bool):
        return _xml_document("", f"<boolean>{str(result).lower()}</boolean>")
    if isinstance(result, Solutions):
        return result.to_xml()
    raise _no_result_set(result)


def _no_result_set(result: object) -> Exception:
    if isinstance(result, Triples):
        return InvalidValueError("CONSTRUCT and DESCRIBE results are graphs, not result sets: use Triples.serialize")
    return TypeError(f"result must be Solutions or a bool, not {type(result).__name__}")


def update(
    graph: Graph,
    text: str,
    *,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: int = 0,
    max_solutions: int | None = None,
) -> UpdateResult:
    """Runs a SPARQL Update request on a workspace that holds RDF (a directed multigraph),
    all or nothing: on error ``graph`` and its pending changes are unchanged. Each operation
    reads the workspace as the operations before it left it. Supported: ``INSERT DATA``,
    ``DELETE DATA``, ``DELETE WHERE``, ``DELETE`` / ``INSERT ... WHERE`` (with ``WITH`` and
    ``USING``), ``CLEAR``, ``DROP``, ``CREATE``, ``ADD``, ``MOVE`` and ``COPY``; ``LOAD`` is
    refused (it would fetch a document) unless ``SILENT``. The triples of the workspace stay under
    the RDF mapping: blank nodes get the labels loading the resulting dataset would give, and
    annotations fold into edge attributes where they can. Everything that RDF does not see stays as
    it is: weights, attributes of nodes, nodes without triples and edges that are no triples; a
    blank node with such data, or connected to one that has some, keeps its label.
    Options and errors as for :func:`query`."""
    if isinstance(now, datetime.datetime):
        now = now.isoformat()
    operations, deleted, inserted = _sparql_update(graph, text, base, now, seed, max_solutions)
    return UpdateResult(operations, deleted, inserted)
