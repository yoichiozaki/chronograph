"""Interoperability helpers: edge lists, NetworkX and snapshot files.

These helpers are thin, pure-Python conveniences over the native API. NetworkX is optional and
imported only by the functions that need it.
"""

from __future__ import annotations

import os
import secrets
from collections.abc import Callable, Hashable, Iterable, Mapping, Sequence
from pathlib import Path
from typing import TYPE_CHECKING, Any

from chronograph._errors import DuplicateNodeError, InvalidValueError
from chronograph._native import Graph, Snapshot

if TYPE_CHECKING:
    import networkx as nx

__all__ = ["from_edges", "from_networkx", "load", "save", "to_networkx"]

_CHUNK = 1_000_000


def _chunks(items: Iterable[Any], size: int = _CHUNK) -> Iterable[list[Any]]:
    batch: list[Any] = []
    for item in items:
        batch.append(item)
        if len(batch) == size:
            yield batch
            batch = []
    if batch:
        yield batch


def _plain(value: Any) -> Any:
    """Converts NumPy scalars and arrays (common in NetworkX graphs built from pandas) to
    built-in values, recursively inside lists, tuples and dicts."""
    kind = type(value)
    if kind is int or kind is str or kind is float or kind is bool:
        return value
    if kind.__module__ == "numpy" and hasattr(value, "tolist"):
        return value.tolist()
    if isinstance(value, (list, tuple)):
        return [_plain(item) for item in value]
    if isinstance(value, dict):
        return {key: _plain(item) for key, item in value.items()}
    return value


def _imported_attrs(data: Mapping[Any, Any], skip: str | None) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for key, value in data.items():
        if key == skip or value is None:
            continue
        if not isinstance(key, str):
            raise TypeError(f"attribute keys must be str, not {type(key).__name__}")
        out[key] = _plain(value)
    return out


def from_edges(
    edges: Iterable[Sequence[Any]],
    *,
    directed: bool = True,
    nodes: Iterable[str] = (),
    default_weight: int = 1,
    message: str = "",
) -> Snapshot:
    """Builds the root snapshot of a new lineage from an edge list.

    ``edges`` yields ``(u, v)`` pairs (weight ``default_weight``), ``(u, v, weight)`` triples or
    ``(u, v, weight, attrs)`` quadruples whose ``attrs`` mapping becomes the edge's attributes.
    Every endpoint becomes a node; ``nodes`` adds further (for example isolated) nodes. Node IDs
    must be strings and weights integers in ``0..=2**64 - 1``. A repeated edge raises
    :class:`~chronograph.DuplicateEdgeError` (for undirected graphs in either orientation).

    Example::

        snap = cg.from_edges([("a", "b", 2), ("b", "c")], directed=False, message="import")
    """
    graph = Graph(directed=directed)
    known: set[str] = set()
    pending: list[str] = []

    def note(node: Any) -> None:
        if isinstance(node, str) and node not in known:
            known.add(node)
            pending.append(node)

    for node in nodes:
        if not isinstance(node, str):
            raise TypeError(f"node id must be a str, not {type(node).__name__}")
        note(node)
    triples: list[tuple[Any, Any, Any]] = []
    attributes: dict[tuple[Any, Any], Any] = {}
    for edge in edges:
        if len(edge) == 2:
            u, v = edge
            w: Any = default_weight
        elif len(edge) == 3:
            u, v, w = edge
        elif len(edge) == 4:
            u, v, w, attrs = edge
            if attrs:
                attributes[(u, v)] = attrs
        else:
            raise TypeError(
                f"edges must be (u, v) pairs, (u, v, weight) triples or (u, v, weight, attrs) "
                f"quadruples, got length {len(edge)}"
            )
        note(u)
        note(v)
        triples.append((u, v, w))
    graph.add_nodes(pending)
    for chunk in _chunks(triples):
        graph.add_edges(chunk)
    if attributes:
        graph.set_edge_attributes(attributes)
    return graph.commit(message)


def from_networkx(
    graph: nx.Graph[Any],
    *,
    weight: str | None = "weight",
    default_weight: int = 1,
    node_id: Callable[[Hashable], str] | None = None,
    attributes: bool = False,
    message: str = "",
) -> Snapshot:
    """Builds the root snapshot of a new lineage from a NetworkX ``Graph`` or ``DiGraph``.

    Edge weights are read from the ``weight`` attribute (``default_weight`` where it is absent;
    ``weight=None`` ignores it) and must be integers in ``0..=2**64 - 1``. Node IDs must be
    strings unless ``node_id`` maps each node to a unique string (for example ``node_id=str``).
    With ``attributes=True`` every other node and edge attribute is copied too: keys must be
    strings, values supported attribute values (NumPy scalars and arrays are converted to
    built-in values), and ``None`` values are skipped. Graph-level attributes are not copied.
    Multigraphs are rejected because chronograph stores at most one edge per node pair.
    """
    if graph.is_multigraph():
        raise TypeError("multigraphs are not supported (chronograph stores one edge per node pair)")
    convert: Callable[[Hashable], Any] = node_id if node_id is not None else (lambda node: node)
    ids: dict[Hashable, Any] = {}
    seen: dict[Any, Hashable] = {}
    for node in graph.nodes:
        cid = convert(node)
        if not isinstance(cid, str):
            raise TypeError(f"node id must be a str, not {type(cid).__name__} (pass node_id=str to convert)")
        if cid in seen:
            raise DuplicateNodeError(f"node_id maps both {seen[cid]!r} and {node!r} to {cid!r}", cid)
        seen[cid] = node
        ids[node] = cid
    snapshot_graph = Graph(directed=graph.is_directed())
    snapshot_graph.add_nodes(ids.values())

    def triples() -> Iterable[tuple[Any, Any, Any]]:
        for u, v, data in graph.edges(data=True):
            w = default_weight if weight is None else _plain(data.get(weight, default_weight))
            yield (ids[u], ids[v], w)

    for chunk in _chunks(triples()):
        snapshot_graph.add_edges(chunk)
    if attributes:
        node_attrs = {}
        for node, data in graph.nodes(data=True):
            if values := _imported_attrs(data, None):
                node_attrs[ids[node]] = values
        snapshot_graph.set_node_attributes(node_attrs)
        edge_attrs = {}
        for u, v, data in graph.edges(data=True):
            if values := _imported_attrs(data, weight):
                edge_attrs[(ids[u], ids[v])] = values
        snapshot_graph.set_edge_attributes(edge_attrs)
    return snapshot_graph.commit(message)


def to_networkx(snapshot: Snapshot, *, weight: str | None = "weight") -> nx.Graph[str]:
    """Returns a new NetworkX ``DiGraph`` (or ``Graph`` if undirected) with the snapshot's nodes,
    edges and attributes; weights are stored in the ``weight`` edge attribute (``weight=None``
    leaves them out). :class:`~chronograph.InvalidValueError` if an edge has an attribute with
    the same name as ``weight``. Requires ``networkx``."""
    try:
        import networkx as nx
    except ImportError as exc:  # pragma: no cover - exercised only without networkx
        raise ImportError("to_networkx requires networkx (pip install networkx)") from exc
    out: nx.Graph[str] = nx.DiGraph() if snapshot.directed else nx.Graph()
    if not snapshot.has_attributes:
        out.add_nodes_from(snapshot.nodes())
        if weight is None:
            out.add_edges_from((u, v) for u, v, _ in snapshot.edges())
        else:
            out.add_weighted_edges_from(snapshot.edges(), weight=weight)
        return out
    out.add_nodes_from(snapshot.nodes(data=True))
    edges: list[tuple[str, str, dict[str, Any]]] = []
    for u, v, w, attrs in snapshot.edges(data=True):
        data: dict[str, Any] = dict(attrs)
        if weight is not None:
            if weight in data:
                raise InvalidValueError(
                    f"edge ({u!r}, {v!r}) has an attribute {weight!r}, which is also the weight "
                    "attribute name; pass weight=None or another name"
                )
            data[weight] = w
        edges.append((u, v, data))
    out.add_edges_from(edges)
    return out


def save(snapshot: Snapshot, path: str | os.PathLike[str]) -> None:
    """Writes ``snapshot.to_bytes()`` to ``path`` atomically: the data goes to a new temporary
    file in the same directory (created with the default permissions), is flushed to disk and
    then replaces ``path``, so readers never observe a partially written file."""
    target = Path(path)
    data = snapshot.to_bytes()
    tmp = target.with_name(f".{target.name}.{secrets.token_hex(8)}.tmp")
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0)
    fd = os.open(tmp, flags, 0o666)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, target)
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
    root of a new lineage; :class:`~chronograph.SnapshotFormatError` for invalid data."""
    return Snapshot.from_bytes(Path(path).read_bytes())
