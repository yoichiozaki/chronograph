"""A version as arrays, for the libraries that compute on arrays: :func:`to_csr`."""

from __future__ import annotations

from bisect import bisect_left
from collections.abc import Callable
from dataclasses import dataclass
from functools import cached_property
from typing import Any, Literal

from chronograph._errors import NodeNotFoundError
from chronograph._interop import _text
from chronograph._native import Snapshot, _csr_arrays, _csr_rows

__all__ = ["CsrArrays", "to_csr"]


@dataclass(frozen=True, eq=False, repr=False)
class CsrArrays:
    """The edges of a version in compressed sparse rows, made by :func:`to_csr`.

    A node is a number, its position in ``nodes``, which are sorted by ID. The entries of row ``i`` are at
    ``indptr[i]`` to ``indptr[i + 1] - 1`` of ``indices``, the other ends of the edges of node ``i`` in
    ascending order, and of ``weights``. ``indptr`` holds ``int64``, ``indices`` ``int32``, and ``weights``
    ``uint64``, or ``float64`` for the values of an attribute.

    The arrays are read-only ``memoryview`` objects, which NumPy and other libraries read in place:
    ``numpy.asarray(csr.indices)``. They stay as they are, whatever happens to the graph."""

    nodes: tuple[str, ...]
    indptr: memoryview
    indices: memoryview
    weights: memoryview
    directed: bool
    reverse: bool

    @cached_property
    def rows(self) -> memoryview:
        """The row of every entry (``int32``): with ``indices`` the coordinates of the entries."""
        return memoryview(_csr_rows(bytes(self.indptr))).cast("i")

    def index(self, node: str) -> int:
        """The number of a node (:class:`~chronograph.NodeNotFoundError` if there is no such node)."""
        node = _text("a node ID", node)
        at = bisect_left(self.nodes, node)
        if self.nodes[at : at + 1] != (node,):
            raise NodeNotFoundError(node)
        return at

    def to_scipy(self, dtype: Any = None) -> Any:
        """The adjacency matrix as a ``scipy.sparse.csr_array`` with copies of the arrays, its values
        converted to ``dtype`` if one is given. SciPy is optional and imported only here."""
        try:
            import numpy
            from scipy.sparse import csr_array
        except ImportError as exc:
            raise ImportError("to_scipy requires scipy (pip install scipy)") from exc
        n = len(self.nodes)
        parts = (numpy.array(self.weights, dtype), numpy.array(self.indices), numpy.array(self.indptr))
        return csr_array(parts, shape=(n, n))

    def __reduce__(self) -> tuple[Callable[..., CsrArrays], tuple[object, ...]]:
        arrays = (bytes(self.indptr), bytes(self.indices), bytes(self.weights), self.weights.format)
        return _arrays, (self.nodes, *arrays, self.directed, self.reverse)

    def __repr__(self) -> str:
        kind = f"{'directed' if self.directed else 'undirected'}{', reverse' if self.reverse else ''}"
        return f"CsrArrays({len(self.nodes)} nodes, {len(self.indices)} entries, {kind})"


def _arrays(
    nodes: tuple[str, ...],
    indptr: bytes,
    indices: bytes,
    weights: bytes,
    kind: Literal["Q", "d"],
    directed: bool,
    reverse: bool,
) -> CsrArrays:
    values: Any = memoryview(weights).cast(kind)
    return CsrArrays(nodes, memoryview(indptr).cast("q"), memoryview(indices).cast("i"), values, directed, reverse)


def to_csr(snapshot: Snapshot, *, weight: str | None = None, reverse: bool = False) -> CsrArrays:
    """The edges of a version as arrays in compressed sparse rows (CSR), for SciPy, NumPy and the graph
    libraries that build a graph from arrays (``docs/recipes.md`` has the lines for some of them).

    Row ``i`` has the edges that leave the ``i``-th node in the order of the IDs, or with ``reverse=True``
    those that arrive at it. An undirected graph has every edge in the rows of both of its ends (a self-loop
    once), and a multigraph one entry per connected pair, with the smallest of the weights.

    The weights are the exact integers. With ``weight`` they are the values of this edge attribute as floats,
    read as the functions of the library with that argument read them: an edge without the attribute has its
    integer weight, and a value that is no number, ``nan`` or ``-inf`` is an
    :class:`~chronograph.InvalidValueError`.

    The arrays come from the view on which the library runs, which a version keeps once it has been made.
    So a call copies some memory, and makes no object for an edge.

    Example::

        from scipy.sparse.csgraph import dijkstra

        csr = cg.to_csr(snapshot)
        distances = dijkstra(csr.to_scipy(), indices=csr.index("depot"))
        print(dict(zip(csr.nodes, distances)))
    """
    nodes, indptr, indices, weights, directed = _csr_arrays(snapshot, weight, reverse)
    return _arrays(nodes, indptr, indices, weights, "Q" if weight is None else "d", directed, reverse)
