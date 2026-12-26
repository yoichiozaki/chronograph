"""The graph query language: a read-only subset of openCypher evaluated on one snapshot.

See :func:`query` and ``docs/query.md`` for the supported syntax.
"""

from __future__ import annotations

from collections.abc import Iterator, Mapping
from dataclasses import dataclass

from chronograph._native import Snapshot, _query
from chronograph._types import AttrInput, AttrValue

__all__ = ["QueryResult", "query"]


@dataclass(frozen=True)
class QueryResult:
    """The result of :func:`query`: column names (distinct) and rows of values. Nodes are
    returned as their IDs, edges as ``[u, v]`` lists, variable-length relationships as lists of
    edges and null as ``None``. Iterating yields one ``{column: value}`` dict per row. The lists and
    dicts among the values belong to whoever asked for the result."""

    columns: tuple[str, ...]
    rows: tuple[tuple[AttrValue | None, ...], ...]

    def __len__(self) -> int:
        return len(self.rows)

    def __iter__(self) -> Iterator[dict[str, AttrValue | None]]:
        for row in self.rows:
            yield dict(zip(self.columns, row, strict=True))

    def column(self, name: str) -> list[AttrValue | None]:
        """Every value of column ``name`` (``KeyError`` if there is no such column)."""
        if name not in self.columns:
            raise KeyError(name)
        index = self.columns.index(name)
        return [row[index] for row in self.rows]

    def value(self) -> AttrValue | None:
        """The only value of a result with one row and one column (``ValueError`` otherwise)."""
        if len(self.rows) != 1 or len(self.columns) != 1:
            raise ValueError(f"expected one row and one column, got {len(self.rows)} x {len(self.columns)}")
        return self.rows[0][0]


def query(snapshot: Snapshot, text: str, params: Mapping[str, AttrInput | None] | None = None) -> QueryResult:
    """Runs a read-only query (a subset of openCypher: ``MATCH``, ``OPTIONAL MATCH``, ``WHERE``,
    ``WITH``, ``UNWIND``, ``RETURN``, ``UNION``, ``ORDER BY``, ``SKIP``, ``LIMIT``, aggregation,
    ``CASE``, list comprehensions, pattern predicates, variable-length patterns) on ``snapshot``;
    ``params`` supplies ``$name`` values. The clauses that change the graph raise
    :class:`~chronograph.QuerySyntaxError`: run them with :func:`~chronograph.execute`. Labels
    are the ``label`` / ``labels`` node attributes, relationship types the ``type`` edge
    attribute, ``id(n)`` the node ID and ``weight(e)`` the edge weight.
    :class:`~chronograph.QuerySyntaxError` (with ``.position``) for malformed text,
    :class:`~chronograph.InvalidValueError` for errors while running.

    Example::

        cg.query(s, "MATCH (a)-[e]->(b) WHERE weight(e) < $w RETURN a, b", {"w": 5})
    """
    columns, rows = _query(snapshot, text, params)
    return QueryResult(tuple(columns), tuple(tuple(row) for row in rows))
