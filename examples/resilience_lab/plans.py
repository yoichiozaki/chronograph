"""The main-line history (quarters) and the candidate investment projects.

Quarters are commits on the main line of both layers: what changed in the network between
reporting dates. While it is intact, the network serves all demand in every one of them, so
whatever goes undelivered is the loss of an event (:func:`history`). Projects are independent
branches of the current network; the planner combines them with three-way merges, so two projects
that change the same lane in different ways conflict (the tunnel can be widened to four lanes *or*
to six, not both).
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, replace

import chronograph as cg

from .geography import distance_km
from .network import SINK, SRC, Counters, LinkKey, Network, Registry, Site, Version, Workspace, hub, key


def _trunk_capacity(ws: Workspace, a: str, b: str) -> int:
    return ws.capacity(hub(a), hub(b))


def _new_lane(ws: Workspace, reg: Registry, u: str, v: str, kind: str, capacity: int) -> LinkKey:
    k = reg.add_link(u, v, kind)
    ws.add_lanes([(u, v, capacity, reg.minutes(u, v, kind))])
    return k


def _scale_lanes(ws: Workspace, pairs: list[tuple[str, str]], factor: float) -> list[LinkKey]:
    updates: list[tuple[str, str, int | None, int | None]] = []
    for a, b in pairs:
        u, v = (a, b) if ":" in a else (hub(a), hub(b))
        updates.append((u, v, round(ws.capacity(u, v) * factor), None))
    ws.set_lanes(updates)
    return [key(u, v) for u, v, _, _ in updates]


def _pref_demand(ws: Workspace, pref: str) -> int:
    prefix = f"pt:{pref}:"
    return sum(w for n, w in ws.base.demand().items() if n.startswith(prefix))


@dataclass(frozen=True)
class Quarter:
    label: str
    note: str
    edit: Callable[[Workspace, Network], list[LinkKey]]


def _q2_2025(ws: Workspace, net: Network) -> list[LinkKey]:
    reg = net.registry
    depot = Site("depot:Chiba:Funabashi", "depot", "Chiba", 35.69, 139.98)
    reg.add_site(depot)
    ws.add_sites([depot.id])
    lanes = [
        _new_lane(ws, reg, depot.id, hub("Chiba"), "feeder", 900),
        _new_lane(ws, reg, depot.id, "depot:Tokyo:Koto", "ring", 500),
    ]
    near = sorted(
        (p for p in net.points.values() if p.pref == "Chiba"),
        key=lambda p: distance_km(p.lat, p.lon, depot.lat, depot.lon),
    )[:8]
    lanes += [_new_lane(ws, reg, p.id, depot.id, "last", 2 * p.demand + 5) for p in near]
    return lanes + _scale_lanes(ws, [("Tokyo", "Kanagawa")], 1.3)


def _q3_2025(ws: Workspace, net: Network) -> list[LinkKey]:
    k = key(hub("Osaka"), hub("Fukuoka"))
    ws.remove_lanes([k])
    return [k]


def _q4_2025(ws: Workspace, net: Network) -> list[LinkKey]:
    ws.set_supply(hub("Kumamoto"), round(0.02 * net.total_demand))
    return [key(SRC, hub("Kumamoto"))]


def _q1_2026(ws: Workspace, net: Network) -> list[LinkKey]:
    capacity = _trunk_capacity(ws, "Ishikawa", "Fukui")
    return [_new_lane(ws, net.registry, hub("Fukui"), hub("Kyoto"), "road", capacity)]


def _q2_2026(ws: Workspace, net: Network) -> list[LinkKey]:
    reg = net.registry
    gone = "depot:Hokkaido:Kitami"
    partners = [n for n, _ in ws.base.time.neighbors(gone)]
    orphans = [n for n in partners if n.startswith("pt:")]
    touched = [key(gone, n) for n in partners]
    ws.remove_sites([gone])
    target = "depot:Hokkaido:Kushiro"
    for p in orphans:
        if not ws.has_lane(p, target):
            touched.append(_new_lane(ws, reg, p, target, "last", 2 * net.points[p].demand + 5))
    return touched


def _q3_2026(ws: Workspace, net: Network) -> list[LinkKey]:
    touched: list[LinkKey] = []
    for p in net.points.values():
        if p.pref == "Okinawa":
            demand = ws.cap.weight(p.id, SINK)
            ws.set_demand(p.id, round(demand * 1.25))
            touched.append(key(p.id, SINK))
    return touched


def _q4_2026(ws: Workspace, net: Network) -> list[LinkKey]:
    keys = _scale_lanes(ws, [("Shizuoka", "Aichi")], 0.75)
    return keys + _scale_lanes(ws, [("Kanagawa", "Shizuoka")], 0.85)


QUARTERS: tuple[Quarter, ...] = (
    Quarter("2025 Q2", "Tokyo Bay depot opens in Funabashi; Tokyo–Kanagawa widened (+30%)", _q2_2025),
    Quarter("2025 Q3", "Osaka–Kitakyushu ferry retired", _q3_2025),
    Quarter("2025 Q4", "Kumamoto plant opens (2% of national demand)", _q4_2025),
    Quarter("2026 Q1", "Hokuriku extension: Fukui–Kyoto trunk lane", _q1_2026),
    Quarter("2026 Q2", "Hokkaido depot consolidation: Kitami closes, its points move to Kushiro", _q2_2026),
    Quarter("2026 Q3", "Okinawa demand grows 25%", _q3_2026),
    Quarter("2026 Q4", "Tomei maintenance: Shizuoka–Aichi −25%, Kanagawa–Shizuoka −15%", _q4_2026),
)


def history(net: Network, counters: Counters) -> list[tuple[Quarter | None, Version, list[LinkKey]]]:
    """The root and one commit per quarter, each with the lanes it touched.

    Nobody closes a depot before its customers can be served another way: where the changes of a
    quarter would leave the intact network short, the lanes of its minimum cut grow by what is
    missing, until all demand is served. The quarter's note says so. In networks with few delivery
    points, each with much demand, some quarters need that; with the default parameters none does."""
    out: list[tuple[Quarter | None, Version, list[LinkKey]]] = [(None, net.root, [])]
    current, flow = net.root, cg.max_flow(net.root.cap, SRC, SINK, policy="dynamic")
    for q in QUARTERS:
        wider: dict[LinkKey, int] = {}
        while True:
            ws = current.branch(counters)
            touched = q.edit(ws, net)
            ws.set_lanes([(u, v, capacity, None) for (u, v), capacity in sorted(wider.items())])
            lanes = "1 lane" if len(wider) == 1 else f"{len(wider)} lanes"
            done = replace(q, note=f"{q.note}; {lanes} widened to serve everyone") if wider else q
            version = ws.commit(f"{q.label}: {done.note}")
            moved = flow.at(version.cap)
            missing = sum(version.demand().values()) - moved.value
            if not missing:
                break
            cut = {key(u, v) for u, v, _ in moved.cut_edges() if u != SRC and v != SINK}
            if not cut:
                raise ValueError(f"{q.label}: the plants make {missing} pallets a day less than is ordered")
            wider.update({k: version.capacity(*k) + missing for k in cut})
        current, flow = version, moved
        out.append((done, current, [*touched, *sorted(wider.keys() - set(touched))]))
    return out


@dataclass(frozen=True)
class Project:
    id: str
    name: str
    cost: int  # billion yen, synthetic
    note: str
    edit: Callable[[Workspace, Network], list[LinkKey]]


def _supply_share(pref: str, share: float) -> Callable[[Workspace, Network], list[LinkKey]]:
    def edit(ws: Workspace, net: Network) -> list[LinkKey]:
        ws.set_supply(hub(pref), round(share * _pref_demand(ws, pref)))
        return [key(SRC, hub(pref))]

    return edit


def _shikoku_dc(ws: Workspace, net: Network) -> list[LinkKey]:
    demand = sum(_pref_demand(ws, p) for p in ("Kagawa", "Tokushima", "Ehime", "Kochi"))
    ws.set_supply(hub("Kagawa"), round(0.35 * demand))
    return [key(SRC, hub("Kagawa"))]


def _hokkaido_dc(ws: Workspace, net: Network) -> list[LinkKey]:
    ws.set_supply(hub("Hokkaido"), round(ws.cap.weight(SRC, hub("Hokkaido")) * 1.6))
    return [key(SRC, hub("Hokkaido"))]


def _lane(u: str, v: str, kind: str, like: tuple[str, str]) -> Callable[[Workspace, Network], list[LinkKey]]:
    def edit(ws: Workspace, net: Network) -> list[LinkKey]:
        return [_new_lane(ws, net.registry, u, v, kind, _trunk_capacity(ws, *like))]

    return edit


def _upgrade(pairs: list[tuple[str, str]], factor: float) -> Callable[[Workspace, Network], list[LinkKey]]:
    def edit(ws: Workspace, net: Network) -> list[LinkKey]:
        return _scale_lanes(ws, pairs, factor)

    return edit


PROJECTS: tuple[Project, ...] = (
    Project(
        "hakodate-roro",
        "Hakodate–Aomori RoRo service",
        18,
        "A sea route that backs up the Seikan link",
        _lane("depot:Hokkaido:Hakodate", hub("Aomori"), "sea", ("Hokkaido", "Niigata")),
    ),
    Project(
        "kanmon-bridge",
        "Second Kanmon crossing",
        65,
        "Kitakyushu–Shimonoseki bridge next to the Kanmon tunnel",
        _lane("depot:Fukuoka:Kitakyushu", "depot:Yamaguchi:Shimonoseki", "fixed", ("Yamaguchi", "Fukuoka")),
    ),
    Project(
        "kisei-expressway",
        "Kisei expressway (Ise–Shingu)",
        45,
        "Closes the gap around the Kii peninsula",
        _lane("depot:Mie:Ise", "depot:Wakayama:Shingu", "road", ("Nara", "Wakayama")),
    ),
    Project(
        "ariake-ferry",
        "Ariake Sea ferry (Nagasaki–Kumamoto)",
        12,
        "A second way into Nagasaki",
        _lane(hub("Nagasaki"), hub("Kumamoto"), "sea", ("Saga", "Nagasaki")),
    ),
    Project(
        "osaka-kyushu-ferry",
        "Reopen the Osaka–Kitakyushu ferry",
        15,
        "Restores the route retired in 2025 Q3",
        _lane(hub("Osaka"), hub("Fukuoka"), "sea", ("Ehime", "Oita")),
    ),
    Project(
        "tomei-4",
        "Tomei widening, 4 lanes",
        40,
        "Shizuoka–Aichi and Kanagawa–Shizuoka +40%",
        _upgrade([("Shizuoka", "Aichi"), ("Kanagawa", "Shizuoka")], 1.4),
    ),
    Project(
        "tomei-6",
        "Tomei widening, 6 lanes",
        75,
        "The same lanes +80% (excludes the 4-lane variant)",
        _upgrade([("Shizuoka", "Aichi"), ("Kanagawa", "Shizuoka")], 1.8),
    ),
    Project(
        "chuo-corridor",
        "Chuo corridor upgrade",
        55,
        "Tokyo–Yamanashi–Nagano–Aichi +50%, an inland alternative to the Tomei",
        _upgrade([("Tokyo", "Yamanashi"), ("Yamanashi", "Nagano"), ("Nagano", "Aichi")], 1.5),
    ),
    Project(
        "okinawa-dc-s",
        "Okinawa stock point (small)",
        10,
        "Local stock for 30% of Okinawa's demand",
        _supply_share("Okinawa", 0.3),
    ),
    Project(
        "okinawa-dc-l",
        "Okinawa stock point (large)",
        22,
        "Local stock for 70% of Okinawa's demand (excludes the small one)",
        _supply_share("Okinawa", 0.7),
    ),
    Project(
        "shikoku-dc", "Shikoku distribution centre", 16, "Stock in Kagawa for 35% of Shikoku's demand", _shikoku_dc
    ),
    Project(
        "sanin-expressway",
        "San'in expressway upgrade",
        30,
        "Tottori–Shimane–Yamaguchi +60%",
        _upgrade([("Tottori", "Shimane"), ("Shimane", "Yamaguchi")], 1.6),
    ),
    Project(
        "hokuriku-6",
        "Hokuriku expressway, 6 lanes",
        50,
        "Niigata–Toyama–Ishikawa–Fukui +50%",
        _upgrade([("Niigata", "Toyama"), ("Toyama", "Ishikawa"), ("Ishikawa", "Fukui")], 1.5),
    ),
    Project(
        "sanriku-coast",
        "Sanriku coastal expressway",
        38,
        "Miyako–Ishinomaki along the Pacific coast",
        _lane("depot:Iwate:Miyako", "depot:Miyagi:Ishinomaki", "road", ("Iwate", "Miyagi")),
    ),
    Project(
        "kanto-ring",
        "Ken-O-Do ring road (Saitama–Kanagawa)",
        35,
        "Bypasses central Tokyo",
        _lane(hub("Saitama"), hub("Kanagawa"), "road", ("Tokyo", "Kanagawa")),
    ),
    Project(
        "naha-roro",
        "Kagoshima–Naha RoRo, second vessel",
        8,
        "Doubles the southern sea route, which alone cannot carry Okinawa's demand",
        _upgrade([("Kagoshima", "Okinawa")], 2.0),
    ),
    Project("hokkaido-dc", "Hokkaido plant expansion", 14, "Hokkaido production +60%", _hokkaido_dc),
)


def project_version(project: Project, base: Version, net: Network, counters: Counters) -> tuple[Version, list[LinkKey]]:
    ws = base.branch(counters)
    touched = project.edit(ws, net)
    return ws.commit(f"project {project.id}: {project.name}"), touched
