"""Black-box tests of commit timestamps and time travel in the installed package."""

from __future__ import annotations

import pickle
import random
import tempfile
import unittest
from collections.abc import Callable
from typing import Any

import chronograph as cg


def history(seed: int) -> list[cg.Snapshot]:
    """A random linear history with attributes and occasional timestamps."""
    rng = random.Random(seed)
    g = cg.Graph(directed=seed % 2 == 0)
    ids = ["a", "b", "c", "d", "e"]
    out = []
    clock = 0
    for i in range(40):
        for _ in range(rng.randrange(5)):
            u, v = rng.choice(ids), rng.choice(ids)
            op = rng.randrange(6)
            try:
                if op == 0:
                    g.add_node(u, {"n": rng.randrange(3)})
                elif op == 1:
                    g.remove_node(u)
                elif op == 2:
                    g.add_edge(u, v, rng.randrange(1, 5), {"tag": rng.choice(["x", "y"])})
                elif op == 3:
                    g.remove_edge(u, v)
                elif op == 4:
                    g.set_node_attr(u, "n", [rng.random(), None])
                else:
                    g.set_weight(u, v, rng.randrange(9))
            except (KeyError, ValueError):
                pass
        if rng.random() < 0.6:
            clock += rng.randrange(3)
            out.append(g.commit(f"c{i}", timestamp=clock))
        else:
            out.append(g.commit(f"c{i}"))
    return out


class TimeTravel(unittest.TestCase):
    def test_rebuilt_ancestors_equal_committed_versions(self) -> None:
        for seed in range(4):
            versions = history(seed)
            tip = versions[-1]
            with self.subTest(seed=seed):
                for original in versions:
                    old = tip.ancestor(original.version_id)
                    self.assertEqual(old.version_id, original.version_id)
                    self.assertEqual(old, original)
                    self.assertEqual(old.to_bytes(), original.to_bytes())
                    self.assertEqual(old.nodes(data=True), original.nodes(data=True))
                    self.assertTrue(cg.diff(old, original).is_empty)
                parents = []
                cur: cg.Snapshot | None = tip
                while cur is not None:
                    parents.append(cur.version_id)
                    cur = cur.parent()
                self.assertEqual(parents[::-1], [v for v, _ in tip.history()])

    def test_timestamps_and_as_of(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["Tokyo", "Osaka"])
        opened = g.commit("opened", timestamp=1_000)
        g.add_edge("Tokyo", "Osaka", 3)
        untimed = g.commit("link")
        g.set_weight("Tokyo", "Osaka", 2)
        with self.assertRaises(cg.InvalidValueError):
            g.commit("too early", timestamp=999)
        self.assertTrue(g.uncommitted)
        faster = g.commit("faster", timestamp=2_000)
        self.assertEqual((opened.timestamp, untimed.timestamp, faster.timestamp), (1_000, None, 2_000))
        self.assertIsNone(faster.as_of(999))
        before = faster.as_of(1_500)
        assert before is not None
        self.assertEqual(before.version_id, untimed.version_id)
        self.assertEqual(before.weight("Osaka", "Tokyo"), 3)
        latest = faster.as_of(10**18)
        assert latest is not None
        self.assertEqual(latest.weight("Tokyo", "Osaka"), 2)
        self.assertEqual(
            [(t, m) for _, t, m in faster.timeline()],
            [(1_000, "opened"), (None, "link"), (2_000, "faster")],
        )
        with self.assertRaises(OverflowError):
            g.commit("huge", timestamp=2**63)
        with self.assertRaises(TypeError):
            g.commit("text", timestamp="now")  # type: ignore[arg-type]

    def test_ancestor_errors(self) -> None:
        g = cg.Graph()
        g.add_node("a")
        base = g.commit("base")
        left = base.branch()
        left.add_node("l")
        left_tip = left.commit("left")
        right = base.branch()
        right.add_node("r")
        right_tip = right.commit("right")
        with self.assertRaises(cg.LineageError):
            left_tip.ancestor(right_tip.version_id)
        with self.assertRaises(cg.LineageError):
            left_tip.ancestor(cg.Graph().commit().version_id)
        for bad in ("", "x", "1", "01:2", "1:2:3"):
            with self.subTest(bad=bad), self.assertRaises(cg.InvalidValueError):
                left_tip.ancestor(bad)
        self.assertIsNone(base.parent())
        self.assertEqual(left_tip.ancestor(left_tip.version_id), left_tip)

    def test_rebuilt_versions_branch_merge_and_move_indexes(self) -> None:
        versions = history(7)
        tip = versions[-1]
        old = tip.ancestor(versions[5].version_id)
        child = old.branch()
        child.add_node("zz")
        branched = child.commit("from the past", timestamp=10**6)
        self.assertEqual(branched.parent_id, versions[5].version_id)
        merged = cg.merge(tip, branched, "combine", timestamp=10**6)
        self.assertTrue(merged.has_node("zz"))
        self.assertEqual(merged.timestamp, 10**6)
        with self.assertRaises(cg.InvalidValueError):
            cg.merge(tip, branched, "early", timestamp=-1)
        if old.node_count:
            source = old.nodes()[0]
            moved = cg.connectivity(old, weak=True).at(merged)
            self.assertEqual(moved.components(), cg.connectivity(merged, weak=True).components())
            if merged.has_node(source):
                self.assertEqual(cg.sssp(old, source).at(merged).distances(), cg.sssp(merged, source).distances())

    def test_timestamps_survive_bytes_and_pickle(self) -> None:
        g = cg.Graph()
        g.add_node("a")
        timed = g.commit("t", timestamp=-42)
        data = timed.to_bytes()
        self.assertEqual(data[8:10], b"\x02\x00")
        restored = cg.Snapshot.from_bytes(data)
        self.assertEqual((restored.timestamp, restored.message), (-42, "t"))
        self.assertEqual(pickle.loads(pickle.dumps(timed)).timestamp, -42)
        self.assertEqual(restored.content_digest(), cg.from_edges([], nodes=["a"]).content_digest())
        plain = cg.from_edges([], nodes=["a"])
        self.assertEqual(plain.to_bytes()[8:10], b"\x01\x00")


class NewHistories(unittest.TestCase):
    def test_the_new_root_has_the_content_and_none_of_the_past(self) -> None:
        for seed in range(4):
            tip = history(seed)[-1]
            cut = tip.without_history()
            with self.subTest(seed=seed):
                self.assertEqual(cut.content_digest(), tip.content_digest())
                self.assertEqual((cut.message, cut.directed), (tip.message, tip.directed))
                self.assertNotEqual(cut, tip)
                self.assertIsNone(cut.parent_id)
                self.assertIsNone(cut.parent())
                self.assertEqual(cut.history(), [(cut.version_id, tip.message)])
                time = max(t for _, t, _ in tip.timeline() if t is not None)
                self.assertEqual(cut.timestamp, time)
                self.assertIsNone(cut.as_of(time - 1))
                self.assertEqual(tip.depth, 39)
                self.assertTrue(cg.diff(tip, cut).is_empty)
                older = tip.ancestor(tip.history()[9][0])
                self.assertEqual(cg.diff(older, cut), cg.diff(older, tip))
                self.assertEqual(cg.diff(cut, older), cg.diff(tip, older))
                with self.assertRaises(cg.LineageError):
                    cut.ancestor(tip.version_id)
                for combine in (cg.merge, cg.rebase, cg.common_ancestor):
                    with self.assertRaises(cg.LineageError):
                        combine(tip, cut)

    def test_every_index_moves_on(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c", "d"])
        g.add_edges([("a", "b", 4), ("b", "c", 1), ("a", "c", 2), ("c", "d", 3)])
        undirected = g.commit("start")
        arcs = cg.Graph()
        arcs.add_nodes(["a", "b", "c", "d"])
        arcs.add_edges([("a", "b", 4), ("b", "c", 1), ("c", "a", 2), ("c", "d", 3)])
        directed = arcs.commit("start")

        def degree(s: cg.Snapshot, node: str) -> int:
            return len(s.neighbors(node))

        reach = "r(X, Y) :- edge(X, Y). r(X, Z) :- r(X, Y), edge(Y, Z)."
        query = "MATCH (a)-[r]->(b) RETURN id(a), id(b), weight(r)"
        cases: list[tuple[str, cg.Snapshot, Callable[[cg.Snapshot], Any], Callable[[Any], Any]]] = [
            ("paths", undirected, lambda s: cg.sssp(s, "a"), lambda i: i.distances()),
            ("components", undirected, cg.connectivity, lambda i: i.components()),
            ("triangles", undirected, cg.triangles, lambda i: i.triangles("b")),
            ("cores", undirected, cg.core_numbers, lambda i: i.core_numbers()),
            ("forest", undirected, cg.spanning_forest, lambda i: i.edges()),
            ("strong", directed, cg.strong_components, lambda i: i.components()),
            ("flow", directed, lambda s: cg.max_flow(s, "a", "d"), lambda i: i.value),
            ("dominators", directed, lambda s: cg.dominators(s, "a"), lambda i: i.idom("d")),
            ("datalog", directed, lambda s: cg.datalog(s, reach), lambda i: sorted(i.relation("r"))),
            ("query", directed, lambda s: cg.standing_query(s, query), lambda i: i.result.rows),
            ("pagerank", directed, cg.pagerank_index, lambda i: {k: round(v, 5) for k, v in i.scores().items()}),
            ("local", directed, lambda s: cg.local_index(s, degree), lambda i: i.values()),
        ]
        for name, start, build, read in cases:
            with self.subTest(index=name):
                work = start.branch()
                work.set_weight("b", "c", 9)
                before = work.commit("slower")
                index = build(start).at(before)
                cut = before.without_history()
                moved = index.at(cut)
                self.assertNotEqual(moved.mode, "rebuild")
                self.assertEqual(moved.version_id, cut.version_id)
                self.assertEqual(read(moved), read(index))
                work = cut.branch()
                work.remove_edge("b", "c")
                work.add_edge("b", "d", 1)
                after = work.commit("detour")
                self.assertEqual(read(moved.at(after)), read(build(after)))
                self.assertEqual(read(index.at(after)), read(build(after)))

    def test_only_an_index_of_the_cut_version_moves_on(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        first = g.commit("first")
        g.add_edge("a", "b", 1)
        second = g.commit("second")
        cut = second.without_history()
        with self.assertRaises(cg.LineageError):
            cg.sssp(first, "a").at(cut)
        with self.assertRaises(cg.LineageError):
            cg.sssp(cut, "a").at(second)
        with self.assertRaises(cg.LineageError):
            cg.sssp(second, "a").at(cut.without_history())

    def test_a_repository_stores_the_new_history(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        g.commit("first", timestamp=1)
        g.add_edge("a", "b", 1)
        work = g.commit("second", timestamp=2).without_history().branch()
        work.set_weight("a", "b", 2)
        tip = work.commit("third", timestamp=3)
        with tempfile.TemporaryDirectory() as directory:
            repo = cg.Repository.init(directory)
            commit = repo.store(tip)
            log = cg.Repository(directory).log(commit)
            self.assertEqual([(c.message, c.timestamp) for c in log], [("second", 2), ("third", 3)])
            self.assertEqual(cg.Repository(directory).load(commit).content_digest(), tip.content_digest())


class Corrections(unittest.TestCase):
    def test_amend_reaches_later_versions_and_keeps_the_original(self) -> None:
        versions = history(11)
        tip = versions[-1]
        original = tip.to_bytes()
        fix = cg.Diff(added_nodes=["audited"], node_attr_changes=[("audited", "by", None, "ops")])
        fixed = cg.amend(tip, versions[3].version_id, fix, "audit")
        self.assertEqual(tip.to_bytes(), original)
        self.assertEqual(fixed.node_attr("audited", "by"), "ops")
        old_timeline, new_timeline = tip.timeline(), fixed.timeline()
        self.assertEqual(new_timeline[:4], old_timeline[:4])
        self.assertEqual(new_timeline[4][2], "audit")
        self.assertEqual([(t, m) for _, t, m in new_timeline[5:]], [(t, m) for _, t, m in old_timeline[4:]])
        for (new_id, _, _), (old_id, _, _) in zip(new_timeline[5:], old_timeline[4:], strict=True):
            self.assertEqual(cg.diff(tip.ancestor(old_id), fixed.ancestor(new_id)), fix)

    def test_rebase_conflicts_name_the_commit(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 1)
        base = g.commit("base")
        mine = base.branch()
        mine.add_node("c")
        mine.commit("add c")
        mine.set_weight("a", "b", 5)
        slower = mine.commit("slower")
        theirs = base.branch()
        theirs.set_weight("a", "b", 3)
        faster = theirs.commit("faster")
        with self.assertRaises(cg.ReplayConflictError) as caught:
            cg.rebase(slower, faster)
        err = caught.exception
        self.assertEqual(err.version_id, slower.version_id)
        self.assertEqual(err.conflicts, [cg.Conflict(kind="edge", edge=("a", "b"), base=1, ours=3, theirs=5)])
        self.assertIsInstance(err, cg.MergeConflictError)
        clone = pickle.loads(pickle.dumps(err))
        self.assertEqual((clone.version_id, clone.conflicts), (err.version_id, err.conflicts))
        other = base.branch()
        other.add_node("d")
        moved = cg.rebase(slower, other.commit("add d"))
        self.assertEqual([m for _, m in moved.history()], ["base", "add d", "add c", "slower"])
        self.assertEqual(moved.weight("a", "b"), 5)

    def test_revert(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        root = g.commit("root")
        g.add_edge("a", "b", 4)
        link = g.commit("link")
        g.add_node("c")
        tip = g.commit("add c")
        undone = cg.revert(tip, link.version_id, "unlink")
        self.assertFalse(undone.has_edge("a", "b"))
        self.assertTrue(undone.has_node("c"))
        self.assertEqual(undone.message, "unlink")
        with self.assertRaises(cg.InvalidValueError):
            cg.revert(tip, root.version_id)
        g.set_weight("a", "b", 9)
        with self.assertRaises(cg.MergeConflictError):
            cg.revert(g.commit("reweigh"), link.version_id)
        with self.assertRaises(cg.InvalidValueError):
            cg.amend(tip, "not an id", cg.Diff())

    def test_revert_merged_commit(self) -> None:
        # The reproduction of issue #268: a commit that came in through a merge.
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b", "c"])
        base = g.commit("base")
        x = base.branch()
        x.add_edge("a", "b", 1)
        ours = x.commit("ours")
        y = base.branch()
        y.add_edge("b", "c", 1)
        theirs = y.commit("theirs")
        merged = cg.merge(ours, theirs, "merge")
        self.assertEqual(cg.revert(merged, ours.version_id).edges(), [("b", "c", 1)])
        undone = cg.revert(merged, theirs.version_id, "undo theirs")
        self.assertEqual(undone.edges(), [("a", "b", 1)])
        self.assertEqual((undone.parent_id, undone.message), (merged.version_id, "undo theirs"))
        # The same as applying the inverse of the commit's own change by hand.
        manual = merged.branch()
        manual.apply_diff(cg.diff(theirs, base))
        self.assertEqual(undone.content_digest(), manual.commit().content_digest())
        # A sibling that was never merged is refused, with the condition that failed.
        z = base.branch()
        z.add_node("z")
        stray = z.commit("stray")
        with self.assertRaises(cg.LineageError) as caught:
            cg.revert(merged, stray.version_id)
        self.assertEqual(
            str(caught.exception),
            f"version {stray.version_id} is neither an ancestor of version {merged.version_id} "
            "nor merged into its history",
        )
        with self.assertRaises(cg.LineageError):
            cg.revert(ours, theirs.version_id)
        with self.assertRaises(cg.LineageError):
            cg.revert(merged, cg.Graph().commit().version_id)
        # Later changes to the merged element are conflicts.
        w = merged.branch()
        w.set_weight("b", "c", 5)
        with self.assertRaises(cg.MergeConflictError):
            cg.revert(w.commit("reweigh"), theirs.version_id)


if __name__ == "__main__":
    unittest.main()
