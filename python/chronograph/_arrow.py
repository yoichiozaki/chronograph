"""Arrow tables and data frames: :func:`from_arrow` and :func:`to_arrow`.

Tables come and go through PyArrow, which is optional and imported only by these two functions. The
native module copies the memory of whole columns, so no cell becomes a Python object.
"""

from __future__ import annotations

import contextlib
import copy
import decimal
import math
import operator
import sys
import types
from collections import Counter
from collections.abc import Callable, Iterable, Iterator, Sequence
from itertools import accumulate, chain
from typing import TYPE_CHECKING, Any, NamedTuple, SupportsIndex

from chronograph import _interop
from chronograph._errors import InvalidValueError
from chronograph._native import (
    Snapshot,
    _arrow_add_edges,
    _arrow_add_nodes,
    _arrow_arguments,
    _arrow_tables,
    _ArrowColumn,
    _draft,
    _watched,
)
from chronograph._types import ArrowStream

__all__ = ["ArrowTables", "from_arrow", "to_arrow"]

if TYPE_CHECKING:
    import pyarrow as pa
else:
    # What the annotations mean at run time (typing.get_type_hints): PyArrow is optional.
    pa = types.SimpleNamespace(Table=ArrowStream)

#: The most that an offset within an array of :func:`to_arrow` may be (read at each call).
_LIMIT = 2**31 - 1

#: Bytes per value of the types whose values lie side by side.
_WIDTHS = {
    **{f"{sign}int{bits}": bits // 8 for sign in ("", "u") for bits in (8, 16, 32, 64)},
    **{f"float{bits}": bits // 8 for bits in (16, 32, 64)},
}
_INTEGERS = frozenset(name for name in _WIDTHS if "int" in name)
_STRINGS = frozenset({"string", "large_string", "string_view"})
#: The types of single values, all of whose memory ``buffers()`` tells.
_FLAT = frozenset({"null", "bool", *_WIDTHS, *_STRINGS})
#: The types with items, entries or fields, by the names of the functions of ``pyarrow.types`` that tell them.
_NESTED = ("list", "large_list", "fixed_size_list", "list_view", "large_list_view", "map", "struct")
#: The types of the objects in data frames that are taken as they are, and what errors call them.
_OBJECTS = {
    bool: "bools",
    int: "integers",
    float: "floats",
    str: "strings",
    list: "lists",
    tuple: "lists",
    dict: "dicts",
}
_VALUES: type[Any] = type({}.values())


def _items(x: Any) -> tuple[Any, ...]:
    """The items that a list, a tuple or the values of a dict give. A class of its own can make all of them in one
    object, so each is copied before the next one is asked for."""
    if type(x).__iter__ in (list.__iter__, tuple.__iter__, _VALUES.__iter__):
        return tuple(x)
    return tuple([copy.deepcopy(item) for item in x])


def _entries(x: dict[Any, Any]) -> dict[Any, Any]:
    """The entries of a dict in the same way: those that it stores, unless its class overrides ``items``."""
    if type(x).items is dict.items:
        return dict.copy(x)
    return {_interop._name(key): copy.deepcopy(item) for key, item in x.items()}


#: What makes one of these of an object of a subclass: what it stores, whatever its class overrides, but for a
#: container what it gives. (A decimal is only looked at: pandas cannot tell that a signaling NaN is one.)
_STORED: tuple[tuple[Any, Callable[[Any], Any]], ...] = (
    (str, str.__str__),
    (int, operator.index),
    (float, float.__float__),
    (dict, _entries),
    (decimal.Decimal, lambda x: None if x.is_nan() else x),
    ((list, tuple, _VALUES), _items),
)


class ArrowTables(NamedTuple):
    """The content of a snapshot as two PyArrow tables, which :func:`to_arrow` makes: ``edges`` with a
    row per edge and ``nodes`` with a row per node. In this order they are the arguments of
    :func:`from_arrow`."""

    edges: pa.Table
    nodes: pa.Table


def _pyarrow(function: str) -> Any:
    try:
        import pyarrow
    except ImportError as exc:
        raise ImportError(f"{function} requires pyarrow (pip install pyarrow)") from exc
    # Older versions have no streams (14) or cannot convert the string views of Polars (15 to 17).
    if int(pyarrow.__version__.partition(".")[0]) < 18:
        raise ImportError(f"{function} requires pyarrow 18 or newer, not {pyarrow.__version__}")
    return pyarrow


def _distinct(columns: Sequence[tuple[str, str | None]]) -> None:
    """InvalidValueError if two of the ``(argument, name)`` pairs name the same column."""
    arguments: dict[str, str] = {}
    for argument, name in columns:
        if name is not None and arguments.setdefault(name, argument) != argument:
            raise InvalidValueError(f"{arguments[name]} and {argument} name the same column, {name!r}")


def _told_names(data: Any) -> Iterator[str]:
    """The names of the columns as the maker of a stream itself tells them, and for data frames of Polars
    and relations of DuckDB also those of the fields within the columns."""
    for names in (getattr(data, "columns", None), getattr(data, "column_names", None)):
        if isinstance(names, Iterable) and not isinstance(names, Iterator):
            yield from (name for name in names if isinstance(name, str))
    dtypes = getattr(data, "dtypes", None)
    types = list(dtypes) if isinstance(dtypes, (list, tuple)) else []
    for type_ in types:  # which grows by the types of the parts
        parts: Iterable[tuple[str, Any]] = ()
        if isinstance(fields := getattr(type_, "fields", None), list):  # Polars: a struct
            parts = [(field.name, field.dtype) for field in fields]
        elif hasattr(type_, "inner"):  # Polars: a list or an array
            parts = [("", type_.inner)]
        elif getattr(type_, "id", None) in ("struct", "list", "array", "map", "union"):  # DuckDB
            parts = type_.children
        for name, part in parts:
            yield name
            types.append(part)


def _once(title: str, names: Iterable[Any], hint: str = "") -> None:
    """InvalidValueError if two columns have the same name."""
    repeated = [name for name, n in Counter(names).items() if n > 1]
    if repeated:
        raise InvalidValueError(f"the {title} have two columns {repeated[0]!r}{hint}")


@contextlib.contextmanager
def _conversion(pyarrow: Any, title: str) -> Iterator[None]:
    """TypeError for what PyArrow cannot convert. Nothing of the caller or of another library may run in
    it: what that raises comes through as it is, also if its class is one of these."""
    try:
        yield
    except (pyarrow.ArrowInvalid, pyarrow.ArrowTypeError, pyarrow.ArrowNotImplementedError) as exc:
        raise TypeError(f"the {title} cannot be read as an Arrow table: {exc}") from exc


class _Objects:
    """Makes the Arrow array of a column of Python objects in a pandas data frame. The objects at one place decide
    on its type: the cells, or within them the items of all lists or the values of all dicts for one key.
    PyArrow finds types as well, but by rules of its own. It makes 1.0 of a ``True`` after a float, a negative
    number of a large ``numpy.uint64`` next to one, a list of a set, in an order that differs from run to run,
    and one field of the keys ``b"a"`` and ``"a"``, of which it reads one. So it only writes down what is
    found here."""

    def __init__(self, pyarrow: Any, title: str, name: object) -> None:
        self.pa, self.title, self.name = pyarrow, title, str(name)
        self.numpy, self.pandas = sys.modules["numpy"], sys.modules["pandas"]

    def holds(self, what: str) -> TypeError:
        return TypeError(f"column {self.name!r} of the {self.title} holds {what}")

    def unreadable(self, why: str) -> TypeError:
        return TypeError(f"the {self.title} cannot be read as an Arrow table: column {self.name!r} {why}")

    def is_vector(self, dtype: Any, dimensions: int) -> bool:
        """Whether NumPy arrays of this kind stay as they are: one row of numbers that PyArrow can read, which
        long doubles are not."""
        return dimensions == 1 and dtype.kind in "biuf" and dtype.char != "g" and bool(dtype.isnative)

    def plain(self, x: Any) -> Any:
        """``x`` as an object of one of the types in ``_OBJECTS``, as a vector (see :meth:`is_vector`), or as
        ``None`` if pandas calls it missing. An object of a type that attributes cannot hold stays as it is."""
        if isinstance(x, self.numpy.generic):
            x = x.item() if x.dtype.kind in "biuf" else x
        elif isinstance(x, self.numpy.ndarray):
            if type(x) is self.numpy.ndarray and self.is_vector(x.dtype, x.ndim):
                return x
            if (inner := _interop._unboxed(x)) is not x:
                return self.plain(inner)
            if x.dtype.kind not in "biufOUT":
                raise self.holds(
                    f"NumPy arrays of {x.dtype} values, which attributes cannot hold; cast it or leave it out"
                )
            x = x.tolist()
        elif isinstance(x, self.pa.Scalar):
            x = self.object_of(x)
        if x is None or type(x) in _OBJECTS:
            return x
        for type_, stored in _STORED:
            if isinstance(x, type_):
                return stored(x)
        if isinstance(x, (set, frozenset)):
            raise self.holds("sets, which have no order; make sorted lists of them")
        return None if self.pandas.isna(x) is True else x

    def object_of(self, x: Any) -> Any:
        """The object that a scalar of Arrow stands for: a dict for a map, which is a list of pairs for PyArrow."""
        pa = self.pa
        if not x.is_valid:
            return None
        if isinstance(x, pa.DictionaryScalar):
            return self.object_of(x.value)
        if isinstance(x, pa.MapScalar):
            pairs = [tuple(map(self.object_of, x[i])) for i in range(len(x))]
            if len(entries := dict(pairs)) < len(pairs):
                raise self.holds("maps with two entries of one key")
            return entries
        if isinstance(x, pa.StructScalar):
            return {field.name: self.object_of(x[i]) for i, field in enumerate(x.type)}
        return [*map(self.object_of, x.values)] if isinstance(x, pa.ListScalar) else x.as_py()

    def arrow_array(self, values: list[Any]) -> Any:
        """The array of scalars of one Arrow type, as in a column of Arrow: a NaN is a value there. None for all
        others, which count as the objects that they stand for."""
        pa, scalar = self.pa, self.pa.Scalar
        type_ = next(x.type for x in values if isinstance(x, scalar))
        if not all(x.type == type_ if isinstance(x, scalar) else self.is_missing(x) for x in values):
            return None
        try:
            return pa.concat_arrays([pa.repeat(x, 1) if isinstance(x, scalar) else pa.nulls(1, type_) for x in values])
        except (TypeError, ValueError, NotImplementedError):  # for a type that PyArrow cannot put together
            return None

    def is_missing(self, x: Any) -> bool:
        if x is None or isinstance(x, (list, tuple, dict, self.numpy.ndarray)):
            return x is None
        found = self.plain(x)
        return found is None or (type(found) is float and found != found)

    def array(self, values: list[Any], levels: int = _interop._MAX_DEPTH) -> Any:
        """The array of the objects at one place, whose containers nest at most ``levels`` deep."""
        pa, none, vector = self.pa, type(None), self.numpy.ndarray
        types, plain = set(map(type, values)), {none, *_OBJECTS}
        if vector in types and all(
            self.is_vector(*kind) for kind in {(x.dtype, x.ndim) for x in values if type(x) is vector}
        ):
            plain.add(vector)
        if not types <= plain:
            if any(issubclass(x, pa.Scalar) for x in types) and (own := self.arrow_array(values)) is not None:
                return own
            # What occurs again is read once, so that it is still one object.
            read = {id(x): x for x in values if type(x) not in plain}
            read = {key: self.plain(x) for key, x in read.items()}
            values = [read.get(id(x), x) for x in values]
            types = set(map(type, values))
        if float in types and not types <= {none, float}:
            values = [None if type(x) is float and x != x else x for x in values]
            types = set(map(type, values))
        if other := types - {none, vector, *_OBJECTS}:
            return self.refused(next(x for x in values if type(x) in other), len(values), levels)
        kinds = {_OBJECTS.get(type_, "lists") for type_ in types - {none}}
        if kinds == {"integers", "floats"}:
            values = [self.equal_float(x) if type(x) is int else x for x in values]
            kinds = {"floats"}
        if len(kinds) > 1:
            first, second = sorted(kinds, key=[*_OBJECTS.values()].index)[:2]
            if {"bools", "floats"} <= kinds:
                raise self.holds("bools next to floats, which have no common type")
            raise self.unreadable(f"holds {first} next to {second}, which have no common type")
        kind = next(iter(kinds), None)
        if kind in ("lists", "dicts"):
            return self.containers(kind, values, levels)
        if kind == "integers":
            numbers = [x for x in values if x is not None]
            low, high = min(numbers), max(numbers)
            if low < -(2**63) or high >= (2**64 if low >= 0 else 2**63):
                raise self.unreadable("holds integers that are too large for one type")
            return pa.array(values, pa.int64() if high < 2**63 else pa.uint64())
        type_ = {"bools": pa.bool_, "floats": pa.float64, "strings": pa.large_string, None: pa.null}[kind]()
        return pa.array(values, type_, from_pandas=True)  # which says that NaN is missing

    def equal_float(self, x: int) -> float:
        try:
            equal = float(x)
        except OverflowError:
            equal = math.inf
        if equal != x:
            shown = x if x.bit_length() <= 128 else f"an integer of {x.bit_length()} bits"
            raise self.unreadable(f"holds {shown} next to floats, and no float is equal to it")
        return equal

    def refused(self, x: Any, length: int, levels: int) -> Any:
        """An array without a value. Its type, which is that of PyArrow for an object that attributes cannot
        hold, is refused by its name where all types are checked."""
        try:
            type_ = self.pa.array([x], from_pandas=True).type
        except (TypeError, ValueError, NotImplementedError, OverflowError) as exc:
            raise self.unreadable(f"has an object of type {type(x).__name__}: {exc}") from exc
        if _Arrays(self.pa).unsupported(type_, levels) is None:
            raise self.holds(
                f"objects of type {type(x).__name__}, which attributes cannot hold; cast it or leave it out"
            )
        return self.pa.nulls(length, type_)

    def containers(self, kind: str, values: list[Any], levels: int) -> Any:
        """:meth:`array` for lists or dicts. One that occurs again in others is written once: a list can contain
        itself many times, and the number of its copies would grow with every level."""
        if levels == 0:
            raise self.holds("values that are nested too deeply, which attributes cannot hold; cast it or leave it out")
        there = [x for x in values if x is not None]
        if levels < _interop._MAX_DEPTH and len(set(map(id, there))) < len(there):
            different = {id(x): x for x in there}
            places = dict(zip(different, range(len(different)), strict=True))
            rows = self.pa.array([None if x is None else places[id(x)] for x in values], self.pa.int64())
            return self.pa.DictionaryArray.from_arrays(rows, self.array([*different.values()], levels))
        missing = self.pa.array([x is None for x in values]) if len(there) < len(values) else None
        return (self.lists if kind == "lists" else self.dicts)(values, missing, levels - 1)

    def lists(self, values: list[Any], missing: Any, levels: int) -> Any:
        vector = self.numpy.ndarray
        types = {x.dtype if type(x) is vector else None for x in values if x is not None}
        if len(types) == 1 and None not in types:
            empty = self.numpy.empty(0, *types)
            rows = [empty if x is None else x for x in values]
            items = self.pa.array(self.numpy.concatenate(rows), from_pandas=True)
        else:
            rows = [() if x is None else x.tolist() if type(x) is vector else tuple(x) for x in values]
            items = self.array([*chain.from_iterable(rows)], levels)
        ends = self.pa.array([*accumulate(map(len, rows), initial=0)], self.pa.int64())
        return self.pa.LargeListArray.from_arrays(ends, items, mask=missing)

    def dicts(self, values: list[Any], missing: Any, levels: int) -> Any:
        if not {*map(type, chain.from_iterable(x for x in values if x is not None))} <= {str}:
            values = [None if x is None else self.named(x) for x in values]
        keys = [*dict.fromkeys(chain.from_iterable(x for x in values if x is not None))]
        if not keys:
            return self.pa.array([None if x is None else {} for x in values], self.pa.struct([]))
        fields = [self.array([None if x is None else x.get(key) for x in values], levels) for key in keys]
        return self.pa.StructArray.from_arrays(fields, names=keys, mask=missing)

    def named(self, x: dict[Any, Any]) -> dict[str, Any]:
        """``x`` with the characters of its keys, whatever their class says about them."""
        for key in x:
            if not isinstance(key, str):
                raise self.holds(f"dicts with keys of type {type(key).__name__}; they must be strings")
        named = {str.__str__(key): value for key, value in x.items()}
        if len(named) < len(x):
            raise self.holds("dicts with two keys of the same characters")
        return named


def _columns_from_pandas(pyarrow: Any, title: str, frame: Any) -> Any:
    """The PyArrow table of the columns of a pandas data frame. The arrays that convert themselves, whose
    types can be those of any library, do so before PyArrow converts the rest, and so do those of Python
    objects, which can also be the categories of a column."""
    own = {}
    for i, (name, column) in enumerate(frame.items()):
        array, objects = column.array, _Objects(pyarrow, title, name)
        labels = getattr(column.dtype, "categories", None)
        if hasattr(array, "__arrow_array__"):
            own[i] = pyarrow.array(array)
        elif column.dtype == object:
            own[i] = objects.array(column.tolist())
        elif labels is not None and labels.dtype == object:
            own[i] = pyarrow.DictionaryArray.from_arrays(array.codes, objects.array(labels.tolist()), from_pandas=True)
    if own:
        frame = frame.copy(deep=False)
        for i in own:
            frame.isetitem(i, False)  # a column to be replaced, whose name PyArrow makes a string
    with _conversion(pyarrow, title):
        table = pyarrow.Table.from_pandas(frame, preserve_index=False)
    for i, column in own.items():
        table = table.set_column(i, table.column_names[i], column)
    return table


def _from_pandas(pyarrow: Any, title: str, frame: Any) -> Any:
    """The PyArrow table of a pandas data frame, in which every level of the index is a column if it has a
    name. (PyArrow itself makes up names for the other levels, and keeps a range in the metadata alone.)"""
    index = frame.index
    named = {i: name for i, name in enumerate(index.names) if name is not None}
    _once(title, frame.columns)
    _once(
        title,
        [*frame.columns, *named.values()],
        ", one of which is the index (rename it, or leave it out with reset_index(drop=True))",
    )
    tables = [_columns_from_pandas(pyarrow, title, frame)]
    several = hasattr(index, "levels")
    if named and several:
        # A label that no row has any more may be one that no Arrow type can hold.
        index = index.remove_unused_levels()
    for i, name in named.items():
        labels = index.levels[i] if several else index
        table = _columns_from_pandas(pyarrow, title, labels.to_frame(index=False, name=0).set_axis([name], axis=1))
        if several:
            # The labels and their codes stay apart, as pandas keeps them. Written out by pandas, integers
            # would become floats if a row has no label.
            with _conversion(pyarrow, title):
                labels = table.column(0).combine_chunks()
                column = pyarrow.DictionaryArray.from_arrays(index.codes[i], labels, from_pandas=True)
            table = pyarrow.table([column], names=table.column_names)
        tables.append(table)
    return pyarrow.Table.from_arrays(
        [column for table in tables for column in table.columns],
        names=[name for table in tables for name in table.column_names],
    )


def _unnamed_levels(schema: Any) -> set[str]:
    """The columns of a table that were levels without a name in the index of the pandas data frame it was
    made from, as its metadata tell. Those of another form say nothing, and then every column counts."""
    try:
        metadata = schema.pandas_metadata or {}
        names = {column["field_name"]: column["name"] for column in metadata.get("columns", ())}
        fields = [field for field in metadata.get("index_columns", ()) if isinstance(field, str)]  # others are ranges
        return {field for field in fields if names.get(field, field) is None}
    except (AttributeError, LookupError, TypeError, ValueError):
        return set()


class _Stream(NamedTuple):
    """What a method ``__arrow_c_stream__`` returned, for PyArrow to read."""

    capsule: object

    def __arrow_c_stream__(self, requested_schema: object | None = None) -> object:
        return self.capsule


def _reader(pyarrow: Any, title: str, data: Any) -> Any:
    """The record batch reader of a table. The names in a stream between libraries are C strings, which
    end at the first NUL. So what PyArrow and pandas made is not read through one, and
    InvalidValueError is raised where another library tells a name that would be cut."""
    if isinstance(data, pyarrow.RecordBatchReader):
        return data
    frame = getattr(sys.modules.get("pandas"), "DataFrame", None)
    if isinstance(data, pyarrow.RecordBatch):
        data = pyarrow.Table.from_batches([data])
    elif isinstance(data, pyarrow.ChunkedArray) and pyarrow.types.is_struct(data.type):
        # Chunk by chunk, which Table.from_struct_array would join.
        rows = [pyarrow.RecordBatch.from_struct_array(chunk) for chunk in data.chunks]
        data = pyarrow.Table.from_batches(rows, pyarrow.schema(list(data.type)))
    elif frame and isinstance(data, frame) and type(data).__arrow_c_stream__ is frame.__arrow_c_stream__:
        data = _from_pandas(pyarrow, title, data)
    if isinstance(data, pyarrow.Table):
        return data.to_reader()
    for name in _told_names(data):
        if "\0" in name:
            raise InvalidValueError(
                f"the {title} have a column or field {name!r}, whose name would end at the NUL in an Arrow stream; "
                "rename it"
            )
    stream = _Stream(data.__arrow_c_stream__(None))
    with _conversion(pyarrow, title):
        return pyarrow.RecordBatchReader.from_stream(stream)


def _bytes(buffer: Any, start: int, stop: int) -> memoryview | None:
    """The bytes ``start`` to ``stop`` of an Arrow buffer, not copied."""
    return None if buffer is None else memoryview(buffer).cast("B")[start:stop]


class _Arrays:
    """Copies Arrow arrays into native columns: only the part that the rows of an array use, however
    much of the memory it shares with others."""

    def __init__(self, pyarrow: Any) -> None:
        self.pa = pyarrow
        named = {"null": "null", "bool": "bool_", **{name: name for name in _WIDTHS}}
        named.update((name, name) for name in _STRINGS if hasattr(pyarrow, name))
        self.scalars: dict[Any, str] = {getattr(pyarrow, make)(): name for name, make in named.items()}
        #: The last dictionary of every column with its identity, the array itself and the native copy.
        self.dictionaries: dict[tuple[int, ...], tuple[Any, Any, _ArrowColumn]] = {}

    def kind(self, type_: Any) -> str | None:
        """The name of a type that attributes can hold, or None (its parts may be others)."""
        if isinstance(type_, self.pa.BaseExtensionType):  # one of these need not have a hash
            return None
        if name := self.scalars.get(type_):
            return name
        for name in ("dictionary", *_NESTED):
            test = getattr(self.pa.types, f"is_{name}", None)
            if test is not None and test(type_):
                return name
        return None

    def held(self, type_: Any, levels: int) -> tuple[Any, int]:
        """What a column of this type holds, whatever it is there for: the type of the values behind its
        dictionaries, and how deep these may still nest. A dictionary is read with the rows, and each one
        within it a level deeper, like the items of a list. ``None`` stands for more than ``levels``."""
        if self.kind(type_) == "dictionary":
            type_ = type_.value_type
        while self.kind(type_) == "dictionary":
            if levels == 0:
                return None, 0
            type_, levels = type_.value_type, levels - 1
        return type_, levels

    def unsupported(self, type_: Any, levels: int) -> str | None:
        """What keeps attributes from holding values of a type, nested at most ``levels`` deep."""
        type_, levels = self.held(type_, levels)
        kind = None if type_ is None else self.kind(type_)
        if kind in _FLAT:
            return None
        if type_ is None or (kind is not None and levels == 0):
            return "values that are nested too deeply"
        if kind is None:
            return f"{type_} values"
        if kind == "struct":
            fields = [type_.field(i) for i in range(type_.num_fields)]
            repeated = [name for name, n in Counter(field.name for field in fields).items() if n > 1]
            if repeated:
                return f"structs with two fields {repeated[0]!r}"
            parts = [field.type for field in fields]
        elif kind == "map":
            key, _ = self.held(type_.key_type, levels - 1)
            if key is not None and self.kind(key) not in _STRINGS:
                return f"maps with keys of type {key}"
            parts = [type_.key_type, type_.item_type]
        else:
            parts = [type_.value_type]
        return next((why for part in parts if (why := self.unsupported(part, levels - 1))), None)

    def read(self, array: Any, path: tuple[int, ...]) -> _ArrowColumn:
        """The native copy of ``array``, which belongs to the column at ``path``."""
        n, start = len(array), array.offset
        if n == 0:
            return _ArrowColumn("null", 0, 0, [None])
        kind = self.kind(array.type)
        if kind == "string_view":
            array, kind = array.cast(self.pa.large_string()), "large_string"
            start = array.offset
        buffers = array.buffers()
        bits = start // 8, (start + n + 7) // 8
        valid = _bytes(buffers[0], *bits)
        first = start % 8
        if kind == "null":
            return _ArrowColumn(kind, n, 0, [None])
        if kind == "bool":
            return _ArrowColumn(kind, n, first, [valid, _bytes(buffers[1], *bits)])
        if kind in _WIDTHS:
            width = _WIDTHS[kind]
            return _ArrowColumn(kind, n, first, [valid, _bytes(buffers[1], start * width, (start + n) * width)])
        if kind == "dictionary":
            values = self.dictionary(array.dictionary, path)
            return _ArrowColumn(kind, n, first, [valid], [self.read(array.indices, path), values])
        if kind == "struct":
            fields = [(array.type.field(i).name, array.field(i)) for i in range(array.type.num_fields)]
            children = [self.read(field, (*path, i)) for i, (_, field) in enumerate(fields)]
            return _ArrowColumn(kind, n, first, [valid], children, [name for name, _ in fields])
        if kind == "fixed_size_list":
            size = array.type.list_size
            items = self.read(array.values.slice(start * size, n * size), (*path, 0))
            return _ArrowColumn(kind, n, first, [valid], [items], [], size)
        width = 8 if kind in ("large_string", "large_list", "large_list_view") else 4
        if kind in ("list_view", "large_list_view"):
            from pyarrow import compute

            rows = [_bytes(buffer, start * width, (start + n) * width) for buffer in buffers[1:3]]
            low = compute.min(array.offsets).as_py()
            high = compute.max(compute.add(array.offsets, array.sizes)).as_py()
            items = self.read(array.values.slice(low, high - low), (*path, 0))
            return _ArrowColumn(kind, n, first, [valid, *rows], [items], [], low)
        offsets = _bytes(buffers[1], start * width, (start + n + 1) * width)
        assert offsets is not None
        low, high = (int.from_bytes(x, sys.byteorder, signed=True) for x in (offsets[:width], offsets[-width:]))
        if kind in ("string", "large_string"):
            return _ArrowColumn(kind, n, first, [valid, offsets, _bytes(buffers[2], low, high)])
        items = array.values.slice(low, high - low)
        parts = [items.field(0), items.field(1)] if kind == "map" else [items]
        children = [self.read(part, (*path, i)) for i, part in enumerate(parts)]
        assert kind is not None
        return _ArrowColumn(kind, n, first, [valid, offsets], children, [], low)

    def dictionary(self, values: Any, path: tuple[int, ...]) -> _ArrowColumn:
        """The native copy of the dictionary of the column at ``path``. The batches of a table mostly
        share one, which is copied once."""
        if self.kind(values.type) not in _FLAT:
            # The buffers of lists, structs and dictionaries leave out the values of the dictionaries in
            # them and where their parts begin, so two of them can look the same that are not.
            return self.read(values, path)
        buffers = [None if b is None else (b.address, b.size) for b in values.buffers()]
        identity = (values.type, len(values), values.offset, buffers)
        known = self.dictionaries.get(path)
        if known is None or known[0] != identity:
            # The array is kept as well: nothing else can come to lie at the addresses of its buffers.
            known = self.dictionaries[path] = (identity, values, self.read(values, path))
        return known[2]


class _Table:
    """One of the two tables that :func:`from_arrow` reads. ``roles`` are the columns that are not
    attributes, as ``(argument, name, optional)``: an optional one may be missing under the name that
    the argument has by default, which is the argument's own."""

    def __init__(self, pyarrow: Any, title: str, data: ArrowStream, roles: Sequence[tuple[str, str | None, bool]]):
        self.title = title
        self.arrays = _Arrays(pyarrow)
        self.reader = _reader(pyarrow, title, data)
        schema = self.reader.schema
        names: list[str] = schema.names
        _once(title, names)
        at = {name: i for i, name in enumerate(names)}
        #: The names and positions of the columns for the native module: the roles, None for a column
        #: that the table lacks, and then the attributes.
        self.names: list[str | None] = []
        self.positions: list[int | None] = []
        for argument, name, optional in roles:
            if name is not None and name not in at:
                if not (optional and name == argument):
                    there = ", ".join(map(repr, names)) or "none"
                    raise InvalidValueError(f"the {title} have no column {name!r} (for {argument}); they have {there}")
                name = None
            self.names.append(name)
            self.positions.append(None if name is None else at[name])
            if name is not None:
                self.check_role(argument, name, schema.field(at[name]).type)
        unnamed = _unnamed_levels(schema)
        for name, i in at.items():
            if i not in self.positions and name not in unnamed:
                self.names.append(name)
                self.positions.append(i)

    def check_role(self, argument: str, name: str, type_: Any) -> None:
        """TypeError unless a column of this type can hold node IDs, keys or weights."""
        held, _ = self.arrays.held(type_, _interop._MAX_DEPTH)
        kind = None if held is None else self.arrays.kind(held)
        wanted, kinds = ("integers", _INTEGERS) if argument == "weight" else ("strings", _STRINGS)
        if kind in kinds or kind == "null":
            return
        hint = ""
        if argument == "weight" and kind is not None and "float" in kind:
            hint = (
                "; weight=None makes it an attribute, which can hold them (pandas turns integers into floats "
                "where values are missing, except those of its type Int64)"
            )
        found = "dictionaries that are nested too deeply" if held is None else held
        raise TypeError(f"column {name!r} of the {self.title} must hold {wanted}, not {found}{hint}")

    def check_attributes(self, first: int, levels: int) -> None:
        """TypeError if a column from position ``first`` on holds what attributes cannot."""
        for name, i in zip(self.names[first:], self.positions[first:], strict=True):
            why = self.arrays.unsupported(self.reader.schema.field(i).type, levels)
            if why is not None:
                raise TypeError(
                    f"column {name!r} of the {self.title} holds {why}, which attributes cannot hold; "
                    "cast it or leave it out"
                )

    def batches(self) -> Iterator[tuple[int, list[tuple[int, list[_ArrowColumn | None]]]]]:
        """The rows, copied, in batches of at most ``_interop._CHUNK``: the number of the first row, and
        the parts of the batch with their columns (a table can consist of many small ones)."""
        size = _interop._CHUNK
        first = rows = 0
        parts: list[tuple[int, list[_ArrowColumn | None]]] = []
        for batch in _watched(self.reader):
            start = 0
            while start < batch.num_rows:
                part = batch.slice(start, size - rows)
                columns = [None if i is None else self.arrays.read(part.column(i), (i,)) for i in self.positions]
                parts.append((part.num_rows, columns))
                start += part.num_rows
                rows += part.num_rows
                if rows >= size:
                    yield first, parts
                    first, rows, parts = first + rows, 0, []
        if parts:
            yield first, parts


def from_arrow(
    edges: ArrowStream,
    nodes: ArrowStream | None = None,
    *,
    source: str = "source",
    target: str = "target",
    weight: str | None = "weight",
    key: str | None = "key",
    id: str = "id",
    directed: bool = True,
    multigraph: bool = False,
    default_weight: SupportsIndex = 1,
    message: str = "",
    timestamp: SupportsIndex | None = None,
) -> Snapshot:
    """Builds the root snapshot of a new lineage from a table of edges and, optionally, one of nodes:
    PyArrow tables and readers, data frames of Polars and pandas (2.2 or newer), relations of DuckDB,
    and whatever else has the method ``__arrow_c_stream__``. Requires ``pyarrow``.

    Every row of ``edges`` is an edge between the nodes named in its columns ``source`` and ``target``,
    which are created as needed. The column ``weight`` holds its weight, an integer in
    ``0..=2**64 - 1``; without a value it is ``default_weight``. The other columns are attributes
    of the edges. Every row of ``nodes`` is a node, with its ID in the column ``id`` and attributes in the
    others. A repeated edge raises :class:`~chronograph.DuplicateEdgeError` (for undirected graphs in
    either orientation), unless ``multigraph=True``: then every row becomes a parallel edge, with
    its key in the column ``key``, or an automatic key without a value. A table may lack a column
    ``weight`` or ``key``, but not one that another name was given for; ``weight=None`` or
    ``key=None`` make such a column an attribute. The index of a pandas data frame is a column if it
    has a name, and ignored without one.

    Attributes can hold columns of booleans, integers, floats and strings, of lists, structs and
    maps with string keys of these, and dictionary-encoded ones. A null, or an entry that pandas calls
    missing, means that there is no value: the attribute is not set and a field of a struct is left out,
    while an item of a list is ``None``. Structs and maps become dicts. A column of another type (times,
    decimals, binary data, ...) raises ``TypeError``, which names it. An error in a cell names the row,
    counted from 0, and the column.

    The table is read once, in batches of at most 1,000,000 rows, so that a reader can stream a
    large one. ``message`` and ``timestamp`` are those of the commit (see :meth:`Graph.commit`).

    Example::

        roads = pl.DataFrame({"source": ["a", "b"], "target": ["b", "c"], "weight": [2, 3], "lanes": [1, None]})
        snap = cg.from_arrow(roads, directed=False)
        assert snap.edges(data=True) == [("a", "b", 2, {"lanes": 1}), ("b", "c", 3, {})]
    """
    for title, data in (("edges", edges), ("nodes", nodes)):
        if not hasattr(data, "__arrow_c_stream__") and (data is not None or title == "edges"):
            raise TypeError(
                f"{title} must be an Arrow table or a data frame (with the method __arrow_c_stream__), "
                f"not {type(data).__name__}"
            )
    # What is wrong with an argument is noticed before a stream is read, which can be done once.
    text, text_or_none = _interop._text, _interop._text_or_none
    source, target, id = text("source", source), text("target", target), text("id", id)
    weight, key = text_or_none("weight", weight), text_or_none("key", key)
    graph = _draft(directed, multigraph)
    message = _interop._message(message)
    default_weight, timestamp = _arrow_arguments(default_weight, timestamp)
    if not multigraph and key not in (None, "key"):
        raise InvalidValueError("key names the column of the keys of parallel edges, which need multigraph=True")
    used = [("source", source), ("target", target), ("weight", weight), ("key", key if multigraph else None)]
    _distinct(used)
    pyarrow = _pyarrow("from_arrow")

    def checked_edges(data: ArrowStream) -> _Table:
        table = _Table(pyarrow, "edges", data, [(a, name, a in ("weight", "key")) for a, name in used])
        # A parallel edge keeps its attributes in one of the edge between its ends, two levels down.
        table.check_attributes(len(used), _interop._MAX_DEPTH - (2 if multigraph else 0))
        return table

    # DuckDB allows only one open result per connection. Check both schemas before reading
    # any rows, but leave the edge query itself until the nodes have been read.
    relation = getattr(sys.modules.get("duckdb"), "DuckDBPyRelation", ())
    if isinstance(edges, relation) and isinstance(nodes, relation):
        checked_edges(edges.limit(0)).reader.close()
        edge_table = None
    else:
        edge_table = checked_edges(edges)
    if nodes is not None:
        node_table = _Table(pyarrow, "nodes", nodes, [("id", id, False)])
        node_table.check_attributes(1, _interop._MAX_DEPTH)
        for first, parts in node_table.batches():
            _arrow_add_nodes(graph, first, node_table.names, parts)
    if edge_table is None:
        edge_table = checked_edges(edges)
    for first, parts in edge_table.batches():
        _arrow_add_edges(graph, first, edge_table.names, parts, default_weight)
    return graph.commit(message, timestamp=timestamp)


def _array(pyarrow: Any, parts: Any) -> Any:
    """The PyArrow array of the buffers that the native module made."""
    kind, length, nulls, buffers, children = parts
    if kind == "null":
        return pyarrow.nulls(length)
    named = [(name, _array(pyarrow, child)) for name, child in children]
    if kind == "list":
        type_ = pyarrow.list_(named[0][1].type)
    elif kind == "struct":
        type_ = pyarrow.struct([(name, array.type) for name, array in named])
    else:
        type_ = pyarrow.bool_() if kind == "bool" else getattr(pyarrow, kind)()
    memory = [None if b is None else pyarrow.py_buffer(b) for b in buffers]
    return pyarrow.Array.from_buffers(type_, length, memory, nulls, children=[array for _, array in named])


def to_arrow(
    snapshot: Snapshot,
    *,
    source: str = "source",
    target: str = "target",
    weight: str | None = "weight",
    key: str = "key",
    id: str = "id",
) -> ArrowTables:
    """Returns the edges and the nodes of a snapshot as two PyArrow tables, which data frames and
    databases read without a copy or nearly so (``polars.from_arrow(tables.edges)``,
    ``tables.nodes.to_pandas(types_mapper=pandas.ArrowDtype)``; without the argument, pandas makes
    floats of integers next to a null). Requires ``pyarrow``.

    ``edges`` has a row per edge, or per parallel edge of a multigraph: the columns ``source`` and
    ``target`` with the node IDs, ``key`` in a multigraph, ``weight`` with unsigned 64-bit integers
    (``weight=None`` leaves it out) and one for every attribute, sorted by name. ``nodes`` has a row
    per node with its ID in the column ``id``, and its attributes. The arguments rename these columns;
    :class:`~chronograph.InvalidValueError` if an attribute has the same name. The rows are
    sorted like :meth:`Snapshot.edges <chronograph.Snapshot.edges>` and
    :meth:`Snapshot.nodes <chronograph.Snapshot.nodes>`.

    An attribute that is not set is null. The type of a column follows from its values: ``bool``,
    ``int64``, ``double``, ``string``, lists of these, and structs for dicts, with a field for every
    key that occurs, which is null where a dict lacks it. Values that share no such type
    exactly raise :class:`~chronograph.InvalidValueError`: an ``int`` here and a ``float`` there, or a
    dict with an entry that is ``None``. So the tables hold everything:
    ``from_arrow(*to_arrow(s), directed=s.directed, multigraph=s.multigraph)`` has the content of ``s``.
    """
    _interop._require_snapshot(snapshot)
    text = _interop._text
    source, target, id = text("source", source), text("target", target), text("id", id)
    weight, key = _interop._text_or_none("weight", weight), text("key", key)
    used = [("source", source), ("target", target), ("weight", weight), ("key", key if snapshot.multigraph else None)]
    _distinct(used)
    pyarrow = _pyarrow("to_arrow")
    edges, nodes = (
        pyarrow.table(
            [pyarrow.chunked_array([_array(pyarrow, parts) for parts in arrays]) for _, arrays in columns],
            names=[name for name, _ in columns],
        )
        for columns in _arrow_tables(snapshot, (source, target, key, weight, id), _LIMIT)
    )
    return ArrowTables(edges, nodes)
