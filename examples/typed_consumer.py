"""A strictly typed consumer of the public API (checked with ``mypy --strict``)."""

from __future__ import annotations

from typing import TYPE_CHECKING

import chronograph as cg

if TYPE_CHECKING:
    from chronograph._native import ComponentsStats, Direction, Mode, PathsStats, Policy


def build(edges: list[tuple[str, str, int]], directed: bool = True) -> cg.Snapshot:
    return cg.from_edges(edges, directed=directed, message="typed consumer")


def require_distance(paths: cg.Paths, node: str) -> int:
    d = paths.distance_to(node)
    if d is None:
        raise LookupError(f"{node} is unreachable")
    return d


def summarize(paths: cg.Paths) -> str:
    stats: PathsStats = paths.stats
    mode: Mode = paths.mode
    policy: Policy = paths.policy
    direction: Direction = paths.direction
    return (
        f"{mode} ({policy}, {direction}): {stats['changed_labels']} labels, "
        f"{stats['scanned_edges']} arcs scanned, {stats['invalidated_labels']} invalidated"
    )


def index(snapshot: cg.Snapshot, root: str, policy: Policy, direction: Direction) -> cg.Paths:
    return cg.sssp(snapshot, root, policy=policy, direction=direction)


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

    dynamic = index(snap, "a", "dynamic", "forward")
    closure = snap.branch()
    closure.remove_edges([("b", "c")])
    repaired = dynamic.at(closure.commit("closure"))
    distances: dict[str, int] = repaired.distances()
    assert distances == {"a": 0, "b": 2, "c": 5}
    tree: dict[str, str] = repaired.tree()
    assert tree == {"b": "a", "c": "a"}
    towards_c = index(snap, "c", "conservative", "reverse")
    assert towards_c.path_to("a") == ["a", "b", "c"]

    comps: cg.Components = cg.connectivity(build([("x", "y", 1)], directed=False))
    assert comps.connected("x", "y")
    comp_stats: ComponentsStats = comps.stats
    assert comp_stats["mode"] == "build"
    groups: list[list[str]] = cg.connectivity(snap, weak=True).components()
    assert groups == [["a", "b", "c"]]

    restored = cg.Snapshot.from_bytes(snap.to_bytes())
    assert restored.edges() == snap.edges()
    try:
        cg.topological_sort(child.snapshot)
    except cg.NotAcyclicError as exc:
        cycle: list[str] = exc.cycle
        assert cycle[0] == cycle[-1]
    try:
        snap.weight("a", "zz")
    except cg.NodeNotFoundError as exc:
        missing: str = exc.node
        assert missing == "zz"
    print(summarize(child))
    print(summarize(repaired))


if __name__ == "__main__":
    main()
