"""The lab's pipeline: history, risk assessment, investment planning, and the report for the UI.

Every figure in the report comes from Chronograph indexes on real snapshots. The report is
deterministic for given parameters except for the timings (``meta.seconds``, ``meta.stages`` and
the ``*_us_*``/``*_seconds_*`` figures of ``engine``).
"""

from __future__ import annotations

import math
import statistics
import time
from collections import Counter, defaultdict
from dataclasses import dataclass
from typing import Any

import chronograph as cg

from .engine import PARTS, Analyzer, Kpi, Outcome, Telemetry
from .geography import OKINAWA_INSET, PREFECTURES
from .hazards import Event, Footprint, Hazards
from .network import SINK, SRC, LinkKey, Version, arcs, generate, hub, key, merge, prefecture
from .plans import PROJECTS, Project, Quarter, history, project_version

TRUNK_KINDS = ("road", "fixed", "sea")
HAZARD_KINDS = ("earthquake", "typhoon", "snow", "flood")
#: Upper bounds of the loss histogram (share of demand); bucket 0 holds the events without loss.
LOSS_BUCKETS = (0.005, 0.01, 0.02, 0.05, 0.1, 0.2, math.inf)
#: Columns of ``report["events"]["rows"]`` (lanes and sites are indexes into ``report["geo"]``).
EVENT_COLUMNS = (
    "id",
    "kind",
    "label",
    "severity",
    "footprint",
    "unserved",
    "isolated",
    "lead_mean",
    "within_day",
    "failed",
    "degraded",
    "outages",
    "isolated_points",
    "local_failed",
    "local_degraded",
    "unserved_after",
    "cached",
)

History = list[tuple[Quarter | None, Version, list[LinkKey]]]


@dataclass(frozen=True, eq=False)
class Candidate:
    """A project evaluated on its own: its branch of the current network, the lanes it touches,
    the KPIs of the intact network and its risk over the planning events."""

    project: Project
    version: Version
    touched: list[LinkKey]
    kpi: Kpi
    risk: dict[str, Any]
    #: Mean unserved demand over the planning events (unrounded; ``risk`` is rounded).
    expected_unserved: float


@dataclass(frozen=True)
class Params:
    """Parameters of a run. The quarterly assessments and the planner use the first
    ``quarter_events`` and ``plan_events`` events of the sample; both are capped at ``events``
    on construction, so the parameters (and the report) state the counts actually used. The
    event counts and ``check_every`` must be at least 1 (``ValueError``)."""

    seed: int = 7
    density: float = 1.0
    events: int = 2000
    quarter_events: int = 400
    plan_events: int = 400
    budget: int = 150
    check_every: int = 10
    top_events: int = 40

    def __post_init__(self) -> None:
        for name in POSITIVE:
            value = getattr(self, name)
            if value < 1:
                raise ValueError(f"{name} must be at least 1, got {value}")
        object.__setattr__(self, "quarter_events", min(self.quarter_events, self.events))
        object.__setattr__(self, "plan_events", min(self.plan_events, self.events))


#: The parameters that must be at least 1: every assessment needs an event, and the
#: recomputation interval divides the evaluation count.
POSITIVE = ("events", "quarter_events", "plan_events", "check_every")


def _percentile(values: list[int], q: float) -> float:
    ordered = sorted(values)
    if not ordered:
        return 0.0
    pos = (len(ordered) - 1) * q
    lo, hi = math.floor(pos), math.ceil(pos)
    return ordered[lo] + (ordered[hi] - ordered[lo]) * (pos - lo)


def summarize(outcomes: list[Outcome], demand: int) -> dict[str, Any]:
    """Risk figures over equally likely events."""
    losses = [o.kpi.unserved for o in outcomes]
    histogram = [0] * (len(LOSS_BUCKETS) + 1)
    for loss in losses:
        bucket = 0 if loss == 0 else 1 + next(i for i, top in enumerate(LOSS_BUCKETS) if loss / demand <= top)
        histogram[bucket] += 1
    return {
        "events": len(outcomes),
        "expected_unserved": round(statistics.fmean(losses), 2),
        "p95_unserved": round(_percentile(losses, 0.95), 1),
        "p99_unserved": round(_percentile(losses, 0.99), 1),
        "max_unserved": max(losses),
        "share_with_loss": round(sum(1 for x in losses if x > 0) / len(losses), 4),
        "expected_isolated": round(statistics.fmean(o.kpi.isolated for o in outcomes), 2),
        "mean_lead": round(statistics.fmean(o.kpi.lead_mean for o in outcomes), 1),
        "mean_within_day": round(statistics.fmean(o.kpi.within / o.kpi.demand for o in outcomes), 5),
        "histogram": histogram,
    }


def _footprint(fp: Footprint) -> list[Any]:
    out: list[Any] = [fp.shape, round(fp.lat, 3), round(fp.lon, 3), round(fp.radius_km, 1)]
    if fp.shape == "band":
        out += [round(fp.lat2, 3), round(fp.lon2, 3)]
    return out


def _changes(old: Version, new: Version) -> dict[str, Any]:
    """Lane-level change set between two versions: rows ``[kind, u, v, before, after]`` with kind
    ``add``/``remove``/``capacity``/``minutes`` for lanes, ``supply`` for ``SRC`` arcs and
    ``demand`` for ``SINK`` arcs (``None`` for absent)."""
    cap, tim = cg.diff(old.cap, new.cap), cg.diff(old.time, new.time)
    rows: dict[tuple[str, str, str], list[Any]] = {}

    def put(kind: str, u: str, v: str, before: int | None, after: int | None) -> None:
        if u == SRC:
            kind, (a, b) = "supply", (u, v)
        elif v == SINK:
            kind, (a, b) = "demand", (u, v)
        else:
            a, b = key(u, v)
        rows.setdefault((kind, a, b), [kind, a, b, before, after])

    for u, v, w in cap.added_edges:
        put("add", u, v, None, w)
    for u, v, w in cap.removed_edges:
        put("remove", u, v, w, None)
    for u, v, w0, w1 in cap.weight_changes:
        put("capacity", u, v, w0, w1)
    for u, v, w0, w1 in tim.weight_changes:
        if SRC not in (u, v):
            put("minutes", u, v, w0, w1)
    order = {"add": 0, "remove": 1, "capacity": 2, "minutes": 3, "supply": 4, "demand": 5}
    return {
        "added_sites": cap.added_nodes,
        "removed_sites": cap.removed_nodes,
        "rows": sorted(rows.values(), key=lambda r: (order[r[0]], r[1], r[2])),
    }


def _conflicts(exc: cg.MergeConflictError) -> list[dict[str, Any]]:
    """The conflicting lanes of a failed merge (both arcs of a lane collapse into one entry)."""
    seen: dict[tuple[str, str], dict[str, Any]] = {}
    for c in exc.conflicts:
        if c.edge is None:
            continue
        u, v = c.edge
        k = (u, v) if u == SRC or v == SINK else key(u, v)
        seen.setdefault(k, {"lane": list(k), "kind": c.kind, "base": c.base, "ours": c.ours, "theirs": c.theirs})
    return [seen[k] for k in sorted(seen)]


def _stats(mode: str, stats: dict[str, object], keys: tuple[str, ...]) -> dict[str, object]:
    out: dict[str, object] = {"mode": mode, "reason": stats.get("reason")}
    out.update({k: stats[k] for k in keys if k in stats})
    return out


class Lab:
    """Runs every stage and keeps what the report needs."""

    def __init__(self, params: Params) -> None:
        self.p = params
        self.started = time.perf_counter()
        self.net, self.counters = generate(params.seed, density=params.density)
        self.telemetry = Telemetry()
        self.prefecture = {s: prefecture(s) for s in self.net.registry.sites if s.startswith("pt:")}
        self.stage_seconds: dict[str, float] = {}

    def _stage(self, name: str, started: float) -> None:
        self.stage_seconds[name] = round(time.perf_counter() - started, 3)

    def run(self) -> dict[str, Any]:
        p, net, tel = self.p, self.net, self.telemetry
        t = time.perf_counter()
        quarters = history(net, self.counters)
        current = quarters[-1][1]
        projects = [(proj, *project_version(proj, current, net, self.counters)) for proj in PROJECTS]
        events = Hazards(net.registry).sample(p.events, p.seed * 1009 + 1)
        self._stage("generate network, history, projects and events", t)

        # Quarter by quarter: the indexes advance incrementally along the main line.
        t = time.perf_counter()
        analyzers: list[Analyzer] = [Analyzer(net.root, self.prefecture)]
        for _, version, _ in quarters[1:]:
            analyzers.append(analyzers[-1].advance(version, tel))
        quarter_reports = []
        for i, (quarter, version, touched) in enumerate(quarters):
            outcomes = self._assess(analyzers[i], events[: p.quarter_events])
            entry: dict[str, Any] = {
                "label": version.label if quarter is None else quarter.label,
                "note": "Generated network" if quarter is None else quarter.note,
                "version_id": version.cap.version_id,
                "time_version_id": version.time.version_id,
                "kpi": analyzers[i].kpi.as_dict(),
                "risk": summarize(outcomes, analyzers[i].kpi.demand),
                "touched": [list(k) for k in touched],
                "changes": _changes(quarters[i - 1][1], version) if i else None,
            }
            quarter_reports.append(entry)
        self._stage("quarterly risk assessments", t)

        # Main assessment of the current network with every event (digest cache, spot checks).
        t = time.perf_counter()
        now = analyzers[-1]
        cache: dict[tuple[str, str], Outcome] = {}
        main = self._assess(now, events, cache=cache, check=True)
        self._stage("main risk assessment", t)
        t = time.perf_counter()
        criticality, isolation = self._criticality(now, events, main)
        structure = self._structure(current)
        self._stage("criticality and structure", t)

        # Planning: standalone value of every project, then a greedy portfolio built by merges.
        t = time.perf_counter()
        plan_events = events[: p.plan_events]
        base_outcomes = self._assess(now, plan_events)
        base_eu = statistics.fmean(o.kpi.unserved for o in base_outcomes)
        candidates: list[Candidate] = []
        for proj, version, touched in projects:
            analyzer = now.advance(version, tel)
            outcomes = self._assess(analyzer, plan_events)
            risk = summarize(outcomes, now.kpi.demand)
            eu = statistics.fmean(o.kpi.unserved for o in outcomes)
            candidates.append(Candidate(proj, version, touched, analyzer.kpi, risk, eu))
        self._stage("standalone project evaluation", t)
        t = time.perf_counter()
        portfolio, steps, final_analyzer = self._portfolio(now, current, candidates, base_eu, plan_events)
        self._stage("portfolio (greedy with merges)", t)
        t = time.perf_counter()
        final = self._assess(final_analyzer, events, check=True)
        self._stage("portfolio assessment", t)

        reg = net.registry
        lane_keys = [k for k, link in sorted(reg.links.items()) if link.kind != "last"]
        lane_index = {k: i for i, k in enumerate(lane_keys)}
        site_index = {s: i for i, s in enumerate(reg.sites)}
        t = time.perf_counter()
        details = self._event_details(now, events, main, lane_index)
        self._stage("event details", t)

        main_risk = summarize(main, now.kpi.demand)
        return {
            "meta": {
                "chronograph": cg.__version__,
                "params": dict(p.__dict__),
                "seconds": round(time.perf_counter() - self.started, 2),
                "stages": self.stage_seconds,
                "trunk_scale": round(net.trunk_scale, 3),
            },
            "geo": self._geo(current, lane_keys, criticality, len(events)),
            "network": {
                "sites": current.time.node_count - 1,
                "lanes": current.time.edge_count - len(current.cap.neighbors(SRC)),
                "capacity_arcs": current.cap.edge_count,
                "time_edges": current.time.edge_count,
                "delivery_points": len(now.demand),
                "demand": now.kpi.demand,
                "version_id": current.cap.version_id,
                "time_version_id": current.time.version_id,
                "kpi": now.kpi.as_dict(),
            },
            "quarters": quarter_reports,
            "risk": {
                **main_risk,
                "isolation_by_pref": {k: round(v, 2) for k, v in sorted(isolation.items())},
                "structure": structure,
                "kinds": {k: n for k, n in Counter(e.kind for e in events).most_common()},
            },
            "events": {
                "columns": list(EVENT_COLUMNS),
                "rows": self._event_rows(events, main, final, current, lane_index, site_index),
                "details": details,
            },
            "plan": {
                "budget": p.budget,
                "plan_events": len(plan_events),
                "baseline": {"kpi": now.kpi.as_dict(), "risk": summarize(base_outcomes, now.kpi.demand)},
                "projects": [
                    {
                        "id": c.project.id,
                        "name": c.project.name,
                        "cost": c.project.cost,
                        "note": c.project.note,
                        "lanes": [list(k) for k in c.touched],
                        "version_id": c.version.cap.version_id,
                        "kpi": c.kpi.as_dict(),
                        "risk": c.risk,
                        "gain": round(base_eu - c.expected_unserved, 2),
                        "gain_per_billion_yen": round((base_eu - c.expected_unserved) / c.project.cost, 3),
                    }
                    for c in candidates
                ],
                "steps": steps,
                "portfolio": portfolio,
                "spent": sum(pr.cost for pr in PROJECTS if pr.id in portfolio),
                "final_version_id": final_analyzer.version.cap.version_id,
                "risk_before": main_risk,
                "risk_after": summarize(final, now.kpi.demand),
            },
            "engine": self._engine(),
        }

    # -- assessment ------------------------------------------------------------------------------

    def _assess(
        self,
        analyzer: Analyzer,
        events: list[Event],
        *,
        cache: dict[tuple[str, str], Outcome] | None = None,
        check: bool = False,
    ) -> list[Outcome]:
        out = []
        for i, e in enumerate(events):
            outcome, _, _ = analyzer.evaluate(
                e, self.counters, self.telemetry, check=check and i % self.p.check_every == 0, cache=cache
            )
            out.append(outcome)
        return out

    def _criticality(
        self, now: Analyzer, events: list[Event], outcomes: list[Outcome]
    ) -> tuple[dict[LinkKey, list[float]], dict[str, float]]:
        """Per lane: [events where it is in the minimum cut, expected capacity shortfall attributed
        to it (split evenly over the cut)]; per prefecture: expected isolated demand."""
        lanes: dict[LinkKey, list[float]] = defaultdict(lambda: [0.0, 0.0])
        isolation: dict[str, float] = defaultdict(float)
        for e, o in zip(events, outcomes, strict=True):
            for pref, d in o.isolated_by_pref.items():
                isolation[pref] += d / len(events)
            shortfall = o.kpi.unserved - o.kpi.isolated
            if shortfall <= 0:
                continue
            branch = Hazards.apply(e, now.version, self.counters)
            cut = {key(u, v) for u, v, _ in now.flow.at(branch.cap).cut_edges() if u != SRC and v != SINK}
            for k in cut:
                lanes[k][0] += 1
                lanes[k][1] += shortfall / len(cut) / len(events)
        return dict(lanes), dict(isolation)

    def _structure(self, current: Version) -> dict[str, Any]:
        """Single points of failure of the physical network: the (undirected) time layer without
        ``SRC`` on a throwaway branch, and dominators of the supply paths from ``SRC``."""
        g = current.time.branch()
        g.remove_nodes([SRC])
        physical = g.commit("physical view")
        self.counters.commits += 1
        points = cg.articulation_points(physical)
        bridges = cg.bridges(physical)
        cores = cg.core_numbers(physical)
        dominators = cg.dominator_tree(current.time, SRC)
        reg = self.net.registry
        return {
            "articulation_points": sorted(s for s in points if not s.startswith("pt:")),
            "articulation_points_total": len(points),
            "bridges": sorted([u, v] for u, v in (key(*b) for b in bridges) if reg.links[(u, v)].kind in TRUNK_KINDS),
            "bridges_total": len(bridges),
            "degeneracy": cores.degeneracy,
            "hub_cores": {s: cores.core_number(s) for s in reg.sites if s.startswith("hub:") and physical.has_node(s)},
            # Sites whose every supply path crosses a site other than their own hub.
            "dominated": {
                n: d
                for n, d in sorted(dominators.items())
                if not n.startswith("pt:") and d not in (SRC, hub(prefecture(n))) and not d.startswith("pt:")
            },
        }

    def _portfolio(
        self, now: Analyzer, current: Version, candidates: list[Candidate], base_eu: float, events: list[Event]
    ) -> tuple[list[str], list[dict[str, Any]], Analyzer]:
        """Greedy portfolio: each round merges every remaining project into the plan, evaluates
        the merged versions and keeps the best gain per yen. Every project starts as a candidate,
        including those without a gain on their own (a combination can need them). A project whose
        merge conflicts with the plan or that no longer fits the budget drops out; the rounds end
        when no remaining project lowers the expected unserved demand."""
        budget = self.p.budget
        chosen: list[str] = []
        steps: list[dict[str, Any]] = []
        plan, analyzer, eu = current, now, base_eu
        remaining = list(candidates)
        while remaining:
            best: tuple[float, Project, Version, Analyzer, float] | None = None
            evaluated: list[list[Any]] = []
            for c in list(remaining):
                proj = c.project
                try:
                    merged = merge(plan, c.version, f"portfolio + {proj.id}", self.counters)
                except cg.MergeConflictError as exc:
                    steps.append(
                        {
                            "project": proj.id,
                            "result": "conflict",
                            "round": len(chosen) + 1,
                            "conflicts": _conflicts(exc),
                        }
                    )
                    remaining.remove(c)
                    continue
                if proj.cost > budget:
                    steps.append(
                        {"project": proj.id, "result": "over budget", "round": len(chosen) + 1, "budget_left": budget}
                    )
                    remaining.remove(c)
                    continue
                trial = analyzer.advance(merged, self.telemetry)
                value = statistics.fmean(o.kpi.unserved for o in self._assess(trial, events))
                ratio = (eu - value) / proj.cost
                evaluated.append([proj.id, round(value, 2), round(ratio, 3)])
                if ratio > 0 and (best is None or ratio > best[0]):
                    best = (ratio, proj, merged, trial, value)
            if best is None:
                break
            ratio, proj, merged, trial, value = best
            steps.append(
                {
                    "project": proj.id,
                    "result": "merged",
                    "round": len(chosen) + 1,
                    "expected_unserved_before": round(eu, 2),
                    "expected_unserved_after": round(value, 2),
                    "gain_per_billion_yen": round(ratio, 3),
                    "version_id": merged.cap.version_id,
                    "time_version_id": merged.time.version_id,
                    "candidates": sorted(evaluated, key=lambda row: -row[2]),
                }
            )
            chosen.append(proj.id)
            budget -= proj.cost
            plan, analyzer, eu = merged, trial, value
            remaining = [c for c in remaining if c.project.id != proj.id]
        return chosen, steps, analyzer

    # -- report ---------------------------------------------------------------------------------

    def _geo(
        self, current: Version, lane_keys: list[LinkKey], criticality: dict[LinkKey, list[float]], events: int
    ) -> dict[str, Any]:
        reg = self.net.registry
        demand = current.demand()
        lanes = []
        for k in lane_keys:
            present = current.has_lane(*k)
            lanes.append(
                {
                    "u": k[0],
                    "v": k[1],
                    "kind": reg.links[k].kind,
                    "capacity": current.capacity(*k) if present else None,
                    "minutes": current.time.weight(*k) if present else None,
                    "critical": [int(c[0]), round(c[1], 3)] if (c := criticality.get(k)) else [0, 0.0],
                    "history": [[vid, a, b] for vid, a, b in current.cap.edge_history(*arcs(*k)[0])],
                }
            )
        return {
            "inset": list(OKINAWA_INSET),
            "prefectures": [
                {
                    "name": pr.name,
                    "lat": pr.lat,
                    "lon": pr.lon,
                    "demand": sum(d for s, d in demand.items() if prefecture(s) == pr.name),
                }
                for pr in PREFECTURES
            ],
            "site_columns": ["id", "kind", "pref", "lat", "lon", "demand", "present"],
            "sites": [
                [
                    s.id,
                    s.kind,
                    s.pref,
                    round(s.lat, 4),
                    round(s.lon, 4),
                    demand.get(s.id, 0),
                    int(current.cap.has_node(s.id)),
                ]
                for s in reg.sites.values()
            ],
            "lanes": lanes,
            "production": dict(current.cap.neighbors(SRC)),
            "criticality_events": events,
        }

    def _event_rows(
        self,
        events: list[Event],
        main: list[Outcome],
        final: list[Outcome],
        current: Version,
        lane_index: dict[LinkKey, int],
        site_index: dict[str, int],
    ) -> list[list[Any]]:
        """One compact row per event (see :data:`EVENT_COLUMNS`) so the UI can replay any event: the
        changes the event made to ``current`` (:meth:`Hazards.effect`, so a lane of a site that went
        down counts neither as failed nor as degraded)."""
        rows = []
        for e, o, f in zip(events, main, final, strict=True):
            effect = Hazards.effect(e, current)
            failed = [lane_index[k] for k in effect.failed if k in lane_index]
            degraded = [lane_index[a.lane] for a in effect.degraded if a.lane in lane_index]
            outages = [site_index[s] for s in effect.outages]
            local_failed = len(effect.failed) - len(failed)
            local_degraded = len(effect.degraded) - len(degraded)
            rows.append(
                [
                    e.id,
                    e.kind,
                    e.label,
                    round(e.severity, 2),
                    _footprint(e.footprint),
                    o.kpi.unserved,
                    o.kpi.isolated,
                    round(o.kpi.lead_mean, 1),
                    round(o.kpi.within / o.kpi.demand, 4),
                    failed,
                    degraded,
                    outages,
                    [site_index[x] for x in o.isolated_points],
                    local_failed,
                    local_degraded,
                    f.kpi.unserved,
                    int(o.cached),
                ]
            )
        return rows

    def _event_details(
        self, now: Analyzer, events: list[Event], outcomes: list[Outcome], lane_index: dict[LinkKey, int]
    ) -> dict[str, dict[str, Any]]:
        """The worst events (and the worst of each kind) replayed with their index statistics."""
        ranked = sorted(range(len(events)), key=lambda i: (-outcomes[i].kpi.unserved, i))
        picks = ranked[: self.p.top_events]
        for kind in HAZARD_KINDS:
            worst = next((i for i in ranked if events[i].kind == kind), None)
            if worst is not None and worst not in picks:
                picks.append(worst)
        out: dict[str, dict[str, Any]] = {}
        for i in picks:
            e = events[i]
            branch = Hazards.apply(e, now.version, self.counters)
            flow, paths, comps = now.flow.at(branch.cap), now.paths.at(branch.time), now.components.at(branch.time)
            changes = now.paths.diff(paths)
            cut = {key(u, v) for u, v, _ in flow.cut_edges() if u != SRC and v != SINK}
            slower = sum(
                1
                for n, (old, new) in changes.items()
                if n in now.demand and old is not None and new is not None and new > old
            )
            out[str(e.id)] = {
                "parent_version_id": now.version.cap.version_id,
                "version_id": branch.cap.version_id,
                "time_version_id": branch.time.version_id,
                "content_digest": branch.cap.content_digest()[:16],
                "bottlenecks": sorted(lane_index[k] for k in cut if k in lane_index),
                "bottleneck_local": sum(1 for k in cut if k not in lane_index),
                "changed_distances": len(changes),
                "slower_points": slower,
                "fragments": comps.component_count,
                "indexes": {
                    "max_flow": _stats(
                        flow.mode,
                        dict(flow.stats),
                        ("phases", "augmenting_paths", "repaired_pairs", "reused_cut", "scanned_edges"),
                    ),
                    "sssp": _stats(
                        paths.mode,
                        dict(paths.stats),
                        ("invalidated_labels", "changed_labels", "scanned_edges", "densified"),
                    ),
                    "connectivity": _stats(
                        comps.mode, dict(comps.stats), ("verified_removals", "unions", "scanned_edges")
                    ),
                },
            }
        return out

    def _engine(self) -> dict[str, Any]:
        tel = self.telemetry

        def us(values: list[int], q: float = 0.5) -> float:
            return round(_percentile(values, q) / 1000, 1)

        timings = tel.timings
        return {
            "snapshots": self.counters.commits,
            "merges": self.counters.merges,
            "conflicts": self.counters.conflicts,
            "evaluations": tel.evaluations,
            "cache_hits": tel.cache_hits,
            "checked": tel.checked,
            "checked_reused": tel.checked_reused,
            "apply_us_median": us(tel.apply_ns),
            "incremental_us_median": us(timings["incremental"]["total"]),
            "incremental_us_p95": us(timings["incremental"]["total"], 0.95),
            "paired_incremental_us_median": us(timings["paired"]["total"]),
            "fresh_us_median": us(timings["fresh"]["total"]),
            "paired_speedup": round(
                _percentile(timings["fresh"]["total"], 0.5) / _percentile(timings["paired"]["total"], 0.5), 2
            ),
            "incremental_seconds_total": round(sum(timings["incremental"]["total"]) / 1e9, 2),
            # Median microseconds per part: every incremental evaluation, then the checked ones
            # incrementally and from scratch.
            "parts_us_median": {
                part: {series: us(timings[series][part]) for series in ("incremental", "paired", "fresh")}
                for part in (*PARTS, "total")
            },
            "modes": {k: dict(v) for k, v in sorted(tel.modes.items())},
            "reasons": {k: dict(v.most_common(4)) for k, v in sorted(tel.reasons.items())},
            "reused_cut": tel.reused_cut,
            "changed_labels": tel.changed_labels,
        }


def run(params: Params | None = None) -> dict[str, Any]:
    """Runs the whole lab and returns the report (a JSON-serializable dict)."""
    return Lab(params or Params()).run()
