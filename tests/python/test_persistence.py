"""Black-box tests of snapshot serialization, pickling, copying and files (installed package)."""

from __future__ import annotations

import array
import copy
import os
import pickle
import tempfile
import unittest
from pathlib import Path
from typing import TYPE_CHECKING

import chronograph as cg

if TYPE_CHECKING:
    from typing_extensions import Buffer


def sample(directed: bool = True) -> cg.Snapshot:
    g = cg.Graph(directed=directed)
    g.add_nodes(["東京", "b", "a", "isolated"])
    g.add_edges([("a", "b", 2**64 - 1), ("b", "東京", 0), ("a", "a", 7)])
    return g.commit("snapshot ✓")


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
    def test_pickle_round_trip_for_every_protocol(self) -> None:
        s = sample()
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            with self.subTest(protocol=protocol):
                t = pickle.loads(pickle.dumps(s, protocol=protocol))
                self.assertIsInstance(t, cg.Snapshot)
                self.assertEqual((t.nodes(), t.edges(), t.message), (s.nodes(), s.edges(), s.message))

    def test_immutable_objects_copy_to_themselves(self) -> None:
        s = sample(directed=False)
        objects: list[object] = [s, cg.sssp(s, "a"), cg.connectivity(s), cg.diff(s, s)]
        objects += [cg.strong_components(sample()), cg.triangles(s), cg.core_numbers(s), cg.max_flow(s, "a", "b")]
        objects += [cg.pagerank_index(s), cg.local_index(s, lambda snapshot, node: len(node))]
        for obj in objects:
            with self.subTest(kind=type(obj).__name__):
                self.assertIs(copy.copy(obj), obj)
                self.assertIs(copy.deepcopy(obj), obj)
                self.assertIs(copy.deepcopy([obj])[0], obj)

    def test_indexes_and_graphs_do_not_pickle(self) -> None:
        s = sample()
        for obj in (cg.Graph(), cg.sssp(s, "a")):
            with self.subTest(kind=type(obj).__name__), self.assertRaises(TypeError):
                pickle.dumps(obj)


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
