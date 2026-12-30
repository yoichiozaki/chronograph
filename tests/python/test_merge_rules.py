"""``resolve``: conflicts that a side or a function settles, in every function that brings changes together,
and ``check``: rules that every published version has passed."""

from __future__ import annotations

import contextlib
import gc
import importlib
import pickle
import tempfile
import threading
import unittest
import weakref
from collections.abc import Callable
from typing import Any, Literal

import chronograph as cg
from chronograph import rdf, shacl, sparql
from chronograph.typing import Settled

np: Any = None
with contextlib.suppress(ImportError):  # depends on the environment
    np = importlib.import_module("numpy")


def edited(on: cg.Snapshot, edit: Callable[[cg.Graph], object], message: str = "") -> cg.Snapshot:
    work = on.branch()
    edit(work)
    return work.commit(message)


def joined(u: str, v: str) -> Callable[[cg.Graph], None]:
    """An edit that adds an edge, and its ends if they are missing."""

    def edit(g: cg.Graph) -> None:
        g.add_nodes(n for n in (u, v) if not g.has_node(n))
        g.add_edge(u, v, 1)

    return edit


def shop() -> cg.Snapshot:
    g = cg.Graph(directed=True)
    g.add_node("depot")
    g.add_node("shop", {"price": 10, "name": "Corner"})
    g.add_edge("depot", "shop", 5)
    return g.commit("base")


class Rules(unittest.TestCase):
    def setUp(self) -> None:
        self.base = shop()

        def ours(g: cg.Graph) -> None:
            g.set_weight("depot", "shop", 7)
            g.update_node_attrs("shop", {"price": 12, "phone": "555"})

        def theirs(g: cg.Graph) -> None:
            g.set_weight("depot", "shop", 4)
            g.update_node_attrs("shop", {"price": 9, "open": True})

        self.ours, self.theirs = edited(self.base, ours), edited(self.base, theirs)

    def test_a_side_wins_and_everything_else_is_merged(self) -> None:
        rest = {"name": "Corner", "phone": "555", "open": True}
        sides: list[tuple[Literal["ours", "theirs"], int, int]] = [("ours", 7, 12), ("theirs", 4, 9)]
        for resolve, weight, price in sides:
            merged = cg.merge(self.ours, self.theirs, resolve=resolve)
            self.assertEqual(merged.weight("depot", "shop"), weight)
            self.assertEqual(merged.node_attrs("shop"), {**rest, "price": price})
            changes = cg.merge_changes(self.ours, self.theirs, resolve=resolve)
            self.assertEqual(changes, cg.diff(self.ours, merged))
        one = cg.merge(self.ours, self.theirs, resolve="ours")
        other = cg.merge(self.theirs, self.ours, resolve="theirs")
        self.assertEqual(one.content_digest(), other.content_digest())
        # The other side gets the decisions without being asked again.
        self.assertEqual(cg.merge(self.theirs, one).content_digest(), one.content_digest())

    def test_a_function_is_asked_about_every_conflict(self) -> None:
        asked: list[cg.Conflict] = []

        def cheapest(conflict: cg.Conflict) -> Settled:
            asked.append(conflict)
            assert isinstance(conflict.ours, int) and isinstance(conflict.theirs, int)
            return conflict.settle(min(conflict.ours, conflict.theirs))

        merged = cg.merge(self.ours, self.theirs, resolve=cheapest)
        self.assertEqual((merged.weight("depot", "shop"), merged.node_attr("shop", "price")), (4, 9))
        with self.assertRaises(cg.MergeConflictError) as raised:
            cg.merge(self.ours, self.theirs)
        self.assertEqual(asked, raised.exception.conflicts)
        self.assertEqual([(c.kind, c.base) for c in asked], [("edge", 5), ("attribute", 10)])

        def gone(conflict: cg.Conflict) -> Settled:
            return conflict.settle(None)

        without = cg.merge(self.ours, self.theirs, resolve=gone)
        self.assertFalse(without.has_edge("depot", "shop"))
        self.assertNotIn("price", without.node_attrs("shop"))

        def nested(conflict: cg.Conflict) -> Settled | Literal["ours"]:
            return "ours" if conflict.kind == "edge" else conflict.settle({"old": [conflict.ours, conflict.theirs]})

        both = cg.merge(self.ours, self.theirs, resolve=nested)
        self.assertEqual(both.node_attr("shop", "price"), {"old": [12, 9]})

    def test_what_is_left_open_is_raised(self) -> None:
        def weights(conflict: cg.Conflict) -> Literal["ours"] | None:
            return "ours" if conflict.kind == "edge" else None

        for call in (
            lambda: cg.merge(self.ours, self.theirs, resolve=weights),
            lambda: cg.merge_changes(self.ours, self.theirs, resolve=weights),
            lambda: self.ours.branch().apply_diff(cg.diff(self.base, self.theirs), resolve=weights),
        ):
            with self.assertRaises(cg.MergeConflictError) as raised:
                call()
            self.assertEqual([c.key for c in raised.exception.conflicts], ["price"])

    def test_wrong_answers_and_exceptions(self) -> None:
        class Refused(Exception):
            pass

        def refuse(conflict: cg.Conflict) -> None:
            raise Refused(conflict.kind)

        def call(resolve: Any) -> None:
            work = self.ours.branch()
            try:
                work.apply_diff(cg.diff(self.base, self.theirs), resolve=resolve)
            finally:
                self.assertFalse(work.uncommitted)

        wrong: list[tuple[Any, type[BaseException], str]] = [
            ("mine", cg.InvalidValueError, "resolve must be 'ours', 'theirs' or a function, not 'mine'"),
            (3, TypeError, "resolve must be 'ours', 'theirs' or a function, not int"),
            (lambda c: "mine", cg.InvalidValueError, "the function must return"),
            (lambda c: 3, TypeError, "the function must return"),
            (lambda c: c.settle(-1), cg.InvalidWeightError, "nonnegative"),
            (lambda c: c.settle("a"), TypeError, "weight must be an int"),
            (lambda c: "ours" if c.kind == "edge" else c.settle(2**70), cg.LimitExceededError, "2\\*\\*63"),
            (refuse, Refused, "edge"),
        ]
        for resolve, error, message in wrong:
            with self.subTest(message), self.assertRaisesRegex(error, message):
                call(resolve)

        def removes_edge(g: cg.Graph) -> None:
            g.remove_node("shop")

        gone = edited(self.base, removes_edge)
        linked = edited(self.base, joined("kiosk", "shop"))
        with self.assertRaisesRegex(cg.InvalidValueError, "cannot settle this conflict with a value"):
            cg.merge(linked, gone, resolve=lambda c: c.settle(1))

    def test_a_removal_wins_or_loses_as_a_whole(self) -> None:
        gone = edited(self.base, lambda g: g.remove_node("shop"))
        linked = edited(self.base, joined("kiosk", "shop"))
        stays, goes = cg.merge(linked, gone, resolve="ours"), cg.merge(linked, gone, resolve="theirs")
        self.assertEqual(stays.content_digest(), linked.content_digest())
        self.assertEqual((goes.nodes(), goes.edges()), (["depot", "kiosk"], []))
        self.assertEqual(cg.merge(gone, linked, resolve="theirs").content_digest(), stays.content_digest())
        self.assertEqual(cg.merge(gone, linked, resolve="ours").content_digest(), goes.content_digest())

    def test_parallel_edges(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        g.add_nodes(["a", "b"])
        g.add_parallel_edge("a", "b", 5, {"line": "bus"}, key="x")
        base = g.commit()
        ours = edited(base, lambda g: g.set_parallel_edge("a", "b", "x", weight=6))
        theirs = edited(base, lambda g: g.set_parallel_edge("a", "b", "x", attrs={"line": "tram"}))
        self.assertEqual(cg.merge(ours, theirs, resolve="theirs").parallel_edge("a", "b", "x"), (5, {"line": "tram"}))

        def both(conflict: cg.Conflict) -> Settled:
            assert isinstance(conflict.ours, dict) and isinstance(conflict.theirs, dict)
            return conflict.settle({"weight": conflict.ours["weight"], "attrs": conflict.theirs["attrs"]})

        self.assertEqual(cg.merge(ours, theirs, resolve=both).parallel_edge("a", "b", "x"), (6, {"line": "tram"}))
        merged = cg.merge(ours, theirs, resolve=lambda c: c.settle({"weight": 2**63, "attrs": {}}))
        self.assertEqual(merged.parallel_edge("a", "b", "x"), (2**63, {}))
        if np is not None:
            merged = cg.merge(ours, theirs, resolve=lambda c: c.settle({"weight": np.int64(7), "attrs": {}}))
            self.assertEqual(merged.parallel_edge("a", "b", "x"), (7, {}))
        with self.assertRaisesRegex(cg.LimitExceededError, "2\\*\\*64"):
            cg.merge(ours, theirs, resolve=lambda c: c.settle({"weight": 2**64, "attrs": {}}))
        with self.assertRaisesRegex(cg.LimitExceededError, "2\\*\\*63"):
            cg.merge(ours, theirs, resolve=lambda c: c.settle({"weight": 1, "attrs": {"weight": 2**63}}))
        with self.assertRaisesRegex(cg.InvalidValueError, "a parallel edge is a map"):
            cg.merge(ours, theirs, resolve=lambda c: c.settle(6))

    def test_every_function_takes_a_rule(self) -> None:
        def weight(snapshot: cg.Snapshot) -> int:
            return snapshot.weight("depot", "shop")

        self.assertEqual(weight(cg.rebase(self.theirs, self.ours, resolve="ours")), 7)
        self.assertEqual(weight(cg.rebase(self.theirs, self.ours, resolve="theirs")), 4)
        later = edited(self.ours, lambda g: g.set_weight("depot", "shop", 8))
        reverted = cg.revert(later, self.ours.version_id, resolve="theirs")
        self.assertEqual((weight(reverted), reverted.node_attrs("shop")), (5, {"name": "Corner", "price": 10}))
        correction = cg.diff(self.base, self.theirs)
        self.assertEqual(weight(cg.amend(self.ours, self.base.version_id, correction, resolve="ours")), 4)
        work = self.ours.branch()
        work.apply_diff(correction, resolve="theirs")
        self.assertEqual(work.weight("depot", "shop"), 4)

    def test_a_function_can_use_the_library_but_not_the_workspace_in_use(self) -> None:
        work = self.ours.branch()

        def nosy(conflict: cg.Conflict) -> Literal["ours"]:
            self.assertEqual(cg.sssp(self.ours, "depot").distance_to("shop"), 7)
            work.weight("depot", "shop")
            return "ours"

        with self.assertRaisesRegex(RuntimeError, "in use by the call that has called this code"):
            work.apply_diff(cg.diff(self.base, self.theirs), resolve=nosy)
        self.assertFalse(work.uncommitted)

    def test_settled_values_are_plain(self) -> None:
        conflict = cg.Conflict(kind="edge", edge=("a", "b"), ours=1, theirs=2)
        self.assertEqual(conflict.settle(3), Settled(3))
        self.assertEqual(pickle.loads(pickle.dumps(conflict.settle([1]))), Settled([1]))


class Writers(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repo = cg.Repository.init(directory.name)

    def test_the_first_or_the_last_writer_wins(self) -> None:
        outcomes: list[tuple[Literal["ours", "theirs"], int]] = [("ours", 7), ("theirs", 4)]
        for resolve, expected in outcomes:
            start = self.repo.publish(resolve, shop(), base=None)
            work = [start.branch(), start.branch()]
            for g, weight in zip(work, (7, 4), strict=True):
                g.set_weight("depot", "shop", weight)
            first, second = (g.commit() for g in work)
            self.repo.publish(resolve, first, base=start.commit_id)
            with self.assertRaises(cg.ReplayConflictError):
                self.repo.publish(resolve, second, base=start.commit_id)
            made = self.repo.publish(resolve, second, base=start.commit_id, resolve=resolve)
            self.assertEqual(made.weight("depot", "shop"), expected)
            read = cg.Repository(self.repo.path).checkout(resolve)
            self.assertEqual((read.weight("depot", "shop"), read.commit_id), (expected, made.commit_id))

    def test_a_check_sees_the_version_that_is_published(self) -> None:
        start = self.repo.publish("main", cg.from_edges([("a", "b"), ("b", "c")]), base=None)
        first = edited(start, joined("c", "d"))
        self.repo.publish("main", first, base=start.commit_id)
        seen: list[cg.Snapshot] = []

        def acyclic(version: cg.Snapshot) -> None:
            seen.append(version)
            cg.topological_sort(version)

        second = edited(start, joined("x", "a"))
        made = self.repo.publish("main", second, base=start.commit_id, check=acyclic)
        # Its own version, and what came out of the replay on the tip of the other writer.
        self.assertEqual([v.version_id for v in seen], [second.version_id, made.version_id])
        self.assertTrue(made.has_node("d") and made.has_node("x"))

        # Each of two edges is valid, and both together are a cycle.
        tip = self.repo.checkout("main")
        there = edited(tip, joined("d", "x"))
        with self.assertRaises(cg.NotAcyclicError):
            self.repo.publish("main", there, base=tip.commit_id, check=acyclic)
        self.assertEqual(self.repo.get_ref("main"), made.commit_id)
        self.assertNotIn(there.commit_id, self.repo)

    def test_a_check_refuses(self) -> None:
        class Full(Exception):
            pass

        def full(version: cg.Snapshot) -> None:
            raise Full(version.node_count)

        wrong: list[tuple[Any, type[BaseException], str]] = [
            (full, Full, "2"),
            (lambda version: False, cg.InvalidValueError, 'the check refuses the version for ref "main"'),
            (lambda version: 1, TypeError, "the check must raise, or return a bool or None, not int"),
            (3, TypeError, "check must be a function, not int"),
        ]
        for check, error, message in wrong:
            with self.subTest(message):
                with self.assertRaisesRegex(error, message):
                    self.repo.publish("main", shop(), base=None, check=check)
                with self.assertRaisesRegex(error, message), self.repo.transaction("main", check=check) as g:
                    g.add_nodes(["a", "b"])
                self.assertIsNone(self.repo.get_ref("main"))
        self.repo.publish("main", shop(), base=None, check=lambda version: True)
        self.repo.publish("other", shop(), base=None, check=lambda version: None)

    def test_a_transaction_that_is_refused_leaves_its_graph(self) -> None:
        with self.repo.transaction("main") as g:
            g.add_nodes(["a", "b"])
        transaction = self.repo.transaction("main", check=lambda version: version.node_count < 3)
        with self.assertRaises(cg.InvalidValueError), transaction as g:
            g.add_node("c")
        self.assertIsNone(transaction.snapshot)
        self.assertTrue(g.uncommitted)
        self.assertEqual(self.repo.checkout("main").nodes(), ["a", "b"])

    def test_no_published_version_breaks_the_rule_of_many_writers(self) -> None:
        """Seats: each writer books a free one, and two bookings of different seats merge without a
        conflict. The rule is about all of them together: never more than ten."""
        seats, writers = 10, 8
        g = cg.Graph(directed=True)
        g.add_node("plane")
        self.repo.publish("flight", g.commit("empty"), base=None)

        def free(version: cg.Snapshot) -> bool:
            return version.in_degree("plane") <= seats

        booked: list[str] = []
        refused = threading.Event()
        failures: list[BaseException] = []

        def book(who: int) -> None:
            repo = cg.Repository(self.repo.path)
            try:
                for i in range(4):
                    name = f"{who}/{i}"
                    try:
                        with repo.transaction("flight", check=free) as g:
                            g.add_node(name)
                            g.add_edge(name, "plane")
                        booked.append(name)
                    except cg.InvalidValueError as error:
                        self.assertIn("the check refuses", str(error))
                        refused.set()
            except BaseException as error:
                failures.append(error)

        threads = [threading.Thread(target=book, args=(who,)) for who in range(writers)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=120)
        self.assertEqual(failures, [])
        self.assertTrue(refused.is_set())
        tip = self.repo.checkout("flight")
        self.assertEqual({name for name, _ in tip.predecessors("plane")}, set(booked))
        self.assertEqual(len(booked), seats)
        version: cg.Snapshot | None = tip
        while version is not None:
            self.assertTrue(free(version))
            version = version.parent()

    def test_shapes_as_a_check(self) -> None:
        shapes = shacl.Shapes("""@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix : <http://e/> .
            [] a sh:NodeShape ; sh:targetClass :Person ; sh:property [ sh:path :boss ; sh:maxCount 1 ] .""")
        start = self.repo.publish("people", rdf.parse("<http://e/ann> a <http://e/Person> .", "turtle"), base=None)

        def update(on: cg.Snapshot, text: str) -> cg.Snapshot:
            return edited(on, lambda g: sparql.update(g, f"PREFIX : <http://e/> {text}"))

        def conforms(version: cg.Snapshot) -> bool:
            return shacl.validator(version, shapes).conforms

        ben, cleo = (update(start, f"INSERT DATA {{ :ann :boss :{name} }}") for name in ("ben", "cleo"))
        self.repo.publish("people", ben, base=start.commit_id, implied_nodes=True, check=conforms)
        with self.assertRaisesRegex(cg.InvalidValueError, "the check refuses"):
            self.repo.publish("people", cleo, base=start.commit_id, implied_nodes=True, check=conforms)
        self.assertEqual(self.repo.get_ref("people"), ben.commit_id)

    def test_a_check_can_look_at_its_transaction(self) -> None:
        seen: list[object] = []

        def look() -> None:
            seen.append((transaction.name, transaction.snapshot, repr(transaction)))

        def check(version: cg.Snapshot) -> None:
            look()
            other = threading.Thread(target=look)
            other.start()
            other.join()
            for again in (transaction.__enter__, lambda: transaction.__exit__(None, None, None)):
                with self.assertRaises(RuntimeError):
                    again()

        with (transaction := self.repo.transaction("main", check=check)) as g:
            g.add_node("b")
        self.assertEqual(seen, [("main", None, 'Transaction(ref="main", state=publishing)')] * 2)
        assert transaction.snapshot is not None
        self.assertEqual(self.repo.get_ref("main"), transaction.snapshot.commit_id)
        self.assertIn("committed", repr(transaction))

    @unittest.skipIf(np is None, "numpy is not installed")
    def test_a_check_can_answer_with_a_bool_of_numpy(self) -> None:
        with self.repo.transaction("main", check=lambda _: np.bool_(True)) as g:
            g.add_node("b")
        self.assertTrue(self.repo.checkout("main").has_node("b"))
        refused = self.repo.transaction("main", check=lambda _: np.bool_(False))
        with self.assertRaisesRegex(cg.InvalidValueError, "the check refuses"), refused as g:
            g.add_node("c")
        self.assertIn("aborted", repr(refused))

        def always(answer: object) -> Callable[[cg.Snapshot], Any]:
            return lambda _: answer

        for wrong in (1, np.int64(1), "yes"):
            tx = self.repo.transaction("main", check=always(wrong))
            with self.assertRaisesRegex(TypeError, "bool or None, not"), tx as g:
                g.add_node("c")

    def test_a_transaction_can_be_collected(self) -> None:
        class Rule:
            transaction: cg.Transaction

            def __call__(self, version: cg.Snapshot) -> None: ...

        rule = Rule()
        rule.transaction = self.repo.transaction("main", check=rule)
        gone = weakref.ref(rule)
        del rule
        gc.collect()
        self.assertIsNone(gone())


if __name__ == "__main__":
    unittest.main()
