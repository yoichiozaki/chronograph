"""Black-box tests of commit timestamps and time travel in the installed package."""

from __future__ import annotations

import pickle
import random
import unittest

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


if __name__ == "__main__":
    unittest.main()
