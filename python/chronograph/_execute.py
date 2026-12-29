"""Statements that change a workspace: :func:`execute`, the write-capable counterpart of
:func:`~chronograph.query`.

See ``docs/query.md`` for the clauses and their semantics.
"""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import SupportsIndex

from chronograph._native import Graph, _execute
from chronograph._query import QueryResult
from chronograph._types import AttrInput, AttrValue

__all__ = ["ExecuteResult", "UpdateCounters", "execute"]


@dataclass(frozen=True)
class UpdateCounters:
    """What a statement changed. ``properties_set`` counts the properties (and edge weights)
    whose value changed or that were removed; the label counters count labels actually added to
    or removed from a node."""

    nodes_created: int = 0
    nodes_deleted: int = 0
    edges_created: int = 0
    edges_deleted: int = 0
    properties_set: int = 0
    labels_added: int = 0
    labels_removed: int = 0


@dataclass(frozen=True)
class ExecuteResult(QueryResult):
    """The result of :func:`execute`: the rows of its ``RETURN`` clause, if any, exactly like a
    :class:`~chronograph.QueryResult`, and the :class:`UpdateCounters` of the changes."""

    counters: UpdateCounters


def execute(
    graph: Graph,
    text: str,
    params: Mapping[str, AttrInput | None] | None = None,
    *,
    max_rows: SupportsIndex | None = None,
) -> ExecuteResult:
    """Runs a statement of the query language on the workspace ``graph``, including the writing
    clauses ``CREATE``, ``MERGE``, ``SET``, ``REMOVE``, ``DELETE`` / ``DETACH DELETE`` and
    ``FOREACH``; ``params`` supplies ``$name`` values. The statement is atomic: its changes
    become pending changes of ``graph`` (to be committed as usual) only once the whole statement
    succeeded, and an error leaves ``graph`` unchanged. :class:`~chronograph.QuerySyntaxError`
    (with ``.position``) for malformed text, :class:`~chronograph.InvalidValueError` for errors
    while running (for example conflicting ``SET`` values or ``DELETE`` of a node that still has
    edges), :class:`~chronograph.EdgeExistsError` when ``CREATE`` adds an edge that a simple
    graph already has, :class:`~chronograph.GraphKindError` for ``MERGE`` of relationships and
    ``SET`` / ``REMOVE`` on relationships in a multigraph. ``max_rows`` bounds the rows
    of each step as in :func:`~chronograph.query` (:class:`~chronograph.LimitExceededError`).

    Example::

        cg.execute(g, "MATCH (a {name: $n}) CREATE (a)-[:KNOWS {weight: 2}]->(:Person {name: 'Bo'})", {"n": "Al"})
    """
    return _execute(graph, text, params, _result, max_rows)


def _result(columns: list[str], rows: list[tuple[AttrValue | None, ...]], counters: dict[str, int]) -> ExecuteResult:
    """The result of a statement. It is made before the graph changes: Ctrl+C in here leaves that as it was."""
    return ExecuteResult(tuple(columns), tuple(rows), UpdateCounters(**counters))
