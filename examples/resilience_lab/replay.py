"""Replays: the network day by day through simulated years, and through single events.

**Years.** A simulated year is a compound Poisson draw from the stratified sample of the annual
figures: event ``i`` of the sample arrives at its annual weight (events per year, see
:mod:`.sampling`), so the average loss of the simulated years estimates the expected annual loss
of the same sample. :func:`simulate` adds up the losses of thousands of years, :func:`percentile`
picks years to show by the percentile of their loss (not by hand), and :func:`dated` gives the
events of a picked year their days with the illustrative :data:`SEASON` of each hazard.

**Days.** :func:`follow` replays dated events on one network. Damage overlaps: on a given day the
network is the intact version minus whatever any event so far broke and nobody has repaired yet
(:func:`combined`). Every day on which that changes is a commit on one chain of versions with the
day as its timestamp, so the network of any day is ``as_of(day)``, and the flow and path indexes
follow the chain with ``at()``.

**Goods.** :func:`route` turns a version into something to look at: a maximum flow by the quickest
routes, solved as a minimum-cost flow over the transit minutes. A maximum flow is not unique, and
the incremental index only vouches for its value; this one is computed from scratch for every
state, and its undelivered demand must equal the index's (``AssertionError`` otherwise), which
checks the index against a different algorithm. When goods run short, the quickest deliveries are
served first: the shortfall appears at the customers that take longest to reach.
"""

from __future__ import annotations

import math
import os
import random
import statistics
import time
from collections import defaultdict
from collections.abc import Callable, Iterable, Mapping, Sequence
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from functools import partial
from itertools import accumulate, pairwise
from typing import Any

import chronograph as cg
from chronograph import algorithms as alg

from .engine import Analyzer, Outcome
from .hazards import Action, Effect, Event, Footprint, Hazards, apply_effect
from .network import SINK, SRC, Counters, LinkKey, Registry, Version, key, prefecture
from .planning import Plan
from .recovery import DAYS, Schedule, schedule
from .sampling import Sample

#: Days of the replays' calendar year and of its months.
MONTH_DAYS = (31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31)
YEAR = sum(MONTH_DAYS)
#: Illustrative season of each hazard: relative frequency of its events per month, January first.
#: Earthquakes have none (every day is as likely). The annual rates of :mod:`.sampling` say how
#: many events a year has; this only says when they come.
SEASON: dict[str, tuple[float, ...]] = {
    "earthquake": tuple(float(d) for d in MONTH_DAYS),
    "typhoon": (0, 0, 0, 0, 0.3, 0.8, 2.0, 3.3, 3.3, 1.7, 0.4, 0),
    "snow": (5.0, 5.0, 2.5, 0.3, 0, 0, 0, 0, 0, 0, 0.5, 3.0),
    "flood": (0.3, 0.3, 0.5, 0.8, 1.2, 3.0, 4.0, 3.5, 3.5, 2.0, 0.6, 0.3),
}
#: The years shown: (id, percentile of the current network's loss among the simulated years).
SHOWN = (("typical", 0.50), ("bad", 0.90), ("disaster", 0.99))
#: Percentiles and bin edges (lost pallet-days) of the reported distribution of yearly losses.
PERCENTILES = (0.1, 0.25, 0.5, 0.75, 0.9, 0.95, 0.99)
LOSS_EDGES = (0, 1_000, 2_000, 5_000, 10_000, 20_000, 50_000, 100_000, 200_000)
#: The hazards in the order the page introduces them (each by its worst event).
FEATURED = ("typhoon", "earthquake", "flood", "snow")
#: Columns of an event of a year in the report: its day, what it is, its lost pallet-days on both
#: networks on its own, and the day its last damage is repaired.
YEAR_EVENT_COLUMNS = ("day", "kind", "label", "severity", "footprint", "lost", "lost_after", "done")
#: Columns of a state in the report. ``flow`` and ``short`` are flat ``index, value`` lists: the
#: lanes whose goods changed since the state before (since the intact network for the first one),
#: and the undelivered demand by prefecture. ``failed``, ``degraded``, ``outages`` and
#: ``isolated`` are the lanes and sites in that condition; last-mile lanes, which the map does not
#: draw, are only counted.
STATE_COLUMNS = (
    "day",
    "unserved",
    "cut_off",
    "flow",
    "short",
    "failed",
    "degraded",
    "outages",
    "isolated",
    "local_failed",
    "local_degraded",
)
#: Columns of the course of an event in the report: strings with one digit per element of the
#: event's ``failed``, ``degraded``, ``outages`` and ``isolated_points`` (the checkpoint of
#: :data:`.recovery.DAYS` at which it is back), the same for the cut-off points with the plan (0:
#: never cut off), the day everything is repaired on each network, the undelivered demand at every
#: checkpoint until it is zero on both, and the lanes only the plan has that the event fails or
#: degrades (flat ``lane, checkpoint`` lists).
COURSE_COLUMNS = (
    "failed_until",
    "degraded_until",
    "outages_until",
    "isolated_until",
    "isolated_until_after",
    "done",
    "done_after",
    "unserved",
    "unserved_after",
    "plan_failed",
    "plan_degraded",
)


# -- years --------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Years:
    """Simulated years: the events of each one (indexes into the sample, in order of arrival) and
    the sums of their losses on two networks, as if no two events overlapped."""

    events: list[tuple[int, ...]]
    before: list[int]
    after: list[int]


def simulate(weights: Sequence[float], before: Sequence[int], after: Sequence[int], count: int, seed: int) -> Years:
    """``count`` years of Poisson arrivals: event ``i`` arrives ``weights[i]`` times a year on
    average and loses ``before[i]`` and ``after[i]``. ``ValueError`` unless ``count`` is positive
    and the weights add up to something."""
    rate = math.fsum(weights)
    if count < 1 or not rate > 0:
        raise ValueError(f"count and the total rate must be positive, got {count} and {rate}")
    rng = random.Random(seed)
    cumulative = list(accumulate(weights))
    population = range(len(weights))
    years: list[tuple[int, ...]] = []
    for _ in range(count):
        arrivals, clock = 0, rng.expovariate(rate)
        while clock < 1.0:
            arrivals += 1
            clock += rng.expovariate(rate)
        years.append(tuple(rng.choices(population, cum_weights=cumulative, k=arrivals)))
    return Years(years, [sum(before[i] for i in y) for y in years], [sum(after[i] for i in y) for y in years])


def percentile(values: Sequence[float], q: float) -> int:
    """The index of the value at percentile ``q`` (0 to 1): the smallest value that at least a
    share ``q`` of all values do not exceed, the first one among equals."""
    order = sorted(range(len(values)), key=lambda i: (values[i], i))
    at = order[max(0, math.ceil(q * len(order)) - 1)]
    return min(i for i in order if values[i] == values[at])


def dated(kinds: Sequence[str], seed: int) -> list[int]:
    """A day of the year (0 is January 1) for an event of every kind, drawn from its
    :data:`SEASON`: the month by its weight, then any day of the month."""
    rng = random.Random(seed)
    starts = [0, *accumulate(MONTH_DAYS)]
    out = []
    for kind in kinds:
        month = rng.choices(range(12), SEASON[kind])[0]
        out.append(starts[month] + rng.randrange(MONTH_DAYS[month]))
    return out


# -- days ---------------------------------------------------------------------------------------


def combined(plans: Iterable[tuple[int, Schedule]], day: int) -> Effect:
    """The damage present on ``day`` from events given as ``(day of the event, schedule)``: what
    any of them broke and has not repaired. An element hit twice is back with its later repair, a
    lane slowed twice keeps the worse factors, a failed lane is not also degraded, and a lane of a
    site that is down is left out (it is gone with the site, and still broken once the site is
    back if its own repair takes longer)."""
    outages: set[str] = set()
    failed: set[LinkKey] = set()
    slowed: dict[LinkKey, Action] = {}
    for start, plan in plans:
        if start > day:
            continue
        left = plan.state(day - start)
        outages.update(left.outages)
        failed.update(left.failed)
        for a in left.degraded:
            other = slowed.get(a.lane)
            if other is not None:
                a = Action("degrade", "", a.lane, min(a.capacity, other.capacity), max(a.minutes, other.minutes))
            slowed[a.lane] = a
    return Effect(
        tuple(sorted(outages)),
        tuple(sorted(k for k in failed if outages.isdisjoint(k))),
        tuple(slowed[k] for k in sorted(slowed) if k not in failed and outages.isdisjoint(k)),
    )


@dataclass(frozen=True)
class State:
    """The network from ``day`` until the next state: its version, the damage present, the demand
    not delivered and the delivery points no plant reaches."""

    day: int
    version: Version
    damage: Effect
    unserved: int
    cut_off: tuple[str, ...]


def advance(
    previous: Version, intact: Version, damage: Effect, counters: Counters, label: str, day: int | None
) -> Version:
    """The next version of a replay: a branch of ``previous`` with the content of ``intact`` under
    ``damage``, committed with the timestamp ``day``. The change set is the difference between the
    two, so it repairs and breaks in one commit."""
    target = apply_effect(damage, intact, counters, label)
    ws = previous.branch(counters)
    ws.cap.apply_diff(cg.diff(previous.cap, target.cap))
    ws.time.apply_diff(cg.diff(previous.time, target.time))
    return ws.commit(label, timestamp=day)


def follow(
    strikes: Sequence[tuple[int, Event]],
    network: Analyzer,
    registry: Registry,
    counters: Counters,
    modes: dict[str, int] | None = None,
) -> list[State]:
    """The states of ``network`` through dated events, from day 0 until everything is repaired:
    the intact network on day 0 (unless an event strikes on it), then one state per day on which
    the damage changes. ``modes`` counts how the indexes followed (``incremental``/``rebuild``)."""
    intact = network.version
    plans = [(day, schedule(e, Hazards.effect(e, intact), registry)) for day, e in strikes]
    changes = sorted({day + d for day, plan in plans for d in (0, *plan.repairs)} | {0})
    names: dict[int, list[str]] = defaultdict(list)
    for day, e in strikes:
        names[day].append(e.label)
    flow, paths, version = network.flow, network.paths, intact
    damage = Effect((), (), ())
    states: list[State] = []
    for day in changes:
        now = combined(plans, day)
        if now == damage and states:
            continue
        if now != damage:
            version = advance(version, intact, now, counters, "; ".join(names[day]) or f"repairs, day {day}", day)
            flow, paths = flow.at(version.cap), paths.at(version.time)
            for index in (flow, paths):
                if modes is not None:
                    modes[index.mode] = modes.get(index.mode, 0) + 1
            damage = now
        # A repaired network is the intact one again: nothing changed, nobody is cut off.
        lost = [n for n, (_, d) in network.paths.diff(paths).items() if d is None and n in network.demand]
        states.append(State(day, version, damage, network.kpi.demand - flow.value, tuple(sorted(lost))))
    return states


def lost_days(states: Sequence[State]) -> int:
    """The pallet-days lost through a replay: every state's undelivered demand times the days until
    the next one (the last state is the repaired network)."""
    return sum(a.unserved * (b.day - a.day) for a, b in pairwise(states))


# -- goods --------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Routing:
    """A maximum flow by the quickest routes: pallets per day on every used lane (positive from
    the first end of its key to the second), and the demand not delivered by prefecture."""

    lanes: dict[LinkKey, int]
    short: dict[str, int]
    unserved: int


def route(version: Version, demand: Mapping[str, int] | None = None) -> Routing:
    """The most demand ``version`` can deliver, by the routes with the fewest total transit
    minutes: a minimum-cost flow of all demand from ``SRC`` to ``SINK`` with an extra arc for what
    cannot be delivered, dearer than any route (more than all lanes together). ``demand`` is the
    demand to serve (default: the version's own; a delivery point it lost still counts)."""
    wanted = version.demand() if demand is None else demand
    total = sum(wanted.values())
    capacity: dict[LinkKey, int] = {}
    minutes: list[tuple[str, str, int]] = []
    transit = {(u, v): w for u, v, w in version.time.edges()}
    for u, v, c in version.cap.edges():
        capacity[u, v] = c
        minutes.append((u, v, 0 if u == SRC or v == SINK else transit[key(u, v)]))
    capacity[SRC, SINK] = total
    g = cg.Graph(directed=True)
    g.add_nodes(version.cap.nodes())
    g.add_edges([*minutes, (SRC, SINK, 1 + sum(transit.values()))])
    _, flows = alg.min_cost_flow(g.commit("transit minutes"), {SRC: -total, SINK: total}, capacity)
    lanes: dict[LinkKey, int] = defaultdict(int)
    served: dict[str, int] = {}
    unserved = 0
    for u, v, f in flows:
        if v == SINK:
            if u == SRC:
                unserved = f
            else:
                served[u] = f
        elif u != SRC:
            lanes[key(u, v)] += f if u <= v else -f
    short: dict[str, int] = defaultdict(int)
    for n, d in wanted.items():
        short[prefecture(n)] += d - served.get(n, 0)
    return Routing(
        {k: f for k, f in sorted(lanes.items()) if f}, {p: s for p, s in sorted(short.items()) if s}, unserved
    )


def threads() -> int:
    """As many as the library itself would use, but eight at most."""
    limit = os.environ.get("CHRONOGRAPH_NUM_THREADS", "")
    return min(8, (int(limit) if limit.isdecimal() else 0) or os.cpu_count() or 1)


def route_all(states: Sequence[State], demand: Mapping[str, int], workers: int | None = None) -> list[Routing]:
    """:func:`route` for every state, on several threads (the solver releases the interpreter).
    ``AssertionError`` when a routing leaves another demand undelivered than the state's index."""
    memo: dict[str, int] = {}
    unique: list[Version] = []
    where = []
    for s in states:
        digest = f"{s.version.cap.content_digest()}/{s.version.time.content_digest()}"
        if digest not in memo:
            memo[digest] = len(unique)
            unique.append(s.version)
        where.append(memo[digest])
    with ThreadPoolExecutor(workers or threads()) as pool:
        solved = list(pool.map(partial(route, demand=demand), unique))
    out = [solved[i] for i in where]
    for s, r in zip(states, out, strict=True):
        if r.unserved != s.unserved or sum(r.short.values()) != s.unserved:
            raise AssertionError(f"day {s.day}: the quickest routes leave {r.unserved}, the index {s.unserved}")
    return out


# -- report -------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Places:
    """Positions of lanes, sites and prefectures in the report's lists."""

    lanes: Mapping[LinkKey, int]
    sites: Mapping[str, int]
    prefectures: Mapping[str, int]

    def goods(self, before: Mapping[LinkKey, int], after: Mapping[LinkKey, int]) -> list[int]:
        """The drawn lanes whose goods differ, as a flat ``lane, pallets per day`` list."""
        changed = sorted(k for k in {*before, *after} if k in self.lanes and before.get(k, 0) != after.get(k, 0))
        return [x for k in changed for x in (self.lanes[k], after.get(k, 0))]


@dataclass
class Track:
    """One replay on one network, waiting for its goods."""

    network: Analyzer
    states: list[State]
    goods: list[Routing] = field(default_factory=list)

    def rows(self, intact: Routing, places: Places) -> list[list[Any]]:
        """The states in the report's form (:data:`STATE_COLUMNS`)."""
        out: list[list[Any]] = []
        last = intact.lanes
        for s, r in zip(self.states, self.goods, strict=True):
            failed = [places.lanes[k] for k in s.damage.failed if k in places.lanes]
            degraded = [places.lanes[a.lane] for a in s.damage.degraded if a.lane in places.lanes]
            out.append(
                [
                    s.day,
                    s.unserved,
                    sum(self.network.demand[n] for n in s.cut_off),
                    places.goods(last, r.lanes),
                    [x for p, v in r.short.items() for x in (places.prefectures[p], v)],
                    failed,
                    degraded,
                    [places.sites[n] for n in s.damage.outages],
                    [places.sites[n] for n in s.cut_off],
                    len(s.damage.failed) - len(failed),
                    len(s.damage.degraded) - len(degraded),
                ]
            )
            last = r.lanes
        return out


def verify(states: Sequence[State], network: Analyzer, every: int) -> int:
    """Checks a replay (``AssertionError`` on any difference): the network of every state is what
    ``as_of`` its day finds on the final version, the last one is the intact network again, and
    every ``every``-th state has the same undelivered demand and cut-off points when a flow and a
    path index are built from scratch. Returns how many were."""
    final, intact = states[-1].version, network.version
    if final.cap.content_digest() != intact.cap.content_digest():
        raise AssertionError("a replay did not end with the intact network")
    fresh = 0
    for i, s in enumerate(states):
        for tip, layer in ((final.cap, s.version.cap), (final.time, s.version.time)):
            found = tip.as_of(s.day)
            if found is None or found.version_id != layer.version_id:
                raise AssertionError(f"day {s.day} is not the version as_of finds")
        if i % every == 0:
            flow, paths = cg.max_flow(s.version.cap, SRC, SINK), cg.sssp(s.version.time, SRC).distances()
            cut_off = tuple(sorted(n for n in network.demand if n not in paths))
            if network.kpi.demand - flow.value != s.unserved or cut_off != s.cut_off:
                raise AssertionError(f"day {s.day}: the indexes differ from fresh ones")
            fresh += 1
    return fresh


def courses(
    events: Sequence[Event],
    outcomes: tuple[Sequence[Outcome], Sequence[Outcome]],
    plans: tuple[Plan, Plan],
    networks: tuple[Analyzer, Analyzer],
    registry: Registry,
    counters: Counters,
    places: Places,
) -> list[list[Any]]:
    """The course of every event on both networks (:data:`COURSE_COLUMNS`), so that the page can
    replay any of them without its goods."""

    def until(days: Iterable[int]) -> str:
        return "".join(str(DAYS.index(d)) for d in days)

    def back(event: Event, network: Analyzer, points: Sequence[str]) -> dict[str, int]:
        """The day a plant reaches each of the event's cut-off points again."""
        out: dict[str, int] = {}
        if points:
            for s in follow([(0, event)], network, registry, counters):
                gone = set(s.cut_off)
                for n in points:
                    if n not in gone:
                        out.setdefault(n, s.day)
        return out

    def course(plan: Plan, i: int) -> list[int]:
        row = list(plan.losses.get(i, ()))
        while row and not row[-1]:
            row.pop()
        return row

    now, then = networks
    new = [k for k in places.lanes if then.version.has_lane(*k) and not now.version.has_lane(*k)]
    out = []
    for i, e in enumerate(events):
        effect = Hazards.effect(e, now.version)
        repairs = schedule(e, effect, registry)
        built = schedule(e, Hazards.effect(e, then.version), registry)
        points, points_after = outcomes[0][i].isolated_points, set(outcomes[1][i].isolated_points)
        if not points_after <= set(points):
            raise AssertionError(f"event {e.id}: the plan cuts off a delivery point")
        reached, reached_after = back(e, now, points), back(e, then, sorted(points_after))
        out.append(
            [
                until(repairs.failed[k] for k in effect.failed if k in places.lanes),
                until(repairs.degraded[a.lane] for a in effect.degraded if a.lane in places.lanes),
                until(repairs.outages[s] for s in effect.outages),
                until(reached[n] for n in points),
                until(reached_after.get(n, 0) for n in points),
                repairs.done,
                built.done,
                course(plans[0], i),
                course(plans[1], i),
                [x for k in new if k in built.failed for x in (places.lanes[k], DAYS.index(built.failed[k]))],
                [x for k in new if k in built.degraded for x in (places.lanes[k], DAYS.index(built.degraded[k]))],
            ]
        )
    return out


@dataclass(frozen=True)
class Inputs:
    """What the replays are built from: both networks (today's and with the plan), the main events
    with their outcomes and losses on both, the stratified sample of the annual figures with its
    weights and losses, the quarters and the versions of the planner's rounds."""

    networks: tuple[Analyzer, Analyzer]
    events: Sequence[Event]
    outcomes: tuple[Sequence[Outcome], Sequence[Outcome]]
    plans: tuple[Plan, Plan]
    sample: Sample
    weights: Sequence[float]
    sample_plans: tuple[Plan, Plan]
    quarters: Sequence[Version]
    rounds: Sequence[Version]


def picks(outcomes: Sequence[Outcome], events: Sequence[Event], worst: int, per_kind: int) -> list[int]:
    """The events replayed with their goods: the ``worst`` ones and ``per_kind`` of each hazard,
    by undelivered demand on the day of the event (events that leave none are never picked)."""
    ranked = sorted((i for i, o in enumerate(outcomes) if o.kpi.unserved), key=lambda i: (-outcomes[i].kpi.unserved, i))
    chosen = set(ranked[:worst])
    for kind in FEATURED:
        chosen.update([i for i in ranked if events[i].kind == kind][:per_kind])
    return [i for i in ranked if i in chosen]


def report(
    data: Inputs,
    registry: Registry,
    counters: Counters,
    places: Places,
    footprint: Callable[[Footprint], list[Any]],
    *,
    years: int,
    worst: int,
    per_kind: int,
    check_every: int,
    seed: int,
) -> dict[str, Any]:
    """The report's ``replay`` section."""
    started = time.perf_counter()
    now = data.networks[0]
    names = ("now", "plan")
    modes: dict[str, int] = {}
    tracks: list[Track] = []

    def track(strikes: Sequence[tuple[int, Event]], network: Analyzer) -> Track:
        tracks.append(Track(network, follow(strikes, network, registry, counters, modes)))
        return tracks[-1]

    # Thousands of years by adding up losses, then the picked ones day by day.
    n = len(data.sample.events)
    lost = [[p.lost(i) for i in range(n)] for p in data.sample_plans]
    simulated = simulate(data.weights, lost[0], lost[1], years, seed)
    shown = []
    for name, q in SHOWN:
        y = percentile(simulated.before, q)
        chosen = simulated.events[y]
        days = dated([data.sample.events[i].kind for i in chosen], seed * 100_003 + y)
        order = sorted(range(len(chosen)), key=lambda j: (days[j], j))
        strikes = [(days[j], data.sample.events[chosen[j]]) for j in order]
        shown.append((name, q, y, [(days[j], chosen[j]) for j in order], [track(strikes, a) for a in data.networks]))

    # Single events, with the days of the checkpoints as timestamps.
    singles = {
        data.events[i].id: (i, [track([(0, data.events[i])], a) for a in data.networks])
        for i in picks(data.outcomes[0], data.events, worst, per_kind)
    }

    # The goods of every state, and of the networks without any damage.
    states = [s for t in tracks for s in t.states]
    solved = route_all(states, now.demand)
    at = 0
    for t in tracks:
        t.goods = solved[at : at + len(t.states)]
        at += len(t.states)
    intact = [route(a.version) for a in data.networks]
    fresh = sum(verify(t.states, t.network, check_every) for t in tracks)

    def single(i: int, pair: Sequence[Track]) -> dict[str, Any]:
        for plan, t in zip(data.plans, pair, strict=True):
            row = plan.losses.get(i, [0] * (len(DAYS) - 1))
            for s in t.states[:-1]:
                if row[DAYS.index(s.day)] != s.unserved:
                    raise AssertionError(f"event {data.events[i].id}: the replay differs from its recovery")
        return {name: t.rows(r, places) for name, t, r in zip(names, pair, intact, strict=True)}

    def steps(versions: Sequence[Version]) -> list[list[int]]:
        out, last = [], dict[LinkKey, int]()
        for v in versions:
            goods = route(v).lanes
            out.append(places.goods(last, goods))
            last = goods
        return out

    def happened(day: int, i: int) -> list[Any]:
        """An event of a year (:data:`YEAR_EVENT_COLUMNS`)."""
        e = data.sample.events[i]
        done = max(schedule(e, Hazards.effect(e, a.version), registry).done for a in data.networks)
        mark = [e.kind, e.label, round(e.severity, 2), footprint(e.footprint)]
        return [day, *mark, lost[0][i], lost[1][i], day + done]

    def spread(values: Sequence[int]) -> list[int]:
        return [sum(1 for v in values if lo <= v < hi) for lo, hi in pairwise((*LOSS_EDGES, math.inf))]

    ranked = picks(data.outcomes[0], data.events, 0, 1)
    featured = {data.events[i].kind: data.events[i].id for i in ranked}
    return {
        "month_days": list(MONTH_DAYS),
        "season": {k: list(v) for k, v in SEASON.items()},
        "state_columns": list(STATE_COLUMNS),
        "course_columns": list(COURSE_COLUMNS),
        "year_event_columns": list(YEAR_EVENT_COLUMNS),
        "intact": {name: places.goods({}, r.lanes) for name, r in zip(names, intact, strict=True)},
        "quarters": steps(data.quarters),
        "rounds": steps(data.rounds),
        "years": [
            {
                "id": name,
                "percentile": q,
                "year": y,
                "added_up": [simulated.before[y], simulated.after[y]],
                "lost": [lost_days(t.states) for t in pair],
                "events": [happened(day, i) for day, i in dates],
                **{key_: t.rows(r, places) for key_, t, r in zip(names, pair, intact, strict=True)},
            }
            for name, q, y, dates, pair in shown
        ],
        "featured": [featured[k] for k in FEATURED if k in featured],
        "events": {str(event_id): single(i, pair) for event_id, (i, pair) in singles.items()},
        "courses": courses(data.events, data.outcomes, data.plans, data.networks, registry, counters, places),
        "simulated": {
            "years": years,
            "events_per_year": round(math.fsum(data.weights), 2),
            "mean": [round(statistics.fmean(v), 1) for v in (simulated.before, simulated.after)],
            "percentiles": [
                [q, *(v[percentile(v, q)] for v in (simulated.before, simulated.after))] for q in PERCENTILES
            ],
            "edges": list(LOSS_EDGES),
            "histogram": [spread(simulated.before), spread(simulated.after)],
        },
        "work": {
            "tracks": len(tracks),
            "states": len(states),
            "fresh": fresh,
            "modes": modes,
            "seconds": round(time.perf_counter() - started, 2),
        },
    }
