"""Whole-graph analytics with deterministic results (LDBC Graphalytics definitions).

Both functions read one snapshot and return frozen result objects. Nodes are processed in ID
order and every sum runs in a fixed order, so a result depends only on the graph content: the
same content in another lineage or process gives bit-identical scores. Edge weights are ignored.
"""

from __future__ import annotations

from collections import defaultdict
from collections.abc import Iterable
from dataclasses import dataclass
from typing import SupportsIndex, TypeVar

from chronograph._errors import InvalidValueError, NodeNotFoundError
from chronograph._interop import _text
from chronograph._native import Snapshot, _label_propagation, _pagerank
from chronograph._types import FloatInput

__all__ = ["LabelPropagationResult", "PageRankResult", "label_propagation", "pagerank"]

_T = TypeVar("_T")


def _by_node(name: str, entries: Iterable[tuple[str, _T]]) -> dict[str, _T]:
    result: dict[str, _T] = {}
    for node, value in entries:
        node = _text("node", node)
        if node in result:
            raise InvalidValueError(f"two of the nodes in {name} have the same ID")
        result[node] = value
    return result


@dataclass(frozen=True)
class PageRankResult:
    """Scores of :func:`pagerank`."""

    #: ``{node: score}`` in node ID order; the scores sum to 1 up to rounding.
    scores: dict[str, float]
    #: Iterations performed.
    iterations: int
    #: Whether the last iteration changed the scores by at most the tolerance (L1 norm).
    converged: bool

    def __post_init__(self) -> None:
        # A class that inherits from str can have its own idea of equality, and a node is known by its ID.
        if type(self.scores) is not dict or not all(type(node) is str for node in self.scores):
            object.__setattr__(self, "scores", _by_node("scores", self.scores.items()))

    def score(self, node: str) -> float:
        """Score of ``node`` (:class:`~chronograph.NodeNotFoundError`, a ``KeyError``, if it is not in
        the analysed snapshot)."""
        node = _text("node", node)
        if node not in self.scores:
            raise NodeNotFoundError(node)
        return self.scores[node]


@dataclass(frozen=True)
class LabelPropagationResult:
    """Labels of :func:`label_propagation`."""

    #: ``{node: label}`` in node ID order; labels are node IDs.
    labels: dict[str, str]
    #: Iterations performed.
    iterations: int
    #: Whether an iteration changed no label (a fixed point: more iterations change nothing).
    converged: bool

    def __post_init__(self) -> None:
        if type(self.labels) is not dict or not all(
            type(node) is str and type(label) is str for node, label in self.labels.items()
        ):
            entries = ((node, _text("label", label)) for node, label in self.labels.items())
            object.__setattr__(self, "labels", _by_node("labels", entries))

    def label(self, node: str) -> str:
        """Label of ``node``; raise ``NodeNotFoundError`` if it is not in the snapshot."""
        node = _text("node", node)
        if node not in self.labels:
            raise NodeNotFoundError(node)
        return self.labels[node]

    def communities(self) -> list[list[str]]:
        """Nodes grouped by label: each community sorted, communities ordered by smallest ID."""
        groups: defaultdict[str, list[str]] = defaultdict(list)
        for node, label in self.labels.items():
            groups[label].append(node)
        return sorted((sorted(g) for g in groups.values()), key=lambda g: g[0].encode())


def pagerank(
    snapshot: Snapshot,
    *,
    damping: FloatInput = 0.85,
    max_iterations: SupportsIndex = 100,
    tolerance: FloatInput = 1e-10,
) -> PageRankResult:
    """PageRank as defined by LDBC Graphalytics.

    Every node starts at ``1/n``; one iteration gives node ``v`` the score
    ``(1 - d)/n + d * sum(PR(u)/out(u)) + d/n * sum(PR(w))``, the first sum over the arcs
    ``u -> v`` (both directions of an undirected edge; a self-loop is an arc to itself) and the
    second over the nodes without outgoing arcs. Iterations stop after ``max_iterations`` or
    once an iteration changes the scores by at most ``tolerance`` in total (L1); with
    ``tolerance=0`` they stop early only at an exact fixed point. Weights are ignored.

    Raises :class:`~chronograph.InvalidValueError` unless ``0 <= damping <= 1``,
    ``tolerance >= 0`` (both finite) and ``0 <= max_iterations < 2**32``; ``TypeError`` if
    ``damping`` or ``tolerance`` is not a real number or ``max_iterations`` not an ``int``.
    """
    scores, iterations, converged = _pagerank(snapshot, damping, max_iterations, tolerance)
    return PageRankResult(dict(scores), iterations, converged)


def label_propagation(snapshot: Snapshot, *, max_iterations: SupportsIndex = 10) -> LabelPropagationResult:
    """Community detection by label propagation as defined by LDBC Graphalytics (CDLP).

    Every node starts with its own ID as label; in each synchronous iteration a node takes the
    label that is most frequent among its neighbors, ties going to the smallest label (UTF-8
    order). On a directed graph both incoming and outgoing arcs count, so a neighbor linked in
    both directions counts twice; a node without neighbors keeps its label. Stops after
    ``max_iterations`` or earlier at a fixed point.

    Raises :class:`~chronograph.InvalidValueError` unless ``0 <= max_iterations < 2**32``;
    ``TypeError`` if it is not an ``int``.
    """
    labels, iterations, converged = _label_propagation(snapshot, max_iterations)
    return LabelPropagationResult(dict(labels), iterations, converged)
