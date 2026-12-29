"""Black-box tests of change-set algebra (``Diff.inverse``, ``Diff.then``), content-based diffs
across lineages, content digests and per-element histories of the installed package.

The digest test recomputes the documented canonical encoding with :mod:`hashlib`, an
implementation independent of the library's own SHA-256.
"""

from __future__ import annotations

import hashlib
import pickle
import random
import struct
import unittest
from typing import Any, cast

import chronograph as cg


def random_tree(seed: int, directed: bool, steps: int) -> list[cg.Snapshot]:
    rng = random.Random(seed)
    g = cg.Graph(directed=directed)
    names = [f"n{i}" for i in range(6)]
    g.add_nodes(names)
    out = [g.commit("base")]
    for step in range(steps):
        g = rng.choice(out).branch()
        for _ in range(1 + rng.randrange(4)):
            u, v = rng.choice(names), rng.choice(names)
            roll = rng.randrange(5)
            if roll == 0 and not g.has_node(u):
                g.add_node(u)
            elif roll == 1 and g.has_node(u):
                g.remove_node(u)
            elif g.has_node(u) and g.has_node(v):
                if g.has_edge(u, v):
                    if roll == 2:
                        g.remove_edge(u, v)
                    else:
                        g.set_weight(u, v, rng.randrange(7))
                else:
                    g.add_edge(u, v, rng.randrange(7))
        out.append(g.commit(f"step {step}"))
    return out


def canonical_digest(s: cg.Snapshot) -> str:
    """The documented content encoding, hashed with hashlib."""
    h = hashlib.sha256(b"chronograph-content-v1\0")
    h.update(bytes([1 if s.directed else 0]))
    nodes = s.nodes()
    h.update(struct.pack("<Q", len(nodes)))
    for n in nodes:
        raw = n.encode()
        h.update(struct.pack("<Q", len(raw)) + raw)
    edges = s.edges()
    h.update(struct.pack("<Q", len(edges)))
    for u, v, w in edges:
        for x in (u, v):
            raw = x.encode()
            h.update(struct.pack("<Q", len(raw)) + raw)
        h.update(struct.pack("<Q", w))
    return h.hexdigest()


class ChangeSets(unittest.TestCase):
    def test_inverse_and_composition_agree_with_direct_diffs(self) -> None:
        for directed in (True, False):
            tree = random_tree(11 + int(directed), directed, 25)
            rng = random.Random(3)
            for _ in range(60):
                a, b, c = rng.choice(tree), rng.choice(tree), rng.choice(tree)
                ab, bc, ac = cg.diff(a, b), cg.diff(b, c), cg.diff(a, c)
                self.assertEqual(ab.inverse(), cg.diff(b, a))
                self.assertEqual(ab.then(bc, directed=directed), ac)
                self.assertTrue(ab.then(ab.inverse(), directed=directed).is_empty)
                w = a.branch()
                w.apply_diff(ab.then(bc, directed=directed))
                self.assertTrue(cg.diff_by_content(w.commit(""), c).is_empty)

    def test_multigraph_composition_with_partial_projections(self) -> None:
        for directed in (True, False):
            g = cg.Graph(directed=directed, multigraph=True)
            g.add_node("a")
            base = g.commit()
            g.add_parallel_edge("a", "a", key="k")
            add = cg.diff(base, g.commit())
            records = cg.Diff(edge_attr_changes=add.edge_attr_changes)
            self.assertEqual(add.then(cg.Diff(), directed=directed, multigraph=True), records)
            with self.assertRaises(cg.InvalidValueError):
                cg.Diff(added_edges=add.added_edges).then(records, directed=directed, multigraph=True)
            for first, second in ((add, records.inverse()), (records, add.inverse())):
                sequential = base.branch()
                sequential.apply_diff(first)
                sequential.apply_diff(second)
                net = first.then(second, directed=directed, multigraph=True)
                self.assertTrue(net.is_empty)
                combined = base.branch()
                combined.apply_diff(net)
                self.assertTrue(cg.diff_by_content(sequential.commit(), combined.commit()).is_empty)

    def test_composition_checks_boundaries(self) -> None:
        add = cg.Diff(added_nodes=["a"])
        with self.assertRaises(cg.InvalidValueError) as caught:
            add.then(add, directed=True)
        self.assertIn("adds node", str(caught.exception))
        link = cg.Diff(added_edges=[("a", "b", 3)])
        reweight = cg.Diff(weight_changes=[("b", "a", 4, 5)])
        with self.assertRaises(cg.InvalidValueError):
            link.then(reweight, directed=False)
        self.assertEqual(len(link.then(reweight, directed=True)), 2)
        with self.assertRaises(TypeError):
            link.then(reweight)  # type: ignore[call-arg]
        self.assertEqual(pickle.loads(pickle.dumps(link.inverse())), cg.Diff(removed_edges=[("a", "b", 3)]))

    def test_the_lists_of_a_change_set_name_what_is_wrong_in_them(self) -> None:
        for change, (items, expected) in {
            "added_nodes": ([1], "node id must be a str, not int"),
            "removed_nodes": (["a", None], "node id must be a str, not NoneType"),
            "added_edges": ([("a", "b")], "edges must be (u, v, weight) triples, got a tuple of length 2"),
            "removed_edges": ([("a", 2, 3)], "v must be a str, not int"),
            "weight_changes": (
                [("a", "b", 1)],
                "weight changes must be (u, v, old_weight, new_weight), got a tuple of length 3",
            ),
            "node_attr_changes": (
                [("a", "k", 1)],
                "node attribute changes must be (node, key, old, new), got a tuple of length 3",
            ),
            "edge_attr_changes": (
                [("a", "b", "k", 1)],
                "edge attribute changes must be (u, v, key, old, new), got a tuple of length 4",
            ),
        }.items():
            with self.subTest(change), self.assertRaises(TypeError) as caught:
                cg.Diff(**cast(Any, {change: items}))
            self.assertEqual(str(caught.exception), expected)
        # An entry is read from left to right, and the weights before all other lists.
        with self.assertRaisesRegex(TypeError, "^u must be a str, not int$"):
            cg.Diff(edge_attr_changes=[(1, 2, 3, object(), object())])  # type: ignore[list-item]
        with self.assertRaisesRegex(TypeError, "^attribute keys must be str, not int$"):
            cg.Diff(node_attr_changes=[("a", 3, object(), object())])  # type: ignore[list-item]
        with self.assertRaisesRegex(TypeError, "^weight changes must be"):
            cg.Diff(added_nodes=[1], weight_changes=[()])  # type: ignore[list-item]

    def test_content_diffs_and_digests_work_across_lineages(self) -> None:
        for directed in (True, False):
            tree = random_tree(21 + int(directed), directed, 20)
            digests: dict[str, str] = {}
            for i, snap in enumerate(tree):
                copy = cg.Snapshot.from_bytes(snap.to_bytes())
                self.assertTrue(cg.diff_by_content(copy, snap).is_empty)
                self.assertEqual(cg.diff_by_content(copy, tree[0]), cg.diff(snap, tree[0]))
                digest = snap.content_digest()
                self.assertEqual(digest, canonical_digest(snap))
                self.assertEqual(copy.content_digest(), digest)
                key = repr((snap.nodes(), snap.edges()))
                self.assertEqual(digests.setdefault(key, digest), digest, f"version {i}")
            self.assertEqual(len(set(digests.values())), len(digests))
        with self.assertRaises(cg.GraphKindError):
            cg.diff_by_content(cg.Graph(directed=True).commit(""), cg.Graph(directed=False).commit(""))

    def test_histories_list_every_change_from_the_root(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 4)
        root = g.commit("root")
        g.set_weight("b", "a", 9)
        v1 = g.commit("slower")
        g.remove_node("b")
        v2 = g.commit("drop b")
        g.add_node("b")
        v3 = g.commit("b again")
        self.assertEqual(
            v3.edge_history("b", "a"),
            [(root.version_id, None, 4), (v1.version_id, 4, 9), (v2.version_id, 9, None)],
        )
        self.assertEqual(
            v3.node_history("b"),
            [(root.version_id, False, True), (v2.version_id, True, False), (v3.version_id, False, True)],
        )
        self.assertEqual(v3.node_history("never"), [])
        self.assertEqual(root.node_history("a"), [(root.version_id, False, True)])
        with self.assertRaises(TypeError):
            v3.node_history(1)  # type: ignore[arg-type]


if __name__ == "__main__":
    unittest.main()
