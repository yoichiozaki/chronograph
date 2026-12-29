"""A network that never holds still: every link change is a version, and the routes are exact in all.

4,408 satellites in the first-generation Starlink shells fly over 120 cities. About 1,700 times per
second, one rises or sets over a city, or the latency of a link crosses to the next multiple of
20 µs. This example commits every such event and moves a route table along. It measures what a
table is worth that is only refreshed now and then, and goes back to an earlier version to see how
many satellites can fail before the cities lose each other.

The Constellation demo (https://yoichiozaki.github.io/chronograph/demo/constellation/) runs the same
network in the browser, event by event: ``--fingerprint`` prints what its tests compare.

    python examples/constellation.py [--seconds 30] [--source Tokyo]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import random
import sys
import time
from collections.abc import Iterator, Sequence
from pathlib import Path
from typing import NamedTuple

import chronograph as cg

EARTH_RADIUS = 6371.0  # km
GRAVITY = 398600.4418  # the Earth's gravitational parameter, km^3/s^2
SPIN = 7.2921159e-5  # the Earth's rotation, rad/s
LIGHT = 0.299792458  # km/µs
PRECISION = 20  # latencies are multiples of this many µs
STEP = 250_000  # µs between the positions that events are computed from
MIN_ELEVATION = 25.0  # degrees above a city's horizon
REFRESH = 80  # steps until the satellites near a city are looked up again
TOP_SPEED = 9.0  # km/s relative to the ground, faster than any satellite
STRETCH = 10_000_000  # µs until a new history begins
APPEARS, CHANGES, DISAPPEARS = 1, 2, 3
CITIES = Path(__file__).resolve().parents[1] / "site" / "demo" / "constellation" / "earth.json"

Position = tuple[float, float, float]


class Shell(NamedTuple):
    """Satellites at one altitude. `phase` offsets neighboring planes by 360° / (planes * slots);
    `across` tells whether lasers reach the next plane."""

    altitude: float
    inclination: float
    planes: int
    slots: int
    phase: int
    across: bool


# Authorized by the FCC in April 2021, except for the phases, which are not public. The planes of
# the polar shells are 60° and 90° apart, so far that the Earth is in between.
SHELLS = [
    Shell(550, 53, 72, 22, 17, True),
    Shell(540, 53.2, 72, 22, 17, True),
    Shell(570, 70, 36, 20, 11, True),
    Shell(560, 97.6, 6, 58, 3, False),
    Shell(560, 97.6, 4, 43, 1, False),
]


class City(NamedTuple):
    name: str
    latitude: float
    longitude: float


class Event(NamedTuple):
    time: int  # µs
    kind: int
    a: str
    b: str
    latency: int  # µs one way; 0 when the link disappears


def distance(p: Position, q: Position) -> float:
    dx, dy, dz = p[0] - q[0], p[1] - q[1], p[2] - q[2]
    return math.sqrt(dx * dx + dy * dy + dz * dz)


def rounded(km: float) -> int:
    return math.floor(km / LIGHT / PRECISION + 0.5) * PRECISION


class Constellation:
    """The network as a function of time: satellites on circular orbits, cities on the turning Earth."""

    def __init__(self, cities: Sequence[City], shells: Sequence[Shell] = tuple(SHELLS)) -> None:
        self.cities = cities
        self.shells = shells
        self.satellites: list[str] = []
        self.shell_of: list[int] = []
        self.plane_of: list[int] = []
        self.node_angle: list[float] = []
        self.slot_angle: list[float] = []
        # Laser links: to the next satellite of the plane, and to the same slot of the next plane.
        self.along_plane: list[tuple[int, int]] = []
        self.across_planes: list[tuple[int, int]] = []
        for number, (_, _, planes, slots, phase, across) in enumerate(shells):
            first, first_plane = len(self.satellites), len(self.node_angle)
            for p in range(planes):
                self.node_angle.append((2 * math.pi * p) / planes)
                neighbor, shift = (p + 1, 0) if p + 1 < planes else (0, phase)
                for s in range(slots):
                    satellite = first + p * slots + s
                    self.satellites.append(f"S{number + 1}-{p:02}-{s:02}")
                    self.shell_of.append(number)
                    self.plane_of.append(first_plane + p)
                    self.slot_angle.append((2 * math.pi * s) / slots + (2 * math.pi * phase * p) / (planes * slots))
                    self.along_plane.append((satellite, first + p * slots + (s + 1) % slots))
                    if across:
                        self.across_planes.append((satellite, first + neighbor * slots + (s + shift) % slots))
        radians = math.pi / 180
        self.ground = [
            (
                EARTH_RADIUS * math.cos(c.latitude * radians) * math.cos(c.longitude * radians),
                EARTH_RADIUS * math.cos(c.latitude * radians) * math.sin(c.longitude * radians),
                EARTH_RADIUS * math.sin(c.latitude * radians),
            )
            for c in cities
        ]
        self.radius = [EARTH_RADIUS + s.altitude for s in shells]
        self.rate = [math.sqrt(GRAVITY / (r * r * r)) for r in self.radius]
        self.tilt = [(math.cos(s.inclination * radians), math.sin(s.inclination * radians)) for s in shells]
        horizontal = EARTH_RADIUS * math.cos(MIN_ELEVATION * radians)
        vertical = EARTH_RADIUS * math.sin(MIN_ELEVATION * radians)
        self.reach = [math.sqrt(r * r - horizontal * horizontal) - vertical for r in self.radius]

    def positions(self, seconds: float) -> list[Position]:
        """All satellites in km relative to the turning Earth."""
        turned = [angle - SPIN * seconds for angle in self.node_angle]
        cos_node, sin_node = [math.cos(a) for a in turned], [math.sin(a) for a in turned]
        travelled = [rate * seconds for rate in self.rate]
        out = []
        for shell, plane, slot in zip(self.shell_of, self.plane_of, self.slot_angle, strict=True):
            angle = slot + travelled[shell]
            along, up = math.cos(angle), math.sin(angle)
            flat, r = up * self.tilt[shell][0], self.radius[shell]
            c, s = cos_node[plane], sin_node[plane]
            out.append((r * (c * along - s * flat), r * (s * along + c * flat), r * (up * self.tilt[shell][1])))
        return out

    def near(self, place: Position, positions: list[Position], margin: float = 0.0) -> list[int]:
        """The satellites within a city's reach plus `margin` km."""
        limits = [(reach + margin) ** 2 for reach in self.reach]
        x, y, z = place
        return [
            i
            for i, (px, py, pz) in enumerate(positions)
            if (px - x) * (px - x) + (py - y) * (py - y) + (pz - z) * (pz - z) <= limits[self.shell_of[i]]
        ]

    def links(self, step: int) -> list[tuple[str, str, int]]:
        """Every link at the start of a step with its latency."""
        positions = self.positions(step * STEP / 1e6)
        name = self.satellites
        out = [
            (name[a], name[b], rounded(distance(positions[a], positions[b])))
            for a, b in self.along_plane + self.across_planes
        ]
        for city, place in zip(self.cities, self.ground, strict=True):
            for i in self.near(place, positions):
                out.append((city.name, name[i], rounded(distance(positions[i], place))))
        return out

    def events(self, step: int = 0) -> Iterator[list[Event]]:
        """The events of one step after the other, each step in the order of time."""
        before = self.positions(step * STEP / 1e6)
        near: list[list[int]] = []
        while True:
            after = self.positions((step + 1) * STEP / 1e6)
            if not near or step % REFRESH == 0:
                margin = TOP_SPEED * (REFRESH + 1) * STEP / 1e6
                near = [self.near(place, before, margin) for place in self.ground]
            yield self.between(step, before, after, near)
            before, step = after, step + 1

    def between(self, step: int, before: list[Position], after: list[Position], near: list[list[int]]) -> list[Event]:
        """What happens while the satellites move from `before` to `after` in one step."""
        events: list[Event] = []
        name = self.satellites

        def at(done: float) -> int:
            """The first microsecond after the fraction `done` of the step has passed."""
            return step * STEP + max(1, min(STEP, math.ceil(done * STEP)))

        def changes(a: str, b: str, old_km: float, new_km: float) -> None:
            old, new = rounded(old_km), rounded(new_km)
            if old != new:
                edge = (new + (-PRECISION / 2 if new > old else PRECISION / 2)) * LIGHT
                events.append(Event(at((edge - old_km) / (new_km - old_km)), CHANGES, a, b, new))

        for i, j in self.across_planes:
            changes(name[i], name[j], distance(before[i], before[j]), distance(after[i], after[j]))
        for city, place, candidates in zip(self.cities, self.ground, near, strict=True):
            for i in candidates:
                old_km, new_km = distance(before[i], place), distance(after[i], place)
                reach = self.reach[self.shell_of[i]]
                if old_km <= reach and new_km <= reach:
                    changes(city.name, name[i], old_km, new_km)
                elif new_km <= reach:
                    risen = at((old_km - reach) / (old_km - new_km))
                    events.append(Event(risen, APPEARS, city.name, name[i], rounded(new_km)))
                elif old_km <= reach:
                    events.append(Event(at((reach - old_km) / (new_km - old_km)), DISAPPEARS, city.name, name[i], 0))
        events.sort(key=lambda e: e.time)
        return events


def load_cities() -> list[City]:
    if not CITIES.is_file():
        raise SystemExit(f"error: the city list {CITIES} is missing; run this example from the repository")
    return [City(*entry) for entry in json.loads(CITIES.read_text(encoding="utf-8"))["cities"]]


def launch(net: Constellation) -> cg.Snapshot:
    """The first version: all satellites and cities with their links at time 0."""
    graph = cg.Graph(directed=False)
    graph.add_nodes([*net.satellites, *(c.name for c in net.cities)])
    graph.add_edges(net.links(0))
    return graph.commit("launch", timestamp=0)


def apply(graph: cg.Graph, event: Event) -> cg.Snapshot:
    """One event, one version."""
    if event.kind == APPEARS:
        graph.add_edge(event.a, event.b, event.latency)
    elif event.kind == CHANGES:
        graph.set_weight(event.a, event.b, event.latency)
    else:
        graph.remove_edge(event.a, event.b)
    return graph.commit(timestamp=event.time)


def version_at(moment: int, now: cg.Snapshot, earlier: cg.Snapshot) -> cg.Snapshot:
    """The version of a moment: from the history of `now` if that reaches back so far, else `earlier`,
    the answer of an older history."""
    found = now.as_of(moment)
    return earlier if found is None else found


def storms(
    past: cg.Snapshot, satellites: Sequence[str], source: str, cities: Sequence[City]
) -> Iterator[tuple[int, int, float]]:
    """Branches of a version in which a share of the satellites failed: the share in %, how many cities
    are cut off, and how many ms longer the way to the others is on average."""
    before = cg.sssp(past, source)
    order = random.Random(1).sample(satellites, len(satellites))
    for share in (10, 30, 50, 70, 90):
        storm = past.branch()
        storm.remove_nodes(order[: len(order) * share // 100])
        after = cg.sssp(storm.commit(f"{share} % gone"), source)
        latencies = [(before.distance_to(c.name), after.distance_to(c.name)) for c in cities]
        lost = sum(new is None for _, new in latencies)
        extra = [new - old for old, new in latencies if old is not None and new is not None]
        yield share, lost, sum(extra) / max(1, len(extra)) / 1000


def fingerprint(net: Constellation, steps: int) -> dict[str, object]:
    """What the page's tests compare: the events of the first steps, and the graphs around them."""
    events = net.events()
    stream = [event for _ in range(steps) for event in next(events)]
    text = "".join(f"{e.time} {e.kind} {e.a} {e.b} {e.latency}\n" for e in stream)
    now = first = launch(net)
    graph = now.branch()
    for event in stream:
        now = apply(graph, event)
    sha256 = hashlib.sha256(text.encode()).hexdigest()
    return {
        "steps": steps,
        "events": {"events": len(stream), "sha256": sha256},
        "digests": [first.content_digest(), now.content_digest()],
    }


class OldTable:
    """A route table that is computed every `period` seconds and used until the next time, on one line of
    versions. It belongs to them, as on the page of the demo: a version has the table that was due last when
    it was made. So one that lasts from before the moment at which a table is due until after it keeps the
    table that it had, and the new one comes into use with the next change, however often somebody looks."""

    def __init__(self, period: int) -> None:
        self.period = period
        self.due = -1  # µs, when the table in use was due
        self.next: dict[str, str] = {}
        self.cuts: list[int] = []  # how many cities were cut off, at every look
        self.longer = self.asked = 0

    @property
    def cut(self) -> int:
        return sum(self.cuts)

    def look(self, now: cg.Snapshot, routes: cg.Paths, cities: Sequence[City]) -> None:
        """Follows the old routes of all cities through the network `now`, the last version of its moment.
        Their table is computed for the version at which it was due, which is found in the history of `now`:
        look before that is cut."""
        made = now.timestamp or 0
        due = made - made % (self.period * 1_000_000)
        if due != self.due:
            then = now.as_of(due)
            if then is None:
                raise ValueError(f"the history of this version starts after {due} µs, when its table was due")
            self.next = cg.sssp(then, routes.source).tree()
            self.due = due if made > due else -1  # other changes may follow in that very microsecond
        self.cuts.append(0)
        for city in cities:
            node, latency = city.name, 0
            while node != routes.source and node in self.next and now.has_edge(node, self.next[node]):
                latency += now.weight(node, self.next[node])
                node = self.next[node]
            self.asked += 1
            self.cuts[-1] += node != routes.source
            self.longer += node == routes.source and latency != routes.distance_to(city.name)


def over_ground(a: City, b: City) -> float:
    lat_a, lat_b, turn = (math.radians(x) for x in (a.latitude, b.latitude, a.longitude - b.longitude))
    cosine = math.sin(lat_a) * math.sin(lat_b) + math.cos(lat_a) * math.cos(lat_b) * math.cos(turn)
    return EARTH_RADIUS * math.acos(max(-1.0, min(1.0, cosine)))  # rounding can lead just beyond 1


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--seconds", type=int, default=30, help="network time to run (at least 1)")
    ap.add_argument("--source", default="Tokyo", help="the city that the routes start from")
    ap.add_argument("--fingerprint", type=int, metavar="STEPS", help="print a digest of the first events and stop")
    args = ap.parse_args(argv)
    cities = load_cities()
    net = Constellation(cities)
    if args.fingerprint is not None:
        if args.fingerprint < 1:
            ap.error("--fingerprint must be at least 1")
        print(json.dumps(fingerprint(net, args.fingerprint), indent=2))
        return 0
    if args.seconds < 1 or all(c.name != args.source for c in cities):
        ap.error("--seconds must be at least 1 and --source one of the cities")

    now = launch(net)
    print(f"{now.node_count:,} nodes, {now.edge_count:,} links")
    graph = now.branch()
    routes = cg.sssp(now, args.source, policy="dynamic")
    others = [c for c in cities if c.name != args.source]
    tables = [OldTable(period) for period in (1, 5, 15, 60) if period <= args.seconds]
    for table in tables:
        table.look(now, routes, others)

    moment = args.seconds * 1_000_000 // 2  # µs: the middle of the run, to go back to at the end
    past = now
    versions, busy, rebuilt = 0, 0.0, 0
    stream = net.events()
    for step in range(1, args.seconds * 4 + 1):
        events = next(stream)
        started = time.perf_counter()
        for event in events:
            now = apply(graph, event)
            routes = routes.at(now)
            rebuilt += routes.mode == "rebuild"
        busy += time.perf_counter() - started
        versions += len(events)
        for table in tables:
            table.look(now, routes, others)
        if step * STEP % STRETCH == 0:  # keep the memory bounded: only `past` holds a finished history
            past = version_at(moment, now, past)
            now = now.without_history()
            routes = routes.at(now)
            graph = now.branch()

    started = time.perf_counter()
    for _ in range(20):
        fresh = cg.sssp(now, args.source)
    scratch = (time.perf_counter() - started) / 20
    assert routes.distances() == fresh.distances(), "the table that followed every change is exact"
    each = busy / versions
    print(f"{versions:,} versions in {args.seconds} s of network time, {rebuilt} rebuilds")
    print(f"{each * 1e6:.1f} µs per version with exact routes, {1 / each:,.0f} per second")
    print(
        f"{scratch * 1e6:.0f} µs to compute the routes of one version from scratch, {scratch / each:.0f} times as much"
    )

    print(f"\nfrom {args.source}   one way, by satellite and through a straight glass fibre")
    source = next(c for c in cities if c.name == args.source)
    for name in ("London", "New York", "Singapore", "São Paulo", "Sydney", "Johannesburg"):
        city = next(c for c in cities if c.name == name)
        latency, path = routes.distance_to(name), routes.path_to(name)
        if latency and path:
            fibre = over_ground(source, city) * 1.47 / LIGHT / 1000
            print(f"  {name:<13}{latency / 1000:6.2f} ms{fibre:8.2f} ms   {len(path) - 1} hops")

    print("\na route table refreshed every ... leaves so many cities cut off, and on a longer way")
    for table in tables:
        cut, longer = 100 * table.cut / table.asked, 100 * table.longer / table.asked
        print(f"  {table.period:>3} s {cut:8.1f} % {longer:8.1f} %")

    # Back to an earlier moment, and from there branches in which a share of the satellites failed.
    past = version_at(moment, now, past)
    print(
        f"\nat {moment / 1e6:g} s, if a share of the satellites were gone: cities cut off, and the others further away"
    )
    for share, lost, extra in storms(past, net.satellites, args.source, others):
        print(f"  {share} % {lost:6} {extra:8.1f} ms")
    return 0


if __name__ == "__main__":
    sys.exit(main())
