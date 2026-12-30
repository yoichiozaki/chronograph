"""Arrow tables and data frames in and out (``chronograph.from_arrow`` and ``chronograph.to_arrow``).

The oracle of the import is a graph that is filled row by row with the Python values the tables were
made of; for the export, it is what PyArrow reads from the tables. The tests that need PyArrow,
Polars or pandas are skipped when the package is not installed, unless ``CHRONOGRAPH_REQUIRE_ARROW=1``
(set by ``scripts/verify.py`` where ``requirements-test.txt`` installs them) turns the absence into a
failure.
"""

from __future__ import annotations

import collections
import contextlib
import datetime
import decimal
import enum
import importlib.util
import itertools
import math
import os
import random
import re
import struct
import types
import unittest
import warnings
from collections.abc import Iterable, Iterator, Sequence
from typing import Any, NamedTuple
from unittest import mock

import chronograph as cg
from _modules import replaced_modules
from chronograph import _arrow, _interop, _native

try:
    import pyarrow as pa
except ImportError:  # pragma: no cover - depends on the environment
    pa = None

REQUIRE_ARROW = os.environ.get("CHRONOGRAPH_REQUIRE_ARROW") == "1"

needs_pyarrow = unittest.skipUnless(pa is not None or REQUIRE_ARROW, "pyarrow is not installed")


def has(package: str) -> bool:
    return importlib.util.find_spec(package) is not None


class ArrowCase(unittest.TestCase):
    def setUp(self) -> None:
        if pa is None:
            self.fail("pyarrow is required (CHRONOGRAPH_REQUIRE_ARROW=1) but not installed")


class Stream:
    """The least that an object needs to be read: the method of the Arrow C stream interface, which
    can be called once, as for a generator or the cursor of a database."""

    def __init__(self, table: Any) -> None:
        self.table = table

    def __arrow_c_stream__(self, requested_schema: object | None = None) -> object:
        table, self.table = self.table, None
        return table.__arrow_c_stream__(requested_schema)


# --- random tables --------------------------------------------------------------------------------

INTEGERS = [f"{sign}int{bits}" for sign in ("", "u") for bits in (8, 16, 32, 64)]
STRINGS = ["string", "large_string", "string_view"]
TEXTS = ["", "x", "y", "日本", "with a longer text that no view holds inline", "\0", "é" * 7]
#: Names of fields; two of them are the same up to a NUL.
FIELDS = ["a", "b", "é", "", "a\0c"]
#: A quiet NaN with a payload, as a double and as the narrower types hold it.
NAN = struct.unpack("<d", struct.pack("<Q", 0x7FF8_0000_0000_0000 | 1 << 48))[0]


def number(rng: random.Random, name: str) -> Any:
    """A number that the type ``name`` holds exactly, extreme ones among them."""
    if "int" in name:
        bits, signed = int(name.lstrip("uint")), name[0] != "u"
        low, high = (-(2 ** (bits - 1)), 2 ** (bits - 1) - 1) if signed else (0, 2**bits - 1)
        # No attribute holds more than 63 bits.
        return min(rng.choice([low, high, rng.randint(low, high), rng.randint(0, 9)]), 2**63 - 1)
    code = {"float16": "e", "float32": "f", "float64": "d"}[name]
    size = struct.calcsize(code)
    value = struct.unpack(f"<{code}", rng.randbytes(size))[0]
    # A random NaN could be a signaling one, which Python need not keep.
    return rng.choice([0.0, -0.0, math.inf, -math.inf, 0.5, -2.0, NAN if math.isnan(value) else value])


def encoded(rng: random.Random, type_: Any) -> Any:
    """The type, or that of a dictionary with such values, or of one with such dictionaries, ..."""
    while rng.random() < 0.3:
        type_ = pa.dictionary(getattr(pa, rng.choice(INTEGERS))(), type_)
    return type_


def random_type(rng: random.Random, depth: int = 0) -> Any:
    """An Arrow type that attributes can hold."""
    scalar = rng.choice(["bool_", "null", *INTEGERS, "float16", "float32", "float64", *STRINGS, *STRINGS])
    if depth >= 3 or rng.random() < 0.55:
        return getattr(pa, scalar)()
    kind = rng.choice(["list", "large", "fixed", "view", "large view", "struct", "map", "dictionary", "dictionary"])
    if kind == "dictionary":  # of values of any type, often of another dictionary
        values = random_type(rng, depth + 1)
        if rng.random() < 0.3:
            values = pa.dictionary(getattr(pa, rng.choice(INTEGERS))(), values)
        return pa.dictionary(getattr(pa, rng.choice(INTEGERS))(), values)
    if kind == "struct":
        return pa.struct([(name, random_type(rng, depth + 1)) for name in rng.sample(FIELDS, rng.randrange(4))])
    size = rng.randrange(4)
    if kind == "fixed" and size == 0:  # PyArrow makes these only of items that it converts itself
        return pa.list_(getattr(pa, scalar)(), size)
    item = random_type(rng, depth + 1)
    if kind == "map":
        return pa.map_(encoded(rng, getattr(pa, rng.choice(STRINGS))()), item)
    if kind == "fixed":
        return pa.list_(item, size)
    makers = {"list": pa.list_, "large": pa.large_list, "view": pa.list_view, "large view": pa.large_list_view}
    return makers[kind](item)


def cell(rng: random.Random, type_: Any) -> tuple[Any, Any]:
    """A random value of the type as PyArrow takes it, and as attributes hold it (``None``: no value)."""
    types = pa.types
    if types.is_null(type_) or rng.random() < 0.2:
        return None, None
    if types.is_dictionary(type_):
        return cell(rng, type_.value_type)
    if types.is_boolean(type_):
        value: Any = rng.random() < 0.5
    elif types.is_string(type_) or types.is_large_string(type_) or types.is_string_view(type_):
        value = rng.choice(TEXTS)
    elif types.is_struct(type_):
        fields = {field.name: cell(rng, field.type) for field in type_}
        raw = {name: x for name, (x, _) in fields.items()}
        return raw, {name: x for name, (_, x) in fields.items() if x is not None}
    elif types.is_map(type_):
        entries = [(key, *cell(rng, type_.item_type)) for key in rng.sample(TEXTS, rng.randrange(4))]
        return [(key, x) for key, x, _ in entries], {key: x for key, _, x in entries}
    elif types.is_nested(type_):
        size = type_.list_size if types.is_fixed_size_list(type_) else rng.randrange(4)
        items = [cell(rng, type_.value_type) for _ in range(size)]
        return [x for x, _ in items], [x for _, x in items]
    else:
        value = number(
            rng, {"halffloat": "float16", "float": "float32", "double": "float64"}.get(str(type_), str(type_))
        )
    return value, value


class Maker:
    """Makes the Arrow arrays of a column from Python values, of all types that attributes can hold.
    PyArrow itself makes only dictionaries of plain values, so this puts arrays together from parts."""

    def __init__(self, rng: random.Random) -> None:
        self.rng = rng
        #: Equal lists of indices are one array. So dictionaries can differ in their values alone, which
        #: ``buffers()`` of an array that contains them does not show.
        self.indices: dict[tuple[str, tuple[int | None, ...]], Any] = {}
        #: Whether a row without a value has the index of the null in its dictionary, or none.
        self.null = rng.choice([True, None])

    def array(self, values: Sequence[Any], type_: Any) -> Any:
        """An array of ``values``, which are as :func:`cell` gives them to PyArrow."""
        types = pa.types
        if types.is_dictionary(type_):
            return self.dictionary(values, type_)
        if not types.is_nested(type_) or self.rng.random() < 0.3:
            with contextlib.suppress(pa.ArrowNotImplementedError):
                return pa.array(values, type_)
        items: list[Any]
        mask = pa.array([v is None for v in values], pa.bool_())
        if types.is_struct(type_) and type_.num_fields > 0:
            columns = [([None if v is None else v[field.name] for v in values], field.type) for field in type_]
            return pa.StructArray.from_arrays([self.array(*c) for c in columns], fields=list(type_), mask=mask)
        if types.is_struct(type_) or getattr(type_, "list_size", None) == 0:
            return pa.array(values, type_)
        if types.is_fixed_size_list(type_):
            items = [x for v in values for x in (v if v is not None else [None] * type_.list_size)]
            return pa.FixedSizeListArray.from_arrays(self.array(items, type_.value_type), type=type_, mask=mask)
        items = [x for v in values if v is not None for x in v]
        sizes = [0 if v is None else len(v) for v in values]
        large = types.is_large_list(type_) or types.is_large_list_view(type_)
        offsets = pa.array([0, *itertools.accumulate(sizes)], pa.int64() if large else pa.int32())
        if types.is_map(type_):
            keys, items = self.array([k for k, _ in items], type_.key_type), [x for _, x in items]
            return pa.MapArray.from_arrays(offsets, keys, self.array(items, type_.item_type), type=type_, mask=mask)
        parts = [offsets]
        if types.is_list_view(type_) or types.is_large_list_view(type_):
            parts = [offsets[:-1], pa.array(sizes, offsets.type)]
        makers = [pa.ListArray, pa.LargeListArray, pa.ListViewArray, pa.LargeListViewArray]
        maker = makers[2 * (len(parts) - 1) + large]
        return maker.from_arrays(*parts, self.array(items, type_.value_type), type=type_, mask=mask)

    def dictionary(self, values: Sequence[Any], type_: Any) -> Any:
        """An array with a dictionary that has every value once, in the order of the rows, then a null and
        the first value again, and that perhaps begins behind other entries."""
        entries = {repr(v): v for v in values if v is not None}
        position = {text: i for i, text in enumerate(entries)}
        null = self.null and len(entries)
        at = tuple(null if v is None else position[repr(v)] for v in values)
        key = (str(type_.index_type), at)
        if key not in self.indices:
            self.indices[key] = pa.array(at, type_.index_type)
        first, skipped = next(iter(entries.values()), None), self.rng.choice([0, 0, 2])
        listed = self.array([*[first] * skipped, *entries.values(), None, first], type_.value_type)
        return pa.DictionaryArray.from_arrays(self.indices[key], listed.slice(skipped))


def chunked(rng: random.Random, type_: Any, values: Sequence[Any]) -> Any:
    """A column in chunks of random sizes, each a slice of an array with other rows around it: one
    array for all chunks, which then share their dictionaries, or another one for each."""
    maker = Maker(rng)
    chunks: list[Any] = []

    def array(values: Sequence[Any]) -> Any:
        before, after = ([cell(rng, type_)[0] for _ in range(rng.randrange(12))] for _ in range(2))
        return maker.array([*before, *values, *after], type_).slice(len(before), len(values))

    whole = array(values) if rng.random() < 0.3 else None
    at = 0
    while at < len(values) or not chunks:
        n = rng.randint(0, len(values) - at)
        chunks.append(array(values[at : at + n]) if whole is None else whole.slice(at, n))
        at += n
    return pa.chunked_array(chunks, type_)


def handed_over(rng: random.Random, table: Any) -> Any:
    """``table``, a reader or the structs of it, or an object of which only the stream is known."""
    ways = [table, table.to_reader(), table.to_struct_array()]
    if "\0" not in str(table.schema):  # where a stream between libraries ends the names
        ways.append(Stream(table))
    return rng.choice(ways)


class Row(NamedTuple):
    u: Any
    v: Any
    weight: Any
    key: Any
    attrs: dict[str, Any]


class Fault(Exception):
    """The first row that a graph cannot take, and the class of the error."""


def row_by_row(
    rows: Iterable[Row], nodes: Iterable[tuple[Any, dict[str, Any]]], directed: bool, multigraph: bool
) -> cg.Snapshot:
    """What an import must give: the graph after adding every row by itself, with weight 7 where a row
    has none, or a :class:`Fault` for the first that cannot be added."""
    graph = cg.Graph(directed=directed, multigraph=multigraph)
    for i, (n, attrs) in enumerate(nodes):
        try:
            if not n:
                raise cg.InvalidNodeIdError("")
            graph.add_node(n, attrs)
        except cg.ChronographError as exc:
            raise Fault("nodes", i, type(exc)) from None
    for i, row in enumerate(rows):
        try:
            if not row.u or not row.v:
                raise cg.InvalidNodeIdError("")
            for n in (row.u, row.v):
                if not graph.has_node(n):
                    graph.add_node(n)
            weight = 7 if row.weight is None else row.weight
            if multigraph:
                graph.add_parallel_edge(row.u, row.v, weight, row.attrs, key=row.key)
            else:
                graph.add_edge(row.u, row.v, weight, row.attrs)
        except cg.ChronographError as exc:
            raise Fault("edges", i, type(exc)) from None
    return graph.commit()


@needs_pyarrow
class RandomTables(ArrowCase):
    def test_any_table_gives_the_graph_of_its_rows(self) -> None:
        for seed in range(400):
            rng = random.Random(seed)
            directed, multigraph = rng.random() < 0.5, rng.random() < 0.4
            faulty = rng.random() < 0.4
            edges, nodes, rows, node_rows = self.tables(rng, directed, multigraph, faulty)
            chunk = rng.choice([1, 2, 3, 7, 1_000_000])
            with self.subTest(seed=seed), mock.patch.object(_interop, "_CHUNK", chunk):
                try:
                    expected = row_by_row(rows, node_rows, directed, multigraph)
                except Fault as fault:
                    title, row, kind = fault.args
                    kind = {
                        cg.EdgeExistsError: cg.DuplicateEdgeError,
                        cg.NodeExistsError: cg.DuplicateNodeError,
                    }.get(kind, kind)
                    with self.assertRaisesRegex(kind, rf"^row {row} of the {title}\b"):
                        cg.from_arrow(edges, nodes, directed=directed, multigraph=multigraph, default_weight=7)
                    continue
                found = cg.from_arrow(
                    handed_over(rng, edges), nodes, directed=directed, multigraph=multigraph, default_weight=7
                )
                self.assertEqual(found.content_digest(), expected.content_digest())
                self.assertEqual((found.directed, found.multigraph), (directed, multigraph))

    def test_batches_that_differ_only_in_the_values_of_a_dictionary(self) -> None:
        # The rows of every batch repeat its values in the same order. So where these differ from each
        # other, the indices are the same buffer in every batch, also those of a dictionary in a dictionary.
        for seed in range(200):
            rng = random.Random(seed)
            type_ = pa.dictionary(pa.int8(), random_type(rng, 1))
            if rng.random() < 0.5:
                type_ = pa.dictionary(pa.uint8(), type_)
            if rng.random() < 0.3:
                type_ = rng.choice([pa.list_(type_), pa.struct([("a", type_)])])
            maker, pattern = Maker(rng), [rng.randrange(3) for _ in range(4)]
            chunks, raw, expected = [], [], []
            for _ in range(4):
                cells = [cell(rng, type_) for _ in range(3)]
                chunks.append(maker.array([cells[i][0] for i in pattern], type_))
                raw += [cells[i][0] for i in pattern]
                expected += [cells[i][1] for i in pattern]
            column = pa.chunked_array(chunks, type_)
            with self.subTest(seed=seed, type=str(type_)):
                self.assertEqual(typed(column.to_pylist()), typed(raw))
                nodes = pa.table({"id": [f"{i:02}" for i in range(len(raw))], "x": column})
                s = cg.from_arrow(pa.table({"source": pa.nulls(0), "target": pa.nulls(0)}), nodes)
                self.assertEqual(typed([attrs.get("x") for _, attrs in s.nodes(data=True)]), typed(expected))

    def tables(
        self, rng: random.Random, directed: bool, multigraph: bool, faulty: bool
    ) -> tuple[Any, Any, list[Row], list[tuple[Any, dict[str, Any]]]]:
        """Random tables and their rows; if ``faulty``, some rows may repeat others or have bad cells."""
        ids = ["a", "b", "c", "日本", "a longer name that no view holds inline"]
        pairs = [(u, v) for u in ids for v in ids if directed or u <= v]
        ends = rng.sample(pairs, rng.randrange(len(pairs)))
        if multigraph or faulty:
            ends += rng.choices(pairs, k=rng.randrange(6))
        if not directed:
            ends = [(v, u) if rng.random() < 0.5 else (u, v) for u, v in ends]
        weight_type = getattr(pa, rng.choice([*INTEGERS, "null"]))()
        names = rng.sample(["k", "l", "source_", "ü", "weight\0", "k\0l"], rng.randrange(4))
        types = {name: random_type(rng) for name in names}
        if not multigraph and rng.random() < 0.3:
            types["key"] = random_type(rng)
        rows: list[Row] = []
        cells: list[dict[str, Any]] = []
        u: Any
        v: Any
        for u, v in ends:
            weight: Any = None
            if rng.random() < 0.8 and not pa.types.is_null(weight_type):
                weight = number(rng, str(weight_type))
                weight = weight if faulty else max(weight, 0)
            if faulty and rng.random() < 0.1:
                u, v = rng.choice([None, "", u]), rng.choice([None, "", v])
            key = rng.choice([None, None, "", "0", f"k{len(rows)}"])
            made = {name: cell(rng, t) for name, t in types.items()}
            cells.append({name: raw for name, (raw, _) in made.items()})
            rows.append(Row(u, v, weight, key, {name: x for name, (_, x) in made.items() if x is not None}))

        def ids_of(values: list[Any]) -> Any:
            return chunked(rng, encoded(rng, getattr(pa, rng.choice(STRINGS))()), values)

        columns = {"source": ids_of([r.u for r in rows]), "target": ids_of([r.v for r in rows])}
        if not pa.types.is_null(weight_type) or rng.random() < 0.5:
            columns["weight"] = chunked(rng, encoded(rng, weight_type), [r.weight for r in rows])
        if multigraph:
            columns["key"] = ids_of([r.key for r in rows])
        for name, type_ in types.items():
            columns[name] = chunked(rng, type_, [c[name] for c in cells])
        shuffled = rng.sample(list(columns), len(columns))
        edges = pa.table({name: columns[name] for name in shuffled})
        if rng.random() < 0.4:
            return edges, None, rows, []
        listed: list[Any] = rng.sample([*ids, "z", "y"], rng.randrange(6))
        if faulty and listed and rng.random() < 0.3:
            listed.insert(rng.randrange(len(listed)), rng.choice([None, "", listed[0]]))
        types = {name: random_type(rng) for name in rng.sample(["k", "source", "ü"], rng.randrange(3))}
        node_cells = [{name: cell(rng, t) for name, t in types.items()} for _ in listed]
        node_rows = [
            (n, {name: x for name, (_, x) in made.items() if x is not None})
            for n, made in zip(listed, node_cells, strict=True)
        ]
        node_columns = {name: chunked(rng, t, [made[name][0] for made in node_cells]) for name, t in types.items()}
        return edges, pa.table({**node_columns, "id": ids_of(listed)}), rows, node_rows


def typed(value: Any) -> Any:
    """``value`` in a form that tells 1, 1.0 and True, as well as 0.0 and -0.0, apart."""
    if isinstance(value, dict):
        return {key: typed(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [typed(item) for item in value]
    return type(value).__name__, repr(value)


#: The ends of the edges of a triangle.
ENDS = {"source": ["a", "b", "a"], "target": ["b", "c", "c"]}


@needs_pyarrow
class Import(ArrowCase):
    def attributes(self, column: Any) -> list[Any]:
        """The attribute that a column with three rows gives the edges, in the order of its rows."""
        s = cg.from_arrow(pa.table({**ENDS, "x": column}))
        attrs = {(u, v): a for u, v, _, a in s.edges(data=True)}
        return [attrs[ends].get("x", "not set") for ends in zip(ENDS["source"], ENDS["target"], strict=True)]

    @unittest.skipUnless(has("duckdb") or REQUIRE_ARROW, "duckdb is not installed")
    def test_duckdb_relations_on_one_connection(self) -> None:
        duckdb = importlib.import_module("duckdb")
        with duckdb.connect() as connection:
            edges = connection.sql("SELECT 'a' AS source, 'b' AS target, 3 AS weight")
            nodes = connection.sql("SELECT 'c' AS id, 2 AS size")
            s = cg.from_arrow(edges, nodes)
        self.assertEqual(s.nodes(data=True), [("a", {}), ("b", {}), ("c", {"size": 2})])
        self.assertEqual(s.edges(data=True), [("a", "b", 3, {})])

    def test_an_import_that_cannot_run_reads_nothing(self) -> None:
        """A stream can be read once."""
        edges = pa.table({"source": ["a", "b"], "target": ["b", "c"]}).to_reader(max_chunksize=1)
        nodes = pa.table({"id": ["a", "b", "c"]}).to_reader(max_chunksize=1)
        with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
            cg.from_arrow(edges, nodes)
        self.assertEqual((edges.read_all().num_rows, nodes.read_all().num_rows), (2, 3))

    def test_types_and_the_values_they_give(self) -> None:
        none = "not set"
        cases: list[tuple[Any, list[Any], list[Any]]] = [
            (pa.null(), [None, None, None], [none, none, none]),
            (pa.bool_(), [True, None, False], [True, none, False]),
            (pa.int8(), [-128, None, 127], [-128, none, 127]),
            (pa.int64(), [-(2**63), None, 2**63 - 1], [-(2**63), none, 2**63 - 1]),
            (pa.uint8(), [0, None, 255], [0, none, 255]),
            (pa.uint64(), [0, None, 2**63 - 1], [0, none, 2**63 - 1]),
            (pa.float16(), [0.5, None, 65504.0], [0.5, none, 65504.0]),
            (pa.float32(), [0.1, None, -0.0], [0.10000000149011612, none, -0.0]),
            (pa.float64(), [0.1, None, 1.0], [0.1, none, 1.0]),
            (pa.string(), ["", None, "日本"], ["", none, "日本"]),
            (pa.large_string(), ["x", None, "y"], ["x", none, "y"]),
            (pa.string_view(), ["x", None, "y" * 13], ["x", none, "y" * 13]),
            (pa.dictionary(pa.int8(), pa.string()), ["x", None, "x"], ["x", none, "x"]),
            (pa.dictionary(pa.uint32(), pa.float64()), [1.0, None, 0.5], [1.0, none, 0.5]),
            (pa.list_(pa.int32()), [[1, None], None, []], [[1, None], none, []]),
            (pa.large_list(pa.string()), [["x"], None, []], [["x"], none, []]),
            (pa.list_(pa.bool_(), 2), [[True, None], None, [False, True]], [[True, None], none, [False, True]]),
            (pa.list_view(pa.int8()), [[1, 2], None, [3]], [[1, 2], none, [3]]),
            (pa.large_list_view(pa.int8()), [[1, 2], None, [3]], [[1, 2], none, [3]]),
            # A field without a value is left out; an entry of a map is kept.
            (
                pa.struct([("a", pa.int8()), ("b", pa.list_(pa.struct([("c", pa.string())])))]),
                [{"a": 1, "b": [{"c": None}, None]}, None, {}],
                [{"a": 1, "b": [{}, None]}, none, {}],
            ),
            (pa.map_(pa.string(), pa.int8()), [[("k", 1), ("l", None)], None, []], [{"k": 1, "l": None}, none, {}]),
        ]
        for type_, values, expected in cases:
            with self.subTest(type=str(type_)):
                self.assertEqual(typed(self.attributes(pa.array(values, type_))), typed(expected))

    def test_floats_keep_every_bit(self) -> None:
        def bits(values: Iterable[float]) -> list[bytes]:
            return [struct.pack("<d", x) for x in values]

        # NaNs too: a payload stands at the head of the wider fraction.
        doubles = [NAN, -NAN, 5e-324]
        self.assertEqual(bits(self.attributes(pa.array(doubles, pa.float64()))), bits(doubles))
        halves = [None, pa.py_buffer(struct.pack("=3H", 0x7E40, 0x0001, 0xFC00))]
        found = self.attributes(pa.Array.from_buffers(pa.float16(), 3, halves))
        self.assertEqual(bits(found), bits([NAN, 2.0**-24, -math.inf]))

    def test_types_that_attributes_cannot_hold(self) -> None:
        class Own(pa.ExtensionType):  # type: ignore[misc]
            """An extension type that PyArrow does not know: a stream would have the integers alone."""

            def __init__(self) -> None:
                super().__init__(pa.int64(), "test.own")

            def __arrow_ext_serialize__(self) -> bytes:
                return b""

            @classmethod
            def __arrow_ext_deserialize__(cls, storage_type: Any, serialized: bytes) -> Any:
                return cls()

        cases = [
            (pa.date32(), "date32[day] values"),
            (pa.timestamp("us", "UTC"), "timestamp[us, tz=UTC] values"),
            (pa.duration("s"), "duration[s] values"),
            (pa.decimal128(5, 2), "decimal128(5, 2) values"),
            (pa.binary(), "binary values"),
            (pa.list_(pa.time32("s")), "time32[s] values"),
            (pa.struct([("a", pa.struct([("b", pa.large_binary())]))]), "large_binary values"),
            (pa.dictionary(pa.int8(), pa.binary()), "binary values"),
            (pa.map_(pa.int32(), pa.string()), "maps with keys of type int32"),
            (pa.map_(pa.string(), pa.date64()), "date64[ms] values"),
            (pa.struct([("a", pa.int8()), ("a", pa.int8())]), "structs with two fields 'a'"),
            (pa.run_end_encoded(pa.int32(), pa.int64()), "run_end_encoded<"),
            (pa.uuid(), "extension<arrow.uuid> values"),
            (Own(), "extension<test.own<Own>> values"),
            (pa.list_(Own()), "extension<test.own<Own>> values"),
        ]
        for type_, what in cases:
            for table in ("edges", "nodes"):
                with self.subTest(type=str(type_), table=table):
                    refused = pa.table({**ENDS, "id": ["a"] * 3}).append_column("x", pa.nulls(3, type_))
                    edges, nodes = (refused, None) if table == "edges" else (pa.table(ENDS), refused)
                    message = f"column 'x' of the {table} holds {what}"
                    with self.assertRaisesRegex(TypeError, "^" + re.escape(message)):
                        cg.from_arrow(edges, nodes)

    def test_values_nest_as_deep_as_attributes(self) -> None:
        for multigraph, deepest in ((False, 32), (True, 30)):
            type_, value = pa.int8(), 1
            for level in range(1, deepest + 2):
                type_ = pa.list_(type_) if level % 2 else pa.struct([("a", type_)])
                value = [value] if level % 2 else {"a": value}  # type: ignore[assignment]
                table = pa.table({"source": ["a"], "target": ["b"], "x": pa.array([value], type_)})
                with self.subTest(multigraph=multigraph, level=level):
                    if level > deepest:
                        message = "'x' of the edges holds values that are nested too deeply"
                        with self.assertRaisesRegex(TypeError, message):
                            cg.from_arrow(table, multigraph=multigraph)
                    else:
                        s = cg.from_arrow(table, multigraph=multigraph)
                        attrs = s.parallel_edges(data=True)[0][4] if multigraph else s.edges(data=True)[0][3]
                        self.assertEqual(attrs, {"x": value})
        # Dictionaries of dictionaries are read one within the other, too.
        texts = pa.array(["y"])
        for level in range(1, 101):
            texts = pa.DictionaryArray.from_arrays(pa.array([0], pa.int8()), texts)
            if level in (20, 100):
                table = pa.table({"source": ["a"], "target": ["b"], "x": texts})
                with self.subTest(dictionaries=level):
                    if level == 20:
                        self.assertEqual(cg.from_arrow(table).edges(data=True), [("a", "b", 1, {"x": "y"})])
                    else:
                        with self.assertRaisesRegex(TypeError, message):
                            cg.from_arrow(table)

    def test_dictionaries_of_dictionaries_in_every_column(self) -> None:
        def behind(levels: int, values: Any) -> Any:
            """``values`` in so many dictionaries, each with its entries in the opposite order."""
            values = pa.array(values)
            for _ in range(levels):
                turned = pa.array(range(len(values) - 1, -1, -1), pa.int8())
                values = pa.DictionaryArray.from_arrays(turned, values.take(turned))
            return values

        weights = pa.array([2**64 - 1, None, 0], pa.uint64())
        edges = {**ENDS, "weight": weights, "key": ["k", None, ""], "x": [1, None, 3]}
        nodes = {"id": ["z", "a", "y"], "x": ["p", None, "q"]}

        def imported(levels: int, *encoded: str) -> bytes:
            tables = [
                pa.table({name: behind(levels if name in encoded else 0, c) for name, c in columns.items()})
                for columns in (edges, nodes)
            ]
            for table in tables:
                table.validate(full=True)
            return cg.from_arrow(*tables, multigraph=True, default_weight=7).to_bytes()

        plain, roles = imported(0), ["source", "target", "weight", "key", "id"]
        for levels in (1, 2, 3, 31):
            for encoded in (*([name] for name in (*roles, "x")), [*roles, "x"]):
                with self.subTest(levels=levels, encoded=encoded):
                    self.assertEqual(imported(levels, *encoded), plain)
        self.assertEqual(imported(33, *roles), plain)
        for role in roles:
            wanted = "integers" if role == "weight" else "strings"
            message = f"^column '{role}' of the (edges|nodes) must hold {wanted}, not dictionaries .* too deeply$"
            with self.subTest(role=role), self.assertRaisesRegex(TypeError, message):
                imported(34, role)
        # The type of the values counts, however deep they are.
        for levels in (0, 1, 2):
            for name, values, message in (
                ("source", [1, 2, 3], "must hold strings, not int64$"),
                ("weight", ["1", "2", "3"], "must hold integers, not string$"),
                ("weight", [1.0, 2.0, 3.0], "must hold integers, not double; weight=None makes it an attribute"),
                ("x", [b"1", b"2", b"3"], "holds binary values, which attributes cannot hold"),
            ):
                table = pa.table({**ENDS, name: behind(levels, values)})
                with self.subTest(levels=levels, name=name), self.assertRaisesRegex(TypeError, message):
                    cg.from_arrow(table)

    def test_columns(self) -> None:
        columns = {"from": ["a", "b"], "to": ["b", "c"], "km": [3, None], "weight": [0.5, 1.5], "key": [None, "k"]}
        table = pa.table(columns)
        s = cg.from_arrow(table, source="from", target="to", weight="km", default_weight=2**64 - 1)
        first, second = ("a", "b", 3, {"weight": 0.5}), ("b", "c", 2**64 - 1, {"key": "k", "weight": 1.5})
        self.assertEqual(s.edges(data=True), [first, second])
        s = cg.from_arrow(table.drop(["km"]), source="to", target="from", weight=None)
        self.assertEqual(s.edges(data=True)[0], ("b", "a", 1, {"weight": 0.5}))
        m = cg.from_arrow(table, source="from", target="to", weight="km", multigraph=True)
        self.assertEqual(m.parallel_edges(), [("a", "b", "0", 3), ("b", "c", "k", 1)])
        m = cg.from_arrow(table, source="from", target="to", weight="km", key=None, multigraph=True)
        self.assertEqual(m.parallel_edges(data=True)[1], ("b", "c", "0", 1, {"key": "k", "weight": 1.5}))
        renamed = table.rename_columns(["from", "to", "km", "weight", "line"])
        m = cg.from_arrow(renamed, source="from", target="to", weight="km", key="line", multigraph=True)
        self.assertEqual(m.parallel_edges(), [("a", "b", "0", 3), ("b", "c", "k", 1)])
        nodes = pa.table({"name": ["z", "b"], "id": [1, None]})
        s = cg.from_arrow(pa.table(ENDS), nodes, id="name")
        self.assertEqual(s.nodes(data=True), [("a", {}), ("b", {}), ("c", {}), ("z", {"id": 1})])

    def test_columns_that_are_missing_or_named_twice(self) -> None:
        table = pa.table({**ENDS, "x": [1, 2, 3]})
        there = "they have 'source', 'target', 'x'"
        cases: list[tuple[dict[str, Any], str]] = [
            ({"source": "from"}, f"the edges have no column 'from' (for source); {there}"),
            ({"target": "to"}, f"the edges have no column 'to' (for target); {there}"),
            ({"weight": "km"}, f"the edges have no column 'km' (for weight); {there}"),
            ({"key": "line", "multigraph": True}, f"the edges have no column 'line' (for key); {there}"),
            ({"nodes": pa.table({})}, "the nodes have no column 'id' (for id); they have none"),
            ({"key": "x"}, "key names the column of the keys of parallel edges, which need multigraph=True"),
            ({"source": "target"}, "source and target name the same column, 'target'"),
            ({"weight": "source"}, "source and weight name the same column, 'source'"),
            ({"weight": "x", "key": "x", "multigraph": True}, "weight and key name the same column, 'x'"),
        ]
        for arguments, message in cases:
            with self.subTest(arguments=arguments), self.assertRaises(cg.InvalidValueError) as caught:
                cg.from_arrow(table, **arguments)
            self.assertEqual(str(caught.exception), message)
        twice = pa.Table.from_arrays([pa.array(["a"])] * 4, ["source", "target", "x", "x"])
        with self.assertRaisesRegex(cg.InvalidValueError, "^the edges have two columns 'x'$"):
            cg.from_arrow(twice)

    def test_columns_of_other_types(self) -> None:
        for name, column, message in (
            ("source", [1, 2, 3], "column 'source' of the edges must hold strings, not int64$"),
            ("target", pa.array([b"b"] * 3), "column 'target' of the edges must hold strings, not binary$"),
            ("weight", [1.0, 2.0, 3.0], "column 'weight' of the edges must hold integers, not double; weight=None"),
            ("weight", ["1", "2", "3"], "column 'weight' of the edges must hold integers, not string$"),
            ("weight", [True, False, True], "column 'weight' of the edges must hold integers, not bool$"),
        ):
            with self.subTest(message=message), self.assertRaisesRegex(TypeError, f"^{message}"):
                cg.from_arrow(pa.table({**ENDS, name: column}))
        with self.assertRaisesRegex(TypeError, "^column 'key' of the edges must hold strings, not int64$"):
            cg.from_arrow(pa.table({**ENDS, "key": [1, 2, 3]}), multigraph=True)
        with self.assertRaisesRegex(TypeError, "^column 'id' of the nodes must hold strings, not int64$"):
            cg.from_arrow(pa.table(ENDS), pa.table({"id": [1]}))
        with self.assertRaisesRegex(TypeError, "^the edges cannot be read as an Arrow table: "):
            cg.from_arrow(pa.chunked_array([[1, 2]]))

    def test_wrong_arguments_cost_a_stream_no_rows(self) -> None:
        table = pa.table(ENDS)
        reader = pa.RecordBatchReader.from_batches(table.schema, table.to_batches())
        cases: list[tuple[dict[str, Any], type[Exception], str]] = [
            ({"source": None}, TypeError, "^source must be a str, not NoneType$"),
            ({"id": 3}, TypeError, "^id must be a str, not int$"),
            ({"weight": b"w"}, TypeError, "^weight must be a str or None, not bytes$"),
            ({"default_weight": 1.5}, TypeError, "weight must be an int, not float"),
            ({"default_weight": -1}, cg.InvalidWeightError, "nonnegative"),
            ({"message": 3}, TypeError, "^message must be a str, not int$"),
            ({"message": "\ud800"}, UnicodeEncodeError, "surrogates not allowed"),
            ({"timestamp": "now"}, TypeError, "timestamp must be an int, not str"),
            ({"timestamp": 2**63}, cg.LimitExceededError, "^timestamp must be in "),
            ({"source": "from"}, cg.InvalidValueError, "^the edges have no column 'from' "),
            ({"nodes": pa.table({"x": ["a"]})}, cg.InvalidValueError, "^the nodes have no column 'id' "),
            ({"multigraph": "false"}, TypeError, "'str' object is not an instance of 'bool'"),
            ({"multigraph": 0, "key": "line"}, TypeError, "'int' object is not an instance of 'bool'"),
        ]
        for arguments, kind, message in cases:
            with self.subTest(arguments=arguments), self.assertRaisesRegex(kind, message):
                cg.from_arrow(reader, **arguments)
        s = cg.from_arrow(reader, message="day 1", timestamp=86_400)
        self.assertEqual((s.edge_count, s.message, s.timestamp, s.parent_id), (3, "day 1", 86_400, None))
        self.assertIsNone(cg.from_arrow(table).timestamp)

    def test_a_timestamp_is_converted_once_and_before_the_rows_are_read(self) -> None:
        class Epoch:
            """Stands for the next of some numbers, or raises one that is an exception."""

            def __init__(self, *values: Any) -> None:
                self.values = iter(values)

            def __index__(self) -> int:
                value = next(self.values)
                if isinstance(value, Exception):
                    raise value
                return int(value)

        epoch: Any = Epoch(5)
        reader = pa.table(ENDS).to_reader()
        failure: Any = Epoch(LookupError("no clock"), 6)
        with self.assertRaisesRegex(LookupError, "no clock"):
            cg.from_arrow(reader, timestamp=failure)
        s = cg.from_arrow(reader, timestamp=epoch)
        self.assertEqual((s.timestamp, s.edge_count), (5, 3))
        self.assertEqual((list(epoch.values), list(failure.values)), ([], [6]))

    def test_errors_name_the_row_and_the_column(self) -> None:
        good = {"source": ["a", "b", "c", "d"], "target": ["b", "c", "d", "e"]}
        offsets = pa.py_buffer(struct.pack("=5i", 0, 1, 2, 3, 5))
        broken = pa.Array.from_buffers(pa.string(), 4, [None, offsets, pa.py_buffer(b"abc\xc3(")])
        repeated = pa.MapArray.from_arrays([0, 1, 1, 2, 4], ["k", "k", "k", "k"], [1, 2, 3, 4])
        lost = pa.DictionaryArray.from_arrays(pa.array([0, 0, 0, 7], pa.int8()), pa.array(["x"]), safe=False)
        no_id, not_text = (
            (cg.InvalidNodeIdError, "null is no node identifier"),
            (cg.InvalidValueError, "the string is not"),
        )
        cases: list[tuple[dict[str, Any], dict[str, Any], tuple[type[Exception], str], str]] = [
            ({"source": ["a", "b", "c", None]}, {}, no_id, "edges, column 'source'"),
            ({"target": ["b", "c", "d", None]}, {}, no_id, "edges, column 'target'"),
            (
                {"target": ["b", "c", "d", ""]},
                {},
                (cg.InvalidNodeIdError, "node identifiers must be nonempty"),
                "edges, column 'target'",
            ),
            ({"source": broken}, {}, not_text, "edges, column 'source'"),
            (
                {"weight": [1, 0, 2, -3]},
                {},
                (cg.InvalidWeightError, "weight must be nonnegative, got -3"),
                "edges, column 'weight'",
            ),
            ({"key": broken}, {"multigraph": True}, not_text, "edges, column 'key'"),
            (
                {"x": pa.array([1, 2, 3, 2**63], pa.uint64())},
                {},
                (cg.LimitExceededError, "integer attribute values must be between"),
                "edges, column 'x'",
            ),
            ({"x": broken}, {}, not_text, "edges, column 'x'"),
            ({"x": repeated}, {}, (cg.InvalidValueError, "the map has two entries 'k'"), "edges, column 'x'"),
            (
                {"x": lost},
                {},
                (cg.InvalidValueError, "the dictionary has no entry with this index"),
                "edges, column 'x'",
            ),
            (
                {"source": ["a", "b", "c", "a"], "target": ["b", "c", "d", "b"]},
                {},
                (cg.DuplicateEdgeError, 'edge ("a", "b") appears more than once'),
                "edges",
            ),
            (
                {"source": ["a", "b", "c", "b"], "target": ["b", "c", "d", "a"]},
                {"directed": False},
                (cg.DuplicateEdgeError, 'edge ("b", "a") appears more than once'),
                "edges",
            ),
            (
                {"source": ["a"] * 4, "target": ["b"] * 4, "key": ["1", None, None, "1"]},
                {"multigraph": True},
                (cg.ParallelEdgeExistsError, 'parallel edge ("a", "b") with key "1" already exists'),
                "edges",
            ),
            ({}, {"nodes": pa.table({"id": ["x", "y", "z", None]})}, no_id, "nodes, column 'id'"),
            (
                {},
                {"nodes": pa.table({"id": ["x", "y", "z", "x"]})},
                (cg.DuplicateNodeError, 'node "x" appears more than once'),
                "nodes",
            ),
        ]
        for columns, arguments, (kind, message), place in cases:
            for chunk in (1, 3, 1_000_000):
                expected = "^" + re.escape(f"row 3 of the {place}: {message}")
                with (
                    self.subTest(expected=expected, chunk=chunk),
                    mock.patch.object(_interop, "_CHUNK", chunk),
                    self.assertRaisesRegex(kind, expected),
                ):
                    cg.from_arrow(pa.table({**good, **columns}), **arguments)
        with self.assertRaises(cg.DuplicateEdgeError) as edge:
            cg.from_arrow(pa.table({"source": ["a", "b"], "target": ["b", "a"]}), directed=False)
        self.assertEqual(edge.exception.edge, ("b", "a"))
        with self.assertRaises(cg.DuplicateNodeError) as node:
            cg.from_arrow(pa.table(ENDS), pa.table({"id": ["x", "x"]}))
        self.assertEqual(node.exception.node, "x")

    def test_a_stream_is_imported_batch_by_batch(self) -> None:
        schema = pa.schema([("source", pa.string()), ("target", pa.string())])
        log: list[Any] = []

        def batches() -> Iterator[Any]:
            for i in range(5):
                log.append(f"read {i}")
                columns = {"source": [f"n{i}", f"n{i}"], "target": [f"n{i + 1}", f"n{i + 2}"]}
                yield pa.record_batch(columns, schema)

        def add(graph: cg.Graph, first: int, names: Any, parts: Any, weight: int) -> None:
            log.append((first, [n for n, _ in parts]))
            native(graph, first, names, parts, weight)

        native = _native._arrow_add_edges
        with mock.patch.object(_interop, "_CHUNK", 4), mock.patch.object(_arrow, "_arrow_add_edges", add):
            s = cg.from_arrow(pa.RecordBatchReader.from_batches(schema, batches()))
        self.assertEqual((s.node_count, s.edge_count), (7, 10))
        self.assertEqual(log[:3], ["read 0", "read 1", (0, [2, 2])])
        self.assertEqual(log[3:], ["read 2", "read 3", (4, [2, 2]), "read 4", (8, [2])])

        def failing() -> Iterator[Any]:
            yield pa.record_batch({"source": ["a"], "target": ["b"]}, schema)
            raise RuntimeError("the connection is lost")

        with self.assertRaisesRegex(Exception, "the connection is lost"):
            cg.from_arrow(pa.RecordBatchReader.from_batches(schema, failing()))

        token = cg.CancellationToken()

        def cancelled() -> Iterator[Any]:
            yield pa.record_batch({"source": ["a"], "target": ["b"]}, schema)
            token.cancel()

        with self.assertRaises(cg.ComputationCancelledError), cg.cancellation(token):
            cg.from_arrow(pa.RecordBatchReader.from_batches(schema, cancelled()))

    def test_what_a_provider_raises_comes_through(self) -> None:
        # The exception itself, also of the classes that tell of a table that PyArrow cannot convert.
        class Full(OverflowError):
            pass

        table = pa.table(ENDS)
        kinds = [LookupError, TypeError, OverflowError, Full]
        kinds += [pa.ArrowInvalid, pa.ArrowTypeError, pa.ArrowNotImplementedError]
        for kind in kinds:
            error = kind("row counter")

            def fail(*_: Any, error: Exception = error) -> Any:
                raise error

            def batches(rows: int, error: Exception = error) -> Iterator[Any]:
                yield from table.slice(0, rows).to_batches()
                raise error

            providers: list[Any] = [type("Failing", (), {"__arrow_c_stream__": fail})()]
            for name in ("columns", "column_names", "dtypes"):
                providers.append(type("Failing", (Stream,), {name: property(fail)})(table))
            cases = [(provider, None) for provider in providers] + [(table, provider) for provider in providers]
            cases += [(pa.RecordBatchReader.from_batches(table.schema, batches(rows)), None) for rows in (0, 3)]
            for i, (edges, nodes) in enumerate(cases):
                with self.subTest(kind=kind.__name__, case=i):
                    with self.assertRaises(kind) as caught:
                        cg.from_arrow(edges, nodes)
                    self.assertIs(caught.exception, error)
                    self.assertEqual((error.args, error.__cause__), (("row counter",), None))
        # What PyArrow says of a stream is about the argument.
        capsule = table.__arrow_c_stream__()
        once: Any = types.SimpleNamespace(__arrow_c_stream__=lambda _: capsule)
        self.assertEqual(cg.from_arrow(once).edge_count, 3)
        with self.assertRaisesRegex(TypeError, "^the edges cannot be read as an Arrow table: .*released") as refused:
            cg.from_arrow(once)
        self.assertIsInstance(refused.exception.__cause__, pa.ArrowInvalid)

    def test_names_with_a_nul(self) -> None:
        value = {"k\0l": 1, "k": [{"\0": True}]}
        columns = {"source": ["a"], "target": ["b"], "weight\0note": [7], "x": [value]}
        table = pa.table(columns)
        ways = {
            "table": table,
            "reader": table.to_reader(),
            "batch": table.to_batches()[0],
            "structs": table.to_struct_array(),
        }
        if has("pandas"):
            import pandas as pd

            ways["data frame"] = pd.DataFrame(columns)
        for way, edges in ways.items():
            with self.subTest(way):
                s = cg.from_arrow(edges, pa.table({"id\0": ["b"], "id": ["a"]}))
                self.assertEqual(s.edges(data=True), [("a", "b", 1, {"weight\0note": 7, "x": value})])
                self.assertEqual(s.node_attrs("a"), {"id\0": "b"})
        self.assertEqual(cg.from_arrow(table, weight="weight\0note").edges(), [("a", "b", 7)])
        with self.assertRaisesRegex(cg.InvalidValueError, r"^the edges have no column 'x\\x00' \(for source\)"):
            cg.from_arrow(table, source="x\0")

    def test_names_that_a_stream_would_cut(self) -> None:
        class Plain:
            """A type of DuckDB without parts."""

            id = "varchar"

            @property
            def children(self) -> Any:
                raise ValueError("This type is not nested so it doesn't have children")

        class Told(Stream):
            """A stream whose maker tells something about the columns."""

            def __init__(self, table: Any, **told: Any) -> None:
                super().__init__(table)
                self.__dict__.update(told)

        def of(kind: str, *children: tuple[str, Any]) -> Any:
            return types.SimpleNamespace(id=kind, children=list(children))

        def nested(name: str) -> list[Any]:
            """The types of a relation of DuckDB with a field ``name`` far inside."""
            fields = of("struct", ("a", Plain()), (name, Plain()))
            array = of(
                "array", ("child", of("map", ("key", Plain()), ("value", of("list", ("child", fields))))), ("size", 2)
            )
            entries = types.SimpleNamespace(id="enum", children=[("values", ["not a name\0"])])
            return [Plain(), entries, of("union", ("", Plain()), ("a", array))]

        cut, table = "b\0c", pa.table(ENDS)
        names = ["source", "target"]
        refused: list[dict[str, Any]] = [
            {"columns": [*names, cut]},
            {"columns": (*names, cut)},
            {"column_names": [*names, cut]},
            {"columns": names, "dtypes": nested(cut)},
        ]
        for told in refused:
            for title in ("edges", "nodes"):
                edges, nodes = Told(table, **told), None
                if title == "nodes":
                    edges, nodes = Told(table), Told(pa.table({"id": ["a"]}), **told)
                message = f"^the {title} have a column or field 'b\\\\x00c', whose name would end at the NUL"
                with self.subTest(told=told, title=title), self.assertRaisesRegex(cg.InvalidValueError, message):
                    cg.from_arrow(edges, nodes)
        read: list[dict[str, Any]] = [
            {},
            {"columns": names, "dtypes": nested("b")},
            {"columns": lambda: [cut]},
            {"columns": None, "dtypes": {"x": "int"}},
            {"columns": iter([cut])},  # not to be used up
        ]
        for told in read:
            with self.subTest(told=told):
                self.assertEqual(cg.from_arrow(Told(table, **told)).edge_count, 3)
        self.assertEqual(list(read[-1]["columns"]), [cut])

    def test_a_dictionary_is_copied_again_unless_it_is_the_same(self) -> None:
        def encoded(values: Any, *levels: Any) -> Any:
            """``values`` as the dictionary of the first indices, that as the dictionary of the next, ..."""
            for indices in levels:
                values = pa.DictionaryArray.from_arrays(indices, values)
            return values

        i, j = pa.array([0, 1], pa.int8()), pa.array([1, None, 0], pa.int8())
        first, second = pa.array(["A", "B"]), pa.array(["C", "D"])
        structs = [pa.StructArray.from_arrays([encoded(texts, i)], ["s"]) for texts in (first, second)]
        # The chunks of a column, and how often its texts are copied.
        cases: dict[str, tuple[list[Any], int]] = {
            "other texts behind the same indices": ([encoded(first, i, j), encoded(second, i, j)], 2),
            "in three levels": ([encoded(first, i, i, j), encoded(second, i, i, j)], 2),
            "in structs": ([encoded(array, i, j) for array in structs], 2),
            "in one level": ([encoded(first, j), encoded(second, j)], 2),
            "parts of one array": ([encoded(first[:1], [0, 0]), encoded(first[1:], [0, 0])], 2),
            "the same array": ([encoded(first, j), encoded(first, i), encoded(first, j)], 1),
        }
        copies: list[str] = []

        def column(kind: str, *rest: Any) -> Any:
            copies.append(kind)
            return native(kind, *rest)

        native = _native._ArrowColumn
        for name, (chunks, times) in cases.items():
            values = pa.chunked_array(chunks)
            ids = pa.array([f"n{i}" for i in range(len(values))], pa.large_string())
            copies.clear()
            with self.subTest(name), mock.patch.object(_arrow, "_ArrowColumn", column):
                s = cg.from_arrow(pa.table({"source": ids[:0], "target": ids[:0]}), pa.table({"id": ids, "x": values}))
                self.assertEqual([attrs.get("x") for _, attrs in s.nodes(data=True)], values.to_pylist())
                self.assertEqual(copies.count("string"), times)

    def test_the_order_of_rows_and_columns_does_not_matter(self) -> None:
        table = pa.table({**ENDS, "x": [1, 2, 3], "weight": [4, 5, 6]})
        turned = table.take([2, 0, 1]).select(["x", "weight", "target", "source"])
        self.assertEqual(cg.from_arrow(table).content_digest(), cg.from_arrow(turned).content_digest())

    def test_a_map_entry_without_a_key_is_an_error(self) -> None:
        # PyArrow refuses to make one, but another library may pass one on.
        offsets = struct.pack("=3i", 0, 1, 2)
        keys = _native._ArrowColumn("string", 2, 0, [b"\1", offsets, b"kl"])  # the second is null
        values = _native._ArrowColumn("string", 2, 0, [None, offsets, b"vw"])
        node = _native._ArrowColumn("string", 1, 0, [None, offsets[:8], b"a"])

        def attrs_with(entries: int) -> Any:
            column = _native._ArrowColumn("map", 1, 0, [None, struct.pack("=2i", 0, entries)], [keys, values])
            graph = cg.Graph()
            _native._arrow_add_nodes(graph, 5, ["id", "x"], [(1, [node, column])])
            return graph.node_attrs("a")

        self.assertEqual(attrs_with(1), {"x": {"k": "v"}})
        with self.assertRaisesRegex(
            cg.InvalidValueError, "^row 5 of the nodes, column 'x': .* an entry without a key$"
        ):
            attrs_with(2)

    def test_broken_buffers_are_errors_and_no_crashes(self) -> None:
        # What PyArrow hands over is trusted no further than its memory reaches.
        rng = random.Random(7)
        kinds = ["null", "bool", *INTEGERS, "float16", "float32", "float64", "string", "large_string", "dictionary"]
        kinds += ["list", "large_list", "list_view", "large_list_view", "fixed_size_list", "map", "struct", "other"]
        columns = [_native._ArrowColumn("null", 0, 0, [None])]
        refused = 0
        for _ in range(6000):
            length = rng.choice([0, 1, 1, 2, 3, 8, 9, 2**63, 2**64 - 1])
            size = min(length, 9)

            def buffer(size: int = size) -> bytes | None:
                words = [rng.choice([0, 0, 1, 2, 3, 9, 2**31 - 1, 2**32 - 1]) for _ in range(2 * size + 2)]
                numbers = [
                    struct.pack(f"={n}I", *words[:n]) for n in (size, size + 1, size + 1, 2 * size, 2 * size + 2)
                ]
                return rng.choice([None, None, b"", b"a\xff", rng.randbytes(2 * size), rng.randbytes(8), *numbers])

            buffers = [buffer() for _ in range(rng.randrange(5))]
            children = rng.choices(columns, k=rng.randrange(3))
            first, number = rng.choice([0, 0, 3, 2**64 - 1]), rng.choice([0, 0, 1, 2, 2**64 - 1])
            names = rng.choice([[], ["a"], ["a", "b"]])
            try:
                column = _native._ArrowColumn(rng.choice(kinds), length, first, buffers, children, names, number)
            except cg.InvalidValueError as exc:
                self.assertIn("malformed Arrow data", str(exc))
                refused += 1
                continue
            columns.append(column)
            ids = _native._ArrowColumn("string", 1, 0, [None, struct.pack("=2i", 0, 1), b"a"])
            for used in ([column, ids, None, None], [ids, ids, column, None], [ids, ids, None, None, column]):
                roles = ["source", "target", "weight", "key", "x"][: len(used)]
                try:
                    _native._arrow_add_edges(cg.Graph(), 0, roles, [(1, used)], 1)
                except cg.ChronographError:
                    refused += 1
        self.assertGreater(len(columns), 500)
        self.assertGreater(refused, 3000)


class Shape(NamedTuple):
    """What the values of an attribute look like: scalars, lists of one shape, or dicts with some."""

    kind: str
    parts: dict[str, Any]


def random_shape(rng: random.Random, depth: int = 0) -> Shape:
    kind = rng.choice(["bool", "int", "float", "str", "list", "dict"][: 6 if depth < 3 else 4])
    names = {"list": ["item"], "dict": rng.sample(FIELDS, rng.randrange(4))}.get(kind, [])
    return Shape(kind, {name: random_shape(rng, depth + 1) for name in names})


def random_value(rng: random.Random, shape: Shape) -> Any:
    if shape.kind == "bool":
        return rng.random() < 0.5
    if shape.kind in ("int", "float"):
        return number(rng, f"{shape.kind}64")
    if shape.kind == "str":
        return rng.choice(TEXTS)
    if shape.kind == "list":
        item = shape.parts["item"]
        return [None if rng.random() < 0.2 else random_value(rng, item) for _ in range(rng.randrange(4))]
    return {name: random_value(rng, part) for name, part in shape.parts.items() if rng.random() < 0.7}


def random_snapshot(rng: random.Random) -> cg.Snapshot:
    """A random snapshot whose attributes have one type each."""
    directed, multigraph = rng.random() < 0.5, rng.random() < 0.5
    graph = cg.Graph(directed=directed, multigraph=multigraph)
    ids = rng.sample(["a", "b", "c", "日本", "\0", "n" * 40], rng.randrange(7))
    names = ["x", "y", "", "ü", "x\0"]
    shapes = [{name: random_shape(rng) for name in rng.sample(names, 3)} for _ in range(2)]

    def attrs(shapes: dict[str, Shape]) -> dict[str, Any]:
        return {name: random_value(rng, shape) for name, shape in shapes.items() if rng.random() < 0.6}

    for n in ids:
        graph.add_node(n, attrs(shapes[0]))
    for _ in range(rng.randrange(3 * len(ids) + 1)):
        u, v = rng.choice(ids), rng.choice(ids)
        weight = rng.choice([0, 1, 2**64 - 1])
        if multigraph:
            graph.add_parallel_edge(u, v, weight, attrs(shapes[1]))
        elif not graph.has_edge(u, v):
            graph.add_edge(u, v, weight, attrs(shapes[1]))
    return graph.commit()


def present(value: Any) -> Any:
    """What PyArrow read from a table, without the nulls in rows and structs."""
    if isinstance(value, dict):
        return {key: present(item) for key, item in value.items() if item is not None}
    return [present(item) for item in value] if isinstance(value, list) else value


@needs_pyarrow
class Export(ArrowCase):
    def test_random_snapshots_come_back(self) -> None:
        for seed in range(150):
            rng = random.Random(seed)
            s = random_snapshot(rng)
            limit = rng.choice([200, 2**31 - 1])
            with self.subTest(seed=seed), mock.patch.object(_arrow, "_LIMIT", limit):
                tables = cg.to_arrow(s)
                for table in tables:
                    table.validate(full=True)
                rows: list[dict[str, Any]]
                if s.multigraph:
                    parallel = s.parallel_edges(data=True)
                    rows = [{"source": u, "target": v, "key": k, "weight": w, **a} for u, v, k, w, a in parallel]
                else:
                    rows = [{"source": u, "target": v, "weight": w, **a} for u, v, w, a in s.edges(data=True)]
                self.assertEqual(typed(present(tables.edges.to_pylist())), typed(rows))
                nodes = [{"id": n, **a} for n, a in s.nodes(data=True)]
                self.assertEqual(typed(present(tables.nodes.to_pylist())), typed(nodes))
                back = cg.from_arrow(*tables, directed=s.directed, multigraph=s.multigraph)
                self.assertEqual(back.content_digest(), s.content_digest())

    def test_columns_and_types(self) -> None:
        g = cg.Graph()
        g.add_node("a", {"population": 5, "names": ["A", None], "at": {"lat": 1.5}})
        g.add_node("b", {"at": {"lat": 2.5, "tags": []}, "hub": True})
        g.add_edge("b", "a", 2**64 - 1, {"open": "always"})
        g.add_edge("a", "b", 3)
        tables = cg.to_arrow(g.commit())
        self.assertIsInstance(tables, cg.ArrowTables)
        text, at = pa.string(), pa.struct([("lat", pa.float64()), ("tags", pa.list_(pa.null()))])
        edges = pa.schema([("source", text), ("target", text), ("weight", pa.uint64()), ("open", text)])
        self.assertEqual(tables.edges.schema, edges)
        nodes = [("id", text), ("at", at), ("hub", pa.bool_()), ("names", pa.list_(text)), ("population", pa.int64())]
        self.assertEqual(tables.nodes.schema, pa.schema(nodes))
        rows = [("a", "b", 3, None), ("b", "a", 2**64 - 1, "always")]
        self.assertEqual([tuple(row.values()) for row in tables.edges.to_pylist()], rows)
        m = cg.from_edges([("a", "b", 4), ("a", "b", 5)], multigraph=True)
        self.assertEqual(cg.to_arrow(m, source="u", target="v", key="k", weight="w").edges.column_names, list("uvkw"))
        few = cg.to_arrow(m, id="n", weight=None)
        self.assertEqual((few.edges.column_names, few.nodes.column_names), (["source", "target", "key"], ["n"]))
        self.assertEqual(few.edges["key"].to_pylist(), ["0", "1"])
        empty = cg.to_arrow(cg.Graph().commit())
        self.assertEqual((empty.edges.num_rows, empty.edges.column_names), (0, ["source", "target", "weight"]))
        self.assertEqual((empty.nodes.num_rows, empty.nodes.column_names), (0, ["id"]))

    def test_values_without_a_common_type(self) -> None:
        cases: list[tuple[Any, Any, str]] = [
            (1, 1.0, 'attribute "x" is float for edge ("b", "c"), but int before'),
            ("1", 1, 'attribute "x" is int for edge ("b", "c"), but str before'),
            ([1], [2, True], 'attribute "x"[] is bool for edge ("b", "c"), but int before'),
            (
                {"k": {"l": 1}},
                {"k": {"l": []}},
                """attribute "x"['k']['l'] is list for edge ("b", "c"), but int before""",
            ),
            ({"k": 1}, {"k": None}, """attribute "x"['k'] is None for edge ("b", "c"), which a struct cannot tell"""),
        ]
        for first, second, message in cases:
            s = cg.from_edges([("a", "b", 1, {"x": first}), ("b", "c", 1, {"x": second})])
            with self.subTest(message=message), self.assertRaisesRegex(cg.InvalidValueError, re.escape(message)):
                cg.to_arrow(s)
        m = cg.from_edges([("a", "b", 1, {"x": 1}), ("a", "b", 1, {"x": "1"})], multigraph=True)
        message = 'is str for parallel edge ("a", "b", "1"), but int before'
        with self.assertRaisesRegex(cg.InvalidValueError, re.escape(message)):
            cg.to_arrow(m)

    def test_names_that_occur_twice(self) -> None:
        s = cg.from_edges([("a", "b", 1, {"weight": 1.5})])
        with self.assertRaisesRegex(cg.InvalidValueError, 'attribute "weight" has the name of another column'):
            cg.to_arrow(s)
        self.assertEqual(cg.to_arrow(s, weight="w").edges.column_names, ["source", "target", "w", "weight"])
        self.assertEqual(cg.to_arrow(s, weight=None).edges.column_names, ["source", "target", "weight"])
        with self.assertRaisesRegex(cg.InvalidValueError, "^source and target name the same column, 'x'$"):
            cg.to_arrow(s, source="x", target="x")
        cases: list[dict[str, Any]] = [{"key": None}, {"id": None}, {"source": 3}]
        for arguments in cases:
            with self.subTest(arguments=arguments), self.assertRaisesRegex(TypeError, "must be a str"):
                cg.to_arrow(s, **arguments)

    def test_an_array_ends_where_its_offsets_would_overflow(self) -> None:
        texts = ["x" * n for n in (5, 5, 1, 9, 10, 0, 3)]
        s = cg.from_edges([(f"n{i}", "z", 1, {"text": t, "list": [t] * (i % 3)}) for i, t in enumerate(texts)])
        message = 'a value of column "list" has 11 bytes or items'
        with mock.patch.object(_arrow, "_LIMIT", 10), self.assertRaisesRegex(cg.LimitExceededError, message):
            cg.to_arrow(s)
        with mock.patch.object(_arrow, "_LIMIT", 12):
            table = cg.to_arrow(s).edges
        self.assertEqual([len(c) for c in table["text"].chunks], [3, 1, 2, 1])
        self.assertEqual(table["text"].to_pylist(), texts)
        self.assertEqual(cg.from_arrow(table).content_digest(), s.content_digest())

    def test_a_table_of_almost_only_nulls_is_refused(self) -> None:
        # A column for each of 40,000 attributes and as many rows: 1.6 billion cells.
        g = cg.Graph()
        g.add_nodes([f"n{i}" for i in range(40_000)])
        g.set_node_attributes({f"n{i}": {f"only here {i}": i} for i in range(40_000)})
        with self.assertRaisesRegex(cg.LimitExceededError, "1600000000 cells for 40000 values"):
            cg.to_arrow(g.commit())


@unittest.skipUnless(has("polars") or REQUIRE_ARROW, "polars is not installed")
class Polars(unittest.TestCase):
    def test_frames(self) -> None:
        import polars as pl

        long = "a name that no view holds inline"
        frame = pl.DataFrame(
            {
                "source": pl.Series(["a", "b", "a"], dtype=pl.Categorical),
                "target": pl.Series(["b", "c", "c"], dtype=pl.Enum(["b", "c"])),
                "weight": pl.Series([1, None, 3], dtype=pl.UInt16),
                "line": ["Nozomi", None, long],
                "stops": [["x", "y"], [], None],
                "at": [{"lat": 0.5, "lon": None}, None, {"lat": 1.5, "lon": 2}],
                "pair": pl.Series([[1, 2], None, [3, 4]], dtype=pl.Array(pl.Int8, 2)),
            }
        )
        expected = [
            ("a", "b", 1, {"at": {"lat": 0.5}, "line": "Nozomi", "pair": [1, 2], "stops": ["x", "y"]}),
            ("a", "c", 3, {"at": {"lat": 1.5, "lon": 2}, "line": long, "pair": [3, 4]}),
            ("b", "c", 1, {"stops": []}),
        ]
        s = cg.from_arrow(frame)
        self.assertEqual(s.edges(data=True), expected)
        self.assertEqual(cg.from_arrow(frame[1:]).edges(data=True), expected[1:])
        chunks = pl.concat([frame[:2], frame[2:]], rechunk=False)
        self.assertEqual(cg.from_arrow(chunks).edges(data=True), expected)
        tables = cg.to_arrow(s)
        back = cg.from_arrow(pl.DataFrame(tables.edges), pl.DataFrame(tables.nodes))
        self.assertEqual(back.content_digest(), s.content_digest())

    def test_frames_that_are_refused(self) -> None:
        import polars as pl

        ends = {"source": ["a"], "target": ["b"]}
        lazy: Any = pl.LazyFrame(ends)
        with self.assertRaisesRegex(TypeError, "^edges must be an Arrow table or a data frame .*, not LazyFrame$"):
            cg.from_arrow(lazy)
        with self.assertRaisesRegex(TypeError, "^the edges cannot be read as an Arrow table: "):
            cg.from_arrow(pl.DataFrame({**ends, "x": pl.Series([1], dtype=pl.Int128)}))
        inside = pl.Series(
            [[[{"a": 1, "k\0l": 2}]]], dtype=pl.Array(pl.List(pl.Struct({"a": pl.Int8, "k\0l": pl.Int8})), 1)
        )
        for name, column in (("weight\0", pl.Series([1])), ("x", inside)):
            with (
                self.subTest(name),
                self.assertRaisesRegex(cg.InvalidValueError, r"^the edges .* '(weight|k)\\x00l?',"),
            ):
                cg.from_arrow(pl.DataFrame({**ends, name: column}))
        with self.assertRaisesRegex(TypeError, r"^column 'x' of the edges holds date32\[day\] values"):
            cg.from_arrow(pl.DataFrame(ends).with_columns(x=pl.date(2026, 1, 1)))


class Loose(str):
    """A text that is equal to any other of the same letters."""

    def __hash__(self) -> int:
        return hash(self.casefold())

    def __eq__(self, other: object) -> bool:
        return isinstance(other, str) and self.casefold() == other.casefold()


class Color(enum.StrEnum):
    RED = "Red"


class Half(float):
    pass


#: The type of the values at one place in the cells of a column: ``"bool"``, ``"int"``, ``"float"``, ``"str"``,
#: ``("list", form)`` or ``("dict", {key: form})``.
Form = Any


class Cells:
    """Random cells of a column of Python objects, each as a data frame can have it and as a plain value."""

    def __init__(self, rng: random.Random) -> None:
        import numpy as np
        import pandas as pd

        self.rng, self.np = rng, np
        self.missing: list[Any] = [None, math.nan, np.float16("nan"), np.float32("nan"), np.float64("nan")]
        self.missing += [
            np.longdouble("nan"),
            pd.NA,
            pd.NaT,
            np.datetime64("NaT", "s"),
            np.timedelta64("NaT", "s"),
            complex(math.nan, 1),
        ]
        self.missing += [decimal.Decimal("nan"), decimal.Decimal("snan"), Half("nan"), np.ma.masked, pa.scalar(None)]

    def form(self, depth: int = 0) -> Form:
        kind = self.rng.choice(
            ["bool", "int", "float", "str", "list", "list", "dict", "dict"] if depth < 3 else ["int", "str"]
        )
        if kind == "list":
            return kind, self.form(depth + 1)
        if kind == "dict":
            return kind, {
                key: self.form(depth + 1) for key in self.rng.sample(["Red", "a", "b", "é\0"], self.rng.randint(0, 3))
            }
        return kind

    def scalar(self, kind: str) -> tuple[Any, Any]:
        """A value as an object of a random type, and as it is."""
        rng, np = self.rng, self.np
        if kind == "bool":
            value: Any = rng.random() < 0.5
            return rng.choice([bool, np.bool_, pa.scalar])(value), value
        if kind == "str":
            value = rng.choice(["Red", "", "x\0y", "日本"])
            return rng.choice([str, np.str_, Loose, pa.scalar] + [Color] * (value == "Red"))(value), value
        if kind == "float":
            value = rng.choice([0.0, -0.0, 0.5, -2.0, math.inf, 2.0**11])
            return rng.choice([float, Half, np.float16, np.float32, np.float64, pa.scalar])(value), value
        value = rng.choice([0, 1, 5, -1, 100, 2**40, -(2**63), 2**63 - 1])
        kinds = [np.int8, np.uint8, np.int16, np.uint16, np.int32, np.uint32, np.int64, np.uint64]
        return rng.choice([int, pa.scalar, *(k for k in kinds if np.iinfo(k).min <= value <= np.iinfo(k).max)])(
            value
        ), value

    def cell(self, form: Form, whole: bool = False) -> tuple[Any, Any]:
        """A cell of this form, ``None`` for one without a value. A ``whole`` one has a value at every place."""
        rng, np = self.rng, self.np
        if not whole and rng.random() < 0.2:
            return rng.choice(self.missing), None
        if isinstance(form, str):
            return self.scalar(form)
        kind, inner = form
        if kind == "dict":
            items = [(key, self.cell(part, whole)) for key, part in inner.items() if whole or rng.random() < 0.8]
            names = [rng.choice([str, np.str_, Loose])(key) for key, _ in items]
            raw = zip(names, [x for _, (x, _) in items], strict=True)
            return rng.choice([dict, collections.OrderedDict])(raw), {key: x for key, (_, x) in items}
        items = [self.cell(inner, whole) for _ in range(rng.randint(1 if whole else 0, 3))]
        return self.sequence([x for x, _ in items], [x for _, x in items], inner), [x for _, x in items]

    def sequence(self, raw: list[Any], values: list[Any], inner: Form) -> Any:
        """The items ``raw`` as a sequence of a random type, a vector of NumPy if that can hold the ``values``."""
        rng, np = self.rng, self.np
        if rng.random() < 0.4 and inner in ("bool", "int", "float") and (inner == "float" or None not in values):
            dtype = {"bool": "?", "int": rng.choice(["i8", ">i8"]), "float": rng.choice(["f2", "f4", "f8", ">f4"])}[
                inner
            ]
            vector = np.array([math.nan if x is None else x for x in values], dtype)
            return rng.choice(
                [vector, np.repeat(vector, 2)[::2], np.ma.array(vector, mask=[x is None for x in values])]
            )
        if rng.random() < 0.4:
            objects = np.empty(len(raw), dtype=object)
            for i, x in enumerate(raw):
                objects[i] = x
            return objects
        return rng.choice([list, tuple])(raw)


def one_type(cells: list[Any]) -> list[Any]:
    """Plain cells as attributes hold them: an int becomes a float if there is one at the same place in any cell,
    and a dict has no entries without a value."""
    floats = set()

    def look(x: Any, place: tuple[Any, ...]) -> None:
        if isinstance(x, float):
            floats.add(place)
        for key, item in x.items() if isinstance(x, dict) else enumerate(x) if isinstance(x, list) else ():
            look(item, (*place, key if isinstance(x, dict) else 0))

    def give(x: Any, place: tuple[Any, ...]) -> Any:
        if isinstance(x, dict):
            return {key: give(item, (*place, key)) for key, item in x.items() if item is not None}
        if isinstance(x, list):
            return [give(item, (*place, 0)) for item in x]
        return float(x) if type(x) is int and place in floats else x

    for cell in cells:
        look(cell, ())
    return [give(cell, ()) for cell in cells]


def places(form: Form, place: tuple[Any, ...] = ()) -> Iterator[tuple[tuple[Any, ...], Form]]:
    """Every place in the cells of this form, and the form of what is there."""
    yield place, form
    if not isinstance(form, str):
        kind, inner = form
        for key, part in inner.items() if kind == "dict" else [(0, inner)]:
            yield from places(part, (*place, key))


@unittest.skipUnless(has("pandas") or REQUIRE_ARROW, "pandas is not installed")
class Pandas(unittest.TestCase):
    def read(self, cells: Any) -> list[Any]:
        """The attributes of the nodes of a data frame with this column of objects, ``None`` for those without."""
        import pandas as pd

        column = pd.Series(cells, dtype=object)
        nodes = pd.DataFrame({"id": pd.Series([f"{i:03}" for i in range(len(column))], dtype=object), "x": column})
        no_edges = pd.DataFrame({"source": [], "target": []}, dtype=object)
        return [attrs.get("x") for _, attrs in cg.from_arrow(no_edges, nodes).nodes(data=True)]

    def test_random_objects_give_the_values_that_they_stand_for(self) -> None:
        seen: collections.Counter[str] = collections.Counter()
        for seed in range(400):
            rng = random.Random(seed)
            maker = Cells(rng)
            form = maker.form()
            cells = [maker.cell(form) for _ in range(rng.randrange(6))]
            if rng.random() < 0.3 and form == "float":
                cells.append((2**60, 2**60))  # an integer next to floats
            seen[form if isinstance(form, str) else form[0]] += len(cells)
            with self.subTest(seed=seed, form=form, cells=[x for x, _ in cells]), warnings.catch_warnings():
                warnings.simplefilter("ignore")  # NumPy warns of values that overflow a float16
                self.assertEqual(typed(self.read([x for x, _ in cells])), typed(one_type([x for _, x in cells])))
        self.assertGreater(min(seen.values()), 50, seen)

    def test_objects_of_two_types_at_one_place_are_refused(self) -> None:
        wrong = {"bool": True, "int": 3, "float": 0.5, "str": "3", "list": [[]], "dict": {}}
        names = {
            "bool": "bools",
            "int": "integers",
            "float": "floats",
            "str": "strings",
            "list": "lists",
            "dict": "dicts",
        }
        found = set()
        for seed in range(400):
            rng = random.Random(seed)
            maker = Cells(rng)
            form = maker.form()
            place, there = rng.choice([*places(form)])
            kind = there if isinstance(there, str) else there[0]
            other = rng.choice([name for name in wrong if name != kind and {name, kind} != {"int", "float"}])

            def spoiled(form: Form, at: tuple[Any, ...], other: str = other, maker: Cells = maker) -> Any:
                """A whole cell with another type at one place."""
                if not at:
                    return wrong[other] if isinstance(wrong[other], (list, dict)) else maker.scalar(other)[0]
                if form[0] == "list":
                    return [spoiled(form[1], at[1:])]
                return {
                    k: spoiled(part, at[1:]) if k == at[0] else maker.cell(part, True)[0] for k, part in form[1].items()
                }

            cells = [maker.cell(form, whole=True)[0], spoiled(form, place), *(maker.cell(form)[0] for _ in range(2))]
            rng.shuffle(cells)
            found.add(frozenset({kind, other}))
            one, two = names[kind], names[other]
            message = f"column 'x' (of the nodes )?holds ({one} next to {two}|{two} next to {one}), which have no "
            with (
                self.subTest(seed=seed, form=form, cells=cells),
                warnings.catch_warnings(),
                self.assertRaisesRegex(TypeError, message),
            ):
                warnings.simplefilter("ignore")
                self.read(cells)
        self.assertEqual(len(found), 14)  # all pairs but integers and floats

    def test_numbers_of_numpy_next_to_floats(self) -> None:
        import numpy as np

        # PyArrow reads the unsigned ones as signed, and 0.5 as 0 where an integer comes first.
        near = 2**64 - 2048  # the largest that a float is equal to
        for value, equal in ((near, True), (2**64 - 1, False), (2**63, True), (2**53 + 1, False), (2**53, True)):
            for number in (value, np.uint64(value)):
                columns: list[list[Any]] = [[number, 0.5], [0.5, number], [np.float16(0.5), number]]
                nested: list[list[Any]] = [[[x], [y]] for x, y in columns]
                nested += [[{"k": x}, {"k": y}] for x, y in columns]
                nested += [[np.array([value], "u8"), [0.5]], [np.array([0.5]), np.array([value], "u8")]]
                for cells in [*columns, *nested]:
                    with self.subTest(cells=cells):
                        if equal:
                            read = str(self.read(cells))
                            self.assertIn(repr(float(value)), read)
                            self.assertIn("0.5", read)
                        else:
                            message = f"column 'x' holds {value} next to floats, and no float is equal to it$"
                            with self.assertRaisesRegex(TypeError, message):
                                self.read(cells)
        self.assertEqual(typed(self.read([np.float16(0.5), 100000])), typed([0.5, 100000.0]))
        for beyond in (10**400, -(10**5000)):
            with self.assertRaisesRegex(TypeError, "holds an integer of [0-9]+ bits next to floats"):
                self.read([0.5, beyond])
        # Alone they are integers, of which attributes hold those of 64 signed bits and weights the others, too.
        for cells in ([np.uint64(2**64 - 1), 1], [[2**63]], [{"k": np.array([2**64 - 1], "u8")}]):
            with self.subTest(cells=cells), self.assertRaises(cg.LimitExceededError):
                self.read(cells)
        for cells in ([2**64], [2**63, -1], [[-(2**63) - 1]]):
            with (
                self.subTest(cells=cells),
                self.assertRaisesRegex(TypeError, "column 'x' holds integers that are too large"),
            ):
                self.read(cells)
        import pandas as pd

        weights = pd.Series([np.uint64(2**64 - 1), None, 2**63], dtype=object)
        edges = cg.from_arrow(pd.DataFrame({**ENDS, "weight": weights}), default_weight=7).edges()
        self.assertEqual([w for _, _, w in edges], [2**64 - 1, 2**63, 7])

    def test_keys_of_dicts_are_names(self) -> None:
        import numpy as np

        class Alone(str):
            __hash__ = object.__hash__
            __eq__ = object.__eq__

        # PyArrow makes one field of a text and the same bytes, and reads one of the two.
        for key in (b"a", np.bytes_(b"a"), 1, None, ("a",)):
            for cells in (
                [{key: 1}, {"a": 2}],
                [{"a": 2}, {key: 1}],
                [{"a": 2, key: 1}],
                [[{key: 1}, {"a": 2}]],
                [{key: 1}],
            ):
                name = type(key).__name__
                message = f"^column 'x' of the nodes holds dicts with keys of type {name}; they must be strings$"
                with self.subTest(cells=cells), self.assertRaisesRegex(TypeError, message):
                    self.read(cells)
        with self.assertRaisesRegex(
            TypeError, "^column 'x' of the nodes holds dicts with two keys of the same characters$"
        ):
            self.read([{Alone("a"): 1, Alone("a"): 2}])
        cells = [{Loose("K"): 1}, {"k": 2}, {Color.RED: 3, "red": 4}]
        self.assertEqual(self.read(cells), [{"K": 1}, {"k": 2}, {"Red": 3, "red": 4}])

    def test_a_missing_number_has_any_type(self) -> None:
        import numpy as np
        import pandas as pd

        for number in (np.float16, np.float32, np.float64, np.longdouble, float):
            missing = number("nan")
            for values in ([1.5], ["a"], [True], [7], [[1]], []):
                with self.subTest(number=number.__name__, values=values):
                    self.assertEqual(typed(self.read([missing, *values])), typed([None, *values]))
                    self.assertEqual(typed(self.read([[missing, *values]])), typed([[None, *values]]))
                    self.assertEqual(
                        typed(self.read([{"k": missing}, *({"k": x} for x in values)])),
                        typed([{}, *({"k": x} for x in values)]),
                    )
        # A NaN in a column of Arrow is a value, also in pandas.
        column = pd.Series([math.nan, None, 1.0], dtype=object)
        arrow = pd.arrays.ArrowExtensionArray(pa.array([math.nan, None, 1.0]))
        for x, expected in ((column, [None, None, 1.0]), (arrow, [math.nan, None, 1.0])):
            nodes = pd.DataFrame({"id": ["0", "1", "2"], "x": x})
            s = cg.from_arrow(pd.DataFrame({"source": [], "target": []}, dtype=object), nodes)
            self.assertEqual(typed([attrs.get("x") for _, attrs in s.nodes(data=True)]), typed(expected))

    def test_objects_within_objects(self) -> None:
        import numpy as np
        import pandas as pd

        def nested(levels: int, inner: Any = 1) -> Any:
            for _ in range(levels):
                inner = [inner]
            return inner

        self.assertEqual(self.read([nested(32)]), [nested(32)])
        # To write out all that they contain would never end, and PyArrow does not notice it.
        itself: list[Any] = []
        itself.extend([itself, itself])
        first: list[Any] = [1]
        second = {"k": first, "l": first}
        first.extend([second, second])
        array = np.empty(2, dtype=object)
        array[:] = [array, array]
        for x in (nested(33), nested(40), itself, first, second, array):
            for cells in ([x], [x, None, x], [{"k": x}]):
                # (Those with a number in them have two types at one place, which is noticed first.)
                message = " holds (values that are nested too deeply, which attributes cannot|integers next to dicts,)"
                with self.subTest(x=type(x).__name__), self.assertRaisesRegex(TypeError, message):
                    self.read(cells)
        ends = {"source": ["a"], "target": ["b"]}
        for levels, multigraph in ((30, True), (31, True), (32, False)):
            frame = pd.DataFrame({**ends, "x": pd.Series([nested(levels)], dtype=object)})
            refused = (
                self.assertRaisesRegex(TypeError, "nested too deeply") if levels == 31 else contextlib.nullcontext()
            )
            with self.subTest(levels=levels, multigraph=multigraph), refused:
                self.assertEqual(cg.from_arrow(frame, multigraph=multigraph).edge_count, 1)
        # What occurs many times is there as often.
        same, table = ["a", None], {"k": [1, 2], "l": 0.5}
        self.assertEqual(self.read([[same, same, None], [same], []]), [[same, same, None], [same], []])
        self.assertEqual(
            self.read([{"p": table, "q": [table, table]}, {"q": [None, table]}]),
            [{"p": table, "q": [table, table]}, {"q": [None, table]}],
        )
        # Arrays of NumPy are lists as well, whatever their shape.
        box = np.empty((), dtype=object)
        box[()] = np.int8(3)
        cells = [np.array([[1, 2], [3, 4]], "u1"), [[5], np.array([-6])]]
        self.assertEqual(self.read(cells), [[[1, 2], [3, 4]], [[5], [-6]]])
        self.assertEqual(typed(self.read([box, np.array(4), 5])), typed([3, 4, 5]))
        self.assertEqual(self.read([np.array(["a", "b"]), ["c"]]), [["a", "b"], ["c"]])

    def test_scalars_of_arrow_are_the_values_of_their_column(self) -> None:
        import pandas as pd

        def column(array: Any) -> list[Any]:
            nodes = pa.table({"id": [f"{i:03}" for i in range(len(array))], "x": array})
            no_edges = pa.table({"source": pa.array([], pa.string()), "target": pa.array([], pa.string())})
            return [attrs.get("x") for _, attrs in cg.from_arrow(no_edges, nodes).nodes(data=True)]

        numbers, texts = (pa.map_(pa.string(), kind) for kind in (pa.int64(), pa.string()))
        nan = math.nan
        for array in (
            pa.array([[("a", "red")], None, [], [("a", None), ("b", "")]], texts),
            pa.array([[("a", 7)], [("b", 2**62)]], numbers),
            pa.array([nan, None, 1.5]),
            pa.array([nan, 0.5], pa.float32()),
            pa.array([[nan, None], [], None]),
            pa.array(
                [{"k": [("a", nan)], "l": 1}, {"l": None}],
                pa.struct({"k": pa.map_(pa.string(), pa.float64()), "l": pa.int8()}),
            ),
            pa.array(["x", "y", None, "x"]).dictionary_encode(),
            pa.array([2**64 - 2**63 - 1, 0], pa.uint64()),
        ):
            with self.subTest(array.type):
                self.assertEqual(typed(self.read(list(array))), typed(column(array)))
                # What pandas calls missing is so beside them, too, and in lists and dicts there are columns as well.
                self.assertEqual(typed(self.read([pd.NA, *array, nan])), typed([None, *column(array), None]))
                nested = [[*array], {"k": array[0]}]
                self.assertEqual(typed(self.read(nested[:1])), typed([column(array)]))
                self.assertEqual(typed(self.read(nested[1:])), typed([{"k": column(array)[0]}]))
        twice = pa.scalar([("a", 1), ("a", 2)], numbers)
        with self.assertRaisesRegex(cg.InvalidValueError, "column 'x': the map has two entries 'a'"):
            self.read([twice])
        # Of several types, or beside objects of Python, they are what they stand for: a map is a dict.
        small = pa.scalar([("a", 3)], pa.map_(pa.string(), pa.int8()))
        one = pa.scalar([("a", 1)], numbers)
        for cells, expected in (
            ([one, small, {"a": 4}], [{"a": 1}, {"a": 3}, {"a": 4}]),
            ([[one, None], [small]], [[{"a": 1}, None], [{"a": 3}]]),
            ([pa.scalar([[("a", 1)], None], pa.list_(numbers))], [[{"a": 1}, None]]),
            (
                [pa.scalar({"k": [("a", 1)]}, pa.struct({"k": numbers})), {"k": small}],
                [{"k": {"a": 1}}, {"k": {"a": 3}}],
            ),
            ([pa.scalar(1), pa.scalar(2.5), 3], [1.0, 2.5, 3.0]),
        ):
            with self.subTest(cells=cells):
                self.assertEqual(typed(self.read(cells)), typed(expected))
        with self.assertRaisesRegex(TypeError, "^column 'x' of the nodes holds maps with two entries of one key$"):
            self.read([twice, small])

    def test_a_container_can_make_what_it_holds_in_one_object(self) -> None:
        """As from other inputs, each item is read before the next one is asked for."""
        import numpy as np

        class Samples(list[Any]):
            def __iter__(self) -> Iterator[Any]:
                buffer: list[Any] = [None]
                for buffer[0] in super().__iter__():
                    yield buffer

        class Arrays(tuple[Any, ...]):
            def __iter__(self) -> Iterator[Any]:
                buffer = {"k": np.zeros(1)}
                for buffer["k"][0] in super().__iter__():
                    yield buffer

        class Table(dict[str, Any]):
            def items(self) -> Any:
                return zip(self, Samples(self.values()), strict=True)

        cells = [Samples([0, 1]), [Samples([2]), Samples([3, 4])]]
        self.assertEqual(self.read(cells[:1]), [[[0], [1]]])
        self.assertEqual(self.read(cells[1:]), [[[[2]], [[3], [4]]]])
        self.assertEqual(self.read([Arrays((0.5, 1.5))]), [[{"k": [0.5]}, {"k": [1.5]}]])
        self.assertEqual(self.read([Table(x=1, y=2), {"y": [3]}]), [{"x": [1], "y": [2]}, {"y": [3]}])
        for mixed in ([0.5, True], [True, 0.5]):
            message = "^column 'x' of the nodes holds bools next to floats"
            with self.subTest(mixed), self.assertRaisesRegex(TypeError, message):
                self.read([Samples(mixed)])

    def test_objects_that_attributes_cannot_hold_are_named(self) -> None:
        import numpy as np
        import pandas as pd

        day = datetime.date(2026, 1, 1)
        others: list[tuple[Any, str]] = [
            (day, r"date32\[day\] values, which attributes cannot hold; cast it or leave it out"),
            (pd.Timestamp(day), "timestamp"),
            (np.datetime64(day, "s"), "timestamp"),
            (datetime.timedelta(1), "duration"),
            (np.timedelta64(1, "s"), "duration"),
            (decimal.Decimal("1.5"), r"decimal128\(2, 1\) values"),
            (b"a", "binary values"),
            (np.array([b"a"]), r"NumPy arrays of \|S1 values, which attributes cannot hold"),
            (np.array([day], "M8[ns]"), r"NumPy arrays of datetime64\[ns\] values"),
            (np.array([1j]), "NumPy arrays of complex128 values"),
            (np.zeros(1, [("a", "i4")]), "NumPy arrays of "),
            (frozenset({1}), "sets, which have no order"),
        ]
        for x, message in others:
            for cells in ([x], [None, x, 1], ["a", x], [[x]], [[1.5], [x]], [{"k": x}, {"k": True}]):
                with (
                    self.subTest(x=type(x).__name__, cells=cells),
                    self.assertRaisesRegex(TypeError, f"^column 'x' of the nodes holds {message}"),
                ):
                    self.read(cells)
        for x in (
            object(),
            range(3),
            1j,
            np.longdouble(1.5),
            collections.deque([1]),
            pd.Series([1]),
            np.datetime64(day),
        ):
            name = type(x).__name__
            message = f"^the nodes cannot be read as an Arrow table: column 'x' has an object of type {name}: "
            for cells in ([x], [1.5, x], [{"k": [x]}]):
                with self.subTest(x=type(x).__name__), self.assertRaisesRegex(TypeError, message):
                    self.read(cells)
        frame = pd.DataFrame({**ENDS, "weight": pd.Series([decimal.Decimal(1)] * 3, dtype=object)})
        with self.assertRaisesRegex(TypeError, "^column 'weight' of the edges must hold integers, not decimal128"):
            cg.from_arrow(frame)
        # Should another version of PyArrow take one of them for a number, that is no reason to lose it.
        message = "^column 'x' of the nodes holds objects of type date, which attributes cannot hold; cast it or "
        willing = mock.patch.object(_arrow._Arrays, "unsupported", return_value=None)
        with willing, self.assertRaisesRegex(TypeError, message):
            self.read([day])

    def test_frames(self) -> None:
        import pandas as pd

        frame = pd.DataFrame(
            {
                "source": pd.Categorical(["a", "b", "a"]),
                "target": ["b", "c", "c"],
                "weight": pd.array([1, None, 3], dtype="Int64"),
                "km": [0.5, math.nan, 2.0],
                "stops": [["x", "y"], [], None],
                "open": [True, False, True],
            }
        )
        expected = [
            ("a", "b", 1, {"km": 0.5, "open": True, "stops": ["x", "y"]}),
            ("a", "c", 3, {"km": 2.0, "open": True}),
            ("b", "c", 1, {"open": False, "stops": []}),
        ]
        s = cg.from_arrow(frame)
        self.assertEqual(s.edges(data=True), expected)
        edges, nodes = (table.to_pandas() for table in cg.to_arrow(s))
        self.assertEqual(cg.from_arrow(edges, nodes).content_digest(), s.content_digest())
        with self.assertRaisesRegex(TypeError, "^column 'weight' of the edges .*those of its type Int64"):
            cg.from_arrow(frame.assign(weight=[1, None, 3]))
        # The types of Arrow in pandas hold everything that a table does, also an integer next to a null.
        for seed in range(80):
            s = random_snapshot(random.Random(seed))
            frames = [table.to_pandas(types_mapper=pd.ArrowDtype) for table in cg.to_arrow(s)]
            with self.subTest(seed=seed):
                back = cg.from_arrow(*frames, directed=s.directed, multigraph=s.multigraph)
                self.assertEqual(back.content_digest(), s.content_digest())
        with self.assertRaisesRegex(TypeError, "^the edges cannot be read as an Arrow table: "):
            cg.from_arrow(frame.assign(mixed=["x", 1, 2]))

    def test_an_index_is_a_column_if_it_has_a_name(self) -> None:
        import pandas as pd

        frame = pd.DataFrame({"source": ["a", "b", "a", "a"], "target": ["b", "c", "b", "c"], "weight": [1, 2, 3, 4]})
        chosen = frame.iloc[[3, 0, 1]]  # with the index 3, 0, 1, which has no name
        self.assertEqual(
            cg.from_arrow(chosen).edges(data=True), [("a", "b", 1, {}), ("a", "c", 4, {}), ("b", "c", 2, {})]
        )
        total = cg.from_arrow(frame.groupby(["source", "target"]).sum())
        self.assertEqual(total.edges(data=True), [("a", "b", 4, {}), ("a", "c", 4, {}), ("b", "c", 2, {})])
        nodes = pd.DataFrame({"size": [1, 2]}, index=pd.Index(["a", "z"], name="id"))
        s = cg.from_arrow(frame[:1], nodes)
        self.assertEqual(s.nodes(data=True), [("a", {"size": 1}), ("b", {}), ("z", {"size": 2})])

    def test_an_index_is_told_by_its_name_whatever_that_looks_like(self) -> None:
        import pandas as pd

        ends, node = {"source": ["s"], "target": ["t"]}, {"id": ["n"]}
        # PyArrow gives the second name to an index without one.
        for name in ("row", "__index_level_0__", "__index_level_5__", "", None):
            for index in (pd.Index([71], name=name), pd.RangeIndex(71, 72, name=name)):
                attrs = {} if name is None else {name: 71}
                with self.subTest(index=index):
                    s = cg.from_arrow(pd.DataFrame(ends, index=index), pd.DataFrame(node, index=index))
                    self.assertEqual(s.edges(data=True), [("s", "t", 1, attrs)])
                    self.assertEqual(s.node_attrs("n"), attrs)

    def test_every_kind_of_column_and_index_keeps_its_values(self) -> None:
        import pandas as pd

        def dtypes(names: str, *types: Any) -> list[Any]:
            return [*names.split(), *(pd.ArrowDtype(type_) for type_ in types), object, "category"]

        big = 2**53 + 1  # no float is equal to it, and pandas makes floats of integers in many places
        kinds: list[tuple[list[Any], list[Any]]] = [
            ([1, -128, 127], dtypes("int8 int16 int32 int64 Int8 Int16 Int32 Int64", pa.int8())),
            ([1, 0, 255], dtypes("uint8 uint16 uint32 uint64 UInt8 UInt16 UInt32 UInt64", pa.uint8())),
            ([big, -big, 2**63 - 1], dtypes("int64 Int64", pa.int64())),
            ([big, 0, 2**63 - 1], dtypes("uint64 UInt64", pa.uint64())),
            ([0.5, -0.0, math.inf], dtypes("float32 float64 Float32 Float64", pa.float32(), pa.float64())),
            ([True, False, True], dtypes("bool boolean", pa.bool_())),
            (["x", "", "é"], [None, *dtypes("string", pa.string(), pa.large_string())]),
        ]
        no_edges = pd.DataFrame({"source": [], "target": []}, dtype=object)
        ids, other = ["a", "b", "c"], ["p", "q", "r"]
        read = 0
        for values, types_ in kinds:
            for dtype, gap in itertools.product(types_, (None, 0, 2)):
                cells = [None if i == gap else value for i, value in enumerate(values)]
                frames = {
                    "codes": pd.DataFrame(
                        {"id": ids},
                        index=pd.MultiIndex(
                            levels=[pd.Index(values[:2], dtype=dtype), other],
                            codes=[[-1 if i == gap else i % 2 for i in range(3)], [2, 1, 0]],
                            names=["x", None],
                        ),
                    )
                }
                # Other than its labels, a column and an index of these types cannot lack an entry.
                if gap is None or not re.fullmatch("u?int[0-9]+|bool", str(dtype)):
                    column = pd.Series(cells, dtype=dtype)
                    frames["column"] = pd.DataFrame({"id": ids, "x": column})
                    frames["index"] = pd.DataFrame({"id": ids}, index=pd.Index(column, name="x"))
                    levels = pd.MultiIndex.from_arrays([other, column], names=[None, "x"])
                    frames["level"] = pd.DataFrame({"id": ids}, index=levels)
                for form, frame in frames.items():
                    held = [cells[i] if form != "codes" or i == gap else values[i % 2] for i in range(3)]
                    with self.subTest(form=form, dtype=str(dtype), cells=cells):
                        s = cg.from_arrow(no_edges, frame)
                        self.assertEqual(typed([attrs.get("x") for _, attrs in s.nodes(data=True)]), typed(held))
                        read += 1
        self.assertGreater(read, 500)
        # A column of objects has one type, too, for which an int becomes the equal float.
        frame = pd.DataFrame({"id": ids, "x": pd.Series([1, 0.5, None], dtype=object)})
        self.assertEqual(typed(cg.from_arrow(no_edges, frame).node_attrs("a")), typed({"x": 1.0}))
        for mixed in ([big, 0.5, None], [True, 1, None], ["1", 1, None]):
            with (
                self.subTest(mixed=mixed),
                self.assertRaisesRegex(TypeError, "^the nodes cannot be read as an Arrow table: "),
            ):
                cg.from_arrow(no_edges, frame.assign(x=pd.Series(mixed, dtype=object)))

    def test_levels_and_the_labels_that_rows_lack(self) -> None:
        import pandas as pd

        ends = {"source": ["a", "b", "c"], "target": ["b", "c", "d"]}
        weights = pd.Index([2**64 - 1, 2**63 + 1], dtype="uint64")
        for codes, expected in (([1, -1, 0], [2**63 + 1, 7, 2**64 - 1]), ([-1] * 3, [7] * 3)):
            levels = pd.MultiIndex(levels=[weights, ["x"]], codes=[codes, [0] * 3], names=["weight", None])
            s = cg.from_arrow(pd.DataFrame(ends, index=levels), default_weight=7)
            self.assertEqual([w for _, _, w in s.edges()], expected)
        levels = pd.MultiIndex.from_arrays([pd.Categorical(ends["source"]), ends["target"]], names=["source", "target"])
        frame = pd.DataFrame({"x": [1, 2, 3]}, index=levels)
        edges: list[Any] = [("a", "b", 1, {"x": 1}), ("b", "c", 1, {"x": 2}), ("c", "d", 1, {"x": 3})]
        self.assertEqual(cg.from_arrow(frame).edges(data=True), edges)
        # A part of a frame has the levels of the whole, whose labels need not all have an Arrow type.
        levels = pd.MultiIndex.from_arrays([["p", 1, "q"], [4, 5, 6]], names=["mixed", "n"])
        frame = pd.DataFrame(ends, index=levels)
        with self.assertRaisesRegex(TypeError, "^the edges cannot be read as an Arrow table: "):
            cg.from_arrow(frame)
        edges = [("a", "b", 1, {"mixed": "p", "n": 4}), ("c", "d", 1, {"mixed": "q", "n": 6})]
        self.assertEqual(cg.from_arrow(frame.iloc[[0, 2]]).edges(data=True), edges)
        self.assertEqual(cg.from_arrow(frame.iloc[:0]).edge_count, 0)

    def test_what_an_array_raises_comes_through(self) -> None:
        # The types of other libraries convert their arrays themselves. Here one of pandas plays the part.
        import pandas as pd

        ends = {"source": ["a", "b"], "target": ["b", "c"]}
        frame = pd.DataFrame({**ends, "x": pd.array([1, 2], dtype="Int64")})
        frames = {
            "column": frame,
            "index": frame.set_index("x"),
            "level": frame.set_index([pd.Index([3, 4]), "x"]),
        }
        for kind in (OverflowError, LookupError, pa.ArrowInvalid, pa.ArrowNotImplementedError):
            error = kind("no such cell")
            convert = mock.patch.object(pd.arrays.IntegerArray, "__arrow_array__", side_effect=error)
            for place, edges in frames.items():
                with self.subTest(kind=kind.__name__, place=place):
                    with convert, self.assertRaises(kind) as caught:
                        cg.from_arrow(edges)
                    self.assertIs(caught.exception, error)
                    self.assertEqual((error.args, error.__cause__), (("no such cell",), None))
        for edges in frames.values():
            self.assertEqual([attrs for *_, attrs in cg.from_arrow(edges).edges(data=True)], [{"x": 1}, {"x": 2}])

    def test_random_indexes(self) -> None:
        import pandas as pd

        def entries(rng: random.Random, name: Any, rows: int) -> list[Any]:
            """The entries of a level. What one without a name holds does not matter."""
            if name is None:
                return rng.choices([1, "x", None, 0.5], k=rows)
            return rng.choices(rng.choice([range(9), ["x", "y", None], [2**53 + 1, 3, None]]), k=rows)

        names = [None, None, "row", "x", "__index_level_0__", "__index_level_1__", 0, 1, 2, ("a", "b")]
        read = refused = 0
        for seed in range(300):
            rng = random.Random(seed)
            rows, labels = rng.randrange(4), rng.sample(names, rng.choice([1, 1, 2, 3]))
            columns: dict[Any, list[Any]] = {"id": [f"n{i}" for i in range(rows)]}
            columns.update(
                (name, [7] * rows) for name in rng.sample(["x", "y", "row", 2, ("a", "b")], rng.randrange(3))
            )
            levels = [entries(rng, name, rows) for name in labels]
            index: Any
            if len(labels) == 1 and rng.random() < 0.3:
                index, levels = pd.RangeIndex(5, 5 + rows, name=labels[0]), [list(range(5, 5 + rows))]
            elif len(labels) == 1 and rng.random() < 0.5:
                index = pd.Index(levels[0], name=labels[0], dtype=object if None in levels[0] else None)
            else:
                index = pd.MultiIndex.from_arrays(levels, names=labels)
            frame = pd.DataFrame(columns, index=index, dtype=None if rows else object)
            named = [(name, level) for name, level in zip(labels, levels, strict=True) if name is not None]
            edges = pd.DataFrame({"source": [], "target": []}, dtype=object)
            with self.subTest(seed=seed, labels=labels, columns=list(columns)):
                if {name for name, _ in named} & set(columns):
                    refused += 1
                    message = (
                        r"^the nodes have two columns ('x'|'row'|2|\('a', 'b'\)), one of which is the index \(rename"
                    )
                    with self.assertRaisesRegex(cg.InvalidValueError, message):
                        cg.from_arrow(edges, frame)
                    continue
                read += 1
                cells = [*columns.items(), *named]
                expected = [
                    (f"n{i}", {str(name): column[i] for name, column in cells[1:] if column[i] is not None})
                    for i in range(rows)
                ]
                self.assertEqual(typed(cg.from_arrow(edges, frame).nodes(data=True)), typed(expected))
        self.assertGreater(min(read, refused), 20)

    def test_tables_that_were_made_from_data_frames(self) -> None:
        import pandas as pd

        ends = {"source": ["s"], "target": ["t"]}
        index = pd.MultiIndex.from_tuples([(71, 72)], names=["__index_level_0__", None])
        table = pa.Table.from_pandas(pd.DataFrame(ends, index=index))
        self.assertEqual(table.column_names, ["source", "target", "__index_level_0__", "__index_level_1__"])
        for data in (table, Stream(table)):
            s = cg.from_arrow(data)
            self.assertEqual(s.edges(data=True), [("s", "t", 1, {"__index_level_0__": 71})])
        # The columns of a table are those that it has: an argument can name the other one, too, ...
        s = cg.from_arrow(table, weight="__index_level_1__")
        self.assertEqual(s.edges(data=True), [("s", "t", 72, {"__index_level_0__": 71})])
        # ... and a range is none that PyArrow only notes in the metadata.
        ranges = pd.DataFrame(ends, index=pd.RangeIndex(71, 72, name="row"))
        self.assertEqual(cg.from_arrow(pa.Table.from_pandas(ranges)).edges(data=True), [("s", "t", 1, {})])
        table = pa.Table.from_pandas(ranges, preserve_index=True)
        self.assertEqual(cg.from_arrow(table).edges(data=True), [("s", "t", 1, {"row": 71})])
        # Nothing is left out for metadata that pandas did not write.
        for other in (
            '{"index_columns": ["row"]}',
            '{"index_columns": ["row"], "columns": []}',
            "3",
            "3.1.2",
            "[]",
            "",
        ):
            with self.subTest(metadata=other):
                s = cg.from_arrow(table.replace_schema_metadata({"pandas": other}))
                self.assertEqual(s.edges(data=True), [("s", "t", 1, {"row": 71})])

    def test_data_frames_that_are_refused(self) -> None:
        import pandas as pd

        frame = pd.DataFrame({"source": ["a"], "target": ["b"]})
        for column, message in (
            ([1j], "Unsupported numpy type"),
            ([2**70], "too (big|large)"),  # the size of a C long depends on the system
            ([object()], "Could not convert"),
        ):
            with (
                self.subTest(column=column),
                self.assertRaisesRegex(TypeError, f"^the edges cannot be read .*{message}"),
            ):
                cg.from_arrow(frame.assign(x=column))
        # PyArrow would make a list of a set, in the order of the hashes, and 1.0 of a True.
        sets, bools = "sets, which have no order", "bools next to floats"
        objects: list[tuple[Any, Any, str]] = [
            ({"x", "y"}, None, sets),
            (["x"], {"x", "y"}, sets),
            ({"k": [None, {1}]}, {"k": []}, sets),
            ([[], [1.5, None]], [[False]], bools),
            ({"k": 1.5}, {"k": True}, bools),
            (0.5, True, bools),
        ]
        nodes = pd.DataFrame({"id": ["a", "b"]})
        for first, second, what in objects:
            cells = pd.Series([first, second], dtype=object)
            frames = [nodes.assign(x=cells)]
            if isinstance(first, float):
                index = pd.Index(cells, name="x")
                frames += [nodes.assign(x=cells.astype("category")), nodes.set_index(index)]
                frames.append(nodes.set_index([index, pd.Index([1, 2])]))
            for refused in frames:
                with (
                    self.subTest(cells=cells.tolist()),
                    self.assertRaisesRegex(TypeError, f"^column 'x' of the nodes holds {what}"),
                ):
                    cg.from_arrow(frame, refused)
        twice = pd.DataFrame([["a", "b", 1, 2]], columns=["source", "target", "x", "x"])
        with self.assertRaisesRegex(cg.InvalidValueError, "^the edges have two columns 'x'$"):
            cg.from_arrow(twice)


class WithoutPyArrow(unittest.TestCase):
    """What the functions say where PyArrow is not installed."""

    def test_the_error_names_the_package(self) -> None:
        class Table:
            def __arrow_c_stream__(self, requested_schema: object | None = None) -> object:
                raise AssertionError("nobody can read this")

        s = cg.from_edges([("a", "b")])
        workspace: Any = s.branch()
        with replaced_modules({"pyarrow": None}):  # importing it fails
            with self.assertRaisesRegex(ImportError, r"^from_arrow requires pyarrow \(pip install pyarrow\)$"):
                cg.from_arrow(Table())
            with self.assertRaisesRegex(ImportError, r"^to_arrow requires pyarrow \(pip install pyarrow\)$"):
                cg.to_arrow(s)
            # Whatever is wrong with the arguments is said first.
            wrong: list[tuple[Any, Any, str]] = [
                ([("a", "b")], None, "^edges must be an Arrow table .*, not list$"),
                (None, None, "^edges must be an Arrow table .*, not NoneType$"),
                (Table(), {"id": ["a"]}, "^nodes must be an Arrow table .*, not dict$"),
            ]
            for edges, nodes, message in wrong:
                with self.subTest(message=message), self.assertRaisesRegex(TypeError, message):
                    cg.from_arrow(edges, nodes)
            with self.assertRaisesRegex(cg.InvalidValueError, "need multigraph=True$"):
                cg.from_arrow(Table(), key="line")
            with self.assertRaisesRegex(TypeError, "^snapshot must be a Snapshot, not Graph"):
                cg.to_arrow(workspace)
        old = replaced_modules({"pyarrow": mock.Mock(__version__="17.0.0")})
        with old, self.assertRaisesRegex(ImportError, "^to_arrow requires pyarrow 18 or newer, not 17.0.0$"):
            cg.to_arrow(s)


if __name__ == "__main__":
    unittest.main()
