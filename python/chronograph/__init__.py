"""Chronograph: versioned graphs with cheap branches, diffs and incremental indexes.

Build a weighted graph in a mutable :class:`Graph`, freeze versions with :meth:`Graph.commit`,
branch cheaply from any :class:`Snapshot`, compare versions with :func:`diff`, combine branches
with :func:`merge`, and keep shortest-path (:func:`sssp`) and connectivity (:func:`connectivity`)
indexes current with ``index.at(descendant)``, which updates incrementally when the changes allow
it and rebuilds otherwise (see ``index.mode`` and ``index.stats``). With ``policy="dynamic"``
removals and cost increases are repaired incrementally too.

Example::

    import chronograph as cg

    g = cg.Graph(directed=True)
    g.add_nodes(["Tokyo", "Osaka", "Fukuoka"])
    g.add_edges([("Tokyo", "Osaka", 5), ("Osaka", "Fukuoka", 4)])
    base = g.commit("baseline")
    paths = cg.sssp(base, "Tokyo")
    express = base.branch()
    express.add_edge("Tokyo", "Fukuoka", 6)
    fast = paths.at(express.commit("new link"))
    assert (paths.distance_to("Fukuoka"), fast.distance_to("Fukuoka")) == (9, 6)

Commit order is discrete version history, not real-world time. Every error raised for an
invalid operation is a :class:`ChronographError` (see ``chronograph._errors`` for the
hierarchy) and leaves all objects unchanged.
"""

from chronograph._errors import (
    ChronographError,
    Conflict,
    DuplicateEdgeError,
    DuplicateNodeError,
    EdgeExistsError,
    EdgeNotFoundError,
    GraphKindError,
    IndexMismatchError,
    InvalidNodeIdError,
    InvalidValueError,
    InvalidWeightError,
    LimitExceededError,
    LineageError,
    MergeConflictError,
    NodeExistsError,
    NodeNotFoundError,
    NotAcyclicError,
    NotFoundError,
    SnapshotFormatError,
    SourceMissingError,
)
from chronograph._interop import from_edges, from_networkx, load, save, to_networkx
from chronograph._native import (
    SNAPSHOT_FORMAT_VERSION,
    Components,
    Diff,
    Graph,
    Paths,
    Snapshot,
    __version__,
    bfs,
    common_ancestor,
    connectivity,
    dfs,
    diff,
    diff_since_common_ancestor,
    merge,
    minimum_spanning_forest,
    shortest_path,
    sssp,
    strongly_connected_components,
    topological_sort,
)

__all__ = [
    "SNAPSHOT_FORMAT_VERSION",
    "ChronographError",
    "Components",
    "Conflict",
    "Diff",
    "DuplicateEdgeError",
    "DuplicateNodeError",
    "EdgeExistsError",
    "EdgeNotFoundError",
    "Graph",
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
    "NotFoundError",
    "Paths",
    "Snapshot",
    "SnapshotFormatError",
    "SourceMissingError",
    "__version__",
    "bfs",
    "common_ancestor",
    "connectivity",
    "dfs",
    "diff",
    "diff_since_common_ancestor",
    "from_edges",
    "from_networkx",
    "load",
    "merge",
    "minimum_spanning_forest",
    "save",
    "shortest_path",
    "sssp",
    "strongly_connected_components",
    "to_networkx",
    "topological_sort",
]
