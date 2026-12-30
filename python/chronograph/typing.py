"""Names for annotations: attribute values, tables, the literal arguments of the library, and the counters
that the ``stats`` of the indexes and exact solvers return (``docs/semantics.md`` explains them).

``import chronograph`` does not import this module, whose name would hide that of the standard library
after ``from chronograph import *``. Its names are public like those of :mod:`chronograph` itself.

Example::

    import chronograph as cg
    from chronograph.typing import PathsStats, Policy

    def follow(paths: cg.Paths, target: cg.Snapshot, policy: Policy) -> tuple[cg.Paths, PathsStats]:
        moved = paths.with_policy(policy).at(target)
        return moved, moved.stats
"""

from chronograph._errors import Resolve, Settled
from chronograph._types import (
    ArrowStream,
    AttrInput,
    AttrValue,
    ColoringStrategy,
    ComponentsStats,
    CoreStats,
    DatalogStats,
    DatalogStep,
    DegreeKind,
    Direction,
    DominatorStats,
    FloatInput,
    FlowObjectiveKind,
    FlowStats,
    HistoryStats,
    LinearProgramBound,
    LinearProgramBranch,
    LinearProgramInfeasible,
    LinearProgramNode,
    LinearProgramStats,
    LocalIndexStats,
    Mode,
    MulticommodityStats,
    PageRankIndexStats,
    PathsStats,
    Policy,
    RelationKind,
    ShaclStats,
    SpanningForestStats,
    StandingSparqlStats,
    StandingStats,
    StrongStats,
    Times,
    TriangleStats,
    TspMethod,
)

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
    "Resolve",
    "Settled",
    "ShaclStats",
    "SpanningForestStats",
    "StandingSparqlStats",
    "StandingStats",
    "StrongStats",
    "Times",
    "TriangleStats",
    "TspMethod",
]
