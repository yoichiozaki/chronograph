"""Exception hierarchy of chronograph.

Every error chronograph raises for an invalid operation is a :class:`ChronographError` and
also an instance of the built-in exception that describes its category, so code written
against the built-ins keeps working:

* :class:`NotFoundError` (a :class:`KeyError`): a node or edge does not exist in the addressed
  version.
* :class:`InvalidValueError` (a :class:`ValueError`): invalid arguments, duplicates and
  invalid version relationships. :class:`NotConnectedError` is the subclass for measures that
  need a connected graph.
* :class:`LimitExceededError` (an :class:`OverflowError`): a numeric limit would be exceeded.
* :class:`ConvergenceError` (a :class:`RuntimeError`): an iterative algorithm did not converge.

Arguments of the wrong type raise the built-in :class:`TypeError`. A failed operation never
changes any graph, snapshot or index.

All details live in ``args``, so every exception pickles and compares like a built-in one.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Literal

__all__ = [
    "ChronographError",
    "Conflict",
    "ConvergenceError",
    "DuplicateEdgeError",
    "DuplicateNodeError",
    "EdgeExistsError",
    "EdgeNotFoundError",
    "GraphKindError",
    "IndexMismatchError",
    "InvalidNodeIdError",
    "InvalidValueError",
    "InvalidWeightError",
    "LimitExceededError",
    "LineageError",
    "MergeConflictError",
    "NodeExistsError",
    "NodeNotFoundError",
    "NotAcyclicError",
    "NotConnectedError",
    "NotFoundError",
    "SinkMissingError",
    "SnapshotFormatError",
    "SourceMissingError",
]


class ChronographError(Exception):
    """Base class of every error chronograph raises for an invalid operation."""


class NotFoundError(ChronographError, KeyError):
    """A referenced node or edge does not exist in the addressed version."""

    def __str__(self) -> str:
        if len(self.args) == 1 and isinstance(self.args[0], str):
            return self.args[0]
        return super().__str__()


class NodeNotFoundError(NotFoundError):
    """A node does not exist. ``args[0]`` (and :attr:`node`) is the node ID."""

    @property
    def node(self) -> str:
        """The missing node ID."""
        return str(self.args[0])

    def __str__(self) -> str:
        return f"node {self.args[0]!r} not found"


class EdgeNotFoundError(NotFoundError):
    """An edge does not exist. ``args[0]`` (and :attr:`edge`) is the ``(u, v)`` pair as given."""

    @property
    def edge(self) -> tuple[str, str]:
        """The missing edge as ``(u, v)``."""
        u, v = self.args[0]
        return (str(u), str(v))

    def __str__(self) -> str:
        u, v = self.args[0]
        return f"edge ({u!r}, {v!r}) not found"


class InvalidValueError(ChronographError, ValueError):
    """Invalid argument, duplicate entity or invalid version relationship."""

    def __str__(self) -> str:
        return str(self.args[0]) if self.args else ""


class _NodeDetail(InvalidValueError):
    @property
    def node(self) -> str:
        """The node ID the error refers to."""
        return str(self.args[1])


class _EdgeDetail(InvalidValueError):
    @property
    def edge(self) -> tuple[str, str]:
        """The edge ``(u, v)`` the error refers to, as given."""
        u, v = self.args[1]
        return (str(u), str(v))


class InvalidNodeIdError(InvalidValueError):
    """A node ID was the empty string."""


class InvalidWeightError(InvalidValueError):
    """An edge weight was negative (weights are integers in ``0..=2**64 - 1``)."""


class NodeExistsError(_NodeDetail):
    """``add_node``/``add_nodes`` for a node that already exists (see :attr:`node`)."""


class EdgeExistsError(_EdgeDetail):
    """``add_edge``/``add_edges`` for an edge that already exists, in either orientation if
    undirected (see :attr:`edge`)."""


class DuplicateNodeError(_NodeDetail):
    """A batch listed the same node twice (see :attr:`node`)."""


class DuplicateEdgeError(_EdgeDetail):
    """A batch listed the same edge twice, in either orientation if undirected (see
    :attr:`edge`)."""


class LineageError(InvalidValueError):
    """The objects belong to unrelated lineages, or an index was moved to a version that is not
    its own version or a descendant of it."""


class SourceMissingError(_NodeDetail):
    """The root node of a shortest-path index does not exist in the target version (see
    :attr:`node`)."""


class SinkMissingError(_NodeDetail):
    """The sink of a maximum-flow index does not exist in the target version (see
    :attr:`node`)."""


class IndexMismatchError(InvalidValueError):
    """Two shortest-path indexes cannot be compared: different roots or directions."""


class GraphKindError(InvalidValueError):
    """The operation is only defined for directed (or only for undirected) graphs."""


class NotAcyclicError(InvalidValueError):
    """The graph has a directed cycle; :attr:`cycle` lists one."""

    @property
    def cycle(self) -> list[str]:
        """Node IDs of one cycle, starting and ending at the same node (``[a, a]`` for a
        self-loop)."""
        return [str(n) for n in self.args[1]]


class SnapshotFormatError(InvalidValueError):
    """Serialized snapshot data is malformed, truncated, corrupted or of an unsupported
    format version."""


@dataclass(frozen=True)
class Conflict:
    """One reason a change set or merge cannot be applied (see :class:`MergeConflictError`).

    ``kind`` is one of:

    * ``"edge"``: the workspace holds a value for :attr:`edge` that is neither the change's
      starting value (:attr:`base`) nor its result (:attr:`theirs`); :attr:`ours` is the value
      found. Weights are ``None`` when the edge is absent.
    * ``"node_in_use"``: the change removes :attr:`node`, but the workspace has incident
      :attr:`edges` the change keeps.
    * ``"missing_endpoint"``: the change adds or keeps :attr:`edge`, but its endpoint
      :attr:`node` would not exist.
    """

    kind: Literal["edge", "node_in_use", "missing_endpoint"]
    edge: tuple[str, str] | None = None
    node: str | None = None
    base: int | None = None
    ours: int | None = None
    theirs: int | None = None
    edges: tuple[tuple[str, str], ...] = ()


class MergeConflictError(InvalidValueError):
    """A change set (``Graph.apply_diff``) or merge (``merge``) could not be applied; nothing
    was changed. :attr:`conflicts` lists every conflict."""

    @property
    def conflicts(self) -> list[Conflict]:
        """Every conflict found, in change-set order."""
        out = []
        for kind, edge, node, base, ours, theirs, edges in self.args[1]:
            out.append(
                Conflict(
                    kind=kind,
                    edge=None if edge is None else (str(edge[0]), str(edge[1])),
                    node=node,
                    base=base,
                    ours=ours,
                    theirs=theirs,
                    edges=tuple((str(u), str(v)) for u, v in edges),
                )
            )
        return out


class LimitExceededError(ChronographError, OverflowError):
    """A numeric limit would be exceeded: a weight above ``2**64 - 1``, a distance or component
    size beyond the supported range, or too many distinct node IDs in one lineage."""


class NotConnectedError(InvalidValueError):
    """The measure needs a connected graph (strongly connected if directed), for example an
    eccentricity, the diameter or the average shortest path length, and the graph is not."""


class ConvergenceError(ChronographError, RuntimeError):
    """An iterative method (eigenvector, Katz or HITS centrality, ...) did not reach its
    tolerance within the iteration limit, available as :attr:`iterations`."""

    def __str__(self) -> str:
        return str(self.args[0]) if self.args else ""

    @property
    def iterations(self) -> int:
        """The iteration limit that was reached."""
        return int(self.args[1])
