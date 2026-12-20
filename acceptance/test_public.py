"""Independent black-box contract. Only Python stdlib and the installed wheel."""
import gc
import random
import sys
import unittest
from collections import deque


def reference(nodes, edges, source, directed=True):
    """Bellman-Ford with unbounded Python integers, independent of Dijkstra."""
    arcs = list(edges.items())
    if not directed:
        arcs += [((v, u), w) for (u, v), w in edges.items()]
    d = {n: None for n in nodes}
    d[source] = 0
    for _ in range(len(nodes) - 1):
        changed = False
        for (u, v), w in arcs:
            if d[u] is not None and (d[v] is None or d[u] + w < d[v]):
                d[v] = d[u] + w
                changed = True
        if not changed:
            break
    return d


def component(nodes, edges, root):
    adj = {n: set() for n in nodes}
    for u, v in edges:
        adj[u].add(v)
        adj[v].add(u)
    q, seen = deque([root]), {root}
    while q:
        for n in adj[q.popleft()]:
            if n not in seen:
                seen.add(n)
                q.append(n)
    return seen


def changes(rng, nodes, edges, directed, step):
    """Choose one valid edit. The first two steps are insertion-only."""
    u, v = rng.sample(sorted(nodes), 2)
    if not directed and u > v:
        u, v = v, u
    if step > 1 and edges and step % 4 == 0:
        pair = rng.choice(sorted(edges))
        del edges[pair]
        return ("remove_edge", pair)
    w = rng.randrange(12)
    if (u, v) in edges:
        if step < 2:
            w = min(w, edges[u, v])
        edges[u, v] = w
        return ("set_weight", (u, v, w))
    edges[u, v] = w
    return ("add_edge", (u, v, w))


class Oracle(unittest.TestCase):
    def test_known(self):
        edges = {("a", "b"): 0, ("b", "c"): 4, ("a", "c"): 8}
        self.assertEqual(reference("abcd", edges, "a"), dict(a=0, b=0, c=4, d=None))
        self.assertEqual(reference("abcd", edges, "c", False)["a"], 4)
        self.assertEqual(component("abcd", edges, "b"), set("abc"))

    def test_generator(self):
        for directed in (True, False):
            rng, edges = random.Random(7), {}
            for step in range(100):
                changes(rng, "abcdef", edges, directed, step)
                d = reference("abcdef", edges, "a", directed)
                self.assertEqual(d["a"], 0)
                if not directed:
                    self.assertEqual({n for n in d if d[n] is not None},
                                     component("abcdef", edges, "a"))


if __name__ == "__main__" and sys.argv[1:] == ["--oracle-only"]:
    unittest.main(argv=sys.argv[:1])

import chronograph as cg  # noqa: E402


class Public(unittest.TestCase):
    def base(self):
        g = cg.Graph(directed=True)
        for n in "ABCDE":
            g.add_node(n)
        for u, v, w in [("A", "B", 2), ("B", "C", 3), ("A", "C", 10), ("C", "D", 1)]:
            g.add_edge(u, v, w)
        return g.commit("base")

    def test_siblings_and_fallback(self):
        v = self.base()
        p = cg.sssp(v, "A")
        left, right = v.branch(), v.branch()
        left.add_edge("A", "D", 1)
        right.remove_edge("B", "C")
        a, b = left.commit("a"), right.commit("b")
        x, y = p.at(a), p.at(b)
        self.assertEqual([z.distance_to("D") for z in (p, x, y)], [6, 1, 11])
        self.assertEqual(x.mode, "incremental")
        self.assertEqual(y.mode, "rebuild")
        self.assertEqual(p.diff(x), {"D": (6, 1)})
        self.assertEqual(cg.diff(a, b).removed_edges, [("A", "D", 1), ("B", "C", 3)])
        self.assertIsNone(x.distance_to("E"))
        self.assertIsNone(x.path_to("E"))
        self.assertEqual(x.path_to("D"), ["A", "D"])
        self.assertEqual(cg.shortest_path(b, "A", "D"), ["A", "C", "D"])
        self.assertEqual(cg.bfs(v, "A"), ["A", "B", "C", "D"])
        self.assertEqual(cg.dfs(v, "A"), ["A", "B", "C", "D"])
        with self.assertRaises(ValueError):
            x.at(b)
        del p, v, a, b, left, right
        gc.collect()
        self.assertEqual(x.path_to("D"), ["A", "D"])

    def test_zero_cycle_and_huge_weight(self):
        g = cg.Graph(directed=True)
        for n in "abc":
            g.add_node(n)
        w = 2**64 - 1
        g.add_edge("a", "b", w)
        g.add_edge("b", "c", w)
        self.assertEqual(cg.sssp(g.commit(), "a").distance_to("c"), 2*w)
        g.set_weight("a", "b", 0)
        g.add_edge("b", "a", 0)
        p = cg.sssp(g.commit(), "a")
        self.assertEqual(p.path_to("b"), ["a", "b"])
        self.assertEqual(p.path_to("a"), ["a"])
        with self.assertRaises(KeyError):
            p.distance_to("missing")

    def test_remove_and_restore(self):
        base = self.base()
        g = base.branch()
        g.remove_node("C")
        cut = g.commit()
        g.add_node("C")
        back = g.commit()
        self.assertEqual(cg.diff(base, cut).removed_nodes, ["C"])
        self.assertIsNone(cg.sssp(back, "A").distance_to("C"))
        self.assertEqual(cg.sssp(base, "A").distance_to("C"), 5)
        self.assertEqual(cg.diff(base, back).removed_edges,
                         [("A", "C", 10), ("B", "C", 3), ("C", "D", 1)])

    def test_contract_errors(self):
        v = self.base()
        g = v.branch()
        with self.assertRaises(ValueError):
            g.add_edge("A", "B", 8)
        with self.assertRaises(KeyError):
            g.add_edge("A", "X", 1)
        with self.assertRaises(ValueError):
            g.set_weight("A", "B", -1)
        with self.assertRaises(TypeError):
            g.set_weight("A", "B", True)
        with self.assertRaises(OverflowError):
            g.set_weight("A", "B", 2**64)
        with self.assertRaises(ValueError):
            cg.connectivity(v)
        with self.assertRaises(ValueError):
            cg.sssp(v, "A").at(self.base())
        self.assertEqual(cg.sssp(g.commit(), "A").distance_to("D"), 6)

    def test_connectivity(self):
        g = cg.Graph(directed=False)
        for n in "abcd":
            g.add_node(n)
        g.add_edge("b", "a", 1)
        v = g.commit()
        c = cg.connectivity(v)
        g.add_edge("c", "b", 1)
        w = g.commit()
        child = c.at(w)
        self.assertEqual(child.mode, "incremental")
        self.assertFalse(c.connected("a", "c"))
        self.assertTrue(child.connected("a", "c"))
        self.assertEqual(child.component_count, 2)
        self.assertEqual(cg.diff(v, w).added_edges, [("b", "c", 1)])
        g.remove_edge("b", "a")
        rebuilt = child.at(g.commit())
        self.assertEqual(rebuilt.mode, "rebuild")
        self.assertFalse(rebuilt.connected("a", "c"))

    def test_random_version_tree(self):
        for directed in (True, False):
            rng, nodes = random.Random(72), "abcdefgh"
            g = cg.Graph(directed=directed)
            for n in nodes:
                g.add_node(n)
            root = g.commit()
            history = [(root, {}, cg.sssp(root, "a"),
                        None if directed else cg.connectivity(root))]
            for step in range(150):
                parent, source_edges, prior, cc = rng.choice(history)
                work, edges = parent.branch(), source_edges.copy()
                name, args = changes(rng, nodes, edges, directed, step)
                getattr(work, name)(*args)
                v = work.commit()
                p = prior.at(v)
                c = None if directed else cc.at(v)
                history.append((v, edges, p, c))
                for _, e, index, conn in (history[-1], rng.choice(history)):
                    d = reference(nodes, e, "a", directed)
                    for target in nodes:
                        self.assertEqual(index.distance_to(target), d[target],
                                         (directed, step, name, args, target))
                        path = index.path_to(target)
                        if d[target] is None:
                            self.assertIsNone(path)
                        else:
                            self.assertEqual((path[0], path[-1]), ("a", target))
                            self.assertEqual(len(set(path)), len(path))
                            keys = [(a, b) if directed else tuple(sorted((a, b)))
                                    for a, b in zip(path, path[1:])]
                            self.assertEqual(sum(e[k] for k in keys), d[target])
                    if conn is not None:
                        for a in nodes:
                            expected = component(nodes, e, a)
                            self.assertEqual({b for b in nodes if conn.connected(a, b)}, expected)


if __name__ == "__main__":
    unittest.main()
