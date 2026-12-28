"""The versioned two-layer network of the lab.

Chronograph stores one integer weight per edge, so the lab keeps two lineages in lockstep:

* the **capacity layer** (directed; weights in pallets per day): every lane is a pair of opposite
  arcs, a virtual source ``SRC`` has an arc to each plant with its production, every delivery
  point has an arc to a virtual sink ``SINK`` with its demand, and the maximum ``SRC``–``SINK``
  flow is the volume the network can deliver. Lanes into a receive-only region (Okinawa) have a
  single inbound arc, so the flow cannot route mainland freight *through* the island;
* the **time layer** (undirected; weights in minutes): ``SRC`` is linked to the plants at zero
  cost, so the shortest distance from ``SRC`` is the replenishment lead time from the nearest
  plant. It also serves as the physical view for structural analysis.

A :class:`Version` pairs one snapshot of each layer; :class:`Workspace` applies every physical edit
(lanes and sites) to both layers and commits them together, so both lineages always describe the
same physical network. The :class:`Registry` remembers the geometry of every site and lane that
appears in any version, which the hazard model needs to decide what an event destroys.
"""

from __future__ import annotations

import math
import random
import sys
from collections.abc import Iterable
from dataclasses import dataclass, field

import chronograph as cg

from .geography import BY_NAME, PLANTS, PREFECTURES, TRUNK, distance_km

SRC = "SRC"
SINK = "SINK"

LinkKey = tuple[str, str]

#: Speed (km/h) and fixed handling time (minutes) per lane kind.
SPEED: dict[str, tuple[float, int]] = {
    "road": (70.0, 0),
    "fixed": (60.0, 15),
    "sea": (28.0, 180),
    "feeder": (45.0, 15),
    "ring": (45.0, 15),
    "last": (30.0, 10),
}
#: Trunk capacity relative to an expressway between the same prefectures.
TRUNK_FACTOR: dict[str, float] = {"road": 1.0, "fixed": 1.0, "sea": 0.5}


#: Regions that only receive freight over their links to other prefectures (no outbound arc).
RECEIVE_ONLY = frozenset({"Okinawa"})


def key(u: str, v: str) -> LinkKey:
    """Canonical key of the undirected lane ``u``–``v``."""
    return (u, v) if u <= v else (v, u)


def prefecture(site: str) -> str:
    """Prefecture encoded in a site ID (``hub:Tokyo``, ``pt:Tokyo:003`` …); ``""`` for others."""
    parts = site.split(":")
    return parts[1] if len(parts) > 1 else ""


def arcs(u: str, v: str) -> list[LinkKey]:
    """Arcs of the lane ``u``–``v`` in the capacity layer (the first one carries its capacity)."""
    pu, pv = prefecture(u), prefecture(v)
    if pu != pv and pv in RECEIVE_ONLY:
        return [(u, v)]
    if pu != pv and pu in RECEIVE_ONLY:
        return [(v, u)]
    return [(u, v), (v, u)]


@dataclass(frozen=True)
class Site:
    """A physical node: a prefectural hub, a depot, a delivery point or a port."""

    id: str
    kind: str
    pref: str
    lat: float
    lon: float
    demand: int = 0


@dataclass(frozen=True)
class Link:
    """Geometry of a physical lane (its weights live in the versions)."""

    u: str
    v: str
    kind: str


@dataclass
class Registry:
    """Every site and lane that exists in any version of the lab."""

    sites: dict[str, Site] = field(default_factory=dict)
    links: dict[LinkKey, Link] = field(default_factory=dict)

    def add_site(self, site: Site) -> None:
        self.sites.setdefault(site.id, site)

    def add_link(self, u: str, v: str, kind: str) -> LinkKey:
        k = key(u, v)
        self.links.setdefault(k, Link(k[0], k[1], kind))
        return k

    def minutes(self, u: str, v: str, kind: str) -> int:
        a, b = self.sites[u], self.sites[v]
        speed, handling = SPEED[kind]
        km = distance_km(a.lat, a.lon, b.lat, b.lon) * (1.0 if kind == "sea" else 1.25)
        return max(1, round(km / speed * 60 + handling))


@dataclass
class Counters:
    """Bookkeeping of the version graph the lab creates."""

    commits: int = 0
    merges: int = 0
    conflicts: int = 0


@dataclass(frozen=True)
class Version:
    """One version of the network: a snapshot of each layer, committed together."""

    label: str
    cap: cg.Snapshot
    time: cg.Snapshot

    def branch(self, counters: Counters) -> Workspace:
        return Workspace(self, counters)

    def has_lane(self, u: str, v: str) -> bool:
        return self.time.has_edge(u, v)

    def capacity(self, u: str, v: str) -> int:
        return self.cap.weight(*arcs(u, v)[0])

    def demand(self) -> dict[str, int]:
        """Delivery point → demand (the arcs into ``SINK``)."""
        return dict(self.cap.predecessors(SINK))


class Workspace:
    """Edits applied to both layers at once; :meth:`commit` freezes them as a :class:`Version`."""

    def __init__(self, base: Version, counters: Counters) -> None:
        #: The version this workspace branched from (workspaces cannot list neighbors; read them
        #: from the base snapshots).
        self.base = base
        self.cap = base.cap.branch()
        self.time = base.time.branch()
        self.counters = counters

    def add_sites(self, ids: Iterable[str]) -> None:
        ids = list(ids)
        self.cap.add_nodes(ids)
        self.time.add_nodes(ids)

    def remove_sites(self, ids: Iterable[str]) -> None:
        ids = [i for i in ids if self.cap.has_node(i)]
        self.cap.remove_nodes(ids)
        self.time.remove_nodes(ids)

    def has_lane(self, u: str, v: str) -> bool:
        return self.time.has_edge(u, v)

    def capacity(self, u: str, v: str) -> int:
        return self.cap.weight(*arcs(u, v)[0])

    def minutes(self, u: str, v: str) -> int:
        return self.time.weight(u, v)

    def add_lanes(self, lanes: Iterable[tuple[str, str, int, int]]) -> None:
        """Adds lanes ``(u, v, capacity, minutes)`` to both layers."""
        lanes = list(lanes)
        self.cap.add_edges([(a, b, c) for u, v, c, _ in lanes for a, b in arcs(u, v)])
        self.time.add_edges([(u, v, m) for u, v, _, m in lanes])

    def remove_lanes(self, keys: Iterable[LinkKey]) -> None:
        keys = [k for k in keys if self.time.has_edge(*k)]
        self.cap.remove_edges([arc for k in keys for arc in arcs(*k)])
        self.time.remove_edges(keys)

    def set_lanes(self, updates: Iterable[tuple[str, str, int | None, int | None]]) -> None:
        """Sets the capacity and/or the transit time of existing lanes (``None`` keeps it)."""
        updates = list(updates)
        self.cap.set_weights([(a, b, c) for u, v, c, _ in updates if c is not None for a, b in arcs(u, v)])
        self.time.set_weights([(u, v, m) for u, v, _, m in updates if m is not None])

    def set_supply(self, hub: str, capacity: int) -> None:
        """Production available at ``hub``: the ``SRC`` arc (capacity layer, zero cost in time)."""
        if self.cap.has_edge(SRC, hub):
            self.cap.set_weight(SRC, hub, capacity)
        else:
            self.cap.add_edge(SRC, hub, capacity)
            self.time.add_edge(SRC, hub, 0)

    def set_demand(self, point: str, demand: int) -> None:
        self.cap.set_weight(point, SINK, demand)

    def commit(self, label: str, *, timestamp: int | None = None) -> Version:
        self.counters.commits += 2
        return Version(label, self.cap.commit(label, timestamp=timestamp), self.time.commit(label, timestamp=timestamp))


def merge(ours: Version, theirs: Version, label: str, counters: Counters) -> Version:
    """Three-way merge of both layers (``MergeConflictError`` from either layer propagates)."""
    try:
        cap = cg.merge(ours.cap, theirs.cap, label)
        time = cg.merge(ours.time, theirs.time, label)
    except cg.MergeConflictError:
        counters.conflicts += 1
        raise
    counters.merges += 1
    counters.commits += 2
    return Version(label, cap, time)


def hub(pref: str) -> str:
    return f"hub:{pref}"


@dataclass
class Network:
    """The generated root version and what the rest of the lab needs to know about it."""

    root: Version
    registry: Registry
    points: dict[str, Site]
    total_demand: int
    production: dict[str, int]
    trunk_scale: float


def _jitter(rng: random.Random, lat: float, lon: float, sigma: float) -> tuple[float, float]:
    return lat + rng.gauss(0.0, sigma), lon + rng.gauss(0.0, sigma / math.cos(math.radians(lat)))


def check_density(density: float) -> None:
    """``ValueError`` unless ``density`` is a positive finite number; ``True`` is none, and neither is
    an ``int`` beyond the largest ``float``."""
    number = isinstance(density, int | float) and not isinstance(density, bool)
    if not (number and 0 < density <= sys.float_info.max):
        raise ValueError(f"density must be a positive finite number, got {density!r}")


def generate(seed: int = 7, *, density: float = 1.0) -> tuple[Network, Counters]:
    """Builds the root version: hubs, depots, delivery points, trunk and local lanes, plants.

    ``density`` scales the number of delivery points (1.0: about 1,300), a positive finite number
    (``ValueError``); every prefecture has between 5 and 90. Trunk capacities are calibrated so that
    the intact network serves all demand with 25% headroom.
    """
    check_density(density)
    rng = random.Random(seed)
    reg = Registry()
    counters = Counters()
    points: dict[str, Site] = {}
    local: list[tuple[str, str, str, int]] = []  # (u, v, kind, capacity)
    for p in PREFECTURES:
        reg.add_site(Site(hub(p.name), "hub", p.name, p.lat, p.lon))
        depots: list[Site] = []
        for town, lat, lon in p.towns:
            depot = Site(f"depot:{p.name}:{town}", "depot", p.name, lat, lon)
            reg.add_site(depot)
            depots.append(depot)
        anchors = [(p.lat, p.lon, 2.5)] + [(t[1], t[2], 1.0) for t in p.towns]
        count = max(5, round(min(90.0, (4 + 9 * p.population) * density)))
        demand_total = round(p.population * 500)
        sigma = 0.05 + 0.02 * math.sqrt(p.population)
        weights = [a[2] for a in anchors]
        for i in range(count):
            a = rng.choices(anchors, weights)[0]
            lat, lon = _jitter(rng, a[0], a[1], sigma)
            demand = max(1, round(demand_total / count * rng.uniform(0.6, 1.4)))
            pt = Site(f"pt:{p.name}:{i:03d}", "point", p.name, round(lat, 4), round(lon, 4), demand)
            reg.add_site(pt)
            points[pt.id] = pt
        # Each point links to its two nearest local facilities (the hub or a depot).
        facilities = [reg.sites[hub(p.name)], *depots]
        primary: dict[str, int] = {f.id: 0 for f in facilities}
        for pt in (s for s in points.values() if s.pref == p.name):
            near = sorted(facilities, key=lambda f: distance_km(pt.lat, pt.lon, f.lat, f.lon))[:2]
            primary[near[0].id] += pt.demand
            for f in near:
                local.append((pt.id, f.id, "last", 2 * pt.demand + 5))
        for depot in depots:
            local.append((depot.id, hub(p.name), "feeder", round(1.6 * primary[depot.id]) + 50))
        if len(depots) >= 2:
            done: set[LinkKey] = set()
            for depot in depots:
                other = min(
                    (d for d in depots if d.id != depot.id),
                    key=lambda d: distance_km(depot.lat, depot.lon, d.lat, d.lon),
                )
                k = key(depot.id, other.id)
                if k not in done:
                    done.add(k)
                    feeder = (primary[depot.id] + primary[other.id]) * 0.8
                    local.append((depot.id, other.id, "ring", round(feeder) + 30))
    total_demand = sum(s.demand for s in points.values())
    production = {hub(name): round(share * 1.15 * total_demand) for name, share in PLANTS}
    trunk_base = {
        key(hub(a), hub(b)): (kind, TRUNK_FACTOR[kind] * 350 * (BY_NAME[a].population + BY_NAME[b].population) ** 0.8)
        for a, b, kind in TRUNK
    }
    for (u, v), (kind, _) in trunk_base.items():
        reg.add_link(u, v, kind)
    for u, v, kind, _ in local:
        reg.add_link(u, v, kind)

    def build(scale: float) -> Version:
        physical = [(u, v, max(1, round(base * scale))) for (u, v), (_, base) in trunk_base.items()]
        physical += [(u, v, c) for u, v, _, c in local]
        g = cg.Graph(directed=True)
        g.add_nodes([SRC, SINK, *reg.sites])
        g.add_edges([(a, b, c) for u, v, c in physical for a, b in arcs(u, v)])
        g.add_edges([(SRC, h, c) for h, c in production.items()])
        g.add_edges([(pt.id, SINK, pt.demand) for pt in points.values()])
        t = cg.Graph(directed=False)
        t.add_nodes([SRC, *reg.sites])
        t.add_edges([(u, v, reg.minutes(u, v, reg.links[key(u, v)].kind)) for u, v, _ in physical])
        t.add_edges([(SRC, h, 0) for h in production])
        counters.commits += 2
        return Version("2025 Q1", g.commit("2025 Q1: generated network"), t.commit("2025 Q1: generated network"))

    # Smallest power-of-1.25 scale that serves all demand, then 25% headroom.
    scale = 0.25
    while cg.max_flow(build(scale).cap, SRC, SINK).value < total_demand:
        scale *= 1.25
    scale *= 1.25
    root = build(scale)
    return Network(root, reg, points, total_demand, production, scale), counters
