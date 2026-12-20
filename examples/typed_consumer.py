"""A strictly typed consumer of the public API (checked with ``mypy --strict``)."""

from __future__ import annotations

from typing import TYPE_CHECKING

import chronograph as cg

if TYPE_CHECKING:
    from chronograph._native import Mode, PathsStats


def build(edges: list[tuple[str, str, int]], directed: bool = True) -> cg.Snapshot:
    g = cg.Graph(directed=directed)
    g.add_nodes(sorted({n for u, v, _ in edges for n in (u, v)}))
    g.add_edges(edges)
    return g.commit("typed consumer")


def require_distance(paths: cg.Paths, node: str) -> int:
    d = paths.distance_to(node)
    if d is None:
        raise LookupError(f"{node} is unreachable")
    return d


def summarize(paths: cg.Paths) -> str:
    stats: PathsStats = paths.stats
    mode: Mode = paths.mode
    return f"{mode}: {stats['changed_labels']} labels, {stats['scanned_edges']} arcs scanned"


def main() -> None:
    snap = build([("a", "b", 2), ("b", "c", 2), ("a", "c", 5)])
    paths = cg.sssp(snap, "a")
    work = snap.branch()
    work.add_edge("c", "a", 1)
    work.set_weight("a", "c", 3)
    child = paths.at(work.commit("cheaper a-c"))
    assert require_distance(child, "c") == 3
    changes: dict[str, tuple[int | None, int | None]] = paths.diff(child)
    assert changes == {"c": (4, 3)}
    route: list[str] | None = child.path_to("c")
    assert route == ["a", "c"]
    delta: cg.Diff = cg.diff(snap, child.snapshot)
    assert delta.weight_changes == [("a", "c", 5, 3)]
    comps: cg.Components = cg.connectivity(build([("x", "y", 1)], directed=False))
    assert comps.connected("x", "y")
    print(summarize(child))


if __name__ == "__main__":
    main()
