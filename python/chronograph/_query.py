"""The graph query language: a read-only subset of openCypher evaluated on one snapshot.

See :func:`query`, :func:`explain` and ``docs/query.md`` for the supported syntax.
"""

from __future__ import annotations

from collections.abc import Iterator, Mapping
from dataclasses import dataclass, field
from typing import Any, SupportsIndex

from chronograph._errors import InvalidValueError, NotFoundError, _ExactPickle
from chronograph._interop import _exact_id, _text
from chronograph._native import Snapshot, _datalog_explain, _explain, _query
from chronograph._types import AttrInput, AttrValue

__all__ = ["DatalogPlan", "PlanStep", "QueryPlan", "QueryResult", "RulePlan", "datalog_explain", "explain", "query"]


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
    """One step of a :class:`QueryPlan` or a :class:`RulePlan`: its ``kind`` (``"match"``, ``"start"``, ...),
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
    the ``reason`` if it is not. ``rebuilds`` are the steps of subqueries, such as
    ``(x) in EXISTS { MATCH (x), (y) WHERE y.k = a.k }``, from which no relationship leads to a
    variable from outside: a change that one of them can bind makes a maintained query evaluate the
    version from scratch. ``str(plan)`` is the plan as text, one line for each step; the wording can
    change with any release."""

    steps: tuple[PlanStep, ...]
    maintained: bool
    reason: str | None
    rebuilds: tuple[str, ...]
    _text: str = field(repr=False, compare=False)

    def __str__(self) -> str:
        return self._text


def _plan(found: tuple[tuple[tuple[Any, ...], ...], bool, str | None, list[str], str]) -> QueryPlan:
    steps, maintained, reason, rebuilds, text = found
    return QueryPlan(_steps(steps), maintained, reason, tuple(rebuilds), text)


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


@dataclass(frozen=True)
class RulePlan:
    """How one rule of a :class:`DatalogPlan` is evaluated: the ``relation`` that it derives, the number
    of its ``clause`` in the program (from 0), its ``text``, and the ``steps`` in the order in which its
    literals are looked up. A ``recursive`` rule is evaluated from the new facts of each round: it has
    one step of the kind ``"new"`` for each atom that these may stand for, with the other literals as its
    ``steps``.

    Of a plan with ``run=True``, ``matches`` is how often the whole body held, ``facts`` how many facts the
    relation has in the end, ``work`` what the rule and its aggregates read, and ``rounds`` how many rounds
    the relation took (``None`` if the rule is in no recursion)."""

    relation: str
    clause: int
    text: str
    recursive: bool
    steps: tuple[PlanStep, ...]
    matches: int | None
    facts: int | None
    work: int | None
    rounds: int | None
    _text: str = field(repr=False, compare=False)

    def __str__(self) -> str:
        return self._text


@dataclass(frozen=True)
class DatalogPlan:
    """How a Datalog program is evaluated, from :func:`datalog_explain`: its ``rules`` in the order in which
    they are evaluated. Of a plan with ``run=True``, ``facts``, ``work`` and ``rounds`` are those of
    the whole evaluation: the ``fact_count`` of the index and its ``stats["work"]`` and ``stats["iterations"]``.
    ``str(plan)`` is the plan as text; the wording can change with any release."""

    rules: tuple[RulePlan, ...]
    facts: int | None
    work: int | None
    rounds: int | None
    _text: str = field(repr=False, compare=False)

    def __str__(self) -> str:
        return self._text


def datalog_explain(
    snapshot: Snapshot,
    program: str,
    *,
    run: bool = False,
    max_facts: SupportsIndex = 10_000_000,
    max_work: SupportsIndex = 1_000_000_000,
) -> DatalogPlan:
    """How :func:`datalog` evaluates ``program`` on ``snapshot``: for each rule the order of its atoms, how
    each finds its facts and about how many. ``print`` the plan to read it.

    No rule is evaluated unless ``run`` is true. The sizes of what the rules derive are not known then,
    and an evaluation, which knows them, may choose another order. With ``run`` the plan is the one that
    was used, and every step has the number of matches that it gave and of facts that it read. Neither
    way keeps anything.

    The limits and the errors are those of :func:`datalog`. See ``docs/slow-queries.md``. (How a *fact* was
    derived is what :meth:`Datalog.explain` tells.)

    Example::

        print(cg.datalog_explain(s, "far(X, Z) :- edge(X, Y), edge(Y, Z).", run=True))
    """
    rules, facts, work, rounds, text = _datalog_explain(snapshot, program, run, max_facts, max_work)
    return DatalogPlan(tuple(map(_rule, rules)), facts, work, rounds, text)


def _rule(found: tuple[Any, ...]) -> RulePlan:
    relation, clause, text, recursive, steps, matches, facts, work, rounds, line = found
    return RulePlan(relation, clause, text, recursive, _steps(steps), matches, facts, work, rounds, line)
