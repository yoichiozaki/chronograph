"""The lab's pipeline: history, risk assessment, investment planning, product families, and the
report for the UI.

Every figure in the report comes from Chronograph indexes and algorithms on real snapshots. Two
reports with the same parameters differ in their timings and, if one process made both, in their
version IDs; :func:`comparable` gives what they have in common.
"""

from __future__ import annotations

import itertools
import json
import math
import re
import statistics
import time
from collections import Counter, defaultdict
from collections.abc import Sequence
from dataclasses import dataclass
from fractions import Fraction
from typing import Any

import chronograph as cg

from . import replay, sampling
from .cuts import CutFinder
from .engine import PARTS, Analyzer, Kpi, Outcome, Telemetry
from .families import FamilyFlow, FamilyModel
from .families import lanes as family_lanes
from .geography import OKINAWA_INSET, PREFECTURES
from .hazards import MAGNITUDE_RATE, Event, Footprint, Hazards
from .network import SINK, SRC, Counters, LinkKey, Version, arcs, check_density, generate, hub, key, merge, prefecture
from .planning import Candidate, Plan, Planner, Stats, Trial, candidate
from .plans import PROJECTS, Project, Quarter, history, project_version
from .recovery import DAYS, SPANS

TRUNK_KINDS = ("road", "fixed", "sea")
HAZARD_KINDS = ("earthquake", "typhoon", "snow", "flood")
#: Upper bounds of the loss histogram (share of demand); bucket 0 holds the events without loss.
LOSS_BUCKETS = (0.005, 0.01, 0.02, 0.05, 0.1, 0.2, math.inf)
#: Return periods (years) of the reported annual loss levels.
RETURN_PERIODS = (2, 5, 10, 20, 50, 100, 200, 500)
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
    "lost",
    "lost_after",
    "short_days",
)

History = list[tuple[Quarter | None, Version, list[LinkKey]]]


@dataclass(frozen=True)
class Params:
    """Parameters of a run. The quarterly assessments use the first ``quarter_events`` events of
    the sample, capped at ``events`` on construction, so the parameters (and the report) state the
    count actually used. The planner and the annual figures use two independent stratified samples
    of ``plan_events`` events in proportion to the probabilities of the generator's strata, plus as
    many as needed to give every stratum at least ``plan_floor`` events. ``exact_limit`` caps the
    candidate evaluations of each branch-and-bound search. ``replay_years`` is the number of
    simulated years the replays pick theirs from, and ``replay_per_kind`` the number of events of
    each hazard replayed with their goods besides the ``top_events`` worst ones. ``budget`` is in
    billion yen; without one (0) nothing is built. ``density`` is a positive finite number, the
    others are integers: ``seed`` any, those in :data:`POSITIVE` at least 1, those in
    :data:`NON_NEGATIVE` at least 0. Everything else, a ``bool`` included, is a ``ValueError``: the
    command line takes the parameters of every report."""

    seed: int = 7
    density: float = 1.0
    events: int = 2000
    quarter_events: int = 400
    plan_events: int = 400
    plan_floor: int = 4
    budget: int = 150
    check_every: int = 10
    top_events: int = 40
    exact_limit: int = 3000
    replay_years: int = 10_000
    replay_per_kind: int = 15

    def __post_init__(self) -> None:
        for least, names in ((-math.inf, ("seed",)), (1, POSITIVE), (0, NON_NEGATIVE)):
            for name in names:
                value = getattr(self, name)
                if not isinstance(value, int) or isinstance(value, bool):
                    raise ValueError(f"{name} must be an integer, got {value!r}")
                if value < least:
                    raise ValueError(f"{name} must be at least {least}, got {value}")
        check_density(self.density)
        object.__setattr__(self, "quarter_events", min(self.quarter_events, self.events))


#: The parameters that must be at least 1: every assessment needs an event, and the
#: recomputation interval divides the evaluation count.
POSITIVE = ("events", "quarter_events", "plan_events", "check_every", "replay_years")
#: The parameters that may be 0: no stratum floor (strata may stay empty), no exact search, no
#: investment, only the worst event of each hazard in detail.
NON_NEGATIVE = ("plan_floor", "exact_limit", "budget", "top_events", "replay_per_kind")


#: The form of a report, with the sections and fields that the page reads (``FORMAT`` in
#: ``site/demo/resilience/report.js``). It is another one when they change.
REPORT_FORMAT = 2

#: A version ID: the number of its lineage, which counts the graphs that the process has created, and
#: that of the version in the lineage.
VERSION_ID = re.compile(r"\d+(:\d+)")


def comparable(report: dict[str, Any]) -> dict[str, Any]:
    """What every report with the parameters of ``report`` has, in the form of its JSON: all but the
    timings (``meta.seconds``, ``meta.stages``, ``replay.work.seconds``, the figures of ``engine`` and
    ``families.solver`` in microseconds and seconds, and the speed-up that ``engine`` derives from
    them), and the version IDs without the numbers of their lineages."""

    def walk(x: Any) -> Any:
        if isinstance(x, dict):
            return {k: walk(v) for k, v in x.items()}
        if isinstance(x, list):
            return [walk(v) for v in x]
        found = VERSION_ID.fullmatch(x) if isinstance(x, str) else None
        return found[1] if found else x

    out: dict[str, Any] = walk(json.loads(json.dumps(report)))
    del out["meta"]["seconds"], out["meta"]["stages"], out["replay"]["work"]["seconds"]
    for part in (out["engine"], out["families"]["solver"]):
        for name in [k for k in part if "_us_" in k or "seconds_" in k or k == "paired_speedup"]:
            del part[name]
    return out


def _percentile(values: Sequence[float], q: float) -> float:
    ordered = sorted(values)
    if not ordered:
        return 0.0
    pos = (len(ordered) - 1) * q
    lo, hi = math.floor(pos), math.ceil(pos)
    return ordered[lo] + (ordered[hi] - ordered[lo]) * (pos - lo)


def _num(x: float | Fraction) -> float:
    """An exact (or float) quantity for the report: an int when whole, else three decimals."""
    return int(x) if x == int(x) else round(float(x), 3)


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


def _error(sample: sampling.Sample, weights: list[float], values: list[float]) -> float | None:
    """The standard error of an estimate for the report, ``None`` where the sample does not tell it."""
    error = sampling.standard_error(sample, weights, values)
    return None if error is None else round(error, 1)


def annual_summary(sample: sampling.Sample, weights: list[float], plan: Plan) -> dict[str, Any]:
    """Annual figures of ``plan`` on a stratified sample with annual ``weights``: the expected
    annual loss (EAL, lost pallet-days per year) and its standard error (``None`` if a stratum has a
    single event), the events per year with a loss, the EAL by hazard kind and region and by
    checkpoint span, the exceedance curve (lost pallet-days of one event against the rate of events
    per year that lose at least as much, largest first, with every loss of the sample) and the losses of
    the standard return periods, which are those of the curve."""
    lost = [float(plan.lost(i)) for i in range(len(sample.events))]
    curve = sampling.exceedance(weights, lost)
    by_step = [0.0] * len(SPANS)
    for i, row in plan.losses.items():
        for k, u in enumerate(row):
            by_step[k] += weights[i] * u * SPANS[k]
    return {
        "eal": round(sampling.total(weights, lost), 1),
        "eal_se": _error(sample, weights, lost),
        "loss_events_per_year": round(math.fsum(w for w, x in zip(weights, lost, strict=True) if x > 0), 3),
        "by_area": {k: round(v, 1) for k, v in sampling.by_area(sample.events, sample.table, weights, lost).items()},
        "by_step": [round(x, 1) for x in by_step],
        "curve": [[int(x), r] for x, r in curve],
        "return_levels": {str(t): int(sampling.return_level(curve, t)) for t in RETURN_PERIODS},
    }


def _round_up(x: float, digits: int) -> float:
    scale = 10.0**digits
    return math.ceil(x * scale) / scale


def _footprint(fp: Footprint) -> list[Any]:
    out: list[Any] = [fp.shape, round(fp.lat, 3), round(fp.lon, 3), round(fp.radius_km, 1)]
    if fp.shape == "band":
        out += [round(fp.lat2, 3), round(fp.lon2, 3)]
    return out


def _changes(old: Version, new: Version) -> dict[str, Any]:
    """Lane-level change set between two versions: rows ``[kind, u, v, before, after]`` with kind
    ``add``/``remove``/``capacity``/``minutes`` for lanes, ``supply`` for ``SRC`` arcs and
    ``demand`` for ``SINK`` arcs (``None`` for absent). The rows of ``add`` and ``remove`` are about
    the capacity and end with the minutes, so that either version follows from the other one."""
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
    for kind, a, b in rows:
        if kind in ("add", "remove"):
            rows[kind, a, b].append((new if kind == "add" else old).time.weight(a, b))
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


def check_intact(network: Analyzer) -> Analyzer:
    """``network``, if it serves all demand while nothing is damaged (``AssertionError`` otherwise):
    whatever the report calls a loss is the loss of an event."""
    if network.kpi.unserved:
        raise AssertionError(f"{network.version.label}: undamaged, {network.kpi.unserved} pallets a day do not arrive")
    return network


def _stats(mode: str, stats: dict[str, object], keys: tuple[str, ...]) -> dict[str, object]:
    out: dict[str, object] = {"mode": mode, "reason": stats.get("reason")}
    out.update({k: stats[k] for k in keys if k in stats})
    return out


def dominant(candidates: Sequence[Candidate]) -> list[Candidate]:
    """The candidates no other candidate dominates: a candidate is dominated when another one adds
    at least as much capacity on each of its arcs, and more on one (the 4-lane widening next to the
    6-lane one); their union serves at least as much as any portfolio."""

    def covers(a: Candidate, b: Candidate) -> bool:
        mine = {(u, v): c for u, v, c in a.increments}
        theirs = {(u, v): c for u, v, c in b.increments}
        return set(theirs) <= set(mine) and all(mine[x] >= c for x, c in theirs.items()) and mine != theirs

    return [c for c in candidates if not any(covers(o, c) for o in candidates if o is not c)]


def union(pid: str, name: str, members: Sequence[Candidate], current: Version, counters: Counters) -> Candidate:
    """One candidate for several projects: their versions merged into ``current`` one by one
    (``MergeConflictError`` if two of them conflict) and their arcs together."""
    version = current
    for c in members:
        version = merge(version, c.version, f"{pid} + {c.project.id}", counters)
    touched = tuple(k for c in members for k in c.touched)
    cost = sum(c.project.cost for c in members)
    project = Project(pid, name, cost, ", ".join(c.project.id for c in members), lambda ws, net: [])
    return candidate(project, version, touched, current)


class Lab:
    """Runs every stage and keeps what the report needs."""

    def __init__(self, params: Params) -> None:
        self.p = params
        self.started = time.perf_counter()
        self.net, self.counters = generate(params.seed, density=params.density)
        self.telemetry = Telemetry()
        self.prefecture = {s: prefecture(s) for s in self.net.registry.sites if s.startswith("pt:")}
        self.stage_seconds: dict[str, float] = {}
        self.cut_stats: dict[str, Any] = {}
        self.finder: CutFinder | None = None

    def _stage(self, name: str, started: float) -> None:
        self.stage_seconds[name] = round(time.perf_counter() - started, 3)

    def run(self) -> dict[str, Any]:
        p, net, tel = self.p, self.net, self.telemetry
        reg = net.registry
        t = time.perf_counter()
        quarters = history(net, self.counters)
        current = quarters[-1][1]
        projects = [(proj, *project_version(proj, current, net, self.counters)) for proj in PROJECTS]
        hazards = Hazards(reg)
        events = hazards.sample(p.events, p.seed * 1009 + 1)
        self._stage("generate network, history, projects and events", t)

        # Quarter by quarter: the indexes advance incrementally along the main line.
        t = time.perf_counter()
        analyzers: list[Analyzer] = [check_intact(Analyzer(net.root, self.prefecture))]
        for _, version, _ in quarters[1:]:
            analyzers.append(check_intact(analyzers[-1].advance(version, tel)))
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

        # Main assessment of the current network with every event (digest cache, spot checks); the
        # day-0 branch and flow of every event with a loss start its recovery chain.
        t = time.perf_counter()
        now = analyzers[-1]
        cache: dict[tuple[str, str], Outcome] = {}
        main, starts = self._assess_main(now, events, cache)
        self._stage("main risk assessment", t)
        t = time.perf_counter()
        main_planner = self._planner(events, [1 / len(events)] * len(events), current, check=True)
        quiet = {i for i, o in enumerate(main) if o.kpi.unserved == 0}
        main_base = main_planner.base(current, now.flow, first=starts, skip=quiet)
        self._stage("recovery of the main events", t)
        t = time.perf_counter()
        criticality, isolation = self._criticality(now, events, main, starts)
        structure = self._structure(current)
        self._stage("criticality and structure", t)

        # Planning: a stratified sample weighted by the annual rates, every project on its own,
        # then the greedy, lazy greedy and exact portfolios (merges of project branches).
        t = time.perf_counter()
        table = sampling.strata()
        sampling.check_rates(table, sampling.RATES)
        counts = sampling.allocate(table, p.plan_events, p.plan_floor)
        plan_sample = sampling.stratified(hazards, table, counts, p.seed * 1009 + 2)
        weights = plan_sample.annual_weights()
        planner = self._planner(plan_sample.events, weights, current, check=True)
        base = planner.base(current, now.flow)
        self._stage("planning sample and its recovery", t)
        t = time.perf_counter()
        cands = [candidate(proj, version, touched, current) for proj, version, touched in projects]
        standalone = {c.project.id: planner.extend(base, c) for c in cands}
        project_kpis = {c.project.id: now.advance(c.version, tel).kpi for c in cands}
        self._stage("standalone project evaluation", t)
        t = time.perf_counter()
        plan, steps, (first_round, later_rounds) = planner.greedy(base, cands, p.budget)
        self._stage("portfolio: greedy with merges", t)
        t = time.perf_counter()
        lazy, lazy_trials = planner.lazy_greedy(base, cands, p.budget, standalone)
        self._stage("portfolio: lazy greedy", t)
        t = time.perf_counter()
        everything = union(
            "everything",
            "Every project (the larger of each pair of alternatives)",
            dominant(cands),
            current,
            self.counters,
        )
        strongest = planner.evaluate(base, everything, everything.version).plan
        assert strongest is not None
        exact = self._exact(planner, base, cands, standalone, strongest, plan)
        self._stage("portfolio: branch and bound", t)

        # The portfolio: annual figures on an independent stratified sample, then every main event.
        t = time.perf_counter()
        portfolio = union(
            "portfolio",
            "The greedy portfolio",
            [c for c in cands if c.project.id in plan.projects],
            current,
            self.counters,
        )
        validation = sampling.stratified(hazards, table, counts, p.seed * 1009 + 3)
        vweights = validation.annual_weights()
        checker = self._planner(validation.events, vweights, current, check=True)
        vbase = checker.base(current, now.flow)
        vafter = checker.evaluate(vbase, portfolio, portfolio.version).plan
        assert vafter is not None
        self._stage("annual figures (independent sample)", t)
        t = time.perf_counter()
        final_analyzer = check_intact(now.advance(plan.version, tel))
        final = self._assess(final_analyzer, events, check=True)
        main_after = main_planner.evaluate(main_base, portfolio, portfolio.version).plan
        assert main_after is not None
        self._stage("portfolio assessment", t)

        lane_keys = [k for k, link in sorted(reg.links.items()) if link.kind != "last"]
        lane_index = {k: i for i, k in enumerate(lane_keys)}
        site_index = {s: i for i, s in enumerate(reg.sites)}
        t = time.perf_counter()
        details = self._event_details(now, events, main, lane_index, starts)
        self._stage("event details", t)
        t = time.perf_counter()
        families = self._families(now, final_analyzer, events, main, final, lane_index, details)
        self._stage("product families (multicommodity flows)", t)
        t = time.perf_counter()
        # The planner's rounds again, one version each (merges of its own, outside the counters).
        rounds, spare = [current], Counters()
        by_id = {c.project.id: c for c in cands}
        for pid in plan.projects:
            rounds.append(merge(rounds[-1], by_id[pid].version, f"plan + {pid}", spare))
        if rounds[-1].cap.content_digest() != plan.version.cap.content_digest():
            raise AssertionError("the planner's rounds do not end with its plan")
        replays = replay.report(
            replay.Inputs(
                networks=(now, final_analyzer),
                events=events,
                outcomes=(main, final),
                plans=(main_base, main_after),
                sample=validation,
                weights=vweights,
                sample_plans=(vbase, vafter),
                quarters=[version for _, version, _ in quarters],
                rounds=rounds,
            ),
            reg,
            self.counters,
            replay.Places(lane_index, site_index, {pr.name: i for i, pr in enumerate(PREFECTURES)}),
            _footprint,
            years=p.replay_years,
            worst=p.top_events,
            per_kind=p.replay_per_kind,
            check_every=p.check_every,
            seed=p.seed * 1009 + 4,
        )
        self._stage("replays (years and events, with their goods)", t)

        main_risk = summarize(main, now.kpi.demand)
        lost_before = [main_base.lost(i) for i in range(len(events))]
        lost_after = [main_after.lost(i) for i in range(len(events))]
        return {
            "meta": {
                "format": REPORT_FORMAT,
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
                "expected_lost": round(statistics.fmean(lost_before), 1),
                "isolation_by_pref": {k: round(v, 2) for k, v in sorted(isolation.items())},
                "criticality": self.cut_stats,
                "structure": structure,
                "kinds": {k: n for k, n in Counter(e.kind for e in events).most_common()},
            },
            "events": {
                "columns": list(EVENT_COLUMNS),
                "rows": self._event_rows(events, main, final, current, lane_index, site_index, main_base, main_after),
                "details": details,
            },
            "annual": {
                "rates": sampling.rate_table(table, sampling.RATES),
                "b_value": {"sampler": round(MAGNITUDE_RATE / math.log(10), 3), "annual": 1.0},
                "days": list(DAYS),
                "sample": self._sample_info(validation, p.seed * 1009 + 3),
                "before": annual_summary(validation, vweights, vbase),
                "after": annual_summary(validation, vweights, vafter),
            },
            "plan": {
                "budget": p.budget,
                "sample": self._sample_info(plan_sample, p.seed * 1009 + 2),
                "baseline": {
                    "kpi": now.kpi.as_dict(),
                    "eal": round(base.value, 1),
                    "eal_se": _error(plan_sample, weights, self._lost(base, plan_sample)),
                    "expected_unserved": round(self._per_event_unserved(plan_sample, base), 2),
                },
                "projects": [
                    self._project_row(
                        c, standalone[c.project.id], project_kpis[c.project.id], base, planner, plan_sample, weights
                    )
                    for c in cands
                ],
                "steps": steps,
                "portfolio": list(plan.projects),
                "changes": [_changes(a, b) for a, b in itertools.pairwise(rounds)],  # of each of them, in this order
                "spent": plan.cost,
                "eal_after": round(plan.value, 1),
                "final_version_id": plan.version.cap.version_id,
                "greedy_trials": first_round + later_rounds,
                # Candidates evaluated alone, and those that each planner evaluated on plans with projects.
                "trials": {"standalone": len(cands), "greedy": later_rounds, "lazy": lazy_trials},
                "lazy": {
                    "portfolio": list(lazy.projects),
                    "spent": lazy.cost,
                    "eal": round(lazy.value, 1),
                    "trials": lazy_trials,
                    "same": set(lazy.projects) == set(plan.projects),
                },
                "exact": exact,
                "everything_eal": round(strongest.value, 1),
                "screening": self._screening(planner.stats),
                "risk_before": main_risk,
                "risk_after": summarize(final, now.kpi.demand),
                "lost_before": round(statistics.fmean(lost_before), 1),
                "lost_after": round(statistics.fmean(lost_after), 1),
            },
            "families": families,
            "replay": replays,
            "engine": self._engine([main_planner.stats, planner.stats, checker.stats]),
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

    def _assess_main(
        self, analyzer: Analyzer, events: list[Event], cache: dict[tuple[str, str], Outcome]
    ) -> tuple[list[Outcome], dict[int, tuple[Version, cg.MaxFlow]]]:
        """Every event with the digest cache and spot checks; also the day-0 branch and flow of
        every event with a loss (``None`` flow for outcomes reused from the cache)."""
        out: list[Outcome] = []
        starts: dict[int, tuple[Version, cg.MaxFlow]] = {}
        for i, e in enumerate(events):
            check = i % self.p.check_every == 0
            outcome, branch, flow = analyzer.evaluate(e, self.counters, self.telemetry, check=check, cache=cache)
            out.append(outcome)
            if outcome.kpi.unserved > 0 and flow is not None:
                starts[i] = (branch, flow)
        return out, starts

    def _planner(self, events: list[Event], weights: list[float], current: Version, check: bool = False) -> Planner:
        return Planner(
            events,
            weights,
            self.net.registry,
            self.counters,
            current,
            _conflicts,
            check_every=self.p.check_every if check else 0,
        )

    def _criticality(
        self,
        now: Analyzer,
        events: list[Event],
        outcomes: list[Outcome],
        starts: dict[int, tuple[Version, cg.MaxFlow]],
    ) -> tuple[dict[LinkKey, list[float]], dict[str, float]]:
        """Per lane: [events in which it lies in every minimum cut, expected capacity shortfall
        attributed to it]; per prefecture: expected cut-off demand. The capacity shortfall of an
        event (unserved demand that still has a route) is split evenly over the lanes in every
        minimum cut, the binding ones (:mod:`.cuts`); an event without such a lane keeps its
        shortfall unattributed."""
        lanes: dict[LinkKey, list[float]] = defaultdict(lambda: [0.0, 0.0])
        isolation: dict[str, float] = defaultdict(float)
        finder = self.finder = CutFinder(now.version, self.counters)
        stats = Counter[str]()
        unattributed = 0.0
        modes = Counter[str]()
        for i, (e, o) in enumerate(zip(events, outcomes, strict=True)):
            for pref, d in o.isolated_by_pref.items():
                isolation[pref] += d / len(events)
            shortfall = o.kpi.unserved - o.kpi.isolated
            if shortfall <= 0:
                continue
            branch, flow = starts.get(i) or self._day0(now, e)
            found, back = finder.cuts(Hazards.effect(e, now.version), branch.cap, flow)
            modes[back.mode] += 1
            binding = found.lanes(found.binding)
            stats["shortfall_events"] += 1
            stats["unique"] += found.unique
            stats["binding_events"] += bool(binding)
            if not binding:
                unattributed += shortfall / len(events)
            for k in binding:
                lanes[k][0] += 1
                lanes[k][1] += shortfall / len(binding) / len(events)
        self.cut_stats = {
            "rule": "lanes in every minimum cut (both the minimal and the maximal one)",
            "shortfall_events": stats["shortfall_events"],
            "unique": stats["unique"],
            "binding_events": stats["binding_events"],
            "unattributed": round(unattributed, 3),
            "reversed_modes": dict(modes),
        }
        return dict(lanes), dict(isolation)

    def _day0(self, now: Analyzer, e: Event) -> tuple[Version, cg.MaxFlow]:
        branch = Hazards.apply(e, now.version, self.counters)
        return branch, now.flow.at(branch.cap)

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

    def _exact(
        self,
        planner: Planner,
        base: Plan,
        cands: list[Candidate],
        standalone: dict[str, Trial],
        strongest: Plan,
        greedy: Plan,
    ) -> list[dict[str, Any]]:
        """Greedy and branch-and-bound portfolios for a quarter, half, three quarters and all of
        the budget (the last greedy is the planner's). A search that finished has ``proved`` its
        ``best`` portfolio the best one, and ``gap`` is the part of its savings that the greedy one
        misses. Otherwise ``best`` is the best portfolio seen, the greedy one if nothing was searched
        (``nodes`` is 0), and ``bound`` and ``gap`` are upper bounds."""

        def ratio(c: Candidate) -> float:
            trial = standalone[c.project.id]
            return (base.value - trial.plan.value) / c.project.cost if trial.plan is not None else 0.0

        order = sorted(cands, key=lambda c: (-ratio(c), c.project.id))
        rows = []
        parts = {max(1, round(self.p.budget * f)) for f in (0.25, 0.5, 0.75)}
        for budget in [*sorted(b for b in parts if b < self.p.budget), self.p.budget]:
            heuristic = greedy if budget == self.p.budget else planner.greedy(base, cands, budget)[0]
            if self.p.exact_limit:
                best, bound, nodes, proved = planner.best(base, order, budget, strongest, heuristic, self.p.exact_limit)
            else:
                best, bound, nodes, proved = heuristic, base.value - strongest.value, 0, False
            reached = base.value - heuristic.value
            gap = 1 - reached / bound if bound > 0 else 0.0
            # An upper bound that is rounded to the nearest number may not be one any more.
            rounded = round if proved else _round_up
            rows.append(
                {
                    "budget": budget,
                    "greedy": {
                        "portfolio": list(heuristic.projects),
                        "spent": heuristic.cost,
                        "eal": round(heuristic.value, 1),
                    },
                    "best": {"portfolio": list(best.projects), "spent": best.cost, "eal": round(best.value, 1)},
                    "bound": rounded(bound, 1),
                    "nodes": nodes,
                    "proved": proved,
                    "gap": rounded(gap, 4),
                }
            )
        return rows

    # -- report ---------------------------------------------------------------------------------

    def _sample_info(self, sample: sampling.Sample, seed: int) -> dict[str, Any]:
        covered = [s for k, s in sample.table.items() if sample.counts.get(k, 0) > 0]
        return {
            "events": len(sample.events),
            "strata": len(sample.table),
            "covered_strata": len(covered),
            "single_strata": sum(n == 1 for n in sample.counts.values()),
            "coverage": round(math.fsum(s.prob for s in covered), 6),
            "size": self.p.plan_events,
            "floor": self.p.plan_floor,
            "seed": seed,
            "events_per_year": round(math.fsum(sample.annual_weights()), 2),
            "by_kind": dict(Counter(e.kind for e in sample.events)),
        }

    @staticmethod
    def _lost(plan: Plan, sample: sampling.Sample) -> list[float]:
        return [float(plan.lost(i)) for i in range(len(sample.events))]

    def _per_event_unserved(self, sample: sampling.Sample, plan: Plan) -> float:
        """The stratified estimate of the expected unserved demand per event on the day of the
        event (the generator's distribution), comparable with the main sample's."""
        values = [float(plan.losses[i][0]) if i in plan.losses else 0.0 for i in range(len(sample.events))]
        return sampling.total(sample.weights(), values)

    def _project_row(
        self,
        c: Candidate,
        trial: Trial,
        kpi: Kpi,
        base: Plan,
        planner: Planner,
        sample: sampling.Sample,
        weights: list[float],
    ) -> dict[str, Any]:
        assert trial.plan is not None
        gains = planner.gains(base, trial.plan)
        gain = base.value - trial.plan.value
        return {
            "id": c.project.id,
            "name": c.project.name,
            "cost": c.project.cost,
            "note": c.project.note,
            "lanes": [list(k) for k in c.touched],
            "version_id": c.version.cap.version_id,
            "kpi": kpi.as_dict(),
            "gain": round(gain, 1),
            "gain_se": _error(sample, weights, gains),
            "gain_per_billion_yen": round(gain / c.project.cost, 3),
            "events_with_gain": sum(1 for g in gains if g > 0),
            "evaluated": trial.evaluated,
            "screened": trial.screened,
        }

    def _screening(self, stats: Stats) -> dict[str, Any]:
        return {
            "merges": stats.merges,
            "conflicts": stats.conflicts,
            "evaluated": stats.evaluated,
            "screened": stats.screened,
            "checked": stats.checked,
            "chain_steps": stats.chain_steps,
            "modes": dict(stats.modes),
        }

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
        before: Plan | None = None,
        after: Plan | None = None,
    ) -> list[list[Any]]:
        """One compact row per event (see :data:`EVENT_COLUMNS`) so the UI can replay any event: the
        changes the event made to ``current`` (:meth:`Hazards.effect`, so a lane of a site that went
        down counts neither as failed nor as degraded), and its lost pallet-days before and after
        the portfolio (``before`` and ``after``, 0 when not given)."""
        rows = []
        for i, (e, o, f) in enumerate(zip(events, main, final, strict=True)):
            effect = Hazards.effect(e, current)
            failed = [lane_index[k] for k in effect.failed if k in lane_index]
            degraded = [lane_index[a.lane] for a in effect.degraded if a.lane in lane_index]
            outages = [site_index[s] for s in effect.outages]
            local_failed = len(effect.failed) - len(failed)
            local_degraded = len(effect.degraded) - len(degraded)
            row = before.losses.get(i) if before is not None else None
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
                    before.lost(i) if before is not None else 0,
                    after.lost(i) if after is not None else 0,
                    sum(s for u, s in zip(row, SPANS, strict=True) if u > 0) if row else 0,
                ]
            )
        return rows

    def _picks(self, events: list[Event], outcomes: list[Outcome]) -> list[int]:
        """The reference events: the worst ones and the worst of each kind."""
        ranked = sorted(range(len(events)), key=lambda i: (-outcomes[i].kpi.unserved, i))
        picks = ranked[: self.p.top_events]
        for kind in HAZARD_KINDS:
            worst = next((i for i in ranked if events[i].kind == kind), None)
            if worst is not None and worst not in picks:
                picks.append(worst)
        return picks

    def _families(
        self,
        now: Analyzer,
        after: Analyzer,
        events: list[Event],
        main: list[Outcome],
        final: list[Outcome],
        lane_index: dict[LinkKey, int],
        details: dict[str, dict[str, Any]],
    ) -> dict[str, Any]:
        """The reference events and the intact network, without and with the portfolio, under the
        product-family model (:mod:`.families`) next to the single-commodity figures."""
        if after.demand != now.demand:
            raise AssertionError("the portfolio changed the demand; the families would not compare")
        model = FamilyModel(now.demand)
        total = model.total
        family_demand = model.family_demand()
        solves: list[FamilyFlow] = []
        priced_count: Counter[int] = Counter()
        priced_local = 0

        def run(version: Version) -> FamilyFlow:
            result = model.evaluate(version, self.counters)
            solves.append(result)
            return result

        def short(result: FamilyFlow) -> dict[str, float]:
            return {k: _num(family_demand[k] - v) for k, v in result.per_family.items()}

        def median(counter: str) -> float:
            """Over all solves; it can lie halfway between two counts."""
            return _num(statistics.median(s.stats[counter] for s in solves))

        intact, intact_after = run(now.version), run(after.version)
        rows = []
        for i in self._picks(events, main):
            e = events[i]
            before = run(Hazards.apply(e, now.version, self.counters))
            later = run(Hazards.apply(e, after.version, self.counters))
            single, single_after = main[i].kpi.unserved, final[i].kpi.unserved
            multi, multi_after = total - before.delivered, total - later.delivered
            # Merging the families gives a single-commodity flow, so the families never serve more.
            if multi < single or multi_after < single_after:
                raise AssertionError(f"event {e.id}: the families delivered more than one commodity")
            priced = family_lanes(before.priced)
            indexed = sorted(lane_index[k] for k in priced if k in lane_index)
            priced_local += len(priced) - len(indexed)
            priced_count.update(indexed)
            rows.append(
                {
                    "id": e.id,
                    "single": single,
                    "multi": _num(multi),
                    "families": short(before),
                    "single_after": single_after,
                    "multi_after": _num(multi_after),
                    "families_after": short(later),
                    "priced": indexed,
                    "bottlenecks": details[str(e.id)]["bottlenecks"],
                }
            )
        gaps = [r["multi"] - r["single"] for r in rows]
        gaps_after = [r["multi_after"] - r["single_after"] for r in rows]
        seconds = sorted(s.seconds for s in solves)
        return {
            **model.describe(now.version),
            "total_demand": total,
            "intact": {
                "multi": _num(total - intact.delivered),
                "families": short(intact),
                "multi_after": _num(total - intact_after.delivered),
                "families_after": short(intact_after),
            },
            "events": rows,
            "summary": {
                "events": len(rows),
                "mean_single": _num(statistics.fmean(r["single"] for r in rows)) if rows else 0.0,
                "mean_multi": _num(statistics.fmean(r["multi"] for r in rows)) if rows else 0.0,
                "mean_single_after": _num(statistics.fmean(r["single_after"] for r in rows)) if rows else 0.0,
                "mean_multi_after": _num(statistics.fmean(r["multi_after"] for r in rows)) if rows else 0.0,
                "worse": sum(1 for g in gaps if g > 0),
                "worse_after": sum(1 for g in gaps_after if g > 0),
                "max_gap": _num(max(gaps, default=0.0)),
                "max_gap_after": _num(max(gaps_after, default=0.0)),
            },
            "lanes": [[lane, count] for lane, count in sorted(priced_count.items(), key=lambda x: (-x[1], x[0]))],
            "priced_local": priced_local,
            "solver": {
                "solves": len(solves),
                "seconds_total": round(sum(seconds), 2),
                "seconds_median": round(_percentile(seconds, 0.5), 3) if seconds else 0.0,
                "seconds_max": round(seconds[-1], 3) if seconds else 0.0,
                "commodities": len(model.commodities(now.version.cap)),
                "columns_median": median("columns"),
                "rows_median": median("rows"),
                "rounds_median": median("rounds"),
                "float_pivots": sum(s.stats["float_pivots"] for s in solves),
                "exact_pivots": sum(s.stats["exact_pivots"] for s in solves),
                "float_basis_exact": sum(1 for s in solves if s.stats["exact_pivots"] == 0),
            },
        }

    def _event_details(
        self,
        now: Analyzer,
        events: list[Event],
        outcomes: list[Outcome],
        lane_index: dict[LinkKey, int],
        starts: dict[int, tuple[Version, cg.MaxFlow]] | None = None,
    ) -> dict[str, dict[str, Any]]:
        """The worst events (and the worst of each kind) replayed with their index statistics, the
        extreme minimum cuts and their recovery."""
        picks = self._picks(events, outcomes)
        finder = self.finder or CutFinder(now.version, self.counters)
        out: dict[str, dict[str, Any]] = {}
        for i in picks:
            e = events[i]
            branch = Hazards.apply(e, now.version, self.counters)
            flow, paths, comps = now.flow.at(branch.cap), now.paths.at(branch.time), now.components.at(branch.time)
            changes = now.paths.diff(paths)
            found, _ = finder.cuts(Hazards.effect(e, now.version), branch.cap, flow)
            binding = found.lanes(found.binding)
            extra = found.lanes(found.minimal | found.maximal) - binding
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
                "bottlenecks": sorted(lane_index[k] for k in binding if k in lane_index),
                "bottleneck_local": sum(1 for k in binding if k not in lane_index),
                "cut_unique": found.unique,
                "other_cut_lanes": sorted(lane_index[k] for k in extra if k in lane_index),
                "changed_distances": len(changes),
                "slower_points": slower,
                "fragments": comps.component_count,
                "recovery": now.timeline(e, self.net.registry, self.counters, self.telemetry),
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

    def _engine(self, planners: list[Stats]) -> dict[str, Any]:
        tel = self.telemetry

        def us(values: list[int], q: float = 0.5) -> float:
            return round(_percentile(values, q) / 1000, 1)

        timings = tel.timings
        chain_modes: Counter[str] = Counter()
        for s in planners:
            chain_modes.update(s.modes)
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
            "fragments": {"derived": tel.derived, "labelled": tel.labelled},
            "recovery": {
                "chain_steps": sum(s.chain_steps for s in planners),
                "candidate_states": sum(s.evaluated for s in planners),
                "screened": sum(s.screened for s in planners),
                "checked": sum(s.checked for s in planners),
                "modes": dict(chain_modes),
            },
        }


def run(params: Params | None = None) -> dict[str, Any]:
    """Runs the whole lab and returns the report (a JSON-serializable dict)."""
    return Lab(params or Params()).run()
