"""Exception hierarchy of chronograph.

Every error chronograph raises for an invalid operation is a :class:`ChronographError` and
also an instance of the built-in exception that describes its category, so code written
against the built-ins keeps working:

* :class:`NotFoundError` (a :class:`KeyError`): a node, edge or attribute does not exist in the
  addressed version.
* :class:`InvalidValueError` (a :class:`ValueError`): invalid arguments, duplicates and
  invalid version relationships. :class:`NotConnectedError` is the subclass for measures that
  need a connected graph, :class:`TimeOrderError` the one for a commit earlier than its parent.
* :class:`LimitExceededError` (an :class:`OverflowError`): a numeric limit would be exceeded.
* :class:`ConvergenceError` (a :class:`RuntimeError`): an iterative algorithm did not converge.
* :class:`RepositoryError` (an :class:`OSError`): a repository operation failed in the file
  system or on the network; :class:`RepositoryLockedError` (also a :class:`TimeoutError`) when
  another writer's lock was held too long.
* :class:`ComputationCancelledError` (a :class:`RuntimeError`): a :class:`~chronograph.cancellation`
  stopped the call; :class:`ComputationTimeoutError` (also a :class:`TimeoutError`) when its time was
  up.

Arguments of the wrong type raise the built-in :class:`TypeError`. A failed operation never
changes any graph, snapshot or index.

All details live in ``args``, so every exception pickles and compares like a built-in one. The floats
in a pickle keep every bit, whatever the protocol.
"""

from __future__ import annotations

import copy
import operator
import struct
from collections.abc import Callable
from dataclasses import dataclass
from fractions import Fraction
from typing import Any, Literal, SupportsIndex, TypeAlias, cast

# Imported at run time (not only for type checking) so that typing.get_type_hints resolves the
# annotations of Conflict; _types imports nothing from chronograph.
from chronograph._types import AttrInput, AttrValue

__all__ = [
    "AttributeNotFoundError",
    "ChronographError",
    "CommitNotFoundError",
    "ComputationCancelledError",
    "ComputationTimeoutError",
    "Conflict",
    "ConvergenceError",
    "DuplicateAttributeError",
    "DuplicateEdgeError",
    "DuplicateNodeError",
    "EdgeExistsError",
    "EdgeNotFoundError",
    "GraphKindError",
    "IndexMismatchError",
    "InvalidNodeIdError",
    "InvalidValueError",
    "InvalidWeightError",
    "LimitExceededError",
    "LineageError",
    "MergeConflictError",
    "NegativeCycleError",
    "NodeExistsError",
    "NodeNotFoundError",
    "NotAcyclicError",
    "NotConnectedError",
    "NotFastForwardError",
    "NotFoundError",
    "ParallelEdgeExistsError",
    "ParallelEdgeNotFoundError",
    "PushRejectedError",
    "QuerySyntaxError",
    "RdfSyntaxError",
    "RefConflictError",
    "RefNotFoundError",
    "ReplayConflictError",
    "RepositoryError",
    "RepositoryLockedError",
    "SinkMissingError",
    "SnapshotFormatError",
    "SourceMissingError",
    "TimeOrderError",
]


class _Bits:
    """Stands for a NaN in a pickle, which is loaded as the float with the same bits."""

    def __init__(self, value: float) -> None:
        self.value = value

    def __reduce__(self) -> tuple[Any, ...]:
        from chronograph._native import _float_from_bits  # which needs the exceptions of this module

        return _float_from_bits, struct.unpack("<Q", struct.pack("<d", self.value))


class _Repaired:
    """Stands for ``value`` in a pickle, which is loaded as :func:`_repaired` of the two."""

    def __init__(self, value: Any, repairs: list[tuple[Any, list[tuple[Any, Any]]]]) -> None:
        self.value, self.repairs = value, repairs

    def __reduce__(self) -> tuple[Any, ...]:
        return _repaired, (self.value, self.repairs)


def _repaired(value: Any, repairs: list[tuple[Any, list[tuple[Any, Any]]]]) -> Any:
    """``value``, once the lists and dicts in ``repairs`` have the items that are given there by index or key.
    One that contains the object that is being loaded need not be complete: what it lacks is left out."""
    for container, items in repairs:
        for key, item in items:
            if key in container if type(container) is dict else key < len(container):
                container[key] = item
    return value


def _with_bits(reduced: tuple[Any, ...]) -> tuple[Any, ...]:
    """The parts ``reduced`` that an object is pickled as, with the bits of every NaN in them. The pickle that they
    become a part of knows an object again by its ``id``, so all of them stay the same objects. Lists and dicts
    get their NaNs after they have been loaded. Nobody can do that for a tuple, so one with a NaN is replaced."""
    found: dict[int, Any] = {}
    queue, has_nan = [reduced], False
    while queue:
        value: Any = queue.pop()
        if type(value) is float:
            has_nan |= value != value
        elif type(value) in (tuple, list, dict) and id(value) not in found:
            found[id(value)] = value
            queue.extend(value.values() if type(value) is dict else value)
    if not has_nan:
        return reduced
    replaced: dict[int, tuple[Any, ...]] = {}

    def exact(value: Any) -> Any:
        """What is written in the place of ``value``."""
        if type(value) is float and value != value:
            return _Bits(value)
        if type(value) is not tuple:
            return value
        if id(value) not in replaced:
            items = [exact(item) for item in value]
            replaced[id(value)] = value if all(map(operator.is_, items, value)) else tuple(items)
        return replaced[id(value)]

    function, arguments, *rest = reduced
    state = rest[0] if rest else None
    repairs = []
    for container in found.values():
        if type(container) is not tuple and container is not state:
            entries = container.items() if type(container) is dict else enumerate(container)
            items = [(key, new) for key, item in entries if (new := exact(item)) is not item]
            if items:
                repairs.append((container, items))
    arguments = exact(arguments)
    if state is not None:  # the attributes of the object, of which this is the only dict
        state = {key: exact(item) for key, item in state.items()} if type(state) is dict else exact(state)
        rest[0] = _Repaired(state, repairs) if repairs else state
    elif repairs:
        arguments = (*arguments[:-1], _Repaired(arguments[-1], repairs))
    return (function, arguments, *rest)


class _ExactPickle:
    """Base of the classes whose objects hold attribute values. Protocol 0 writes floats as text and every
    NaN as ``nan``, while change sets compare floats bit by bit. So there a NaN is pickled as its bits, like
    in a :class:`~chronograph.Diff`; the other protocols keep them anyway."""

    def __reduce_ex__(self, protocol: SupportsIndex, /) -> str | tuple[Any, ...]:
        reduced = super().__reduce_ex__(protocol)
        return _with_bits(reduced) if operator.index(protocol) == 0 and isinstance(reduced, tuple) else reduced


class ChronographError(_ExactPickle, Exception):
    """Base class of every error chronograph raises for an invalid operation."""


class NotFoundError(ChronographError, KeyError):
    """A referenced node, edge or attribute does not exist in the addressed version."""

    def __str__(self) -> str:
        if len(self.args) == 1 and isinstance(self.args[0], str):
            return self.args[0]
        return super().__str__()


def _node_of(target: object) -> str | None:
    return target if isinstance(target, str) else None


def _edge_of(target: object) -> tuple[str, str] | None:
    if isinstance(target, tuple):
        u, v = target
        return (str(u), str(v))
    return None


class NodeNotFoundError(NotFoundError):
    """A node does not exist. ``args[0]`` (and :attr:`node`) is the node ID."""

    @property
    def node(self) -> str:
        """The missing node ID."""
        return str(self.args[0])

    def __str__(self) -> str:
        return f"node {self.args[0]!r} not found"


class EdgeNotFoundError(NotFoundError):
    """An edge does not exist. ``args[0]`` (and :attr:`edge`) is the ``(u, v)`` pair as given."""

    @property
    def edge(self) -> tuple[str, str]:
        """The missing edge as ``(u, v)``."""
        u, v = self.args[0]
        return (str(u), str(v))

    def __str__(self) -> str:
        u, v = self.args[0]
        return f"edge ({u!r}, {v!r}) not found"


class AttributeNotFoundError(NotFoundError):
    """An attribute is not set: :attr:`key` of :attr:`node`, or of :attr:`edge` (the other one
    is ``None``)."""

    def __str__(self) -> str:
        return str(self.args[0])

    @property
    def node(self) -> str | None:
        """The node whose attribute is missing (``None`` for an edge attribute)."""
        return _node_of(self.args[1])

    @property
    def edge(self) -> tuple[str, str] | None:
        """The edge ``(u, v)`` as given whose attribute is missing (``None`` for a node
        attribute)."""
        return _edge_of(self.args[1])

    @property
    def key(self) -> str:
        """The attribute key."""
        return str(self.args[2])


class InvalidValueError(ChronographError, ValueError):
    """Invalid argument, duplicate entity or invalid version relationship."""

    def __str__(self) -> str:
        return str(self.args[0]) if self.args else ""


class _NodeDetail(InvalidValueError):
    @property
    def node(self) -> str:
        """The node ID the error refers to."""
        return str(self.args[1])


class _EdgeDetail(InvalidValueError):
    @property
    def edge(self) -> tuple[str, str]:
        """The edge ``(u, v)`` the error refers to, as given."""
        u, v = self.args[1]
        return (str(u), str(v))


class InvalidNodeIdError(InvalidValueError):
    """A node ID was the empty string."""


class InvalidWeightError(InvalidValueError):
    """An edge weight was negative (weights are integers in ``0..=2**64 - 1``)."""


class NodeExistsError(_NodeDetail):
    """``add_node``/``add_nodes`` for a node that already exists (see :attr:`node`)."""


class EdgeExistsError(_EdgeDetail):
    """``add_edge``/``add_edges`` for an edge that already exists, in either orientation if
    undirected (see :attr:`edge`)."""


class ParallelEdgeExistsError(EdgeExistsError):
    """``add_parallel_edge`` with a :attr:`key` that a parallel edge of the pair already has (see
    :attr:`edge`)."""

    @property
    def key(self) -> str:
        """The parallel edge key."""
        return str(self.args[2])


class ParallelEdgeNotFoundError(EdgeNotFoundError):
    """No parallel edge of the pair (see :attr:`edge`) has this :attr:`key`."""

    def __str__(self) -> str:
        u, v = self.args[0]
        return f"parallel edge ({u!r}, {v!r}) with key {self.args[1]!r} not found"

    @property
    def key(self) -> str:
        """The missing parallel edge key."""
        return str(self.args[1])


class DuplicateNodeError(_NodeDetail):
    """A batch listed the same node twice (see :attr:`node`)."""


class DuplicateEdgeError(_EdgeDetail):
    """A batch listed the same edge twice, in either orientation if undirected (see
    :attr:`edge`)."""


class DuplicateAttributeError(InvalidValueError):
    """A batch listed the same attribute (:attr:`key`) of the same :attr:`node` or :attr:`edge`
    twice (the other one is ``None``)."""

    @property
    def node(self) -> str | None:
        """The node of the repeated attribute (``None`` for an edge attribute)."""
        return _node_of(self.args[1])

    @property
    def edge(self) -> tuple[str, str] | None:
        """The edge ``(u, v)`` of the repeated attribute, as given (``None`` for a node
        attribute)."""
        return _edge_of(self.args[1])

    @property
    def key(self) -> str:
        """The attribute key."""
        return str(self.args[2])


class LineageError(InvalidValueError):
    """The objects belong to unrelated lineages, or an index was moved to a version that is not
    its own version or a descendant of it."""


class SourceMissingError(_NodeDetail):
    """The root node of a shortest-path or dominator-tree index, or the source of a maximum-flow
    index, does not exist in the target version (see :attr:`node`)."""


class SinkMissingError(_NodeDetail):
    """The sink of a maximum-flow index does not exist in the target version (see
    :attr:`node`)."""


class IndexMismatchError(InvalidValueError):
    """Two indexes cannot be compared: they have different roots, directions or sinks, or are
    versions of different queries, programs, validations or reasoners."""


class GraphKindError(InvalidValueError):
    """The operation is only defined for directed (or only for undirected) graphs, or only for
    multigraphs (or only for simple graphs: a multigraph's edges change through its parallel
    edges)."""


class NotAcyclicError(InvalidValueError):
    """The graph has a directed cycle; :attr:`cycle` lists one."""

    @property
    def cycle(self) -> list[str]:
        """Node IDs of one cycle, starting and ending at the same node (``[a, a]`` for a
        self-loop)."""
        return [str(n) for n in self.args[1]]


class NegativeCycleError(InvalidValueError):
    """Shortest paths are undefined because of a cycle of negative total cost (real-valued
    costs, for example ``bellman_ford_path``); :attr:`cycle` lists one."""

    @property
    def cycle(self) -> list[str]:
        """Node IDs of the cycle in arc order, starting and ending at its smallest ID."""
        return [str(n) for n in self.args[1]]


class SnapshotFormatError(InvalidValueError):
    """Serialized snapshot data is malformed, truncated, corrupted or of an unsupported
    format version."""


class QuerySyntaxError(InvalidValueError):
    """The text given to :func:`~chronograph.query`, :func:`~chronograph.execute`,
    :func:`~chronograph.datalog` or :mod:`chronograph.sparql` is malformed; :attr:`position` is
    where."""

    @property
    def position(self) -> int:
        """The character offset of the problem in the query text."""
        return int(self.args[1])


class RdfSyntaxError(InvalidValueError):
    """An RDF document given to :mod:`chronograph.rdf` is malformed (or not UTF-8): ``str(error)``
    says what was expected, :attr:`line`, :attr:`column` and :attr:`offset` where."""

    @property
    def line(self) -> int:
        """The line of the problem (1-based)."""
        return int(self.args[1])

    @property
    def column(self) -> int:
        """The column of the problem (1-based, in characters)."""
        return int(self.args[2])

    @property
    def offset(self) -> int:
        """The byte offset of the problem in the document (0-based). A ``str`` counts as UTF-8."""
        return int(self.args[3])


class RepositoryError(ChronographError, OSError):
    """A :class:`~chronograph.Repository` operation failed in the file system, the path is not a
    repository, or a :class:`~chronograph.RemoteRepository` could not be used (unreachable,
    a wrong token, an unexpected reply). ``str(error)`` names the path or URL and the cause.
    ``errno`` is set when the operating system supplied an error code."""

    def __str__(self) -> str:
        if self.strerror is not None:
            return str(self.strerror)
        return str(self.args[0]) if self.args else ""


class RepositoryLockedError(RepositoryError, TimeoutError):
    """A ref update waited longer than the repository's ``lock_timeout`` for another writer's
    lock file. The lock of a crashed process is taken over where the system can tell that it runs
    no more. If it is still there and no writer is running, delete the lock file named in the message."""


class CommitNotFoundError(NotFoundError):
    """A commit is not stored in the repository (see :attr:`commit_id`)."""

    def __str__(self) -> str:
        return str(self.args[0])

    @property
    def commit_id(self) -> str:
        """The missing commit ID."""
        return str(self.args[1])


class RefNotFoundError(NotFoundError):
    """The repository has no ref with this :attr:`name`."""

    def __str__(self) -> str:
        return str(self.args[0])

    @property
    def name(self) -> str:
        """The missing ref name."""
        return str(self.args[1])


class RefConflictError(InvalidValueError):
    """A compare-and-swap ref update failed: ref :attr:`name` did not hold the :attr:`expected`
    commit but :attr:`actual` (``None``: no ref). Another writer moved it; nothing changed."""

    @property
    def name(self) -> str:
        """The ref name."""
        return str(self.args[1])

    @property
    def expected(self) -> str | None:
        """The commit ID the caller expected (``None``: no ref)."""
        return None if self.args[2] is None else str(self.args[2])

    @property
    def actual(self) -> str | None:
        """The commit ID the ref holds (``None``: no ref)."""
        return None if self.args[3] is None else str(self.args[3])


class NotFastForwardError(InvalidValueError):
    """``push``, ``pull`` or ``clone_to`` would move ref :attr:`name` from :attr:`current` to
    :attr:`new`, whose history does not hold it: the histories diverged. Fetch, merge the two (or
    rebase the local work onto the remote tip), publish and push again."""

    @property
    def name(self) -> str:
        """The ref name."""
        return str(self.args[1])

    @property
    def current(self) -> str:
        """The commit ID the ref holds."""
        return str(self.args[2])

    @property
    def new(self) -> str:
        """The commit ID that does not descend from it."""
        return str(self.args[3])


class PushRejectedError(InvalidValueError):
    """``push`` to a :class:`~chronograph.RemoteRepository` whose server checks what is pushed
    (``Repository.serve(check=...)``): it refuses to move ref :attr:`name`, and :attr:`reason` says
    why. The ref has not moved. Pushing the same commit again asks the same check again."""

    @property
    def name(self) -> str:
        """The ref name."""
        return str(self.args[1])

    @property
    def reason(self) -> str:
        """What the check of the server says."""
        return str(self.args[2])


@dataclass(frozen=True)
class Settled(_ExactPickle):
    """The value that a ``resolve`` function gives to a conflict, made by :meth:`Conflict.settle`."""

    value: AttrInput | None


@dataclass(frozen=True)
class Conflict(_ExactPickle):
    """One reason a change set or merge cannot be applied (see :class:`MergeConflictError`).
    A ``resolve`` function, as :func:`~chronograph.merge` takes it, decides what becomes of each.

    ``kind`` is one of:

    * ``"edge"``: the workspace holds a value for :attr:`edge` that is neither the change's
      starting value (:attr:`base`) nor its result (:attr:`theirs`); :attr:`ours` is the value
      found. Weights are ``None`` when the edge is absent.
    * ``"node_in_use"``: the change removes :attr:`node`, but the workspace has incident
      :attr:`edges` the change keeps.
    * ``"missing_endpoint"``: the change adds or keeps :attr:`edge`, but its endpoint
      :attr:`node` would not exist.
    * ``"attribute"``: attribute :attr:`key` of :attr:`node` (or of :attr:`edge`) holds a value
      (:attr:`ours`) that is neither the change's starting value (:attr:`base`) nor its result
      (:attr:`theirs`). Values are ``None`` when the attribute is not set.
    * ``"missing_attribute_target"``: the change sets attribute :attr:`key` of :attr:`node` (or
      of :attr:`edge`), which would not exist.
    * ``"attributes_in_use"``: the change removes :attr:`node` (or :attr:`edge`), but the
      workspace has attributes on it, listed in :attr:`keys`, that the change does not remove:
      one side changed the element while the other deleted it.

    Where a merge has no starting value, because the versions that it starts from
    (``merge_bases``) have changed the element in different ways, :attr:`base` is a value that
    neither side has: the last one that they had in common, if there is one.
    """

    kind: Literal[
        "edge",
        "node_in_use",
        "missing_endpoint",
        "attribute",
        "missing_attribute_target",
        "attributes_in_use",
    ]
    edge: tuple[str, str] | None = None
    node: str | None = None
    base: AttrValue | None = None
    ours: AttrValue | None = None
    theirs: AttrValue | None = None
    edges: tuple[tuple[str, str], ...] = ()
    key: str | None = None
    keys: tuple[str, ...] = ()

    def settle(self, value: AttrInput | None) -> Settled:
        """What a ``resolve`` function returns to give the edge another weight (kind ``"edge"``), or the
        attribute another value (kind ``"attribute"``). ``None`` removes the edge or the attribute. A
        parallel edge of a multigraph is a dict with its ``"weight"`` and its ``"attrs"``, as in
        :attr:`ours`. The weight may also be an integer up to ``2**64 - 1`` even when the record
        stores it as a decimal string."""
        return Settled(value)


Resolve: TypeAlias = Literal["ours", "theirs"] | Callable[[Conflict], Literal["ours", "theirs"] | Settled | None]
"""What becomes of conflicts: a side that wins all of them, or a function that decides about each. ``None``
leaves a conflict as it is."""


def _conflict(details: tuple[Any, ...]) -> Conflict:
    kind, edge, node, base, ours, theirs, edges, key, keys = details
    return Conflict(
        kind=kind,
        edge=None if edge is None else (str(edge[0]), str(edge[1])),
        node=node,
        base=copy.deepcopy(base),
        ours=copy.deepcopy(ours),
        theirs=copy.deepcopy(theirs),
        edges=tuple((str(u), str(v)) for u, v in edges),
        key=key,
        keys=tuple(str(k) for k in keys),
    )


class MergeConflictError(InvalidValueError):
    """A change set (``Graph.apply_diff``) or merge (``merge``) could not be applied; nothing
    was changed. :attr:`conflicts` lists every conflict."""

    @property
    def conflicts(self) -> list[Conflict]:
        """Every conflict found, in change-set order (new objects on every access)."""
        return [_conflict(details) for details in self.args[1]]


class ReplayConflictError(MergeConflictError):
    """``rebase`` or ``amend`` could not replay a commit on its new base: :attr:`version_id`
    names the original commit and :attr:`conflicts` lists its conflicts. Nothing was returned;
    the original history is unchanged."""

    @property
    def version_id(self) -> str:
        """The version ID of the commit that does not apply."""
        return str(self.args[2])


class TimeOrderError(InvalidValueError):
    """A commit would be earlier than its parent, and times do not go back along a history. If a commit
    was to be replayed (``Repository.publish``, ``rebase``), :attr:`version_id` names it, and
    ``times="move"`` gives it the time of its new parent instead. Nothing has changed."""

    @property
    def version_id(self) -> str | None:
        """The version ID of the commit that was to be replayed; None for a new commit."""
        return None if self.args[1] is None else str(self.args[1])

    @property
    def timestamp(self) -> int:
        """The timestamp of the commit."""
        return int(self.args[2])

    @property
    def parent_time(self) -> int:
        """The time of the version that it was to follow."""
        return int(self.args[3])


class LimitExceededError(ChronographError, OverflowError):
    """A numeric limit would be exceeded: a weight above ``2**64 - 1`` or another number that its
    argument cannot hold (a negative size or seed, a timestamp outside 64 bits), a distance or
    component size beyond the supported range, too many distinct node IDs in one lineage, or work
    beyond a limit such as ``max_facts``."""


class ComputationCancelledError(ChronographError, RuntimeError):
    """A native call was stopped by a :class:`~chronograph.cancellation` around it, or not started
    because that was cancelled already. There is no partial result, and nothing has changed."""

    def __str__(self) -> str:
        return str(self.args[0]) if self.args else ""

    @property
    def timed_out(self) -> bool:
        """Whether the time was up (:class:`ComputationTimeoutError`); otherwise somebody called
        :meth:`~chronograph.CancellationToken.cancel`."""
        return isinstance(self, ComputationTimeoutError)


class ComputationTimeoutError(ComputationCancelledError, TimeoutError):
    """A native call was stopped because the ``timeout`` of a :class:`~chronograph.cancellation` or
    :class:`~chronograph.CancellationToken` was over."""


class NotConnectedError(InvalidValueError):
    """The measure needs a connected graph (strongly connected if directed), for example an
    eccentricity, the diameter or the average shortest path length, and the graph is not."""


class ConvergenceError(ChronographError, RuntimeError):
    """An iterative method (eigenvector, Katz or HITS centrality, ...) did not reach its
    tolerance within the iteration limit, an exact optimization needs more pivots than its
    ``max_pivots`` or ``max_nodes``, or a community search more moves than its ``max_moves``. The limit is
    available as :attr:`iterations`. For a program with integer variables, :attr:`best_objective` and
    :attr:`best_x` are the best answer so far, and :attr:`bound` is what no answer can improve on.
    For a community search, :attr:`best_communities` are those that it had found."""

    def __str__(self) -> str:
        return str(self.args[0]) if self.args else ""

    @property
    def iterations(self) -> int:
        """The iteration limit that was reached."""
        return int(self.args[1])

    def _so_far(self, i: int) -> Any:
        return self.args[i] if len(self.args) > i else None

    @property
    def best_objective(self) -> Fraction | None:
        """The objective of :attr:`best_x`."""
        return cast(Fraction | None, self._so_far(2))

    @property
    def best_x(self) -> list[Fraction] | None:
        """The best feasible point that the search of an integer program had found, a new list on every
        access; None if it had found none, and for every other method."""
        values = self._so_far(3)
        return None if values is None else list(values)

    @property
    def bound(self) -> Fraction | None:
        """No feasible point of the integer program has a better objective than this one. None if the search
        had not proved a bound yet, and for every other method."""
        return cast(Fraction | None, self._so_far(4))

    @property
    def best_communities(self) -> list[list[str]] | None:
        """The communities after the ``max_moves`` moves of a community search, in the form and order of its
        result, new lists on every access; None for every other method."""
        found = self._so_far(5)
        return None if found is None else [list(community) for community in found]
