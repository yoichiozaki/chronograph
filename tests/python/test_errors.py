"""Black-box tests of the exception hierarchy of the installed ``chronograph`` package."""

from __future__ import annotations

import copy
import dataclasses
import functools
import itertools
import pickle
import typing
import unittest
from collections.abc import Callable

import chronograph as cg


def tokyo() -> cg.Snapshot:
    g = cg.Graph(directed=True)
    g.add_nodes(["Tokyo", "Nagoya", "Osaka", "Fukuoka"])
    g.add_edges([("Tokyo", "Nagoya", 3), ("Nagoya", "Osaka", 2), ("Tokyo", "Osaka", 9), ("Osaka", "Fukuoka", 4)])
    return g.commit("baseline")


def raised(call: Callable[[], object]) -> BaseException:
    try:
        call()
    except BaseException as exc:
        return exc
    raise AssertionError("expected an exception")


class Hierarchy(unittest.TestCase):
    def test_every_public_error_is_a_chronograph_error_and_a_builtin(self) -> None:
        builtin = {
            cg.NotFoundError: KeyError,
            cg.NodeNotFoundError: KeyError,
            cg.EdgeNotFoundError: KeyError,
            cg.AttributeNotFoundError: KeyError,
            cg.InvalidValueError: ValueError,
            cg.InvalidNodeIdError: ValueError,
            cg.InvalidWeightError: ValueError,
            cg.NodeExistsError: ValueError,
            cg.EdgeExistsError: ValueError,
            cg.DuplicateNodeError: ValueError,
            cg.DuplicateEdgeError: ValueError,
            cg.DuplicateAttributeError: ValueError,
            cg.LineageError: ValueError,
            cg.SourceMissingError: ValueError,
            cg.SinkMissingError: ValueError,
            cg.IndexMismatchError: ValueError,
            cg.GraphKindError: ValueError,
            cg.NotAcyclicError: ValueError,
            cg.SnapshotFormatError: ValueError,
            cg.TimeOrderError: ValueError,
            cg.MergeConflictError: ValueError,
            cg.ReplayConflictError: ValueError,
            cg.NegativeCycleError: ValueError,
            cg.LimitExceededError: OverflowError,
            cg.NotConnectedError: ValueError,
            cg.ConvergenceError: RuntimeError,
            cg.ComputationCancelledError: RuntimeError,
            cg.ComputationTimeoutError: TimeoutError,
            cg.RepositoryError: OSError,
            cg.RepositoryLockedError: TimeoutError,
            cg.CommitNotFoundError: KeyError,
            cg.RefNotFoundError: KeyError,
            cg.RefConflictError: ValueError,
            cg.NotFastForwardError: ValueError,
            cg.PushRejectedError: ValueError,
            cg.ParallelEdgeExistsError: ValueError,
            cg.ParallelEdgeNotFoundError: KeyError,
            cg.QuerySyntaxError: ValueError,
            cg.RdfSyntaxError: ValueError,
        }
        exported = {getattr(cg, n) for n in cg.__all__ if n.endswith("Error")} - {cg.ChronographError}
        self.assertEqual(exported, set(builtin))
        for cls, base in builtin.items():
            with self.subTest(cls=cls.__name__):
                self.assertTrue(issubclass(cls, cg.ChronographError))
                self.assertTrue(issubclass(cls, base))
                self.assertEqual(cls.__module__, "chronograph._errors")

    def test_each_failure_raises_its_precise_class_with_details(self) -> None:
        base = tokyo()
        g = base.branch()
        cases: list[tuple[Callable[[], object], type[BaseException], dict[str, object]]] = [
            (lambda: g.add_node(""), cg.InvalidNodeIdError, {}),
            (lambda: g.add_node("Tokyo"), cg.NodeExistsError, {"node": "Tokyo"}),
            (lambda: g.add_edge("Tokyo", "Nagoya", 1), cg.EdgeExistsError, {"edge": ("Tokyo", "Nagoya")}),
            (lambda: g.add_edge("Tokyo", "Kyoto", 1), cg.NodeNotFoundError, {"node": "Kyoto"}),
            (lambda: g.remove_edge("Osaka", "Tokyo"), cg.EdgeNotFoundError, {"edge": ("Osaka", "Tokyo")}),
            (lambda: g.add_nodes(["Kyoto", "Kyoto"]), cg.DuplicateNodeError, {"node": "Kyoto"}),
            (
                lambda: g.add_edges([("Tokyo", "Fukuoka", 1), ("Tokyo", "Fukuoka", 2)]),
                cg.DuplicateEdgeError,
                {"edge": ("Tokyo", "Fukuoka")},
            ),
            (lambda: g.set_weight("Tokyo", "Osaka", -1), cg.InvalidWeightError, {}),
            (lambda: g.set_weight("Tokyo", "Osaka", 2**64), cg.LimitExceededError, {}),
            (lambda: cg.diff(base, tokyo()), cg.LineageError, {}),
            (lambda: cg.connectivity(base), cg.GraphKindError, {}),
            (lambda: cg.topological_sort(cg.Graph(directed=False).commit()), cg.GraphKindError, {}),
            (lambda: cg.minimum_spanning_forest(base), cg.GraphKindError, {}),
            (lambda: cg.sssp(base, "Tokyo").diff(cg.sssp(base, "Osaka")), cg.IndexMismatchError, {}),
            (
                lambda: cg.sssp(base, "Tokyo").diff(cg.sssp(base, "Tokyo", direction="reverse")),
                cg.IndexMismatchError,
                {},
            ),
            (
                lambda: base.branch().commit(timestamp=5).branch().commit(timestamp=4),
                cg.TimeOrderError,
                {"version_id": None, "timestamp": 4, "parent_time": 5},
            ),
            (lambda: cg.Snapshot.from_bytes(b"not a snapshot"), cg.SnapshotFormatError, {}),
            (lambda: cg.sssp(base, "Tokyo", policy="eager"), cg.InvalidValueError, {}),  # type: ignore[arg-type]
            (lambda: cg.sssp(base, "Tokyo", direction="up"), cg.InvalidValueError, {}),  # type: ignore[arg-type]
        ]
        for call, cls, details in cases:
            exc = raised(call)
            with self.subTest(cls=cls.__name__, exc=repr(exc)):
                self.assertIs(type(exc), cls)
                for attr, value in details.items():
                    self.assertEqual(getattr(exc, attr), value)
                self.assertTrue(str(exc))
        self.assertTrue(cg.diff(base, g.commit()).is_empty)

    def test_node_batches_report_the_first_invalid_id_in_input_order(self) -> None:
        g = cg.Graph()
        g.add_node("x")
        base = g.commit()
        g.add_node("pending")
        cases: list[tuple[list[str], type[BaseException]]] = [
            (["x", ""], cg.NodeExistsError),
            (["x", "a", "a"], cg.NodeExistsError),
            (["x", "x"], cg.NodeExistsError),
            (["a", "a", "x"], cg.DuplicateNodeError),
            (["a", "", "a"], cg.InvalidNodeIdError),
        ]
        for ids, cls in cases:
            with self.subTest(ids=ids):
                self.assertIs(type(raised(functools.partial(g.add_nodes, ids))), cls)
        self.assertEqual(cg.diff(base, g.commit()).added_nodes, ["pending"])

    def test_source_missing_and_lineage_errors_from_index_moves(self) -> None:
        base = tokyo()
        paths = cg.sssp(base, "Tokyo")
        g = base.branch()
        g.remove_node("Tokyo")
        missing = raised(lambda: paths.at(g.commit()))
        self.assertIsInstance(missing, cg.SourceMissingError)
        assert isinstance(missing, cg.SourceMissingError)
        self.assertEqual(missing.node, "Tokyo")
        child = base.branch().commit("child")
        later = paths.at(child)
        self.assertIsInstance(raised(lambda: later.at(base)), cg.LineageError)
        self.assertIsInstance(raised(lambda: cg.common_ancestor(base, tokyo())), cg.LineageError)

    def test_not_acyclic_error_reports_a_real_cycle(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b", "c", "d"])
        g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1), ("c", "d", 1)])
        exc = raised(lambda: cg.topological_sort(g.commit()))
        assert isinstance(exc, cg.NotAcyclicError)
        cycle = exc.cycle
        self.assertEqual(cycle[0], cycle[-1])
        self.assertGreaterEqual(len(cycle), 2)
        snap = g.commit()
        for u, v in itertools.pairwise(cycle):
            self.assertTrue(snap.has_edge(u, v), (u, v))
        self.assertIn("cycle", str(exc))

    def test_messages_keep_the_identifiers(self) -> None:
        g = cg.Graph()
        g.add_node("a")
        self.assertEqual(str(raised(lambda: g.remove_node("ghost"))), "node 'ghost' not found")
        self.assertEqual(str(raised(lambda: g.remove_edge("a", "b"))), "node 'b' not found")
        g.add_node("b")
        self.assertEqual(str(raised(lambda: g.remove_edge("a", "b"))), "edge ('a', 'b') not found")
        self.assertIn('"a"', str(raised(lambda: g.add_node("a"))))
        exc = raised(lambda: g.set_weight("a", "b", -3))
        self.assertIn("-3", str(exc))

    def test_fixed_width_integer_arguments_raise_limit_exceeded_error(self) -> None:
        base = cg.from_edges([("a", "b"), ("b", "c"), ("c", "a")], directed=False)
        g = base.branch()
        g.add_node("pending")
        cores = cg.core_numbers(base)
        out_of_range: list[Callable[[], object]] = [
            lambda: g.commit(timestamp=2**63),
            lambda: g.commit(timestamp=-(2**63) - 1),
            lambda: cg.merge(base, base, timestamp=2**63),
            lambda: base.as_of(2**63),
            lambda: base.as_of(-(2**63) - 1),
            lambda: cores.k_core(2**32),
            lambda: cores.k_core(-1),
            lambda: cores.k_core_size(2**32),
            lambda: cg.local_index(base, lambda s, n: 1, radius=2**64),
            lambda: cg.local_index(base, lambda s, n: 1, radius=-1),
        ]
        for call in out_of_range:
            exc = raised(call)
            with self.subTest(exc=repr(exc)):
                self.assertIs(type(exc), cg.LimitExceededError)
                self.assertIsInstance(exc, OverflowError)
                self.assertIn(" must be in ", str(exc))
        wrong_types: list[Callable[[], object]] = [
            lambda: g.commit(timestamp="1"),  # type: ignore[arg-type]
            lambda: base.as_of(1.5),  # type: ignore[arg-type]
            lambda: cores.k_core("1"),  # type: ignore[arg-type]
            lambda: cg.local_index(base, lambda s, n: 1, radius=1.0),  # type: ignore[arg-type]
        ]
        for call in wrong_types:
            exc = raised(call)
            with self.subTest(exc=repr(exc)):
                self.assertIs(type(exc), TypeError)
        # The bounds themselves are valid, and a rejected commit keeps the pending edits.
        self.assertTrue(g.uncommitted)
        lowest = base.branch().commit(timestamp=-(2**63))
        self.assertEqual(lowest.timestamp, -(2**63))
        self.assertEqual(base.as_of(2**63 - 1), base)
        self.assertEqual((cores.k_core(2**32 - 1), cores.k_core_size(0)), ([], 3))
        self.assertEqual(cg.local_index(base, lambda s, n: 1, radius=0).radius, 0)
        latest = g.commit("pending", timestamp=2**63 - 1)
        self.assertEqual((latest.timestamp, latest.has_node("pending")), (2**63 - 1, True))

    def test_huge_negative_weights_raise_invalid_weight_error(self) -> None:
        # Formatting this int exceeds the interpreter's default limit on int-to-str conversions.
        huge = -(10**5000)
        base = tokyo()
        g = base.branch()
        g.set_weight("Tokyo", "Osaka", 5)
        for call in (
            lambda: g.set_weight("Tokyo", "Nagoya", huge),
            lambda: g.add_edge("Osaka", "Tokyo", huge),
            lambda: g.add_edges([("Osaka", "Tokyo", 1), ("Fukuoka", "Tokyo", huge)]),
            lambda: g.set_weights([("Tokyo", "Nagoya", huge)]),
            lambda: cg.Diff(weight_changes=[("Tokyo", "Nagoya", 3, huge)]),
        ):
            exc = raised(call)
            with self.subTest(exc=repr(exc)[:200]):
                self.assertIs(type(exc), cg.InvalidWeightError)
                self.assertEqual(str(exc), "weight must be nonnegative, got an int below -2**63")
        self.assertEqual(
            str(raised(lambda: g.set_weight("Tokyo", "Osaka", -(2**63)))), f"weight must be nonnegative, got {-(2**63)}"
        )
        self.assertEqual(cg.diff(base, g.commit()).weight_changes, [("Tokyo", "Osaka", 9, 5)])

    def test_key_errors_keep_the_0_1_args_contract(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "c"])
        self.assertEqual(raised(lambda: g.add_edge("a", "zz", 1)).args, ("zz",))
        self.assertEqual(raised(lambda: g.remove_edge("a", "c")).args, (("a", "c"),))

    def test_errors_pickle_copy_and_compare_like_builtins(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 1)
        samples = [
            raised(lambda: g.remove_node("x")),
            raised(lambda: g.remove_edge("b", "a")),
            raised(lambda: g.add_node("a")),
            raised(lambda: g.add_edges([("a", "b", 1)])),
            raised(lambda: g.add_nodes(["c", "c"])),
            raised(lambda: g.set_weight("a", "b", 2**70)),
        ]
        g.add_edge("b", "a", 1)
        samples.append(raised(lambda: cg.topological_sort(g.commit())))
        for exc in samples:
            with self.subTest(exc=repr(exc)):
                for clone in (pickle.loads(pickle.dumps(exc)), copy.copy(exc), copy.deepcopy(exc)):
                    self.assertIs(type(clone), type(exc))
                    self.assertEqual(clone.args, exc.args)
                    self.assertEqual(str(clone), str(exc))

    def test_conflict_annotations_resolve_at_run_time(self) -> None:
        # Tools that inspect the public dataclass with the standard typing API must resolve
        # every annotation, AttrValue included.
        hints = typing.get_type_hints(cg.Conflict)
        self.assertEqual(set(hints), {field.name for field in dataclasses.fields(cg.Conflict)})
        for name in ("base", "ours", "theirs"):
            with self.subTest(field=name):
                members = typing.get_args(hints[name])
                self.assertEqual(members[:4] + members[-1:], (bool, int, float, str, type(None)))
                self.assertEqual([typing.get_origin(member) for member in members[4:-1]], [list, dict])
        self.assertEqual(hints["edge"], tuple[str, str] | None)

    def test_type_errors_stay_builtin(self) -> None:
        g = cg.Graph()
        for call in (
            lambda: g.add_node(1),  # type: ignore[arg-type]
            lambda: g.add_edges([("a", "b")]),  # type: ignore[list-item]
            lambda: g.remove_edges([("a", "b", 1)]),  # type: ignore[list-item]
            lambda: cg.Snapshot.from_bytes("text"),  # type: ignore[arg-type]
            lambda: cg.sssp(g.commit(), "a", policy=1),  # type: ignore[arg-type]
        ):
            exc = raised(call)
            with self.subTest(exc=repr(exc)):
                self.assertIs(type(exc), TypeError)

    def test_keys_and_names_say_what_they_are_for(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        g.add_nodes(["a", "b"])
        calls: dict[str, Callable[[], object]] = {
            "parallel edge keys must be str, not int": lambda: g.add_parallel_edge("a", "b", key=1),  # type: ignore[arg-type]
            "attribute keys must be str, not int": lambda: g.set_node_attributes({"a": {1: 2}}),  # type: ignore[dict-item]
            "parameter names must be str, not int": lambda: cg.query(tokyo(), "MATCH (n) RETURN n", {1: 2}),  # type: ignore[dict-item]
        }
        for message, call in calls.items():
            with self.subTest(message):
                error = raised(call)
                self.assertIs(type(error), TypeError)
                self.assertEqual(str(error), message)

    def test_syntax_errors_count_characters(self) -> None:
        snapshot = tokyo()
        for language, call in {
            "query": lambda text: cg.query(snapshot, f"MATCH (n) WHERE n.x = '{text}' RETURN n ?"),
            "Datalog": lambda text: cg.datalog(snapshot, f'p(X) :- node(X), X = "{text}" ?.'),
        }.items():
            ascii_error, other = (
                raised(functools.partial(call, "xx")),
                raised(functools.partial(call, "\u6771\U0001f5fc")),
            )
            assert isinstance(ascii_error, cg.QuerySyntaxError) and isinstance(other, cg.QuerySyntaxError)
            self.assertEqual((str(other), other.position), (str(ascii_error), ascii_error.position))
            self.assertTrue(str(other).startswith(f"{language} syntax error at position {other.position}: "), other)

    def test_unencodable_ids_raise_unicode_encode_error_in_membership_tests(self) -> None:
        # A str that cannot be encoded as UTF-8 is diagnosed by every membership test, on a
        # workspace and on its snapshot alike; `in` stays False for anything but a str.
        g = cg.Graph()
        g.add_node("café")
        s = g.commit()
        escaped = b"caf\xe9".decode("utf-8", errors="surrogateescape")
        for owner in (g, s):
            for bad in ("\udcff", "\ud800", "a\udfffb", escaped):
                with self.subTest(owner=type(owner).__name__, id=ascii(bad)):
                    for test in (owner.has_node, owner.__contains__):
                        with self.assertRaises(UnicodeEncodeError) as caught:
                            test(bad)
                        self.assertIs(type(caught.exception), UnicodeEncodeError)
            with self.subTest(owner=type(owner).__name__):
                self.assertTrue(owner.has_node("café") and "café" in owner)
                self.assertFalse(owner.has_node("cafe") or "cafe" in owner or "" in owner)
                self.assertNotIn(1, owner)
                self.assertNotIn(b"caf\xc3\xa9", owner)
                with self.assertRaises(TypeError):
                    owner.has_node(1)  # type: ignore[arg-type]


if __name__ == "__main__":
    unittest.main()
