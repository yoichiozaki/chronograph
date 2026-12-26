"""Standing queries: a query evaluated once and maintained across versions like an index.

See :func:`standing_query` and ``docs/standing-queries.md``.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from typing import TYPE_CHECKING, Literal, NoReturn

from chronograph._native import Snapshot, _standing_query, _StandingQuery
from chronograph._query import QueryResult
from chronograph._types import AttrInput, AttrValue

if TYPE_CHECKING:
    from chronograph._native import StandingStats

__all__ = ["QueryChanges", "StandingQuery", "standing_query"]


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


class StandingQuery:
    """A query maintained across versions (create one with :func:`standing_query`). Immutable:
    :meth:`at` returns a new standing query for a descendant version, and every version stays
    usable. Instances cannot be pickled."""

    __slots__ = ("_native", "_result")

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
        """Whether :meth:`at` maintains the result incrementally: ``False`` for a query that uses
        constructs standing queries evaluate from scratch on every version (``OPTIONAL MATCH``,
        ``WITH``, ``UNWIND``, ``UNION``, variable-length relationships, pattern predicates and
        ``EXISTS``), and while a full evaluation raises an error that :func:`~chronograph.query`
        skips (in a row after its ``SKIP`` and ``LIMIT`` page)."""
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
        (:class:`~chronograph.LineageError`): a descendant, an ancestor or a sibling."""
        if not isinstance(other, StandingQuery):
            raise TypeError(f"other must be a StandingQuery, not {type(other).__name__}")
        version, added, removed = self._native.changes(other._native)
        return self._changes(version, added, removed)

    def timeline(self, versions: Iterable[Snapshot]) -> list[QueryChanges]:
        """The changes along ``versions``, each the same as or a descendant of the one before
        (the first of this version): one :class:`QueryChanges` per version, from the version
        before (this one for the first). Errors like :meth:`at`."""
        line = self._native.timeline(list(versions))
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

    def __copy__(self) -> StandingQuery:
        return self

    def __deepcopy__(self, memo: object) -> StandingQuery:
        return self

    def __reduce__(self) -> NoReturn:
        raise TypeError("cannot pickle 'StandingQuery' object")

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
) -> StandingQuery:
    """Evaluates a read-only query (see :func:`~chronograph.query`) on ``snapshot`` and returns a
    :class:`StandingQuery` that follows versions with :meth:`StandingQuery.at`, evaluating only
    the matches that involve changed elements. Its :attr:`~StandingQuery.result` always equals
    :func:`~chronograph.query` on the version, and :meth:`~StandingQuery.changes` and
    :meth:`~StandingQuery.timeline` list the rows that appeared and disappeared. ``MATCH`` with
    fixed-length patterns, ``WHERE``, and ``RETURN`` with ``DISTINCT``, aggregates, ``ORDER BY``,
    ``SKIP`` and ``LIMIT`` are maintained; other queries are evaluated from scratch on every
    version (:attr:`~StandingQuery.maintained` is ``False``). Errors like
    :func:`~chronograph.query`.

    Example::

        sq = cg.standing_query(s, "MATCH (a)-->(b)-->(c)-->(a) RETURN count(*)", policy="dynamic")
        later = sq.at(s2)
        print(later.result.value(), sq.changes(later).added.rows)
    """
    return StandingQuery(_standing_query(snapshot, text, params, policy))
