"""Statements that change a workspace: :func:`execute`, the write-capable counterpart of
:func:`~chronograph.query`.

See ``docs/query.md`` for the clauses and their semantics.
"""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass

from chronograph._native import Graph, _execute
from chronograph._query import QueryResult
from chronograph._types import AttrInput, AttrValue  # noqa: F401  AttrValue: a field that ExecuteResult inherits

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


def execute(graph: Graph, text: str, params: Mapping[str, AttrInput | None] | None = None) -> ExecuteResult:
    """Runs a statement of the query language on the workspace ``graph``, including the writing
    clauses ``CREATE``, ``MERGE``, ``SET``, ``REMOVE``, ``DELETE`` / ``DETACH DELETE`` and
    ``FOREACH``; ``params`` supplies ``$name`` values. The statement is atomic: its changes
    become pending changes of ``graph`` (to be committed as usual) only once the whole statement
    succeeded, and an error leaves ``graph`` unchanged. :class:`~chronograph.QuerySyntaxError`
    (with ``.position``) for malformed text, :class:`~chronograph.InvalidValueError` for errors
    while running (for example conflicting ``SET`` values or ``DELETE`` of a node that still has
    edges), :class:`~chronograph.EdgeExistsError` when ``CREATE`` adds an edge that a simple
    graph already has, :class:`~chronograph.GraphKindError` for ``MERGE`` of relationships and
    ``SET`` / ``REMOVE`` on relationships in a multigraph.

    Example::

        cg.execute(g, "MATCH (a {name: $n}) CREATE (a)-[:KNOWS {weight: 2}]->(:Person {name: 'Bo'})", {"n": "Al"})
    """
    columns, rows, counters = _execute(graph, text, params)
    return ExecuteResult(tuple(columns), tuple(tuple(row) for row in rows), UpdateCounters(**counters))
