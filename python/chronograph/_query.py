"""The graph query language: a read-only subset of openCypher evaluated on one snapshot.

See :func:`query`, :func:`explain` and ``docs/query.md`` for the supported syntax.
"""

from __future__ import annotations

from collections.abc import Iterator, Mapping
from dataclasses import dataclass, field
from typing import Any, SupportsIndex

from chronograph._errors import InvalidValueError, NotFoundError, _ExactPickle
from chronograph._interop import _exact_id, _text
from chronograph._native import Snapshot, _explain, _query
from chronograph._types import AttrInput, AttrValue

__all__ = ["PlanStep", "QueryPlan", "QueryResult", "explain", "query"]


def _index(names: tuple[str, ...], name: str, kind: str) -> int:
    """The position of ``name`` among the ``names`` of the columns of a result."""
    name, known = _text(f"the name of a {kind}", name), [*map(_exact_id, names)]
    if name not in known:
        raise NotFoundError(f"no {kind} {name!r} among {known}")
    return known.index(name)


@dataclass(frozen=True)
class QueryResult(_ExactPickle):
    """The result of :func:`query`: column names (distinct) and rows of values. Nodes are
    returned as their IDs, edges as ``[u, v]`` lists, variable-length relationships as lists of
    edges, paths as ``{"nodes": [...], "relationships": [...]}`` and null as ``None``.
    Iterating yields one ``{column: value}`` dict per row. The lists and
    dicts among the values belong to whoever asked for the result."""

    columns: tuple[str, ...]
    rows: tuple[tuple[AttrValue | None, ...], ...]

    def __len__(self) -> int:
        return len(self.rows)

    def __iter__(self) -> Iterator[dict[str, AttrValue | None]]:
        columns = [*map(_exact_id, self.columns)]
        for row in self.rows:
            yield dict(zip(columns, row, strict=True))

    def column(self, name: str) -> list[AttrValue | None]:
        """Every value of column ``name`` (:class:`~chronograph.NotFoundError`, a ``KeyError``, if
        there is no such column)."""
        index = _index(self.columns, name, "column")
        return [row[index] for row in self.rows]

    def value(self) -> AttrValue | None:
        """The only value of a result with one row and one column
        (:class:`~chronograph.InvalidValueError`, a ``ValueError``, otherwise)."""
        if len(self.rows) != 1 or len(self.columns) != 1:
            raise InvalidValueError(f"expected one row and one column, got {len(self.rows)} x {len(self.columns)}")
        return self.rows[0][0]


def query(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, AttrInput | None] | None = None,
    *,
    max_rows: SupportsIndex | None = None,
) -> QueryResult:
    """Runs a read-only query (a subset of openCypher: ``MATCH``, ``OPTIONAL MATCH``, ``WHERE``,
    ``WITH``, ``UNWIND``, ``RETURN``, ``UNION``, ``ORDER BY``, ``SKIP``, ``LIMIT``, aggregation,
    ``CASE``, list and pattern comprehensions, pattern predicates, variable-length patterns, named
    and shortest paths) on ``snapshot``;
    ``params`` supplies ``$name`` values. The clauses that change the graph raise
    :class:`~chronograph.QuerySyntaxError`: run them with :func:`~chronograph.execute`. Labels
    are the ``label`` / ``labels`` node attributes, relationship types the ``type`` edge
    attribute, ``id(n)`` the node ID and ``weight(e)`` the edge weight.
    :class:`~chronograph.QuerySyntaxError` (with ``.position``) for malformed text and for text
    nested more than 128 levels deep, :class:`~chronograph.InvalidValueError` for errors while
    running. ``max_rows`` bounds the rows of each step, including intermediate results
    (:class:`~chronograph.LimitExceededError` beyond it). Rows not needed because the
    query stops early at its ``LIMIT`` do not count.

    Example::

        cg.query(s, "MATCH (a)-[e]->(b) WHERE weight(e) < $w RETURN a, b", {"w": 5})
    """
    columns, rows = _query(snapshot, text, params, max_rows)
    return QueryResult(tuple(columns), tuple(rows))


@dataclass(frozen=True)
class PlanStep:
    """One step of a :class:`QueryPlan`: its ``kind`` (``"match"``, ``"start"``, ``"triple"``, ...),
    the ``part`` of the query that it stands for, and the variables that it ``binds``. A step that
    looks for something says how: ``access`` is one word for it (``"label"``, ``"neighbors"``,
    ``"predicate"``, ...), ``lookup`` says it with the names of the query, and ``estimate`` is the
    number of candidates that the choice was based on, if it is known before the query runs.

    Of a plan with ``run=True``, ``rows`` is how many rows the step gave and ``tried`` how many
    candidates it looked at (for a subquery how often it was evaluated, for a ``"service"`` how many
    requests it sent). ``steps`` are the steps inside this one."""

    kind: str
    part: str
    binds: tuple[str, ...]
    access: str | None
    lookup: str
    estimate: int | None
    rows: int | None
    tried: int | None
    steps: tuple[PlanStep, ...]


@dataclass(frozen=True)
class QueryPlan:
    """How a query is answered, from :func:`explain` or :func:`chronograph.sparql.explain`: the
    ``steps`` in the order in which they run, whether a standing query of it is ``maintained``, and
    the ``reason`` if it is not. ``str(plan)`` is the plan as text, one line for each step; the
    wording can change with any release."""

    steps: tuple[PlanStep, ...]
    maintained: bool
    reason: str | None
    _text: str = field(repr=False, compare=False)

    def __str__(self) -> str:
        return self._text


def _plan(found: tuple[tuple[tuple[Any, ...], ...], bool, str | None, str]) -> QueryPlan:
    steps, maintained, reason, text = found
    return QueryPlan(_steps(steps), maintained, reason, text)


def _steps(found: tuple[tuple[Any, ...], ...]) -> tuple[PlanStep, ...]:
    return tuple(map(_step, found))


def _step(found: tuple[Any, ...]) -> PlanStep:
    kind, part, binds, access, lookup, estimate, rows, tried, steps = found
    return PlanStep(kind, part, binds, access, lookup, estimate, rows, tried, _steps(steps))


def explain(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, AttrInput | None] | None = None,
    *,
    run: bool = False,
    max_rows: SupportsIndex | None = None,
) -> QueryPlan:
    """How :func:`query` answers ``text`` on ``snapshot``: the steps in their order, how each finds
    its candidates and how many there are. ``print`` the plan to read it. The query itself does not
    run, unless ``run`` is true: then every step also has the number of rows that it gave and of
    candidates that it looked at. Neither way changes or keeps anything that a later query sees.

    A statement for :func:`execute` has a plan too: that of the parts that read, with the clauses that
    change the graph as steps between them. The lookups are those on ``snapshot``, before any change.
    Nothing is changed, so ``run=True`` is an ``InvalidValueError`` for such a statement.

    The errors are those of :func:`query` and :func:`execute`; without ``run`` only those for a text
    that is refused before it runs. ``max_rows`` is that of :func:`query`. See ``docs/slow-queries.md``.

    Example::

        print(cg.explain(s, "MATCH (a:City)-->(b) RETURN b"))
    """
    return _plan(_explain(snapshot, text, params, run, max_rows))
