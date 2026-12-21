"""Chronograph: versioned graphs with cheap branches, diffs and incremental indexes.

Build a weighted graph in a mutable :class:`Graph`, freeze versions with :meth:`Graph.commit`,
branch cheaply from any :class:`Snapshot`, compare versions with :func:`diff`, combine branches
with :func:`merge`, and keep indexes current with ``index.at(descendant)``, which updates
incrementally when the changes allow it and rebuilds otherwise (see ``index.mode`` and
``index.stats``): shortest paths (:func:`sssp`), connectivity (:func:`connectivity`), strongly
connected components (:func:`strong_components`), triangles and clustering (:func:`triangles`),
core numbers (:func:`core_numbers`) and maximum flows (:func:`max_flow`). With
``policy="dynamic"`` removals and unfavourable weight changes are repaired incrementally too.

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

Commit order is discrete version history, not real-world time. Nodes and edges can carry
versioned attributes (``g.add_node("a", {"kind": "user"})``, ``snapshot.node_attrs("a")``)
that diffs, merges, histories and serialization include. Every error raised for an invalid
operation is a :class:`ChronographError` (see ``chronograph._errors`` for the hierarchy) and
leaves all objects unchanged.
"""

from chronograph import algorithms, generators
from chronograph._analytics import LabelPropagationResult, PageRankResult, label_propagation, pagerank
from chronograph._errors import (
    AttributeNotFoundError,
    ChronographError,
    CommitNotFoundError,
    Conflict,
    ConvergenceError,
    DuplicateAttributeError,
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
    NegativeCycleError,
    NodeExistsError,
    NodeNotFoundError,
    NotAcyclicError,
    NotConnectedError,
    NotFastForwardError,
    NotFoundError,
    ParallelEdgeExistsError,
    ParallelEdgeNotFoundError,
    QuerySyntaxError,
    RefConflictError,
    RefNotFoundError,
    ReplayConflictError,
    RepositoryError,
    RepositoryLockedError,
    SinkMissingError,
    SnapshotFormatError,
    SourceMissingError,
)
from chronograph._interop import from_edges, from_networkx, load, save, to_networkx
from chronograph._native import (
    SNAPSHOT_FORMAT_VERSION,
    CommitInfo,
    Components,
    CoreNumbers,
    Diff,
    Graph,
    LocalIndex,
    MaxFlow,
    PageRankIndex,
    Paths,
    Repository,
    Snapshot,
    StrongComponents,
    Transaction,
    Triangles,
    __version__,
    amend,
    articulation_points,
    bfs,
    bridges,
    common_ancestor,
    connectivity,
    core_numbers,
    dfs,
    diff,
    diff_by_content,
    diff_since_common_ancestor,
    dominator_tree,
    local_index,
    max_flow,
    merge,
    minimum_spanning_forest,
    pagerank_index,
    rebase,
    revert,
    shortest_path,
    sssp,
    strong_components,
    strongly_connected_components,
    topological_sort,
    triangles,
)
from chronograph._query import QueryResult, query
from chronograph._types import AttrInput, AttrValue

__all__ = [
    "SNAPSHOT_FORMAT_VERSION",
    "AttrInput",
    "AttrValue",
    "AttributeNotFoundError",
    "ChronographError",
    "CommitInfo",
    "CommitNotFoundError",
    "Components",
    "Conflict",
    "ConvergenceError",
    "CoreNumbers",
    "Diff",
    "DuplicateAttributeError",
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
    "LabelPropagationResult",
    "LimitExceededError",
    "LineageError",
    "LocalIndex",
    "MaxFlow",
    "MergeConflictError",
    "NegativeCycleError",
    "NodeExistsError",
    "NodeNotFoundError",
    "NotAcyclicError",
    "NotConnectedError",
    "NotFastForwardError",
    "NotFoundError",
    "PageRankIndex",
    "PageRankResult",
    "ParallelEdgeExistsError",
    "ParallelEdgeNotFoundError",
    "Paths",
    "QueryResult",
    "QuerySyntaxError",
    "RefConflictError",
    "RefNotFoundError",
    "ReplayConflictError",
    "Repository",
    "RepositoryError",
    "RepositoryLockedError",
    "SinkMissingError",
    "Snapshot",
    "SnapshotFormatError",
    "SourceMissingError",
    "StrongComponents",
    "Transaction",
    "Triangles",
    "__version__",
    "algorithms",
    "amend",
    "articulation_points",
    "bfs",
    "bridges",
    "common_ancestor",
    "connectivity",
    "core_numbers",
    "dfs",
    "diff",
    "diff_by_content",
    "diff_since_common_ancestor",
    "dominator_tree",
    "from_edges",
    "from_networkx",
    "generators",
    "label_propagation",
    "load",
    "local_index",
    "max_flow",
    "merge",
    "minimum_spanning_forest",
    "pagerank",
    "pagerank_index",
    "query",
    "rebase",
    "revert",
    "save",
    "shortest_path",
    "sssp",
    "strong_components",
    "strongly_connected_components",
    "to_networkx",
    "topological_sort",
    "triangles",
]
