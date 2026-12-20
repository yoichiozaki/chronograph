"""Exception hierarchy of chronograph.

Every error chronograph raises for an invalid operation is a :class:`ChronographError` and
also an instance of the built-in exception that describes its category, so code written
against the built-ins keeps working:

* :class:`NotFoundError` (a :class:`KeyError`): a node or edge does not exist in the addressed
  version.
* :class:`InvalidValueError` (a :class:`ValueError`): invalid arguments, duplicates and
  invalid version relationships.
* :class:`LimitExceededError` (an :class:`OverflowError`): a numeric limit would be exceeded.

Arguments of the wrong type raise the built-in :class:`TypeError`. A failed operation never
changes any graph, snapshot or index.

All details live in ``args``, so every exception pickles and compares like a built-in one.
"""

from __future__ import annotations

__all__ = [
    "ChronographError",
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
    "NodeExistsError",
    "NodeNotFoundError",
    "NotAcyclicError",
    "NotFoundError",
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


class LimitExceededError(ChronographError, OverflowError):
    """A numeric limit would be exceeded: a weight above ``2**64 - 1``, a distance or component
    size beyond the supported range, or too many distinct node IDs in one lineage."""
