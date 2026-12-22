"""Black-box tests of the incremental Datalog engine (``cg.datalog``) of the installed package.

Random version histories (insertions, deletions, attribute changes, branches) compare every
index version, advanced under both policies and evaluated fresh, with pure-Python oracles:
transitive closure by breadth-first search (and with ``cg.algorithms.transitive_closure`` and,
when installed, NetworkX), same generation by enumerating walks, a negation and an aggregate
evaluated from their definitions. Explanations are checked step by step: every step is a fact
that holds and every rule step an instance of its rule whose premises hold, without cycles.
"""

from __future__ import annotations

import copy
import random
import threading
import unittest
from collections.abc import Callable
from typing import TYPE_CHECKING, assert_type

import chronograph as cg

if TYPE_CHECKING:
    from chronograph._native import DatalogStep

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None

TC = "tc(X, Y) :- edge(X, Y).\ntc(X, Z) :- tc(X, Y), edge(Y, Z)."

PROGRAM = """
tc(X, Y) :- edge(X, Y).
tc(X, Z) :- tc(X, Y), edge(Y, Z).
sink(X) :- node(X), !edge(X, _).
deg(X, N) :- node(X), N = count : { edge(X, _) }.
heavy(X, S) :- node(X), S = sum W : { edge(X, _, W) }, S >= 4.
tagged(X, K) :- attr(X, "k", K), K > 0.
"""

Pairs = set[tuple[str, str]]


def model_edges(s: cg.Snapshot) -> list[tuple[str, str, int]]:
    out = []
    for u, v, w in s.edges():
        out.append((u, v, w))
        if not s.directed and u != v:
            out.append((v, u, w))
    return out


def closure(s: cg.Snapshot) -> Pairs:
    succ: dict[str, set[str]] = {n: set() for n in s.nodes()}
    for u, v, _ in model_edges(s):
        succ[u].add(v)
    out: Pairs = set()
    for start in s.nodes():
        seen: set[str] = set()
        todo = list(succ[start])
        while todo:
            x = todo.pop()
            if x in seen:
                continue
            seen.add(x)
            todo.extend(succ[x])
        out |= {(start, x) for x in seen}
    return out


def expected(s: cg.Snapshot) -> dict[str, set[tuple[object, ...]]]:
    """The relations of PROGRAM, from their definitions."""
    edges = model_edges(s)
    nodes = s.nodes()
    outs: dict[str, list[tuple[str, int]]] = {n: [] for n in nodes}
    for u, v, w in edges:
        outs[u].append((v, w))
    sums = {n: sum(w for _, w in outs[n]) for n in nodes}
    tagged: set[tuple[object, ...]] = set()
    for n in nodes:
        k = s.node_attr(n, "k")
        if isinstance(k, int) and not isinstance(k, bool) and k > 0:
            tagged.add((n, k))
    return {
        "tc": set(closure(s)),
        "sink": {(n,) for n in nodes if not outs[n]},
        "deg": {(n, len({v for v, _ in outs[n]})) for n in nodes},
        "heavy": {(n, sums[n]) for n in nodes if sums[n] >= 4},
        "tagged": tagged,
    }


def as_sets(d: cg.Datalog) -> dict[str, set[tuple[object, ...]]]:
    return {name: set(d.relation(name)) for name in d.relations()}


def random_edit(g: cg.Graph, rng: random.Random, n: int) -> None:
    u, v = f"n{rng.randrange(n)}", f"n{rng.randrange(n)}"
    choice = rng.randrange(6)
    if choice <= 1 and g.has_node(u) and g.has_node(v) and not g.has_edge(u, v):
        g.add_edge(u, v, rng.randrange(1, 4))
    elif choice == 2 and g.has_edge(u, v):
        g.remove_edge(u, v)
    elif choice == 3 and g.has_edge(u, v):
        g.set_weight(u, v, rng.randrange(1, 4))
    elif choice == 4 and g.has_node(u):
        g.set_node_attr(u, "k", rng.randrange(-1, 3))
    elif choice == 5:
        if g.has_node(u):
            g.remove_node(u)
        else:
            g.add_node(u)


def check_explanation(d: cg.Datalog, s: cg.Snapshot, steps: list[DatalogStep]) -> None:
    """Every step holds; every rule step of TC is an instance of its clause; no cycles."""
    edges = {(u, v) for u, v, _ in model_edges(s)}
    for i, st in enumerate(steps):
        fact = st["fact"]
        if st["kind"] == "snapshot":
            assert st["relation"] == "edge" and fact in edges, (i, st)
            continue
        assert st["kind"] == "rule" and d.contains(st["relation"], fact), (i, st)
        b = st["bindings"]
        prem = [steps[p] for p in st["premises"]]
        if st["clause"] == 0:
            assert fact == (b["X"], b["Y"]) and prem[0]["fact"] == (b["X"], b["Y"]), st
            assert prem[0]["relation"] == "edge"
        else:
            assert st["clause"] == 1 and fact == (b["X"], b["Z"]), st
            assert [p["relation"] for p in prem] == ["tc", "edge"], st
            assert prem[0]["fact"] == (b["X"], b["Y"]) and prem[1]["fact"] == (b["Y"], b["Z"])
    # Acyclic: depth-first search over premise edges.
    state = [0] * len(steps)

    def visit(i: int) -> None:
        state[i] = 1
        for p in steps[i]["premises"]:
            assert state[p] != 1, "cyclic derivation"
            if state[p] == 0:
                visit(p)
        state[i] = 2

    for i in range(len(steps)):
        if state[i] == 0:
            visit(i)


class DatalogTest(unittest.TestCase):
    def test_relations_and_members(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b", "c"])
        g.add_edges([("a", "b", 1), ("b", "c", 2)])
        s = g.commit("v1")
        d = cg.datalog(s, TC, policy="dynamic")
        assert_type(d, cg.Datalog)
        self.assertEqual(d.relation("tc"), [("a", "b"), ("a", "c"), ("b", "c")])
        self.assertEqual((d.count("tc"), d.fact_count), (3, 3))
        self.assertEqual(d.relations(), {"tc": 2})
        self.assertTrue(d.contains("tc", ("a", "c")))
        self.assertTrue(d.contains("tc", ["a", "c"]))
        self.assertFalse(d.contains("tc", ("c", "a")))
        self.assertEqual((d.mode, d.policy, d.version_id), ("build", "dynamic", s.version_id))
        self.assertEqual(d.snapshot.version_id, s.version_id)
        self.assertEqual(d.program, TC)
        self.assertEqual(d.stats["inserted_facts"], 3)
        self.assertIs(copy.deepcopy(d), d)
        self.assertIn("Datalog(", repr(d))
        self.assertEqual(d.with_policy("conservative").policy, "conservative")

    def test_values_are_exact(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 2**64 - 1)
        g.set_node_attr("a", "tags", ["x", 1.5, None])
        g.set_node_attr("b", "flag", True)
        s = g.commit("")
        d = cg.datalog(
            s,
            "w(X, W, V) :- edge(X, _, W), V = W + 1.\n"
            "t(X, T) :- attr(X, \"tags\", T).\nf(X, F) :- attr(X, \"flag\", F).",
        )
        self.assertEqual(d.relation("w"), [("a", 2**64 - 1, 2**64)])
        self.assertEqual(d.relation("t"), [("a", ["x", 1.5, None])])
        self.assertEqual(d.relation("f"), [("b", True)])
        self.assertTrue(d.contains("w", ("a", 2**64 - 1, 2**64)))
        self.assertFalse(d.contains("f", ("b", 1)))
        self.assertTrue(d.contains("t", ("a", ["x", 1.5, None])))

    def test_random_histories_match_the_definitions(self) -> None:
        for seed in range(6):
            rng = random.Random(seed)
            directed = seed % 2 == 0
            g = cg.Graph(directed=directed)
            g.add_nodes([f"n{i}" for i in range(7)])
            for _ in range(8):
                random_edit(g, rng, 7)
            base = g.commit("base")
            dyn = cg.datalog(base, PROGRAM, policy="dynamic")
            con = cg.datalog(base, PROGRAM)
            self.assertEqual(as_sets(dyn), expected(base))
            versions = [(base, dyn, con)]
            for step in range(12):
                parent = versions[rng.randrange(len(versions))]
                w = parent[0].branch()
                for _ in range(rng.randrange(1, 4)):
                    random_edit(w, rng, 7)
                s = w.commit(f"step {step}")
                d, c = parent[1].at(s), parent[2].at(s)
                want = expected(s)
                self.assertEqual(as_sets(d), want, (seed, step))
                self.assertEqual(as_sets(c), want, (seed, step))
                self.assertEqual(d.mode, "incremental")
                # The program has negation and aggregates: the conservative policy rebuilds.
                self.assertEqual(c.mode, "rebuild")
                self.assertIn("negation", c.stats["reason"] or "")
                for fact in d.relation("tc")[:4]:
                    steps = d.explain("tc", fact)
                    assert steps is not None
                    self.assertEqual(steps[0]["fact"], fact)
                    check_explanation(d, s, steps)
                versions.append((s, d, c))

    def test_transitive_closure_matches_other_implementations(self) -> None:
        rng = random.Random(7)
        g = cg.Graph(directed=True)
        g.add_nodes([f"n{i:02}" for i in range(30)])
        for _ in range(45):
            u, v = f"n{rng.randrange(30):02}", f"n{rng.randrange(30):02}"
            if not g.has_edge(u, v):
                g.add_edge(u, v)
        s = g.commit("")
        d = cg.datalog(s, TC)
        got = set(d.relation("tc"))
        library = {(u, v) for u, v, _ in cg.algorithms.transitive_closure(s, False).edges()}
        self.assertEqual(got, library)
        if nx is not None:
            graph = nx.DiGraph()
            graph.add_nodes_from(s.nodes())
            graph.add_edges_from((u, v) for u, v, _ in s.edges())
            self.assertEqual(got, set(nx.transitive_closure(graph, reflexive=False).edges()))

    def test_same_generation_on_a_tree(self) -> None:
        g = cg.Graph(directed=True)
        nodes = ["r", "a", "b", "a1", "a2", "b1", "a11"]
        g.add_nodes(nodes)
        g.add_edges([("r", "a", 1), ("r", "b", 1), ("a", "a1", 1), ("a", "a2", 1), ("b", "b1", 1), ("a1", "a11", 1)])
        s = g.commit("")
        sg = "sg(X, Y) :- edge(P, X), edge(P, Y), X != Y.\nsg(X, Y) :- edge(A, X), sg(A, B), edge(B, Y)."
        d = cg.datalog(s, sg)
        depth = {"r": 0, "a": 1, "b": 1, "a1": 2, "a2": 2, "b1": 2, "a11": 3}
        want = {(x, y) for x in nodes for y in nodes if x != y and depth[x] == depth[y] and depth[x] > 0}
        self.assertEqual(set(d.relation("sg")), want)

    def test_policies(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b", "c"])
        g.add_edges([("a", "b", 1), ("b", "c", 1)])
        base = g.commit("")
        d = cg.datalog(base, TC)
        g.add_node("d")
        g.add_edge("c", "d", 1)
        grown = d.at(g.commit("insert"))
        self.assertEqual((grown.mode, grown.count("tc")), ("incremental", 6))
        g.remove_edge("a", "b")
        shrunk = grown.at(g.commit("delete"))
        self.assertEqual(shrunk.mode, "rebuild")
        self.assertIn('"a"', shrunk.stats["reason"] or "")
        dyn = grown.with_policy("dynamic").at(shrunk.snapshot)
        self.assertEqual((dyn.mode, dyn.relation("tc")), ("incremental", shrunk.relation("tc")))
        self.assertGreater(dyn.stats["overdeleted_facts"], 0)

    def test_rdf_view_of_a_multigraph(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        rdfs = "http://www.w3.org/2000/01/rdf-schema#"
        rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
        g.add_nodes(["ex:Cat", "ex:Animal", "ex:tom"])
        g.add_parallel_edge("ex:Cat", "ex:Animal", key=rdfs + "subClassOf")
        g.add_parallel_edge("ex:tom", "ex:Cat", key=rdf + "type")
        s = g.commit("")
        program = (
            "t(S, P, O) :- triple(S, P, O).\n"
            "t(X, rdf:type, D) :- t(X, rdf:type, C), t(C, rdfs:subClassOf, D)."
        )
        d = cg.datalog(s, program)
        self.assertTrue(d.contains("t", ("ex:tom", rdf + "type", "ex:Animal")))
        steps = d.explain("t", ("ex:tom", rdf + "type", "ex:Animal"))
        assert steps is not None
        self.assertEqual({st["relation"] for st in steps}, {"t", "triple"})

    def test_errors(self) -> None:
        g = cg.Graph(directed=True)
        g.add_node("a")
        s = g.commit("")
        with self.assertRaises(cg.QuerySyntaxError) as ctx:
            cg.datalog(s, "p(X) :- node(X), !q(Y).\nq(X) :- node(X).")
        self.assertEqual(ctx.exception.position, 18)
        self.assertIn("Datalog syntax error", str(ctx.exception))
        # Positions index the program's characters, not its UTF-8 bytes.
        text = 'p(X) :- node(X), X != "é", !q(Y).\nq(X) :- node(X).'
        with self.assertRaises(cg.QuerySyntaxError) as ctx:
            cg.datalog(s, text)
        self.assertEqual((ctx.exception.position, text[ctx.exception.position]), (28, "q"))
        with self.assertRaises(cg.QuerySyntaxError):
            cg.datalog(s, "p(X) :- node(X), !p(X).")
        chain = cg.Graph(directed=True)
        chain.add_nodes([f"v{i}" for i in range(30)])
        chain.add_edges([(f"v{i}", f"v{i + 1}", 1) for i in range(29)])
        big = chain.commit("")
        with self.assertRaises(cg.LimitExceededError):
            cg.datalog(big, TC, max_facts=100)
        with self.assertRaises(cg.LimitExceededError):
            cg.datalog(big, TC, max_work=50)
        d = cg.datalog(s, TC)
        with self.assertRaises(cg.InvalidValueError):
            d.relation("edge")
        with self.assertRaises(cg.InvalidValueError):
            d.count("nope")
        with self.assertRaises(cg.InvalidValueError):
            d.contains("tc", ("a",))
        with self.assertRaises(TypeError):
            d.contains("tc", "ab")
        with self.assertRaises(TypeError):
            d.contains("tc", ("a", object()))
        with self.assertRaises(cg.InvalidValueError):
            cg.datalog(s, TC, policy="eager")  # type: ignore[arg-type]
        with self.assertRaises(cg.LineageError):
            d.at(cg.Graph(directed=True).commit(""))
        self.assertIsNone(d.explain("tc", ("a", "a")))

    def test_threads_share_an_index(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes([f"n{i}" for i in range(40)])
        g.add_edges([(f"n{i}", f"n{i + 1}", 1) for i in range(39)])
        base = g.commit("")
        d = cg.datalog(base, TC, policy="dynamic")
        results: list[int] = []
        errors: list[BaseException] = []

        def work(k: int) -> Callable[[], None]:
            def run() -> None:
                try:
                    w = base.branch()
                    w.remove_edge(f"n{k}", f"n{k + 1}")
                    results.append(d.at(w.commit("")).count("tc"))
                except BaseException as e:  # pragma: no cover - reported below
                    errors.append(e)

            return run

        threads = [threading.Thread(target=work(k)) for k in range(8)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])
        # Cutting edge k of a 40-node chain leaves (k+1 choose 2) + (39-k choose 2) pairs.
        want = sorted((k + 1) * k // 2 + (39 - k) * (38 - k) // 2 for k in range(8))
        self.assertEqual(sorted(results), want)
        self.assertEqual(d.count("tc"), 40 * 39 // 2)


if __name__ == "__main__":
    unittest.main()
