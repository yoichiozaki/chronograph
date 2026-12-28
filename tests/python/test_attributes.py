"""Black-box tests of node and edge attributes in the installed package: values, errors,
versioning, diffs, merges, histories, serialization and NetworkX interop."""

from __future__ import annotations

import copy
import math
import os
import pickle
import struct
import types
import unittest
from collections.abc import Callable
from typing import Any

import chronograph as cg

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None

REQUIRE_NETWORKX = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"
# Set by scripts/verify.py on the interpreter where requirements-test.txt installs NumPy.
REQUIRE_NUMPY = os.environ.get("CHRONOGRAPH_REQUIRE_NUMPY") == "1"


def social(directed: bool = False) -> cg.Snapshot:
    g = cg.Graph(directed=directed)
    g.add_node("ann", {"role": "admin", "age": 41})
    g.add_node("bob", {"role": "user"})
    g.add_node("cy")
    g.add_edge("ann", "bob", 3, {"since": 2019, "tags": ["work"]})
    g.add_edge("bob", "cy", 1)
    return g.commit("base")


class Values(unittest.TestCase):
    def roundtrip(self, value: Any) -> Any:
        g = cg.Graph()
        g.add_node("n")
        g.set_node_attr("n", "k", value)
        working = g.node_attrs("n")["k"]
        committed = g.commit().node_attr("n", "k")
        self.assertEqual(repr(working), repr(committed))
        return committed

    def test_supported_values_round_trip_with_their_types(self) -> None:
        cases: list[tuple[Any, Any]] = [
            (True, True),
            (0, 0),
            (-(2**63), -(2**63)),
            (2**63 - 1, 2**63 - 1),
            (1.5, 1.5),
            ("", ""),
            ("ä→😀", "ä→😀"),
            ([], []),
            ((1, "x", None), [1, "x", None]),
            ({"a": [1, {"b": None}], "c": {}}, {"a": [1, {"b": None}], "c": {}}),
            (range(3), [0, 1, 2]),
            (types.MappingProxyType({"z": 1}), {"z": 1}),
        ]
        for given, expected in cases:
            with self.subTest(value=given):
                got = self.roundtrip(given)
                self.assertEqual(got, expected)
                self.assertIs(type(got), type(expected))
        self.assertIs(type(self.roundtrip(True)), bool)
        self.assertIs(type(self.roundtrip(1.0)), float)

    def test_floats_keep_their_bits(self) -> None:
        self.assertTrue(math.isnan(self.roundtrip(math.nan)))
        self.assertEqual(math.copysign(1.0, self.roundtrip(-0.0)), -1.0)
        self.assertEqual(self.roundtrip(math.inf), math.inf)
        g = cg.Graph()
        g.add_node("n", {"x": 1})
        base = g.commit()
        w = base.branch()
        w.set_node_attr("n", "x", 1.0)
        self.assertEqual(cg.diff(base, w.commit()).node_attr_changes, [("n", "x", 1, 1.0)])

    def test_invalid_values_and_keys_are_rejected(self) -> None:
        g = cg.Graph()
        g.add_node("n")
        g.commit()
        loop: list[Any] = []
        loop.append(loop)
        deep: Any = 1
        for _ in range(33):
            deep = [deep]
        bad: list[tuple[Any, type[BaseException]]] = [
            (None, cg.InvalidValueError),
            (object(), TypeError),
            (b"bytes", TypeError),
            (bytearray(b"x"), TypeError),
            ({1, 2}, TypeError),
            ({1: "x"}, TypeError),
            ([object()], TypeError),
            (2**63, cg.LimitExceededError),
            (-(2**63) - 1, cg.LimitExceededError),
            (loop, cg.InvalidValueError),
            (deep, cg.InvalidValueError),
        ]
        for value, error in bad:
            with self.subTest(value=type(value).__name__), self.assertRaises(error):
                g.set_node_attr("n", "k", value)
        with self.assertRaises(TypeError):
            g.set_node_attr("n", 1, "v")  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            g.add_node("m", [("k", 1)])  # type: ignore[arg-type]
        self.assertFalse(g.has_node("m"))
        self.assertEqual(g.node_attrs("n"), {})
        self.assertFalse(g.uncommitted)
        nested = deep[0]
        g.set_node_attr("n", "k", nested)
        self.assertEqual(g.commit().node_attr("n", "k"), nested)

    def test_edge_attribute_keys_are_diagnosed_as_attribute_keys(self) -> None:
        # On a simple graph, a non-str key of an edge attribute is an attribute key error (not
        # a parallel edge key error), and a rejected edit keeps the pending ones.
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b")
        s = g.commit()
        w = s.branch()
        w.set_edge_attr("a", "b", "k", 1)
        for call in (
            lambda: w.set_edge_attr("a", "b", 2, 1),  # type: ignore[arg-type]
            lambda: w.del_edge_attr("a", "b", 2),  # type: ignore[arg-type]
            lambda: s.edge_attr("a", "b", 2),  # type: ignore[call-overload]
            lambda: w.set_node_attr("a", 2, 1),  # type: ignore[arg-type]
        ):
            with self.assertRaises(TypeError) as caught:
                call()
            self.assertIs(type(caught.exception), TypeError)
            self.assertEqual(str(caught.exception), "attribute keys must be str, not int")
        self.assertTrue(w.uncommitted)
        self.assertEqual((w.edge_attrs("a", "b"), w.node_attrs("a")), ({"k": 1}, {}))
        self.assertEqual(w.commit().edge_attrs("a", "b"), {"k": 1})


class Editing(unittest.TestCase):
    def test_graph_and_snapshot_accessors(self) -> None:
        s = social()
        self.assertTrue(s.has_attributes)
        self.assertEqual(
            s.nodes(data=True), [("ann", {"age": 41, "role": "admin"}), ("bob", {"role": "user"}), ("cy", {})]
        )
        self.assertEqual(
            s.edges(data=True), [("ann", "bob", 3, {"since": 2019, "tags": ["work"]}), ("bob", "cy", 1, {})]
        )
        self.assertEqual(s.nodes(), ["ann", "bob", "cy"])
        self.assertEqual(s.edges(), [("ann", "bob", 3), ("bob", "cy", 1)])
        self.assertEqual(s.node_attrs("cy"), {})
        self.assertEqual(s.edge_attrs("bob", "ann"), {"since": 2019, "tags": ["work"]})
        self.assertEqual(s.node_attr("ann", "role"), "admin")
        self.assertIsNone(s.node_attr("ann", "missing"))
        self.assertEqual(s.node_attr("ann", "missing", "dflt"), "dflt")
        self.assertEqual(s.edge_attr("bob", "ann", "since"), 2019)
        self.assertEqual(s.edge_attr("bob", "cy", "since", 0), 0)
        self.assertFalse(cg.from_edges([("a", "b")]).has_attributes)
        with self.assertRaises(cg.NodeNotFoundError):
            s.node_attrs("zed")
        with self.assertRaises(cg.NodeNotFoundError):
            s.node_attr("zed", "k")
        with self.assertRaises(cg.EdgeNotFoundError):
            s.edge_attrs("ann", "cy")
        with self.assertRaises(cg.EdgeNotFoundError):
            s.edge_attr("ann", "cy", "k", 1)

    def test_returned_dicts_are_copies(self) -> None:
        s = social()
        attrs = s.edge_attrs("ann", "bob")
        attrs["since"] = 0
        tags = attrs["tags"]
        assert isinstance(tags, list)
        tags.append("x")
        self.assertEqual(s.edge_attrs("ann", "bob"), {"since": 2019, "tags": ["work"]})

    def test_set_update_delete_and_batches(self) -> None:
        w = social().branch()
        w.set_node_attr("cy", "role", "user")
        w.update_node_attrs("ann", {"age": 42, "team": "core"})
        w.del_node_attr("bob", "role")
        w.set_edge_attr("cy", "bob", "since", 2024)
        w.update_edge_attrs("ann", "bob", {"since": 2020})
        w.del_edge_attr("bob", "ann", "tags")
        w.set_node_attributes({"bob": {"x": 1}, "cy": {"y": [2]}})
        w.set_edge_attributes({("ann", "bob"): {"w": 0.5}})
        self.assertEqual(w.node_attrs("ann"), {"age": 42, "role": "admin", "team": "core"})
        self.assertEqual(w.edge_attrs("ann", "bob"), {"since": 2020, "w": 0.5})
        s = w.commit()
        self.assertEqual(s.node_attrs("bob"), {"x": 1})
        self.assertEqual(s.node_attrs("cy"), {"role": "user", "y": [2]})
        self.assertEqual(s.edge_attrs("bob", "cy"), {"since": 2024})

    def test_removing_elements_drops_their_attributes(self) -> None:
        w = social().branch()
        w.remove_edge("ann", "bob")
        w.add_edge("bob", "ann", 9)
        w.remove_node("cy")
        w.add_node("cy")
        s = w.commit()
        self.assertEqual(s.edge_attrs("ann", "bob"), {})
        self.assertEqual(s.node_attrs("cy"), {})
        w2 = s.branch()
        w2.remove_nodes(["ann", "bob"])
        self.assertFalse(w2.commit().has_attributes)

    def test_errors_carry_details_and_change_nothing(self) -> None:
        base = social()
        w = base.branch()
        with self.assertRaises(cg.AttributeNotFoundError) as missing:
            w.del_node_attr("ann", "nope")
        e = missing.exception
        self.assertEqual((e.node, e.edge, e.key, str(e)), ("ann", None, "nope", 'node "ann" has no attribute "nope"'))
        self.assertIsInstance(e, KeyError)
        with self.assertRaises(cg.AttributeNotFoundError) as edge_missing:
            w.del_edge_attr("bob", "ann", "nope")
        self.assertEqual((edge_missing.exception.node, edge_missing.exception.edge), (None, ("bob", "ann")))
        with self.assertRaises(cg.DuplicateAttributeError) as dup:
            w.set_edge_attributes({("ann", "bob"): {"k": 1}, ("bob", "ann"): {"k": 2}})
        self.assertEqual((dup.exception.edge, dup.exception.key), (("bob", "ann"), "k"))
        self.assertIsInstance(dup.exception, ValueError)
        with self.assertRaises(cg.NodeNotFoundError):
            w.set_node_attributes({"ann": {"ok": 1}, "zed": {"k": 1}})
        with self.assertRaises(cg.EdgeNotFoundError):
            w.update_edge_attrs("ann", "cy", {"k": 1})
        with self.assertRaises(cg.NodeExistsError):
            w.add_node("ann", {"k": 1})
        with self.assertRaises(cg.InvalidValueError):
            w.add_edge("cy", "ann", 1, {"k": None})  # type: ignore[dict-item]
        self.assertFalse(w.has_edge("cy", "ann"))
        with self.assertRaises(TypeError):
            w.set_edge_attributes({"ann": {"k": 1}})  # type: ignore[dict-item]
        self.assertFalse(w.uncommitted)
        self.assertTrue(cg.diff(base, w.commit()).is_empty)
        for err in (e, dup.exception):
            clone = pickle.loads(pickle.dumps(err))
            self.assertEqual((type(clone), clone.args), (type(err), err.args))

    def test_setting_the_current_value_is_not_a_change(self) -> None:
        base = social()
        w = base.branch()
        w.set_node_attr("ann", "role", "admin")
        w.update_edge_attrs("ann", "bob", {"since": 2019})
        self.assertTrue(cg.diff(base, w.commit()).is_empty)

    def test_conversion_failures_do_not_hide_earlier_errors(self) -> None:
        # Attribute batches report the first problem in input order too: a graph error of an
        # earlier entry comes before a conversion error of a later one, and nothing changes.
        base = social()
        w = base.branch()
        w.set_node_attr("cy", "seen", True)
        huge: Any = 2**63
        bad: Any = object()
        null: Any = None
        node_key: Any = 7
        edge_key: Any = "x"
        cases: list[tuple[Callable[[], object], type[BaseException]]] = [
            (lambda: w.set_node_attributes({"zed": {"x": 1}, "ann": {"x": huge}}), cg.NodeNotFoundError),
            (lambda: w.set_node_attributes({"ann": {"x": huge}, "zed": {"x": 1}}), cg.LimitExceededError),
            (lambda: w.set_node_attributes({"ann": {"x": 1}, "zed": {"x": 1, "y": bad}}), cg.NodeNotFoundError),
            (lambda: w.set_node_attributes({"ann": {"x": null, "y": bad}}), cg.InvalidValueError),
            (lambda: w.set_node_attributes({"ann": {"x": 1}, node_key: {"x": 1}}), TypeError),
            (lambda: w.set_node_attributes({"zed": {"x": 1}, node_key: {"x": 1}}), cg.NodeNotFoundError),
            (lambda: w.update_node_attrs("zed", {"x": 1, "y": bad}), cg.NodeNotFoundError),
            (lambda: w.update_node_attrs("zed", {"y": bad}), TypeError),
            (
                lambda: w.set_edge_attributes({("ann", "cy"): {"k": 1}, ("ann", "bob"): {"k": huge}}),
                cg.EdgeNotFoundError,
            ),
            (
                lambda: w.set_edge_attributes({("ann", "bob"): {"k": 1}, ("bob", "ann"): {"k": 2}, edge_key: {}}),
                cg.DuplicateAttributeError,
            ),
            (lambda: w.update_edge_attrs("ann", "bob", {"k": 1, "k2": bad}), TypeError),
            (lambda: w.update_edge_attrs("ann", "zed", {"k": 1, "k2": bad}), cg.NodeNotFoundError),
        ]
        for call, cls in cases:
            with self.subTest(cls=cls.__name__), self.assertRaises(cls) as caught:
                call()
            self.assertIs(type(caught.exception), cls)
        d = cg.diff(base, w.commit())
        self.assertEqual((d.node_attr_changes, d.edge_attr_changes), ([("cy", "seen", None, True)], []))

    def test_branches_are_isolated(self) -> None:
        base = social()
        a, b = base.branch(), base.branch()
        a.set_node_attr("ann", "role", "owner")
        b.del_node_attr("ann", "role")
        sa, sb = a.commit(), b.commit()
        self.assertEqual(base.node_attr("ann", "role"), "admin")
        self.assertEqual(sa.node_attr("ann", "role"), "owner")
        self.assertIsNone(sb.node_attr("ann", "role"))


class Versioning(unittest.TestCase):
    def test_diff_lists_attribute_changes_completely(self) -> None:
        base = social()
        w = base.branch()
        w.set_node_attr("ann", "role", "owner")
        w.remove_edge("ann", "bob")
        w.add_node("dee", {"role": "guest"})
        new = w.commit()
        d = cg.diff(base, new)
        self.assertEqual(d.node_attr_changes, [("ann", "role", "admin", "owner"), ("dee", "role", None, "guest")])
        self.assertEqual(
            d.edge_attr_changes, [("ann", "bob", "since", 2019, None), ("ann", "bob", "tags", ["work"], None)]
        )
        self.assertEqual(len(d), 6)
        self.assertIn("node_attr_changes=2", repr(d))
        self.assertEqual(cg.diff(new, base), d.inverse())
        self.assertEqual(cg.diff_by_content(base, new), d)
        restored = new.branch()
        restored.apply_diff(d.inverse())
        self.assertEqual(restored.commit().content_digest(), base.content_digest())
        self.assertEqual(pickle.loads(pickle.dumps(d)), d)
        self.assertIs(copy.deepcopy(d), d)

    def test_diff_pickles_keep_float_bits_with_every_protocol(self) -> None:
        def nan(bits: str) -> float:
            value: float = struct.unpack(">d", bytes.fromhex(bits))[0]
            return value

        canonical, negative, payload = nan("7ff8000000000000"), nan("fff8000000000001"), nan("7ff8000000000abc")
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 1, {"w": negative})
        g.set_node_attr("a", "k", payload)
        base = g.commit()
        g.set_node_attr("a", "k", [canonical, {"deep": [negative, -0.0, math.inf]}])
        g.set_edge_attr("a", "b", "w", payload)
        g.set_node_attr("b", "x", negative)
        tip = g.commit()
        d = cg.diff(base, tip)
        ordinary = base.branch()
        ordinary.set_node_attr("b", "y", [0.5, -0.0, math.inf])
        plain = cg.diff(base, ordinary.commit())
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            with self.subTest(protocol=protocol):
                clone = pickle.loads(pickle.dumps(d, protocol=protocol))
                self.assertEqual(clone, d)
                replay = base.branch()
                replay.apply_diff(clone)
                self.assertEqual(replay.commit().content_digest(), tip.content_digest())
                undo = tip.branch()
                undo.apply_diff(clone.inverse())
                self.assertEqual(undo.commit().content_digest(), base.content_digest())
                # Change sets without NaNs pickle as before: a call of Diff with plain lists.
                data = pickle.dumps(plain, protocol=protocol)
                self.assertNotIn(b"_float_from_bits", data)
                self.assertEqual(pickle.loads(data), plain)

    def test_pickled_conflicts_fit_the_versions_they_are_about(self) -> None:
        # A conflict lists values as they are: with them the change can be made again elsewhere.
        def nan(bits: str) -> float:
            value: float = struct.unpack(">d", bytes.fromhex(bits))[0]
            return value

        negative, payload = nan("fff8000000000012"), nan("7ff8000000000abc")
        values: list[Any] = [math.nan, negative, payload, [negative, {"deep": [payload, None, -0.0]}], 0.5]
        g = cg.Graph()
        for i, value in enumerate(values):
            g.add_node(f"n{i}", {"k": value})
        base = g.commit()
        ours, theirs = base.branch(), base.branch()
        for i, value in enumerate(values):
            ours.set_node_attr(f"n{i}", "k", i)
            theirs.set_node_attr(f"n{i}", "k", [value])
        mine, other = ours.commit(), theirs.commit()
        calls: list[Callable[[], object]] = [
            lambda: cg.merge(mine, other),
            lambda: ours.apply_diff(cg.diff(base, other)),
            lambda: cg.rebase(other, mine),
        ]
        for call, kind in zip(calls, [cg.MergeConflictError] * 2 + [cg.ReplayConflictError], strict=True):
            with self.assertRaises(kind) as caught:
                call()
            for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
                with self.subTest(kind=kind.__name__, protocol=protocol):
                    error = pickle.loads(pickle.dumps(caught.exception, protocol))
                    self.assertIs(type(error), kind)
                    again = base.branch()
                    for c in pickle.loads(pickle.dumps(error.conflicts, protocol)):
                        again.apply_diff(cg.Diff(node_attr_changes=[(c.node, c.key, c.base, c.theirs)]))
                    self.assertEqual(again.commit().content_digest(), other.content_digest())
        # Without a NaN, a pickle is as it was, and a value that contains itself is no obstacle.
        loop: list[Any] = [negative]
        loop.append(loop)
        self.assertNotIn(b"_float_from_bits", pickle.dumps(cg.InvalidValueError("no", [0.5, -math.inf]), 0))
        [back] = pickle.loads(pickle.dumps(cg.InvalidValueError(loop), 0)).args
        self.assertIs(back[1], back)
        self.assertEqual(struct.pack(">d", back[0]).hex(), "fff8000000000012")

    def test_then_composes_attribute_changes(self) -> None:
        base = social()
        w = base.branch()
        w.set_node_attr("ann", "role", "owner")
        mid = w.commit()
        w.set_node_attr("ann", "role", "admin")
        w.set_node_attr("cy", "k", 1)
        end = w.commit()
        composed = cg.diff(base, mid).then(cg.diff(mid, end), directed=False)
        self.assertEqual(composed, cg.diff(base, end))
        self.assertEqual(composed.node_attr_changes, [("cy", "k", None, 1)])

    def test_constructed_diffs_apply_with_three_way_rules(self) -> None:
        base = social()
        change = cg.Diff(
            node_attr_changes=[("bob", "role", "user", "admin"), ("cy", "new", None, (1, 2))],
            edge_attr_changes=[("bob", "ann", "since", 2019, None)],
        )
        self.assertEqual(change.node_attr_changes[1], ("cy", "new", None, [1, 2]))
        w = base.branch()
        w.apply_diff(change)
        w.apply_diff(change)
        s = w.commit()
        self.assertEqual((s.node_attr("bob", "role"), s.node_attr("cy", "new")), ("admin", [1, 2]))
        self.assertEqual(s.edge_attrs("ann", "bob"), {"tags": ["work"]})
        with self.assertRaises(TypeError):
            cg.Diff(node_attr_changes=[("bob", "role", "user")])  # type: ignore[list-item]
        with self.assertRaises(TypeError):
            cg.Diff(edge_attr_changes=[("a", "b", 1, None, 2)])  # type: ignore[list-item]
        with self.assertRaises(cg.DuplicateAttributeError):
            base.branch().apply_diff(cg.Diff(node_attr_changes=[("bob", "k", None, 1), ("bob", "k", None, 2)]))

    def test_merge_combines_and_reports_attribute_conflicts(self) -> None:
        base = social()
        ours, theirs = base.branch(), base.branch()
        ours.set_node_attr("ann", "role", "owner")
        theirs.set_node_attr("ann", "age", 42)
        merged = cg.merge(ours.commit(), theirs.commit(), "merge")
        self.assertEqual(merged.node_attrs("ann"), {"age": 42, "role": "owner"})

        def conflicts(edit_ours: Any, edit_theirs: Any) -> list[cg.Conflict]:
            a, b = base.branch(), base.branch()
            edit_ours(a)
            edit_theirs(b)
            with self.assertRaises(cg.MergeConflictError) as caught:
                cg.merge(a.commit(), b.commit())
            clone = pickle.loads(pickle.dumps(caught.exception))
            self.assertEqual(clone.conflicts, caught.exception.conflicts)
            return caught.exception.conflicts

        self.assertEqual(
            conflicts(lambda g: g.set_node_attr("ann", "role", "x"), lambda g: g.set_node_attr("ann", "role", "y")),
            [cg.Conflict(kind="attribute", node="ann", key="role", base="admin", ours="x", theirs="y")],
        )
        self.assertEqual(
            conflicts(lambda g: g.remove_node("cy"), lambda g: g.set_node_attr("cy", "k", 1)),
            [cg.Conflict(kind="missing_attribute_target", node="cy", key="k")],
        )
        self.assertEqual(
            conflicts(lambda g: g.set_edge_attr("bob", "cy", "k", 1), lambda g: g.remove_edge("cy", "bob")),
            [cg.Conflict(kind="attributes_in_use", edge=("bob", "cy"), keys=("k",))],
        )
        edge_conflict = conflicts(
            lambda g: g.set_edge_attr("ann", "bob", "since", 1), lambda g: g.set_edge_attr("bob", "ann", "since", 2)
        )
        self.assertEqual(
            edge_conflict,
            [cg.Conflict(kind="attribute", edge=("ann", "bob"), key="since", base=2019, ours=1, theirs=2)],
        )

    def test_histories(self) -> None:
        base = social()
        w = base.branch()
        w.set_node_attr("ann", "role", "owner")
        w.commit("promote")
        w.del_node_attr("ann", "role")
        w.set_edge_attr("bob", "ann", "since", 2020)
        last = w.commit("demote")
        self.assertEqual(
            [(before, after) for _, before, after in last.node_attr_history("ann", "role")],
            [(None, "admin"), ("admin", "owner"), ("owner", None)],
        )
        events = last.edge_attr_history("bob", "ann", "since")
        self.assertEqual([(b, a) for _, b, a in events], [(None, 2019), (2019, 2020)])
        self.assertEqual(events[-1][0], last.version_id)
        self.assertEqual(last.node_attr_history("zed", "k"), [])
        self.assertEqual(last.edge_attr_history("ann", "cy", "k"), [])


class Serialization(unittest.TestCase):
    def test_bytes_pickle_and_digest_include_attributes(self) -> None:
        s = social()
        data = s.to_bytes()
        self.assertEqual(cg.SNAPSHOT_FORMAT_VERSION, 2)
        self.assertEqual(data[8:10], b"\x02\x00")
        restored = cg.Snapshot.from_bytes(data)
        self.assertEqual(restored.nodes(data=True), s.nodes(data=True))
        self.assertEqual(restored.edges(data=True), s.edges(data=True))
        self.assertEqual(restored.content_digest(), s.content_digest())
        self.assertEqual(pickle.loads(pickle.dumps(s)).edges(data=True), s.edges(data=True))
        plain = cg.from_edges([("a", "b")])
        self.assertEqual(plain.to_bytes()[8:10], b"\x01\x00")
        w = plain.branch()
        w.set_node_attr("a", "k", 1)
        tagged = w.commit()
        self.assertNotEqual(tagged.content_digest(), plain.content_digest())
        w.del_node_attr("a", "k")
        self.assertEqual(w.commit().content_digest(), plain.content_digest())

    def test_file_round_trip(self) -> None:
        import tempfile

        s = social()
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "g.chrono")
            cg.save(s, path)
            self.assertEqual(cg.load(path).nodes(data=True), s.nodes(data=True))


class EdgeListImport(unittest.TestCase):
    def test_from_edges_accepts_attribute_quadruples(self) -> None:
        s = cg.from_edges([("a", "b", 2, {"kind": "road"}), ("b", "c", 1, {}), ("c", "a")], directed=False)
        self.assertEqual(s.edges(data=True), [("a", "b", 2, {"kind": "road"}), ("a", "c", 1, {}), ("b", "c", 1, {})])
        with self.assertRaises(TypeError):
            cg.from_edges([("a", "b", 1, [("k", 1)])])

    def test_attribute_fields_do_not_depend_on_truthiness(self) -> None:
        class Falsy(dict[str, str]):
            def __bool__(self) -> bool:
                return False

        for multigraph in (False, True):
            with self.subTest(multigraph=multigraph):

                def attrs(field: object, multigraph: bool = multigraph) -> dict[str, Any]:
                    s = cg.from_edges([("a", "b", 1, field)], multigraph=multigraph)
                    return s.parallel_edge("a", "b", "0")[1] if multigraph else s.edge_attrs("a", "b")

                self.assertEqual(attrs(Falsy(k="v")), {"k": "v"})
                self.assertEqual(attrs({}), {})
                self.assertEqual(attrs(None), {})
                malformed: tuple[object, ...] = ([], 0, "", ())
                for bad in malformed:
                    with self.assertRaises(TypeError):
                        attrs(bad)


@unittest.skipUnless(nx is not None or REQUIRE_NETWORKX, "networkx is not installed")
class NetworkXAttributes(unittest.TestCase):
    def setUp(self) -> None:
        if nx is None:
            self.fail("networkx is required (CHRONOGRAPH_REQUIRE_NETWORKX=1) but not installed")

    def test_round_trip_with_attributes(self) -> None:
        g = nx.Graph()
        g.add_node("a", color="red", skip=None)
        g.add_node("b", pos=(1.0, 2.0))
        g.add_edge("a", "b", weight=4, label="x", score=0.5)
        s = cg.from_networkx(g, attributes=True)
        self.assertEqual(s.nodes(data=True), [("a", {"color": "red"}), ("b", {"pos": [1.0, 2.0]})])
        self.assertEqual(s.edges(data=True), [("a", "b", 4, {"label": "x", "score": 0.5})])
        self.assertFalse(cg.from_networkx(g).has_attributes)
        back = cg.to_networkx(s)
        self.assertEqual(dict(back.nodes(data=True)), {"a": {"color": "red"}, "b": {"pos": [1.0, 2.0]}})
        self.assertEqual(back.edges["a", "b"], {"label": "x", "score": 0.5, "weight": 4})
        no_weight = cg.to_networkx(s, weight=None)
        self.assertEqual(no_weight.edges["a", "b"], {"label": "x", "score": 0.5})

    def test_float_weights_can_travel_as_attributes(self) -> None:
        g = nx.DiGraph()
        g.add_edge("a", "b", weight=0.25)
        s = cg.from_networkx(g, weight=None, attributes=True)
        self.assertEqual(s.edges(data=True), [("a", "b", 1, {"weight": 0.25})])
        with self.assertRaises(cg.InvalidValueError):
            cg.to_networkx(s)
        self.assertEqual(cg.to_networkx(s, weight=None).edges["a", "b"], {"weight": 0.25})

    def test_numpy_values_are_converted(self) -> None:
        try:
            import numpy as np
        except ImportError:
            if REQUIRE_NUMPY:
                self.fail("numpy is required (CHRONOGRAPH_REQUIRE_NUMPY=1) but not installed")
            self.skipTest("numpy is not installed")
        g = nx.Graph()
        g.add_node("a", n=np.int64(3), flag=np.bool_(True), vec=np.array([1.5, 2.5]))
        g.add_edge("a", "b", weight=np.int64(2), f=np.float32(0.5))
        s = cg.from_networkx(g, attributes=True)
        self.assertEqual(s.node_attrs("a"), {"flag": True, "n": 3, "vec": [1.5, 2.5]})
        self.assertEqual(s.edges(data=True), [("a", "b", 2, {"f": 0.5})])
        # Weights at the boundaries of the exact u64 range, as NumPy scalars.
        bounds = nx.DiGraph()
        bounds.add_edge("a", "b", weight=np.uint64(2**64 - 1))
        bounds.add_edge("b", "c", weight=np.uint8(0))
        self.assertEqual(cg.from_networkx(bounds).edges(), [("a", "b", 2**64 - 1), ("b", "c", 0)])
        bounds.add_edge("c", "a", weight=np.int64(-1))
        with self.assertRaises(cg.InvalidWeightError):
            cg.from_networkx(bounds)
        bounds.add_edge("c", "a", weight=np.float64(1.0))
        with self.assertRaises(TypeError):
            cg.from_networkx(bounds)
        # Object arrays (common in tabular data) may hold NumPy scalars and arrays themselves.
        mixed = np.array([np.int64(7), "x", np.array([np.int32(1), np.float64(0.5)], dtype=object)], dtype=object)
        boxed = np.array(np.uint8(4), dtype=object)
        h = nx.MultiDiGraph()
        h.add_node("a", data=mixed, one=boxed)
        h.add_edge("a", "b", data=[mixed], one=np.array([boxed, None], dtype=object))
        t = cg.from_networkx(h, attributes=True)
        self.assertEqual(t.node_attrs("a"), {"data": [7, "x", [1, 0.5]], "one": 4})
        self.assertEqual(t.parallel_edge("a", "b", "0"), (1, {"data": [[7, "x", [1, 0.5]]], "one": [4, None]}))
        data = t.node_attrs("a")["data"]
        assert isinstance(data, list)
        self.assertEqual([type(x) for x in [*data, t.node_attrs("a")["one"]]], [int, str, list, int])
        unsupported = nx.Graph()
        unsupported.add_node("a", data=np.array([np.int64(1), {1, 2}], dtype=object))
        with self.assertRaises(TypeError):
            cg.from_networkx(unsupported, attributes=True)
        # A time is no number, whatever its resolution.
        for unit in ("ns", "us", "s", "D", "Y"):
            for time in (np.datetime64("2020-01-01", unit), np.timedelta64(5, unit), np.datetime64("NaT", unit)):
                row = np.array([(1, time)], dtype=[("n", "i8"), ("at", time.dtype)])
                rows = np.array([(row[0], [time] * 2)], dtype=[("row", row.dtype), ("all", time.dtype, 2)])
                fields = (row, row[0], rows, rows[["all"]], [rows[0]])
                for held in (time, [time], np.array([time]), np.array([time], dtype=object), {"at": time}, *fields):
                    timed: Any = nx.Graph()
                    timed.add_node("a", t=held)
                    with self.subTest(repr(held)), self.assertRaisesRegex(TypeError, "cannot be times"):
                        cg.from_networkx(timed, attributes=True)
        # Arrays that contain themselves or each other, those without a dimension among them, which are no
        # level of nesting: any number of these can be around a value.
        for shape, count in (((1,), 1), ((1,), 2), ((), 1), ((), 2), ((), 3)):
            boxes = [np.empty(shape, dtype=object) for _ in range(count)]
            for box, inner in zip(boxes, [*boxes[1:], boxes[0]], strict=True):
                box[...] = None
                box[(0,) * len(shape)] = inner
            for cyclic in (boxes[0], [boxes[-1]], {"k": boxes[0]}):
                unsupported.nodes["a"]["data"] = cyclic
                with self.subTest(shape=shape, count=count), self.assertRaises(cg.InvalidValueError):
                    cg.from_networkx(unsupported, attributes=True)
        value: Any = np.int64(5)
        for _ in range(200):
            value, inner = np.empty((), dtype=object), value
            value[()] = inner
        boxed_deeply = nx.Graph()
        boxed_deeply.add_node("a", one=value, more=[value, np.array([value, 1], dtype=object)])
        attrs = cg.from_networkx(boxed_deeply, attributes=True).node_attrs("a")
        self.assertEqual(attrs, {"one": 5, "more": [5, [5, 1]]})

    def test_invalid_attributes_are_rejected(self) -> None:
        g = nx.Graph()
        g.add_node("a", **{"bad": {1, 2}})
        with self.assertRaises(TypeError):
            cg.from_networkx(g, attributes=True)
        h = nx.Graph()
        h.add_node("a")
        h.nodes["a"][1] = "x"
        with self.assertRaises(TypeError):
            cg.from_networkx(h, attributes=True)
        # None is not the name of an absent weight attribute: as a key it is invalid too.
        for kind in (nx.Graph, nx.MultiGraph):
            with self.subTest(graph=kind.__name__):
                nodes, edges = kind(), kind()
                nodes.add_edge("a", "b")
                nodes.nodes["a"][None] = 7
                edges.add_edge("a", "b", weight=3, cost=4)
                for data in edges.edges(data=True):
                    data[2][None] = 7
                for graph, weight in ((nodes, "weight"), (nodes, None), (edges, None), (edges, "weight")):
                    with self.assertRaises(TypeError):
                        cg.from_networkx(graph, weight=weight, attributes=True)
                # None values are skipped, whatever the key.
                skipped = kind()
                skipped.add_edge("a", "b", weight=3, cost=None)
                skipped.nodes["a"][None] = None
                s = cg.from_networkx(skipped, weight=None, attributes=True)
                self.assertEqual(s.nodes(data=True), [("a", {}), ("b", {})])
                if s.multigraph:
                    self.assertEqual(s.parallel_edges(data=True), [("a", "b", "0", 1, {"weight": 3})])
                else:
                    self.assertEqual(s.edges(data=True), [("a", "b", 1, {"weight": 3})])

    def test_nesting_is_limited_like_direct_input(self) -> None:
        def nested(levels: int, leaf: Any = 7) -> Any:
            for _ in range(levels):
                leaf = [leaf]
            return leaf

        cyclic_list: list[Any] = []
        cyclic_list.append(cyclic_list)
        cyclic_dict: dict[str, Any] = {}
        cyclic_dict["self"] = cyclic_dict
        for name, bad in (("list cycle", cyclic_list), ("dict cycle", cyclic_dict), ("33 levels", nested(33))):
            for kind in (nx.Graph, nx.MultiDiGraph):
                with self.subTest(value=name, graph=kind.__name__):
                    node, edge = kind(), kind()
                    node.add_node("a", data=bad)
                    edge.add_edge("a", "b", data=bad)
                    for graph in (node, edge):
                        with self.assertRaises(cg.InvalidValueError):
                            cg.from_networkx(graph, attributes=True)
                    with self.assertRaises(cg.InvalidValueError):
                        cg.Graph().add_node("a", {"data": bad})
        legal = nested(30, [None, {"k": None}])
        g = nx.Graph()
        g.add_node("a", data=legal)
        g.add_edge("a", "b", data=nested(31, {"k": None}))
        s = cg.from_networkx(g, attributes=True)
        self.assertEqual(
            (s.node_attrs("a"), s.edge_attrs("a", "b")), ({"data": legal}, {"data": nested(31, {"k": None})})
        )
        # Parallel edges keep their lower native limit (30 levels).
        for levels, error in ((30, None), (31, cg.InvalidValueError)):
            multi = nx.MultiGraph()
            multi.add_edge("a", "b", data=nested(levels))
            if error is None:
                self.assertEqual(
                    cg.from_networkx(multi, attributes=True).parallel_edge("a", "b", "0")[1], {"data": nested(levels)}
                )
            else:
                with self.assertRaises(error):
                    cg.from_networkx(multi, attributes=True)


if __name__ == "__main__":
    unittest.main()
