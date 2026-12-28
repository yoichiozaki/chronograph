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
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from typing import SupportsIndex, TypeAlias

from chronograph import rdf
from chronograph._errors import InvalidValueError
from chronograph._interop import _exact_id, _text
from chronograph._native import (
    Graph,
    Snapshot,
    _sparql_boolean,
    _sparql_query,
    _sparql_solutions,
    _sparql_update,
    _watched,
)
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
    :func:`chronograph.rdf.term` and :func:`chronograph.rdf.value` decode the values.

    Solutions can come from elsewhere too, to be written in a results format:
    :class:`~chronograph.InvalidValueError` for a name that no variable can have or that comes
    twice, a row that does not have one value for each variable and a string that is no node ID."""

    variables: tuple[str, ...]
    rows: tuple[tuple[str | None, ...], ...]

    def __len__(self) -> int:
        return len(self.rows)

    def __iter__(self) -> Iterator[dict[str, str]]:
        variables = [*map(_exact_id, self.variables)]
        for row in self.rows:
            yield {v: t for v, t in zip(variables, row, strict=True) if t is not None}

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
        return _sparql_solutions(self.variables, self.rows, "json")

    def to_csv(self) -> str:
        """The solutions in the SPARQL 1.1 CSV format: a header line with the variables, then
        one line per solution, every line ending in CRLF. Values are plain strings: IRIs and
        lexical forms without datatype or language, ``_:label`` for a blank node,
        ``<<( s p "o" )>>`` for a triple term, nothing for an unbound variable. The format cannot
        tell them apart; :meth:`to_tsv` can."""
        return _sparql_solutions(self.variables, self.rows, "csv")

    def to_tsv(self) -> str:
        """The solutions in the SPARQL 1.1 TSV format: a header line with the variables (with
        ``?``), then one line per solution, terms in the syntax of Turtle, nothing for an unbound
        variable. Every term can be read back exactly."""
        return _sparql_solutions(self.variables, self.rows, "tsv")

    def to_xml(self) -> str:
        """The solutions in the SPARQL Query Results XML Format.
        :class:`~chronograph.InvalidValueError` for a value with a character that no XML 1.0
        document can hold (most control characters)."""
        return _sparql_solutions(self.variables, self.rows, "xml")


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
        format = _text("format", format)
        if format.lower() in ("ntriples", "nt", "n-triples", "application/n-triples"):
            triples = _watched(self.triples)
            return "".join(f"{_nt(t.subject)} <{_exact_id(t.predicate)}> {_nt(t.object)} .\n" for t in triples)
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
    node_id = _exact_id(node_id)
    if node_id.startswith(('"', "_:", "<<(")):
        return node_id
    return f"<{node_id}>"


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
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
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
    bindings = [_param(k, v) for k, v in rdf._entries("params", params)]
    if isinstance(now, datetime.datetime):
        now = now.isoformat()
    kind, a, b = _sparql_query(snapshot, text, bindings, base, now, seed, max_solutions)
    if kind == "select":
        return Solutions(tuple(a), tuple(b))
    if kind == "ask":
        return bool(a)
    return Triples(tuple(rdf.Triple(*t) for t in _watched(a)))


def to_json(result: Solutions | bool) -> str:
    """The result of a ``SELECT`` or ``ASK`` query in the SPARQL 1.1 Query Results JSON
    Format. :class:`~chronograph.InvalidValueError` for :class:`Triples`, which are a graph (see
    :meth:`Triples.serialize`)."""
    if isinstance(result, bool):
        return _sparql_boolean(result, "json")
    if isinstance(result, Solutions):
        return result.to_json()
    raise _no_result_set(result)


def to_xml(result: Solutions | bool) -> str:
    """The result of a ``SELECT`` or ``ASK`` query in the SPARQL Query Results XML Format (see
    :meth:`Solutions.to_xml`). :class:`~chronograph.InvalidValueError` for :class:`Triples`,
    which are a graph (see :meth:`Triples.serialize`)."""
    if isinstance(result, bool):
        return _sparql_boolean(result, "xml")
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
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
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
