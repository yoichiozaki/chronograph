"""Evaluation engine: incremental indexes per plan and Monte Carlo assessment of events.

An :class:`Analyzer` holds three persistent indexes for one version of the network — the maximum
``SRC``–``SINK`` flow of the capacity layer, shortest paths from ``SRC`` and connected components
of the time layer, all with the dynamic update policy — and the version's full KPIs. Evaluating an
event moves the flow and path indexes to the event's branch with ``at()``: insertions, removals,
capacity decreases and slower lanes are repaired incrementally (or rebuilt with a recorded reason
when that would cost more). Lead-time KPIs are updated from ``Paths.diff``, which reports only the
distances that changed, so an evaluation never scans every delivery point.

The number of fragments after an event is derived from the same diff rather than from the
connectivity index: every node still reachable from ``SRC`` is in its fragment, so the other
fragments are the components of the nodes the event cut off, and labelling them costs time in
proportion to the part cut off. The connectivity index would rebuild whenever a removal disconnects
a component (its documented behaviour); it still follows the main line and the plans, and every
checked evaluation compares the derived count with a fresh one.

A sample of evaluations is recomputed from scratch on the same snapshots; any difference aborts
the run, and both timings are kept for the report.
"""

from __future__ import annotations

import re
import time
from collections import Counter, defaultdict
from dataclasses import dataclass, field

import chronograph as cg

from .hazards import Event, Hazards
from .network import SINK, SRC, Counters, Registry, Version
from .recovery import DAYS, chain, schedule

DAY = 1440  # minutes


@dataclass(frozen=True)
class Kpi:
    """Key figures of one version (demand in pallets per day, times in minutes)."""

    demand: int
    served: int
    isolated: int
    lead_sum: int
    reachable: int
    within: int
    fragments: int

    @property
    def unserved(self) -> int:
        return self.demand - self.served

    @property
    def lead_mean(self) -> float:
        return self.lead_sum / self.reachable if self.reachable else 0.0

    def as_dict(self) -> dict[str, float | int]:
        return {
            "demand": self.demand,
            "served": self.served,
            "unserved": self.unserved,
            "isolated": self.isolated,
            "lead_mean": round(self.lead_mean, 1),
            "within_day": round(self.within / self.demand, 5) if self.demand else 0.0,
            "fragments": self.fragments,
        }


@dataclass(frozen=True)
class Outcome:
    """Result of one event on one plan."""

    event: int
    kpi: Kpi
    cached: bool
    #: Prefecture → demand of its delivery points cut off from every plant.
    isolated_by_pref: dict[str, int]
    #: The delivery points cut off from every plant (sorted).
    isolated_points: tuple[str, ...] = ()


#: Parts of an evaluation timed separately: the flow and path indexes, the fragment count (derived
#: from ``Paths.diff``; a fresh connectivity index when computed from scratch) and the KPI update
#: (``Paths.diff`` and the delta bookkeeping; a full scan of every delivery point from scratch).
PARTS = ("max_flow", "sssp", "connectivity", "kpi")


def _series() -> dict[str, list[int]]:
    return {p: [] for p in (*PARTS, "total")}


@dataclass
class Telemetry:
    """Measured work of the engine (nanoseconds and counts).

    ``timings`` holds three series per part: ``incremental`` (every evaluation that moved the
    indexes), ``paired`` (the incremental time of the evaluations that were also recomputed) and
    ``fresh`` (the from-scratch time of those same evaluations), so the paired series compare like
    with like. ``checked`` counts those recomputed evaluations, ``checked_reused`` the recomputed
    ones that reused a cached outcome (which have no incremental time). ``derived`` counts the
    evaluations whose fragments were derived from ``Paths.diff`` and ``labelled`` the cut-off nodes
    they labelled."""

    evaluations: int = 0
    cache_hits: int = 0
    checked: int = 0
    checked_reused: int = 0
    apply_ns: list[int] = field(default_factory=list)
    timings: dict[str, dict[str, list[int]]] = field(
        default_factory=lambda: {"incremental": _series(), "paired": _series(), "fresh": _series()}
    )
    modes: dict[str, Counter[str]] = field(default_factory=lambda: defaultdict(Counter))
    reasons: dict[str, Counter[str]] = field(default_factory=lambda: defaultdict(Counter))
    reused_cut: int = 0
    changed_labels: int = 0
    derived: int = 0
    labelled: int = 0

    def record(self, name: str, mode: str, stats: dict[str, object]) -> None:
        self.modes[name][mode] += 1
        reason = stats.get("reason")
        if isinstance(reason, str):
            self.reasons[name][re.sub(r'"[^"]*"', "…", re.sub(r"\d+", "N", reason))] += 1

    def time(self, series: str, parts: dict[str, int]) -> None:
        target = self.timings[series]
        for part, ns in parts.items():
            target[part].append(ns)
        target["total"].append(sum(parts.values()))


class Analyzer:
    """Indexes and KPIs of one version; evaluates events on branches of it."""

    def __init__(
        self,
        version: Version,
        prefecture: dict[str, str],
        flow: cg.MaxFlow | None = None,
        paths: cg.Paths | None = None,
        components: cg.Components | None = None,
    ) -> None:
        self.version = version
        self.prefecture = prefecture
        self.flow = flow if flow is not None else cg.max_flow(version.cap, SRC, SINK, policy="dynamic")
        self.paths = paths if paths is not None else cg.sssp(version.time, SRC, policy="dynamic")
        self.components = components if components is not None else cg.connectivity(version.time, policy="dynamic")
        self.demand = version.demand()
        self.kpi = full_kpi(self.flow, self.paths, self.components, self.demand)
        #: Nodes of this version that no plant reaches (none in the lab's networks).
        reached = self.paths.distances()
        self.unreachable = frozenset(n for n in version.time.nodes() if n not in reached)

    def advance(self, version: Version, telemetry: Telemetry | None = None) -> Analyzer:
        """The analyzer of a descendant version (indexes moved with ``at()``)."""
        flow, paths, components = (
            self.flow.at(version.cap),
            self.paths.at(version.time),
            self.components.at(version.time),
        )
        if telemetry is not None:
            for name, index in (("max_flow", flow), ("sssp", paths), ("connectivity", components)):
                telemetry.record(name, index.mode, dict(index.stats))
        return Analyzer(version, self.prefecture, flow, paths, components)

    def evaluate(
        self,
        event: Event,
        counters: Counters,
        telemetry: Telemetry,
        *,
        check: bool = False,
        cache: dict[tuple[str, str], Outcome] | None = None,
    ) -> tuple[Outcome, Version, cg.MaxFlow | None]:
        """The outcome of ``event`` on this version. With ``cache``, a branch whose content digest
        matches an earlier one reuses its outcome; with ``check``, the result (computed or reused)
        is compared with a recomputation from scratch (``AssertionError`` on any difference)."""
        clock = time.perf_counter_ns
        t0 = clock()
        branch = Hazards.apply(event, self.version, counters)
        telemetry.apply_ns.append(clock() - t0)
        telemetry.evaluations += 1
        digest = (branch.cap.content_digest(), branch.time.content_digest()) if cache is not None else None
        if cache is not None and digest in cache:
            telemetry.cache_hits += 1
            hit = cache[digest]
            if check:
                self._check(event, branch, hit.kpi, hit.isolated_points)
                telemetry.checked_reused += 1
            return Outcome(event.id, hit.kpi, True, hit.isolated_by_pref, hit.isolated_points), branch, None
        t1 = clock()
        flow = self.flow.at(branch.cap)
        t2 = clock()
        paths = self.paths.at(branch.time)
        t3 = clock()
        changes = self.paths.diff(paths)
        kpi, isolated, points, cut_off = self._apply_changes(flow.value, changes, branch)
        t4 = clock()
        fragments = self._fragments(branch, cut_off)
        kpi = Kpi(kpi.demand, kpi.served, kpi.isolated, kpi.lead_sum, kpi.reachable, kpi.within, fragments)
        t5 = clock()
        parts = {"max_flow": t2 - t1, "sssp": t3 - t2, "connectivity": t5 - t4, "kpi": t4 - t3}
        telemetry.time("incremental", parts)
        telemetry.record("max_flow", flow.mode, dict(flow.stats))
        telemetry.record("sssp", paths.mode, dict(paths.stats))
        telemetry.reused_cut += bool(flow.stats["reused_cut"])
        telemetry.changed_labels += int(paths.stats["changed_labels"])
        telemetry.derived += 1
        telemetry.labelled += len(cut_off)
        if check:
            telemetry.time("fresh", self._check(event, branch, kpi, points))
            telemetry.time("paired", parts)
            telemetry.checked += 1
        outcome = Outcome(event.id, kpi, False, isolated, points)
        if cache is not None and digest is not None:
            cache[digest] = outcome
        return outcome, branch, flow

    def _fragments(self, branch: Version, cut_off: set[str]) -> int:
        """Connected components of ``branch``'s time layer: the one of ``SRC`` (every node a plant
        still reaches) plus the components of the nodes cut off, labelled within that set."""
        if not cut_off:
            return 1
        seen: set[str] = set()
        count = 0
        for start in sorted(cut_off):
            if start in seen:
                continue
            count += 1
            seen.add(start)
            stack = [start]
            while stack:
                node = stack.pop()
                for other, _ in branch.time.neighbors(node):
                    if other in cut_off and other not in seen:
                        seen.add(other)
                        stack.append(other)
        return 1 + count

    def _check(self, event: Event, branch: Version, kpi: Kpi, points: tuple[str, ...]) -> dict[str, int]:
        """Recomputes the KPIs and the cut-off delivery points of ``branch`` from scratch and
        compares them with ``kpi`` and ``points`` (``AssertionError`` on any difference); returns
        the time of each part."""
        clock = time.perf_counter_ns
        f0 = clock()
        fresh_flow = cg.max_flow(branch.cap, SRC, SINK)
        f1 = clock()
        fresh_paths = cg.sssp(branch.time, SRC)
        f2 = clock()
        fresh_components = cg.connectivity(branch.time)
        f3 = clock()
        fresh = full_kpi(fresh_flow, fresh_paths, fresh_components, self.demand)
        f4 = clock()
        if fresh != kpi:
            raise AssertionError(f"event {event.id}: incremental {kpi} != fresh {fresh}")
        reached = fresh_paths.distances()
        if tuple(sorted(n for n in self.demand if n not in reached)) != points:
            raise AssertionError(f"event {event.id}: isolated points differ from a fresh computation")
        return {"max_flow": f1 - f0, "sssp": f2 - f1, "connectivity": f3 - f2, "kpi": f4 - f3}

    def _apply_changes(
        self, served: int, changes: dict[str, tuple[int | None, int | None]], branch: Version
    ) -> tuple[Kpi, dict[str, int], tuple[str, ...], set[str]]:
        """The KPIs of ``branch`` from the distances that changed (the fragment count is left at
        this version's), the cut-off demand by prefecture, the cut-off delivery points and every
        node of ``branch`` no plant reaches."""
        base = self.kpi
        lead_sum, reachable, within = base.lead_sum, base.reachable, base.within
        isolated: dict[str, int] = defaultdict(int)
        points: list[str] = []
        cut_off = {n for n in self.unreachable if branch.time.has_node(n)}
        for node, (old, new) in changes.items():
            if new is None and branch.time.has_node(node):
                cut_off.add(node)
            d = self.demand.get(node)
            if d is None:
                continue
            if old is not None:
                lead_sum -= d * old
                reachable -= d
                within -= d if old <= DAY else 0
            if new is not None:
                lead_sum += d * new
                reachable += d
                within += d if new <= DAY else 0
            else:
                isolated[self.prefecture[node]] += d
                points.append(node)
        kpi = Kpi(base.demand, served, base.demand - reachable, lead_sum, reachable, within, base.fragments)
        return kpi, dict(isolated), tuple(sorted(points)), cut_off

    def timeline(
        self, event: Event, registry: Registry, counters: Counters, telemetry: Telemetry | None = None
    ) -> list[list[int]]:
        """The event's recovery on this version: ``[day, unserved, cut off]`` at the day of the
        event and at every later checkpoint where something is repaired, with the flow and path
        indexes moved along the chain of branches (:func:`.recovery.chain`)."""
        plan = schedule(event, Hazards.effect(event, self.version), registry)
        flow, paths = self.flow, self.paths
        rows = []
        for k, state in chain(event, plan, self.version, counters):
            flow, paths = flow.at(state.cap), paths.at(state.time)
            if telemetry is not None:
                telemetry.record("max_flow", flow.mode, dict(flow.stats))
                telemetry.record("sssp", paths.mode, dict(paths.stats))
            kpi, _, _, _ = self._apply_changes(flow.value, self.paths.diff(paths), state)
            rows.append([DAYS[k], kpi.unserved, kpi.isolated])
        return rows


def full_kpi(flow: cg.MaxFlow, paths: cg.Paths, components: cg.Components, demand: dict[str, int]) -> Kpi:
    """KPIs computed from complete index contents (every delivery point is read)."""
    distances = paths.distances()
    total = sum(demand.values())
    lead_sum = reachable = within = 0
    for node, d in demand.items():
        dist = distances.get(node)
        if dist is not None:
            lead_sum += d * dist
            reachable += d
            within += d if dist <= DAY else 0
    return Kpi(total, flow.value, total - reachable, lead_sum, reachable, within, components.component_count)
