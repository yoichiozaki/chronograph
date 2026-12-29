"""The types that annotations of the package name: attribute values, the literal arguments and the
counters of the indexes. They exist at run time, so that ``typing.get_type_hints`` resolves the
annotations that use them, and are public through :mod:`chronograph.typing`."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from fractions import Fraction
from typing import Literal, Protocol, SupportsFloat, SupportsIndex, TypeAlias, TypedDict

__all__ = [
    "ArrowStream",
    "AttrInput",
    "AttrValue",
    "ColoringStrategy",
    "ComponentsStats",
    "CoreStats",
    "DatalogStats",
    "DatalogStep",
    "DegreeKind",
    "Direction",
    "DominatorStats",
    "FloatInput",
    "FlowObjectiveKind",
    "FlowStats",
    "HistoryStats",
    "LinearProgramBound",
    "LinearProgramBranch",
    "LinearProgramInfeasible",
    "LinearProgramNode",
    "LinearProgramStats",
    "LocalIndexStats",
    "Mode",
    "MulticommodityStats",
    "PageRankIndexStats",
    "PathsStats",
    "Policy",
    "RelationKind",
    "ShaclStats",
    "SpanningForestStats",
    "StandingSparqlStats",
    "StandingStats",
    "StrongStats",
    "TriangleStats",
    "TspMethod",
]

AttrValue: TypeAlias = bool | int | float | str | list["AttrValue | None"] | dict[str, "AttrValue | None"]
"""An attribute value as chronograph returns it. ``None`` occurs only inside lists and dicts: an
attribute that is not set is absent, never ``None``."""

AttrInput: TypeAlias = bool | int | float | str | Sequence["AttrInput | None"] | Mapping[str, "AttrInput | None"]
"""An attribute value chronograph accepts: sequences (``list``, ``tuple``, ...; not bytes) are stored
as lists and mappings with ``str`` keys as dicts."""

FloatInput: TypeAlias = SupportsFloat | SupportsIndex
"""A number that chronograph takes for a ``float``: an ``int``, a ``float``, or an object whose type has
``__float__`` or else ``__index__``, such as the numbers of NumPy, ``Fraction`` and ``Decimal``. (Where it
takes one for an ``int``, the annotation is ``SupportsIndex``.)"""


class ArrowStream(Protocol):
    """A table that :func:`chronograph.from_arrow` reads: whatever offers itself as a stream of Arrow record
    batches, such as a PyArrow table or reader, a data frame of Polars or pandas and a DuckDB relation."""

    def __arrow_c_stream__(self, requested_schema: object | None = None) -> object:
        """An ``ArrowArrayStream`` in a capsule (the PyCapsule interface of the Arrow C stream)."""


Mode: TypeAlias = Literal["build", "incremental", "rebuild"]
"""How an index got to its version: built there, moved with the changes by ``at``, or built anew by
``at``, whose ``stats["reason"]`` says why."""

Policy: TypeAlias = Literal["conservative", "dynamic"]
"""Whether ``at`` rebuilds after removals and unfavourable weight changes, or repairs them too."""

Times: TypeAlias = Literal["keep", "move"]
"""Whether a commit that is replayed on a version with a later time stays as it is, which is an error, or
gets that time."""

Direction: TypeAlias = Literal["forward", "reverse"]
"""Whether :func:`chronograph.sssp` measures from its source, or towards it."""

DegreeKind: TypeAlias = Literal["in", "out", "in+out"]
"""The degrees that :func:`chronograph.algorithms.average_neighbor_degree` and
:func:`chronograph.algorithms.average_degree_connectivity` read."""

ColoringStrategy: TypeAlias = Literal[
    "largest_first",
    "smallest_last",
    "independent_set",
    "random_sequential",
    "connected_sequential",
    "connected_sequential_bfs",
    "connected_sequential_dfs",
    "saturation_largest_first",
    "DSATUR",
]
"""The orders in which :func:`chronograph.algorithms.greedy_color` colors the nodes."""

TspMethod: TypeAlias = Literal[
    "christofides", "greedy", "two_opt", "simulated_annealing", "threshold_accepting", "exact"
]
"""The methods of :func:`chronograph.algorithms.traveling_salesman_problem`."""

RelationKind: TypeAlias = Literal["<=", "==", ">="]
"""The relations of the constraints of :func:`chronograph.algorithms.linear_program` and
:class:`chronograph.algorithms.LinearProgram`."""

FlowObjectiveKind: TypeAlias = Literal["max_total", "max_concurrent", "min_cost"]
"""The objectives of :func:`chronograph.algorithms.multicommodity_flow`."""


class PathsStats(TypedDict):
    """The counters of :attr:`chronograph.Paths.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_edges: int
    scanned_edges: int
    successful_relaxations: int
    changed_labels: int
    seed_checks: int
    heap_pushes: int
    heap_pops: int
    copied_blocks: int
    invalidated_labels: int
    densified: bool


class ComponentsStats(TypedDict):
    """The counters of :attr:`chronograph.Components.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_edges: int
    scanned_edges: int
    added_nodes: int
    removed_nodes: int
    verified_removals: int
    unions: int
    find_steps: int
    copied_blocks: int


class StrongStats(TypedDict):
    """The counters of :attr:`chronograph.StrongComponents.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_edges: int
    scanned_edges: int
    added_nodes: int
    removed_nodes: int
    ordered_insertions: int
    searched_insertions: int
    merged_components: int
    relabelled_components: int
    verified_removals: int
    tree_repairs: int
    recomputed_components: int
    find_steps: int
    copied_blocks: int


class TriangleStats(TypedDict):
    """The counters of :attr:`chronograph.Triangles.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_edges: int
    scanned_edges: int
    inserted_edges: int
    removed_edges: int
    changed_triangles: int
    changed_nodes: int
    copied_blocks: int


class CoreStats(TypedDict):
    """The counters of :attr:`chronograph.CoreNumbers.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_edges: int
    scanned_edges: int
    inserted_edges: int
    removed_edges: int
    candidates: int
    promoted: int
    demoted: int
    relabeled_nodes: int
    copied_blocks: int


class FlowStats(TypedDict):
    """The counters of :attr:`chronograph.MaxFlow.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_edges: int
    scanned_edges: int
    phases: int
    augmenting_paths: int
    repaired_pairs: int
    reused_cut: bool
    copied_blocks: int


class SpanningForestStats(TypedDict):
    """The counters of :attr:`chronograph.SpanningForest.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_edges: int
    scanned_edges: int
    tree_steps: int
    inserted_edges: int
    removed_edges: int
    swapped_edges: int
    reconnected_edges: int
    copied_blocks: int


class DominatorStats(TypedDict):
    """The counters of :attr:`chronograph.Dominators.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_edges: int
    scanned_edges: int
    searched_insertions: int
    affected_nodes: int
    moved_nodes: int
    reached_nodes: int
    recomputed_regions: int
    recomputed_nodes: int
    lost_nodes: int
    copied_blocks: int


class PageRankIndexStats(TypedDict):
    """The counters of :attr:`chronograph.PageRankIndex.stats`."""

    mode: Mode
    reason: str | None
    touched_nodes: int
    pushes: int
    cleanup: bool


class LocalIndexStats(TypedDict):
    """The counters of :attr:`chronograph.LocalIndex.stats`."""

    mode: Mode
    seeds: int
    recomputed: int
    removed: int


class DatalogStats(TypedDict):
    """The counters of :attr:`chronograph.Datalog.stats` and :attr:`chronograph.ontology.Reasoner.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_facts: int
    inserted_facts: int
    deleted_facts: int
    overdeleted_facts: int
    rederived_facts: int
    derivations: int
    iterations: int
    work: int
    copied_blocks: int


class DatalogStep(TypedDict):
    """One step of a derivation that :meth:`chronograph.Datalog.explain` returns: ``fact`` of
    ``relation``, from the snapshot, given by the program as a fact, or derived by the rule at position
    ``clause`` (its ``text``) with ``bindings`` for its variables from the steps ``premises``."""

    relation: str
    fact: tuple[AttrValue, ...]
    kind: Literal["snapshot", "fact", "rule"]
    clause: int | None
    text: str | None
    bindings: dict[str, AttrValue]
    premises: list[int]


class HistoryStats(TypedDict):
    """The counters of :attr:`chronograph.QueryHistory.stats`."""

    versions: int
    incremental: int
    evaluated: int
    reason: str | None
    work: int


class ShaclStats(TypedDict):
    """The counters of :attr:`chronograph.shacl.Validator.stats`. ``inserted_results`` and ``removed_results`` are the
    results that the version and the previous one do not have in common, as multisets."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_triples: int
    affected_focus_nodes: int
    validated_focus_nodes: int
    inserted_results: int
    removed_results: int
    search_steps: int
    work: int
    copied_blocks: int


class StandingSparqlStats(TypedDict):
    """The counters of :attr:`chronograph.sparql.StandingQuery.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_triples: int
    scanned_triples: int
    compared_rows: int
    delta_rows: int
    affected_groups: int
    group_rows: int
    replanned: int
    added_rows: int
    removed_rows: int
    work: int
    copied_blocks: int


class StandingStats(TypedDict):
    """The counters of :attr:`chronograph.StandingQuery.stats`."""

    mode: Mode
    reason: str | None
    version_steps: int
    changed_nodes: int
    changed_edges: int
    seeds: int
    delta_rows: int
    added_rows: int
    removed_rows: int
    affected_groups: int
    work: int
    copied_blocks: int


class LinearProgramStats(TypedDict):
    """The counters of :attr:`chronograph.algorithms.LinearProgramResult.stats`."""

    float_pivots: int
    exact_pivots: int
    bland_pivots: int
    factorizations: int
    basis_repairs: int
    refinements: int
    exact_solves: int
    nodes: int


class LinearProgramBranch(TypedDict):
    """A node of :attr:`chronograph.algorithms.LinearProgramResult.tree` that divides its points: those with
    ``x[variable] <= at`` are in the first of its ``children``, those with ``x[variable] >= at + 1`` in the
    second."""

    kind: Literal["branch"]
    variable: int
    at: int
    children: list[int]


class LinearProgramBound(TypedDict):
    """A leaf of :attr:`chronograph.algorithms.LinearProgramResult.tree` none of whose points is better than
    ``bound``, with the multipliers of the constraints that show it."""

    kind: Literal["bound"]
    bound: Fraction
    duals: dict[int, Fraction]


class LinearProgramInfeasible(TypedDict):
    """A leaf of :attr:`chronograph.algorithms.LinearProgramResult.tree` that has no point, with the
    multipliers of the constraints that show it."""

    kind: Literal["infeasible"]
    duals: dict[int, Fraction]


LinearProgramNode: TypeAlias = LinearProgramBranch | LinearProgramBound | LinearProgramInfeasible
"""A node of :attr:`chronograph.algorithms.LinearProgramResult.tree`; ``kind`` tells which one."""


class MulticommodityStats(TypedDict):
    """The counters of :attr:`chronograph.algorithms.MulticommodityFlowResult.stats`."""

    rounds: int
    exact_rounds: int
    columns: int
    start_columns: int
    rows: int
    float_pivots: int
    exact_pivots: int
    refinements: int
    exact_solves: int
