"""Recovery over time: repair schedules and chains of branches.

Every element an event damages comes back on a *repair day*: a duration drawn once per event and
element (log-uniform between bounds that depend on the hazard and the damage, from a deterministic
draw keyed by the event and the element like the damage itself), rounded up to the next checkpoint
of :data:`DAYS`. The network at a checkpoint is the intact version minus the damage not yet
repaired (:meth:`Schedule.state`). A *chain* builds the checkpoints as successive branches — day 1
is a branch of day 0, day 3 of day 1, and so on — restoring what was repaired in between
(:func:`restore`), so the indexes follow the chain with ``at()``; repairs only add sites and lanes
and raise capacities. The last checkpoint is the intact network again.

The *lost pallet-days* of an event are the unserved demand at each checkpoint times the days until
the next one, summed until every element the event damaged is repaired (see
:mod:`.planning`). All durations are synthetic.
"""

from __future__ import annotations

from collections.abc import Iterator
from dataclasses import dataclass
from itertools import pairwise

from .hazards import Effect, Event, _uniforms, apply_effect
from .network import Counters, LinkKey, Registry, Version

#: Checkpoints in days after the event; every repair completes on one of them, the last one with
#: everything repaired.
DAYS = (0, 1, 3, 7, 14, 30, 60, 90, 180)
#: How long the state of each checkpoint (all but the last) lasts, in days.
SPANS = tuple(b - a for a, b in pairwise(DAYS))
#: Repair durations in days (shortest, longest; log-uniform in between) by hazard and damage:
#: ``hub``/``depot`` for a site out of service, ``fixed``/``road``/``sea``/``local`` for a failed
#: lane of that kind (``local``: feeders, depot rings and last-mile lanes), ``degrade`` for a
#: slowed lane. Synthetic, like every other duration of the lab.
REPAIR: dict[tuple[str, str], tuple[float, float]] = {
    ("earthquake", "hub"): (7, 45),
    ("earthquake", "depot"): (5, 30),
    ("earthquake", "fixed"): (30, 180),
    ("earthquake", "road"): (7, 60),
    ("earthquake", "sea"): (7, 60),
    ("earthquake", "local"): (3, 30),
    ("earthquake", "degrade"): (3, 30),
    ("typhoon", "fixed"): (2, 14),
    ("typhoon", "road"): (2, 14),
    ("typhoon", "sea"): (1, 5),
    ("typhoon", "local"): (1, 7),
    ("typhoon", "degrade"): (1, 3),
    ("snow", "fixed"): (1, 4),
    ("snow", "road"): (1, 4),
    ("snow", "degrade"): (1, 5),
    ("flood", "depot"): (3, 14),
    ("flood", "fixed"): (3, 21),
    ("flood", "road"): (3, 21),
    ("flood", "local"): (2, 14),
    ("flood", "degrade"): (2, 10),
}


def repair_day(event: Event, damage: str, element: str) -> int:
    """The checkpoint at which ``element`` (a site ID or ``u|v``) is back in service."""
    lo, hi = REPAIR[event.kind, damage]
    u, _ = _uniforms(event.seed, f"repair|{element}")
    duration = lo * (hi / lo) ** u
    return next(d for d in DAYS[1:] if d >= duration)


def damage_class(kind: str) -> str:
    """The repair class of a failed lane of ``kind`` (see :data:`REPAIR`)."""
    return kind if kind in ("fixed", "road", "sea") else "local"


@dataclass(frozen=True)
class Schedule:
    """The repair day of every change of an event's :class:`.Effect` on one version."""

    effect: Effect
    outages: dict[str, int]
    failed: dict[LinkKey, int]
    degraded: dict[LinkKey, int]

    def state(self, day: int) -> Effect:
        """The damage still present ``day`` days after the event."""
        e = self.effect
        return Effect(
            tuple(s for s in e.outages if self.outages[s] > day),
            tuple(k for k in e.failed if self.failed[k] > day),
            tuple(a for a in e.degraded if self.degraded[a.lane] > day),
        )

    @property
    def repairs(self) -> frozenset[int]:
        """The checkpoints at which something comes back (the state changes only there)."""
        return frozenset([*self.outages.values(), *self.failed.values(), *self.degraded.values()])

    @property
    def done(self) -> int:
        """The day everything is repaired (0 for an event that changes nothing)."""
        return max(self.repairs, default=0)


def schedule(event: Event, effect: Effect, registry: Registry) -> Schedule:
    """The repair schedule of ``effect`` (an effect of ``event``)."""
    return Schedule(
        effect,
        {s: repair_day(event, registry.sites[s].kind, s) for s in effect.outages},
        {k: repair_day(event, damage_class(registry.links[k].kind), f"{k[0]}|{k[1]}") for k in effect.failed},
        {a.lane: repair_day(event, "degrade", f"{a.lane[0]}|{a.lane[1]}") for a in effect.degraded},
    )


def restore(
    previous: Version, intact: Version, before: Effect, after: Effect, counters: Counters, label: str
) -> Version:
    """A branch of ``previous`` (``intact`` with the damage ``before``) that restores what was
    repaired by the time of ``after`` (a subset of ``before``) to its values in ``intact``: sites
    with their lanes and plant arcs (except lanes still failed or ending at a site still down),
    failed lanes, and the capacity and transit time of degraded lanes."""
    ws = previous.branch(counters)
    down = set(after.outages)
    still_failed = set(after.failed)
    back = [s for s in before.outages if s not in down]
    if back:
        ws.add_sites(back)
        cap_arcs: set[tuple[str, str, int]] = set()
        time_edges: set[tuple[str, str, int]] = set()

        def keeps(u: str, v: str) -> bool:
            k = (u, v) if u <= v else (v, u)
            return u not in down and v not in down and k not in still_failed

        for s in back:
            cap_arcs.update((s, v, w) for v, w in intact.cap.neighbors(s) if keeps(s, v))
            cap_arcs.update((u, s, w) for u, w in intact.cap.predecessors(s) if keeps(u, s))
            time_edges.update((min(s, v), max(s, v), w) for v, w in intact.time.neighbors(s) if keeps(s, v))
        ws.cap.add_edges(sorted(cap_arcs))
        ws.time.add_edges(sorted(time_edges))
    repaired = [k for k in before.failed if k not in still_failed]
    ws.add_lanes([(u, v, intact.capacity(u, v), intact.time.weight(u, v)) for u, v in repaired])
    kept = {a.lane for a in after.degraded}
    undone = [a.lane for a in before.degraded if a.lane not in kept]
    ws.set_lanes([(u, v, intact.capacity(u, v), intact.time.weight(u, v)) for u, v in undone])
    return ws.commit(label)


def chain(
    event: Event, plan: Schedule, intact: Version, counters: Counters, first: Version | None = None
) -> Iterator[tuple[int, Version]]:
    """``(checkpoint, version)`` for the day of the event and for every later checkpoint at which
    something is repaired, each version a branch of the previous one; the last is ``intact``'s
    content (when the event changes anything). ``first``, if given, is the day-0 version: ``intact``
    with the full effect of the event (as :meth:`.Hazards.apply` builds it)."""
    state = plan.state(0)
    version = first if first is not None else apply_effect(state, intact, counters, f"{event.label}: day 0")
    yield 0, version
    for k, day in enumerate(DAYS[1:], start=1):
        if day not in plan.repairs:
            continue
        nxt = plan.state(day)
        version = restore(version, intact, state, nxt, counters, f"{event.label}: day {day}")
        state = nxt
        yield k, version
