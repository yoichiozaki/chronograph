"""Black-box tests of snapshot serialization, pickling, copying and files (installed package)."""

from __future__ import annotations

import array
import copy
import dataclasses
import importlib
import inspect
import mmap
import os
import pickle
import pkgutil
import struct
import sys
import tempfile
import threading
import typing
import unittest
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import TYPE_CHECKING, Any
from unittest import mock

import chronograph as cg
from chronograph import _interop, algorithms, ontology, rdf, shacl, sparql

if TYPE_CHECKING:
    from typing_extensions import Buffer

try:
    import pyarrow as pa
except ImportError:  # pragma: no cover - depends on the environment
    pa = None


#: A NaN whose sign and payload are lost when it is written as ``nan``.
NAN = struct.unpack(">d", bytes.fromhex("fff8000000000abc"))[0]


def sample(directed: bool = True) -> cg.Snapshot:
    g = cg.Graph(directed=directed)
    g.add_nodes(["東京", "b", "a", "isolated"])
    g.add_edges([("a", "b", 2**64 - 1), ("b", "東京", 0), ("a", "a", 7)])
    return g.commit("snapshot ✓")


def classes() -> set[type]:
    """Every class that a module of the package exports, and those of the native module, without
    protocols and the types of plain dicts, which have no objects."""
    native = importlib.import_module("chronograph._native")
    names = [m.name for m in pkgutil.iter_modules(cg.__path__) if not m.name.startswith("_")]
    modules = [cg, *(importlib.import_module(f"chronograph.{name}") for name in names)]
    found = [*(getattr(m, name) for m in modules for name in m.__all__), *vars(native).values()]
    return {
        c for c in found if inspect.isclass(c) and not typing.is_typeddict(c) and not getattr(c, "_is_protocol", False)
    }


def content(value: Any) -> Any:
    """What a copy or a round trip has to keep, for comparisons: a snapshot that was loaded starts a new
    lineage and equals no other, a repository is a handle, and of a float every bit counts."""
    if isinstance(value, float):
        return struct.pack(">d", value)
    if isinstance(value, cg.Snapshot):
        return value.to_bytes()
    if isinstance(value, cg.Repository):
        return type(value), value.path, value.lock_timeout
    if isinstance(value, cg.RemoteRepository):
        return type(value), value.url, value.timeout
    if isinstance(value, algorithms.LinearProgram):
        variables = [(value.cost(j), value.bounds(j), value.is_integer(j)) for j in range(value.variable_count)]
        return value.maximize, variables, [value.constraint(i) for i in range(value.constraint_count)]
    if isinstance(value, algorithms.LinearProgramResult):
        numbers = value.objective, value.x, value.duals, value.reduced_costs, value.ray
        return value.status, numbers, value.basis, value.stats, value.tree
    if isinstance(value, algorithms.MulticommodityFlowResult):
        certificate = value.lengths, value.potentials, value.bound
        return value.objective, value.status, value.value, value.routed, value.flows, certificate, value.stats
    if isinstance(value, BaseException):
        return type(value), content(value.args)
    if dataclasses.is_dataclass(value):
        return type(value), [content(getattr(value, field.name)) for field in dataclasses.fields(value)]
    if isinstance(value, (tuple, list)):
        return type(value), [content(item) for item in value]
    if isinstance(value, dict):
        return [(key, content(item)) for key, item in value.items()]
    return value


class Bytes(unittest.TestCase):
    def test_round_trip_preserves_content_and_message_and_starts_a_new_lineage(self) -> None:
        for directed in (True, False):
            with self.subTest(directed=directed):
                s = sample(directed)
                data = s.to_bytes()
                self.assertIsInstance(data, bytes)
                self.assertEqual(data[:8], b"CHRGRAPH")
                t = cg.Snapshot.from_bytes(data)
                self.assertEqual(
                    (t.directed, t.nodes(), t.edges(), t.message),
                    (s.directed, s.nodes(), s.edges(), s.message),
                )
                self.assertIsNone(t.parent_id)
                self.assertEqual(t.depth, 0)
                self.assertNotEqual(t, s)
                with self.assertRaises(cg.LineageError):
                    cg.diff(s, t)
                self.assertEqual(t.to_bytes(), data)

    def test_equal_content_gives_equal_bytes(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b", "isolated", "東京"])
        g.add_edge("a", "a", 7)
        g.add_edge("b", "東京", 0)
        g.add_edge("a", "b", 2**64 - 1)
        self.assertEqual(g.commit("snapshot ✓").to_bytes(), sample().to_bytes())

    def test_errors_of_the_object_with_the_bytes(self) -> None:
        closed, released = mmap.mmap(-1, 10), memoryview(b"bytes")
        closed.close()
        released.release()
        broken: list[tuple[Any, type[BaseException], str]] = [
            (closed, ValueError, "mmap closed or invalid"),
            (released, ValueError, "released memoryview"),
            (5, TypeError, "must be a bytes-like object, not int"),
        ]
        if sys.version_info >= (3, 12):

            class Device:
                def __init__(self, error: BaseException) -> None:
                    self.error = error

                def __buffer__(self, flags: int) -> memoryview:
                    raise self.error

            errors = (OSError("the device is gone"), KeyboardInterrupt("now"), TypeError("of its own"))
            broken += [(Device(e), type(e), str(e)) for e in errors]
        for data, error, message in broken:
            for read in (cg.Snapshot.from_bytes, lambda data: rdf.parse(data, "turtle")):
                with self.subTest(type(data), error=error), self.assertRaisesRegex(error, message):
                    read(data)

    def test_bytes_like_inputs(self) -> None:
        g = sample().branch()
        # A length that every element size below divides.
        data = next(d for d in (g.commit("m" * i).to_bytes() for i in range(8)) if len(d) % 8 == 0)
        damaged = bytearray(data)
        damaged[len(data) // 2] ^= 1

        def views(raw: bytes) -> list[Buffer]:
            strided = memoryview(bytes(x for b in raw for x in (b, 0)))[::2]
            return [
                bytearray(raw),
                memoryview(raw),
                strided,
                memoryview(raw).cast("b"),
                memoryview(raw).cast("H"),
                memoryview(raw).cast("q"),
                array.array("b", raw),
                array.array("d", raw),
            ]

        for view in views(data):
            with self.subTest(kind=type(view).__name__, view=repr(view)[:40]):
                self.assertEqual(cg.Snapshot.from_bytes(view).to_bytes(), data)
        for view in views(bytes(damaged)):
            with self.subTest(kind=type(view).__name__, damaged=True), self.assertRaises(cg.SnapshotFormatError):
                cg.Snapshot.from_bytes(view)
        for other in (5, [1, 2], "text", None):
            with self.subTest(other=other), self.assertRaises(TypeError):
                cg.Snapshot.from_bytes(other)  # type: ignore[arg-type]

    def test_corruption_is_detected(self) -> None:
        tagged = sample().branch()
        tagged.set_node_attr("a", "tags", ["x", {"y": None}])
        tagged.set_edge_attr("a", "b", "w", 0.5)
        for snapshot in (sample(), tagged.commit()):
            self.check_corruption(snapshot.to_bytes())
        self.assertEqual(cg.SNAPSHOT_FORMAT_VERSION, 2)

    def check_corruption(self, data: bytes) -> None:
        for cut in (0, 1, 8, 12, len(data) // 2, len(data) - 1):
            with self.subTest(truncated=cut), self.assertRaises(cg.SnapshotFormatError):
                cg.Snapshot.from_bytes(data[:cut])
        for i in range(len(data)):
            for bit in (0, 7):
                flipped = bytearray(data)
                flipped[i] ^= 1 << bit
                with self.subTest(byte=i, bit=bit), self.assertRaises(cg.SnapshotFormatError):
                    cg.Snapshot.from_bytes(bytes(flipped))
        with self.assertRaises(cg.SnapshotFormatError):
            cg.Snapshot.from_bytes(data + b"\x00")


class Pickling(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)

    def test_pickle_round_trip_for_every_protocol(self) -> None:
        s = sample()
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            with self.subTest(protocol=protocol):
                t = pickle.loads(pickle.dumps(s, protocol=protocol))
                self.assertIsInstance(t, cg.Snapshot)
                self.assertEqual((t.nodes(), t.edges(), t.message), (s.nodes(), s.edges(), s.message))

    def indexes(self) -> list[Any]:
        """One index of every kind."""
        s, u = sample(), sample(directed=False)
        zoo = rdf.parse("<http://ex/a> <http://ex/p> <http://ex/b> .", "nt")
        shapes = shacl.Shapes("<http://ex/S> <http://www.w3.org/ns/shacl#targetNode> <http://ex/a> .", "nt")
        return [
            *(cg.sssp(s, "a"), cg.strong_components(s), cg.max_flow(s, "a", "b"), cg.dominators(s, "a")),
            *(cg.connectivity(u), cg.triangles(u), cg.core_numbers(u), cg.spanning_forest(u)),
            *(cg.pagerank_index(s), cg.local_index(s, lambda snapshot, node: len(node))),
            *(cg.datalog(s, "r(X) :- node(X)."), cg.standing_query(s, "MATCH (n) RETURN n")),
            sparql.standing_query(zoo, "SELECT * { ?s ?p ?o }"),
            *(ontology.reasoner(zoo), shacl.validator(zoo, shapes)),
        ]

    def feeds(self) -> list[tuple[Any, Any]]:
        """An empty change and one with entries of every index that lists changes as records."""
        empty = rdf.parse("", "nt")
        g = empty.branch()
        rdf.append_into(g, "<http://ex/a> <http://ex/p> <http://ex/b> .", "nt")
        later = g.commit()
        kind = "<http://ex/S> <http://www.w3.org/ns/shacl#nodeKind> <http://www.w3.org/ns/shacl#Literal> ."
        target = "<http://ex/S> <http://www.w3.org/ns/shacl#targetSubjectsOf> <http://ex/p> ."
        indexes: list[Any] = [
            cg.datalog(empty, "r(X) :- node(X)."),
            cg.standing_query(empty, "MATCH (n) RETURN n"),
            ontology.reasoner(empty),
            shacl.validator(empty, shacl.Shapes(f"{kind}\n{target}", "nt")),
            sparql.standing_query(empty, "SELECT * { ?s ?p ?o }"),
        ]
        return [(index.changes(index), index.changes(index.at(later))) for index in indexes]

    def objects(self) -> list[Any]:
        """An object of every class."""
        s, indexes, feeds = sample(), self.indexes(), self.feeds()
        reasoner, validator = indexes[-2:]
        left, right, edited = s.branch(), s.branch(), s.branch()
        left.set_node_attr("a", "x", [1, NAN])
        right.set_node_attr("a", "x", 2)
        with self.assertRaises(cg.MergeConflictError) as conflict:
            cg.merge(left.commit(), right.commit())
        repository = cg.Repository.init(self.directory / "repository.cgr")
        repository.publish("main", s, base=None)
        pushes: list[cg.Push] = []
        server = repository.serve(check=pushes.append)
        self.addCleanup(server.stop)
        clone = cg.Repository.init(self.directory / "clone.cgr")
        clone.publish("other", sample(), base=None)
        clone.push(cg.RemoteRepository(server.url), "other")
        executed = cg.execute(edited, "CREATE (n {id: 'new', x: $x}) RETURN n.x AS x", {"x": {"y": NAN}})
        owl = "@prefix : <http://ex/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . "
        a = rdf.parse(owl + ":X a owl:Class ; owl:disjointWith :Y . :Y a owl:Class .", "turtle")
        b = rdf.parse(owl + ":Z a owl:Class .", "turtle")
        x, y = (ontology.Correspondence(f"http://ex/{name}", "http://ex/Z", "=", 0.5) for name in "XY")
        repair = ontology.repair(a, b, [x, y])
        [removal] = repair.removed
        natives = [obj._native for obj in (*indexes[-4:], validator.shapes)]
        natives.append(natives[-1].graph)
        native_module: Any = importlib.import_module("chronograph._native")
        history = cg.query_history(s, "RETURN $x AS x", {"x": NAN})
        plan = cg.explain(s, "MATCH (n) RETURN n", run=True)
        derivation = cg.datalog_explain(s, "r(X) :- node(X).", run=True)
        lists = native_module._Lists.of_version(s)
        shortest = native_module._Shortest.of(lists, None, 0)
        undirected = native_module._Lists.of_version(sample(directed=False))
        return [
            *(s, cg.Graph(), cg.diff(s, edited.commit()), *indexes, validator.shapes),
            *(change for pair in feeds for change in pair),
            algorithms.linear_program([1, 1], [([2, 2], ">=", 3)], integers=[0, 1]),
            *(algorithms.linear_program([1]), algorithms.multicommodity_flow(s, [("a", "b")])),
            *(algorithms.LinearProgram([1, 2], [([1, 1], ">=", 3)]), algorithms.LinearProgramBasis("BL", "L")),
            *(repository, *repository.log(s.commit_id), repository.gc(dry_run=True), server, *pushes),
            *(repository.pack(), repository.verify(), repository.repair(s)),
            *(repository.transaction("main"), cg.RemoteRepository("http://127.0.0.1:1/", token="secret", timeout=5)),
            *(cg.CancellationToken(), cg.cancellation(timeout=1.5)),
            *(cg.pagerank(s), cg.label_propagation(s), cg.query(s, "RETURN $x AS x", {"x": NAN})),
            *(plan, plan.steps[0], derivation, derivation.rules[0]),
            *(executed, executed.counters),
            *(conflict.exception.conflicts[0], *([cg.to_arrow(s)] if pa is not None else [])),
            *(conflict.exception.conflicts[0].settle({"y": [NAN]}), history, *history.spans, cg.to_csr(s)),
            *(ontology.integrate(a, b, [x]), ontology.evaluate([x], [y]), ontology.generate_pair(classes=3), x),
            *(repair, removal, removal.conflicts[0], removal.conflicts[0].explanation[0]),
            *(feeds[2][1].added, ontology.Inconsistency("cax-dw", ("http://ex/a",)), ontology.rules()[0]),
            *(feeds[3][1].added[0], rdf.triples(reasoner.snapshot)[0], rdf.quads(reasoner.snapshot)[0]),
            *(rdf.term(rdf.triple_term("http://ex/a", "http://ex/p", '"x"@en')),),
            *(sparql.query(reasoner.snapshot, q) for q in ("SELECT * { ?s ?p ?o }", "CONSTRUCT WHERE { ?s ?p ?o }")),
            sparql.update(reasoner.snapshot.branch(), "DELETE WHERE { ?s ?p ?o }"),
            *(*natives, native_module._ArrowColumn("null", 0, 0, [None])),
            *(lists, lists.version_weights(), lists.no_attribute()),
            *(shortest, shortest.paths(0), native_module._SimplePaths(lists, 0, [1])),
            *(native_module._CheapestPaths(lists, None, 0, 1), native_module._Cliques.of(undirected)),
            *(native_module._Cycles(lists), native_module._TopologicalSorts(lists)),
            *(c("detail", [NAN, {"x": NAN}]) for c in classes() if issubclass(c, BaseException)),
        ]

    def unpicklable(self) -> set[type]:
        """The classes whose objects nothing can make again."""
        return {type(index) for index in self.indexes()} | {
            *(cg.Graph, cg.DatalogChanges, cg.CommitInfo, cg.Push, cg.RepositoryServer, cg.Transaction),
            *(cg.GcReport, cg.PackReport, cg.VerifyReport, cg.RepairReport),
            *(cg.CancellationToken, cg.cancellation),
            *(algorithms.LinearProgram, shacl.Shapes),
            *(c for c in classes() if c.__module__ == "chronograph._native"),
        }

    def test_every_class_pickles_with_every_protocol_or_with_none(self) -> None:
        """``dumps`` is the last chance to say that an object cannot be loaded again."""
        objects, refused = self.objects(), self.unpicklable()
        self.assertEqual({type(obj) for obj in objects}, classes() - ({cg.ArrowTables} if pa is None else set()))
        for obj in objects:
            name = type(obj).__name__
            for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
                with self.subTest(kind=name, protocol=protocol):
                    if type(obj) in refused:
                        # The error names the class that the user knows, not a native object inside.
                        message = rf"^cannot pickle '(chronograph\.(\w+\.)?)?{name}' object$"
                        with self.assertRaisesRegex(TypeError, message):
                            pickle.dumps([obj], protocol)
                    else:
                        [back] = pickle.loads(pickle.dumps([obj], protocol))
                        self.assertEqual(content(back), content(obj))

    def test_a_pickle_keeps_what_its_objects_share(self) -> None:
        """What a result or an error has in common with others is one object afterwards, too, as for every other
        class, and has the bits of its floats."""
        g = cg.Graph().commit()
        plain: Any = {"x": [1, {"y": [2.5]}], "y": {"z": [0.5]}}
        bits: Any = {"x": [NAN, {"y": [NAN]}], "y": {"z": [1, NAN]}}
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            for params in (plain, bits):
                for result in (
                    cg.query(g, "RETURN $x, $y, $x[0]", params),
                    cg.execute(g.branch(), "RETURN $x, $y, $x[0]", params),
                    cg.InvalidValueError("no", ((params["x"], params["y"], params["x"][0]),)),
                    cg.Conflict(
                        "attribute", node="a", key="k", base=params["x"], ours=params["y"], theirs=params["x"][0]
                    ),
                ):

                    def values(result: Any) -> list[Any]:
                        if isinstance(result, cg.Conflict):
                            return [result.base, result.ours, result.theirs]
                        return list((result.args[1] if isinstance(result, Exception) else result.rows)[0])

                    inside = values(result)
                    for shared in (
                        [result, *inside[:2]],
                        [*inside[:2], result],
                        [inside[0][1], result, inside[1]["z"]],
                    ):
                        with self.subTest(protocol=protocol, kind=type(result).__name__, nan=params is bits):
                            data = pickle.dumps(shared, protocol)
                            self.assertEqual(data.isascii(), protocol == 0)
                            loaded = pickle.loads(data)
                            self.assertEqual(content(loaded), content(shared))
                            x, y, _ = values(next(obj for obj in loaded if isinstance(obj, type(result))))
                            for part in loaded:
                                if isinstance(part, (list, dict)):
                                    self.assertEqual(sum(part is other for other in (x, y, x[1], y["z"])), 1)
                    if protocol == 0 and params is plain:  # nothing is made anew without need
                        parts = result.__reduce_ex__(0)
                        assert isinstance(parts, tuple)
                        self.assertIs(
                            parts[1] if isinstance(result, Exception) else parts[2],
                            getattr(result, "args", None) or result.__dict__,
                        )
            # Tuples and lists around each other, and an error that its own arguments contain.
            inner: list[Any] = [NAN]
            pair = (inner, NAN)
            inner += [pair, {"pair": pair, "inner": inner}]
            error = cg.InvalidValueError("no", pair)
            [back, outer] = pickle.loads(pickle.dumps([error, inner], protocol))
            again = back.args[1]
            self.assertIs(again[0], outer)
            self.assertIs(outer[1], again)
            self.assertIs(outer[2]["pair"], again)
            self.assertIs(outer[2]["inner"], outer)
            self.assertEqual(content([outer[0], again[1]]), content([NAN, NAN]))
            around: list[Any] = [NAN]
            error = cg.InvalidValueError("no", around)
            around += [error, NAN]
            back = pickle.loads(pickle.dumps(error, protocol))
            self.assertIs(back.args[1][1], back)
            self.assertEqual(content(back.args[1][::2]), content([NAN, NAN]))

    def test_every_class_can_be_copied_unless_it_is_a_handle(self) -> None:
        """An immutable object is its own copy, and other data has equal ones, also in a container."""

        def contained(obj: Any) -> Any:
            return copy.deepcopy({"scenario": [obj]})["scenario"][0]

        copiers: list[Callable[[Any], Any]] = [copy.copy, copy.deepcopy, contained]
        handles = {cg.Graph, cg.RepositoryServer, cg.Transaction, cg.CancellationToken, cg.cancellation}
        immutable = {
            *(cg.Snapshot, cg.Diff, algorithms.LinearProgramBasis),
            *(algorithms.LinearProgramResult, algorithms.MulticommodityFlowResult),
        }
        themselves = self.unpicklable() - handles - {algorithms.LinearProgram} | immutable
        for obj in self.objects():
            name = type(obj).__name__
            if name.startswith("_"):  # a part of a wrapper, which does not copy it
                continue
            for copier in copiers:
                with self.subTest(kind=name, copier=copier.__name__):
                    if type(obj) in handles:
                        self.assertRaises(TypeError, copier, obj)
                    elif type(obj) in themselves:
                        self.assertIs(copier(obj), obj)
                    else:
                        copied = copier(obj)
                        self.assertEqual(content(copied), content(obj))
                        if type(obj) is algorithms.LinearProgram:
                            copied.set_rhs(0, 4)  # the program itself does not change
                            self.assertNotEqual(content(copied), content(obj))

    def test_a_history_of_changes_can_be_copied(self) -> None:
        """The five kinds of records of what changed between two versions are interchangeable."""
        history = {type(new): [empty, new] for empty, new in self.feeds()}
        self.assertEqual(len(history), 5)
        for name, (empty, new) in history.items():
            with self.subTest(name):
                self.assertNotEqual(empty, new)
        for copied in (copy.copy(history), copy.deepcopy(history)):
            self.assertEqual(copied, history)
        facts = {"r": [("http://ex/a",), ("http://ex/b",)]}
        change, twin = history[cg.DatalogChanges][1], copy.deepcopy(history)[cg.DatalogChanges][1]
        twin.added["r"].append(("http://ex/c",))
        twin.removed.clear()
        for record in (change, twin):
            self.assertEqual((record.added, record.removed), (facts, {"r": []}))

    def test_an_index_of_any_mode_and_policy_is_its_own_copy(self) -> None:
        built = self.indexes()
        # Every exported class that follows versions is an index.
        exported = {getattr(m, name) for m in (cg, ontology, shacl, sparql) for name in m.__all__}
        self.assertEqual({type(i) for i in built}, {c for c in exported if inspect.isclass(c) and hasattr(c, "at")})
        moved = [i.at(i.snapshot.branch().commit("next")) for i in built]
        dynamic = [i.with_policy("dynamic") for i in moved if hasattr(i, "with_policy")]
        for obj in [*built, *moved, *dynamic]:
            with self.subTest(kind=type(obj).__name__, mode=getattr(obj, "mode", None)):
                self.assertIs(copy.copy(obj), obj)
                self.assertIs(copy.deepcopy(obj), obj)


class Files(unittest.TestCase):
    def test_save_and_load(self) -> None:
        s = sample()
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "graph.chrono"
            cg.save(s, path)
            self.assertEqual(path.read_bytes(), s.to_bytes())
            t = cg.load(str(path))
            self.assertEqual(t.edges(), s.edges())
            g = t.branch()
            g.remove_node("isolated")
            cg.save(g.commit("next"), path)
            self.assertEqual(cg.load(path).message, "next")
            self.assertEqual(sorted(os.listdir(tmp)), ["graph.chrono"])

    def test_failed_save_leaves_the_old_file_and_no_temporary(self) -> None:
        s = sample()
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "graph.chrono"
            cg.save(s, path)
            before = path.read_bytes()

            class Exploding(Exception):
                pass

            real_replace = os.replace

            def boom(src: object, dst: object) -> None:
                raise Exploding

            os.replace = boom  # type: ignore[assignment]
            try:
                with self.assertRaises(Exploding):
                    cg.save(cg.Graph().commit("other"), path)
            finally:
                os.replace = real_replace
            self.assertEqual(path.read_bytes(), before)
            self.assertEqual(sorted(os.listdir(tmp)), ["graph.chrono"])

    def test_threads_save_and_load_the_same_file(self) -> None:
        versions = [cg.Graph().commit(str(i)) for i in range(2)]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "graph.chrono"
            cg.save(versions[0], path)
            done = threading.Event()

            def write(s: cg.Snapshot) -> None:
                for _ in range(100):
                    cg.save(s, path)

            def read() -> int:
                loads = 0
                while not done.is_set() or not loads:
                    self.assertIn(cg.load(path).message, ("0", "1"))
                    loads += 1
                return loads

            with ThreadPoolExecutor(5) as pool:
                readers = [pool.submit(read) for _ in range(3)]
                writers = [pool.submit(write, s) for s in versions]
                try:
                    for writer in writers:
                        writer.result()
                finally:
                    done.set()
                for reader in readers:
                    self.assertGreater(reader.result(), 0)
            self.assertEqual(os.listdir(tmp), ["graph.chrono"])

    def test_save_and_load_wait_while_a_file_is_in_use(self) -> None:
        # As on Windows, where no file is replaced while it is open, or opened while it is replaced.
        s = sample()
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "graph.chrono"
            cg.save(s, path)
            free, denied = threading.Event(), threading.Semaphore(0)

            def when_free(use: Callable[..., Any]) -> Callable[..., Any]:
                def run(*args: Any) -> Any:
                    if free.is_set():
                        return use(*args)
                    denied.release()
                    raise PermissionError(13, "in use", str(path))

                return run

            calls: list[Callable[[], Any]] = [lambda: cg.save(s, path), lambda: cg.load(path)]
            with (
                mock.patch.object(_interop, "_BUSY", (PermissionError,)),
                mock.patch.object(os, "replace", when_free(os.replace)),
                mock.patch.object(Path, "read_bytes", when_free(Path.read_bytes)),
                ThreadPoolExecutor(1) as pool,
            ):
                for call in calls:
                    free.clear()
                    waiting = pool.submit(call)
                    try:
                        for _ in range(3):
                            self.assertTrue(denied.acquire(timeout=60))
                        self.assertFalse(waiting.done())
                    finally:
                        free.set()
                    waiting.result()

                # Nobody is waited for where the right is missing for good, and for nobody for ever.
                free.clear()
                with mock.patch.object(_interop, "_PATIENCE", 3600.0):
                    with self.assertRaises(PermissionError):
                        cg.save(s, Path(tmp) / "new")
                    with self.assertRaises(PermissionError):
                        cg.save(s, tmp)
                    path.chmod(0o444)
                    try:
                        for call in calls:
                            with self.assertRaises(PermissionError):
                                call()
                    finally:
                        path.chmod(0o644)
                    with self.assertRaises(cg.ComputationCancelledError), cg.cancellation(timeout=0.05):
                        cg.load(path)
                with mock.patch.object(_interop, "_PATIENCE", 0.05):
                    for call in calls:
                        with self.assertRaises(PermissionError):
                            call()
            self.assertEqual(os.listdir(tmp), ["graph.chrono"])

    def test_only_a_snapshot_can_replace_a_file(self) -> None:
        class Duck:
            def to_bytes(self) -> bytes:
                return b"quack"

        s = sample()
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "graph.chrono"
            cg.save(s, path)
            for wrong in (0, 3, 255, True, False, 2.5, "a", b"data", None, Duck(), cg.sssp(s, "a"), cg.Graph()):
                for target in (path, Path(tmp) / "new"):
                    with self.subTest(wrong=wrong), self.assertRaises(TypeError) as caught:
                        cg.save(wrong, target)  # type: ignore[arg-type]
                    self.assertIn(f"must be a Snapshot, not {type(wrong).__name__}", str(caught.exception))
                    self.assertEqual("commit()" in str(caught.exception), isinstance(wrong, cg.Graph))
            self.assertEqual(os.listdir(tmp), ["graph.chrono"])
            self.assertEqual(path.read_bytes(), s.to_bytes())
            self.assertEqual(cg.load(path).edges(), s.edges())

    def test_load_rejects_other_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "notes.txt"
            path.write_text("hello", encoding="utf-8")
            with self.assertRaises(cg.SnapshotFormatError):
                cg.load(path)
            with self.assertRaises(FileNotFoundError):
                cg.load(Path(tmp) / "missing")


if __name__ == "__main__":
    unittest.main()
