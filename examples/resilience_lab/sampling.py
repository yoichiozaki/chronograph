"""Stratified event samples, their weights, and illustrative annual rates.

The event generator (:meth:`.Hazards.sample`) makes a few discrete choices before it draws the
continuous parameters of an event: the hazard kind, the earthquake source zone or the prefecture
of an inland earthquake, the prefecture and the anchor town of snow and floods. Together with
bands of magnitude (earthquakes) and ranges of the start point and track length (typhoons) these
choices define *strata* whose probabilities under the generator are known exactly
(:func:`strata`). A stratified sample (:func:`allocate`, :meth:`.Hazards.draw`) fixes the number of
events per stratum, so rare places and strong earthquakes are always represented, and weights
every event by the probability or the annual rate its stratum stands for:

* per event (the generator's distribution): ``w = p_h / n_h`` for an event of stratum ``h`` with
  generator probability ``p_h`` and ``n_h`` sampled events; ``sum(w * y)`` estimates the expected
  value of ``y`` per event without bias;
* per year (:data:`RATES`): ``w = rate(kind, area) * p_h / p(kind, area) * r / n_h``, where ``r`` is
  the ratio of the annual magnitude density to the generator's (1 except for earthquakes);
  ``sum(w * y)`` estimates the expected annual total of ``y``.

The annual rates are **illustrative**: plausible orders of magnitude chosen to demonstrate the
method, not a hazard assessment.
"""

from __future__ import annotations

import math
import random
from collections import defaultdict
from collections.abc import Sequence
from dataclasses import dataclass

from .geography import BY_NAME, REGION_OF
from .hazards import (
    INLAND_MAX_MAGNITUDE,
    INLAND_SHARE,
    KINDS,
    MAGNITUDE_BANDS,
    MAGNITUDE_RATE,
    QUAKE_ZONES,
    SNOW_BELT,
    TYPHOON_SPLITS,
    Event,
    Hazards,
    anchor_name,
    anchors,
    band_of,
    band_range,
    magnitude_density,
    magnitude_share,
)

#: Region of each earthquake source zone (for display; the annual rates are per zone).
ZONE_REGION = {
    "Nankai Trough": "Kinki",
    "Tokyo inland": "Kanto",
    "Tohoku offshore": "Tohoku",
    "Hokkaido east": "Hokkaido",
    "Kyushu": "Kyushu",
    "Noto": "Chubu",
}

#: Illustrative annual rates (events per year) of the generator's events by hazard kind and area:
#: earthquakes of magnitude 6.0 or more per source zone and, for the scattered inland earthquakes,
#: per region; typhoons on the sampled tracks for all of Japan; heavy snow and floods per region.
#: Plausible orders of magnitude for a demonstration, not a hazard assessment.
RATES: dict[tuple[str, str], float] = {
    ("earthquake", "Nankai Trough"): 0.6,
    ("earthquake", "Tokyo inland"): 0.4,
    ("earthquake", "Tohoku offshore"): 2.5,
    ("earthquake", "Hokkaido east"): 1.0,
    ("earthquake", "Kyushu"): 0.4,
    ("earthquake", "Noto"): 0.2,
    ("earthquake", "inland Hokkaido"): 0.15,
    ("earthquake", "inland Tohoku"): 0.25,
    ("earthquake", "inland Kanto"): 0.15,
    ("earthquake", "inland Chubu"): 0.3,
    ("earthquake", "inland Kinki"): 0.15,
    ("earthquake", "inland Chugoku"): 0.1,
    ("earthquake", "inland Shikoku"): 0.05,
    ("earthquake", "inland Kyushu"): 0.15,
    ("earthquake", "inland Okinawa"): 0.05,
    ("typhoon", "Japan"): 3.0,
    ("snow", "Hokkaido"): 1.5,
    ("snow", "Tohoku"): 1.5,
    ("snow", "Chubu"): 2.0,
    ("snow", "Chugoku"): 0.5,
    ("flood", "Hokkaido"): 0.3,
    ("flood", "Tohoku"): 0.6,
    ("flood", "Kanto"): 1.0,
    ("flood", "Chubu"): 1.0,
    ("flood", "Kinki"): 0.8,
    ("flood", "Chugoku"): 0.6,
    ("flood", "Shikoku"): 0.4,
    ("flood", "Kyushu"): 1.2,
    ("flood", "Okinawa"): 0.2,
}
#: Magnitude rate per unit of the annual model: Gutenberg–Richter with b = 1 (the generator
#: samples with :data:`.hazards.MAGNITUDE_RATE`, about b = 0.48, to see strong earthquakes often).
ANNUAL_MAGNITUDE_RATE = math.log(10.0)


@dataclass(frozen=True)
class Stratum:
    """One stratum of the generator: its key (the :attr:`.Event.stratum` of its events), hazard
    kind, area of the annual rate table, display region and probability under the generator."""

    key: str
    kind: str
    area: str
    region: str
    prob: float


def strata() -> dict[str, Stratum]:
    """Every stratum of the generator with its exact probability (they add up to 1)."""
    kind_share = dict(KINDS)
    out: dict[str, Stratum] = {}

    def put(key: str, kind: str, area: str, region: str, prob: float) -> None:
        out[key] = Stratum(key, kind, area, region, prob)

    zone_weight = sum(z[5] for z in QUAKE_ZONES)
    for name, _, _, _, _, weight, cap in QUAKE_ZONES:
        for lo in MAGNITUDE_BANDS:
            if lo < cap:
                band = band_of(lo)
                share = magnitude_share(*band_range(band, cap), cap)
                prob = kind_share["earthquake"] * (1 - INLAND_SHARE) * weight / zone_weight * share
                put(f"earthquake/{name}/{band}", "earthquake", name, ZONE_REGION[name], prob)
    for pref in BY_NAME:
        for lo in MAGNITUDE_BANDS:
            if lo < INLAND_MAX_MAGNITUDE:
                band = band_of(lo)
                share = magnitude_share(*band_range(band, INLAND_MAX_MAGNITUDE), INLAND_MAX_MAGNITUDE)
                prob = kind_share["earthquake"] * INLAND_SHARE / len(BY_NAME) * share
                region = REGION_OF[pref]
                put(f"earthquake/inland/{pref}/{band}", "earthquake", f"inland {region}", region, prob)
    cells = math.prod(TYPHOON_SPLITS)
    for r in range(TYPHOON_SPLITS[0]):
        for c in range(TYPHOON_SPLITS[1]):
            for length in range(TYPHOON_SPLITS[2]):
                put(f"typhoon/{r}-{c}-{length}", "typhoon", "Japan", "Japan", kind_share["typhoon"] / cells)
    population = sum(p.population for p in BY_NAME.values())
    for kind, prefs in (("snow", SNOW_BELT), ("flood", tuple(BY_NAME))):
        for pref in prefs:
            share = 1 / len(prefs) if kind == "snow" else BY_NAME[pref].population / population
            places = len(anchors(pref))
            for index in range(places):
                prob = kind_share[kind] * share / places
                put(f"{kind}/{pref}/{anchor_name(pref, index)}", kind, REGION_OF[pref], REGION_OF[pref], prob)
    return out


def allocate(table: dict[str, Stratum], size: int, floor: int) -> dict[str, int]:
    """Events per stratum: ``size`` in proportion to the strata's probabilities (largest
    remainders), then every stratum raised to at least ``floor``, so all of them are represented
    when ``floor`` is positive (``ValueError`` unless ``size >= 1`` and ``floor >= 0``)."""
    if size < 1 or floor < 0:
        raise ValueError(f"size must be at least 1 and floor at least 0, got {size} and {floor}")
    keys = sorted(table)
    exact = {k: size * table[k].prob for k in keys}
    counts = {k: math.floor(x) for k, x in exact.items()}
    by_remainder = sorted(keys, key=lambda k: (-(exact[k] - counts[k]), k))
    for k in by_remainder[: size - sum(counts.values())]:
        counts[k] += 1
    return {k: max(floor, n) for k, n in counts.items() if max(floor, n) > 0}


@dataclass(frozen=True)
class Sample:
    """A stratified sample: the events (in stratum order) and the number drawn per stratum."""

    events: list[Event]
    counts: dict[str, int]
    table: dict[str, Stratum]

    def stratum(self, event: Event) -> Stratum:
        return self.table[event.stratum]

    def weights(self) -> list[float]:
        """Per-event weights of the generator's distribution (they add up to 1)."""
        return [self.table[e.stratum].prob / self.counts[e.stratum] for e in self.events]

    def annual_weights(self, rates: dict[tuple[str, str], float] | None = None) -> list[float]:
        """Per-event weights in events per year (they add up to the expected number of events per
        year, up to the magnitude ratios, whose mean is 1)."""
        return annual_weights(self.events, self.counts, self.table, RATES if rates is None else rates)


def stratified(hazards: Hazards, table: dict[str, Stratum], counts: dict[str, int], seed: int) -> Sample:
    """Draws ``counts[key]`` events of every stratum (in key order) with :meth:`.Hazards.draw`."""
    rng = random.Random(seed)
    events: list[Event] = []
    for key in sorted(counts):
        for _ in range(counts[key]):
            events.append(hazards.draw(len(events), key, rng))
    return Sample(events, dict(counts), table)


def magnitude_ratio(event: Event, annual_rate: float = ANNUAL_MAGNITUDE_RATE) -> float:
    """Ratio of the annual model's magnitude density to the generator's at the event's magnitude
    (1 for other hazards): the importance weight that turns the generator's oversampling of strong
    earthquakes into the annual model's Gutenberg–Richter law."""
    if event.kind != "earthquake":
        return 1.0
    parts = event.stratum.split("/")
    cap = INLAND_MAX_MAGNITUDE if parts[1] == "inland" else next(z[6] for z in QUAKE_ZONES if z[0] == parts[1])
    m = event.severity
    return magnitude_density(m, cap, annual_rate) / magnitude_density(m, cap, MAGNITUDE_RATE)


def annual_weights(
    events: Sequence[Event],
    counts: dict[str, int],
    table: dict[str, Stratum],
    rates: dict[tuple[str, str], float],
) -> list[float]:
    """``rate(kind, area) * p_h / p(kind, area) * r / n_h`` per event (see the module docstring);
    ``KeyError`` for a stratum without an annual rate."""
    area_prob: dict[tuple[str, str], float] = defaultdict(float)
    for s in table.values():
        area_prob[s.kind, s.area] += s.prob
    out = []
    for e in events:
        s = table[e.stratum]
        rate = rates[s.kind, s.area]
        out.append(rate * s.prob / area_prob[s.kind, s.area] * magnitude_ratio(e) / counts[e.stratum])
    return out


def total(weights: Sequence[float], values: Sequence[float]) -> float:
    """The weighted estimate ``sum(w * y)``."""
    return math.fsum(w * y for w, y in zip(weights, values, strict=True))


def standard_error(sample: Sample, weights: Sequence[float], values: Sequence[float]) -> float | None:
    """Standard error of :func:`total` for a stratified sample with independent draws: the square
    root of the sum over strata of ``n_h * s_h**2`` for the weighted values ``w * y`` of each
    stratum (``s_h**2`` their sample variance). ``None`` if a stratum has a single event: one value
    says nothing about how far others would lie from it."""
    groups: dict[str, list[float]] = defaultdict(list)
    for e, w, y in zip(sample.events, weights, values, strict=True):
        groups[e.stratum].append(w * y)
    variance = 0.0
    for xs in groups.values():
        n = len(xs)
        if n == 1:
            return None
        mean = math.fsum(xs) / n
        variance += n * math.fsum((x - mean) ** 2 for x in xs) / (n - 1)
    return math.sqrt(variance)


def _rate(x: float) -> float:
    """A rate to 12 significant digits. The weights are rounded products, right to about 15: two
    typhoons that come 0.25 times a year each add up to 0.49999999999999994, and are one in two
    years all the same."""
    return float(f"{x:.12g}")


def exceedance(weights: Sequence[float], values: Sequence[float]) -> list[tuple[float, float]]:
    """The annual exceedance curve: ``(x, rate of events whose value exceeds or equals x)`` at
    every distinct positive value, largest first. The rates have 12 significant digits, so that one
    which is ``1 / years`` by definition is no smaller."""
    pairs = sorted(((y, w) for w, y in zip(weights, values, strict=True) if y > 0), reverse=True)
    out: list[tuple[float, float]] = []
    parts: list[float] = []  # of the exact sum so far, a few numbers that do not overlap (as in math.fsum)
    for i, (y, w) in enumerate(pairs):
        kept = []
        for part in parts:
            total = w + part
            small, large = sorted((w, part), key=abs)
            if rest := small - (total - large):
                kept.append(rest)
            w = total
        parts = [*kept, w]
        if i + 1 == len(pairs) or pairs[i + 1][0] != y:
            out.append((y, _rate(math.fsum(parts))))
    return out


def return_level(curve: list[tuple[float, float]], years: float) -> float:
    """The value exceeded on average once in ``years`` according to ``curve`` (largest first):
    the largest value whose exceedance rate reaches ``1 / years`` (0 if none)."""
    target = _rate(1 / years)
    for value, rate in curve:
        if _rate(rate) >= target:
            return value
    return 0.0


def by_area(
    events: Sequence[Event], table: dict[str, Stratum], weights: Sequence[float], values: Sequence[float]
) -> dict[str, float]:
    """``total`` per ``kind/region`` (the display region of each stratum)."""
    out: dict[str, float] = defaultdict(float)
    for e, w, y in zip(events, weights, values, strict=True):
        s = table[e.stratum]
        out[f"{s.kind}/{s.region}"] += w * y
    return dict(sorted(out.items()))


def rate_table(table: dict[str, Stratum], rates: dict[tuple[str, str], float]) -> list[dict[str, object]]:
    """Rows of the annual rate table for the report: kind, area, region, rate per year and the
    probability of the area under the generator."""
    prob: dict[tuple[str, str], float] = defaultdict(float)
    region: dict[tuple[str, str], str] = {}
    for s in table.values():
        prob[s.kind, s.area] += s.prob
        region[s.kind, s.area] = s.region
    return [
        {"kind": k, "area": a, "region": region[k, a], "rate": r, "generator_share": round(prob[k, a], 6)}
        for (k, a), r in rates.items()
    ]


def check_rates(table: dict[str, Stratum], rates: dict[tuple[str, str], float]) -> None:
    """``ValueError`` unless every area of the strata has a positive rate and every rate an area."""
    areas = {(s.kind, s.area) for s in table.values()}
    missing, unknown = areas - set(rates), set(rates) - areas
    if missing or unknown:
        raise ValueError(f"annual rates: missing {sorted(missing)}, unknown {sorted(unknown)}")
    bad = [k for k, r in rates.items() if not r > 0]
    if bad:
        raise ValueError(f"annual rates must be positive: {sorted(bad)}")
