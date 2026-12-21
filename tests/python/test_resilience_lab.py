"""End-to-end tests of the Resilience Lab example (``examples/resilience_lab``) against the
installed package: every evaluation matches a recomputation, runs are reproducible, investments
never make an event worse, exclusive projects conflict in merges, and the report the site renders
is internally consistent."""

from __future__ import annotations

import contextlib
import dataclasses
import io
import json
import re
import statistics
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

import chronograph as cg

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "examples"))

from resilience_lab import engine, geography, hazards, lab, network, plans  # noqa: E402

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


if __name__ == "__main__":
    unittest.main()
