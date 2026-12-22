"""Black-box tests of the incremental dominator-tree index (``cg.dominators``) of the installed
package.

Random branching histories under both update policies compare every index version (built,
advanced incrementally, and advanced from an older version) with a pure-Python oracle written
from the definition (``d`` dominates ``v`` when deleting ``d`` disconnects ``v`` from the root),
with ``cg.dominator_tree`` on the same snapshot and, when installed, with NetworkX's
``immediate_dominators`` (``CHRONOGRAPH_REQUIRE_NETWORKX=1``, set by ``scripts/verify.py`` and
CI, turns its absence into a failure).
"""

from __future__ import annotations

import copy
import gc
import itertools
import os
import pickle
import random
import unittest
import weakref
from typing import Any, assert_type

import chronograph as cg

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None

REQUIRE_NETWORKX = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"


class Model:
    """Plain-set graph content mirrored by every edit."""

    def __init__(self, directed: bool) -> None:
        self.directed = directed
        self.nodes: set[str] = set()
        self.edges: set[tuple[str, str]] = set()

    def key(self, u: str, v: str) -> tuple[str, str]:
        return (u, v) if self.directed or u <= v else (v, u)

    def reachable(self, root: str, *, without: str | None = None) -> set[str]:
        succ: dict[str, list[str]] = {n: [] for n in self.nodes}
        for u, v in self.edges:
            succ[u].append(v)
            if not self.directed:
                succ[v].append(u)
        seen = {root}
        stack = [root]
        while stack:
            for y in succ[stack.pop()]:
                if y != without and y not in seen:
                    seen.add(y)
                    stack.append(y)
        return seen


def oracle(m: Model, root: str) -> tuple[dict[str, str], dict[str, set[str]]]:
    """Immediate dominators (in ID order) and dominator sets of the reachable nodes, by
    definition: ``d`` dominates ``v`` when ``v`` is ``d`` or the root, or deleting ``d``
    disconnects ``v`` from the root; the immediate dominator is the strict dominator with the
    most dominators of its own."""
    reach = m.reachable(root)
    doms = {v: {root, v} for v in reach}
    for d in reach - {root}:
        for v in reach - m.reachable(root, without=d) - {d}:
            doms[v].add(d)
    idom = {v: max(ds - {v}, key=lambda d: len(doms[d])) for v, ds in doms.items() if v != root}
    return dict(sorted(idom.items())), doms


def random_edit(rng: random.Random, g: cg.Graph, m: Model, root: str, counter: list[int]) -> None:
    """Node additions and removals (never the root), arc insertions (to and from unreachable
    nodes too), removals and self-loops."""
    nodes = sorted(m.nodes)
    roll = rng.randrange(10)
    if roll == 0:
        counter[0] += 1
        name = f"x{counter[0]:03d}"
        g.add_node(name)
        m.nodes.add(name)
    elif roll == 1 and len(nodes) > 3:
        name = rng.choice(nodes)
        if name != root:
            g.remove_node(name)
            m.nodes.discard(name)
            m.edges = {e for e in m.edges if name not in e}
    elif roll in (2, 3) and m.edges:
        u, v = rng.choice(sorted(m.edges))
        g.remove_edge(u, v)
        m.edges.discard((u, v))
    else:
        u, v = rng.choice(nodes), rng.choice(nodes)
        if roll == 4:
            v = u
        k = m.key(u, v)
        if k not in m.edges:
            g.add_edge(u, v, rng.randrange(9))
            m.edges.add(k)


def random_history(seed: int, directed: bool, steps: int) -> list[tuple[cg.Snapshot, Model]]:
    rng = random.Random(seed)
    m = Model(directed)
    names = [f"v{i:02d}" for i in range(6 + rng.randrange(6))]
    m.nodes = set(names)
    # A path from the root gives the tree some depth; random arcs give it variety.
    for u, v in itertools.pairwise(names):
        if rng.randrange(3):
            m.edges.add(m.key(u, v))
    for _ in range(rng.randrange(len(names))):
        m.edges.add(m.key(rng.choice(names), rng.choice(names)))
    g = cg.Graph(directed=directed)
    g.add_nodes(sorted(m.nodes))
    g.add_edges([(u, v, 1) for u, v in sorted(m.edges)])
    out = [(g.commit("base"), copy.deepcopy(m))]
    counter = [0]
    for step in range(steps):
        for _ in range(1 + rng.randrange(3)):
            random_edit(rng, g, m, "v00", counter)
        out.append((g.commit(f"step {step}"), copy.deepcopy(m)))
    return out


class Dominators(unittest.TestCase):
    def check(self, m: Model, index: cg.Dominators, ctx: str) -> None:
        idom, doms = oracle(m, "v00")
        self.assertEqual(index.tree(), idom, ctx)
        self.assertEqual(cg.dominator_tree(index.snapshot, "v00"), idom, ctx)
        self.assertEqual(index.reachable_count, len(doms), ctx)
        for v in sorted(m.nodes):
            self.assertEqual(index.idom(v), idom.get(v), f"{ctx}: idom({v})")
            self.assertEqual(index.is_reachable(v), v in doms, ctx)
            for a in sorted(m.nodes):
                self.assertEqual(index.dominates(a, v), a in doms.get(v, ()), f"{ctx}: dominates({a}, {v})")

    def test_random_histories_match_the_definition_under_both_policies(self) -> None:
        modes: dict[str, int] = {}
        for seed in range(36):
            directed = seed % 3 != 2
            history = random_history(seed, directed, 14)
            base, base_model = history[0]
            conservative = cg.dominators(base, "v00")
            dynamic = cg.dominators(base, "v00", policy="dynamic")
            self.check(base_model, conservative, f"seed {seed} base")
            rng = random.Random(seed)
            for step, (snap, m) in enumerate(history[1:]):
                conservative = conservative.at(snap)
                dynamic = dynamic.at(snap)
                for kind, index in (("conservative", conservative), ("dynamic", dynamic)):
                    self.check(m, index, f"seed {seed} step {step} {kind}")
                    modes[f"{kind} {index.mode}"] = modes.get(f"{kind} {index.mode}", 0) + 1
                old, _ = history[rng.randrange(step + 1)]
                jump = cg.dominators(old, "v00", policy=rng.choice(["conservative", "dynamic"])).at(snap)
                self.check(m, jump, f"seed {seed} step {step} jump")
        # Both policies stayed incremental often; the conservative one also rebuilt.
        self.assertGreater(modes.get("dynamic incremental", 0), 200, modes)
        self.assertGreater(modes.get("conservative incremental", 0), 100, modes)
        self.assertGreater(modes.get("conservative rebuild", 0), 50, modes)

    def test_control_flow_example(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["entry", "loop", "body", "exit", "dead"])
        g.add_edges([("entry", "loop", 1), ("loop", "body", 1), ("body", "loop", 1), ("body", "exit", 1)])
        g.add_edge("dead", "exit", 1)
        v1 = g.commit("cfg")
        doms = cg.dominators(v1, "entry")
        assert_type(doms, cg.Dominators)
        self.assertEqual(doms.tree(), {"body": "loop", "exit": "body", "loop": "entry"})
        self.assertEqual(
            (doms.root, doms.reachable_count, doms.mode, doms.policy), ("entry", 4, "build", "conservative")
        )
        self.assertTrue(doms.dominates("loop", "exit") and doms.dominates("exit", "exit"))
        self.assertFalse(doms.dominates("exit", "loop") or doms.dominates("dead", "dead"))
        self.assertEqual((doms.idom("entry"), doms.idom("dead"), doms.is_reachable("dead")), (None, None, False))
        g.add_edge("loop", "exit", 1)
        v2 = g.commit("break")
        early = doms.at(v2)
        self.assertEqual((early.mode, early.idom("exit")), ("incremental", "loop"))
        stats = early.stats
        self.assertEqual(
            set(stats),
            {
                "mode",
                "reason",
                "version_steps",
                "changed_edges",
                "scanned_edges",
                "searched_insertions",
                "affected_nodes",
                "moved_nodes",
                "reached_nodes",
                "recomputed_regions",
                "recomputed_nodes",
                "lost_nodes",
                "copied_blocks",
            },
        )
        self.assertEqual(
            (stats["mode"], stats["reason"], stats["version_steps"], stats["changed_edges"]),
            ("incremental", None, 1, 1),
        )
        self.assertEqual((stats["searched_insertions"], stats["affected_nodes"], stats["moved_nodes"]), (1, 1, 1))
        stats["moved_nodes"] = 99
        self.assertEqual(early.stats["moved_nodes"], 1)
        # Removals: the conservative policy rebuilds with a reason, the dynamic one recomputes.
        g.remove_edge("body", "exit")
        v3 = g.commit("no fallthrough")
        rebuilt = early.at(v3)
        self.assertEqual(rebuilt.mode, "rebuild")
        self.assertIn("removed", rebuilt.stats["reason"] or "")
        live = early.with_policy("dynamic")
        self.assertEqual((live.policy, live.version_id, live.snapshot), ("dynamic", early.version_id, v2))
        repaired = live.at(v3)
        self.assertEqual(repaired.tree(), rebuilt.tree())
        self.assertEqual(repaired.policy, "dynamic")
        self.assertIn('Dominators(root="entry"', repr(repaired))

    def test_errors(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["r", "a"])
        g.add_edge("r", "a", 1)
        base = g.commit("")
        with self.assertRaises(cg.NodeNotFoundError):
            cg.dominators(base, "zz")
        with self.assertRaises(TypeError):
            cg.dominators(base, 3)  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            cg.dominators(base, "r", policy="eager")  # type: ignore[arg-type]
        doms = cg.dominators(base, "r")
        for call in (lambda: doms.idom("zz"), lambda: doms.dominates("r", "zz"), lambda: doms.is_reachable("zz")):
            with self.assertRaises(cg.NodeNotFoundError):
                call()
        with self.assertRaises(TypeError):
            doms.dominates(1, "r")  # type: ignore[arg-type]
        no_root = base.branch()
        no_root.remove_node("r")
        with self.assertRaises(cg.SourceMissingError) as caught:
            doms.with_policy("dynamic").at(no_root.commit(""))
        self.assertEqual(caught.exception.node, "r")
        with self.assertRaises(cg.LineageError):
            doms.at(cg.Graph(directed=True).commit(""))
        sibling = base.branch()
        sibling.add_node("b")
        left = doms.at(sibling.commit("left"))
        with self.assertRaises(cg.LineageError):
            left.at(base)
        same = doms.at(base)
        self.assertEqual((same.mode, same.version_id, same.tree()), ("build", doms.version_id, doms.tree()))

    def test_objects_are_immutable_values(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["r", "a", "b"])
        g.add_edges([("r", "a", 1), ("a", "b", 1)])
        doms = cg.dominators(g.commit(""), "r")
        self.assertEqual(doms.tree(), {"a": "r", "b": "a"})
        self.assertIs(copy.copy(doms), doms)
        self.assertIs(copy.deepcopy(doms), doms)
        with self.assertRaises(TypeError):
            pickle.dumps(doms)
        with self.assertRaisesRegex(TypeError, "cannot create"):
            cg.Dominators()  # type: ignore[call-arg]
        ref = weakref.ref(doms)
        snapshot = doms.snapshot
        del doms
        gc.collect()
        self.assertIsNone(ref())
        self.assertEqual(snapshot.node_count, 3)


@unittest.skipUnless(nx is not None or REQUIRE_NETWORKX, "networkx is not installed")
class NetworkXOracle(unittest.TestCase):
    def setUp(self) -> None:
        if nx is None:
            self.fail("networkx is required (CHRONOGRAPH_REQUIRE_NETWORKX=1) but not installed")

    def test_every_version_agrees_with_immediate_dominators(self) -> None:
        for seed in range(30):
            directed = seed % 4 != 3
            history = random_history(1_000 + seed, directed, 10)
            doms = cg.dominators(history[0][0], "v00", policy="dynamic")
            for snap, m in history:
                doms = doms.at(snap)
                h: Any = nx.DiGraph()
                h.add_nodes_from(sorted(m.nodes))
                for u, v in sorted(m.edges):
                    h.add_edge(u, v)
                    if not directed:
                        h.add_edge(v, u)
                idom = nx.immediate_dominators(h, "v00")
                idom.pop("v00", None)
                self.assertEqual(doms.tree(), dict(sorted(idom.items())), f"seed {seed}")
                self.assertEqual(cg.dominator_tree(snap, "v00"), doms.tree(), f"seed {seed}")


if __name__ == "__main__":
    unittest.main()
