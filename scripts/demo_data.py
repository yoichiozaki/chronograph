#!/usr/bin/env python3
"""Generates the data for the interactive demo by running the installed ``chronograph`` package.

Every number on the demo page comes from this script's run against the real library (the
version and source commit are embedded). Usage:

    python scripts/demo_data.py build/site/demo/data.json
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path
from typing import Any

import chronograph as cg

ROOT = Path(__file__).resolve().parents[1]


def snapshot_view(s: cg.Snapshot) -> dict[str, Any]:
    return {
        "version_id": s.version_id,
        "parent_id": s.parent_id,
        "message": s.message,
        "nodes": s.nodes(),
        "edges": s.edges(),
    }


def paths_view(p: cg.Paths, s: cg.Snapshot) -> dict[str, Any]:
    return {
        "mode": p.mode,
        "stats": p.stats,
        "distances": {n: p.distance_to(n) for n in s.nodes()},
        "paths": {n: p.path_to(n) for n in s.nodes()},
    }


def dynamic_view(p: cg.Paths) -> dict[str, Any]:
    """How the same index version is produced under the dynamic policy."""
    return {"mode": p.mode, "stats": p.stats}


def diff_view(d: cg.Diff) -> dict[str, Any]:
    return {
        "added_nodes": d.added_nodes,
        "removed_nodes": d.removed_nodes,
        "added_edges": d.added_edges,
        "removed_edges": d.removed_edges,
        "weight_changes": d.weight_changes,
    }


def tokyo() -> dict[str, Any]:
    pos = {"Tokyo": (0.9, 0.42), "Nagoya": (0.62, 0.1), "Osaka": (0.4, 0.5), "Fukuoka": (0.08, 0.86)}
    g = cg.Graph(directed=True)
    for n in ("Tokyo", "Nagoya", "Osaka", "Fukuoka"):
        g.add_node(n)
    g.add_edge("Tokyo", "Nagoya", 3)
    g.add_edge("Nagoya", "Osaka", 2)
    g.add_edge("Tokyo", "Osaka", 9)
    g.add_edge("Osaka", "Fukuoka", 4)
    base = g.commit("baseline")
    paths = cg.sssp(base, "Tokyo")
    live = paths.with_policy("dynamic")
    express = base.branch()
    express.add_edge("Tokyo", "Fukuoka", 6)
    e = express.commit("new link Tokyo-Fukuoka")
    outage = base.branch()
    outage.remove_edge("Nagoya", "Osaka")
    o = outage.commit("closure Nagoya-Osaka")
    versions = []
    for snap, idx in ((base, paths), (e, paths.at(e)), (o, paths.at(o))):
        versions.append(
            {
                **snapshot_view(snap),
                "index": paths_view(idx, snap),
                "dynamic": dynamic_view(live.at(snap)),
                "distance_diff_from_baseline": paths.diff(idx),
                "diff_from_baseline": diff_view(cg.diff(base, snap)),
            }
        )
    return {
        "title": "Tokyo what-if (README example)",
        "directed": True,
        "source": "Tokyo",
        "positions": pos,
        "versions": versions,
        "sibling_diff": {"from": e.version_id, "to": o.version_id, "diff": diff_view(cg.diff(e, o))},
    }


def grid() -> dict[str, Any]:
    side = 9
    name = lambda r, c: f"r{r}c{c}"  # noqa: E731
    pos = {name(r, c): ((c + 0.5) / side, (r + 0.5) / side) for r in range(side) for c in range(side)}
    g = cg.Graph(directed=False)
    g.add_nodes(pos)
    edges = []
    for r in range(side):
        for c in range(side):
            w = 1 + (r * 7 + c * 3) % 4
            if c + 1 < side:
                edges.append((name(r, c), name(r, c + 1), w))
            if r + 1 < side:
                edges.append((name(r, c), name(r + 1, c), 1 + (r * 5 + c) % 4))
    g.add_edges(edges)
    base = g.commit("city grid")
    paths = cg.sssp(base, "r0c0")
    live = paths.with_policy("dynamic")
    scenarios = []
    b1 = base.branch()
    b1.add_edge("r0c0", "r4c4", 3)
    s1 = b1.commit("express tunnel r0c0-r4c4")
    b2 = base.branch()
    b2.set_weight("r6c6", "r6c7", 0)
    b2.set_weight("r6c7", "r7c7", 0)
    s2 = b2.commit("two local repaves")
    b3 = base.branch()
    b3.remove_edge("r0c0", "r0c1")
    s3 = b3.commit("closure r0c0-r0c1")
    b4 = s1.branch()
    b4.add_edge("r4c4", "r8c8", 2)
    s4 = b4.commit("extend tunnel to r8c8")
    for snap, parent in ((s1, base), (s2, base), (s3, base), (s4, s1)):
        idx = paths.at(snap)
        scenarios.append(
            {
                **snapshot_view(snap),
                "index": paths_view(idx, snap),
                "dynamic": dynamic_view(live.at(snap)),
                "distance_diff_from_baseline": paths.diff(idx),
                "diff_from_parent": diff_view(cg.diff(parent, snap)),
            }
        )
    comps = cg.connectivity(base)
    b5 = base.branch()
    for c in range(side):
        b5.remove_edge(name(4, c), name(5, c))
    s5 = b5.commit("river cuts the grid")
    cut = comps.at(s5)
    b6 = s5.branch()
    b6.add_edge("r4c8", "r5c8", 5)
    s6 = b6.commit("one bridge")
    bridge = cut.at(s6)
    return {
        "title": "City grid: four branches from one baseline",
        "directed": False,
        "source": "r0c0",
        "positions": pos,
        "baseline": {**snapshot_view(base), "index": paths_view(paths, base)},
        "versions": scenarios,
        "connectivity": [
            {
                "version": snapshot_view(base),
                "components": comps.component_count,
                "mode": comps.mode,
                "stats": comps.stats,
                "north_south_connected": comps.connected("r0c0", "r8c8"),
            },
            {
                "version": snapshot_view(s5),
                "components": cut.component_count,
                "mode": cut.mode,
                "stats": cut.stats,
                "north_south_connected": cut.connected("r0c0", "r8c8"),
            },
            {
                "version": snapshot_view(s6),
                "components": bridge.component_count,
                "mode": bridge.mode,
                "stats": bridge.stats,
                "north_south_connected": bridge.connected("r0c0", "r8c8"),
            },
        ],
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument(
        "out",
        nargs="?",
        type=Path,
        default=ROOT / "build" / "site" / "demo" / "data.json",
        help="output JSON file (default: build/site/demo/data.json)",
    )
    out: Path = ap.parse_args(argv).out
    out.parent.mkdir(parents=True, exist_ok=True)
    commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, capture_output=True, text=True)
    import chronograph._native as native

    data = {
        "generated_by": f"chronograph {cg.__version__}",
        "source_commit": commit.stdout.strip() or "unknown",
        "native_module": Path(native.__file__).name,
        "python": sys.version.split()[0],
        "scenarios": [tokyo(), grid()],
    }
    out.write_text(json.dumps(data, indent=1), encoding="utf-8")
    print(f"wrote {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
