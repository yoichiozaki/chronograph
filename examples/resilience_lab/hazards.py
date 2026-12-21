"""Synthetic natural-hazard events and their effect on a version of the network.

An :class:`Event` is sampled once (type, footprint, intensity) and *realized* once against the
registry of every site and lane that exists in any version: each element inside the footprint
fails, degrades or survives according to a deterministic pseudo-random draw keyed by the event and
the element. Applying the event to a version then keeps the actions whose element exists in that
version. The same event therefore hits the same lanes in every plan or quarter that contains them
(common random numbers), so differences between plans come from the plans, not from noise.

All frequencies, footprints and damage probabilities are synthetic.
"""

from __future__ import annotations

import hashlib
import math
import random
from collections import defaultdict
from dataclasses import dataclass

from .geography import BY_NAME, distance_km, segment_distance_km, segments_distance_km
from .network import Counters, LinkKey, Registry, Version

CELL = 1.0  # degrees per spatial-index cell


@dataclass(frozen=True)
class Footprint:
    """A circle (``radius_km`` around ``lat``/``lon``) or a band (``half_width_km`` around the
    segment from ``lat``/``lon`` to ``lat2``/``lon2``)."""

    shape: str
    lat: float
    lon: float
    radius_km: float
    lat2: float = 0.0
    lon2: float = 0.0


@dataclass(frozen=True)
class Action:
    """``outage`` of a site, ``fail`` of a lane, or ``degrade`` of a lane (capacity and transit
    time multiplied by the factors)."""

    op: str
    site: str = ""
    lane: LinkKey = ("", "")
    capacity: float = 1.0
    minutes: float = 1.0


@dataclass(frozen=True)
class Event:
    id: int
    kind: str
    label: str
    severity: float
    footprint: Footprint
    actions: tuple[Action, ...]


@dataclass(frozen=True)
class Effect:
    """The changes an event makes to one version, in the order of its actions: the sites that go
    down (each with every lane incident to it), the lanes that fail and the lanes that degrade.
    Actions on elements the version does not have, and lane actions on a lane of a site that goes
    down, change nothing and are left out."""

    outages: tuple[str, ...]
    failed: tuple[LinkKey, ...]
    degraded: tuple[Action, ...]


#: Earthquake source regions: (name, lat, lon, sd lat, sd lon, weight, maximum magnitude).
QUAKE_ZONES: tuple[tuple[str, float, float, float, float, float, float], ...] = (
    ("Nankai Trough", 33.2, 135.0, 0.4, 2.0, 0.24, 9.1),
    ("Tokyo inland", 35.7, 139.7, 0.25, 0.25, 0.18, 7.5),
    ("Tohoku offshore", 38.6, 142.2, 0.8, 0.5, 0.18, 9.0),
    ("Hokkaido east", 42.6, 144.0, 0.5, 1.0, 0.08, 8.8),
    ("Kyushu", 32.8, 130.8, 0.3, 0.3, 0.10, 7.3),
    ("Noto", 37.2, 136.9, 0.3, 0.3, 0.08, 7.6),
)
#: Maximum magnitude of the scattered inland earthquakes outside the source regions.
INLAND_MAX_MAGNITUDE = 7.3
SNOW_BELT = (
    "Hokkaido",
    "Aomori",
    "Akita",
    "Iwate",
    "Yamagata",
    "Niigata",
    "Toyama",
    "Ishikawa",
    "Fukui",
    "Nagano",
    "Gifu",
    "Tottori",
    "Shimane",
)
KINDS: tuple[tuple[str, float], ...] = (("earthquake", 0.30), ("typhoon", 0.35), ("snow", 0.20), ("flood", 0.15))


def _uniforms(seed: int, name: str) -> tuple[float, float]:
    """Two independent uniform draws in [0, 1) for one event and one element."""
    h = hashlib.blake2b(f"{seed}|{name}".encode(), digest_size=16).digest()
    return int.from_bytes(h[:8], "little") / 2**64, int.from_bytes(h[8:], "little") / 2**64


def _magnitude(rng: random.Random, cap: float, rate: float = 1.1) -> float:
    """A magnitude from 6.0 to ``cap``: exponential (Gutenberg–Richter-like) truncated at ``cap``
    by inverting its distribution function, so there is no pile-up at the cap."""
    u = rng.random()
    return 6.0 - math.log(1.0 - u * (1.0 - math.exp(-rate * (cap - 6.0)))) / rate


class Hazards:
    """Samples events and realizes them against a :class:`Registry` (spatially indexed)."""

    def __init__(self, registry: Registry) -> None:
        self.registry = registry
        self.site_cells: dict[tuple[int, int], list[str]] = defaultdict(list)
        self.link_cells: dict[tuple[int, int], list[LinkKey]] = defaultdict(list)
        for site in registry.sites.values():
            self.site_cells[self._cell(site.lat, site.lon)].append(site.id)
        for k in registry.links:
            a, b = registry.sites[k[0]], registry.sites[k[1]]
            for cell in self._cells(min(a.lat, b.lat), max(a.lat, b.lat), min(a.lon, b.lon), max(a.lon, b.lon)):
                self.link_cells[cell].append(k)
        self.places = [
            (s.lat, s.lon, s.id.split(":")[-1]) for s in registry.sites.values() if s.kind in ("hub", "depot")
        ]

    @staticmethod
    def _cell(lat: float, lon: float) -> tuple[int, int]:
        return math.floor(lat / CELL), math.floor(lon / CELL)

    def _cells(self, lat0: float, lat1: float, lon0: float, lon1: float) -> list[tuple[int, int]]:
        (a, b), (c, d) = self._cell(lat0, lon0), self._cell(lat1, lon1)
        return [(i, j) for i in range(a, c + 1) for j in range(b, d + 1)]

    def nearest_place(self, lat: float, lon: float) -> str:
        return min(self.places, key=lambda p: distance_km(lat, lon, p[0], p[1]))[2]

    # -- sampling -------------------------------------------------------------------------------

    def sample(self, count: int, seed: int) -> list[Event]:
        rng = random.Random(seed)
        kinds, weights = zip(*KINDS, strict=True)
        return [self._event(i, rng.choices(kinds, weights)[0], rng) for i in range(count)]

    def _event(self, i: int, kind: str, rng: random.Random) -> Event:
        seed = rng.getrandbits(48)
        if kind == "earthquake":
            if rng.random() < 0.14:
                p = rng.choice(list(BY_NAME.values()))
                zone, lat, lon = "inland", p.lat + rng.gauss(0, 0.4), p.lon + rng.gauss(0, 0.4)
                cap = INLAND_MAX_MAGNITUDE
            else:
                z = rng.choices(QUAKE_ZONES, [q[5] for q in QUAKE_ZONES])[0]
                zone, lat, lon = z[0], z[1] + rng.gauss(0, z[3]), z[2] + rng.gauss(0, z[4])
                cap = z[6]
            magnitude = _magnitude(rng, cap)
            radius = 18 * 2 ** (1.15 * (magnitude - 6))
            fp = Footprint("circle", lat, lon, radius)
            label = f"M{magnitude:.1f} earthquake near {self.nearest_place(lat, lon)} ({zone})"
            return Event(i, kind, label, magnitude, fp, self._realize(seed, kind, fp, (magnitude - 6) / 3))
        if kind == "typhoon":
            lat, lon = rng.uniform(24.5, 30.5), rng.uniform(124.5, 131.5)
            bearing = math.radians(rng.gauss(35, 12))
            length = rng.uniform(500, 1500)
            lat2 = lat + length * math.cos(bearing) / 110.57
            lon2 = lon + length * math.sin(bearing) / (111.32 * math.cos(math.radians((lat + lat2) / 2)))
            intensity = rng.uniform(0.5, 1.0)
            fp = Footprint("band", lat, lon, rng.uniform(70, 160), lat2, lon2)
            start, end = self.nearest_place(lat, lon), self.nearest_place(lat2, lon2)
            label = f"Typhoon {start} → {end} (intensity {intensity:.2f})"
            return Event(i, kind, label, intensity, fp, self._realize(seed, kind, fp, intensity))
        if kind == "snow":
            p = BY_NAME[rng.choice(SNOW_BELT)]
            anchors = [(p.lat, p.lon)] + [(t[1], t[2]) for t in p.towns]
            lat, lon = rng.choice(anchors)
            lat, lon = lat + rng.gauss(0, 0.3), lon + rng.gauss(0, 0.3)
            intensity = rng.uniform(0.4, 1.0)
            fp = Footprint("circle", lat, lon, rng.uniform(80, 220))
            label = f"Heavy snow around {self.nearest_place(lat, lon)} (intensity {intensity:.2f})"
            return Event(i, kind, label, intensity, fp, self._realize(seed, kind, fp, intensity))
        p = rng.choices(list(BY_NAME.values()), [q.population for q in BY_NAME.values()])[0]
        anchors = [(p.lat, p.lon)] + [(t[1], t[2]) for t in p.towns]
        lat, lon = rng.choice(anchors)
        lat, lon = lat + rng.gauss(0, 0.15), lon + rng.gauss(0, 0.15)
        intensity = rng.uniform(0.5, 1.0)
        fp = Footprint("circle", lat, lon, rng.uniform(15, 60))
        label = f"Flood near {self.nearest_place(lat, lon)} (intensity {intensity:.2f})"
        return Event(i, "flood", label, intensity, fp, self._realize(seed, "flood", fp, intensity))

    # -- realization ----------------------------------------------------------------------------

    def _candidates(self, fp: Footprint) -> tuple[set[str], set[LinkKey]]:
        pad_lat = fp.radius_km / 110.57
        lats, lons = (
            [fp.lat, fp.lat2 if fp.shape == "band" else fp.lat],
            [fp.lon, fp.lon2 if fp.shape == "band" else fp.lon],
        )
        pad_lon = fp.radius_km / (111.32 * math.cos(math.radians(max(abs(x) for x in lats))))
        cells = self._cells(min(lats) - pad_lat, max(lats) + pad_lat, min(lons) - pad_lon, max(lons) + pad_lon)
        sites = {s for c in cells for s in self.site_cells.get(c, ())}
        links = {k for c in cells for k in self.link_cells.get(c, ())}
        return sites, links

    def _site_distance(self, fp: Footprint, lat: float, lon: float) -> float:
        if fp.shape == "circle":
            return distance_km(fp.lat, fp.lon, lat, lon)
        return segment_distance_km(lat, lon, (fp.lat, fp.lon), (fp.lat2, fp.lon2))

    def _link_distance(self, fp: Footprint, k: LinkKey) -> float:
        a, b = self.registry.sites[k[0]], self.registry.sites[k[1]]
        pa, pb = (a.lat, a.lon), (b.lat, b.lon)
        if fp.shape == "circle":
            return segment_distance_km(fp.lat, fp.lon, pa, pb)
        return segments_distance_km(pa, pb, (fp.lat, fp.lon), (fp.lat2, fp.lon2))

    def _realize(self, seed: int, kind: str, fp: Footprint, intensity: float) -> tuple[Action, ...]:
        sites, links = self._candidates(fp)
        actions: list[Action] = []
        reg = self.registry
        for sid in sorted(sites):
            site = reg.sites[sid]
            if site.kind not in ("hub", "depot"):
                continue
            d = self._site_distance(fp, site.lat, site.lon)
            if d >= fp.radius_km:
                continue
            x = 1 - d / fp.radius_km
            u, _ = _uniforms(seed, sid)
            if kind == "earthquake" and intensity >= 0.43:
                p = (0.35 if site.kind == "hub" else 0.45) * x * x * intensity * 2
            elif kind == "flood" and site.kind == "depot":
                p = 0.25 * intensity * x
            else:
                p = 0.0
            if u < p:
                actions.append(Action("outage", site=sid))
        for k in sorted(links):
            d = self._link_distance(fp, k)
            if d >= fp.radius_km:
                continue
            x = 1 - d / fp.radius_km
            lane = reg.links[k].kind
            u, v = _uniforms(seed, f"{k[0]}|{k[1]}")
            fail, degrade, cap, minutes = _damage(kind, lane, x, intensity)
            if u < fail:
                actions.append(Action("fail", lane=k))
            elif v < degrade:
                actions.append(Action("degrade", lane=k, capacity=cap, minutes=minutes))
        return tuple(actions)

    # -- application ----------------------------------------------------------------------------

    @staticmethod
    def effect(event: Event, version: Version) -> Effect:
        """What ``event`` changes in ``version`` (see :class:`Effect`); :meth:`apply` makes exactly
        these changes, and the report replays them."""
        outages = tuple(a.site for a in event.actions if a.op == "outage" and version.cap.has_node(a.site))
        down = set(outages)

        def changes(a: Action) -> bool:
            return version.has_lane(*a.lane) and down.isdisjoint(a.lane)

        failed = tuple(a.lane for a in event.actions if a.op == "fail" and changes(a))
        degraded = tuple(a for a in event.actions if a.op == "degrade" and changes(a))
        return Effect(outages, failed, degraded)

    @staticmethod
    def apply(event: Event, version: Version, counters: Counters) -> Version:
        """The version after the event: a branch of ``version`` with the event's
        :meth:`effect`."""
        effect = Hazards.effect(event, version)
        ws = version.branch(counters)
        ws.remove_sites(effect.outages)
        ws.remove_lanes(effect.failed)
        updates: list[tuple[str, str, int | None, int | None]] = []
        for a in effect.degraded:
            u, v = a.lane
            updates.append((u, v, math.floor(ws.capacity(u, v) * a.capacity), math.ceil(ws.minutes(u, v) * a.minutes)))
        ws.set_lanes(updates)
        return ws.commit(event.label)


def _damage(kind: str, lane: str, x: float, intensity: float) -> tuple[float, float, float, float]:
    """(fail probability, degrade probability, capacity factor, time factor) for one lane at
    relative closeness ``x`` (1 at the centre, 0 at the edge of the footprint)."""
    trunk = lane in ("road", "fixed")
    if kind == "earthquake":
        s = min(1.0, 0.35 + intensity)
        if trunk:
            return min(0.95, (0.85 if lane == "fixed" else 0.7) * s * x**0.7), 0.6 * x, 0.5, 1.8
        if lane == "sea":
            return 0.3 * s * x, 0.3 * x, 0.6, 1.5
        return (0.45 if lane in ("feeder", "ring") else 0.35) * s * x, 0.4 * x, 0.6, 1.6
    if kind == "typhoon":
        if lane == "sea":
            return 0.9 * intensity, 0.0, 1.0, 1.0
        if trunk:
            return 0.12 * intensity * x, 0.7 * intensity * x, 0.6, 1.5
        return 0.15 * intensity * x, 0.3 * x, 0.8, 1.4
    if kind == "snow":
        if trunk:
            return 0.12 * intensity * x, 0.85 * intensity * x, 0.5, 2.2
        if lane == "sea":
            return 0.0, 0.4, 1.0, 1.3
        return 0.0, 0.6 * intensity * x, 0.7, 1.6
    # flood
    if lane == "sea":
        return 0.0, 0.0, 1.0, 1.0
    if trunk:
        return 0.25 * intensity * x, 0.4 * x, 0.6, 1.5
    return 0.6 * intensity * x, 0.3 * x, 0.6, 1.5
