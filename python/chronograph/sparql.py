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
    rows = sparql.select(s, "SELECT ?who { <http://ex/a> <http://ex/knows>+ ?who }")
    assert list(rows) == [{"who": "http://ex/b"}]
"""

from __future__ import annotations

import datetime
import decimal
from collections.abc import Callable, Iterable, Iterator, Mapping
from dataclasses import dataclass
from typing import Any, NoReturn, SupportsIndex, TypeAlias

from chronograph import rdf
from chronograph._errors import InvalidValueError
from chronograph._interop import _exact_id, _text
from chronograph._native import (
    Graph,
    Snapshot,
    _sparql_boolean,
    _sparql_explain,
    _sparql_query,
    _sparql_query_history,
    _sparql_read_results,
    _sparql_solutions,
    _sparql_update,
    _standing_sparql,
    _StandingSparql,
    _watched,
)
from chronograph._query import QueryPlan, _index, _plan
from chronograph._standing import QueryHistory, _history
from chronograph._types import Mode, Policy, StandingSparqlStats

__all__ = [
    "Param",
    "QueryChanges",
    "QueryResult",
    "Solutions",
    "StandingQuery",
    "Triples",
    "UpdateResult",
    "ask",
    "construct",
    "explain",
    "query",
    "query_history",
    "read_results",
    "select",
    "standing_query",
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
    name: str = _exact_id(node_id)
    if name.startswith(('"', "_:", "<<(")):
        return name
    return f"<{name}>"


def _param(name: str, value: Param) -> tuple[str, str]:
    if not isinstance(name, str):
        raise TypeError(f"parameter names must be str, not {type(name).__name__}")
    if isinstance(value, str):
        return name, value
    if isinstance(value, bool | int | float | decimal.Decimal | datetime.date):
        return name, rdf.literal(value)
    raise TypeError(f"no RDF term for a parameter value of type {type(value).__name__}")


def _given(
    params: Mapping[str, Param] | None, now: datetime.datetime | str | None
) -> tuple[list[tuple[str, str]], str | None]:
    """``params`` and ``now`` as the native functions take them."""
    bindings = [_param(k, v) for k, v in rdf._entries("params", params)]
    return bindings, now.isoformat() if isinstance(now, datetime.datetime) else now


def query(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, Param] | None = None,
    *,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
    service: Callable[[str, str], Solutions] | None = None,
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

    ``service(iri, query)`` answers the ``SERVICE`` patterns: it gets the IRI of the service and the text
    of a ``SELECT`` query, and returns its :class:`Solutions` (:func:`read_results` reads what an
    endpoint sends). The query has the values that are bound already as ``VALUES``, for at most 100
    solutions at a time. An exception of the function ends the query and comes out as it is; for
    ``SERVICE SILENT`` it counts as one solution without bindings. Without a function ``SERVICE`` is an
    error, or with ``SILENT`` such a solution.

    Returns :class:`Solutions` (``SELECT``), ``bool`` (``ASK``) or :class:`Triples`
    (``CONSTRUCT``, ``DESCRIBE``). :class:`~chronograph.QuerySyntaxError` (with ``.position``,
    a character index) for malformed or invalid queries, :class:`~chronograph.GraphKindError`
    for a snapshot that is not a directed multigraph, :class:`~chronograph.InvalidValueError`
    for ``SERVICE`` without ``service``, names in ``params`` that no query can write, and where a
    pattern reads a parallel edge that is no triple or attributes that are no annotation, whatever
    the query returns.
    """
    return _query(snapshot, text, params, base, now, seed, max_solutions, service, None)


def _query(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, Param] | None,
    base: str | None,
    now: datetime.datetime | str | None,
    seed: SupportsIndex,
    max_solutions: SupportsIndex | None,
    service: Callable[[str, str], Solutions] | None,
    form: str | None,
) -> QueryResult:
    bindings, now = _given(params, now)
    _callable("service", service)
    kind, a, b = _sparql_query(snapshot, text, bindings, base, now, seed, max_solutions, service, form)
    if kind == "graph":
        return Triples(tuple(rdf.Triple(*t) for t in _watched(a)))
    return _result(kind, a, b)


def _callable(name: str, function: object) -> None:
    if function is not None and not callable(function):
        raise TypeError(f"{name} must be callable, not {type(function).__name__}")


def _result(kind: str, a: Any, b: Any) -> Solutions | bool:
    return bool(a) if kind == "ask" else Solutions(tuple(a), tuple(b))


def select(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, Param] | None = None,
    *,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
    service: Callable[[str, str], Solutions] | None = None,
) -> Solutions:
    """Run a ``SELECT`` with the arguments of :func:`query`.
    Raise :class:`~chronograph.InvalidValueError` for another query form."""
    result = _query(snapshot, text, params, base, now, seed, max_solutions, service, "SELECT")
    assert isinstance(result, Solutions)
    return result


def ask(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, Param] | None = None,
    *,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
    service: Callable[[str, str], Solutions] | None = None,
) -> bool:
    """Run an ``ASK`` with the arguments of :func:`query`.
    Raise :class:`~chronograph.InvalidValueError` for another query form."""
    result = _query(snapshot, text, params, base, now, seed, max_solutions, service, "ASK")
    assert isinstance(result, bool)
    return result


def construct(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, Param] | None = None,
    *,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
    service: Callable[[str, str], Solutions] | None = None,
) -> Triples:
    """Run a ``CONSTRUCT`` with the arguments of :func:`query`.
    Raise :class:`~chronograph.InvalidValueError` for another query form."""
    result = _query(snapshot, text, params, base, now, seed, max_solutions, service, "CONSTRUCT")
    assert isinstance(result, Triples)
    return result


def explain(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, Param] | None = None,
    *,
    run: bool = False,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
    service: Callable[[str, str], Solutions] | None = None,
) -> QueryPlan:
    """How :func:`query` answers ``text`` on ``snapshot``: the order of the triple patterns, how
    each finds its triples and how many there are. ``print`` the plan to read it. The query itself
    does not run, unless ``run`` is true: then every step also has the number of solutions that it
    gave and of triples that it read. Neither way changes or keeps anything that a later query sees.

    The other parameters are those of :func:`query`, and so are the errors; without ``run`` only
    those for a query that is refused before it runs. ``service`` too is called only if ``run`` is
    true. See ``docs/slow-queries.md``.
    """
    bindings = [_param(k, v) for k, v in rdf._entries("params", params)]
    if isinstance(now, datetime.datetime):
        now = now.isoformat()
    _callable("service", service)
    return _plan(_sparql_explain(snapshot, text, bindings, run, base, now, seed, max_solutions, service))


@dataclass(frozen=True)
class QueryChanges:
    """The multiset difference of two results, with the destination ``version_id``.
    Both :class:`Solutions` have the query's variables. Rows are in lexicographic node ID
    order, unbound first. ``ASK`` has one empty row for true and no rows for false."""

    version_id: str
    added: Solutions
    removed: Solutions


class StandingQuery:
    """An immutable SPARQL index. Create one with :func:`standing_query`, move a copy with
    :meth:`at`. Every version remains usable. Copies share state and cannot be pickled."""

    __slots__ = ("__weakref__", "_native", "_result")

    def __init__(self, native: _StandingSparql) -> None:
        if not isinstance(native, _StandingSparql):
            raise TypeError("create standing SPARQL queries with chronograph.sparql.standing_query()")
        self._native = native
        self._result: Solutions | bool | None = None

    @property
    def result(self) -> Solutions | bool:
        """The result of :func:`query` on this snapshot, including order and duplicates."""
        result = self._result
        if result is None:
            answer, rows = self._native.result()
            result = Solutions(self.variables, tuple(rows)) if answer is None else answer
            self._result = result
        return result

    @property
    def variables(self) -> tuple[str, ...]:
        """The projected variables without ``?``. Empty for ``ASK``."""
        return tuple(self._native.variables)

    def __len__(self) -> int:
        """Rows in the result page. One or zero for ``ASK``."""
        return self._native.row_count

    @property
    def text(self) -> str:
        """Original query text."""
        return self._native.text

    @property
    def params(self) -> dict[str, str]:
        """Initial bindings as RDF node IDs, in a new dict."""
        return self._native.params

    @property
    def maintained(self) -> bool:
        """Whether this version has an incremental plan. If false, the next move rebuilds."""
        return self._native.maintained

    @property
    def mode(self) -> Mode:
        """How this version was obtained: ``build``, ``incremental`` or ``rebuild``."""
        return self._native.mode

    @property
    def policy(self) -> Policy:
        """The policy used by future :meth:`at` calls."""
        return self._native.policy

    @property
    def stats(self) -> StandingSparqlStats:
        """Work counters and rebuild reason, in a new dict. See ``docs/sparql.md``."""
        return self._native.stats

    @property
    def snapshot(self) -> Snapshot:
        """The indexed snapshot."""
        return self._native.snapshot

    @property
    def version_id(self) -> str:
        """The indexed version."""
        return self._native.version_id

    def at(self, target: Snapshot) -> StandingQuery:
        """Return an index for the same version or a descendant (:class:`~chronograph.LineageError`
        otherwise). Errors are those of :func:`query` on the target and leave this version intact."""
        return StandingQuery(self._native.at(target))

    def with_policy(self, policy: Policy) -> StandingQuery:
        """Share this version with a different policy for future moves."""
        return StandingQuery(self._native.with_policy(policy))

    def changes(self, other: StandingQuery) -> QueryChanges:
        """The added and removed rows from here to ``other``, even between siblings.
        Both queries must have the same text and options (:class:`~chronograph.IndexMismatchError`)
        and lineage (:class:`~chronograph.LineageError`); policies and ``max_solutions`` may differ.
        Positions alone do not count."""
        if not isinstance(other, StandingQuery):
            raise TypeError(f"other must be a SPARQL StandingQuery, not {type(other).__name__}")
        return self._changes(*self._native.changes(other._native))

    def timeline(self, versions: Iterable[Snapshot]) -> list[QueryChanges]:
        """One change feed per version. Each must be the previous version or a descendant,
        starting with this snapshot. Errors as for :meth:`at`."""
        return [self._changes(*change) for change in self._native.timeline(list(versions))]

    def _changes(
        self, version: str, added: list[tuple[str | None, ...]], removed: list[tuple[str | None, ...]]
    ) -> QueryChanges:
        names = self.variables
        return QueryChanges(version, Solutions(names, tuple(added)), Solutions(names, tuple(removed)))

    def __copy__(self) -> StandingQuery:
        return self

    def __deepcopy__(self, memo: object) -> StandingQuery:
        return self

    def __reduce__(self) -> NoReturn:
        raise TypeError("cannot pickle 'StandingQuery' object")

    def __repr__(self) -> str:
        return (
            f"sparql.StandingQuery(version_id={self.version_id!r}, rows={len(self)}, mode={self.mode!r}, "
            f"policy={self.policy!r}, maintained={self.maintained})"
        )


def standing_query(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, Param] | None = None,
    *,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
    policy: Policy = "conservative",
) -> StandingQuery:
    """Evaluate a SPARQL ``SELECT`` or ``ASK`` and keep its result across versions.

    Options and errors as for :func:`query`. ``policy="conservative"`` maintains insertions;
    ``"dynamic"`` maintains removals too. A move that exceeds the work budget rebuilds.
    So do calls with sequence-dependent functions, repeated, optional or negated paths,
    or a full scan above ``max_solutions``. :attr:`StandingQuery.stats` gives the reason.
    ``CONSTRUCT`` and ``DESCRIBE`` raise :class:`~chronograph.InvalidValueError`.
    """
    bindings, now = _given(params, now)
    return StandingQuery(_standing_sparql(snapshot, text, bindings, base, now, seed, max_solutions, policy))


def query_history(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, Param] | None = None,
    *,
    since: str | None = None,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
) -> QueryHistory:
    """The solutions that a ``SELECT`` has had in the versions of a history, each with the versions in which it
    came and went.

    The versions are those from ``since`` (a version ID; the beginning of the history if omitted) to
    ``snapshot``, along the line of parents, and the result is what running :func:`query` on every one of
    them gives, as :func:`chronograph.query_history` describes it. The rows of its spans hold node IDs, and
    ``None`` for a variable without a value. For an ``ASK``, the spans have no columns: each is a time during
    which the answer was true.

    One :func:`standing_query` with the dynamic policy moves along the history, so the cost follows what
    the commits have changed. Options and errors as for :func:`query`, also if it fails on one version only;
    :class:`~chronograph.LineageError` for a ``since`` that is not in the history of ``snapshot``.
    """
    bindings, now = _given(params, now)
    return _history(_sparql_query_history(snapshot, text, bindings, since, base, now, seed, max_solutions))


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


def read_results(data: str | bytes | bytearray | memoryview, format: str) -> Solutions | bool:
    """Reads the result of a ``SELECT`` or ``ASK`` query that another program has written, for example
    the answer of a SPARQL endpoint, into what :func:`query` returns.

    ``data`` is text, or bytes in UTF-8 (XML also in UTF-16 with a byte order mark). ``format`` is
    ``"json"``, ``"xml"`` or ``"tsv"``, or the media type of one of them, such as
    ``"application/sparql-results+json"``. CSV cannot be read
    (:class:`~chronograph.InvalidValueError`): it has no types, so an IRI and a string look the same.
    TSV has no form for the answer of an ``ASK``.

    Blank nodes keep their labels, except for a label that no RDF syntax can write
    (``nodeID://b1``), which becomes one that the document does not use.
    :class:`~chronograph.RdfSyntaxError` with ``line``, ``column`` and ``offset`` for malformed data,
    also for triple terms nested more than 64 levels deep. :class:`~chronograph.LimitExceededError`
    for a table that is mostly unbound variables and much larger than its document."""
    return _result(*_sparql_read_results(data, _text("format", format)))


def _no_result_set(result: object) -> Exception:
    if isinstance(result, Triples):
        return InvalidValueError("CONSTRUCT and DESCRIBE results are graphs, not result sets: use Triples.serialize")
    return TypeError(f"result must be Solutions or a bool, not {type(result).__name__}")


def update(
    graph: Graph,
    text: str,
    params: Mapping[str, Param] | None = None,
    *,
    base: str | None = None,
    now: datetime.datetime | str | None = None,
    seed: SupportsIndex = 0,
    max_solutions: SupportsIndex | None = None,
    load: Callable[[str], tuple[str | bytes | bytearray | memoryview, str] | Snapshot] | None = None,
    service: Callable[[str, str], Solutions] | None = None,
) -> UpdateResult:
    """Runs a SPARQL Update request on a workspace that holds RDF (a directed multigraph),
    all or nothing: on error ``graph`` and its pending changes are unchanged. Each operation
    reads the workspace as the operations before it left it. Supported: ``INSERT DATA``,
    ``DELETE DATA``, ``DELETE WHERE``, ``DELETE`` / ``INSERT ... WHERE`` (with ``WITH`` and
    ``USING``), ``CLEAR``, ``DROP``, ``CREATE``, ``ADD``, ``MOVE``, ``COPY`` and, with ``load``,
    ``LOAD``. The triples of the workspace stay under the RDF mapping: blank nodes get the labels
    loading the resulting dataset would give, and annotations fold into edge attributes where they
    can. Everything that RDF does not see stays as it is: weights, attributes of nodes, nodes without
    triples and edges that are no triples; a blank node with such data, or connected to one that has
    some, keeps its label.

    ``load(iri)`` fetches the documents of ``LOAD``: it returns ``(data, format)`` as for
    :func:`chronograph.rdf.parse`, or a snapshot that holds RDF. Relative IRIs in the document are
    resolved against ``iri``, and its blank nodes are new ones, as in
    :func:`chronograph.rdf.append_into`. ``INTO GRAPH`` holds for the triples of its default graph; those
    in named graphs stay there. A document that needs more than that, such as the ``contexts`` of JSON-LD, is
    read by the function: ``rdf.parse(data, "jsonld", base=iri, contexts=...)``. The function must not use
    ``graph``, which the request has. An exception of the function ends the request and comes out as it is; for
    ``LOAD SILENT`` it counts as an empty document, and so does malformed data. Without a function
    ``LOAD`` is an error, and ``LOAD SILENT`` does nothing.

    ``service(iri, query)`` answers the ``SERVICE`` patterns of ``WHERE`` as for :func:`query`. An operation
    asks when its turn comes, with values of the workspace as the operations before it left it. This
    function must not use ``graph`` either.

    ``params`` takes the same values as :func:`query` and binds variables in every operation,
    including ``INSERT DATA`` and ``DELETE DATA``. A parameter naming a graph must be an IRI. Blank nodes in
    parameters refer to the workspace labels. Other options and errors as for :func:`query`."""
    bindings, now = _given(params, now)
    _callable("load", load)
    _callable("service", service)
    operations, deleted, inserted = _sparql_update(graph, text, bindings, base, now, seed, max_solutions, load, service)
    return UpdateResult(operations, deleted, inserted)
