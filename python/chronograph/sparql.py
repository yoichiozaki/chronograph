"""SPARQL 1.1: queries over snapshots that hold RDF, and updates of workspaces.

Queries read the RDF mapping of :mod:`chronograph.rdf` directly: terms are node IDs (an IRI as
it is, ``_:label`` for a blank node, the canonical N-Triples form of a literal), named graphs
are the graph part of edge keys, and annotations stored as edge attributes are queried as the
reifier triples :func:`chronograph.rdf.serialize` writes for them. Without ``ORDER BY`` the
order of solutions is still deterministic: it depends only on the query, its options and the
content of the snapshot. See ``docs/sparql.md``.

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
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from typing import Any, TypeAlias

from chronograph import rdf
from chronograph._errors import InvalidValueError
from chronograph._native import Graph, Snapshot, _sparql_query, _sparql_update

__all__ = [
    "Param",
    "QueryResult",
    "Solutions",
    "Triples",
    "UpdateResult",
    "query",
    "to_json",
    "update",
]

Param: TypeAlias = "str | rdf.NativeValue"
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
        """Every value of ``variable`` (``KeyError`` if it is not projected)."""
        if variable not in self.variables:
            raise KeyError(variable)
        i = self.variables.index(variable)
        return [row[i] for row in self.rows]

    def value(self) -> str | None:
        """The only value of a result with one row and one variable (``ValueError``
        otherwise)."""
        if len(self.rows) != 1 or len(self.variables) != 1:
            raise ValueError(f"expected one row and one variable, got {len(self.rows)} x {len(self.variables)}")
        return self.rows[0][0]

    def to_json(self) -> str:
        """The solutions in the SPARQL 1.1 Query Results JSON Format."""
        bindings = [{v: _json_term(t) for v, t in zip(self.variables, row, strict=True) if t is not None} for row in self.rows]
        return json.dumps(
            {"head": {"vars": list(self.variables)}, "results": {"bindings": bindings}},
            ensure_ascii=False,
            separators=(",", ":"),
        )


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
        if format.lower() in ("ntriples", "nt", "n-triples", "application/n-triples"):
            return "".join(f"{_nt(t.subject)} <{t.predicate}> {_nt(t.object)} .\n" for t in self.triples)
        return rdf.serialize(self.to_snapshot(), format, prefixes=prefixes)


QueryResult: TypeAlias = "Solutions | bool | Triples"
"""What :func:`query` returns: :class:`Solutions` for ``SELECT``, ``bool`` for ``ASK``,
:class:`Triples` for ``CONSTRUCT`` and ``DESCRIBE``."""


@dataclass(frozen=True)
class UpdateResult:
    """What an update request changed: the operations it ran and the quads (triples in a graph)
    it removed and added."""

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
    """Runs a SPARQL 1.1 query on a snapshot that holds RDF (a directed multigraph, see
    :mod:`chronograph.rdf`).

    ``params`` binds variables (names without ``?``) before evaluation: their values form the
    initial solution of the outermost group pattern, as if it started with ``VALUES``. A
    ``str`` value is a node ID; other values become literals (:func:`chronograph.rdf.literal`).
    ``base`` resolves relative IRIs. ``now`` is the value of ``NOW()`` (Chronograph never reads
    a clock, so ``NOW()`` without it is an error); a naive :class:`~datetime.datetime` has no
    time zone. ``seed`` makes ``RAND()``, ``UUID()`` and ``STRUUID()`` reproducible sequences.
    ``max_solutions`` bounds the solutions any step may hold
    (:class:`~chronograph.LimitExceededError` beyond it).

    Returns :class:`Solutions` (``SELECT``), ``bool`` (``ASK``) or :class:`Triples`
    (``CONSTRUCT``, ``DESCRIBE``). :class:`~chronograph.QuerySyntaxError` (with ``.position``,
    a character index) for malformed or invalid queries, :class:`~chronograph.GraphKindError`
    for a snapshot that is not a directed multigraph, :class:`~chronograph.InvalidValueError`
    for unsupported features (``SERVICE``, and ``REGEX`` / ``REPLACE`` until the regular
    expression engine shared with SHACL lands) and data that is not RDF.
    """
    bindings = [_param(k, v) for k, v in (params or {}).items()]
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
    raise InvalidValueError("CONSTRUCT and DESCRIBE results are graphs, not result sets: use Triples.serialize")


def update(
    graph: Graph,
    text: str,
    *,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: int = 0,
    max_solutions: int | None = None,
) -> UpdateResult:
    """Runs a SPARQL 1.1 Update request on a workspace that holds RDF (a directed multigraph),
    all or nothing: on error ``graph`` and its pending changes are unchanged. Each operation
    reads the workspace as the operations before it left it. Supported: ``INSERT DATA``,
    ``DELETE DATA``, ``DELETE WHERE``, ``DELETE`` / ``INSERT ... WHERE`` (with ``WITH`` and
    ``USING``), ``CLEAR``, ``DROP``, ``CREATE``, ``ADD``, ``MOVE`` and ``COPY``; ``LOAD`` is
    refused (it would fetch a document) unless ``SILENT``. The workspace stays under the RDF
    mapping: blank nodes get the labels loading the resulting dataset would give, and
    annotations fold into edge attributes where they can. Options and errors as for
    :func:`query`."""
    if isinstance(now, datetime.datetime):
        now = now.isoformat()
    operations, deleted, inserted = _sparql_update(graph, text, base, now, seed, max_solutions)
    return UpdateResult(operations, deleted, inserted)
