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
    #: Seed of the event's per-element draws (damage and repair times).
    seed: int = 0
    #: The stratum of the generator's discrete choices the event fell in (see :mod:`.sampling`):
    #: ``kind/zone/band`` or ``kind/inland/prefecture/band`` for earthquakes,
    #: ``typhoon/latitude-longitude-length`` for typhoons, ``kind/prefecture/anchor`` for snow and
    #: floods.
    stratum: str = ""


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
#: Share of the earthquakes that are scattered inland events outside the source regions.
INLAND_SHARE = 0.14
#: Gutenberg–Richter-like rate of the sampled magnitudes per unit (b-value 1.1 / ln 10 ≈ 0.48):
#: flatter than the b ≈ 1 of real catalogues, so strong earthquakes are deliberately oversampled.
MAGNITUDE_RATE = 1.1
#: Start box (latitude, longitude) and track length (km) of the sampled typhoons.
TYPHOON_LAT = (24.5, 30.5)
TYPHOON_LON = (124.5, 131.5)
TYPHOON_LENGTH = (500.0, 1500.0)
#: Strata of the typhoon parameters: latitude and longitude of the start, track length.
TYPHOON_SPLITS = (2, 3, 2)
#: Lower edges of the magnitude bands of the earthquake strata (the last band ends at the cap).
MAGNITUDE_BANDS = (6.0, 7.0, 8.0)


def anchors(pref: str) -> list[tuple[float, float]]:
    """The places snow and floods are centred on: the capital, then the other towns."""
    p = BY_NAME[pref]
    return [(p.lat, p.lon)] + [(t[1], t[2]) for t in p.towns]


def anchor_name(pref: str, index: int) -> str:
    p = BY_NAME[pref]
    return pref if index == 0 else p.towns[index - 1][0]


def band_of(magnitude: float) -> str:
    """The magnitude band of a stratum: ``M6`` (6.0–7.0), ``M7`` (7.0–8.0) or ``M8`` (8.0 and up)."""
    return f"M{int(max(lo for lo in MAGNITUDE_BANDS if magnitude >= lo))}"


def band_range(band: str, cap: float) -> tuple[float, float]:
    """Magnitude range of a band below the cap ``cap``."""
    lo = float(band[1:])
    upper = [edge for edge in MAGNITUDE_BANDS if edge > lo]
    return lo, min(cap, upper[0]) if upper else cap


def typhoon_stratum(lat: float, lon: float, length: float) -> str:
    """Typhoon stratum ``r-c-l``: row of the start latitude, column of its longitude and the
    track-length half (0 shorter)."""
    out = []
    for value, (lo, hi), n in zip(
        (lat, lon, length), (TYPHOON_LAT, TYPHOON_LON, TYPHOON_LENGTH), TYPHOON_SPLITS, strict=True
    ):
        out.append(min(n - 1, int((value - lo) / ((hi - lo) / n))))
    return "-".join(map(str, out))


def _uniforms(seed: int, name: str) -> tuple[float, float]:
    """Two independent uniform draws in [0, 1) for one event and one element."""
    h = hashlib.blake2b(f"{seed}|{name}".encode(), digest_size=16).digest()
    return int.from_bytes(h[:8], "little") / 2**64, int.from_bytes(h[8:], "little") / 2**64


def _magnitude(rng: random.Random, cap: float, rate: float = MAGNITUDE_RATE) -> float:
    """A magnitude from 6.0 to ``cap``: exponential (Gutenberg–Richter-like) truncated at ``cap``
    by inverting its distribution function, so there is no pile-up at the cap."""
    u = rng.random()
    return 6.0 - math.log(1.0 - u * (1.0 - math.exp(-rate * (cap - 6.0)))) / rate


def _banded_magnitude(rng: random.Random, lo: float, hi: float, rate: float = MAGNITUDE_RATE) -> float:
    """A magnitude of the same truncated exponential law conditioned on ``lo <= M < hi`` (inverse
    distribution function restricted to the band)."""
    u = rng.random()
    a, b = math.exp(-rate * (lo - 6.0)), math.exp(-rate * (hi - 6.0))
    return max(lo, min(6.0 - math.log(a - u * (a - b)) / rate, math.nextafter(hi, lo)))


def magnitude_density(m: float, cap: float, rate: float) -> float:
    """Density at ``m`` of the exponential magnitude law with ``rate`` truncated to [6, ``cap``]."""
    return rate * math.exp(-rate * (m - 6.0)) / (1.0 - math.exp(-rate * (cap - 6.0)))


def magnitude_share(lo: float, hi: float, cap: float, rate: float = MAGNITUDE_RATE) -> float:
    """Probability of ``lo <= M < hi`` under the truncated exponential law."""
    return (math.exp(-rate * (lo - 6.0)) - math.exp(-rate * (hi - 6.0))) / (1.0 - math.exp(-rate * (cap - 6.0)))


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
            if rng.random() < INLAND_SHARE:
                return self._inland(i, seed, rng, rng.choice(list(BY_NAME.values())).name)
            zone = rng.choices(QUAKE_ZONES, [q[5] for q in QUAKE_ZONES])[0]
            return self._zone(i, seed, rng, zone[0])
        if kind == "typhoon":
            return self._typhoon(i, seed, rng, (TYPHOON_LAT, TYPHOON_LON, TYPHOON_LENGTH))
        if kind == "snow":
            pref = rng.choice(SNOW_BELT)
            places = anchors(pref)
            return self._local(i, seed, rng, "snow", pref, places.index(rng.choice(places)))
        p = rng.choices(list(BY_NAME.values()), [q.population for q in BY_NAME.values()])[0]
        places = anchors(p.name)
        return self._local(i, seed, rng, "flood", p.name, places.index(rng.choice(places)))

    def draw(self, i: int, stratum: str, rng: random.Random) -> Event:
        """An event of the generator conditioned on its discrete choices falling in ``stratum``
        (see :func:`.sampling.strata`): the choices that define the stratum are fixed, every
        other parameter is drawn as in :meth:`sample`."""
        seed = rng.getrandbits(48)
        parts = stratum.split("/")
        if parts[0] == "earthquake":
            if parts[1] == "inland":
                return self._inland(i, seed, rng, parts[2], band_range(parts[3], INLAND_MAX_MAGNITUDE))
            cap = next(z[6] for z in QUAKE_ZONES if z[0] == parts[1])
            return self._zone(i, seed, rng, parts[1], band_range(parts[2], cap))
        if parts[0] == "typhoon":
            ranges = []
            for index, (lo, hi), n in zip(
                map(int, parts[1].split("-")), (TYPHOON_LAT, TYPHOON_LON, TYPHOON_LENGTH), TYPHOON_SPLITS, strict=True
            ):
                width = (hi - lo) / n
                ranges.append((lo + index * width, lo + (index + 1) * width))
            event = self._typhoon(i, seed, rng, (ranges[0], ranges[1], ranges[2]), stratum)
        elif parts[0] in ("snow", "flood"):
            names = [anchor_name(parts[1], k) for k in range(len(anchors(parts[1])))]
            event = self._local(i, seed, rng, parts[0], parts[1], names.index(parts[2]))
        else:
            raise ValueError(f"unknown stratum {stratum!r}")
        return event

    def _quake(self, i: int, seed: int, zone: str, lat: float, lon: float, magnitude: float, stratum: str) -> Event:
        radius = 18 * 2 ** (1.15 * (magnitude - 6))
        fp = Footprint("circle", lat, lon, radius)
        label = f"M{magnitude:.1f} earthquake near {self.nearest_place(lat, lon)} ({zone})"
        actions = self._realize(seed, "earthquake", fp, (magnitude - 6) / 3)
        return Event(i, "earthquake", label, magnitude, fp, actions, seed, stratum)

    def _inland(
        self, i: int, seed: int, rng: random.Random, pref: str, band: tuple[float, float] | None = None
    ) -> Event:
        p = BY_NAME[pref]
        lat, lon = p.lat + rng.gauss(0, 0.4), p.lon + rng.gauss(0, 0.4)
        m = _magnitude(rng, INLAND_MAX_MAGNITUDE) if band is None else _banded_magnitude(rng, *band)
        return self._quake(i, seed, "inland", lat, lon, m, f"earthquake/inland/{pref}/{band_of(m)}")

    def _zone(self, i: int, seed: int, rng: random.Random, name: str, band: tuple[float, float] | None = None) -> Event:
        z = next(q for q in QUAKE_ZONES if q[0] == name)
        lat, lon = z[1] + rng.gauss(0, z[3]), z[2] + rng.gauss(0, z[4])
        m = _magnitude(rng, z[6]) if band is None else _banded_magnitude(rng, *band)
        return self._quake(i, seed, name, lat, lon, m, f"earthquake/{name}/{band_of(m)}")

    def _typhoon(
        self,
        i: int,
        seed: int,
        rng: random.Random,
        ranges: tuple[tuple[float, float], tuple[float, float], tuple[float, float]],
        stratum: str | None = None,
    ) -> Event:
        """A typhoon whose start and track length are uniform in ``ranges``; a conditional draw
        passes its ``stratum`` (a value rounded onto a range edge must not move it to the next)."""
        lat, lon = rng.uniform(*ranges[0]), rng.uniform(*ranges[1])
        bearing = math.radians(rng.gauss(35, 12))
        length = rng.uniform(*ranges[2])
        lat2 = lat + length * math.cos(bearing) / 110.57
        lon2 = lon + length * math.sin(bearing) / (111.32 * math.cos(math.radians((lat + lat2) / 2)))
        intensity = rng.uniform(0.5, 1.0)
        fp = Footprint("band", lat, lon, rng.uniform(70, 160), lat2, lon2)
        start, end = self.nearest_place(lat, lon), self.nearest_place(lat2, lon2)
        label = f"Typhoon {start} → {end} (intensity {intensity:.2f})"
        actions = self._realize(seed, "typhoon", fp, intensity)
        stratum = stratum or f"typhoon/{typhoon_stratum(lat, lon, length)}"
        return Event(i, "typhoon", label, intensity, fp, actions, seed, stratum)

    def _local(self, i: int, seed: int, rng: random.Random, kind: str, pref: str, anchor: int) -> Event:
        """Heavy snow or a flood centred near an anchor (the capital or a town) of ``pref``."""
        lat, lon = anchors(pref)[anchor]
        if kind == "snow":
            lat, lon = lat + rng.gauss(0, 0.3), lon + rng.gauss(0, 0.3)
            intensity = rng.uniform(0.4, 1.0)
            fp = Footprint("circle", lat, lon, rng.uniform(80, 220))
            label = f"Heavy snow around {self.nearest_place(lat, lon)} (intensity {intensity:.2f})"
        else:
            lat, lon = lat + rng.gauss(0, 0.15), lon + rng.gauss(0, 0.15)
            intensity = rng.uniform(0.5, 1.0)
            fp = Footprint("circle", lat, lon, rng.uniform(15, 60))
            label = f"Flood near {self.nearest_place(lat, lon)} (intensity {intensity:.2f})"
        actions = self._realize(seed, kind, fp, intensity)
        return Event(i, kind, label, intensity, fp, actions, seed, f"{kind}/{pref}/{anchor_name(pref, anchor)}")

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
        return apply_effect(Hazards.effect(event, version), version, counters, event.label)


def apply_effect(effect: Effect, version: Version, counters: Counters, label: str) -> Version:
    """A branch of ``version`` with ``effect``: its sites removed (with their lanes), its failed
    lanes removed and its degraded lanes' capacity and transit time scaled (rounded down and up)."""
    ws = version.branch(counters)
    ws.remove_sites(effect.outages)
    ws.remove_lanes(effect.failed)
    updates: list[tuple[str, str, int | None, int | None]] = []
    for a in effect.degraded:
        u, v = a.lane
        updates.append((u, v, math.floor(ws.capacity(u, v) * a.capacity), math.ceil(ws.minutes(u, v) * a.minutes)))
    ws.set_lanes(updates)
    return ws.commit(label)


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
