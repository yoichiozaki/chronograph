"""Standing queries: a query evaluated once and maintained across versions like an index, and what a query
has returned along a history.

See :func:`standing_query`, :func:`query_history` and ``docs/standing-queries.md``.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Literal, NoReturn, Self, SupportsIndex

from chronograph._errors import _ExactPickle
from chronograph._native import Snapshot, _datalog_history, _query_history, _standing_query, _StandingQuery
from chronograph._query import QueryResult
from chronograph._types import AttrInput, AttrValue, HistoryStats, StandingStats

if TYPE_CHECKING:
    from chronograph._native import _History
    from chronograph.shacl import ValidationResult
else:
    # shacl imports QueryHistory from this module.
    ValidationResult = tuple

__all__ = [
    "QueryChanges",
    "QueryHistory",
    "RowSpan",
    "StandingQuery",
    "datalog_history",
    "query_history",
    "standing_query",
]


@dataclass(frozen=True)
class QueryChanges:
    """The rows that appeared (``added``) and disappeared (``removed``) between two versions of a
    standing query: the multiset difference of their results, each as a
    :class:`~chronograph.QueryResult` with the query's columns and the rows in a fixed order
    (column by column; values of different types in the order ``None``, booleans, integers,
    floats, strings, lists, dicts, and of one type by value). ``version_id`` is the version the
    changes lead to."""

    version_id: str
    added: QueryResult
    removed: QueryResult


class _Standing:
    """What the standing queries of both languages have in common: a copy is the object itself, and there are no
    pickles."""

    __slots__ = ()

    def __copy__(self) -> Self:
        return self

    def __deepcopy__(self, memo: object) -> Self:
        return self

    def __reduce__(self) -> NoReturn:
        raise TypeError("cannot pickle 'StandingQuery' object")


class StandingQuery(_Standing):
    """A query maintained across versions (create one with :func:`standing_query`). Immutable:
    :meth:`at` returns a new standing query for a descendant version, and every version stays
    usable. Instances cannot be pickled."""

    __slots__ = ("__weakref__", "_native", "_result")

    def __init__(self, native: _StandingQuery) -> None:
        if not isinstance(native, _StandingQuery):
            raise TypeError("create standing queries with chronograph.standing_query()")
        self._native = native
        self._result: QueryResult | None = None

    @property
    def result(self) -> QueryResult:
        """The result on this version: equal to :func:`~chronograph.query` of the text on
        :attr:`snapshot`, row for row and in the same order. Lists and dicts in it belong to the
        caller: a result that has any is made anew on every access (keep it in a variable to read
        it repeatedly), so changing one never affects this standing query or another reader."""
        result = self._result
        if result is None:
            rows, immutable = self._native.rows()
            result = QueryResult(tuple(self._native.columns), tuple(rows))
            if immutable:
                self._result = result
        return result

    @property
    def columns(self) -> tuple[str, ...]:
        """Column names."""
        return tuple(self._native.columns)

    def __len__(self) -> int:
        """Number of rows of the result."""
        return self._native.row_count

    @property
    def text(self) -> str:
        """The query's text."""
        return self._native.text

    @property
    def params(self) -> dict[str, AttrValue | None]:
        """The query's parameters (a new dict on every access)."""
        return self._native.params

    @property
    def maintained(self) -> bool:
        """Whether :meth:`at` maintains the result incrementally: ``False`` for a query that
        standing queries evaluate from scratch on every version that has changed in what it reads (one with
        a shortest path, with a subquery that has more than ``MATCH`` and ``WHERE`` inside, or with more than
        128 steps in a part: the start of each pattern, each hop, each ``UNWIND`` and each ``WITH``),
        while a step has more than ``max_rows`` complete rows, while going through every match takes
        more than ``max(1,000,000, 64 * edges)`` units of work, and while a full evaluation raises an error that
        :func:`~chronograph.query` skips (in a row after its ``SKIP`` and ``LIMIT`` page)."""
        return self._native.maintained

    @property
    def mode(self) -> Literal["build", "incremental", "rebuild"]:
        """How this version was produced."""
        return self._native.mode

    @property
    def policy(self) -> Literal["conservative", "dynamic"]:
        """Update policy of :meth:`at`."""
        return self._native.policy

    @property
    def stats(self) -> StandingStats:
        """Work counters of the operation that produced this version (a new dict on every
        access): ``mode``, ``reason``, ``version_steps``, ``changed_nodes``, ``changed_edges``,
        ``seeds``, ``delta_rows``, ``added_rows``, ``removed_rows``, ``affected_groups``,
        ``work`` and ``copied_blocks`` (see ``docs/standing-queries.md``)."""
        return self._native.stats

    @property
    def version_id(self) -> str:
        """Version this standing query describes."""
        return self._native.version_id

    @property
    def snapshot(self) -> Snapshot:
        """The snapshot this standing query describes."""
        return self._native.snapshot

    def at(self, target: Snapshot) -> StandingQuery:
        """The standing query for ``target``, the same version or a descendant
        (:class:`~chronograph.LineageError` otherwise). With ``policy="conservative"`` only
        insertions are maintained and any removal, or change of a weight or attribute the query
        reads, rebuilds; ``"dynamic"`` maintains every change. An update whose work exceeds that
        of the last full evaluation rebuilds; ``stats["reason"]`` says why. Raises like
        :func:`~chronograph.query` on ``target``; this standing query is unchanged."""
        return StandingQuery(self._native.at(target))

    def changes(self, other: StandingQuery) -> QueryChanges:
        """The rows added and removed from this version's result to ``other``'s (a multiset
        difference; a row that only moves is not a change; for a query with ``SKIP`` or
        ``LIMIT``, the pages). ``other`` must be a version of the same query
        (:class:`~chronograph.IndexMismatchError` otherwise) in the same lineage
        (:class:`~chronograph.LineageError`): a descendant, an ancestor or a sibling.
        Policies and ``max_rows`` may differ."""
        if not isinstance(other, StandingQuery):
            raise TypeError(f"other must be a StandingQuery, not {type(other).__name__}")
        version, added, removed = self._native.changes(other._native)
        return self._changes(version, added, removed)

    def timeline(self, versions: Iterable[Snapshot]) -> list[QueryChanges]:
        """The changes along ``versions``, each the same as or a descendant of the one before
        (the first of this version): one :class:`QueryChanges` per version, from the version
        before (this one for the first). Errors like :meth:`at`, with the version."""
        line = self._native.timeline(versions)
        return [self._changes(version, added, removed) for version, added, removed in line]

    def with_policy(self, policy: Literal["conservative", "dynamic"]) -> StandingQuery:
        """The same standing query with another update policy for future :meth:`at` calls."""
        return StandingQuery(self._native.with_policy(policy))

    def _changes(
        self,
        version: str,
        added: list[tuple[AttrValue | None, ...]],
        removed: list[tuple[AttrValue | None, ...]],
    ) -> QueryChanges:
        columns = self.columns
        return QueryChanges(version, QueryResult(columns, tuple(added)), QueryResult(columns, tuple(removed)))

    def __repr__(self) -> str:
        return (
            f"StandingQuery(version_id={self.version_id!r}, rows={len(self)}, mode={self.mode!r}, "
            f"policy={self.policy!r}, maintained={self.maintained})"
        )


def standing_query(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, AttrInput | None] | None = None,
    *,
    policy: Literal["conservative", "dynamic"] = "conservative",
    max_rows: SupportsIndex | None = None,
) -> StandingQuery:
    """Evaluates a read-only query (see :func:`~chronograph.query`) on ``snapshot`` and returns a
    :class:`StandingQuery` that follows versions with :meth:`StandingQuery.at`, normally evaluating only
    the matches that involve changed elements. Its :attr:`~StandingQuery.result` always equals
    :func:`~chronograph.query` on the version, and :meth:`~StandingQuery.changes` and
    :meth:`~StandingQuery.timeline` list the rows that appeared and disappeared. Every clause that
    reads is maintained, subqueries of ``MATCH``, ``WHERE`` and ``RETURN`` included; a query with a
    shortest path, or with an ``OPTIONAL MATCH``, a ``WITH`` or an ``UNWIND`` in a subquery, is
    evaluated from scratch on every version that has changed in what it reads
    (:attr:`~StandingQuery.maintained` is ``False``), and so are the versions on which a step has
    more than ``max_rows`` complete rows. Errors like :func:`~chronograph.query`, with the same
    ``max_rows`` on every version.

    Example::

        sq = cg.standing_query(s, "MATCH (a)-->(b)-->(c)-->(a) RETURN count(*)", policy="dynamic")
        later = sq.at(s2)
        print(later.result.value(), sq.changes(later).added.rows)
    """
    return StandingQuery(_standing_query(snapshot, text, params, policy, max_rows))


@dataclass(frozen=True)
class RowSpan(_ExactPickle):
    """A row of a query and the versions of a history that have it (see :func:`query_history`): those from
    ``since`` on, up to the one before ``until``. ``until`` is ``None`` if the last version still has the
    row. ``since_time`` and ``until_time`` are the times of the two versions, each its timestamp or, without
    one, that of its nearest ancestor with one."""

    row: tuple[AttrValue | None, ...] | tuple[ValidationResult]
    since: str
    until: str | None
    since_time: int | None
    until_time: int | None


@dataclass(frozen=True)
class QueryHistory(_ExactPickle):
    """What a query has returned along a history (see :func:`query_history`): the names of the columns,
    ``spans``, the rows with their versions, in the order in which they came, and ``stats``, how that came
    about: the ``versions`` looked at, for how many of them the result was moved by what had changed
    (``incremental``) or ``evaluated`` from scratch, the ``reason`` of the first such evaluation after the
    first version, and the units of ``work``. Two of them are equal if columns and spans are."""

    columns: tuple[str, ...]
    spans: tuple[RowSpan, ...]
    stats: HistoryStats = field(compare=False)


def _history(found: _History[Iterable[tuple[AttrValue | None, ...] | tuple[ValidationResult]]]) -> QueryHistory:
    columns, rows, spans, stats = found
    lines = (RowSpan(row, *span) for row, span in zip(rows, spans, strict=True))
    return QueryHistory(tuple(columns), tuple(lines), stats)


def datalog_history(
    snapshot: Snapshot,
    program: str,
    relation: str,
    pattern: Sequence[AttrInput | None] | None = None,
    *,
    since: str | None = None,
    policy: Literal["conservative", "dynamic"] = "dynamic",
    max_facts: SupportsIndex = 10_000_000,
    max_work: SupportsIndex = 1_000_000_000,
) -> QueryHistory:
    """The facts of a derived ``relation`` along the history of ``snapshot``, starting at version
    ``since`` or the root. Rows are facts as in :meth:`Datalog.relation`, with columns numbered
    from ``"0"``; a ``pattern`` (a value or ``None`` for any in each column) keeps those that agree with
    it. The policy and limits are those of :func:`datalog` at each version."""
    return _history(_datalog_history(snapshot, program, relation, pattern, policy, max_facts, max_work, since))


def query_history(
    snapshot: Snapshot,
    text: str,
    params: Mapping[str, AttrInput | None] | None = None,
    *,
    since: str | None = None,
    max_rows: SupportsIndex | None = None,
) -> QueryHistory:
    """The rows that a read-only query (see :func:`~chronograph.query`) has had in the versions of a
    history, each with the versions in which it came and went.

    The versions are those from ``since`` (a version ID; the beginning of the history if omitted) to
    ``snapshot``, along the line of parents. The result is what running the query on every one of them
    gives. A row that goes and comes back has a :class:`RowSpan` for each time. If a result has a row
    several times, the second one is there as long as there are at least two. The order of a result does not
    matter, and with ``SKIP`` and ``LIMIT`` the rows are those of the page.

    One standing query moves along the history, so the cost follows what the commits have changed. A query
    that standing queries evaluate from scratch (with a shortest path, or with a subquery that has more than
    ``MATCH`` and ``WHERE`` inside) is run on every version that has changed in what it reads, and with
    ``max_rows`` any query on those where a step has more complete rows; ``stats["evaluated"]`` counts these.

    ``max_rows`` applies separately to each version. Errors like :func:`~chronograph.query`,
    also if it fails on one version only, which the message names unless it is the first;
    :class:`~chronograph.LineageError` for a ``since`` that is not in the history of ``snapshot``.

    Example::

        history = cg.query_history(s, "MATCH (e {name: 'Ann'})-[:REPORTS_TO]->(boss) RETURN boss.name")
        for span in history.spans:
            print(span.row, span.since_time, span.until_time)
    """
    return _history(_query_history(snapshot, text, params, since, max_rows))
