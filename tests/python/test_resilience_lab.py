"""End-to-end tests of the Resilience Lab example (``examples/resilience_lab``) against the
installed package: every evaluation matches a recomputation, runs are reproducible, investments
never make an event worse, exclusive projects conflict in merges, and the report the site renders
is internally consistent. The generator's strata are checked against its own frequencies and
recovery chains against states built from scratch, and the fragment count derived from
``Paths.diff`` against a fresh connectivity index."""

from __future__ import annotations

import contextlib
import dataclasses
import functools
import io
import json
import math
import random
import re
import statistics
import sys
import tempfile
import unittest
from collections import Counter
from pathlib import Path
from typing import Any
from unittest import mock

import chronograph as cg

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "examples"))

from resilience_lab import engine, geography, hazards, lab, network, plans, recovery, sampling  # noqa: E402

SMALL = lab.Params(events=40, quarter_events=10, plan_events=12, check_every=1, top_events=4)
VERSION_ID = re.compile(r"^\d+:\d+$")


def comparable(report: dict[str, Any]) -> Any:
    """The report without timings, and with version IDs (whose lineage numbers depend on how many
    graphs the process created before) replaced by a placeholder."""

    def walk(x: Any) -> Any:
        if isinstance(x, dict):
            return {k: walk(v) for k, v in x.items()}
        if isinstance(x, list):
            return [walk(v) for v in x]
        return "<version>" if isinstance(x, str) and VERSION_ID.match(x) else x

    out: dict[str, Any] = json.loads(json.dumps(report))
    del out["meta"]["seconds"], out["meta"]["stages"]
    out["engine"] = {
        k: v
        for k, v in out["engine"].items()
        if not k.endswith(("_us_median", "_us_p95", "_seconds_total"))
        and k not in ("paired_speedup", "parts_us_median")
    }
    return walk(out)


class ResilienceLab(unittest.TestCase):
    report: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        cls.report = lab.run(SMALL)

    def rows(self) -> list[dict[str, Any]]:
        events = self.report["events"]
        return [dict(zip(events["columns"], row, strict=True)) for row in events["rows"]]

    def test_every_evaluation_matched_a_recomputation(self) -> None:
        # check_every=1: every evaluation of both full assessments was recomputed from scratch
        # (KPIs and cut-off customers), outcomes reused from the digest cache included; a mismatch
        # raises inside the run.
        engine = self.report["engine"]
        self.assertEqual(engine["checked"], 2 * SMALL.events - engine["cache_hits"])
        self.assertEqual(engine["checked_reused"], engine["cache_hits"])
        self.assertGreater(engine["cache_hits"], 0)
        self.assertGreater(engine["modes"]["max_flow"]["incremental"], 0)
        self.assertGreater(engine["modes"]["sssp"]["incremental"], 0)

    def test_reused_outcomes_are_recomputed_when_checked(self) -> None:
        net, counters = network.generate(7, density=0.1)
        current = plans.history(net, counters)[-1][1]
        analyzer = engine.Analyzer(current, {s: network.prefecture(s) for s in net.points})
        event = hazards.Hazards(net.registry).sample(1, 1)[0]
        cache: dict[tuple[str, str], engine.Outcome] = {}
        telemetry = engine.Telemetry()
        good, _, _ = analyzer.evaluate(event, counters, telemetry, cache=cache)
        (digest,) = cache
        wrong = dataclasses.replace(good.kpi, served=good.kpi.served - 1)
        cache[digest] = dataclasses.replace(good, kpi=wrong)
        reused, _, _ = analyzer.evaluate(event, counters, telemetry, cache=cache)
        self.assertEqual((reused.cached, reused.kpi), (True, wrong))
        with self.assertRaises(AssertionError):
            analyzer.evaluate(event, counters, telemetry, check=True, cache=cache)
        cache[digest] = good
        checked, _, _ = analyzer.evaluate(event, counters, telemetry, check=True, cache=cache)
        self.assertEqual((checked.cached, checked.kpi, telemetry.checked_reused), (True, good.kpi, 1))

    def test_every_project_competes_in_the_first_round(self) -> None:
        # The planner starts from every project, also those without a gain on their own (a
        # combination can need them); only conflicts and the budget take projects out.
        plan = self.report["plan"]
        first = [s for s in plan["steps"] if s["round"] == 1]
        evaluated = {row[0] for s in first for row in s.get("candidates", [])}
        dropped = {s["project"] for s in first if s["result"] in ("conflict", "over budget")}
        self.assertEqual(evaluated | dropped, {p.id for p in plans.PROJECTS})
        self.assertTrue(any(p["gain"] <= 0 for p in plan["projects"]))

    def test_runs_are_reproducible(self) -> None:
        self.assertEqual(comparable(lab.run(SMALL)), comparable(self.report))

    def test_counts_must_be_positive(self) -> None:
        from resilience_lab.__main__ import main

        for option in ("--events", "--quarter-events", "--plan-events", "--check-every"):
            name = option.removeprefix("--").replace("-", "_")
            for bad in ("0", "-3"):
                with self.subTest(option=option, value=bad):
                    err = io.StringIO()
                    with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as stopped:
                        main(["--density", "0.1", "--events", "1", option, bad])
                    self.assertEqual(stopped.exception.code, 2)
                    self.assertIn(f"argument {option}: must be at least 1, got {bad}", err.getvalue())
                    with self.assertRaisesRegex(ValueError, f"^{name} must be at least 1"):
                        lab.Params(**{name: int(bad)})
        # The lower valid boundary runs.
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "report.json"
            ones = ["--events", "1", "--quarter-events", "1", "--plan-events", "1", "--check-every", "1"]
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(main(["--density", "0.1", *ones, "--out", str(out)]), 0)
            report = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(report["meta"]["params"]["events"], 1)

    def test_reported_sample_sizes_are_the_ones_used(self) -> None:
        # Samples larger than the whole sample are capped at it for Python callers too, and the
        # report states the counts used, not the requested ones.
        params = lab.Params(events=1, density=0.1)
        self.assertEqual((params.events, params.quarter_events, params.plan_events), (1, 1, 1))
        small = lab.run(params)
        self.assertEqual(small["plan"]["plan_events"], 1)
        self.assertEqual((small["meta"]["params"]["quarter_events"], small["meta"]["params"]["plan_events"]), (1, 1))
        self.assertEqual(small["plan"]["baseline"]["risk"]["events"], 1)
        self.assertTrue(all(p["risk"]["events"] == 1 for p in small["plan"]["projects"]))
        self.assertTrue(all(q["risk"]["events"] == 1 for q in small["quarters"]))
        # Smaller requested samples are kept.
        plan = self.report["plan"]
        self.assertEqual((plan["plan_events"], plan["baseline"]["risk"]["events"]), (12, 12))
        self.assertTrue(all(p["risk"]["events"] == 12 for p in plan["projects"]))
        self.assertTrue(all(q["risk"]["events"] == 10 for q in self.report["quarters"]))

    def test_the_portfolio_never_makes_an_event_worse(self) -> None:
        # Projects only add lanes, capacity or supply, so neither the maximum flow nor
        # reachability can drop under any event.
        rows = self.rows()
        self.assertTrue(all(r["unserved_after"] <= r["unserved"] for r in rows))
        plan = self.report["plan"]
        self.assertLessEqual(plan["spent"], plan["budget"])
        self.assertLessEqual(plan["risk_after"]["expected_unserved"], plan["risk_before"]["expected_unserved"])

    def test_report_is_consistent(self) -> None:
        r = self.report
        rows = self.rows()
        self.assertEqual(len(rows), SMALL.events)
        self.assertEqual(sum(r["risk"]["histogram"]), SMALL.events)
        self.assertAlmostEqual(r["risk"]["expected_unserved"], statistics.fmean(x["unserved"] for x in rows), places=1)
        self.assertEqual(r["risk"]["max_unserved"], max(x["unserved"] for x in rows))
        sites, lanes = r["geo"]["sites"], r["geo"]["lanes"]
        for row in rows:
            self.assertLessEqual(row["isolated"], row["unserved"])
            self.assertTrue(all(0 <= i < len(lanes) for i in row["failed"] + row["degraded"]))
            self.assertTrue(all(sites[i][1] in ("hub", "depot") for i in row["outages"]))
            self.assertEqual(sum(sites[i][5] for i in row["isolated_points"]), row["isolated"])
        self.assertEqual(len(r["quarters"]), len(plans.QUARTERS) + 1)
        self.assertIsNone(r["quarters"][0]["changes"])
        self.assertTrue(all(q["changes"]["rows"] for q in r["quarters"][1:]))
        details = r["events"]["details"]
        self.assertGreaterEqual(len(details), SMALL.top_events)
        for d in details.values():
            self.assertTrue(set(d["indexes"]) == {"max_flow", "sssp", "connectivity"})
        json.dumps(r, allow_nan=False)

    def test_exclusive_projects_conflict_in_merges(self) -> None:
        net, counters = network.generate(7)
        current = plans.history(net, counters)[-1][1]
        by_id = {p.id: plans.project_version(p, current, net, counters)[0] for p in plans.PROJECTS}
        with self.assertRaises(cg.MergeConflictError) as raised:
            network.merge(by_id["tomei-4"], by_id["tomei-6"], "both widenings", counters)
        lanes = {network.key(*c.edge) for c in raised.exception.conflicts if c.edge is not None}
        self.assertEqual(lanes, {network.key("hub:Aichi", "hub:Shizuoka"), network.key("hub:Kanagawa", "hub:Shizuoka")})
        with self.assertRaises(cg.MergeConflictError) as raised:
            network.merge(by_id["okinawa-dc-s"], by_id["okinawa-dc-l"], "both stock points", counters)
        (conflict,) = raised.exception.conflicts
        self.assertEqual((conflict.edge, conflict.base), (("SRC", "hub:Okinawa"), None))
        both = network.merge(by_id["kanto-ring"], by_id["ariake-ferry"], "ring and ferry", counters)
        self.assertTrue(both.has_lane("hub:Kanagawa", "hub:Saitama"))
        self.assertTrue(both.has_lane("hub:Kumamoto", "hub:Nagasaki"))
        self.assertFalse(current.has_lane("hub:Kanagawa", "hub:Saitama"))

    def test_okinawa_only_receives(self) -> None:
        net, _ = network.generate(7)
        pref = network.prefecture
        arcs = [(u, v) for u, v, _ in net.root.cap.edges()]
        outbound = [(u, v) for u, v in arcs if pref(u) == "Okinawa" and pref(v) not in ("Okinawa", "")]
        inbound = [(u, v) for u, v in arcs if pref(v) == "Okinawa" and pref(u) != "Okinawa"]
        self.assertEqual(outbound, [])
        self.assertEqual(sorted(inbound), [("hub:Kagoshima", "hub:Okinawa"), ("hub:Tokyo", "hub:Okinawa")])

    def test_an_event_branch_differs_exactly_by_its_actions(self) -> None:
        net, counters = network.generate(7)
        current = plans.history(net, counters)[-1][1]
        for event in hazards.Hazards(net.registry).sample(25, 11):
            branch = hazards.Hazards.apply(event, current, counters)
            d = cg.diff(current.time, branch.time)
            outages = {a.site for a in event.actions if a.op == "outage" and current.cap.has_node(a.site)}
            failed = {a.lane for a in event.actions if a.op == "fail" and current.has_lane(*a.lane)}
            self.assertEqual(set(d.removed_nodes), outages)
            # Lanes of a site that went down disappear with it, failed or not.
            removed = {k for k in (network.key(u, v) for u, v, _ in d.removed_edges) if not outages & set(k)}
            self.assertEqual(removed, {k for k in failed if not outages & set(k)})
            degraded = {network.key(u, v) for u, v, _, _ in d.weight_changes}
            self.assertTrue(degraded <= {a.lane for a in event.actions if a.op == "degrade"})

    def test_event_rows_replay_the_changes_of_the_branch(self) -> None:
        # The replay lists exactly the lanes the event's branch lost or slowed down: a lane of a
        # site that went down disappears with the site, so it is neither failed nor degraded.
        # Event 25 of the default run (a flood that takes the Himeji depot down) used to report
        # the depot's feeder as degraded and 15 degraded and 27 failed last-mile lanes.
        run = lab.Lab(lab.Params())
        reg = run.net.registry
        current = plans.history(run.net, run.counters)[-1][1]
        analyzer = engine.Analyzer(current, run.prefecture)
        lanes = [k for k, link in sorted(reg.links.items()) if link.kind != "last"]
        lane_index = {k: i for i, k in enumerate(lanes)}
        sites = list(reg.sites)
        site_index = {s: i for i, s in enumerate(sites)}
        events = hazards.Hazards(reg).sample(26, run.p.seed * 1009 + 1)[25:]
        events += hazards.Hazards(reg).sample(40, 11)
        replayed: dict[hazards.Event, dict[str, Any]] = {}
        for event in events:
            outcome, branch, _ = analyzer.evaluate(event, run.counters, run.telemetry)
            (row,) = run._event_rows([event], [outcome], [outcome], current, lane_index, site_index)
            r = replayed[event] = dict(zip(lab.EVENT_COLUMNS, row, strict=True))
            d = cg.diff(current.time, branch.time)
            down = set(d.removed_nodes)
            self.assertEqual({sites[i] for i in r["outages"]}, down)
            cut = {network.key(u, v) for u, v, _ in d.removed_edges if down.isdisjoint((u, v))}
            slowed = {network.key(u, v) for u, v, _, _ in d.weight_changes}
            for changed, trunk, local in ((cut, "failed", "local_failed"), (slowed, "degraded", "local_degraded")):
                self.assertEqual({lanes[i] for i in r[trunk]}, {k for k in changed if k in lane_index}, event.id)
                self.assertEqual(r[local], len({k for k in changed if k not in lane_index}), event.id)
        flood = events[0]
        feeder = network.key("depot:Hyogo:Himeji", "hub:Hyogo")
        self.assertIn(hazards.Action("outage", site="depot:Hyogo:Himeji"), flood.actions)
        self.assertIn(feeder, {a.lane for a in flood.actions if a.op == "degrade"})
        self.assertNotIn(lane_index[feeder], replayed[flood]["degraded"])
        self.assertEqual((replayed[flood]["local_failed"], replayed[flood]["local_degraded"]), (6, 3))

    def test_earthquake_magnitudes_respect_their_region(self) -> None:
        net, _ = network.generate(7)
        caps = {z[0]: z[6] for z in hazards.QUAKE_ZONES} | {"inland": hazards.INLAND_MAX_MAGNITUDE}
        quakes = [e for e in hazards.Hazards(net.registry).sample(400, 3) if e.kind == "earthquake"]
        self.assertGreater(len(quakes), 50)
        for e in quakes:
            zone = e.label.rsplit("(", 1)[1].rstrip(")")
            self.assertTrue(6.0 <= e.severity <= caps[zone], (e.label, e.severity))

    def test_band_footprints_reach_every_lane_within_their_width(self) -> None:
        distance = geography.segments_distance_km
        # A lane crossing a band away from every endpoint and from its midpoint.
        lane, band = ((0.0, 0.0), (0.0, 4.0)), ((-3.0, 1.0), (1.0, 1.4))
        sampled = [geography.segment_distance_km(*p, *band) for p in (*lane, (0.0, 2.0))]
        sampled += [geography.segment_distance_km(*p, *lane) for p in band]
        self.assertGreater(min(sampled), 50)
        self.assertEqual(distance(*lane, *band), 0.0)
        self.assertEqual(distance(*band, *lane), 0.0)
        # A near miss: the distance from the closest endpoint.
        miss = distance((0.0, 0.0), (0.0, 1.0), (0.01, 0.5), (1.0, 0.5))
        self.assertGreater(miss, 0)
        self.assertAlmostEqual(miss, geography.segment_distance_km(0.01, 0.5, (0.0, 0.0), (0.0, 1.0)))
        # Collinear segments: overlapping, touching and apart.
        self.assertEqual(distance((0.0, 0.0), (0.0, 2.0), (0.0, 1.0), (0.0, 3.0)), 0.0)
        self.assertEqual(distance((0.0, 0.0), (0.0, 1.0), (0.0, 1.0), (0.0, 3.0)), 0.0)
        self.assertGreater(distance((0.0, 0.0), (0.0, 1.0), (0.0, 2.0), (0.0, 3.0)), 100)
        # Event 76 of the default run: a typhoon band crossing the Tokyo-Okinawa sea route away from
        # the sampled points used to be missed; the route now fails, as a sea route almost always
        # does inside a typhoon.
        net, _ = network.generate(7)
        h = hazards.Hazards(net.registry)
        event = h.sample(77, lab.Params().seed * 1009 + 1)[76]
        route = network.key("hub:Okinawa", "hub:Tokyo")
        self.assertEqual((event.kind, event.footprint.shape), ("typhoon", "band"))
        self.assertEqual(h._link_distance(event.footprint, route), 0.0)
        self.assertEqual([a.op for a in event.actions if a.lane == route], ["fail"])


@dataclasses.dataclass(frozen=True)
class Small:
    """The small network of the oracle tests (density 0.1) after its two years of history."""

    net: network.Network
    counters: network.Counters
    current: network.Version
    hazards: hazards.Hazards


@functools.cache
def small() -> Small:
    net, counters = network.generate(7, density=0.1)
    current = plans.history(net, counters)[-1][1]
    return Small(net, counters, current, hazards.Hazards(net.registry))


def no_realization() -> Any:
    """Patches event realization out: the strata depend only on the draws made before it."""
    return mock.patch.object(hazards.Hazards, "_realize", lambda *args: ())


def lossy_sample(fx: Small, keys: list[str], per: int, seed: int) -> list[hazards.Event]:
    """Events drawn from the given strata, ``per`` each."""
    rng = random.Random(seed)
    return [fx.hazards.draw(n, key, rng) for n, key in enumerate(k for k in keys for _ in range(per))]


#: Strata whose events often leave demand unserved on the small network (Okinawa's sea routes,
#: Kanto, Kyushu) and others that rarely do.
LOSSY = [
    "typhoon/0-0-1",
    "typhoon/0-1-0",
    "typhoon/1-2-1",
    "earthquake/Tokyo inland/M7",
    "earthquake/Kyushu/M7",
    "earthquake/Nankai Trough/M8",
    "flood/Tokyo/Tokyo",
    "flood/Fukuoka/Kitakyushu",
    "snow/Niigata/Niigata",
]


class StratifiedSampling(unittest.TestCase):
    def test_strata_have_the_generators_exact_probabilities(self) -> None:
        table = sampling.strata()
        self.assertAlmostEqual(math.fsum(s.prob for s in table.values()), 1.0, places=12)
        for kind, share in hazards.KINDS:
            self.assertAlmostEqual(math.fsum(s.prob for s in table.values() if s.kind == kind), share, places=12)
        weight = sum(z[5] for z in hazards.QUAKE_ZONES)
        for name, *_, w, _ in hazards.QUAKE_ZONES:
            zone = math.fsum(s.prob for s in table.values() if s.kind == "earthquake" and s.area == name)
            self.assertAlmostEqual(zone, 0.30 * (1 - hazards.INLAND_SHARE) * w / weight, places=12)
        sampling.check_rates(table, sampling.RATES)
        # The generator's own frequencies agree with them (20,000 draws; 5 standard errors).
        fx = small()
        with no_realization():
            drawn = fx.hazards.sample(20000, 99)
        by_area = Counter((table[e.stratum].kind, table[e.stratum].area) for e in drawn)
        by_band = Counter((e.kind, e.stratum.rsplit("/", 1)[-1]) for e in drawn if e.kind == "earthquake")
        expected_area: dict[tuple[str, str], float] = {}
        expected_band: dict[tuple[str, str], float] = {}
        for s in table.values():
            expected_area[s.kind, s.area] = expected_area.get((s.kind, s.area), 0.0) + s.prob
            if s.kind == "earthquake":
                band = ("earthquake", s.key.rsplit("/", 1)[-1])
                expected_band[band] = expected_band.get(band, 0.0) + s.prob
        for observed, expected in ((by_area, expected_area), (by_band, expected_band)):
            for k, prob in expected.items():
                se = math.sqrt(prob * (1 - prob) / len(drawn))
                with self.subTest(stratum=k):
                    self.assertLessEqual(abs(observed.get(k, 0) / len(drawn) - prob), 5 * se + 1e-4)

    def test_conditional_draws_stay_in_their_stratum(self) -> None:
        fx = small()
        rng = random.Random(4)
        caps = {z[0]: z[6] for z in hazards.QUAKE_ZONES}
        with no_realization():
            for key in sampling.strata():
                for _ in range(2):
                    e = fx.hazards.draw(0, key, rng)
                    with self.subTest(stratum=key):
                        self.assertEqual(e.stratum, key)
                        parts = key.split("/")
                        if parts[0] == "earthquake":
                            cap = hazards.INLAND_MAX_MAGNITUDE if parts[1] == "inland" else caps[parts[1]]
                            lo, hi = hazards.band_range(parts[-1], cap)
                            self.assertTrue(lo <= e.severity < hi, e.severity)
                        elif parts[0] == "typhoon":
                            row, col, _ = parts[1].split("-")
                            got = hazards.typhoon_stratum(e.footprint.lat, e.footprint.lon, 1000.0).split("-")
                            self.assertEqual(got[:2], [row, col])
                        else:
                            anchor = hazards.anchors(parts[1])[
                                [hazards.anchor_name(parts[1], k) for k in range(len(hazards.anchors(parts[1])))].index(
                                    parts[2]
                                )
                            ]
                            spread = 0.3 if parts[0] == "snow" else 0.15
                            self.assertLess(abs(e.footprint.lat - anchor[0]), 6 * spread)
                            self.assertLess(abs(e.footprint.lon - anchor[1]), 6 * spread)
        with self.assertRaisesRegex(ValueError, "unknown stratum"):
            fx.hazards.draw(0, "volcano/Kagoshima/Sakurajima", rng)

    def test_the_annual_magnitude_weights_have_mean_one(self) -> None:
        # The ratio of two truncated exponential densities averages 1 under the generator's law:
        # checked by quadrature and on the generator's own magnitudes.
        fx = small()
        for name, *_, cap in hazards.QUAKE_ZONES:
            steps = 20000
            h = (cap - 6.0) / steps
            mean = h * math.fsum(
                hazards.magnitude_density(6.0 + (j + 0.5) * h, cap, sampling.ANNUAL_MAGNITUDE_RATE)
                for j in range(steps)
            )
            self.assertAlmostEqual(mean, 1.0, places=6, msg=name)
        with no_realization():
            quakes = [e for e in fx.hazards.sample(20000, 5) if e.kind == "earthquake"]
        ratios = [sampling.magnitude_ratio(e) for e in quakes]
        se = statistics.stdev(ratios) / math.sqrt(len(ratios))
        self.assertLess(abs(statistics.fmean(ratios) - 1.0), 5 * se)
        typhoon = next(e for e in fx.hazards.sample(5, 1) if e.kind != "earthquake")
        self.assertEqual(sampling.magnitude_ratio(typhoon), 1.0)

    def test_allocation_and_rates_reject_bad_input(self) -> None:
        table = sampling.strata()
        with self.assertRaises(ValueError):
            sampling.allocate(table, 0, 2)
        with self.assertRaises(ValueError):
            sampling.allocate(table, 10, -1)
        counts = sampling.allocate(table, 400, 0)
        self.assertEqual(sum(counts.values()), 400)
        rates = dict(sampling.RATES)
        missing = dict(rates)
        del missing["typhoon", "Japan"]
        with self.assertRaisesRegex(ValueError, "missing"):
            sampling.check_rates(table, missing)
        with self.assertRaisesRegex(ValueError, "unknown"):
            sampling.check_rates(table, rates | {("tsunami", "Japan"): 1.0})
        with self.assertRaisesRegex(ValueError, "positive"):
            sampling.check_rates(table, rates | {("typhoon", "Japan"): 0.0})
        curve = sampling.exceedance([0.5, 0.25, 0.25, 1.0], [10.0, 30.0, 10.0, 0.0])
        self.assertEqual(curve, [(30.0, 0.25), (10.0, 1.0)])
        self.assertEqual([sampling.return_level(curve, t) for t in (1, 2, 4, 5)], [10.0, 10.0, 30.0, 30.0])


class RecoveryChains(unittest.TestCase):
    def test_recovery_chains_rebuild_every_state_and_end_intact(self) -> None:
        fx = small()
        reg = fx.net.registry
        events = lossy_sample(fx, LOSSY, 3, 21)
        steps = 0
        for e in events:
            effect = hazards.Hazards.effect(e, fx.current)
            plan = recovery.schedule(e, effect, reg)
            self.assertTrue(all(1 <= d <= recovery.DAYS[-1] for d in plan.repairs))
            last = None
            for k, version in recovery.chain(e, plan, fx.current, fx.counters):
                direct = hazards.apply_effect(plan.state(recovery.DAYS[k]), fx.current, fx.counters, "direct")
                self.assertEqual(version.cap.content_digest(), direct.cap.content_digest())
                self.assertEqual(version.time.content_digest(), direct.time.content_digest())
                last, steps = version, steps + 1
            assert last is not None
            if effect.outages or effect.failed or effect.degraded:
                self.assertEqual(last.cap.content_digest(), fx.current.cap.content_digest())
                self.assertEqual(last.time.content_digest(), fx.current.time.content_digest())
        self.assertGreater(steps, 2 * len(events))


class DerivedFragments(unittest.TestCase):
    def test_fragments_match_a_fresh_connectivity_index(self) -> None:
        fx = small()
        analyzer = engine.Analyzer(fx.current, {s: network.prefecture(s) for s in fx.net.points})
        telemetry = engine.Telemetry()
        split = 0
        for e in lossy_sample(fx, LOSSY, 6, 26):
            outcome, branch, _ = analyzer.evaluate(e, fx.counters, telemetry, check=True)
            self.assertEqual(outcome.kpi.fragments, cg.connectivity(branch.time).component_count)
            split += outcome.kpi.fragments > 1
        self.assertGreater(split, 3)
        self.assertEqual(telemetry.checked, telemetry.derived)
        self.assertGreater(telemetry.labelled, 0)


if __name__ == "__main__":
    unittest.main()
