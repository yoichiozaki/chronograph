"""Stable minimum cuts: the lanes that lie in every minimum cut of an event's capacity layer.

A maximum flow can have many minimum cuts. They form a lattice between the *minimal* one, whose
source side is the set of nodes the source reaches in the residual graph (``MaxFlow.source_side()``)
and the *maximal* one, whose sink side is the set of nodes that reach the sink in the residual
graph. Both are unique, whichever maximum flow was found. The maximal cut of a network is the
minimal cut of the reversed network (every arc turned around) from the sink to the source, so a
second ``max_flow`` index on a reversed copy of the capacity layer finds it.

An arc lies in every minimum cut exactly when it lies in both extremes (every minimum cut's source
side lies between theirs). Those arcs are the *binding* ones: one more pallet per day on any of them
delivers one more pallet per day (every minimum cut grows), while more capacity anywhere else leaves
some minimum cut, and so the flow, unchanged. When both extremes are the same cut the minimum cut is
unique.
"""

from __future__ import annotations

from dataclasses import dataclass

import chronograph as cg

from .hazards import Effect
from .network import SINK, SRC, Counters, LinkKey, Version, arcs, key


def reversed_layer(cap: cg.Snapshot, counters: Counters) -> cg.Snapshot:
    """A snapshot with the nodes of ``cap`` and every arc turned around (same capacities)."""
    g = cg.Graph(directed=True)
    g.add_nodes(cap.nodes())
    g.add_edges([(v, u, w) for u, v, w in cap.edges()])
    counters.commits += 1
    return g.commit("reversed capacity layer")


@dataclass(frozen=True)
class Cuts:
    """The extreme minimum cuts of one state: their arcs ``(u, v)`` (source side to sink side, in
    the direction of the capacity layer), whether they coincide, and the lanes in every minimum
    cut."""

    minimal: frozenset[tuple[str, str]]
    maximal: frozenset[tuple[str, str]]
    unique: bool

    @property
    def binding(self) -> frozenset[tuple[str, str]]:
        """Arcs in every minimum cut."""
        return self.minimal & self.maximal

    def lanes(self, arcs_: frozenset[tuple[str, str]]) -> set[LinkKey]:
        """The lanes of ``arcs_`` (the arcs from ``SRC`` and into ``SINK`` are not lanes)."""
        return {key(u, v) for u, v in arcs_ if u != SRC and v != SINK}


class CutFinder:
    """Both extreme minimum cuts of event states of one version: the minimal one from the state's
    flow index, the maximal one from a flow index on the reversed layer, moved to the reversed
    state with ``at()``."""

    def __init__(self, version: Version, counters: Counters) -> None:
        self.version = version
        self.counters = counters
        self.reversed = reversed_layer(version.cap, counters)
        self.flow = cg.max_flow(self.reversed, SINK, SRC, policy="dynamic")

    def reverse(self, effect: Effect, state: cg.Snapshot) -> cg.Snapshot:
        """The reversed layer with ``effect``: the same sites removed, the arcs of failed lanes
        removed and the degraded arcs at the capacities of ``state`` (the forward state)."""
        g = self.reversed.branch()
        g.remove_nodes([s for s in effect.outages if g.has_node(s)])
        g.remove_edges([(b, a) for k in effect.failed for a, b in arcs(*k)])
        g.set_weights([(b, a, state.weight(a, b)) for d in effect.degraded for a, b in arcs(*d.lane)])
        self.counters.commits += 1
        return g.commit("reversed state")

    def cuts(self, effect: Effect, state: cg.Snapshot, flow: cg.MaxFlow) -> tuple[Cuts, cg.MaxFlow]:
        """The extreme minimum cuts of ``state`` (the capacity layer of ``self.version`` with
        ``effect``), given its flow index ``flow``; also returns the reversed index."""
        back = self.flow.at(self.reverse(effect, state))
        minimal = frozenset((u, v) for u, v, _ in flow.cut_edges())
        maximal = frozenset((v, u) for u, v, _ in back.cut_edges())
        unique = len(flow.source_side()) + len(back.source_side()) == state.node_count
        return Cuts(minimal, maximal, unique), back
