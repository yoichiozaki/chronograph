"""Whole-graph analytics with deterministic results (LDBC Graphalytics definitions).

Both functions read one snapshot and return frozen result objects. Nodes are processed in ID
order and every sum runs in a fixed order, so a result depends only on the graph content: the
same content in another lineage or process gives bit-identical scores. Edge weights are ignored.
"""

from __future__ import annotations

import operator
from collections import defaultdict
from dataclasses import dataclass

from chronograph._errors import InvalidValueError, NodeNotFoundError
from chronograph._native import Snapshot, _label_propagation, _pagerank

__all__ = ["LabelPropagationResult", "PageRankResult", "label_propagation", "pagerank"]


def _iterations(max_iterations: int) -> int:
    """``max_iterations`` as the native functions read numbers (an unsigned 32-bit count)."""
    if isinstance(max_iterations, bool) or not hasattr(type(max_iterations), "__index__"):
        raise TypeError(f"max_iterations must be an int, not {type(max_iterations).__name__}")
    iterations = operator.index(max_iterations)
    if not 0 <= iterations <= 2**32 - 1:
        raise InvalidValueError("max_iterations must lie in 0..=2**32 - 1")
    return iterations


@dataclass(frozen=True)
class PageRankResult:
    """Scores of :func:`pagerank`."""

    #: ``{node: score}`` in node ID order; the scores sum to 1 up to rounding.
    scores: dict[str, float]
    #: Iterations performed.
    iterations: int
    #: Whether the last iteration changed the scores by at most the tolerance (L1 norm).
    converged: bool

    def score(self, node: str) -> float:
        """Score of ``node`` (:class:`~chronograph.NodeNotFoundError`, a ``KeyError``, if it is not in
        the analysed snapshot)."""
        if not isinstance(node, str):
            raise TypeError(f"node must be a str, not {type(node).__name__}")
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

    def communities(self) -> list[list[str]]:
        """Nodes grouped by label: each community sorted, communities ordered by smallest ID."""
        groups: defaultdict[str, list[str]] = defaultdict(list)
        for node, label in self.labels.items():
            groups[label].append(node)
        return sorted((sorted(g) for g in groups.values()), key=lambda g: g[0].encode())


def pagerank(
    snapshot: Snapshot,
    *,
    damping: float = 0.85,
    max_iterations: int = 100,
    tolerance: float = 1e-10,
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
    scores, iterations, converged = _pagerank(snapshot, damping, _iterations(max_iterations), tolerance)
    return PageRankResult(dict(scores), iterations, converged)


def label_propagation(snapshot: Snapshot, *, max_iterations: int = 10) -> LabelPropagationResult:
    """Community detection by label propagation as defined by LDBC Graphalytics (CDLP).

    Every node starts with its own ID as label; in each synchronous iteration a node takes the
    label that is most frequent among its neighbors, ties going to the smallest label (UTF-8
    order). On a directed graph both incoming and outgoing arcs count, so a neighbor linked in
    both directions counts twice; a node without neighbors keeps its label. Stops after
    ``max_iterations`` or earlier at a fixed point.

    Raises :class:`~chronograph.InvalidValueError` unless ``0 <= max_iterations < 2**32``;
    ``TypeError`` if it is not an ``int``.
    """
    labels, iterations, converged = _label_propagation(snapshot, _iterations(max_iterations))
    return LabelPropagationResult(dict(labels), iterations, converged)
