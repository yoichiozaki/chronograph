"""Interoperability helpers: edge lists, NetworkX and snapshot files.

These helpers are thin, pure-Python conveniences over the native API. NetworkX is optional and
imported only by the functions that need it.
"""

from __future__ import annotations

import os
import secrets
import stat
import time
import types
from collections.abc import Callable, Hashable, Iterable, Iterator, Mapping, Sequence
from itertools import count, islice
from pathlib import Path
from typing import TYPE_CHECKING, Any, Protocol, SupportsIndex, TypeVar, cast, runtime_checkable

from chronograph._errors import (
    ComputationCancelledError,
    DuplicateEdgeError,
    DuplicateNodeError,
    EdgeExistsError,
    InvalidValueError,
)
from chronograph._native import Graph, Snapshot, _arrow_arguments, _draft, _sequence_allowed, _watched

__all__ = ["from_edges", "from_networkx", "load", "save", "to_networkx"]

#: The node type of a NetworkX graph, which ``from_networkx``'s ``node_id`` converts.
_Node = TypeVar("_Node", bound=Hashable)
_Node_co = TypeVar("_Node_co", bound=Hashable, covariant=True)


@runtime_checkable
class _NetworkXGraph(Protocol[_Node_co]):
    """What :func:`from_networkx` needs of a graph."""

    nodes: Any
    edges: Any

    def is_directed(self) -> bool: ...
    def is_multigraph(self) -> bool: ...


if TYPE_CHECKING:
    import networkx as nx
else:
    # What the annotations mean at run time (typing.get_type_hints): NetworkX is optional,
    # and only the stubs of NetworkX have generic classes.
    nx = types.SimpleNamespace(Graph=_NetworkXGraph)

#: What the items of an edge list are.
_EDGES = "edges must be (u, v) pairs, (u, v, weight) triples or (u, v, weight, attrs) quadruples"
#: Edges per native batch of the importers (read at each call).
_CHUNK = 1_000_000
#: The deepest nesting of lists and maps in an attribute value (the core's ``MAX_VALUE_DEPTH``).
_MAX_DEPTH = 32
#: The errors of Windows while somebody else has a file open. Elsewhere that is in nobody's way.
_BUSY: tuple[type[OSError], ...] = (PermissionError,) if os.name == "nt" else ()
#: For how many seconds :func:`save` and :func:`load` wait for that.
_PATIENCE = 10.0
#: What :func:`_when_free` returns.
_Result = TypeVar("_Result")


def _chunks(items: Iterable[Any]) -> Iterable[list[Any]]:
    batch: list[Any] = []
    for item in items:
        batch.append(item)
        if len(batch) >= _CHUNK:
            yield batch
            batch = []
    if batch:
        yield batch


def _repeated(exc: EdgeExistsError) -> DuplicateEdgeError:
    """The error of an import for an edge that an earlier chunk of the same input already added:
    a fresh graph has no other edges, so it is a repeated edge of the input, as within a chunk."""
    message = str(exc)
    if message.endswith(" already exists"):
        message = message.removesuffix("already exists") + "appears more than once in the batch"
    return DuplicateEdgeError(message, exc.edge)


def _too_deep() -> InvalidValueError:
    """What the native conversion raises, too."""
    return InvalidValueError(f"invalid argument: attribute values may nest at most {_MAX_DEPTH} levels deep")


def _unboxed(value: Any) -> Any:
    """The object in a NumPy array of objects that has no dimensions, and anything else as it is. Such an
    array is no list around its object, so any number of them can be around one another; those that hold
    each other hold nothing, which is an ``InvalidValueError``."""
    boxes: dict[int, Any] = {}
    while type(value).__module__ == "numpy" and getattr(value, "ndim", None) == 0 and value.dtype.kind == "O":
        if id(value) in boxes:
            raise InvalidValueError("invalid argument: a NumPy array of objects contains itself")
        boxes[id(value)] = value
        value = value.item()
    return value


def _has_times(dtype: Any) -> bool:
    """Whether a NumPy type is one of times or durations, or has one among its fields."""
    if dtype.subdtype is not None:
        return _has_times(dtype.subdtype[0])
    return dtype.kind in "Mm" or any(_has_times(dtype[name]) for name in dtype.names or ())


def _plain(value: Any, level: int = 0) -> Any:
    """Converts NumPy scalars and arrays (common in NetworkX graphs built from pandas) to
    built-in values, recursively inside lists, tuples and dicts. ``level`` counts the containers
    around ``value``: like the native conversion, a container where attribute values cannot nest
    any deeper (including every cyclic one) raises ``InvalidValueError``."""
    kind = type(value)
    if kind is int or kind is str or kind is float or kind is bool:
        return value
    if kind.__module__ == "numpy" and hasattr(value, "tolist"):
        inner = _unboxed(value)
        if inner is not value:
            return _plain(inner, level)
        dtype = getattr(value, "dtype", None)
        content = getattr(dtype, "kind", None)
        if content is not None and _has_times(dtype):
            # tolist() makes a datetime of some times and a bare integer of others.
            raise TypeError(f"attribute values cannot be times ({dtype}): store them as str or int")
        converted = value.tolist()
        # An object array holds arbitrary objects, NumPy scalars and arrays among them, which
        # tolist() leaves as they are: convert them too (the level bounds self-containing ones).
        if content == "O":
            return _plain(converted, level)
        return converted
    if isinstance(value, (list, tuple, dict)) and level >= _MAX_DEPTH:
        raise _too_deep()
    if isinstance(value, (list, tuple)):
        return [_plain(item, level + 1) for item in value]
    if isinstance(value, dict):
        return {key if type(key) is str else _name(key): _plain(item, level + 1) for key, item in value.items()}
    return value


#: Attribute values that the native conversion reads without calling back into Python code.
_SCALARS = frozenset({str, int, float, bool, type(None)})


class _Name(str):
    """A key that a mapping gave, for a dict that the native conversion reads, which compares characters and
    refuses an attribute that comes twice. As a key it equals itself alone: a dict would ask the class of
    the keys whether they are equal, and keep one of them."""

    __slots__ = ()
    __eq__ = object.__eq__
    __hash__ = object.__hash__


def _name(key: Any) -> Any:
    return _Name(str.__str__(key)) if isinstance(key, str) else key


def _captured(value: Any, level: int) -> Any:
    """``value``, an attribute value nested ``level`` containers deep, as the native conversion
    reads it now: mappings become new dicts (a ``dict`` as it is stored, another mapping or one whose class
    overrides it through ``items()``) and sequences new tuples (read by iteration), as the conversion reads them, so
    that later changes to ``value`` do not affect the copy. What a mapping or sequence makes when it
    is asked for it is copied before the next is asked for. Scalars and tuples of scalars, which
    cannot change, and objects of the types that the conversion rejects stay as they are. The first
    value that is nested deeper than it reads raises its ``InvalidValueError``: a list can contain itself
    many times, and to copy all of that would never end."""
    if level > _MAX_DEPTH + 1:
        raise _too_deep()
    kind = type(value)
    entries: dict[Any, Any] | tuple[Any, ...]
    if kind is dict:
        entries = value.copy()
    elif kind is list or kind is tuple:
        entries = tuple(value)
    elif kind in _SCALARS or isinstance(value, (str, int, float)):
        return value
    elif isinstance(value, dict) and kind.items is dict.items:
        entries = dict.copy(value)
    elif isinstance(value, (bytes, bytearray, memoryview)):
        return value
    elif isinstance(value, Mapping):
        return {_name(key): _captured(item, level + 1) for key, item in value.items()}
    elif isinstance(value, Sequence):
        return tuple([_captured(item, level + 1) for item in value])
    else:
        return value
    if type(entries) is dict:
        for key, item in entries.items():
            if type(item) not in _SCALARS:
                entries[key] = _captured(item, level + 1)
        return entries
    for item in entries:
        if type(item) not in _SCALARS:
            return tuple([i if type(i) in _SCALARS else _captured(i, level + 1) for i in entries])
    return entries


def _captured_attrs(attrs: Any) -> Any:
    """A copy of the attribute mapping ``attrs`` as the native conversion reads it now (see
    :func:`_captured`); anything other than a mapping, which it rejects, as it is."""
    return _captured(attrs, -1) if isinstance(attrs, (dict, Mapping)) else attrs


def _exact_id(value: Any) -> Any:
    """A ``str`` (or ``str`` subclass) as an exact ``str`` with the same characters, anything else
    unchanged. The native graph compares IDs by their characters, so the sets and dicts of IDs
    built here must not use a subclass's hashing or equality; ``str.__str__`` copies the
    characters without calling an overridden ``__str__``."""
    return str.__str__(value) if isinstance(value, str) else value


def _imported_attrs(data: Mapping[Any, Any], skip: str | None) -> dict[str, Any]:
    """The attributes to copy from a NetworkX data dict: every entry except those with a ``None``
    value and the weight attribute ``skip`` (``None``: there is none)."""
    out: dict[str, Any] = {}
    distinct = type(data) is dict
    for key, value in data.items():
        if value is None:
            continue
        if not isinstance(key, str):
            raise TypeError(f"attribute keys must be str, not {type(key).__name__}")
        if str.__str__(key) == skip:
            continue
        out[key if distinct else _name(key)] = _plain(value)
    return out


def _text(argument: str, value: object, kind: str = "a str") -> str:
    """The text given for ``argument`` as an exact ``str``; TypeError for a value of another type."""
    if not isinstance(value, str):
        raise TypeError(f"{argument} must be {kind}, not {type(value).__name__}")
    return str.__str__(value)


def _text_or_none(argument: str, value: object) -> str | None:
    """:func:`_text` for an argument that can be ``None`` as well."""
    return None if value is None else _text(argument, value, "a str or None")


def _switch(argument: str, value: object) -> bool:
    """The bool given for ``argument``, Python's or NumPy's, as for the native functions; TypeError for
    another value, whose truth says something else (``"false"`` is true)."""
    kind = type(value)
    if isinstance(value, bool) or (kind.__module__ == "numpy" and kind.__name__ in ("bool", "bool_")):
        return bool(value)
    raise TypeError(f"{argument} must be a bool, not {kind.__name__}")


def _message(message: object) -> str:
    """The commit message of an importer, which checks it before it reads anything: a generator or a
    stream may not be there a second time."""
    text = _text("message", message)
    text.encode()  # UnicodeEncodeError for half a surrogate pair, which no snapshot holds
    return text


def _weight(value: SupportsIndex) -> int:
    """Check a default before reading any edges, or capture a weight before its producer reuses it."""
    return _arrow_arguments(value, None)[0]


def _networkx_weight(value: Any) -> Any:
    """Unbox NumPy data without copying a caller's indexable container as an attribute."""
    return _plain(value) if type(value).__module__ == "numpy" else value


def _is_row(item: object) -> bool:
    """Whether an object has values in an order, as a row of a NumPy array or of a data frame has, and is no text."""
    kind = type(item)
    return hasattr(kind, "__len__") and hasattr(kind, "__getitem__") and _sequence_allowed(item)


def _require_snapshot(value: object) -> None:
    """TypeError unless ``value`` is a snapshot: other objects have methods of the same names (an
    ``int`` has ``to_bytes``)."""
    if not isinstance(value, Snapshot):
        hint = " (commit() returns the snapshot of a workspace)" if isinstance(value, Graph) else ""
        raise TypeError(f"snapshot must be a Snapshot, not {type(value).__name__}{hint}")


def from_edges(
    edges: Iterable[Sequence[Any]],
    *,
    directed: bool = True,
    nodes: Iterable[str] = (),
    default_weight: SupportsIndex = 1,
    message: str = "",
    multigraph: bool = False,
) -> Snapshot:
    """Builds the root snapshot of a new lineage from an edge list.

    ``edges`` yields ``(u, v)`` pairs (weight ``default_weight``), ``(u, v, weight)`` triples or
    ``(u, v, weight, attrs)`` quadruples whose ``attrs`` mapping becomes the edge's attributes
    (``None`` for none; anything else that is not a mapping raises ``TypeError``). An item can be any
    sequence, also a row of a NumPy array, but no text, ``set`` or mapping (``TypeError``).
    ``edges`` itself cannot be a mapping: iterating it would discard the values.
    Every endpoint becomes a node; ``nodes`` adds further (for example isolated) nodes. Node IDs
    must be strings and weights integers in ``0..=2**64 - 1``, ``default_weight`` even if no edge
    uses it. Weights accept ``__index__`` (including NumPy integers), not bool or float.
    A repeated edge raises
    :class:`~chronograph.DuplicateEdgeError` (for undirected graphs in either orientation), unless
    ``multigraph=True``: then every item becomes a parallel edge with an automatic key.

    The input is read once and imported as it is read, in chunks of at most 1,000,000 items
    (with the nodes they introduce), so a generator can stream a large edge list: only one chunk
    is staged at a time. Each ``attrs`` mapping is copied when its item is read, so a generator
    may reuse one mapping (and the lists or mappings inside it) for every item. The first item that
    is wrong stops the import with its error, which discards what was added: no snapshot is created.

    Example::

        snap = cg.from_edges([("a", "b", 2), ("b", "c")], directed=False, message="import")
    """
    if isinstance(edges, Mapping):
        raise TypeError("edges must be an iterable of edges, not a mapping")
    graph = _draft(directed, multigraph)
    message, default_weight = _message(message), _weight(default_weight)
    size = _CHUNK
    known: set[str] = set()
    # The staged chunk: the nodes it introduces, its edges (multigraphs: with their attributes, the
    # keys being automatic) and the attributes of a simple graph's edges, by their positions.
    new_nodes: list[str] = []
    staged: list[tuple[Any, ...]] = []
    attributes: dict[int, Any] = {}

    def note(node: Any) -> None:
        if isinstance(node, str) and node not in known:
            known.add(node)
            new_nodes.append(node)

    def add_one_by_one(added: bool) -> None:
        """Raises the error of the first staged item that is wrong. Only attributes can be, if the edges are
        ``added``."""
        for i, (u, v, *rest) in enumerate(_watched(staged)):
            if added:
                if i in attributes:
                    graph.set_edge_attributes({(u, v): attributes[i]})
                continue
            for node in (u, v):
                if isinstance(node, str) and not graph.has_node(node):
                    graph.add_node(node)
            if multigraph:
                graph.add_parallel_edge(u, v, *rest[1:])
            else:
                graph.add_edge(u, v, rest[0], attributes.get(i))

    def apply_batch() -> None:
        added = False
        error: Exception | None = None
        try:
            if new_nodes:
                graph.add_nodes(new_nodes)
            if multigraph and staged:
                graph.add_parallel_edges(cast("list[tuple[str, str, None, int, Any]]", staged))
            elif staged:
                graph.add_edges(cast("list[tuple[str, str, int]]", staged))
                added = True
                if attributes:
                    graph.set_edge_attributes({staged[i][:2]: attrs for i, attrs in attributes.items()})
        except (ComputationCancelledError, MemoryError):
            raise
        except Exception as exc:
            error = exc
        if error is not None:
            try:
                # A batch checks nodes, edges and attributes one after the other, not item by item.
                add_one_by_one(added)
            except EdgeExistsError as exc:
                raise _repeated(exc) from None
            raise error

    def flush() -> None:
        try:
            apply_batch()
        finally:
            # Never retry a failed batch when checking for an earlier error.
            new_nodes.clear()
            staged.clear()
            attributes.clear()

    try:
        for node in _watched(nodes):
            if not isinstance(node, str):
                raise TypeError(f"node id must be a str, not {type(node).__name__}")
            note(_exact_id(node))
            if len(new_nodes) >= size:
                flush()
        flush()
        for edge in _watched(edges):
            attrs: Any = None
            if not isinstance(edge, (tuple, list)) and not _is_row(edge):
                raise TypeError(f"{_EDGES}, got {type(edge).__name__}")
            if len(edge) == 2:
                u, v = edge
                w: Any = default_weight
            elif len(edge) == 3:
                u, v, w = edge
            elif len(edge) == 4:
                u, v, w, attrs = edge
                if attrs is not None:
                    attrs = _captured_attrs(attrs)
            else:
                raise TypeError(f"{_EDGES}, got length {len(edge)}")
            if type(w) is not int:
                w = _weight(w)
            u, v = _exact_id(u), _exact_id(v)
            note(u)
            note(v)
            if multigraph:
                staged.append((u, v, None, w, attrs))
            else:
                if attrs is not None:
                    attributes[len(staged)] = attrs
                staged.append((u, v, w))
            if len(staged) >= size:
                flush()
    except (ComputationCancelledError, MemoryError):
        raise
    except Exception:
        if new_nodes or staged:
            flush()  # an earlier item that is wrong comes first
        raise
    flush()
    return graph.commit(message)


def from_networkx(
    graph: nx.Graph[_Node],
    *,
    weight: str | None = "weight",
    default_weight: SupportsIndex = 1,
    node_id: Callable[[_Node], str] | None = None,
    attributes: bool = False,
    message: str = "",
) -> Snapshot:
    """Builds the root snapshot of a new lineage from a ``networkx.Graph`` or ``networkx.DiGraph``.

    Edge weights are read from the ``weight`` attribute (``default_weight`` where it is absent;
    ``weight=None`` ignores it and uses ``default_weight`` for every edge) and must be integers in
    ``0..=2**64 - 1`` (NumPy integers are converted, whichever of the two supplies the weight),
    ``default_weight`` even if no edge uses it.
    Node IDs must be strings unless ``node_id`` maps each node of ``graph`` to a unique string
    (for example ``node_id=str``, or a function of the graph's node type).
    With ``attributes=True`` every other node and edge attribute is copied too: keys must be
    strings, values supported attribute values (NumPy scalars and arrays are converted to
    built-in values), and ``None`` values are skipped. Graph-level attributes are not copied. A
    ``networkx.MultiGraph`` or ``networkx.MultiDiGraph`` becomes a multigraph whose parallel edges
    keep their keys (converted with ``str``).
    """
    # hasattr, unlike isinstance and the protocol, also finds what a proxy forwards. (A version has all of
    # these names, too, but nodes and edges are methods there.)
    names = ("nodes", "edges", "is_directed", "is_multigraph")
    if isinstance(graph, Snapshot) or not all(hasattr(graph, name) for name in names):
        raise TypeError(f"graph must be a NetworkX graph, not {type(graph).__name__}")
    weight, attributes = _text_or_none("weight", weight), _switch("attributes", attributes)
    if not (node_id is None or callable(node_id)):
        raise TypeError(f"node_id must be callable, not {type(node_id).__name__}")
    message, default = _message(message), _weight(_networkx_weight(default_weight))
    convert: Callable[[_Node], Any] = node_id if node_id is not None else (lambda node: node)
    ids: dict[_Node, Any] = {}
    seen: dict[Any, _Node] = {}
    for node in _watched(graph.nodes):
        cid = convert(node)
        if not isinstance(cid, str):
            raise TypeError(f"node id must be a str, not {type(cid).__name__} (pass node_id=str to convert)")
        cid = _exact_id(cid)
        if cid in seen:
            raise DuplicateNodeError(f"node_id maps both {seen[cid]!r} and {node!r} to {cid!r}", cid)
        seen[cid] = node
        ids[node] = cid
    snapshot_graph = _draft(graph.is_directed(), graph.is_multigraph())
    snapshot_graph.add_nodes(ids.values())
    if graph.is_multigraph():
        if attributes:
            snapshot_graph.set_node_attributes(
                {
                    ids[node]: values
                    for node, data in _watched(graph.nodes(data=True))
                    if (values := _imported_attrs(data, None))
                }
            )

        def parallel() -> Iterator[tuple[Any, Any, str, Any, dict[str, Any] | None]]:
            for u, v, key, data in graph.edges(keys=True, data=True):  # type: ignore[call-overload, unused-ignore]
                w = default if weight is None else _networkx_weight(data.get(weight, default))
                yield ids[u], ids[v], str(key), w, _imported_attrs(data, weight) if attributes else None

        # The native batches read the generator themselves, so that whichever problem comes first
        # in the graph's order is reported, one found here or one found there.
        records = parallel()
        while snapshot_graph.add_parallel_edges(islice(records, _CHUNK)):
            pass
        return snapshot_graph.commit(message)

    def triples() -> Iterable[tuple[Any, Any, Any]]:
        for u, v, data in _watched(graph.edges(data=True)):
            w = default if weight is None else _networkx_weight(data.get(weight, default))
            yield (ids[u], ids[v], w if type(w) is int else _weight(w))

    for chunk in _chunks(triples()):
        snapshot_graph.add_edges(chunk)
    if attributes:
        node_attrs = {}
        for node, data in _watched(graph.nodes(data=True)):
            if values := _imported_attrs(data, None):
                node_attrs[ids[node]] = values
        snapshot_graph.set_node_attributes(node_attrs)
        edge_attrs = {}
        for u, v, data in _watched(graph.edges(data=True)):
            if values := _imported_attrs(data, weight):
                edge_attrs[(ids[u], ids[v])] = values
        snapshot_graph.set_edge_attributes(edge_attrs)
    return snapshot_graph.commit(message)


def to_networkx(snapshot: Snapshot, *, weight: str | None = "weight") -> nx.Graph[str]:
    """Returns a new ``networkx.DiGraph`` (or ``networkx.Graph`` if undirected;
    ``networkx.MultiDiGraph`` or ``networkx.MultiGraph`` with the parallel edges and their keys for
    a multigraph) with the snapshot's nodes, edges and attributes; weights are stored in the
    ``weight`` edge attribute (``weight=None`` leaves them out).
    :class:`~chronograph.InvalidValueError` if an edge has an attribute with the same name as
    ``weight``. Requires ``networkx``."""
    _require_snapshot(snapshot)
    weight = _text_or_none("weight", weight)
    try:
        import networkx as nx
    except ImportError as exc:  # pragma: no cover - exercised only without networkx
        raise ImportError("to_networkx requires networkx (pip install networkx)") from exc
    if snapshot.multigraph:
        multi: nx.MultiGraph[str] = nx.MultiDiGraph() if snapshot.directed else nx.MultiGraph()
        multi.add_nodes_from(_watched(snapshot.nodes(data=True)))
        # (u, v, key, data) records: attribute names such as "key" or "self" must not become
        # keyword arguments of add_edge.
        records: list[tuple[str, str, str, dict[str, Any]]] = []
        for u, v, key, w, attrs in _watched(snapshot.parallel_edges(data=True)):
            values: dict[str, Any] = dict(attrs)
            if weight is not None:
                if weight in values:
                    raise InvalidValueError(
                        f"parallel edge ({u!r}, {v!r}, {key!r}) has an attribute {weight!r}, which is "
                        "also the weight attribute name; pass weight=None or another name"
                    )
                values[weight] = w
            records.append((u, v, key, values))
        multi.add_edges_from(_watched(records))
        return multi
    out: nx.Graph[str] = nx.DiGraph() if snapshot.directed else nx.Graph()
    if not snapshot.has_attributes:
        out.add_nodes_from(_watched(snapshot.nodes()))
        if weight is None:
            out.add_edges_from((u, v) for u, v, _ in _watched(snapshot.edges()))
        else:
            out.add_weighted_edges_from(_watched(snapshot.edges()), weight=weight)
        return out
    out.add_nodes_from(_watched(snapshot.nodes(data=True)))
    edges: list[tuple[str, str, dict[str, Any]]] = []
    for u, v, w, attrs in _watched(snapshot.edges(data=True)):
        data: dict[str, Any] = dict(attrs)
        if weight is not None:
            if weight in data:
                raise InvalidValueError(
                    f"edge ({u!r}, {v!r}) has an attribute {weight!r}, which is also the weight "
                    "attribute name; pass weight=None or another name"
                )
            data[weight] = w
        edges.append((u, v, data))
    out.add_edges_from(_watched(edges))
    return out


def _when_free(path: Path, use: Callable[[], _Result]) -> _Result:
    """The result of ``use()``, which reads or replaces the file ``path``, as soon as nobody else is in
    its way. What can only be a missing right is raised at once, or soon if there is no file."""
    end = time.monotonic() + _PATIENCE
    missing = 0
    for _ in _watched(count()):
        try:
            return use()
        except _BUSY:
            try:
                mode = os.stat(path).st_mode
            except FileNotFoundError:
                missing += 1
            except OSError:
                missing = 0
            else:
                missing = 0
                if stat.S_ISDIR(mode) or not mode & stat.S_IWRITE:
                    raise
            if missing > 200 or time.monotonic() > end:
                raise
        time.sleep(0.005)
    raise AssertionError("unreachable")


def save(snapshot: Snapshot, path: str | os.PathLike[str]) -> None:
    """Writes ``snapshot.to_bytes()`` to ``path`` atomically: the data goes to a new temporary
    file in the same directory (created with the default permissions), is flushed to disk and
    then replaces ``path``, so readers never observe a partially written file. Windows denies that
    while somebody reads the old file, so there it waits for up to ten seconds."""
    _require_snapshot(snapshot)
    _write_atomically(Path(path), snapshot.to_bytes())


def _write_atomically(target: Path, data: bytes, mode: int | None = None) -> None:
    """Replaces a file, with the permissions ``mode`` or the default ones, as :func:`save` says it."""
    tmp = target.with_name(f".chronograph-{secrets.token_hex(8)}.tmp")
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0)
    try:
        fd = os.open(tmp, flags, 0o666)
    except OSError as exc:
        exc.filename = os.fspath(target)
        raise
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        if mode is not None:
            os.chmod(tmp, mode)
        _when_free(target, lambda: os.replace(tmp, target))
    except BaseException:
        tmp.unlink(missing_ok=True)
        raise
    if os.name == "posix":
        directory = os.open(target.parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)


def load(path: str | os.PathLike[str]) -> Snapshot:
    """Reads a snapshot written by :func:`save` (or any ``to_bytes()`` output). The result is the
    root of a new lineage; :class:`~chronograph.SnapshotFormatError` for invalid data. On Windows it
    waits for up to ten seconds for a :func:`save` that is just replacing the file."""
    source = Path(path)
    return Snapshot.from_bytes(_when_free(source, source.read_bytes))
