"""Investment planning on a stratified event sample with recovery over time.

A plan is a version of the network: the current network merged with some projects. Its value on a
sample of events is the weighted sum of every event's *lost pallet-days*: the demand left unserved
during each checkpoint span of :data:`.recovery.DAYS` while the event's damage lasts (until the last
repair of any element the event damaged, the same horizon for every plan). With the annual weights
of :mod:`.sampling` the value is the expected annual loss (EAL) in pallet-days per year.

**Screening.** Projects only add lanes, capacity or supply, so a plan with a project never serves
less than the plan without it, and at a checkpoint where the plan serves all demand the project
gains nothing. Where the plan falls short, the project can only help if one of its arcs leaves the
source side of the plan's minimal minimum cut at that checkpoint: otherwise that cut keeps its
capacity, which bounds the flow (max-flow/min-cut), and the cut itself is unchanged. Evaluating a
project therefore moves an index only at the checkpoints where its arcs cross the plan's cut; every
other checkpoint keeps the plan's figures and cut. The result equals evaluating every event at
every checkpoint.

**Search.** The greedy planner adds, round by round, the project with the largest EAL reduction per
yen; the lazy greedy (CELF) re-evaluates a project only when its gain from an earlier round could
still lead (exact only if gains never grow as the plan grows, which projects that need each other
violate); the branch-and-bound search finds the best portfolio for the budget. Its bound adds, per
project, the capacity the project's arcs add across the plan's cuts, capped by what the union of all
projects saves, and fills the remaining budget fractionally: a valid upper bound, because a cut's
capacity bounds the flow whatever else is built.
"""

from __future__ import annotations

import heapq
import math
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field

import chronograph as cg

from .hazards import Event, Hazards, apply_effect
from .network import SINK, SRC, Counters, LinkKey, Registry, Version, arcs, merge
from .plans import Project
from .recovery import DAYS, REPAIR, SPANS, chain, damage_class, repair_day, schedule

#: Checkpoint spans that can carry a loss (the last checkpoint of :data:`.recovery.DAYS` is the
#: repaired network).
STEPS = len(SPANS)
#: Merges and evaluated plans remembered per planner (keyed by their set of projects).
MEMO = 4000


def horizon(event: Event, registry: Registry) -> int:
    """Number of checkpoint spans the event's damage lasts: until the last repair of any element it
    damages in any version (so every plan is measured over the same days)."""
    last = 0
    for a in event.actions:
        if a.op == "outage":
            damage, name = registry.sites[a.site].kind, a.site
        elif a.op == "fail":
            damage, name = damage_class(registry.links[a.lane].kind), f"{a.lane[0]}|{a.lane[1]}"
        else:
            damage, name = "degrade", f"{a.lane[0]}|{a.lane[1]}"
        if (event.kind, damage) in REPAIR:
            last = max(last, repair_day(event, damage, name))
    return DAYS.index(last)


@dataclass(frozen=True)
class Candidate:
    """A project and what it adds to the current network: ``increments`` are arcs ``(u, v, added
    capacity)`` (a new lane adds its whole capacity, a widening the difference, a stock point the
    extra supply from ``SRC``); ``new_lanes`` are the lanes the current network does not have."""

    project: Project
    version: Version
    touched: tuple[LinkKey, ...]
    increments: tuple[tuple[str, str, int], ...]
    new_lanes: frozenset[LinkKey]


def candidate(project: Project, version: Version, touched: Sequence[LinkKey], current: Version) -> Candidate:
    increments: list[tuple[str, str, int]] = []
    new: set[LinkKey] = set()
    for k in touched:
        if k[0] != SRC and not current.has_lane(*k):
            new.add(k)
        for a, b in [k] if k[0] == SRC else arcs(*k):
            old = current.cap.weight(a, b) if current.cap.has_edge(a, b) else 0
            added = version.cap.weight(a, b) - old
            if added > 0:
                increments.append((a, b, added))
    return Candidate(project, version, tuple(touched), tuple(increments), frozenset(new))


class Cut:
    """The flow index of a plan at one checkpoint of one event, the projects whose arcs its
    snapshot contains, and the capacity each candidate adds across its minimal minimum cut
    (computed once). Plans whose newer projects do not cross this cut share it: their flow and
    cut are the same, but their snapshot lacks those projects' arcs."""

    __slots__ = ("added", "flow", "projects")

    def __init__(self, flow: cg.MaxFlow, projects: frozenset[str] = frozenset()) -> None:
        self.flow = flow
        self.projects = projects
        self.added: dict[str, int] = {}


@dataclass
class Plan:
    """A plan and its losses on the sample: per event with some unserved demand, the unserved
    demand of every checkpoint span and the :class:`Cut` of that checkpoint (``None`` where all
    demand is served)."""

    version: Version
    projects: tuple[str, ...]
    cost: int
    losses: dict[int, list[int]]
    cuts: dict[int, list[Cut | None]]
    value: float

    def lost(self, i: int) -> int:
        row = self.losses.get(i)
        return sum(u * s for u, s in zip(row, SPANS, strict=True)) if row else 0


@dataclass
class Trial:
    """A candidate merged into a plan and evaluated, or the conflicts of the merge."""

    candidate: Candidate
    plan: Plan | None
    conflicts: list[dict[str, object]] = field(default_factory=list)
    evaluated: int = 0
    screened: int = 0


@dataclass
class Stats:
    """Work of the evaluator: merges and conflicts, index moves at event checkpoints (along chains
    for :meth:`Planner.base`, directly for candidates), and lossy checkpoints screened out."""

    merges: int = 0
    conflicts: int = 0
    chain_steps: int = 0
    evaluated: int = 0
    screened: int = 0
    checked: int = 0
    modes: dict[str, int] = field(default_factory=lambda: {"incremental": 0, "rebuild": 0})


class Planner:
    """Evaluates plans on a sample of events with weights (events per year, or a probability per
    event). Every plan has the sites and the demand of ``base`` (projects add neither)."""

    def __init__(
        self,
        events: Sequence[Event],
        weights: Sequence[float],
        registry: Registry,
        counters: Counters,
        base: Version,
        conflict: Callable[[cg.MergeConflictError], list[dict[str, object]]],
        check_every: int = 0,
    ) -> None:
        self.events = list(events)
        self.weights = list(weights)
        self.registry = registry
        self.counters = counters
        self.conflict = conflict
        self.check_every = check_every
        self.demand = sum(base.demand().values())
        self.stats = Stats()
        self.spans = [horizon(e, registry) for e in self.events]
        self.down: list[frozenset[str]] = [frozenset(Hazards.effect(e, base).outages) for e in self.events]
        self._lanes: dict[int, dict[LinkKey, tuple[str, float, int]]] = {}
        #: Every candidate evaluated so far (plans name their projects by ID).
        self.candidates: dict[str, Candidate] = {}
        self._merges: dict[tuple[frozenset[str], str], Version | list[dict[str, object]]] = {}
        self._trials: dict[tuple[frozenset[str], str], Trial] = {}

    def _record(self, flow: cg.MaxFlow) -> None:
        self.stats.modes[flow.mode] = self.stats.modes.get(flow.mode, 0) + 1

    def _value(self, losses: dict[int, list[int]]) -> float:
        return math.fsum(
            self.weights[i] * sum(u * s for u, s in zip(row, SPANS, strict=True)) for i, row in losses.items()
        )

    def lane_damage(self, i: int) -> dict[LinkKey, tuple[str, float, int]]:
        """What event ``i`` does to each lane it changes when both ends stay up: ``(op, capacity
        factor, repair checkpoint)`` (as in :meth:`.Hazards.effect`, a lane of a site that goes
        down comes back unharmed with the site)."""
        lanes = self._lanes.get(i)
        if lanes is None:
            e, down = self.events[i], self.down[i]
            lanes = self._lanes[i] = {}
            for a in e.actions:
                if a.op == "outage" or not down.isdisjoint(a.lane):
                    continue
                name = f"{a.lane[0]}|{a.lane[1]}"
                if a.op == "fail":
                    lanes[a.lane] = ("fail", 0.0, repair_day(e, damage_class(self.registry.links[a.lane].kind), name))
                else:
                    lanes[a.lane] = ("degrade", a.capacity, repair_day(e, "degrade", name))
        return lanes

    # -- evaluation -------------------------------------------------------------------------------

    def base(
        self,
        version: Version,
        flow: cg.MaxFlow,
        first: dict[int, tuple[Version, cg.MaxFlow]] | None = None,
        skip: set[int] | None = None,
    ) -> Plan:
        """``version`` (with ``flow``, its maximum-flow index) evaluated on every event: a chain of
        branches per event (:func:`.recovery.chain`) with the index moved along it. ``first`` maps
        events to their day-0 branch and its flow index, computed before; events in ``skip`` are
        known to leave no demand unserved on the day of the event (so on no later day either)."""
        losses: dict[int, list[int]] = {}
        cuts: dict[int, list[Cut | None]] = {}
        for i, e in enumerate(self.events):
            steps = self.spans[i]
            if not steps or (skip is not None and i in skip):
                continue
            plan = schedule(e, Hazards.effect(e, version), self.registry)
            row = [0] * STEPS
            row_cuts: list[Cut | None] = [None] * STEPS
            start = first.get(i) if first is not None else None
            moved = flow
            for k, state in chain(e, plan, version, self.counters, start[0] if start else None):
                if k >= steps:
                    break
                if k == 0 and start is not None:
                    moved = start[1]
                else:
                    moved = moved.at(state.cap)
                    self._record(moved)
                    self.stats.chain_steps += 1
                short = self.demand - moved.value
                cut = Cut(moved) if short > 0 else None
                for j in range(k, steps):
                    row[j], row_cuts[j] = short, cut
                if short <= 0:
                    break
            if any(row):
                losses[i], cuts[i] = row, row_cuts
        return Plan(version, (), 0, losses, cuts, self._value(losses))

    def _arc(self, cand: Candidate, i: int, day: int, a: str, b: str, snap: cg.Snapshot) -> int | None:
        """Capacity of the candidate's arc ``a -> b`` on ``day`` after event ``i`` (with the plan's
        state ``snap``), or ``None`` if the arc is not there."""
        if not (snap.has_node(a) and snap.has_node(b)):
            return None
        capacity = cand.version.cap.weight(a, b)
        if a == SRC:
            return capacity
        lane = (a, b) if a <= b else (b, a)
        if lane not in cand.new_lanes and not snap.has_edge(a, b):
            return None
        damage = self.lane_damage(i).get(lane)
        if damage is None or damage[2] <= day:
            return capacity
        op, factor, _ = damage
        return None if op == "fail" else math.floor(capacity * factor)

    def added(self, cand: Candidate, i: int, k: int, cut: Cut) -> int:
        """Capacity ``cand`` adds across the minimal minimum cut of ``cut`` (checkpoint ``k`` of
        event ``i``): the increments of its arcs that exist at that checkpoint and leave the source
        side (undamaged increments: an upper bound when the arc is degraded)."""
        pid = cand.project.id
        known = cut.added.get(pid)
        if known is not None:
            return known
        flow = cut.flow
        total = 0
        for a, b, inc in cand.increments:
            if self._arc(cand, i, DAYS[k], a, b, flow.snapshot) is None:
                continue
            if flow.on_source_side(a) and not flow.on_source_side(b):
                total += inc
        cut.added[pid] = total
        return total

    def derive(self, applied: Sequence[Candidate], i: int, k: int, cut: Cut) -> cg.Snapshot:
        """The capacity layer of a plan at checkpoint ``k`` of event ``i``, built as a branch of the
        state of ``cut`` with the arcs of ``applied`` (the plan's projects the snapshot of ``cut``
        lacks) as the event and the repairs so far leave them. Its content equals the event's
        state applied to the plan's version (:func:`.hazards.apply_effect`)."""
        snap = cut.flow.snapshot
        g = snap.branch()
        for c in applied:
            for a, b, _ in c.increments:
                capacity = self._arc(c, i, DAYS[k], a, b, snap)
                if capacity is None:
                    continue
                if snap.has_edge(a, b):
                    g.set_weight(a, b, capacity)
                else:
                    g.add_edge(a, b, capacity)
        self.counters.commits += 1
        names = "+".join(c.project.id for c in applied)
        return g.commit(f"{self.events[i].label}: day {DAYS[k]} with {names}")

    def merge(self, plan: Plan, cand: Candidate) -> Version | list[dict[str, object]]:
        """The plan's version merged with the candidate's, or the conflicts of the merge (the
        result depends only on the set of projects, so it is remembered)."""
        key = (frozenset(plan.projects), cand.project.id)
        known = self._merges.get(key)
        if known is not None:
            return known
        try:
            merged: Version | list[dict[str, object]] = merge(
                plan.version, cand.version, f"plan + {cand.project.id}", self.counters
            )
            self.stats.merges += 1
        except cg.MergeConflictError as exc:
            self.stats.conflicts += 1
            merged = self.conflict(exc)
        if len(self._merges) < MEMO:
            self._merges[key] = merged
        return merged

    def evaluate(self, plan: Plan, cand: Candidate, merged: Version) -> Trial:
        """``merged`` (``plan`` with ``cand``) evaluated with screening: at every checkpoint where
        the candidate crosses the plan's cut, the cut's index moves to :meth:`derive`'s state. The
        figures depend only on the set of projects, so a plan with the same set is reused."""
        key = (frozenset(plan.projects), cand.project.id)
        known = self._trials.get(key)
        if known is not None:
            return known
        trial = self._evaluate(plan, cand, merged)
        if len(self._trials) < MEMO:
            self._trials[key] = trial
        return trial

    def _evaluate(self, plan: Plan, cand: Candidate, merged: Version) -> Trial:
        self.candidates[cand.project.id] = cand
        projects = frozenset([*plan.projects, cand.project.id])
        losses = dict(plan.losses)
        cuts = dict(plan.cuts)
        evaluated = screened = 0
        for i, row in plan.losses.items():
            row_cuts = plan.cuts[i]
            new_row: list[int] | None = None
            new_cuts: list[Cut | None] = []
            memo: dict[tuple[int, tuple[int | None, ...]], tuple[int, Cut | None]] = {}
            for k in range(STEPS):
                cut = row_cuts[k]
                if cut is None:
                    continue
                if not self.added(cand, i, k, cut):
                    screened += 1
                    continue
                snap = cut.flow.snapshot
                applied = [self.candidates[p] for p in plan.projects if p not in cut.projects] + [cand]
                arcs_now = tuple(self._arc(c, i, DAYS[k], a, b, snap) for c in applied for a, b, _ in c.increments)
                signature = (id(cut), arcs_now)
                if signature not in memo:
                    derived = self.derive(applied, i, k, cut)
                    moved = cut.flow.at(derived)
                    self._record(moved)
                    evaluated += 1
                    short = self.demand - moved.value
                    if self.check_every and self.stats.evaluated % self.check_every == 0:
                        self.check(merged, i, k, derived, moved.value)
                    self.stats.evaluated += 1
                    memo[signature] = (short, Cut(moved, projects) if short > 0 else None)
                if new_row is None:
                    new_row, new_cuts = list(row), list(row_cuts)
                new_row[k], new_cuts[k] = memo[signature]
            if new_row is None:
                continue
            if any(new_row):
                losses[i], cuts[i] = new_row, new_cuts
            else:
                del losses[i], cuts[i]
        self.stats.screened += screened
        names = (*plan.projects, cand.project.id)
        new = Plan(merged, names, plan.cost + cand.project.cost, losses, cuts, self._value(losses))
        return Trial(cand, new, evaluated=evaluated, screened=screened)

    def check(self, merged: Version, i: int, k: int, derived: cg.Snapshot, served: int) -> None:
        """Compares a derived state with the event's state applied to ``merged`` directly (content
        digests) and its flow with a fresh computation (``AssertionError`` on any difference)."""
        e = self.events[i]
        state = schedule(e, Hazards.effect(e, merged), self.registry).state(DAYS[k])
        direct = apply_effect(state, merged, self.counters, f"{e.label}: day {DAYS[k]} (check)")
        if direct.cap.content_digest() != derived.content_digest():
            raise AssertionError(f"event {e.id}, day {DAYS[k]}: derived state differs from the direct one")
        fresh = cg.max_flow(direct.cap, SRC, SINK).value
        if fresh != served:
            raise AssertionError(f"event {e.id}, day {DAYS[k]}: incremental flow {served} != fresh {fresh}")
        self.stats.checked += 1

    def extend(self, plan: Plan, cand: Candidate) -> Trial:
        merged = self.merge(plan, cand)
        if not isinstance(merged, Version):
            return Trial(cand, None, merged)
        return self.evaluate(plan, cand, merged)

    def gains(self, base: Plan, plan: Plan) -> list[float]:
        """Per event: lost pallet-days of ``base`` minus those of ``plan``."""
        return [float(base.lost(i) - plan.lost(i)) for i in range(len(self.events))]

    # -- search -----------------------------------------------------------------------------------

    def greedy(
        self, base: Plan, candidates: Sequence[Candidate], budget: int
    ) -> tuple[Plan, list[dict[str, object]], tuple[int, int]]:
        """Each round merges every remaining candidate into the plan and keeps the largest EAL
        reduction per billion yen; candidates whose merge conflicts or that no longer fit the
        budget drop out; the rounds end when no candidate lowers the EAL. Returns the plan, the
        rounds, and how many candidates were evaluated: in the first round, where each stands
        alone, and in the later ones (what :meth:`lazy_greedy` counts, too)."""
        plan, steps, trials = base, [], [0, 0]
        remaining = list(candidates)
        while remaining:
            best: tuple[float, Trial] | None = None
            rows: list[tuple[str, float, float, int]] = []
            round_no = len(plan.projects) + 1
            for c in list(remaining):
                merged = self.merge(plan, c)
                if not isinstance(merged, Version):
                    steps.append(
                        {"project": c.project.id, "result": "conflict", "round": round_no, "conflicts": merged}
                    )
                    remaining.remove(c)
                    continue
                if plan.cost + c.project.cost > budget:
                    left = budget - plan.cost
                    steps.append(
                        {"project": c.project.id, "result": "over budget", "round": round_no, "budget_left": left}
                    )
                    remaining.remove(c)
                    continue
                trial = self.evaluate(plan, c, merged)
                trials[round_no > 1] += 1
                assert trial.plan is not None
                ratio = (plan.value - trial.plan.value) / c.project.cost
                rows.append((c.project.id, round(trial.plan.value, 1), round(ratio, 3), trial.evaluated))
                if ratio > 0 and (best is None or ratio > best[0]):
                    best = (ratio, trial)
            if best is None:
                break
            ratio, trial = best
            assert trial.plan is not None
            steps.append(
                {
                    "project": trial.candidate.project.id,
                    "result": "merged",
                    "round": round_no,
                    "eal_before": round(plan.value, 1),
                    "eal_after": round(trial.plan.value, 1),
                    "gain_per_billion_yen": round(ratio, 3),
                    "version_id": trial.plan.version.cap.version_id,
                    "time_version_id": trial.plan.version.time.version_id,
                    "candidates": [list(row) for row in sorted(rows, key=lambda row: (-row[2], row[0]))],
                }
            )
            plan = trial.plan
            remaining = [c for c in remaining if c.project.id != trial.candidate.project.id]
        return plan, steps, (trials[0], trials[1])

    def lazy_greedy(
        self, base: Plan, candidates: Sequence[Candidate], budget: int, standalone: dict[str, Trial]
    ) -> tuple[Plan, int]:
        """CELF: candidates wait in a queue ordered by their last known gain per yen (at first
        their gains on ``base``, from ``standalone``); the head is re-evaluated on the current plan
        and kept if its fresh ratio still leads. Returns the plan and the number of candidates
        evaluated beyond ``standalone``, which is to be compared with the later rounds of
        :meth:`greedy`."""
        plan = base
        by_id = {c.project.id: c for c in candidates}
        fresh: dict[str, Plan] = {}
        queue: list[tuple[float, str, int]] = []
        for c in candidates:
            trial = standalone[c.project.id]
            if trial.plan is not None:
                fresh[c.project.id] = trial.plan
                heapq.heappush(queue, (-(base.value - trial.plan.value) / c.project.cost, c.project.id, 0))
        trials = 0
        while queue:
            neg, pid, rnd = heapq.heappop(queue)
            c = by_id[pid]
            if plan.cost + c.project.cost > budget:
                continue
            if rnd == len(plan.projects):
                if -neg <= 0:
                    break
                plan = fresh[pid]
                continue
            merged = self.merge(plan, c)
            if not isinstance(merged, Version):
                continue
            trial = self.evaluate(plan, c, merged)
            trials += 1
            assert trial.plan is not None
            fresh[pid] = trial.plan
            heapq.heappush(queue, (-(plan.value - trial.plan.value) / c.project.cost, pid, len(plan.projects)))
        return plan, trials

    def best(
        self,
        base: Plan,
        candidates: Sequence[Candidate],
        budget: int,
        everything: Plan,
        incumbent: Plan,
        limit: int,
    ) -> tuple[Plan, float, int, bool]:
        """Branch and bound for the portfolio with the lowest value within ``budget``.

        ``everything`` must serve at least as much as any portfolio at every checkpoint (every
        project, the stronger of each pair of alternatives); ``incumbent`` is a known portfolio.
        Candidates are branched on in the order given (included first). Returns the best plan
        found, an upper bound on the reduction any portfolio reaches, the number of candidates
        evaluated and whether the search finished within ``limit`` evaluations (then the best plan
        is optimal and the bound is its reduction)."""
        best_plan = incumbent
        nodes = 0
        finished = True
        open_bound = 0.0

        def bound(plan: Plan, rest: Sequence[Candidate], left: int) -> float:
            items = []
            for c in rest:
                if c.project.cost > left:
                    continue
                u = 0.0
                for i, row in plan.losses.items():
                    floor = everything.losses.get(i)
                    cuts = plan.cuts[i]
                    for k in range(STEPS):
                        cut = cuts[k]
                        if cut is None:
                            continue
                        room = row[k] - (floor[k] if floor else 0)
                        if room > 0:
                            added = self.added(c, i, k, cut)
                            if added:
                                u += self.weights[i] * SPANS[k] * min(room, added)
                if u > 0:
                    items.append((u / c.project.cost, u, c.project.cost))
            items.sort(reverse=True)
            total = 0.0
            for _, u, cost in items:
                if cost <= left:
                    total += u
                    left -= cost
                else:
                    total += u * left / cost
                    break
            return min(total, plan.value - everything.value)

        def visit(plan: Plan, rest: Sequence[Candidate]) -> None:
            nonlocal best_plan, nodes, finished, open_bound
            if plan.value < best_plan.value:
                best_plan = plan
            if not rest:
                return
            left = budget - plan.cost
            reachable = base.value - plan.value + bound(plan, rest, left)
            if reachable <= (base.value - best_plan.value) * (1 + 1e-9) + 1e-9:
                return
            if nodes >= limit:
                finished = False
                open_bound = max(open_bound, reachable)
                return
            head, tail = rest[0], rest[1:]
            if head.project.cost <= left:
                trial = self.extend(plan, head)
                nodes += 1
                if trial.plan is not None:
                    visit(trial.plan, tail)
            visit(plan, tail)

        visit(base, list(candidates))
        reached = base.value - best_plan.value
        return best_plan, reached if finished else max(open_bound, reached), nodes, finished
