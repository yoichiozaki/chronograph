"""End-to-end tests of the Resilience Lab example (``examples/resilience_lab``) against the
installed package: every evaluation matches a recomputation, runs are reproducible, investments
never make an event worse, exclusive projects conflict in merges, and the report the site renders
is internally consistent. The model extensions are checked against independent oracles on small
instances: the stratified estimators by exhaustive enumeration of every possible sample, recovery
chains and screened plan evaluations by fresh maximum flows on states built from scratch, the
branch-and-bound search by enumerating every portfolio, and the stable minimum cuts by enumerating
every cut and by raising capacities one at a time."""

from __future__ import annotations

import contextlib
import dataclasses
import functools
import io
import itertools
import json
import math
import random
import re
import statistics
import sys
import tempfile
import unittest
from collections import Counter
from fractions import Fraction
from pathlib import Path
from typing import Any, Literal
from unittest import mock

import chronograph as cg
from chronograph import algorithms as alg

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "examples"))

from resilience_lab import (  # noqa: E402
    cuts,
    engine,
    families,
    geography,
    hazards,
    lab,
    network,
    planning,
    plans,
    recovery,
    sampling,
)

SMALL = lab.Params(events=40, quarter_events=10, plan_events=12, plan_floor=0, check_every=1, top_events=4)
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
    out["families"]["solver"] = {k: v for k, v in out["families"]["solver"].items() if not k.startswith("seconds")}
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
        # raises inside the run. With check_every=1 every derived project state (planning sample,
        # independent sample and the portfolio on the main events) was rebuilt from scratch too.
        engine = self.report["engine"]
        self.assertEqual(engine["checked"], 2 * SMALL.events - engine["cache_hits"])
        self.assertEqual(engine["checked_reused"], engine["cache_hits"])
        self.assertGreater(engine["cache_hits"], 0)
        self.assertGreater(engine["modes"]["max_flow"]["incremental"], 0)
        self.assertGreater(engine["modes"]["sssp"]["incremental"], 0)
        recovered = engine["recovery"]
        self.assertGreater(recovered["candidate_states"], 0)
        self.assertEqual(recovered["checked"], recovered["candidate_states"])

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
        for option in ("--plan-floor", "--exact-limit"):
            name = option.removeprefix("--").replace("-", "_")
            with self.subTest(option=option):
                err = io.StringIO()
                with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as stopped:
                    main(["--density", "0.1", "--events", "1", option, "-1"])
                self.assertEqual(stopped.exception.code, 2)
                self.assertIn(f"argument {option}: must be at least 0, got -1", err.getvalue())
                with self.assertRaisesRegex(ValueError, f"^{name} must be at least 0"):
                    lab.Params(**{name: -1})
        # The lower valid boundary runs (no stratum floor, no exact search).
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "report.json"
            ones = ["--events", "1", "--quarter-events", "1", "--plan-events", "1", "--check-every", "1"]
            zeros = ["--plan-floor", "0", "--exact-limit", "0"]
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(main(["--density", "0.1", *ones, *zeros, "--out", str(out)]), 0)
            report = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(report["meta"]["params"]["events"], 1)
        self.assertEqual(report["plan"]["sample"]["events"], 1)
        self.assertTrue(all(not row["proved"] and row["nodes"] == 0 for row in report["plan"]["exact"]))

    def test_reported_sample_sizes_are_the_ones_used(self) -> None:
        # The quarterly sample is capped at the whole sample for Python callers too, and the report
        # states the counts used, not the requested ones; the stratified samples are independent of
        # the main one and state their allocation.
        params = lab.Params(events=1, density=0.1, plan_events=3, plan_floor=0, exact_limit=0)
        self.assertEqual((params.events, params.quarter_events, params.plan_events), (1, 1, 3))
        small = lab.run(params)
        self.assertEqual(small["meta"]["params"]["quarter_events"], 1)
        self.assertTrue(all(q["risk"]["events"] == 1 for q in small["quarters"]))
        for section in (small["plan"]["sample"], small["annual"]["sample"]):
            self.assertEqual((section["events"], section["covered_strata"]), (3, 3))
            self.assertLess(section["coverage"], 1)
        # Smaller requested samples are kept; a floor covers every stratum.
        self.assertTrue(all(q["risk"]["events"] == 10 for q in self.report["quarters"]))
        self.assertEqual(self.report["plan"]["sample"]["events"], SMALL.plan_events)
        table = sampling.strata()
        counts = sampling.allocate(table, 5, 1)
        self.assertEqual((len(counts), sum(counts.values())), (len(table), len(table)))
        self.assertEqual(min(counts.values()), 1)

    def test_the_portfolio_never_makes_an_event_worse(self) -> None:
        # Projects only add lanes, capacity or supply, so neither the maximum flow nor
        # reachability can drop under any event, on any day of its recovery.
        rows = self.rows()
        self.assertTrue(all(r["unserved_after"] <= r["unserved"] for r in rows))
        self.assertTrue(all(r["lost_after"] <= r["lost"] for r in rows))
        plan = self.report["plan"]
        self.assertLessEqual(plan["spent"], plan["budget"])
        self.assertLessEqual(plan["risk_after"]["expected_unserved"], plan["risk_before"]["expected_unserved"])
        self.assertLessEqual(plan["lost_after"], plan["lost_before"])
        self.assertLessEqual(plan["eal_after"], plan["baseline"]["eal"])
        annual = self.report["annual"]
        self.assertLessEqual(annual["after"]["eal"], annual["before"]["eal"])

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
            days = [row[0] for row in d["recovery"]]
            self.assertEqual(days[0], 0)
            self.assertEqual(days, sorted(set(days)))
            self.assertTrue(set(days) <= set(recovery.DAYS))
            unserved = [row[1] for row in d["recovery"]]
            self.assertEqual(unserved, sorted(unserved, reverse=True))  # repairs never hurt
            self.assertEqual(unserved[-1], 0)
        for row in rows:
            self.assertLessEqual(row["short_days"], recovery.DAYS[-1])
            self.assertEqual(row["lost"] == 0, row["unserved"] == 0)
            self.assertGreaterEqual(row["lost"], row["unserved"])  # a loss lasts at least a day
        self.assertAlmostEqual(r["risk"]["expected_lost"], statistics.fmean(x["lost"] for x in rows), places=1)
        # Annual figures: the breakdowns add up, the exceedance curve and return levels are monotone.
        rates = {(x["kind"], x["area"]): x["rate"] for x in r["annual"]["rates"]}
        self.assertEqual(rates, sampling.RATES)
        for side in ("before", "after"):
            a = r["annual"][side]
            self.assertAlmostEqual(sum(a["by_area"].values()), a["eal"], delta=0.1 * len(a["by_area"]) + 0.1)
            self.assertAlmostEqual(sum(a["by_step"]), a["eal"], delta=0.1 * len(a["by_step"]) + 0.1)
            losses = [x for x, _ in a["curve"]]
            self.assertEqual(losses, sorted(losses, reverse=True))
            frequencies = [f for _, f in a["curve"]]
            self.assertEqual(frequencies, sorted(frequencies))
            levels = [a["return_levels"][str(t)] for t in lab.RETURN_PERIODS]
            self.assertEqual(levels, sorted(levels))
        # The exact search is never worse than the greedy portfolio, and its bound covers both.
        plan = r["plan"]
        self.assertEqual(plan["exact"][-1]["greedy"]["portfolio"], plan["portfolio"])
        for row in plan["exact"]:
            self.assertLessEqual(row["best"]["eal"], row["greedy"]["eal"] + 1e-6)
            self.assertLessEqual(row["best"]["spent"], row["budget"])
            self.assertGreaterEqual(row["bound"] + 1e-6, plan["baseline"]["eal"] - row["best"]["eal"])
            self.assertTrue(0 <= row["gap"] <= 1)
        crit = r["risk"]["criticality"]
        self.assertLessEqual(crit["unique"], crit["shortfall_events"])
        self.assertLessEqual(crit["binding_events"], crit["shortfall_events"])
        json.dumps(r, allow_nan=False)

    def test_family_report_is_consistent(self) -> None:
        r = self.report
        fam = r["families"]
        total = fam["total_demand"]
        self.assertEqual(total, r["network"]["demand"])
        self.assertEqual([f["id"] for f in fam["families"]], [f.id for f in families.FAMILIES])
        self.assertEqual(sum(f["demand"] for f in fam["families"]), total)
        self.assertAlmostEqual(sum(f["share"] for f in fam["families"]), 1.0)
        # Every family keeps headroom, and the intact network serves all of them (the families
        # were chosen so), before and after the portfolio.
        self.assertTrue(all(f["production"] > f["demand"] for f in fam["families"]))
        self.assertEqual((fam["intact"]["multi"], fam["intact"]["multi_after"]), (0, 0))
        # The reference events are the ones detailed, and their single-commodity figures are the
        # main assessment's.
        by_id = {row["id"]: row for row in self.rows()}
        rows = fam["events"]
        self.assertEqual([str(row["id"]) for row in rows], list(r["events"]["details"]))
        for row in rows:
            event = by_id[row["id"]]
            self.assertEqual((row["single"], row["single_after"]), (event["unserved"], event["unserved_after"]))
            # Merging the families gives a single-commodity flow, and the portfolio only adds.
            self.assertGreaterEqual(row["multi"], row["single"])
            self.assertGreaterEqual(row["multi_after"], row["single_after"])
            self.assertLessEqual(row["multi_after"], row["multi"])
            self.assertAlmostEqual(sum(row["families"].values()), row["multi"], delta=0.01)
            self.assertAlmostEqual(sum(row["families_after"].values()), row["multi_after"], delta=0.01)
            self.assertTrue(all(0 <= i < len(r["geo"]["lanes"]) for i in row["priced"]))
            self.assertEqual(row["priced"], sorted(set(row["priced"])))
        summary = fam["summary"]
        gaps = [row["multi"] - row["single"] for row in rows]
        self.assertEqual(summary["events"], len(rows))
        self.assertEqual(summary["worse"], sum(1 for g in gaps if g > 0))
        self.assertAlmostEqual(summary["max_gap"], max(gaps), delta=0.01)
        self.assertAlmostEqual(summary["mean_multi"], statistics.fmean(row["multi"] for row in rows), delta=0.01)
        self.assertGreater(summary["worse"], 0)
        counts = Counter(i for row in rows for i in row["priced"])
        self.assertEqual(fam["lanes"], sorted(([i, n] for i, n in counts.items()), key=lambda x: (-x[1], x[0])))
        solver = fam["solver"]
        self.assertEqual(solver["solves"], 2 + 2 * len(rows))
        share = families.shares()
        demands = [site[5] for site in r["geo"]["sites"] if site[5] > 0]
        self.assertEqual(solver["commodities"], sum(1 for d in demands for x in families.split(d, share).values() if x))
        self.assertEqual(sum(f["production"] for f in fam["families"]), sum(r["geo"]["production"].values()))
        self.assertLessEqual(solver["float_basis_exact"], solver["solves"])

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
    projects: dict[str, planning.Candidate]


@functools.cache
def small() -> Small:
    net, counters = network.generate(7, density=0.1)
    current = plans.history(net, counters)[-1][1]
    projects = {
        p.id: planning.candidate(p, *plans.project_version(p, current, net, counters), current) for p in plans.PROJECTS
    }
    return Small(net, counters, current, hazards.Hazards(net.registry), projects)


def no_realization() -> Any:
    """Patches event realization out: the strata depend only on the draws made before it."""
    return mock.patch.object(hazards.Hazards, "_realize", lambda *args: ())


def brute_losses(fx: Small, events: list[hazards.Event], version: network.Version) -> dict[int, list[int]]:
    """Unserved demand of every event at every checkpoint span of its damage, each state built from
    the intact version with ``apply_effect`` and solved by a fresh (non-incremental) maximum flow."""
    reg = fx.net.registry
    demand = sum(version.demand().values())
    out: dict[int, list[int]] = {}
    for i, e in enumerate(events):
        steps = planning.horizon(e, reg)
        plan = recovery.schedule(e, hazards.Hazards.effect(e, version), reg)
        row = []
        for k in range(planning.STEPS):
            if k >= steps:
                row.append(0)
                continue
            state = hazards.apply_effect(plan.state(recovery.DAYS[k]), version, fx.counters, "oracle")
            row.append(demand - cg.max_flow(state.cap, network.SRC, network.SINK).value)
        if any(row):
            out[i] = row
    return out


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

    def test_estimators_are_unbiased_by_exhaustive_enumeration(self) -> None:
        # A finite population of three events per stratum stands for each stratum's conditional
        # distribution. Every possible stratified sample (two draws with replacement per stratum,
        # 9**3 samples) is enumerated with its probability: the expected estimates must equal the
        # population's exact expectations, per event and per year, and the expected squared
        # standard error the estimator's exact variance.
        fx = small()
        keys = ["typhoon/0-0-1", "earthquake/Tokyo inland/M7", "flood/Tokyo/Tokyo"]
        table = sampling.strata()
        population = {k: lossy_sample(fx, [k], 3, 11 + n) for n, k in enumerate(keys)}
        events = [e for k in keys for e in population[k]]
        flow = cg.max_flow(fx.current.cap, network.SRC, network.SINK, policy="dynamic")
        planner = planning.Planner(
            events, [1.0] * len(events), fx.net.registry, fx.counters, fx.current, lab._conflicts
        )
        base = planner.base(fx.current, flow)
        lost = {id(e): float(base.lost(i)) for i, e in enumerate(events)}
        self.assertGreater(sum(1 for v in lost.values() if v > 0), 2)
        area_prob: dict[tuple[str, str], float] = {}
        for s in table.values():
            area_prob[s.kind, s.area] = area_prob.get((s.kind, s.area), 0.0) + s.prob
        per_event = per_year = variance = 0.0
        for k in keys:
            s = table[k]
            ys = [lost[id(e)] for e in population[k]]
            mean = statistics.fmean(ys)
            per_event += s.prob * mean
            rate = sampling.RATES[s.kind, s.area] * s.prob / area_prob[s.kind, s.area]
            per_year += rate * statistics.fmean(
                sampling.magnitude_ratio(e) * y for e, y in zip(population[k], ys, strict=True)
            )
            variance += s.prob**2 / 2 * statistics.fmean((y - mean) ** 2 for y in ys)
        expected = [0.0, 0.0, 0.0]
        pairs = list(itertools.product(range(3), repeat=2))
        for choice in itertools.product(pairs, repeat=len(keys)):
            drawn = [population[k][j] for k, pair in zip(keys, choice, strict=True) for j in pair]
            sample = sampling.Sample(drawn, dict.fromkeys(keys, 2), table)
            ys = [lost[id(e)] for e in drawn]
            weights = sample.weights()
            expected[0] += sampling.total(weights, ys)
            expected[1] += sampling.total(sample.annual_weights(), ys)
            expected[2] += sampling.standard_error(sample, weights, ys) ** 2
        n = len(pairs) ** len(keys)
        self.assertAlmostEqual(expected[0] / n, per_event, delta=1e-9 * per_event)
        self.assertAlmostEqual(expected[1] / n, per_year, delta=1e-9 * per_year)
        self.assertAlmostEqual(expected[2] / n, variance, delta=1e-9 * variance)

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


class RecoveryAndPlanning(unittest.TestCase):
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

    def test_lost_pallet_days_match_fresh_states(self) -> None:
        fx = small()
        events = lossy_sample(fx, LOSSY, 3, 22)
        flow = cg.max_flow(fx.current.cap, network.SRC, network.SINK, policy="dynamic")
        planner = planning.Planner(
            events, [1.0] * len(events), fx.net.registry, fx.counters, fx.current, lab._conflicts
        )
        base = planner.base(fx.current, flow)
        self.assertEqual(base.losses, brute_losses(fx, events, fx.current))
        self.assertGreater(len(base.losses), 5)
        for row in base.losses.values():
            self.assertEqual(row, sorted(row, reverse=True))  # repairs never hurt
        self.assertTrue(any(len({u for u in row if u}) > 1 for row in base.losses.values()))  # partial repairs
        # The day-0 states may come from an earlier evaluation (the main assessment's branches).
        first = {}
        for i, e in enumerate(events):
            branch = hazards.Hazards.apply(e, fx.current, fx.counters)
            first[i] = (branch, flow.at(branch.cap))
        again = planning.Planner(events, [1.0] * len(events), fx.net.registry, fx.counters, fx.current, lab._conflicts)
        self.assertEqual(again.base(fx.current, flow, first=first).losses, base.losses)

    def test_screened_plans_match_full_evaluation(self) -> None:
        # Projects are evaluated only where they cross the plan's cut, from states derived from the
        # plan's own; the losses must equal fresh flows on every event and checkpoint, also for
        # plans grown project by project (cuts a project did not cross are shared, without its arcs).
        fx = small()
        events = lossy_sample(fx, LOSSY, 4, 23)
        flow = cg.max_flow(fx.current.cap, network.SRC, network.SINK, policy="dynamic")
        planner = planning.Planner(
            events, [1.0] * len(events), fx.net.registry, fx.counters, fx.current, lab._conflicts, check_every=1
        )
        plan = planner.base(fx.current, flow)
        sequence = ["okinawa-dc-s", "kanto-ring", "naha-roro", "tomei-4", "ariake-ferry", "osaka-kyushu-ferry"]
        screened = 0
        for pid in sequence:
            trial = planner.extend(plan, fx.projects[pid])
            assert trial.plan is not None
            plan = trial.plan
            screened += trial.screened
            with self.subTest(plan=plan.projects):
                self.assertEqual(plan.losses, brute_losses(fx, events, plan.version))
        self.assertGreater(screened, 0)
        self.assertEqual(planner.stats.checked, planner.stats.evaluated)
        # The same set of projects in another order gives the same losses (remembered or not).
        reordered = planner.base(fx.current, flow)
        for pid in reversed(sequence):
            trial = planner.extend(reordered, fx.projects[pid])
            assert trial.plan is not None
            reordered = trial.plan
        self.assertEqual(reordered.losses, plan.losses)
        # A conflicting alternative cannot be merged into a plan with the other one.
        trial = planner.extend(plan, fx.projects["tomei-6"])
        self.assertIsNone(trial.plan)
        lanes = {
            (str(lane[0]), str(lane[1])) for lane in (c["lane"] for c in trial.conflicts) if isinstance(lane, list)
        }
        widened = {network.key("hub:Aichi", "hub:Shizuoka"), network.key("hub:Kanagawa", "hub:Shizuoka")}
        self.assertEqual(lanes, widened)

    def test_branch_and_bound_finds_the_best_portfolio(self) -> None:
        # Every feasible portfolio of seven projects (one pair of alternatives) within the budget is
        # evaluated with fresh flows; the search must find the lowest loss and bound it.
        fx = small()
        events = lossy_sample(fx, LOSSY, 3, 24)
        weights = [0.1 + 0.05 * (i % 7) for i in range(len(events))]
        flow = cg.max_flow(fx.current.cap, network.SRC, network.SINK, policy="dynamic")
        planner = planning.Planner(events, weights, fx.net.registry, fx.counters, fx.current, lab._conflicts)
        base = planner.base(fx.current, flow)
        ids = [
            "okinawa-dc-s",
            "okinawa-dc-l",
            "naha-roro",
            "kanto-ring",
            "ariake-ferry",
            "osaka-kyushu-ferry",
            "tomei-4",
        ]
        cands = [fx.projects[i] for i in ids]
        budget = 60

        def value(losses: dict[int, list[int]]) -> float:
            return math.fsum(weights[i] * recovery_lost(row) for i, row in losses.items())

        best_set: tuple[str, ...] = ()
        best_value = value(brute_losses(fx, events, fx.current))
        for r in range(1, len(ids) + 1):
            for subset in itertools.combinations(cands, r):
                if sum(c.project.cost for c in subset) > budget:
                    continue
                version = fx.current
                try:
                    for c in subset:
                        version = network.merge(version, c.version, "oracle", fx.counters)
                except cg.MergeConflictError:
                    continue
                v = value(brute_losses(fx, events, version))
                if v < best_value - 1e-9:
                    best_value, best_set = v, tuple(sorted(c.project.id for c in subset))
        everything = lab.union("everything", "all", lab.dominant(cands), fx.current, fx.counters)
        self.assertTrue(best_set)
        self.assertNotIn("okinawa-dc-s", everything.project.note.split(", "))
        strongest = planner.evaluate(base, everything, everything.version).plan
        assert strongest is not None
        greedy, _, _ = planner.greedy(base, cands, budget)
        for incumbent in (base, greedy):
            found, bound, nodes, proved = planner.best(base, cands, budget, strongest, incumbent, 10000)
            self.assertTrue(proved)
            self.assertAlmostEqual(found.value, best_value, delta=1e-6)
            self.assertLessEqual(found.cost, budget)
            self.assertAlmostEqual(bound, base.value - best_value, delta=1e-6)
            if incumbent is base:
                self.assertGreater(nodes, 0)
        self.assertGreaterEqual(greedy.value, best_value - 1e-6)
        lazy, _ = planner.lazy_greedy(base, cands, budget, {c.project.id: planner.extend(base, c) for c in cands})
        self.assertGreaterEqual(lazy.value, best_value - 1e-6)
        self.assertLessEqual(lazy.cost, budget)
        # A search stopped early reports an upper bound that still covers the optimum.
        _, early, _, finished = planner.best(base, cands, budget, strongest, base, 1)
        self.assertFalse(finished)
        self.assertGreaterEqual(early + 1e-6, base.value - best_value)
        with self.assertRaises(cg.MergeConflictError):
            lab.union("both", "both", cands[:2], fx.current, fx.counters)


def recovery_lost(row: list[int]) -> int:
    return sum(u * s for u, s in zip(row, recovery.SPANS, strict=True))


def version_of(arcs: list[tuple[str, str, int]]) -> network.Version:
    g = cg.Graph(directed=True)
    g.add_nodes(sorted({n for u, v, _ in arcs for n in (u, v)} | {network.SRC, network.SINK}))
    g.add_edges(arcs)
    t = cg.Graph(directed=False)
    t.add_nodes([network.SRC])
    return network.Version("test", g.commit("cap"), t.commit("time"))


def all_minimum_cuts(version: network.Version) -> list[frozenset[tuple[str, str]]]:
    """The arcs of every minimum cut, by enumerating every source side."""
    snap = version.cap
    arcs_ = snap.edges()
    inner = [n for n in snap.nodes() if n not in (network.SRC, network.SINK)]
    found: dict[int, list[frozenset[tuple[str, str]]]] = {}
    for r in range(len(inner) + 1):
        for side in itertools.combinations(inner, r):
            s = {network.SRC, *side}
            crossing = frozenset((u, v) for u, v, _ in arcs_ if u in s and v not in s)
            found.setdefault(sum(w for u, v, w in arcs_ if (u, v) in crossing), []).append(crossing)
    return found[min(found)]


class StableCuts(unittest.TestCase):
    def check(self, version: network.Version) -> cuts.Cuts:
        flow = cg.max_flow(version.cap, network.SRC, network.SINK, policy="dynamic")
        found, _ = cuts.CutFinder(version, network.Counters()).cuts(hazards.Effect((), (), ()), version.cap, flow)
        every = all_minimum_cuts(version)
        self.assertEqual(found.binding, frozenset.intersection(*every))
        self.assertEqual(found.unique, len({c for c in every}) == 1 and len(every) == 1)
        self.assertIn(found.minimal, every)
        self.assertIn(found.maximal, every)
        # Binding arcs are exactly those whose extra unit of capacity raises the flow.
        for u, v, w in version.cap.edges():
            g = version.cap.branch()
            g.set_weight(u, v, w + 1)
            raised = cg.max_flow(g.commit("plus one"), network.SRC, network.SINK).value > flow.value
            self.assertEqual(raised, (u, v) in found.binding, (u, v))
        return found

    def test_series_bottlenecks_have_no_binding_arc(self) -> None:
        found = self.check(version_of([("SRC", "a", 5), ("a", "b", 3), ("b", "c", 3), ("c", "SINK", 9)]))
        self.assertFalse(found.unique)
        self.assertEqual((found.minimal, found.maximal, found.binding), ({("a", "b")}, {("b", "c")}, frozenset()))
        found = self.check(version_of([("SRC", "a", 5), ("a", "b", 2), ("b", "c", 3), ("c", "SINK", 9)]))
        self.assertTrue(found.unique)
        self.assertEqual(found.lanes(found.binding), {("a", "b")})

    def test_random_networks_match_every_minimum_cut(self) -> None:
        rng = random.Random(8)
        nodes = ["SRC", "a", "b", "c", "d", "e", "SINK"]
        unique = 0
        for _ in range(60):
            arcs_ = {(u, v): rng.randint(1, 4) for u in nodes[:-1] for v in nodes[1:] if u != v and rng.random() < 0.45}
            found = self.check(version_of([(u, v, w) for (u, v), w in sorted(arcs_.items())]))
            unique += found.unique
        self.assertTrue(0 < unique < 60)

    def test_event_cuts_bind_where_capacity_helps(self) -> None:
        fx = small()
        finder = cuts.CutFinder(fx.current, fx.counters)
        flow = cg.max_flow(fx.current.cap, network.SRC, network.SINK, policy="dynamic")
        checked = 0
        for e in lossy_sample(fx, LOSSY, 3, 25):
            effect = hazards.Hazards.effect(e, fx.current)
            branch = hazards.apply_effect(effect, fx.current, fx.counters, "event")
            moved = flow.at(branch.cap)
            found, _ = finder.cuts(effect, branch.cap, moved)
            if sum(fx.current.demand().values()) == moved.value:
                continue
            for lane in found.lanes(found.minimal):
                g = branch.cap.branch()
                for a, b in network.arcs(*lane):
                    if branch.cap.has_edge(a, b):
                        g.set_weight(a, b, branch.cap.weight(a, b) + 1)
                raised = cg.max_flow(g.commit("plus one"), network.SRC, network.SINK).value > moved.value
                self.assertEqual(raised, lane in found.lanes(found.binding), lane)
                checked += 1
        self.assertGreater(checked, 5)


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


def family_arc_optimum(model: families.FamilyModel, snap: cg.Snapshot) -> Fraction:
    """The demand the families can deliver on ``snap`` by the arc formulation with one flow per
    family (no paths, no column generation), solved exactly by ``linear_program``."""
    arcs_ = [(u, v, w) for u, v, w in snap.edges() if u != v]
    ids = [f.id for f in families.FAMILIES]
    flow = {(k, a): i for i, (k, a) in enumerate(itertools.product(ids, range(len(arcs_))))}
    targets = [(k, p) for p, parts in model.demand.items() if snap.has_node(p) for k, d in parts.items() if d > 0]
    served = {kp: len(flow) + i for i, kp in enumerate(targets)}
    rows: list[tuple[dict[int, int], Literal["<=", "==", ">="], int]] = []
    for k in ids:
        balance: dict[str, dict[int, int]] = {v: {} for v in snap.nodes() if v != families.source(k)}
        for a, (u, v, _) in enumerate(arcs_):
            if v in balance:
                balance[v][flow[k, a]] = 1
            if u in balance:
                balance[u][flow[k, a]] = -1
        for (j, p), col in served.items():
            if j == k:
                balance[p][col] = -1
        rows.extend((coeffs, "==", 0) for coeffs in balance.values() if coeffs)
    rows.extend(({flow[k, a]: 1 for k in ids}, "<=", w) for a, (_, _, w) in enumerate(arcs_))
    bounds: list[tuple[int, int | None]] = [(0, None)] * len(flow) + [(0, model.demand[p][k]) for k, p in targets]
    objective = [0] * len(flow) + [1] * len(targets)
    result = alg.linear_program(objective, rows, bounds=bounds, maximize=True)
    assert result.status == "optimal" and result.objective is not None
    return result.objective


class ProductFamilies(unittest.TestCase):
    """The product-family model (multicommodity flows) on the small network, against the
    single-commodity maximum flow and an arc formulation solved independently."""

    def test_shares_and_splits_are_exact(self) -> None:
        share = families.shares()
        plant = {name: Fraction(str(s)) for name, s in geography.PLANTS}
        self.assertEqual(share, {f.id: sum((plant[p] for p in f.plants), Fraction(0)) for f in families.FAMILIES})
        self.assertEqual(sum(share.values()), 1)
        rng = random.Random(262)
        for total in [0, 1, 2, 3, *(rng.randrange(10_000) for _ in range(300))]:
            parts = families.split(total, share)
            self.assertEqual(sum(parts.values()), total)
            floor = {k: int(total * w) for k, w in share.items()}
            self.assertTrue(all(parts[k] - floor[k] in (0, 1) for k in share))
            # Largest remainders first.
            rest = {k: total * w - floor[k] for k, w in share.items()}
            up = [rest[k] for k in share if parts[k] > floor[k]]
            down = [rest[k] for k in share if parts[k] == floor[k]]
            self.assertTrue(not up or not down or min(up) >= max(down))
        third = Fraction(1, 3)
        self.assertEqual(families.split(2, {"a": third, "b": third, "c": third}), {"a": 1, "b": 1, "c": 0})

    def test_families_add_up_to_the_capacity_layer(self) -> None:
        fx = small()
        model = families.FamilyModel(fx.current.demand())
        g = model.graph(fx.current, network.Counters())
        for node, capacity in fx.current.cap.neighbors(network.SRC):
            sources = [families.source(f.id) for f in families.FAMILIES]
            parts = {s: g.weight(s, node) for s in sources if g.has_edge(s, node)}
            self.assertEqual(sum(parts.values()), capacity, node)
            if node in model.plant_family:
                self.assertEqual(list(parts), [families.source(model.plant_family[node])])
        self.assertTrue(all(sum(model.demand[p].values()) == d for p, d in fx.current.demand().items()))
        # A branch of the capacity layer: the same arcs, plus those of the family sources.
        self.assertEqual({e for e in g.edges() if not e[0].startswith("SRC:")}, set(fx.current.cap.edges()))

    def test_one_family_is_the_single_commodity_maximum_flow(self) -> None:
        fx = small()
        counters = network.Counters()
        one = (families.Family("all", "Everything", tuple(name for name, _ in geography.PLANTS)),)
        short = 0
        with mock.patch.object(families, "FAMILIES", one):
            model = families.FamilyModel(fx.current.demand())
            events = lossy_sample(fx, LOSSY, 1, 28)
            for version in [fx.current, *(hazards.Hazards.apply(e, fx.current, counters) for e in events)]:
                want = cg.max_flow(version.cap, network.SRC, network.SINK).value
                self.assertEqual(model.evaluate(version, counters).delivered, want)
                short += want < model.total
        self.assertGreater(short, 2)

    def test_families_match_the_arc_formulation(self) -> None:
        fx = small()
        counters = network.Counters()
        model = families.FamilyModel(fx.current.demand())
        demand = model.family_demand()
        worse = 0
        events = lossy_sample(fx, LOSSY, 2, 27)
        for version in [fx.current, *(hazards.Hazards.apply(e, fx.current, counters) for e in events)]:
            got = model.evaluate(version, counters)
            self.assertEqual(got.delivered, family_arc_optimum(model, model.graph(version, counters)))
            self.assertEqual(sum(got.per_family.values()), got.delivered)
            self.assertTrue(all(0 <= v <= demand[k] for k, v in got.per_family.items()))
            single = cg.max_flow(version.cap, network.SRC, network.SINK).value
            self.assertLessEqual(got.delivered, single)
            worse += got.delivered < single
        self.assertGreater(worse, 1)

    def test_prices_bound_the_value_of_capacity(self) -> None:
        # By the certificate, every priced arc is saturated and one more unit of capacity on an
        # arc raises the delivered demand by at most its price: by nothing on an unpriced one.
        fx = small()
        counters = network.Counters()
        model = families.FamilyModel(fx.current.demand())
        raised_by = Counter[str]()
        for e in lossy_sample(fx, LOSSY, 1, 27):
            g = model.graph(hazards.Hazards.apply(e, fx.current, counters), counters)
            result = alg.multicommodity_flow(g, model.commodities(g))
            assert result.value is not None
            load: dict[tuple[str, str], Fraction] = {}
            for paths in result.flows:
                for arc, x in paths.items():
                    load[arc] = load.get(arc, Fraction(0)) + x
            self.assertTrue(all(load.get(arc) == g.weight(*arc) for arc in result.lengths))
            used = sorted(arc for arc, x in load.items() if x > 0 and arc not in result.lengths)
            for arc in sorted(result.lengths)[:3] + used[:3]:
                ws = g.branch()
                ws.set_weight(*arc, g.weight(*arc) + 1)
                raised = ws.commit("plus one")
                more = alg.multicommodity_flow(raised, model.commodities(raised)).value
                assert more is not None
                self.assertTrue(result.value <= more <= result.value + result.lengths.get(arc, 0), arc)
                raised_by["priced" if arc in result.lengths else "unpriced"] += more > result.value
        self.assertGreater(raised_by["priced"], 0)
        self.assertEqual(
            families.lanes((("SRC:food", "hub:Aichi"), ("hub:Gifu", "hub:Aichi"))), {("hub:Aichi", "hub:Gifu")}
        )


if __name__ == "__main__":
    unittest.main()
