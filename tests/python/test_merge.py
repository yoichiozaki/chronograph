"""Black-box tests of change sets and three-way merges of the installed package, including a
randomized comparison with an independent pure-Python three-way merge of plain dictionaries."""

from __future__ import annotations

import copy
import inspect
import pickle
import random
import tempfile
import unittest
from collections.abc import Callable
from pathlib import Path
from typing import Any

import chronograph as cg
from chronograph.typing import AttrInput


def base() -> cg.Snapshot:
    g = cg.Graph()
    g.add_nodes(["a", "b", "c", "d"])
    g.add_edges([("a", "b", 1), ("b", "c", 2), ("c", "d", 3)])
    return g.commit("base")


class Merging(unittest.TestCase):
    def test_disjoint_changes_merge(self) -> None:
        root = base()
        left = root.branch()
        left.add_node("e")
        left.add_edge("d", "e", 4)
        lsnap = left.commit("left")
        right = root.branch()
        right.remove_edge("b", "c")
        right.set_weight("a", "b", 9)
        rsnap = right.commit("right")
        merged = cg.merge(lsnap, rsnap, "merge right")
        self.assertEqual(merged.parent_id, lsnap.version_id)
        self.assertEqual(merged.message, "merge right")
        self.assertEqual(merged.edges(), [("a", "b", 9), ("c", "d", 3), ("d", "e", 4)])
        self.assertEqual(cg.merge(rsnap, lsnap).edges(), merged.edges())
        incoming = cg.diff_since_common_ancestor(lsnap, rsnap)
        self.assertEqual(incoming, cg.merge_changes(lsnap, rsnap))
        self.assertEqual(incoming.removed_edges, [("b", "c", 2)])
        self.assertEqual(incoming.weight_changes, [("a", "b", 1, 9)])
        self.assertEqual(incoming.added_nodes, [])
        paths = cg.sssp(lsnap, "a", policy="dynamic").at(merged)
        self.assertEqual(paths.distance_to("e"), None)

    def test_conflicts_are_listed_and_nothing_changes(self) -> None:
        root = base()
        ours = root.branch()
        ours.set_weight("a", "b", 2)
        ours.add_edge("d", "a", 1)
        osnap = ours.commit("ours")
        theirs = root.branch()
        theirs.set_weight("a", "b", 3)
        theirs.remove_node("d")
        tsnap = theirs.commit("theirs")
        with self.assertRaises(cg.MergeConflictError) as ctx:
            cg.merge(osnap, tsnap)
        exc = ctx.exception
        self.assertIsInstance(exc, ValueError)
        self.assertEqual(
            exc.conflicts,
            [
                cg.Conflict(kind="edge", edge=("a", "b"), base=1, ours=2, theirs=3),
                cg.Conflict(kind="node_in_use", node="d", edges=(("d", "a"),)),
            ],
        )
        self.assertTrue(str(exc).startswith("2 merge conflict(s)"))
        clone = pickle.loads(pickle.dumps(exc))
        self.assertEqual(clone.conflicts, exc.conflicts)
        g = osnap.branch()
        with self.assertRaises(cg.MergeConflictError):
            g.apply_diff(cg.merge_changes(osnap, tsnap))
        self.assertFalse(g.uncommitted)
        self.assertTrue(g.has_node("d") and g.weight("a", "b") == 2)

    def test_missing_endpoint_conflict(self) -> None:
        root = base()
        ours = root.branch()
        ours.remove_node("a")
        theirs = root.branch()
        theirs.add_edge("d", "a", 5)
        with self.assertRaises(cg.MergeConflictError) as ctx:
            cg.merge(ours.commit(), theirs.commit())
        self.assertEqual(ctx.exception.conflicts, [cg.Conflict(kind="missing_endpoint", edge=("d", "a"), node="a")])

    def test_cherry_pick_revert_and_idempotence(self) -> None:
        root = base()
        feature = root.branch()
        feature.add_node("x")
        feature.add_edge("x", "a", 7)
        fsnap = feature.commit("feature")
        patch = cg.diff(root, fsnap)
        other = root.branch()
        other.set_weight("c", "d", 30)
        other.apply_diff(patch)
        other.apply_diff(patch)
        picked = other.commit("picked")
        self.assertEqual((picked.weight("x", "a"), picked.weight("c", "d")), (7, 30))
        undo = picked.branch()
        undo.apply_diff(cg.diff(fsnap, root))
        reverted = undo.commit("revert")
        self.assertEqual(cg.diff(root, reverted).weight_changes, [("c", "d", 3, 30)])
        self.assertEqual(len(cg.diff(root, reverted)), 1)
        with self.assertRaises(cg.LineageError):
            cg.merge(root, cg.Graph().commit())


def weigh(on: cg.Snapshot, weight: int) -> cg.Snapshot:
    g = on.branch()
    g.set_weight("a", "b", weight)
    return g.commit(f"weight {weight}")


class RepeatedMerges(unittest.TestCase):
    """A branch that is merged more than once, and branches that merge each other."""

    def conflict(self, ours: cg.Snapshot, theirs: cg.Snapshot) -> tuple[object, object, object]:
        with self.assertRaises(cg.MergeConflictError) as ctx:
            cg.merge(ours, theirs)
        (only,) = ctx.exception.conflicts
        with self.assertRaises(cg.MergeConflictError) as ctx:
            ours.branch().apply_diff(cg.merge_changes(ours, theirs))
        self.assertEqual(ctx.exception.conflicts, [only])
        self.assertEqual((only.kind, only.edge), ("edge", ("a", "b")))
        return only.base, only.ours, only.theirs

    def test_a_branch_merged_again_brings_only_what_is_new(self) -> None:
        root = base()  # the edge from a to b has the weight 1
        first = weigh(root, 2)
        ours = root.branch()
        ours.add_node("mine")
        merged = cg.merge(ours.commit("ours"), first, "merge the first part")
        undone = cg.revert(merged, first.version_id, "not this")
        theirs = first.branch()
        theirs.add_node("later")
        second = theirs.commit("second part")
        third = weigh(second, 3)
        with tempfile.TemporaryDirectory() as tmp:
            repo = cg.Repository.init(Path(tmp) / "repo")
            ids = [repo.store(s) for s in (first, merged, undone, second, third)]
            repo = cg.Repository(Path(tmp) / "repo")
            loaded = [repo.load(i) for i in ids]
        for versions in ([first, merged, undone, second, third], loaded):
            first, merged, undone, second, third = versions
            with self.subTest(loaded=versions is loaded):
                self.assertEqual(cg.merge_bases(merged, third), [first.version_id])
                self.assertEqual(cg.common_ancestor(merged, third), first.parent_id)
                # Undone since: that stays, and the rest comes.
                changes = cg.merge_changes(undone, second)
                self.assertEqual((changes.added_nodes, len(changes)), (["later"], 1))
                again = cg.merge(undone, second)
                self.assertEqual(again.weight("a", "b"), 1)
                self.assertEqual(cg.diff(undone, again), changes)
                after_all = cg.revert(again, undone.version_id)
                self.assertEqual(after_all.weight("a", "b"), 2)
                # Changed by the branch alone since: no conflict, unless ours has undone it.
                self.assertEqual(cg.merge(merged, third).weight("a", "b"), 3)
                self.assertEqual(self.conflict(undone, third), (2, 1, 3))
                since = cg.diff_since_common_ancestor(merged, third)
                self.assertEqual(since.weight_changes, [("a", "b", 1, 3)])

    def test_branches_that_merged_each_other(self) -> None:
        root = base()
        g = root.branch()
        g.add_node("x")
        left, right = weigh(root, 2), g.commit("another change")
        ours, theirs = cg.merge(left, right), cg.merge(right, left)
        self.assertEqual(cg.merge_bases(ours, theirs), [right.version_id, left.version_id])
        self.assertEqual(len(cg.merge_changes(ours, theirs)), 0)
        self.assertEqual(cg.merge(ours, weigh(theirs, 3)).weight("a", "b"), 3)
        # The weight before the undone change is the one that `right` has.
        undone = cg.revert(ours, left.version_id)
        self.assertEqual(self.conflict(undone, weigh(theirs, 3)), (2, 1, 3))
        # Each side takes the weight of the other one: there is none that both started from.
        left, right = weigh(ours, 5), weigh(theirs, 7)
        ours, theirs = cg.merge(weigh(left, 7), right), cg.merge(weigh(right, 5), left)
        self.assertEqual(self.conflict(ours, theirs), (2, 7, 5))

    def test_a_rebase_leaves_out_what_was_merged(self) -> None:
        root = base()
        first = weigh(root, 2)
        g = first.branch()
        g.add_node("later")
        second = g.commit("second part")
        onto = weigh(cg.merge(root, first, "merge"), 1)
        moved = cg.rebase(second, onto)
        self.assertEqual((moved.parent_id, moved.weight("a", "b")), (onto.version_id, 1))
        self.assertTrue(moved.has_node("later"))

    def test_versions_without_a_common_ancestor(self) -> None:
        root = base()
        for stranger in (base(), root.without_history()):
            for call in (cg.merge_bases, cg.merge_changes, cg.merge):
                with self.assertRaises(cg.LineageError):
                    call(root, stranger)


class ImpliedNodes(unittest.TestCase):
    def test_every_function_that_applies_changes_takes_the_option(self) -> None:
        def commit(on: cg.Snapshot, *edges: tuple[str, str, int]) -> cg.Snapshot:
            """A commit that gives ``on`` these edges and their ends."""
            work = on.branch()
            work.remove_nodes(work.commit().nodes())
            work.add_nodes(dict.fromkeys(end for u, v, _ in edges for end in (u, v)))
            work.add_edges(edges)
            return work.commit()

        # Each side takes another one of the last two edges of "a", and the last one of "b" is gone when
        # theirs links to it.
        before, after = [("a", "b", 1), ("a", "c", 1)], [("a", "b", 1), ("b", "d", 1)]
        empty = cg.Graph(directed=True).commit()
        base = commit(empty, *before)
        ours, theirs = commit(base, ("a", "c", 1)), commit(base, *after)
        undo = commit(commit(empty, *after), *before)  # the way back from theirs
        undone = commit(undo, ("a", "c", 1))

        def apply(changes: cg.Diff, **option: bool) -> cg.Snapshot:
            work = ours.branch()
            work.apply_diff(changes, **option)
            return work.commit()

        ways: dict[str, Callable[..., cg.Snapshot]] = {
            "merge": lambda **option: cg.merge(ours, theirs, **option),
            "the other way round": lambda **option: cg.merge(theirs, ours, **option),
            "apply_diff": lambda **option: apply(cg.diff(base, theirs), **option),
            "merge_changes": lambda **option: apply(cg.merge_changes(ours, theirs, **option), **option),
            "rebase": lambda **option: cg.rebase(theirs, ours, **option),
            "amend": lambda **option: cg.amend(theirs, base.version_id, cg.diff(base, ours), **option),
            "revert": lambda **option: cg.revert(undone, undo.version_id, **option),
        }
        for name, way in ways.items():
            with self.subTest(name):
                with self.assertRaises(cg.MergeConflictError) as caught:
                    way()
                self.assertLessEqual({c.kind for c in caught.exception.conflicts}, {"missing_endpoint", "node_in_use"})
                self.assertEqual(content(way(implied_nodes=True)), content(commit(empty, ("b", "d", 1))))
        merged = cg.merge(ours, theirs, timestamp=7, implied_nodes=True)
        self.assertEqual((merged.timestamp, merged.parent_id), (7, ours.version_id))
        self.assertEqual(cg.merge_changes(ours, theirs, implied_nodes=True), cg.diff(ours, merged))

    def test_a_change_set_need_not_name_its_nodes(self) -> None:
        record: dict[str, AttrInput] = {"attrs": {}, "weight": 1}
        for g, change in (
            (cg.Graph(), cg.Diff(added_edges=[("x", "y", 1)])),
            (cg.Graph(directed=True, multigraph=True), cg.Diff(edge_attr_changes=[("x", "y", "key", None, record)])),
            (cg.Graph(), cg.Diff(node_attr_changes=[("x", "a", None, 1), ("y", "a", None, 2)])),
        ):
            with self.subTest(change=change):
                g.apply_diff(change, implied_nodes=True)
                self.assertEqual(g.commit().nodes(), ["x", "y"])
                g.apply_diff(change.inverse(), implied_nodes=True)
                self.assertEqual(g.commit().nodes(), [])


class ChangeSets(unittest.TestCase):
    def test_constructed_diffs_apply_and_pickle(self) -> None:
        d = cg.Diff(
            added_nodes=["n"],
            added_edges=[("n", "a", 1)],
            removed_edges=[("c", "d", 3)],
            weight_changes=[("a", "b", 1, 6)],
        )
        self.assertEqual((len(d), d.added_nodes, d.removed_nodes), (4, ["n"], []))
        for clone in (pickle.loads(pickle.dumps(d)), copy.copy(d), copy.deepcopy(d)):
            self.assertEqual(clone, d)
        g = base().branch()
        g.apply_diff(d)
        s = g.commit()
        self.assertEqual(s.edges(), [("a", "b", 6), ("b", "c", 2), ("n", "a", 1)])
        self.assertEqual(cg.Diff(), cg.diff(s, s))
        self.assertTrue(cg.Diff().is_empty)

    def test_malformed_change_sets(self) -> None:
        g = base().branch()
        with self.assertRaises(cg.DuplicateNodeError):
            g.apply_diff(cg.Diff(added_nodes=["x"], removed_nodes=["x"]))
        # A missing result is not an empty list, whatever the defaults look like.
        for name in inspect.signature(cg.Diff).parameters:
            missing: dict[str, Any] = {name: None}
            with self.subTest(name), self.assertRaises(TypeError):
                cg.Diff(**missing)
        with self.assertRaises(cg.DuplicateEdgeError):
            g.apply_diff(cg.Diff(added_edges=[("a", "c", 1)], removed_edges=[("a", "c", 1)]))
        with self.assertRaises(cg.InvalidNodeIdError):
            g.apply_diff(cg.Diff(added_nodes=[""]))
        with self.assertRaises(TypeError):
            cg.Diff(weight_changes=[("a", "b", 1)])  # type: ignore[list-item]
        with self.assertRaises(TypeError):
            cg.Diff(added_edges=[("a", "b", 1.0)])  # type: ignore[list-item]
        with self.assertRaises(cg.InvalidWeightError):
            cg.Diff(added_edges=[("a", "b", -1)])
        self.assertFalse(g.uncommitted)


Content = tuple[frozenset[str], dict[tuple[str, str], int]]


def three_way(b: Content, o: Content, t: Content) -> Content | None:
    """Independent oracle: per key, an unchanged side yields the other side's value."""

    def pick(bv: object, ov: object, tv: object) -> tuple[bool, object]:
        if ov in (bv, tv):
            return True, tv
        if tv == bv:
            return True, ov
        return False, None

    nodes = set()
    for n in b[0] | o[0] | t[0]:
        ok, present = pick(n in b[0], n in o[0], n in t[0])
        if not ok:
            return None
        if present:
            nodes.add(n)
    edges: dict[tuple[str, str], int] = {}
    for k in b[1].keys() | o[1].keys() | t[1].keys():
        ok, w = pick(b[1].get(k), o[1].get(k), t[1].get(k))
        if not ok:
            return None
        if isinstance(w, int):
            edges[k] = w
    if any(u not in nodes or v not in nodes for u, v in edges):
        return None
    return frozenset(nodes), edges


def content(s: cg.Snapshot) -> Content:
    return frozenset(s.nodes()), {(u, v): w for u, v, w in s.edges()}


def random_edits(rng: random.Random, g: cg.Graph, pool: list[str]) -> None:
    for _ in range(rng.randint(2, 7)):
        u, v = rng.choice(pool), rng.choice(pool)
        try:
            match rng.randrange(5):
                case 0:
                    g.add_node(u)
                case 1:
                    g.remove_node(u)
                case 2:
                    g.add_edge(u, v, rng.randrange(3))
                case 3:
                    g.set_weight(u, v, rng.randrange(3))
                case _:
                    g.remove_edge(u, v)
        except (cg.NotFoundError, cg.InvalidValueError):
            pass


class RandomMerges(unittest.TestCase):
    def test_merges_match_the_oracle(self) -> None:
        outcomes = {"merged": 0, "conflict": 0}
        pool = [f"n{i}" for i in range(5)]
        for seed in range(600):
            rng = random.Random(seed)
            g = cg.Graph(directed=seed % 2 == 0)
            g.add_nodes(pool[:4])
            for _ in range(6):
                u, v = rng.choice(pool[:4]), rng.choice(pool[:4])
                if not g.has_edge(u, v):
                    g.add_edge(u, v, rng.randrange(3))
            root = g.commit("root")
            ours, theirs = root.branch(), root.branch()
            random_edits(rng, ours, pool)
            random_edits(rng, theirs, pool)
            osnap, tsnap = ours.commit("o"), theirs.commit("t")
            expected = three_way(content(root), content(osnap), content(tsnap))
            try:
                merged = cg.merge(osnap, tsnap)
            except cg.MergeConflictError as exc:
                self.assertIsNone(expected, (seed, exc.conflicts))
                self.assertTrue(exc.conflicts)
                outcomes["conflict"] += 1
            else:
                self.assertEqual(content(merged), expected, seed)
                outcomes["merged"] += 1
        # Both outcomes are exercised substantially (observed: about 18% conflicts).
        self.assertGreater(min(outcomes.values()), 60, outcomes)

    def test_merges_whose_nodes_follow_from_their_edges_match_the_oracle(self) -> None:
        outcomes = {"merged": 0, "conflict": 0, "nodes": 0}
        pool = [f"n{i}" for i in range(4)]

        def edited(rng: random.Random, g: cg.Graph) -> cg.Snapshot:
            """A commit that adds, changes and takes a few edges, and leaves no node alone."""
            for _ in range(rng.randint(2, 5)):
                u, v = rng.choice(pool), rng.choice(pool)
                g.add_nodes(n for n in {u, v} if not g.has_node(n))
                if not g.has_edge(u, v):
                    g.add_edge(u, v, rng.randrange(3))
                elif rng.randrange(3):
                    g.remove_edge(u, v)
                else:
                    g.set_weight(u, v, rng.randrange(3))
            nodes, edges = content(g.commit())
            g.remove_nodes(nodes - {end for pair in edges for end in pair})
            return g.commit()

        for seed in range(600):
            rng = random.Random(seed)
            b = edited(rng, cg.Graph(directed=seed % 2 == 0))
            o, t = edited(rng, b.branch()), edited(rng, b.branch())
            every = frozenset(pool)
            expected = three_way(*((every, content(s)[1]) for s in (b, o, t)))
            for pair in ((o, t), (t, o)):
                try:
                    merged = cg.merge(*pair, implied_nodes=True)
                except cg.MergeConflictError as exc:
                    self.assertIsNone(expected, (seed, exc.conflicts))
                    self.assertEqual({c.kind for c in exc.conflicts}, {"edge"})
                    outcomes["conflict"] += 1
                else:
                    assert expected is not None, seed
                    ends = frozenset(end for pair in expected[1] for end in pair)
                    self.assertEqual(content(merged), (ends, expected[1]), seed)
                    outcomes["merged"] += 1
                    outcomes["nodes"] += three_way(content(b), content(o), content(t)) != content(merged)
        self.assertGreater(min(outcomes.values()), 60, outcomes)


if __name__ == "__main__":
    unittest.main()
