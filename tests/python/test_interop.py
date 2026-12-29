"""Black-box tests of the interoperability helpers of the installed package.

The NetworkX tests also use NetworkX as an independent oracle for shortest paths, components,
topological order and spanning-forest weight. They are skipped when NetworkX is not installed,
unless ``CHRONOGRAPH_REQUIRE_NETWORKX=1`` (set by ``scripts/verify.py`` and CI) turns the
absence into a failure.
"""

from __future__ import annotations

import itertools
import os
import random
import tempfile
import unittest
from collections.abc import Iterator, Mapping, Sequence
from pathlib import Path
from types import MappingProxyType
from typing import Any
from unittest import mock

import chronograph as cg
from _modules import replaced_modules
from chronograph import _interop

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None

REQUIRE_NETWORKX = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"
# Set by scripts/verify.py on the interpreter where requirements-test.txt installs NumPy.
REQUIRE_NUMPY = os.environ.get("CHRONOGRAPH_REQUIRE_NUMPY") == "1"


class Folded(str):
    """A ``str`` subclass whose hashing and equality ignore case and whose ``str()`` differs from
    its data: node IDs compare by their characters (as stored), whatever the subclass does."""

    def __hash__(self) -> int:
        return hash(self.casefold())

    def __eq__(self, other: object) -> bool:
        return isinstance(other, str) and self.casefold() == other.casefold()

    def __str__(self) -> str:
        return "overridden"


class SnapshotFiles(unittest.TestCase):
    def test_save_with_a_long_file_name(self) -> None:
        snapshot = cg.from_edges([("a", "b")])
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / ("x" * 250)
            try:
                target.touch()
            except OSError as exc:
                self.skipTest(f"cannot create the target on this filesystem: {exc}")
            cg.save(snapshot, target)
            self.assertEqual(target.read_bytes(), snapshot.to_bytes())


class EdgeLists(unittest.TestCase):
    def test_from_edges_with_pairs_triples_and_extra_nodes(self) -> None:
        s = cg.from_edges([("a", "b", 2), ("b", "c"), ["c", "a", 0]], nodes=["z"], default_weight=5, message="m")
        self.assertEqual(s.nodes(), ["a", "b", "c", "z"])
        self.assertEqual(s.edges(), [("a", "b", 2), ("b", "c", 5), ("c", "a", 0)])
        self.assertEqual((s.message, s.directed, s.parent_id), ("m", True, None))
        u = cg.from_edges([("b", "a", 1)], directed=False)
        self.assertEqual(u.edges(), [("a", "b", 1)])

    def test_from_edges_validation(self) -> None:
        with self.assertRaises(cg.DuplicateEdgeError):
            cg.from_edges([("a", "b"), ("b", "a")], directed=False)
        with self.assertRaises(TypeError):
            cg.from_edges([("a", "b", 1, 2)])
        with self.assertRaises(TypeError):
            cg.from_edges([("a", 1)])
        with self.assertRaises(TypeError):
            cg.from_edges([], nodes=[1])  # type: ignore[list-item]
        with self.assertRaises(cg.InvalidWeightError):
            cg.from_edges([("a", "b", -1)])
        self.assertEqual(cg.from_edges([]).node_count, 0)

    def test_repeated_edges_raise_the_same_error_in_any_chunk(self) -> None:
        # The importer adds edges in chunks; a repeated edge is a DuplicateEdgeError whether its
        # first occurrence is in the same chunk or an earlier one.
        for chunk in (1, 2, 1_000_000):
            for edges, directed in (([("a", "b"), ("a", "b")], True), ([("a", "b"), ("b", "a")], False)):
                with self.subTest(chunk=chunk, edges=edges), mock.patch.object(_interop, "_CHUNK", chunk):
                    with self.assertRaises(cg.DuplicateEdgeError) as caught:
                        cg.from_edges(edges, directed=directed)
                    self.assertIs(type(caught.exception), cg.DuplicateEdgeError)
                    self.assertEqual(caught.exception.edge, edges[1])
                    self.assertEqual(
                        str(caught.exception),
                        f'edge ("{edges[1][0]}", "{edges[1][1]}") appears more than once in the batch',
                    )
                    multi = cg.from_edges(edges, directed=directed, multigraph=True)
                    self.assertEqual(multi.parallel_edge_count, 2)
        with mock.patch.object(_interop, "_CHUNK", 1):
            s = cg.from_edges([("a", "b"), ("b", "a"), ("b", "c")])
        self.assertEqual(s.edges(), [("a", "b", 1), ("b", "a", 1), ("b", "c", 1)])

    def test_from_edges_imports_each_chunk_before_reading_on(self) -> None:
        # Only one chunk is staged at a time: it is imported, with the nodes it introduces,
        # before the next items are read (for both inputs and both graph kinds).
        calls: list[tuple[str, int, int | None]] = []
        read = [0]

        class Recording:
            def __init__(self, directed: bool, multigraph: bool) -> None:
                self.graph = cg.Graph(directed=directed, multigraph=multigraph)

            def __getattr__(self, name: str) -> Any:
                method = getattr(self.graph, name)

                def call(*args: Any, **kwargs: Any) -> Any:
                    size = len(args[0]) if args and isinstance(args[0], list) else None
                    calls.append((name, read[0], size))
                    return method(*args, **kwargs)

                return call

        def counted(items: list[Any]) -> Iterator[Any]:
            for item in items:
                read[0] += 1
                yield item

        def run(**options: Any) -> tuple[cg.Snapshot, dict[str, list[tuple[int, int | None]]]]:
            calls.clear()
            read[0] = 0
            with mock.patch.object(_interop, "_draft", Recording), mock.patch.object(_interop, "_CHUNK", 2):
                snapshot = cg.from_edges(**options)
            seen: dict[str, list[tuple[int, int | None]]] = {}
            for name, when, size in calls:
                seen.setdefault(name, []).append((when, size))
            return snapshot, seen

        path = [("a", "b"), ("b", "c"), ("c", "d"), ("d", "e"), ("e", "f")]
        for multigraph in (False, True):
            with self.subTest(multigraph=multigraph):
                s, seen = run(edges=counted(path), multigraph=multigraph)
                self.assertEqual(seen["add_nodes"], [(2, 3), (4, 2), (5, 1)])
                # One native call per chunk.
                self.assertEqual(seen["add_parallel_edges" if multigraph else "add_edges"], [(2, 2), (4, 2), (5, 1)])
                self.assertEqual(s.parallel_edge_count if multigraph else s.edge_count, 5)
                self.assertEqual(s.edges(), [(u, v, 1) for u, v in path])
        s, seen = run(edges=[], nodes=counted(["v1", "v2", "v3", "v4", "v5"]))
        self.assertEqual(seen["add_nodes"], [(2, 2), (4, 2), (5, 1)])
        self.assertEqual(s.nodes(), ["v1", "v2", "v3", "v4", "v5"])

    def test_parallel_edges_get_the_same_keys_in_any_chunk(self) -> None:
        rng = random.Random(5)
        edges = [
            (rng.choice("abc"), rng.choice("abc"), rng.randrange(9), rng.choice([None, {"i": i}])) for i in range(60)
        ]
        for directed in (True, False):
            single = cg.Graph(directed=directed, multigraph=True)
            single.add_nodes("abc")
            for u, v, w, attrs in edges:
                single.add_parallel_edge(u, v, w, attrs)
            expected = single.commit().to_bytes()
            for chunk in (1, 7, 60, 1_000_000):
                with self.subTest(directed=directed, chunk=chunk), mock.patch.object(_interop, "_CHUNK", chunk):
                    s = cg.from_edges(edges, directed=directed, multigraph=True, nodes="abc")
                    self.assertEqual(s.to_bytes(), expected)

    def test_from_edges_copies_attributes_when_it_reads_them(self) -> None:
        # A generator may reuse one attribute mapping, and the containers inside it, for every
        # item: each edge gets the values its item had when it was read.
        def rows() -> Iterator[tuple[str, str, int, Any]]:
            buffer: dict[str, Any] = {"seen": [], "inner": {"last": None}}
            for i in range(3):
                buffer["i"] = i
                buffer["seen"].append(i)
                buffer["inner"]["last"] = i
                yield "a", f"b{i}", 1, MappingProxyType(buffer) if i == 1 else buffer

        expected = [{"i": i, "seen": list(range(i + 1)), "inner": {"last": i}} for i in range(3)]
        cyclic: list[Any] = []
        cyclic.append(cyclic)
        twice: list[Any] = []  # copies of all its levels would be 2**33 lists
        twice.extend([twice, twice])
        for multigraph in (False, True):
            for chunk in (1, 2, 1_000_000):
                with self.subTest(multigraph=multigraph, chunk=chunk), mock.patch.object(_interop, "_CHUNK", chunk):
                    s = cg.from_edges(rows(), multigraph=multigraph)
                    edges = s.parallel_edges(data=True) if multigraph else s.edges(data=True)
                    self.assertEqual([edge[-1] for edge in edges], expected)
            with self.subTest(multigraph=multigraph, limits=True):
                # Copying keeps the limits of the conversion: the deepest nesting allowed (32
                # levels, 30 for parallel edges, whose attributes nest inside the edge's), no cycles.
                deepest: Any = 0
                for _ in range(30 if multigraph else 32):
                    deepest = [deepest]
                s = cg.from_edges([("a", "b", 1, {"k": deepest})], multigraph=multigraph)
                self.assertEqual(
                    s.parallel_edge("a", "b", "0")[1] if multigraph else s.edge_attrs("a", "b"), {"k": deepest}
                )
                for value in ([deepest], cyclic, twice, {"x": twice}):
                    with self.assertRaises(cg.InvalidValueError):
                        cg.from_edges([("a", "b", 1, {"k": value})], multigraph=multigraph)

    def test_from_edges_copies_what_a_container_makes_before_it_makes_more(self) -> None:
        """A sequence or a mapping can give its values one after the other in one list. The oracle is the
        same edge added directly."""
        buffer = [-1]

        def readings(self: object = None) -> Iterator[list[int]]:
            for i in range(3):
                buffer[0] = i
                yield buffer

        class Readings(Sequence[Any]):
            def __len__(self) -> int:
                return 3

            def __getitem__(self, i: Any) -> Any:
                buffer[0] = range(3)[i]
                return buffer

        class Table(Mapping[str, Any]):
            def __len__(self) -> int:
                return 3

            def __iter__(self) -> Iterator[str]:
                return iter("012")

            def __getitem__(self, key: str) -> Any:
                buffer[0] = int(key)
                return buffer

        values = {
            "sequence": Readings(),
            "iterator of a sequence": type("Own", (Readings,), {"__iter__": readings})(),
            "list": type("Own", (list,), {"__iter__": readings})([[7], [8], [9]]),
            "tuple": type("Own", (tuple,), {"__iter__": readings})(([7], [8], [9])),
            "mapping": Table(),
            "dict": type("Own", (dict,), {"items": lambda self: zip("012", readings(), strict=True)})(x=[7]),
            "within others": [{"x": Readings()}, (Table(),)],
        }
        for (name, value), multigraph in itertools.product(values.items(), (False, True)):
            with self.subTest(name, multigraph=multigraph):
                graph = cg.Graph(multigraph=multigraph)
                graph.add_nodes(["u", "v"])
                (graph.add_parallel_edge if multigraph else graph.add_edge)("u", "v", 1, {"k": value})
                imported = cg.from_edges([("u", "v", 1, {"k": value})], multigraph=multigraph)
                self.assertEqual(imported.to_bytes(), graph.commit().to_bytes())
                read = imported.parallel_edge("u", "v", "0")[1] if multigraph else imported.edge_attrs("u", "v")
                self.assertRegex(str(read), r"\[0\].*\[1\].*\[2\]")

    def test_from_edges_fails_on_late_invalid_input(self) -> None:
        def rows(last: Any) -> Iterator[Any]:
            yield from [("a", "b"), ("b", "c"), ("c", "d"), ("d", "e")]
            if isinstance(last, Exception):
                raise last
            yield last

        cases: list[tuple[Any, type[Exception]]] = [
            (("e", "f", -1), cg.InvalidWeightError),
            (("e", ""), cg.InvalidNodeIdError),
            (("e", 1), TypeError),
            (("e",), TypeError),
            (("e", "f", 1, 7), TypeError),
            (("e", "f", 1, {"k": {1}}), TypeError),
            (RuntimeError("the source failed"), RuntimeError),
        ]
        for multigraph in (False, True):
            for last, error in cases:
                with (
                    self.subTest(multigraph=multigraph, last=last),
                    mock.patch.object(_interop, "_CHUNK", 2),
                    self.assertRaises(error),
                ):
                    cg.from_edges(rows(last), multigraph=multigraph)

    def test_only_sequences_are_edges(self) -> None:
        class Pair(Sequence[str]):
            def __len__(self) -> int:
                return 2

            def __getitem__(self, i: Any) -> Any:
                return "ab"[i]

        wrong: list[Any] = ["ab", b"ab", {"a": 1, "b": 2}, {"a", "b"}, iter("ab"), 5]
        for multigraph in (False, True):
            for item in wrong:
                message = f"^edges must be .* quadruples, got {type(item).__name__}$"
                with self.subTest(item=item, multigraph=multigraph), self.assertRaisesRegex(TypeError, message):
                    cg.from_edges([item], multigraph=multigraph)
            self.assertEqual(cg.from_edges([Pair()], multigraph=multigraph).edges(), [("a", "b", 1)])

    def test_rows_of_arrays_are_edges(self) -> None:
        try:
            import numpy as np
        except ImportError:
            if REQUIRE_NUMPY:
                self.fail("numpy is required (CHRONOGRAPH_REQUIRE_NUMPY=1) but not installed")
            self.skipTest("numpy is not installed")
        pairs: Any = np.array([["a", "b"], ["b", "c"]])
        rows: Any = np.array([("a", "b", 2)], dtype=object).reshape(1, 3)
        records: Any = np.array([("a", "b", 2), ("b", "c", 3)], dtype=[("u", "U1"), ("v", "U1"), ("w", object)])
        for edges, expected in (
            (pairs, [("a", "b", 1), ("b", "c", 1)]),
            (rows, [("a", "b", 2)]),
            (records, [("a", "b", 2), ("b", "c", 3)]),
        ):
            with self.subTest(expected=expected):
                self.assertEqual(cg.from_edges(edges).edges(), expected)
        with self.assertRaisesRegex(TypeError, "got str_$"):  # an array of texts is no array of rows
            cg.from_edges(pairs[0])

    def test_the_first_wrong_item_is_reported(self) -> None:
        """The oracle is the shortest beginning of the input that is an error."""
        items: list[Any] = [
            ("a", "b", 1, {"k": 1}),
            ("a", "b", 1),  # wrong after the one before, in a simple graph
            ("c", "d", -1),
            ("c", "e", 2**64),
            ("c", "f", 1, 12345),
            ("c", "g", 1, {"k": {1}}),
            ("c", "h", 1, {"k": float("nan")}),
            ("c", ""),
            ("c", 5),
            ("c",),
            "cd",
        ]

        def outcome(edges: Sequence[Any], multigraph: bool) -> tuple[type, str] | None:
            try:
                cg.from_edges(edges, multigraph=multigraph)
            except Exception as exc:
                return type(exc), str(exc)
            return None

        self.assertEqual(outcome([("a", "b", 1, 12345), ("c", "d", -1)], False), outcome([("a", "b", 1, 12345)], False))
        for multigraph in (False, True):
            for edges in itertools.permutations(items, 3):
                with self.subTest(edges=edges, multigraph=multigraph):
                    beginnings = (outcome(edges[:n], multigraph) for n in (1, 2, 3))
                    self.assertEqual(outcome(edges, multigraph), next(filter(None, beginnings), None))

    def test_a_bad_item_precedes_a_failure_reading_the_next_item(self) -> None:
        def failing(item: Any) -> Iterator[Any]:
            yield item
            raise RuntimeError("source failed")

        wrong: list[Any] = ["", None]
        for nodes in (wrong, failing("")):
            with self.subTest(nodes=nodes), self.assertRaises(cg.InvalidNodeIdError):
                cg.from_edges([], nodes=nodes)
        for multigraph in (False, True):
            with self.subTest(multigraph=multigraph), self.assertRaises(cg.InvalidWeightError):
                cg.from_edges(failing(("a", "b", -1)), multigraph=multigraph)
        with self.assertRaisesRegex(RuntimeError, "source failed"):
            cg.from_edges(failing(("a", "b")))

    def test_a_default_weight_is_checked_before_the_input_is_read(self) -> None:
        wrong: list[tuple[Any, type[Exception]]] = [
            ("bad", TypeError),
            (True, TypeError),
            (-1, cg.InvalidWeightError),
            (2**64, cg.LimitExceededError),
        ]
        edges = iter([("a", "b", 1)])
        for default, error in wrong:
            with self.subTest(default=default), self.assertRaises(error):
                cg.from_edges(edges, default_weight=default)
        self.assertEqual(cg.from_edges(edges).edges(), [("a", "b", 1)])

    def test_a_wrong_message_does_not_use_up_the_input(self) -> None:
        edges, nodes = iter([("a", "b"), ("b", "c")]), iter(["z"])
        wrong: Any = 3
        with self.assertRaisesRegex(TypeError, "^message must be a str, not int$"):
            cg.from_edges(edges, nodes=nodes, message=wrong)
        with self.assertRaises(UnicodeEncodeError):
            cg.from_edges(edges, nodes=nodes, message="\ud800")
        s = cg.from_edges(edges, nodes=nodes, message="import")
        self.assertEqual((s.edge_count, s.node_count, s.message), (2, 4, "import"))

    def test_objects_of_other_types_are_named_with_or_without_networkx(self) -> None:
        with replaced_modules({"networkx": None}):  # importing it fails
            with self.assertRaisesRegex(TypeError, r"^snapshot must be a Snapshot, not Graph \(commit\(\) "):
                cg.to_networkx(cg.Graph())  # type: ignore[arg-type]
            for wrong in (3, None, cg.diff(s := cg.from_edges([("a", "b")]), s)):
                with self.assertRaisesRegex(TypeError, f"^snapshot must be a Snapshot, not {type(wrong).__name__}$"):
                    cg.to_networkx(wrong)  # type: ignore[arg-type]
            with self.assertRaises(ImportError):
                cg.to_networkx(s)
        for other in (3, None, {"a": ["b"]}, cg.Graph(), s):
            with self.assertRaisesRegex(TypeError, f"^graph must be a NetworkX graph, not {type(other).__name__}$"):
                cg.from_networkx(other)

    def test_str_subclass_ids_keep_their_identity(self) -> None:
        upper, lower = Folded("A"), Folded("a")
        direct = cg.Graph()
        direct.add_nodes([upper, lower])
        self.assertEqual(direct.commit().nodes(), ["A", "a"])
        self.assertEqual(cg.from_edges([], nodes=[upper, lower]).nodes(), ["A", "a"])
        self.assertEqual(cg.from_edges([(upper, "z"), (lower, "z")]).nodes(), ["A", "a", "z"])
        for directed in (True, False):
            for first, second in (((upper, "z"), (lower, "z")), ((upper, "z"), ("z", lower))):
                with self.subTest(directed=directed, second=second):
                    s = cg.from_edges(
                        [(*first, 1, {"cost": 10}), (*second, 2, {"cost": 20})], directed=directed, nodes=["A", "a"]
                    )
                    self.assertEqual(s.edge_attrs("A", "z"), {"cost": 10})
                    self.assertEqual(s.edge_attrs(*second), {"cost": 20})
                    self.assertEqual((s.weight("A", "z"), s.weight(*second)), (1, 2))
        multi = cg.from_edges([(upper, "z", 1, {"cost": 10}), (lower, "z", 2, {"cost": 20})], multigraph=True)
        self.assertEqual(
            multi.parallel_edges(data=True), [("A", "z", "0", 1, {"cost": 10}), ("a", "z", "0", 2, {"cost": 20})]
        )


@unittest.skipUnless(nx is not None or REQUIRE_NETWORKX, "networkx is not installed")
class NetworkX(unittest.TestCase):
    def setUp(self) -> None:
        if nx is None:
            self.fail("networkx is required (CHRONOGRAPH_REQUIRE_NETWORKX=1) but not installed")

    def random_graph(self, seed: int, directed: bool) -> Any:
        rng = random.Random(seed)
        g = nx.DiGraph() if directed else nx.Graph()
        g.add_nodes_from(f"v{i:03}" for i in range(60))
        for _ in range(150):
            u, v = f"v{rng.randrange(60):03}", f"v{rng.randrange(60):03}"
            g.add_edge(u, v, weight=rng.randint(0, 20))
        return g

    def test_conversions_can_be_stopped_in_the_middle(self) -> None:
        """Their loops are written in Python, but whoever calls them calls the library."""
        graph = nx.path_graph(20_000)
        token = cg.CancellationToken()
        read = 0

        def name(node: int) -> str:
            nonlocal read
            read += 1
            if read == 100:
                token.cancel()
            return str(node)

        with self.assertRaises(cg.ComputationCancelledError), cg.cancellation(token):
            cg.from_networkx(graph, node_id=name)
        self.assertLess(read, 5_000)
        snapshot = cg.from_networkx(graph, node_id=str)
        token = cg.CancellationToken()

        class Late(nx.Graph):  # type: ignore[misc, type-arg, unused-ignore]
            def add_nodes_from(self, nodes: Any, **attributes: Any) -> None:
                token.cancel()
                super().add_nodes_from(nodes, **attributes)

        with (
            mock.patch.object(nx, "Graph", Late),
            self.assertRaises(cg.ComputationCancelledError),
            cg.cancellation(token),
        ):
            cg.to_networkx(snapshot)

    def test_round_trip(self) -> None:
        def canonical(graph: Any) -> set[tuple[str, str, int]]:
            edges = set()
            for u, v, w in graph.edges(data="weight"):
                if not graph.is_directed() and v < u:
                    u, v = v, u
                edges.add((u, v, w))
            return edges

        for directed in (True, False):
            with self.subTest(directed=directed):
                g = self.random_graph(7, directed)
                s = cg.from_networkx(g, message="from nx")
                self.assertEqual((s.directed, s.node_count, s.edge_count), (directed, len(g), g.number_of_edges()))
                self.assertEqual(s.message, "from nx")
                back = cg.to_networkx(s)
                self.assertEqual(back.is_directed(), directed)
                self.assertEqual(set(back.nodes), set(g.nodes))
                self.assertEqual(canonical(back), canonical(g))

    def test_an_import_can_be_stopped(self) -> None:
        token = cg.CancellationToken()

        def name(node: int) -> str:
            token.cancel()
            return str(node)

        with self.assertRaises(cg.ComputationCancelledError), cg.cancellation(token):
            cg.from_networkx(nx.path_graph(3), node_id=name)

    def test_options_and_rejections(self) -> None:
        g = nx.Graph()
        g.add_edge(1, 2)
        g.add_edge(2, 3, cost=4)
        with self.assertRaises(TypeError):
            cg.from_networkx(g)
        s = cg.from_networkx(g, node_id=str, weight="cost", default_weight=9)
        self.assertEqual(s.edges(), [("1", "2", 9), ("2", "3", 4)])
        self.assertEqual(cg.from_networkx(g, node_id=str, weight=None).edges(), [("1", "2", 1), ("2", "3", 1)])
        with self.assertRaises(cg.DuplicateNodeError):
            cg.from_networkx(g, node_id=lambda n: "same")
        self.assertTrue(cg.from_networkx(nx.MultiGraph()).multigraph)
        floats = nx.DiGraph()
        floats.add_edge("a", "b", weight=1.5)
        with self.assertRaises(TypeError):
            cg.from_networkx(floats)
        self.assertEqual(cg.to_networkx(s, weight="w")["1"]["2"], {"w": 9})

    def test_options_of_other_types_are_refused(self) -> None:
        def never(node: Any) -> str:
            raise AssertionError("an option is wrong")

        wrong: list[tuple[dict[str, Any], str]] = [
            ({"weight": 123}, "weight must be a str or None, not int"),
            ({"weight": b"fare"}, "weight must be a str or None, not bytes"),
            ({"attributes": "false"}, "attributes must be a bool, not str"),
            ({"attributes": 1}, "attributes must be a bool, not int"),
            ({"attributes": None}, "attributes must be a bool, not NoneType"),
            ({"node_id": "str"}, "node_id must be callable, not str"),
            ({"message": None}, "message must be a str, not NoneType"),
        ]
        for kind in (nx.DiGraph, nx.MultiDiGraph):
            graph = kind([("a", "b", {"weight": 42, "fare": 3})])
            key: Any = {"key": "0"} if graph.is_multigraph() else {}
            for options, message in wrong:
                for g in (graph, kind()):  # also where nothing would show it
                    with (
                        self.subTest(kind=kind.__name__, options=options, nodes=len(g)),
                        self.assertRaisesRegex(TypeError, f"^{message}$"),
                    ):
                        cg.from_networkx(g, **{"node_id": never, **options})
            meant: list[tuple[dict[str, Any], int, dict[str, Any]]] = [
                ({}, 42, {}),
                ({"weight": "fare"}, 3, {}),
                ({"weight": None}, 1, {}),
                ({"attributes": True}, 42, {"fare": 3}),
                ({"attributes": True, "weight": Folded("fare"), "node_id": None}, 3, {"weight": 42}),
            ]
            for options, weight, attrs in meant:
                with self.subTest(kind=kind.__name__, options=options):
                    s = cg.from_networkx(graph, **options)
                    data = [e[-2:] for e in (s.parallel_edges(data=True) if s.multigraph else s.edges(data=True))]
                    self.assertEqual(data, [(weight, attrs)])
            for name in (123, b"weight", ("a",)):
                with (
                    self.subTest(kind=kind.__name__, name=name),
                    self.assertRaisesRegex(TypeError, f"^weight must be a str or None, not {type(name).__name__}$"),
                ):
                    cg.to_networkx(s, weight=name)  # type: ignore[arg-type]
            self.assertEqual(cg.to_networkx(s, weight="cost").get_edge_data("a", "b", **key), {"cost": 3, "weight": 42})
            self.assertEqual(cg.to_networkx(s, weight=None).get_edge_data("a", "b", **key), {"weight": 42})

    def test_a_proxy_of_a_graph_serves_as_well(self) -> None:
        class Proxy:
            def __init__(self, graph: Any) -> None:
                self._graph = graph

            def __getattr__(self, name: str) -> Any:
                return getattr(self._graph, name)

        graph = nx.DiGraph()
        graph.add_edge("a", "b", weight=3)
        self.assertEqual(cg.from_networkx(Proxy(graph)).edges(), [("a", "b", 3)])

    def test_multigraphs_import_in_batches_like_single_edits(self) -> None:
        for directed in (True, False):
            rng = random.Random(11)
            g = nx.MultiDiGraph() if directed else nx.MultiGraph()
            g.add_nodes_from("abc")
            for i in range(50):
                key = rng.choice([None, None, i, f"k{i}"])
                g.add_edge(rng.choice("abc"), rng.choice("abc"), key=key, weight=rng.randrange(9), tag=i)
            single = cg.Graph(directed=directed, multigraph=True)
            single.add_nodes("abc")
            for u, v, key, data in g.edges(keys=True, data=True):
                single.add_parallel_edge(u, v, data["weight"], {"tag": data["tag"]}, key=str(key))
            expected = single.commit().to_bytes()
            for chunk in (1, 7, 50, 1_000_000):
                with self.subTest(directed=directed, chunk=chunk), mock.patch.object(_interop, "_CHUNK", chunk):
                    self.assertEqual(cg.from_networkx(g, attributes=True).to_bytes(), expected)

    def test_a_multigraph_import_reports_the_first_problem_in_graph_order(self) -> None:
        # Two keys that are equal as strings, which the native batch finds, and an attribute key
        # that is not a string, which the conversion finds.
        for first, error in (("1", cg.ParallelEdgeExistsError), (2, TypeError)):
            g = nx.MultiDiGraph()
            g.add_edge("a", "b", key=1)
            g.add_edge("a", "b", key=first)
            g.add_edge("a", "b", key=3 if first == "1" else "1")
            g["a"]["b"][3 if first == "1" else 2][7] = "not a str key"
            with self.subTest(first=first), self.assertRaises(error):
                cg.from_networkx(g, attributes=True)

    def test_node_id_may_take_the_graph_node_type(self) -> None:
        # Checked by mypy --strict too: a converter of the graph's own node type is accepted.
        def name(node: int) -> str:
            return f"n{node}"

        g: nx.Graph[int] = nx.Graph()
        g.add_edges_from([(1, 2), (2, 3)])
        self.assertEqual(cg.from_networkx(g, node_id=name).nodes(), ["n1", "n2", "n3"])
        self.assertEqual(cg.from_networkx(g, node_id=str).nodes(), ["1", "2", "3"])

    def test_numpy_default_weights_are_converted_with_and_without_a_weight_attribute(self) -> None:
        try:
            import numpy as np
        except ImportError:
            if REQUIRE_NUMPY:
                self.fail("numpy is required (CHRONOGRAPH_REQUIRE_NUMPY=1) but not installed")
            self.skipTest("numpy is not installed")
        valid: list[tuple[np.integer[Any], int]] = [
            (np.int64(7), 7),
            (np.uint64(2**64 - 1), 2**64 - 1),
            (np.uint8(0), 0),
        ]
        invalid: list[tuple[Any, type[Exception]]] = [
            (np.int64(-1), cg.InvalidWeightError),
            (np.bool_(True), TypeError),
            (np.float64(7.0), TypeError),
            (2**64, cg.LimitExceededError),
            (True, TypeError),
        ]
        for kind in (nx.Graph, nx.MultiDiGraph):
            g = kind()
            g.add_edge("a", "b")
            for weight in ("weight", None):
                with self.subTest(kind=kind.__name__, weight=weight):
                    for default, expected in valid:
                        s = cg.from_networkx(g, weight=weight, default_weight=default)
                        self.assertEqual(s.edges(), [("a", "b", expected)])
                    for bad, error in invalid:
                        for graph in (g, kind()):  # also where no edge uses it
                            with self.assertRaises(error):
                                cg.from_networkx(graph, weight=weight, default_weight=bad)

        flag: Any = np.bool_(True)  # as the native functions take one
        s = cg.from_networkx(nx.DiGraph([("a", "b", {"fare": 3})]), attributes=flag)
        self.assertEqual(s.edge_attrs("a", "b"), {"fare": 3})

    def test_indexable_weights_are_not_converted_as_attribute_lists(self) -> None:
        class Weight(list[int]):
            def __index__(self) -> int:
                return self[0]

        for kind in (nx.Graph, nx.MultiDiGraph):
            graph = kind()
            graph.add_edge("a", "b", weight=Weight([3]))
            graph.add_edge("b", "c")
            snapshot = cg.from_networkx(graph, default_weight=Weight([5]))
            self.assertEqual(snapshot.edges(), [("a", "b", 3), ("b", "c", 5)])

    def test_node_id_results_keep_their_identity(self) -> None:
        labels: dict[Any, str] = {1: Folded("A"), 2: Folded("a"), 3: "b"}
        for graph in (nx.Graph(), nx.MultiDiGraph()):
            with self.subTest(graph=type(graph).__name__):
                graph.add_edge(1, 3, weight=4, cost=10)
                graph.add_edge(3, 2, weight=5, cost=20)
                s = cg.from_networkx(graph, node_id=lambda n: labels[n], attributes=True)
                self.assertEqual(s.nodes(), ["A", "a", "b"])
                self.assertEqual((s.weight("A", "b"), s.weight("b", "a")), (4, 5))
                if s.multigraph:
                    self.assertEqual(s.parallel_edge("b", "a", "0"), (5, {"cost": 20}))
                else:
                    self.assertEqual((s.edge_attrs("A", "b"), s.edge_attrs("b", "a")), ({"cost": 10}, {"cost": 20}))
        with self.assertRaises(cg.DuplicateNodeError):
            cg.from_networkx(nx.path_graph(2), node_id=lambda n: Folded("a"))

    def test_algorithms_agree_with_networkx(self) -> None:
        for seed in range(6):
            for directed in (True, False):
                with self.subTest(seed=seed, directed=directed):
                    g = self.random_graph(seed, directed)
                    s = cg.from_networkx(g)
                    for source in ("v000", "v017"):
                        expected = nx.single_source_dijkstra_path_length(g, source)
                        self.assertEqual(cg.sssp(s, source).distances(), expected)
                        if directed:
                            towards = nx.single_source_dijkstra_path_length(g.reverse(copy=False), source)
                            self.assertEqual(cg.sssp(s, source, direction="reverse").distances(), towards)
                    if directed:
                        scc = sorted(sorted(c) for c in nx.strongly_connected_components(g))
                        self.assertEqual(cg.strongly_connected_components(s), scc)
                        weak = sorted(sorted(c) for c in nx.weakly_connected_components(g))
                        self.assertEqual(cg.connectivity(s, weak=True).components(), weak)
                    else:
                        comps = sorted(sorted(c) for c in nx.connected_components(g))
                        self.assertEqual(cg.connectivity(s).components(), comps)
                        forest = cg.minimum_spanning_forest(s)
                        expected_weight = sum(d["weight"] for _, _, d in nx.minimum_spanning_edges(g, data=True))
                        self.assertEqual(sum(w for _, _, w in forest), expected_weight)
                        self.assertEqual(len(forest), len(g) - nx.number_connected_components(g))

    def test_topological_sort_matches_networkx_lexicographic_order(self) -> None:
        rng = random.Random(3)
        dag = nx.DiGraph()
        names = [f"t{i:02}" for i in range(40)]
        dag.add_nodes_from(names)
        for _ in range(80):
            a, b = sorted(rng.sample(range(40), 2))
            dag.add_edge(names[a], names[b], weight=1)
        s = cg.from_networkx(dag)
        self.assertEqual(cg.topological_sort(s), list(nx.lexicographical_topological_sort(dag)))
        dag.add_edge("t39", "t00", weight=1)
        with self.assertRaises(cg.NotAcyclicError):
            cg.topological_sort(cg.from_networkx(dag))


if __name__ == "__main__":
    unittest.main()
