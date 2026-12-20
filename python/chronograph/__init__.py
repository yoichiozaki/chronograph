"""Chronograph: versioned graphs with cheap branches, diffs and incremental indexes.

Build a weighted graph in a mutable :class:`Graph`, freeze versions with :meth:`Graph.commit`,
branch cheaply from any :class:`Snapshot`, compare versions with :func:`diff`, and keep
shortest-path (:func:`sssp`) and connectivity (:func:`connectivity`) indexes current with
``index.at(descendant)``, which updates incrementally when the changes allow it and rebuilds
otherwise (see ``index.mode`` and ``index.stats``).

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

Commit order is discrete version history, not real-world time.
"""

from chronograph._native import (
    Components,
    Diff,
    Graph,
    Paths,
    Snapshot,
    __version__,
    bfs,
    connectivity,
    dfs,
    diff,
    shortest_path,
    sssp,
)

__all__ = [
    "Components",
    "Diff",
    "Graph",
    "Paths",
    "Snapshot",
    "__version__",
    "bfs",
    "connectivity",
    "dfs",
    "diff",
    "shortest_path",
    "sssp",
]
