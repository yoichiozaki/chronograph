"""Product families: the lab's network as a multicommodity flow (issue #257).

The single-commodity model lets any plant serve any customer. Here every plant makes one of three
product families and every delivery point needs each family in proportion to its national share,
while the families share the lanes' capacity. The largest deliverable demand is then a maximum
total multicommodity flow, a linear program that ``chronograph.algorithms.multicommodity_flow``
solves exactly by column generation, with a certificate checked in rational arithmetic.

Shares follow the plants: a family's share of every customer's demand is the sum of its plants'
shares of production, so each family has about the network's production headroom. Production
nodes outside the plant table (the plant that opens in 2025 Q4, the stock points of the projects)
hold every family in proportion to the shares. The family capacities of a production node add up
to its capacity in the capacity layer and the family demands of a point to its demand, so merging
the families gives exactly the capacity layer: every multicommodity flow is a single-commodity
flow, and the multicommodity shortfall is never below the single-commodity one. The difference is
what the single-commodity model misses.
"""

from __future__ import annotations

import time
from collections import Counter
from dataclasses import dataclass
from fractions import Fraction
from typing import Any

import chronograph as cg
from chronograph import algorithms as alg

from .geography import PLANTS
from .network import SRC, Counters, LinkKey, Version, hub, key


@dataclass(frozen=True)
class Family:
    """A product family and the prefectures whose plant makes it."""

    id: str
    name: str
    plants: tuple[str, ...]


FAMILIES: tuple[Family, ...] = (
    Family("food", "Food", ("Aichi", "Ibaraki", "Fukuoka")),
    Family("household", "Household goods", ("Saitama", "Hyogo", "Hiroshima")),
    Family("medical", "Medical supplies", ("Osaka", "Miyagi", "Hokkaido", "Niigata")),
)


def source(family: str) -> str:
    """The virtual source of a family (an arc to each production node, with its family capacity)."""
    return f"SRC:{family}"


def shares() -> dict[str, Fraction]:
    """Each family's share of demand: the sum of its plants' production shares (exact)."""
    plant_share = {name: Fraction(str(share)) for name, share in PLANTS}
    out = {f.id: sum((plant_share[p] for p in f.plants), Fraction(0)) for f in FAMILIES}
    assert sum(out.values()) == 1 and set(plant_share) == {p for f in FAMILIES for p in f.plants}
    return out


def split(total: int, weights: dict[str, Fraction]) -> dict[str, int]:
    """``total`` split in proportion to ``weights`` (summing to 1) by the largest-remainder rule
    (ties to the earlier family): integers that add up to ``total``."""
    exact = {k: total * w for k, w in weights.items()}
    out = {k: int(v) for k, v in exact.items()}
    order = sorted(weights, key=lambda k: (-(exact[k] - out[k]), list(weights).index(k)))
    for k in order[: total - sum(out.values())]:
        out[k] += 1
    return out


@dataclass(frozen=True)
class FamilyFlow:
    """The maximum total multicommodity flow of one version."""

    #: Total demand delivered (exact).
    delivered: Fraction
    #: Delivered per family.
    per_family: dict[str, Fraction]
    #: Arcs with a positive length in the certificate: saturated in every maximum flow.
    priced: tuple[tuple[str, str], ...]
    seconds: float
    stats: dict[str, int]


class FamilyModel:
    """Builds the multicommodity view of versions of the capacity layer."""

    def __init__(self, demand: dict[str, int]) -> None:
        self.share = shares()
        self.plant_family = {hub(p): f.id for f in FAMILIES for p in f.plants}
        #: Delivery point → family → demand (adds up to the point's demand).
        self.demand = {point: split(d, self.share) for point, d in sorted(demand.items())}
        self.total = sum(demand.values())

    def production(self, node: str, capacity: int) -> dict[str, int]:
        """The family capacities of a production node."""
        family = self.plant_family.get(node)
        return {family: capacity} if family is not None else split(capacity, self.share)

    def graph(self, version: Version, counters: Counters) -> cg.Snapshot:
        """``version``'s capacity layer with a source per family: a branch, so it shares every
        lane with the version."""
        ws = version.cap.branch()
        ws.add_nodes([source(f.id) for f in FAMILIES])
        arcs = [
            (source(k), node, c)
            for node, capacity in version.cap.neighbors(SRC)
            for k, c in self.production(node, capacity).items()
            if c > 0
        ]
        ws.add_edges(arcs)
        counters.commits += 1
        return ws.commit("product families")

    def commodities(self, snapshot: cg.Snapshot) -> list[tuple[str, str, int]]:
        """One commodity per family and delivery point present in ``snapshot``."""
        return [
            (source(k), point, d)
            for point, parts in self.demand.items()
            if snapshot.has_node(point)
            for k, d in parts.items()
            if d > 0
        ]

    def evaluate(self, version: Version, counters: Counters) -> FamilyFlow:
        g = self.graph(version, counters)
        commodities = self.commodities(g)
        started = time.perf_counter()
        result = alg.multicommodity_flow(g, commodities)
        seconds = time.perf_counter() - started
        assert result.status == "optimal" and result.value is not None and result.value == result.bound
        per_family = {f.id: Fraction(0) for f in FAMILIES}
        for (src, _, _), routed in zip(commodities, result.routed, strict=True):
            per_family[src.removeprefix("SRC:")] += routed
        stats = result.stats
        return FamilyFlow(
            delivered=result.value,
            per_family=per_family,
            priced=tuple(sorted(result.lengths)),
            seconds=seconds,
            stats={k: stats[k] for k in ("rounds", "columns", "rows", "float_pivots", "exact_pivots")},
        )

    def family_demand(self) -> dict[str, int]:
        return {f.id: sum(parts[f.id] for parts in self.demand.values()) for f in FAMILIES}

    def describe(self, version: Version) -> dict[str, Any]:
        """The families for the report: plants, shares, demand and production."""
        production: Counter[str] = Counter()
        for node, capacity in version.cap.neighbors(SRC):
            production.update(self.production(node, capacity))
        demand = self.family_demand()
        return {
            "families": [
                {
                    "id": f.id,
                    "name": f.name,
                    "plants": list(f.plants),
                    "share": float(self.share[f.id]),
                    "demand": demand[f.id],
                    "production": production[f.id],
                }
                for f in FAMILIES
            ],
            "mixed_nodes": sorted(n for n, _ in version.cap.neighbors(SRC) if n not in self.plant_family),
        }


def lanes(priced: tuple[tuple[str, str], ...]) -> set[LinkKey]:
    """The physical lanes among priced arcs (production arcs of the family sources excluded)."""
    return {key(u, v) for u, v in priced if not u.startswith("SRC:")}
