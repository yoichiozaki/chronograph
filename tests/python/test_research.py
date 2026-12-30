"""Black-box tests of the 0.3 indexes and analytics of the installed package: strongly connected
components, triangles, core numbers, maximum flow, bridges, articulation points, dominator
trees, PageRank and label propagation.

Random version histories compare every index version (built, advanced incrementally, and
advanced from an older version) with pure-Python oracles written from the definitions.
NetworkX, when installed, is a second independent oracle; ``CHRONOGRAPH_REQUIRE_NETWORKX=1``
(set by ``scripts/verify.py`` and CI) turns its absence into a failure.
"""

from __future__ import annotations

import copy
import itertools
import os
import random
import unittest
from collections import deque
from collections.abc import Callable
from typing import Any

import chronograph as cg

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None

REQUIRE_NETWORKX = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"

Edges = dict[tuple[str, str], int]


class Model:
    """Plain-dict graph content mirrored by every edit."""

    def __init__(self, directed: bool) -> None:
        self.directed = directed
        self.nodes: set[str] = set()
        self.edges: Edges = {}

    def key(self, u: str, v: str) -> tuple[str, str]:
        return (u, v) if self.directed or u <= v else (v, u)

    def arcs(self) -> list[tuple[str, str, int]]:
        out = []
        for (u, v), w in self.edges.items():
            out.append((u, v, w))
            if not self.directed and u != v:
                out.append((v, u, w))
        return out

    def neighbors(self, n: str) -> set[str]:
        """Neighbors other than ``n`` itself, ignoring orientation."""
        return {b for a, b, _ in self.arcs() if a == n and b != n} | {a for a, b, _ in self.arcs() if b == n and a != n}

    def reachable(self, s: str, *, without: str | None = None) -> set[str]:
        seen = {s}
        stack = [s]
        arcs = self.arcs()
        while stack:
            x = stack.pop()
            for a, b, _ in arcs:
                if a == x and b != without and b not in seen:
                    seen.add(b)
                    stack.append(b)
        return seen


def random_edit(rng: random.Random, g: cg.Graph, m: Model, keep: tuple[str, ...], counter: list[int]) -> None:
    nodes = sorted(m.nodes)
    roll = rng.randrange(10)
    if roll == 0:
        counter[0] += 1
        name = f"n{counter[0]:03d}"
        g.add_node(name)
        m.nodes.add(name)
    elif roll == 1 and len(nodes) > 2:
        name = rng.choice(nodes)
        if name not in keep:
            g.remove_node(name)
            m.nodes.discard(name)
            m.edges = {k: w for k, w in m.edges.items() if name not in k}
    elif roll in (2, 3) and m.edges:
        u, v = rng.choice(sorted(m.edges))
        g.remove_edge(u, v)
        del m.edges[(u, v)]
    elif roll == 4 and m.edges:
        u, v = rng.choice(sorted(m.edges))
        w = rng.randrange(9)
        g.set_weight(u, v, w)
        m.edges[(u, v)] = w
    elif nodes:
        u, v = rng.choice(nodes), rng.choice(nodes)
        k = m.key(u, v)
        if k not in m.edges:
            w = rng.randrange(9)
            g.add_edge(u, v, w)
            m.edges[k] = w


def random_history(
    seed: int, directed: bool, steps: int, keep: tuple[str, ...] = ()
) -> list[tuple[cg.Snapshot, Model]]:
    rng = random.Random(seed)
    m = Model(directed)
    m.nodes = {f"v{i:02d}" for i in range(9)} | set(keep)
    for _ in range(18):
        u, v = rng.choice(sorted(m.nodes)), rng.choice(sorted(m.nodes))
        m.edges.setdefault(m.key(u, v), rng.randrange(9))
    g = cg.Graph(directed=directed)
    g.add_nodes(sorted(m.nodes))
    g.add_edges([(u, v, w) for (u, v), w in sorted(m.edges.items())])
    out = [(g.commit("base"), copy.deepcopy(m))]
    counter = [0]
    for step in range(steps):
        for _ in range(1 + rng.randrange(3)):
            random_edit(rng, g, m, keep, counter)
        out.append((g.commit(f"step {step}"), copy.deepcopy(m)))
    return out


# --- oracles -----------------------------------------------------------------------------


def oracle_sccs(m: Model) -> list[list[str]]:
    reach = {n: m.reachable(n) for n in m.nodes}
    done: set[str] = set()
    out = []
    for n in sorted(m.nodes):
        if n not in done:
            comp = sorted(x for x in reach[n] if n in reach[x])
            done.update(comp)
            out.append(comp)
    return out


def oracle_triangles(m: Model) -> dict[str, int]:
    adj = {n: m.neighbors(n) for n in m.nodes}
    count = dict.fromkeys(m.nodes, 0)
    for a, b, c in itertools.combinations(sorted(m.nodes), 3):
        if b in adj[a] and c in adj[a] and c in adj[b]:
            for x in (a, b, c):
                count[x] += 1
    return count


def oracle_cores(m: Model) -> dict[str, int]:
    adj = {n: m.neighbors(n) for n in m.nodes}
    core = dict.fromkeys(m.nodes, 0)
    k = 1
    while True:
        alive = set(m.nodes)
        while True:
            weak = {n for n in alive if len(adj[n] & alive) < k}
            if not weak:
                break
            alive -= weak
        if not alive:
            return core
        for n in alive:
            core[n] = k
        k += 1


def oracle_flow(m: Model, s: str, t: str) -> tuple[int, list[str]]:
    """Edmonds-Karp: value and the source side of the minimal minimum cut."""
    cap: dict[tuple[str, str], int] = {}
    for u, v, w in m.arcs():
        if u != v:
            cap[(u, v)] = cap.get((u, v), 0) + w
    flow: dict[tuple[str, str], int] = {}

    def residual(a: str, b: str) -> int:
        return cap.get((a, b), 0) - flow.get((a, b), 0)

    value = 0
    while True:
        parent: dict[str, str] = {}
        seen = {s}
        queue = deque([s])
        while queue:
            x = queue.popleft()
            for y in sorted(m.nodes):
                if y not in seen and residual(x, y) > 0:
                    seen.add(y)
                    parent[y] = x
                    queue.append(y)
        if t not in seen:
            return value, sorted(seen)
        path = [t]
        while path[-1] != s:
            path.append(parent[path[-1]])
        path.reverse()
        b = min(residual(x, y) for x, y in itertools.pairwise(path))
        for x, y in itertools.pairwise(path):
            flow[(x, y)] = flow.get((x, y), 0) + b
            flow[(y, x)] = flow.get((y, x), 0) - b
        value += b


def component_count(m: Model, *, drop_edge: tuple[str, str] | None = None, drop_node: str | None = None) -> int:
    nodes = m.nodes - {drop_node} if drop_node else set(m.nodes)
    adj: dict[str, set[str]] = {n: set() for n in nodes}
    for (u, v), _ in m.edges.items():
        if (u, v) == drop_edge or drop_node in (u, v) or u == v:
            continue
        adj[u].add(v)
        adj[v].add(u)
    seen: set[str] = set()
    count = 0
    for n in nodes:
        if n not in seen:
            count += 1
            stack = [n]
            seen.add(n)
            while stack:
                x = stack.pop()
                for y in adj[x] - seen:
                    seen.add(y)
                    stack.append(y)
    return count


def oracle_idoms(m: Model, root: str) -> dict[str, str]:
    reach = m.reachable(root)
    strict = {}
    for v in reach - {root}:
        strict[v] = {root} | {d for d in reach - {root, v} if v not in m.reachable(root, without=d)}
    return {v: max(ds, key=lambda d: len(strict.get(d, ()))) for v, ds in strict.items()}


def oracle_pagerank(m: Model, d: float, iterations: int) -> dict[str, float]:
    nodes = sorted(m.nodes)
    n = len(nodes)
    arcs = m.arcs()
    out = {x: sum(1 for a, _, _ in arcs if a == x) for x in nodes}
    pr = dict.fromkeys(nodes, 1.0 / n)
    for _ in range(iterations):
        lost = sum(pr[x] for x in nodes if out[x] == 0)
        pr = {v: (1 - d) / n + d * sum(pr[a] / out[a] for a, b, _ in arcs if b == v) + d * lost / n for v in nodes}
    return pr


def oracle_cdlp(m: Model, iterations: int) -> dict[str, str]:
    arcs = m.arcs()
    label = {n: n for n in m.nodes}
    for _ in range(iterations):
        nxt = {}
        for v in m.nodes:
            counts: dict[str, int] = {}
            for a, b, _ in arcs:
                if a == v:
                    counts[label[b]] = counts.get(label[b], 0) + 1
                if m.directed and b == v:
                    counts[label[a]] = counts.get(label[a], 0) + 1
            if counts:
                top = max(counts.values())
                nxt[v] = min((lbl for lbl, c in counts.items() if c == top), key=lambda s: s.encode())
            else:
                nxt[v] = label[v]
        label = nxt
    return label


# --- tests -------------------------------------------------------------------------------


class Indexes(unittest.TestCase):
    def test_directed_indexes_follow_random_histories(self) -> None:
        for seed in range(25):
            history = random_history(100 + seed, True, 14, keep=("s", "t"))
            base = history[0][0]
            sccs = [cg.strong_components(base), cg.strong_components(base, policy="dynamic")]
            flows = [cg.max_flow(base, "s", "t"), cg.max_flow(base, "s", "t", policy="dynamic")]
            for step, (snap, m) in enumerate(history[1:]):
                ctx = f"seed {seed} step {step}"
                sccs = [index.at(snap) for index in sccs]
                flows = [index.at(snap) for index in flows]
                expected = oracle_sccs(m)
                value, side = oracle_flow(m, "s", "t")
                for index in sccs:
                    self.assertEqual(index.components(), expected, ctx)
                    self.assertEqual(index.component_count, len(expected), ctx)
                    cyclic = any(len(c) > 1 for c in expected) or any(u == v for u, v in m.edges)
                    self.assertEqual(index.is_acyclic(), not cyclic, ctx)
                    for u in sorted(m.nodes):
                        reach = m.reachable(u)
                        for v in sorted(m.nodes):
                            self.assertEqual(index.reaches(u, v), v in reach, f"{ctx} {u}->{v}")
                for flow in flows:
                    self.assertEqual((flow.value, flow.source_side()), (value, side), ctx)
                    self.assertEqual(sum(w for _, _, w in flow.cut_edges()), value, ctx)
                old = history[random.Random(seed * 31 + step).randrange(step + 1)][0]
                jump = cg.strong_components(old, policy="dynamic").at(snap)
                self.assertEqual(jump.components(), expected, ctx)

    def test_undirected_indexes_follow_random_histories(self) -> None:
        for seed in range(25):
            history = random_history(200 + seed, False, 14, keep=("s", "t"))
            base = history[0][0]
            tris = [cg.triangles(base), cg.triangles(base, policy="dynamic")]
            cores = [cg.core_numbers(base), cg.core_numbers(base, policy="dynamic")]
            flows = [cg.max_flow(base, "s", "t"), cg.max_flow(base, "s", "t", policy="dynamic")]
            for step, (snap, m) in enumerate(history[1:]):
                ctx = f"seed {seed} step {step}"
                tris = [index.at(snap) for index in tris]
                cores = [index.at(snap) for index in cores]
                flows = [index.at(snap) for index in flows]
                expected_t = oracle_triangles(m)
                expected_c = oracle_cores(m)
                for index in tris:
                    self.assertEqual(index.node_triangles(), dict(sorted(expected_t.items())), ctx)
                    self.assertEqual(index.triangle_count, sum(expected_t.values()) // 3, ctx)
                    for n in m.nodes:
                        d = len(m.neighbors(n))
                        want = 0.0 if d < 2 else 2 * expected_t[n] / (d * (d - 1))
                        self.assertAlmostEqual(index.clustering(n), want, places=12)
                for core in cores:
                    self.assertEqual(core.core_numbers(), dict(sorted(expected_c.items())), ctx)
                    top = max(expected_c.values(), default=0)
                    self.assertEqual(core.degeneracy, top, ctx)
                    self.assertEqual(core.k_core(top), sorted(n for n, c in expected_c.items() if c >= top))
                    self.assertEqual(core.k_core_size(1), sum(1 for c in expected_c.values() if c >= 1))
                for flow in flows:
                    self.assertEqual((flow.value, flow.source_side()), oracle_flow(m, "s", "t"), ctx)

    def test_modes_stats_policies_and_copies(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c", "d"])
        g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "c", 1)])
        v1 = g.commit("triangle")
        g.add_edge("c", "d", 2)
        v2 = g.commit("tail")
        g.remove_edge("a", "b")
        v3 = g.commit("cut")
        builders: list[tuple[Callable[[cg.Snapshot], cg.Triangles | cg.CoreNumbers], set[str]]] = [
            (cg.triangles, {"changed_triangles", "changed_nodes", "inserted_edges"}),
            (cg.core_numbers, {"promoted", "demoted", "candidates"}),
        ]
        for build, stats_keys in builders:
            first = build(v1)
            self.assertEqual(first.mode, "build")
            second = first.at(v2)
            self.assertEqual((second.mode, second.stats["mode"]), ("incremental", "incremental"))
            self.assertTrue(stats_keys <= set(second.stats))
            rebuilt = second.at(v3)
            self.assertEqual(rebuilt.mode, "rebuild")
            self.assertIn("removed", rebuilt.stats["reason"] or "")
            dynamic = second.with_policy("dynamic")
            self.assertEqual((dynamic.policy, dynamic.version_id), ("dynamic", second.version_id))
            self.assertEqual(dynamic.at(v3).mode, "incremental")
            self.assertIs(copy.copy(first), first)
            self.assertIs(copy.deepcopy(first), first)
            self.assertIn(type(first).__name__, repr(first))
            self.assertEqual(first.snapshot, v1)
        flow = cg.max_flow(v2, "a", "d")
        self.assertEqual((flow.value, flow.source, flow.sink), (2, "a", "d"))
        # Both edges at "a" are saturated: the minimal cut separates "a" alone.
        self.assertEqual(flow.cut_edges(), [("a", "b", 1), ("a", "c", 1)])
        net = dict.fromkeys("abcd", 0)
        for u, v, amount in flow.flow():
            self.assertTrue(0 < amount <= v2.weight(u, v))
            net[u] += amount
            net[v] -= amount
        self.assertEqual((flow.flow(), net), (sorted(flow.flow()), {"a": 2, "b": 0, "c": 0, "d": -2}))
        self.assertFalse(flow.on_source_side("b"))
        self.assertIn("phases", flow.stats)
        d = cg.Graph(directed=True)
        d.add_nodes(["x", "y"])
        d.add_edge("x", "y", 1)
        scc = cg.strong_components(d.commit(""))
        self.assertIn("acyclic=True", repr(scc))
        self.assertTrue({"merged_components", "searched_insertions", "tree_repairs"} <= set(scc.stats))

    def test_certificate_repairs_and_zero_flows(self) -> None:
        # A ring with chords i -> i + 2 is one component. Its build certifies it with trees along
        # the ring; removing a ring arc takes the chords next to it as new tree arcs (one entry
        # examined per tree) instead of searching around the ring.
        ring = [f"r{i:03d}" for i in range(300)]
        g = cg.Graph(directed=True)
        g.add_nodes(ring)
        g.add_edges([(ring[i], ring[(i + hop) % 300], 1) for i in range(300) for hop in (1, 2)])
        scc = cg.strong_components(g.commit("ring"), policy="dynamic")
        g.remove_edge("r100", "r101")
        cut = scc.at(g.commit("cut"))
        stats = cut.stats
        self.assertEqual((cut.mode, stats["verified_removals"], stats["tree_repairs"]), ("incremental", 1, 2))
        self.assertEqual(stats["scanned_edges"], 2)
        m = Model(True)
        m.nodes = set(ring)
        m.edges = {(u, v): w for u, v, w in cut.snapshot.edges()}
        self.assertEqual(cut.components(), oracle_sccs(m))
        # A flow of value 0 is solved from zero once the source reaches the sink.
        net = cg.Graph(directed=True)
        net.add_nodes(["s", "a", "b", "t"])
        net.add_edges([("s", "a", 2), ("b", "t", 3)])
        flow = cg.max_flow(net.commit("apart"), "s", "t", policy="dynamic")
        net.add_edge("a", "b", 1)
        bridged = flow.at(net.commit("bridge"))
        self.assertEqual((flow.value, bridged.value, bridged.mode), (0, 1, "rebuild"))
        self.assertIn("previous flow was 0", bridged.stats["reason"] or "")
        fm = Model(True)
        fm.nodes = {"s", "a", "b", "t"}
        fm.edges = {(u, v): w for u, v, w in bridged.snapshot.edges()}
        self.assertEqual((bridged.value, bridged.source_side()), oracle_flow(fm, "s", "t"))

    def test_errors(self) -> None:
        directed = cg.Graph(directed=True)
        directed.add_nodes(["s", "t"])
        ds = directed.commit("")
        undirected = cg.Graph(directed=False)
        undirected.add_nodes(["s", "t"])
        us = undirected.commit("")
        with self.assertRaises(cg.GraphKindError):
            cg.strong_components(us)
        for build in (cg.triangles, cg.core_numbers, cg.bridges, cg.articulation_points):
            with self.assertRaises(cg.GraphKindError):
                build(ds)
        with self.assertRaises(cg.InvalidValueError):
            cg.max_flow(ds, "s", "s")
        with self.assertRaises(cg.NodeNotFoundError):
            cg.max_flow(ds, "s", "zz")
        with self.assertRaises(cg.InvalidValueError):
            cg.triangles(us, policy="eager")  # type: ignore[arg-type]
        flow = cg.max_flow(ds, "s", "t")
        no_sink = ds.branch()
        no_sink.remove_node("t")
        with self.assertRaises(cg.SinkMissingError) as caught:
            flow.at(no_sink.commit(""))
        self.assertEqual(caught.exception.node, "t")
        self.assertIsInstance(caught.exception, ValueError)
        with self.assertRaises(cg.LineageError):
            flow.at(cg.Graph(directed=True).commit(""))
        with self.assertRaises(cg.NodeNotFoundError):
            cg.triangles(us).clustering("zz")
        with self.assertRaises(TypeError):
            cg.core_numbers(us).core_number(3)  # type: ignore[arg-type]

    def test_static_resilience_algorithms(self) -> None:
        rng = random.Random(7)
        for seed in range(60):
            for directed in (False, True):
                m = Model(directed)
                m.nodes = {f"n{i}" for i in range(2 + rng.randrange(9))}
                for _ in range(rng.randrange(2 * len(m.nodes))):
                    u, v = rng.choice(sorted(m.nodes)), rng.choice(sorted(m.nodes))
                    m.edges.setdefault(m.key(u, v), 1)
                g = cg.Graph(directed=directed)
                g.add_nodes(sorted(m.nodes))
                g.add_edges([(u, v, w) for (u, v), w in m.edges.items()])
                snap = g.commit("")
                root = min(m.nodes)
                self.assertEqual(cg.dominator_tree(snap, root), oracle_idoms(m, root), f"seed {seed}")
                if directed:
                    continue
                base = component_count(m)
                bridges = sorted(k for k in m.edges if k[0] != k[1] and component_count(m, drop_edge=k) > base)
                self.assertEqual(cg.bridges(snap), bridges, f"seed {seed}")
                points = sorted(n for n in m.nodes if component_count(m, drop_node=n) > base)
                self.assertEqual(cg.articulation_points(snap), points, f"seed {seed}")


class Analytics(unittest.TestCase):
    def test_pagerank_and_label_propagation_follow_their_definitions(self) -> None:
        for seed in range(40):
            for directed in (True, False):
                _, m = random_history(300 + seed, directed, 3)[-1]
                g = cg.Graph(directed=directed)
                g.add_nodes(sorted(m.nodes))
                g.add_edges([(u, v, w) for (u, v), w in m.edges.items()])
                snap = g.commit("")
                iterations = 1 + seed % 25
                pr = cg.pagerank(snap, damping=0.85, max_iterations=iterations, tolerance=0.0)
                self.assertIsInstance(pr, cg.PageRankResult)
                want = oracle_pagerank(m, 0.85, pr.iterations)
                self.assertEqual(list(pr.scores), sorted(m.nodes))
                for n, score in pr.scores.items():
                    self.assertAlmostEqual(score, want[n], places=12)
                    self.assertEqual(pr.score(n), score)
                self.assertAlmostEqual(sum(pr.scores.values()), 1.0, places=9)
                lp = cg.label_propagation(snap, max_iterations=seed % 8)
                self.assertEqual(lp.labels, oracle_cdlp(m, lp.iterations), f"seed {seed}")
                self.assertEqual(sum(len(c) for c in lp.communities()), len(m.nodes))

    def test_results_depend_only_on_content_and_parameters_are_checked(self) -> None:
        _, m = random_history(5, True, 6)[-1]
        a = cg.Graph(directed=True)
        a.add_nodes(sorted(m.nodes))
        a.add_edges([(u, v, w) for (u, v), w in sorted(m.edges.items())])
        b = cg.Graph(directed=True)
        b.add_nodes(sorted(m.nodes, reverse=True))
        b.add_edges([(u, v, w) for (u, v), w in sorted(m.edges.items(), reverse=True)])
        sa, sb = a.commit("a"), b.commit("b")
        self.assertEqual(cg.pagerank(sa), cg.pagerank(sb))
        with self.assertRaises(cg.NodeNotFoundError) as missing:
            cg.pagerank(sa).score("nowhere")
        self.assertEqual(missing.exception.node, "nowhere")
        with self.assertRaises(TypeError):
            cg.pagerank(sa).score(1)  # type: ignore[arg-type]
        self.assertEqual(cg.label_propagation(sa), cg.label_propagation(sb))
        for bad in (-0.5, 1.5, float("nan")):
            with self.assertRaises(cg.InvalidValueError):
                cg.pagerank(sa, damping=bad)
        with self.assertRaises(cg.InvalidValueError):
            cg.pagerank(sa, tolerance=-1.0)
        with self.assertRaises(TypeError):
            cg.pagerank(sa, max_iterations=2.5)  # type: ignore[arg-type]
        # Argument errors follow the library's contract: InvalidValueError for a value out of
        # range, TypeError for a value of the wrong type (as pagerank_index).
        with self.assertRaises(cg.InvalidValueError):
            cg.label_propagation(sa, max_iterations=-1)
        with self.assertRaises(cg.InvalidValueError):
            cg.pagerank(sa, max_iterations=2**32)
        for kwargs in ({"damping": "0.5"}, {"tolerance": "0"}):
            with self.assertRaises(TypeError):
                cg.pagerank(sa, **kwargs)  # type: ignore[arg-type]
            with self.assertRaises(TypeError):
                cg.pagerank_index(sa, **kwargs)  # type: ignore[arg-type]
        empty = cg.pagerank(cg.Graph(directed=True).commit(""))
        self.assertEqual((empty.scores, empty.converged), ({}, True))


@unittest.skipUnless(nx is not None or REQUIRE_NETWORKX, "networkx is not installed")
class NetworkXOracle(unittest.TestCase):
    def setUp(self) -> None:
        if nx is None:
            self.fail("networkx is required (CHRONOGRAPH_REQUIRE_NETWORKX=1) but not installed")

    def build(self, seed: int, directed: bool, loops: bool) -> tuple[cg.Snapshot, Any]:
        rng = random.Random(seed)
        nodes = [f"n{i:02d}" for i in range(4 + rng.randrange(20))]
        g = cg.Graph(directed=directed)
        g.add_nodes(nodes)
        h = nx.DiGraph() if directed else nx.Graph()
        h.add_nodes_from(nodes)
        for _ in range(rng.randrange(4 * len(nodes))):
            u, v = rng.choice(nodes), rng.choice(nodes)
            if (u == v and not loops) or g.has_edge(u, v):
                continue
            w = rng.randrange(1, 9)
            g.add_edge(u, v, w)
            h.add_edge(u, v, weight=w)
        return g.commit(""), h

    def test_indexes_and_algorithms_agree_with_networkx(self) -> None:
        for seed in range(40):
            snap, h = self.build(seed, True, True)
            sccs = cg.strong_components(snap)
            self.assertEqual(sccs.components(), sorted(sorted(c) for c in nx.strongly_connected_components(h)))
            self.assertEqual(sccs.is_acyclic(), nx.is_directed_acyclic_graph(h))
            nodes = sorted(h.nodes)
            s, t = nodes[0], nodes[-1]
            # NetworkX's minimum_cut returns the maximal source side; the minimal one is the set
            # reachable from s in the residual graph of NetworkX's own maximum flow.
            value, flows = nx.maximum_flow(h, s, t, capacity="weight")
            seen, stack = {s}, [s]
            while stack:
                x = stack.pop()
                for y in set(h.successors(x)) | set(h.predecessors(x)):
                    forward = h[x][y]["weight"] - flows[x][y] if h.has_edge(x, y) else 0
                    backward = flows[y][x] if h.has_edge(y, x) else 0
                    if x != y and y not in seen and forward + backward > 0:
                        seen.add(y)
                        stack.append(y)
            flow = cg.max_flow(snap, s, t)
            self.assertEqual((flow.value, flow.source_side()), (value, sorted(seen)), f"seed {seed}")
            idom = nx.immediate_dominators(h, s)
            idom.pop(s, None)
            self.assertEqual(cg.dominator_tree(snap, s), idom)
            usnap, u = self.build(1000 + seed, False, False)
            tri = cg.triangles(usnap)
            self.assertEqual(tri.node_triangles(), dict(sorted(nx.triangles(u).items())))
            self.assertAlmostEqual(tri.average_clustering(), nx.average_clustering(u), places=12)
            self.assertAlmostEqual(tri.transitivity(), nx.transitivity(u), places=12)
            self.assertEqual(cg.core_numbers(usnap).core_numbers(), dict(sorted(nx.core_number(u).items())))
            self.assertEqual(cg.bridges(usnap), sorted(tuple(sorted(e)) for e in nx.bridges(u)))
            self.assertEqual(cg.articulation_points(usnap), sorted(nx.articulation_points(u)))


if __name__ == "__main__":
    unittest.main()
