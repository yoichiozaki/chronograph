"""Concurrency tests of the installed package. They hold on every build; on free-threaded CPython
they also check that importing the extension keeps the GIL disabled.

Snapshots, indexes and diffs are immutable and safe to share. Calls on one ``Graph`` from several
threads are serialized: each call is atomic and none fails because another one is running.
"""

from __future__ import annotations

import sys
import sysconfig
import threading
import time
import unittest
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor

import chronograph as cg

FREE_THREADED = bool(sysconfig.get_config_var("Py_GIL_DISABLED"))


def grid(n: int) -> cg.Snapshot:
    g = cg.Graph(directed=False)
    g.add_nodes(f"{r:03}-{c:03}" for r in range(n) for c in range(n))
    edges = []
    for r in range(n):
        for c in range(n):
            if c + 1 < n:
                edges.append((f"{r:03}-{c:03}", f"{r:03}-{c + 1:03}", (r * 7 + c) % 5 + 1))
            if r + 1 < n:
                edges.append((f"{r:03}-{c:03}", f"{r + 1:03}-{c:03}", (r + c * 3) % 4 + 1))
    g.add_edges(edges)
    return g.commit("grid")


def others_run_during(op: Callable[[], object], within: float = 5.0) -> bool:
    """Whether another Python thread runs while ``op`` runs in this one. Timeslicing is suppressed
    meanwhile (the switch interval outlasts the attempts), so on a GIL build the other thread only
    runs if ``op`` releases the interpreter. ``op`` repeats for up to ``within`` seconds: waking the
    other thread can take longer than one call on a busy machine."""
    ready, go, ran = threading.Event(), threading.Event(), threading.Event()

    def other() -> None:
        ready.set()
        go.wait()
        ran.set()

    thread = threading.Thread(target=other)
    thread.start()
    ready.wait()
    interval = sys.getswitchinterval()
    sys.setswitchinterval(30)
    try:
        go.set()
        deadline = time.monotonic() + within
        op()
        while not ran.is_set() and time.monotonic() < deadline:
            op()
        seen = ran.is_set()
    finally:
        sys.setswitchinterval(interval)
        thread.join()
    return seen


class Threads(unittest.TestCase):
    @unittest.skipUnless(FREE_THREADED, "free-threaded CPython only")
    def test_import_keeps_the_gil_disabled(self) -> None:
        is_gil_enabled = getattr(sys, "_is_gil_enabled", None)
        assert is_gil_enabled is not None
        self.assertFalse(is_gil_enabled())

    def test_parallel_queries_on_a_shared_snapshot_match_sequential_results(self) -> None:
        base = grid(60)
        sources = [f"{r:03}-{c:03}" for r, c in ((0, 0), (59, 59), (30, 7), (12, 44), (45, 3), (2, 58))]
        expected = {s: cg.sssp(base, s).distances() for s in sources}

        def work(source: str) -> tuple[str, dict[str, int], list[list[str]]]:
            paths = cg.sssp(base, source, policy="dynamic")
            branch = base.branch()
            branch.set_weight(source, sorted(n for n, _ in base.neighbors(source))[0], 50)
            moved = paths.at(branch.commit(f"raise near {source}"))
            reference = cg.sssp(moved.snapshot, source).distances()
            self.assertEqual(moved.distances(), reference)
            return source, paths.distances(), cg.connectivity(base).components()

        with ThreadPoolExecutor(max_workers=6) as pool:
            results = list(pool.map(work, sources * 3))
        for source, distances, components in results:
            self.assertEqual(distances, expected[source])
            self.assertEqual(len(components), 1)

    def test_concurrent_calls_on_one_graph_are_serialized(self) -> None:
        g = cg.Graph()
        g.add_nodes(["hub"])
        threads, per_thread = 8, 400
        failures: list[BaseException] = []
        start = threading.Barrier(threads)

        def work(t: int) -> None:
            start.wait()
            try:
                for i in range(per_thread):
                    name = f"t{t}-{i:03}"
                    g.add_node(name)
                    if not g.has_node(name):
                        raise AssertionError(f"{name} vanished")
                    g.add_edges([(name, "hub", i)])
                    g.set_weight(name, "hub", i + 1)
                    if i % 50 == 0:
                        len(g)
                        repr(g)
            except BaseException as exc:
                failures.append(exc)

        workers = [threading.Thread(target=work, args=(t,)) for t in range(threads)]
        for w in workers:
            w.start()
        for w in workers:
            w.join()
        self.assertEqual(failures, [])
        snap = g.commit("after the race")
        self.assertEqual((snap.node_count, snap.edge_count), (1 + threads * per_thread, threads * per_thread))
        self.assertEqual(snap.weight("t3-007", "hub"), 8)
        self.assertEqual(snap.in_degree("hub"), threads * per_thread)

    def test_change_set_work_releases_the_interpreter(self) -> None:
        g = cg.Graph()
        base = g.commit("empty")
        g.add_nodes(f"n{i:06}" for i in range(100_000))
        tip = g.commit("nodes")
        d = cg.diff(base, tip)
        undo = d.inverse()
        operations: list[tuple[str, Callable[[], object]]] = [
            ("diff", lambda: cg.diff(base, tip)),
            ("then", lambda: d.then(undo, directed=True)),
            ("inverse", d.inverse),
            ("apply_diff", lambda: base.branch().apply_diff(d)),
            ("amend", lambda: cg.amend(tip, base.version_id, undo)),
        ]
        for name, op in operations:
            with self.subTest(operation=name):
                self.assertTrue(others_run_during(op))
        if getattr(sys, "_is_gil_enabled", lambda: True)():
            # Control: Python code that keeps the GIL never lets the other thread in.
            self.assertFalse(others_run_during(lambda: sum(range(10_000)), within=0.2))

    def test_parallel_branches_commit_and_merge_independently(self) -> None:
        base = grid(20)

        def work(k: int) -> cg.Snapshot:
            g = base.branch()
            g.add_node(f"extra-{k}")
            g.add_edge(f"extra-{k}", "000-000", k + 1)
            return g.commit(f"branch {k}")

        with ThreadPoolExecutor(max_workers=8) as pool:
            branches = list(pool.map(work, range(16)))
        merged = branches[0]
        for other in branches[1:]:
            merged = cg.merge(merged, other, "fold")
        self.assertEqual(merged.node_count, base.node_count + 16)
        self.assertEqual(cg.common_ancestor(branches[3], branches[9]), base.version_id)
        for k in range(16):
            self.assertEqual(merged.weight(f"extra-{k}", "000-000"), k + 1)


if __name__ == "__main__":
    unittest.main()
