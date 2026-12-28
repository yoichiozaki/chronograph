"""End-to-end tests of the Resilience Lab example (``examples/resilience_lab``) against the
installed package: every evaluation matches a recomputation, runs are reproducible, investments
never make an event worse, exclusive projects conflict in merges, and the report the site renders
is internally consistent. The model extensions are checked against independent oracles on small
instances: the stratified estimators by exhaustive enumeration of every possible sample, recovery
chains and screened plan evaluations by fresh maximum flows on states built from scratch, the
branch-and-bound search by enumerating every portfolio, the stable minimum cuts by enumerating
every cut and by raising capacities one at a time, and the replays by building the network of every
day arc by arc and by certifying that no residual cycle makes the goods' routes quicker."""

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
import runpy
import statistics
import sys
import tempfile
import unittest
from collections import Counter
from collections.abc import Sequence
from fractions import Fraction
from pathlib import Path
from typing import Any, Literal
from unittest import mock

import chronograph as cg
from _cases import ONE_IN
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
    replay,
    sampling,
)

SMALL = lab.Params(
    events=40,
    quarter_events=10,
    plan_events=12,
    plan_floor=0,
    check_every=1,
    top_events=4,
    replay_years=500,
    replay_per_kind=1,
)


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
        # The report takes longer than anything else. Only a suite with all of its cases makes it again.
        params = SMALL if ONE_IN == 1 else dataclasses.replace(SMALL, density=0.1)
        report = self.report if ONE_IN == 1 else lab.run(params)
        # Also in a process that has made other graphs in between, whose numbers are in the version IDs.
        cg.from_edges([("a", "b", 1)])
        again = json.loads(json.dumps(lab.run(params)))
        self.assertNotEqual(again["network"]["version_id"], report["network"]["version_id"])
        self.assertEqual(lab.comparable(again), lab.comparable(report))
        # What is left out is a matter of time or a lineage's number, and nothing else.
        again["quarters"][0]["version_id"] = again["quarters"][1]["version_id"]
        self.assertNotEqual(lab.comparable(again), lab.comparable(report))
        engine, solver = lab.comparable(report)["engine"], lab.comparable(report)["families"]["solver"]
        times = {k for k in report["engine"] if re.search("(_us_|seconds|speedup)", k)}
        self.assertEqual(report["engine"].keys() - engine.keys(), times)
        self.assertEqual({k for k in report["families"]["solver"] if "seconds" not in k}, solver.keys())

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

    def test_replay_report_is_consistent(self) -> None:
        r, p = self.report, self.report["replay"]
        lanes, sites = r["geo"]["lanes"], r["geo"]["sites"]
        rows = {row["id"]: (i, row) for i, row in enumerate(self.rows())}
        networks = ("now", "plan")

        def goods(flat: list[int], start: dict[int, int]) -> dict[int, int]:
            changed = {**start, **dict(zip(flat[::2], flat[1::2], strict=True))}
            return {lane: n for lane, n in changed.items() if n}

        def track(table: list[list[Any]], network: str) -> list[dict[str, Any]]:
            """The states of a track with all their goods; every state is checked on its own."""
            flow, states = goods(p["intact"][network], {}), []
            for line in table:
                s = dict(zip(p["state_columns"], line, strict=True))
                s["goods"] = flow = goods(s["flow"], flow)
                self.assertEqual(sum(s["short"][1::2]), s["unserved"])
                self.assertEqual(sum(sites[i][5] for i in s["isolated"]), s["cut_off"])
                self.assertLessEqual(s["cut_off"], s["unserved"])
                self.assertTrue(set(s["failed"]).isdisjoint(flow))
                down = {sites[i][0] for i in s["outages"]}
                self.assertTrue(all(down.isdisjoint((lanes[i]["u"], lanes[i]["v"])) for i in flow))
                self.assertTrue(all(abs(n) <= (lanes[i]["capacity"] or math.inf) for i, n in flow.items()))
                states.append(s)
            # Every replay ends with the network as it was, goods included.
            self.assertEqual(states[-1]["goods"], goods(p["intact"][network], {}))
            ends = [states[-1][c] for c in ("unserved", "failed", "degraded", "outages", "isolated")]
            self.assertEqual(ends, [0, [], [], [], []])
            self.assertEqual([s["day"] for s in states], sorted({s["day"] for s in states}))
            return states

        def lost(states: list[dict[str, Any]]) -> int:
            return sum(a["unserved"] * (b["day"] - a["day"]) for a, b in itertools.pairwise(states))

        # Years: the picked percentiles of the simulated ones; the plan only adds to the network.
        simulated = p["simulated"]
        shares = {q: tuple(values) for q, *values in simulated["percentiles"]}
        self.assertEqual([sum(h) for h in simulated["histogram"]], [SMALL.replay_years] * 2)
        for column in range(2):
            self.assertEqual([v[column] for v in shares.values()], sorted(v[column] for v in shares.values()))
        self.assertEqual([(y["id"], y["percentile"]) for y in p["years"]], list(replay.SHOWN))
        for y in p["years"]:
            self.assertEqual(y["added_up"][0], shares[y["percentile"]][0])
            days = [e[0] for e in y["events"]]
            self.assertEqual(days, sorted(days))
            self.assertTrue(all(0 <= d < replay.YEAR for d in days))
            tracks = [track(y[n], n) for n in networks]
            self.assertEqual([lost(t) for t in tracks], y["lost"])
            self.assertLessEqual(y["lost"][1], y["lost"][0])
            self.assertLessEqual(max(t[-1]["day"] for t in tracks), max([0, *(e[7] for e in y["events"])]))
        # Single events: the same losses as the recovery, and the same states as the event's course.
        worst = sorted(rows, key=lambda i: -rows[i][1]["unserved"])[: SMALL.top_events]
        self.assertTrue({str(i) for i in worst} <= set(p["events"]))
        for event_id, pair in p["events"].items():
            i, row = rows[int(event_id)]
            course = dict(zip(p["course_columns"], p["courses"][i], strict=True))
            for n, total in zip(networks, ("lost", "lost_after"), strict=True):
                states = track(pair[n], n)
                self.assertEqual(lost(states), row[total])
                told = course_states(course, row, plan=n == "plan")
                for s in states:
                    k = recovery.DAYS.index(s["day"])
                    state = {part: sorted(s[part]) if part != "unserved" else s[part] for part in told[k]}
                    self.assertEqual(state, told[k], (event_id, n, k))
        for event_id in p["featured"]:
            _, row = rows[event_id]
            self.assertEqual(row["unserved"], max(x["unserved"] for _, x in rows.values() if x["kind"] == row["kind"]))
        # The sign of the goods is their direction: Okinawa only receives.
        for n in networks:
            for lane, amount in goods(p["intact"][n], {}).items():
                u, v = (network.prefecture(lanes[lane][end]) for end in ("u", "v"))
                if u != v and "Okinawa" in (u, v):
                    self.assertEqual(amount > 0, v == "Okinawa", lanes[lane])
        # One picture of the goods per quarter and per round of the planner; the work is all counted.
        merged = [s for s in r["plan"]["steps"] if s["result"] == "merged"]
        self.assertEqual((len(p["quarters"]), len(p["rounds"])), (len(r["quarters"]), 1 + len(merged)))
        built: dict[int, int] = {}
        for step in p["rounds"]:
            built = goods(step, built)
        self.assertEqual(built, goods(p["intact"]["plan"], {}))
        work = p["work"]
        self.assertEqual(work["tracks"], 2 * (len(p["years"]) + len(p["events"])))
        self.assertEqual(work["fresh"], work["states"])  # check_every=1
        self.assertGreater(work["modes"]["incremental"], 0)

    def test_a_change_set_leads_from_either_version_to_the_other(self) -> None:
        # The report has today's network and the change sets of the quarters and of the plan's projects. The page
        # follows them to the network that it draws: lanes, their capacity and minutes, sites, production, demand.
        net, counters = network.generate(SMALL.seed, density=SMALL.density)
        quarters = [version for _, version, _ in plans.history(net, counters)]
        projects = {p.id: p for p in plans.PROJECTS}

        def built(portfolio: Sequence[str]) -> list[network.Version]:
            out = [quarters[-1]]
            for name in portfolio:
                version, _ = plans.project_version(projects[name], quarters[-1], net, counters)
                out.append(network.merge(out[-1], version, name, counters))
            return out

        def state(version: network.Version) -> dict[str, Any]:
            lanes = [k for k, link in net.registry.links.items() if link.kind != "last" and version.has_lane(*k)]
            return {
                "lanes": {k: [version.capacity(*k), version.time.weight(*k)] for k in lanes},
                "supply": dict(version.cap.neighbors(network.SRC)),
                "demand": version.demand(),
                "sites": set(version.cap.nodes()) - {network.SRC, network.SINK},
            }

        def follow(version: network.Version, changes: dict[str, Any], back: bool) -> dict[str, Any]:
            out = state(version)
            came, left = set(changes["added_sites"]), set(changes["removed_sites"])
            out["sites"] = out["sites"] - came | left if back else out["sites"] - left | came
            for kind, u, v, before, after, *minutes in changes["rows"]:
                value = before if back else after
                if kind in ("supply", "demand"):
                    out[kind][v if kind == "supply" else u] = value
                elif kind in ("capacity", "minutes") and (u, v) in out["lanes"]:
                    out["lanes"][u, v][kind == "minutes"] = value
                elif kind in ("add", "remove") and net.registry.links[u, v].kind != "last":
                    out["lanes"][u, v] = value and [value, *minutes]
            return {k: x if k == "sites" else {i: y for i, y in x.items() if y is not None} for k, x in out.items()}

        plan = self.report["plan"]
        sets = [*(q["changes"] for q in self.report["quarters"][1:]), *plan["changes"]]
        pairs = [*itertools.pairwise(quarters), *itertools.pairwise(built(plan["portfolio"]))]
        # Projects with lanes: one that is there again, a new one, two that are widened.
        more = [*itertools.pairwise(built(["osaka-kyushu-ferry", "kanto-ring", "tomei-4"]))]
        for (old, new), changes in zip([*pairs, *more], [*sets, *(lab._changes(*x) for x in more)], strict=True):
            with self.subTest(old=old.label, new=new.label):
                self.assertEqual(follow(new, changes, back=True), state(old))
                self.assertEqual(follow(old, changes, back=False), state(new))
        geo = self.report["geo"]
        today = {(x["u"], x["v"]): [x["capacity"], x["minutes"]] for x in geo["lanes"] if x["capacity"] is not None}
        self.assertEqual((today, geo["production"]), (state(quarters[-1])["lanes"], state(quarters[-1])["supply"]))


class OtherRuns(unittest.TestCase):
    """What needs no report, or another one. The tests can run beside those of the report, and side by side."""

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

    def test_parameters_out_of_range_are_refused(self) -> None:
        from resilience_lab.__main__ import main

        def refused(option: str, bad: str, message: str) -> None:
            with self.subTest(option=option, value=bad), tempfile.TemporaryDirectory() as tmp:
                out, err = Path(tmp) / "report.json", io.StringIO()
                with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as stopped:
                    main(["--density", "0.1", "--events", "1", "--out", str(out), f"{option}={bad}"])
                self.assertEqual(stopped.exception.code, 2)
                self.assertIn(f"argument {option}: {message}, got {bad}", err.getvalue())
                self.assertFalse(out.exists())

        for option in ("--events", "--quarter-events", "--plan-events", "--check-every", "--replay-years"):
            name = option.removeprefix("--").replace("-", "_")
            for bad in ("0", "-3"):
                refused(option, bad, "must be at least 1")
                with self.assertRaisesRegex(ValueError, f"^{name} must be at least 1"):
                    lab.Params(**{name: int(bad)})
        for option in ("--plan-floor", "--exact-limit", "--budget", "--top-events", "--replay-per-kind"):
            name = option.removeprefix("--").replace("-", "_")
            refused(option, "-1", "must be at least 0")
            with self.assertRaisesRegex(ValueError, f"^{name} must be at least 0"):
                lab.Params(**{name: -1})
        for bad in ("0", "-1", "nan", "inf", "-inf", "1e999"):
            refused("--density", bad, "must be a positive finite number")
            with self.assertRaisesRegex(ValueError, "^density must be a positive finite number"):
                lab.Params(density=float(bad))
            with self.assertRaisesRegex(ValueError, "^density must be a positive finite number"):
                network.generate(density=float(bad))
        # What is no number of the right kind makes no report, for the command line could not make it again.
        for f in dataclasses.fields(lab.Params):
            kind = "a positive finite number" if f.name == "density" else "an integer"
            for value in (True, None, "7", math.nan, 10**400 if f.name == "density" else 0.5):
                wrong: dict[str, Any] = {f.name: value}
                with (
                    self.subTest(wrong=repr(wrong)[:40]),
                    self.assertRaisesRegex(ValueError, f"^{f.name} must be {kind}, got "),
                ):
                    lab.Params(**wrong)
        # The script of the site build has an option of its own.
        site = runpy.run_path(str(Path(lab.__file__).parents[2] / "scripts" / "resilience_data.py"))
        err = io.StringIO()
        with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as stopped:
            site["main"](["--events", "0"])
        self.assertEqual(stopped.exception.code, 2)
        self.assertIn("argument --events: must be at least 1, got 0", err.getvalue())

    def test_the_smallest_parameters_run(self) -> None:
        # No stratum floor, no exact search, no budget; and as many points as a prefecture can have.
        from resilience_lab.__main__ import main

        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "report.json"
            ones = ["--events", "1", "--quarter-events", "1", "--plan-events", "1", "--check-every", "1"]
            ones += ["--replay-years", "1"]
            zeros = ["--plan-floor", "0", "--exact-limit", "0", "--replay-per-kind", "0", "--budget", "0"]
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(main(["--density", "1e-300", *ones, *zeros, "--out", str(out)]), 0)
            report = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(report["meta"]["params"]["events"], 1)
        plan = report["plan"]
        self.assertEqual((plan["sample"]["events"], plan["budget"], plan["spent"], plan["portfolio"]), (1, 0, 0, []))
        self.assertEqual(plan["risk_after"], plan["risk_before"])
        self.assertEqual([(row["budget"], row["best"]["spent"]) for row in plan["exact"]], [(0, 0)])
        self.assertTrue(all(not row["proved"] and row["nodes"] == 0 for row in plan["exact"]))
        self.assertEqual({y["year"] for y in report["replay"]["years"]}, {0})
        self.assertEqual(report["network"]["delivery_points"], 5 * len(geography.PREFECTURES))
        crowded, _ = network.generate(density=1e308)
        self.assertEqual(len(crowded.points), 90 * len(geography.PREFECTURES))

    def test_the_command_line_has_every_parameter(self) -> None:
        # The page gives the options with which a report is made again.
        from resilience_lab.__main__ import main

        given = lab.Params(2**53 + 1, 0.03, 3, 2, 5, 1, 7, 4, 1, 0, 6, 2)
        for f in dataclasses.fields(given):
            self.assertNotEqual(getattr(given, f.name), f.default)
        least = lab.Params(-3, 0.03, 1, 1, 1, 0, 0, 1, 0, 0, 1, 0)
        reports = []
        for params in (given, least, dataclasses.replace(least, seed=-(2**70))):
            # As the page writes them, from the JSON of the report.
            words = json.loads(json.dumps(dataclasses.asdict(params))).items()
            options = [word for name, x in words for word in (f"--{name.replace('_', '-')}", str(x))]
            with (
                self.subTest(options=options),
                tempfile.TemporaryDirectory() as tmp,
                contextlib.redirect_stdout(io.StringIO()),
            ):
                out = Path(tmp) / "report.json"
                self.assertEqual(main([*options, "--out", str(out)]), 0)
                reports.append(json.loads(out.read_text(encoding="utf-8")))
                self.assertEqual(lab.Params(**reports[-1]["meta"]["params"]), params)
                self.assertEqual(lab.comparable(reports[-1]), lab.comparable(lab.run(params)))
        # Parts of a budget that is this small are the same, or none.
        self.assertEqual([row["budget"] for row in reports[0]["plan"]["exact"]], [2, 4, 5, 7])

    def test_a_search_that_does_not_end_reports_bounds(self) -> None:
        # The same plans without a search, with one that stops and with one that ends. What the first two
        # say must hold for the best portfolio, which only the last one knows.
        small = lab.Params(density=0.1, events=1, plan_events=30, plan_floor=1, replay_years=1, replay_per_kind=0)
        found: list[tuple[float, float, bool]] = []  # what the greedy portfolio saves, the bound, if it ended
        search = planning.Planner.best

        def best(
            self: planning.Planner,
            base: planning.Plan,
            candidates: Sequence[planning.Candidate],
            budget: int,
            everything: planning.Plan,
            incumbent: planning.Plan,
            limit: int,
        ) -> tuple[planning.Plan, float, int, bool]:
            out = search(self, base, candidates, budget, everything, incumbent, limit)
            found.append((base.value - incumbent.value, out[1], out[3]))
            return out

        with mock.patch.object(planning.Planner, "best", best):
            none, stopped, ended = (lab.run(dataclasses.replace(small, exact_limit=n))["plan"] for n in (0, 40, 3000))
        self.assertTrue(all(row["proved"] for row in ended["exact"]))
        for row in none["exact"]:
            self.assertEqual((row["proved"], row["nodes"], row["best"]), (False, 0, row["greedy"]))
        # Rounded figures are still bounds of the exact ones.
        for row, (saved, bound, over) in zip([*stopped["exact"], *ended["exact"]], found, strict=True):
            self.assertEqual(row["proved"], over)
            if not over:
                self.assertGreaterEqual(row["bound"], bound)
                self.assertGreaterEqual(row["gap"], 1 - saved / bound)
        for plan in (none, stopped):
            self.assertEqual(plan["baseline"]["eal"], ended["baseline"]["eal"])
            for row, best_row in zip(plan["exact"], ended["exact"], strict=True):
                self.assertEqual(row["greedy"], best_row["greedy"])
                if row["proved"]:
                    self.assertEqual(row, best_row)
                    continue
                self.assertGreaterEqual(row["best"]["eal"], best_row["best"]["eal"])
                self.assertGreaterEqual(row["bound"], best_row["bound"])
                self.assertGreaterEqual(row["gap"], best_row["gap"])
        # This one stopped after it had seen a better portfolio than the greedy one, and before the best.
        last, best_last = stopped["exact"][-1], ended["exact"][-1]
        self.assertEqual((last["proved"], last["nodes"]), (False, 40))
        self.assertLess(last["best"]["eal"], last["greedy"]["eal"])
        self.assertGreater(last["best"]["eal"], best_last["best"]["eal"])

    def test_both_planners_are_counted_from_the_projects_on_their_own(self) -> None:
        # Counted from outside, by whether the plan that a candidate is evaluated on has projects; and the
        # merges that a search asks for, new ones and remembered ones.
        planner = planning.Planner
        seen: Counter[bool | str] = Counter()
        found: dict[str, Counter[bool | str]] = {}

        def watched(name: str) -> Any:
            """The first call of a search in a run is the one with the whole budget."""
            search = getattr(planner, name)

            def run(self: planning.Planner, *args: Any) -> Any:
                seen.clear()
                out = search(self, *args)
                found.setdefault(name, Counter(seen))
                return out

            return mock.patch.object(planner, name, run)

        evaluate, merge = planner.evaluate, planner.merge

        def merged_into(self: planning.Planner, plan: planning.Plan, cand: planning.Candidate) -> Any:
            out = merge(self, plan, cand)
            seen["merges"] += 1
            seen["conflicts"] += not isinstance(out, network.Version)
            return out

        def counted(
            self: planning.Planner, plan: planning.Plan, cand: planning.Candidate, merged: network.Version
        ) -> planning.Trial:
            seen[bool(plan.projects)] += 1
            return evaluate(self, plan, cand, merged)

        params = lab.Params(density=0.1, events=1, plan_events=30, plan_floor=0, exact_limit=0, replay_years=1)
        for budget in (150, 20, 0):
            found.clear()
            with (
                self.subTest(budget=budget),
                mock.patch.object(planner, "evaluate", counted),
                mock.patch.object(planner, "merge", merged_into),
                watched("greedy"),
                watched("lazy_greedy"),
            ):
                plan = lab.run(dataclasses.replace(params, budget=budget, replay_per_kind=0))["plan"]
                greedy, lazy = found["greedy"], found["lazy_greedy"]
                # In the first round, only projects within the budget compete.
                self.assertEqual(greedy[False], sum(p.cost <= budget for p in plans.PROJECTS))
                self.assertEqual(plan["greedy_trials"], greedy[False] + greedy[True])
                self.assertEqual(plan["lazy"]["trials"], lazy[True])
                counts = {"standalone": len(plans.PROJECTS), "greedy": greedy[True], "lazy": lazy[True]}
                self.assertEqual(plan["trials"], counts)
                self.assertEqual((lazy[False], greedy[True] > 0), (0, budget > 0))
                # The page adds the merges up from the evaluated candidates and the steps that ended without one.
                ended = Counter(step["result"] for step in plan["steps"])
                self.assertEqual(greedy["merges"], plan["greedy_trials"] + ended["conflict"] + ended["over budget"])
                self.assertEqual((greedy["conflicts"], len(plan["portfolio"])), (ended["conflict"], ended["merged"]))

    def test_solver_medians_keep_their_halves(self) -> None:
        # Four flows (the intact network and one event, each on both networks) whose two middle counters
        # have an odd sum.
        counters = {"columns": [10, 20, 13, 14], "rows": [3, 9, 5, 4], "rounds": [1, 2, 1, 2]}
        evaluate, solved = families.FamilyModel.evaluate, itertools.count()

        def counted(
            self: families.FamilyModel, version: network.Version, commits: network.Counters
        ) -> families.FamilyFlow:
            i = next(solved)
            result = evaluate(self, version, commits)
            return dataclasses.replace(result, stats={**result.stats, **{k: v[i] for k, v in counters.items()}})

        params = lab.Params(density=0.03, events=1, plan_events=1, plan_floor=0, exact_limit=0, budget=0, top_events=0)
        with mock.patch.object(families.FamilyModel, "evaluate", counted):
            report = lab.run(dataclasses.replace(params, replay_years=1, replay_per_kind=0))
        solver = report["families"]["solver"]
        self.assertEqual(solver["solves"], 4)
        self.assertEqual({k: solver[f"{k}_median"] for k in counters}, {"columns": 13.5, "rows": 4.5, "rounds": 1.5})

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

    def test_intact_networks_serve_everyone_in_every_quarter(self) -> None:
        # A small network has few points with much demand each. Two quarters left some of them short: the
        # ferry that retires (seed 1) and the depot whose points move to another one (seed 0).
        widened: Counter[str] = Counter()
        for seed, density in [*((seed, 0.03) for seed in range(12)), (3, 0.1), (7, 0.1), (5, 0.01), (7, 1.0)]:
            net, counters = network.generate(seed, density=density)
            steps = plans.history(net, counters)
            self.assertEqual([q and q.label for q, _, _ in steps], [None, *(q.label for q in plans.QUARTERS)])
            for (_, base, _), (quarter, version, touched), plain in zip(steps, steps[1:], plans.QUARTERS, strict=False):
                with self.subTest(seed=seed, density=density, quarter=plain.label):
                    assert quarter is not None
                    demand = version.demand()
                    self.assertEqual(replay.route(version).unserved, 0)
                    # The same without help: its own changes on the version before.
                    ws = base.branch(counters)
                    lanes = plain.edit(ws, net)
                    alone = ws.commit("alone")
                    served = cg.max_flow(alone.cap, network.SRC, network.SINK).value
                    if served == sum(demand.values()):
                        self.assertEqual((quarter, touched), (plain, lanes))
                        self.assertEqual(version.cap.content_digest(), alone.cap.content_digest())
                        continue
                    widened[plain.label] += 1
                    change = cg.diff(alone.cap, version.cap)
                    self.assertEqual((change.added_edges, change.removed_edges, change.added_nodes), ([], [], []))
                    self.assertTrue(all(after > before for _, _, before, after in change.weight_changes))
                    wider = {network.key(u, v) for u, v, _, _ in change.weight_changes}
                    self.assertTrue(wider <= set(touched) and set(lanes) <= set(touched))
                    self.assertEqual(quarter.note, f"{plain.note}; {len(wider)} lanes widened to serve everyone")
                    self.assertEqual(version.time.content_digest(), alone.time.content_digest())
        self.assertEqual(sorted(widened), ["2025 Q3", "2026 Q2"])

        # Lanes cannot help where the plants make too little.
        def twice(ws: network.Workspace, net: network.Network) -> list[network.LinkKey]:
            for point, demand in ws.base.demand().items():
                ws.set_demand(point, 2 * demand)
            return []

        with (
            mock.patch.object(plans, "QUARTERS", (plans.Quarter("2027 Q1", "Twice the demand", twice),)),
            self.assertRaisesRegex(ValueError, r"^2027 Q1: the plants make \d+ pallets a day less than is ordered$"),
        ):
            plans.history(*network.generate(7, density=0.03))

    def test_every_loss_is_the_loss_of_an_event(self) -> None:
        # Seed 0 and one event: undamaged, the network used to leave 341 pallets a day undelivered. Every year
        # lost them on top until its last repair, and on the page until its last day.
        params = lab.Params(density=0.03, seed=0, events=1, plan_events=60, plan_floor=0, exact_limit=0)
        small = dataclasses.replace(params, replay_years=500, replay_per_kind=0)
        r = lab.run(small)
        kpis = [r["network"]["kpi"], *(q["kpi"] for q in r["quarters"])]
        self.assertEqual({(k["unserved"], k["served"]) for k in kpis}, {(0, k["demand"]) for k in kpis})
        self.assertIn("lanes widened to serve everyone", r["quarters"][5]["note"])
        self.assertIn(["capacity"], [row[:1] for row in r["quarters"][5]["changes"]["rows"]])
        column = {c: i for i, c in enumerate(r["replay"]["state_columns"])}
        ends = []
        for year in r["replay"]["years"]:
            for name, lost in zip(("now", "plan"), year["lost"], strict=True):
                rows = [(row[column["day"]], row[column["unserved"]]) for row in year[name]]
                ends.append(rows[-1][0])
                last = max(replay.YEAR, rows[-1][0])
                self.assertEqual(rows[-1][1], 0)
                self.assertEqual(sum(u * (b - a) for (a, u), (b, _) in itertools.pairwise([*rows, (last, 0)])), lost)
        self.assertLess(min(ends), replay.YEAR)

        # A network that falls short all the same is refused, not reported.
        def unaided(net: network.Network, counters: network.Counters) -> lab.History:
            out: lab.History = [(None, net.root, [])]
            for quarter in plans.QUARTERS:
                ws = out[-1][1].branch(counters)
                touched = quarter.edit(ws, net)
                out.append((quarter, ws.commit(quarter.label), touched))
            return out

        with (
            mock.patch.object(lab, "history", unaided),
            self.assertRaisesRegex(AssertionError, "^2026 Q2: undamaged, 341 pallets a day do not arrive$"),
        ):
            lab.run(small)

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
            error = sampling.standard_error(sample, weights, ys)
            assert error is not None
            expected[2] += error**2
        n = len(pairs) ** len(keys)
        self.assertAlmostEqual(expected[0] / n, per_event, delta=1e-9 * per_event)
        self.assertAlmostEqual(expected[1] / n, per_year, delta=1e-9 * per_year)
        self.assertAlmostEqual(expected[2] / n, variance, delta=1e-9 * variance)

    def test_a_single_event_does_not_tell_its_error(self) -> None:
        fx = small()
        table = sampling.strata()
        keys = ["typhoon/0-0-1", "earthquake/Tokyo inland/M7", "flood/Tokyo/Tokyo"]
        for counts, known in (([1, 1, 1], False), ([4, 1, 2], False), ([2, 2, 2], True), ([1, 0, 0], False)):
            with self.subTest(counts=counts), no_realization():
                per = {k: n for k, n in zip(keys, counts, strict=True) if n}
                sample = sampling.stratified(fx.hazards, table, per, 5)
                weights = sample.weights()
                rising = [float(i) for i in range(len(sample.events))]
                error = sampling.standard_error(sample, weights, rising)
                self.assertEqual(error is not None and error > 0, known)
                # Equal values in every stratum are a measured spread of nothing, if there are two of them.
                flat = sampling.standard_error(sample, weights, [7.0] * len(sample.events))
                self.assertEqual(flat, 0.0 if known else None)
        # The report has no error where there is none, and says in how many strata one event is all there is.
        params = lab.Params(density=0.05, events=1, plan_events=1, exact_limit=0, budget=0, replay_years=1)
        for floor in (1, 2):
            r = lab.run(dataclasses.replace(params, plan_floor=floor, replay_per_kind=0))
            errors = [r["plan"]["baseline"]["eal_se"], *(p["gain_se"] for p in r["plan"]["projects"])]
            errors += [r["annual"][side]["eal_se"] for side in ("before", "after")]
            singles = [r[part]["sample"]["single_strata"] for part in ("plan", "annual")]
            self.assertEqual([e is None for e in errors], [floor == 1] * len(errors))
            self.assertEqual(singles, [len(table) if floor == 1 else 0] * 2)
            self.assertTrue(floor == 1 or r["annual"]["before"]["eal_se"] > 0)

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

    def test_a_rate_that_is_a_threshold_by_definition_reaches_it(self) -> None:
        # But for earthquakes, a stratum's annual rate is a fraction of decimals: the rate of its area, shared by the
        # prefectures (floods by population) and by the places in each. Sums of these are compared with
        # 1 / years here without rounding, on random samples in which they are often equal.
        # The run that got it wrong: two of its events come 0.25 times a year each and lose 3,072 pallet-days or more.
        quick = lab.Params(seed=5, density=0.03, events=1, plan_events=12, plan_floor=0, exact_limit=0, budget=0)
        report = lab.run(dataclasses.replace(quick, replay_years=1, replay_per_kind=0))
        self.assertEqual(report["annual"]["before"]["return_levels"]["2"], 3072)
        table = sampling.strata()
        areas: dict[tuple[str, str], list[str]] = {}
        for s in table.values():
            if s.kind != "earthquake":
                areas.setdefault((s.kind, s.area), []).append(s.key)

        def exact(key: str) -> Fraction:
            s = table[key]
            rate, keys = Fraction(str(sampling.RATES[s.kind, s.area])), areas[s.kind, s.area]
            if s.kind == "typhoon":
                return rate / len(keys)
            pref = key.split("/")[1]
            places = Counter(k.split("/")[1] for k in keys)
            people = {p: Fraction(str(geography.BY_NAME[p].population)) if s.kind == "flood" else 1 for p in places}
            return rate * people[pref] / sum(people.values()) / places[pref]

        rng = random.Random(670)
        fx, equal = small(), 0
        wrong: list[tuple[Any, ...]] = []
        for _ in range(400):
            area = rng.choice(list(areas))
            keys = sorted(rng.sample(areas[area], rng.randint(1, len(areas[area]))))
            with no_realization():
                sample = sampling.stratified(fx.hazards, table, dict.fromkeys(keys, rng.choice((1, 2, 3, 4, 5, 10))), 1)
            values = [float(rng.choice((0, rng.randrange(1, 9), rng.randrange(1, 10**5)))) for _ in sample.events]
            curve = sampling.exceedance(sample.annual_weights(), values)
            rates = {
                x: sum(
                    exact(e.stratum) / sample.counts[e.stratum]
                    for e, y in zip(sample.events, values, strict=True)
                    if y >= x
                )
                for x in sorted({y for y in values if y > 0}, reverse=True)
            }
            for years in (*lab.RETURN_PERIODS, 3, 7, 30, 365):
                level = next((x for x, r in rates.items() if r >= Fraction(1, years)), 0.0)
                equal += Fraction(1, years) in rates.values()
                if (found := sampling.return_level(curve, years)) != level:
                    wrong.append((area, years, found, level))
            if curve != [(x, float(f"{float(r):.12g}")) for x, r in rates.items()]:
                wrong.append((area, 0, curve, rates))
        self.assertEqual(sorted(wrong, key=lambda x: x[1], reverse=True)[:3], [])
        self.assertGreater(equal, 50)
        # The rounding is far finer than any difference that a rate can have.
        for change, reached in ((0.0, True), (1e-9, True), (-1e-9, False)):
            near = sampling.exceedance([0.25, 0.25 + change, 0.5], [3072.0, 3180.0, 875.0])
            self.assertEqual(sampling.return_level(near, 2), 3072.0 if reached else 875.0)

    def test_the_curve_of_a_report_tells_its_return_levels(self) -> None:
        # The page draws the curve as steps beside the return levels. A step that is left out or a rate that is
        # rounded away (the second time, those of a sample that is a million times as large) moves the others.
        fx, rng = small(), random.Random(669)
        with no_realization():
            sample = sampling.stratified(fx.hazards, sampling.strata(), dict.fromkeys(sampling.strata(), 3), 1)
        rest = [0] * (planning.STEPS - 1)
        losses = {i: [int(10 ** rng.uniform(0, 5)), *rest] for i in range(len(sample.events)) if rng.random() < 0.9}
        plan = planning.Plan(fx.current, (), 0, losses, {}, 0.0)
        for scale in (1.0, 1e-6):
            with self.subTest(scale=scale):
                a = lab.annual_summary(sample, [w * scale for w in sample.annual_weights()], plan)
                self.assertEqual([x for x, _ in a["curve"]], sorted({plan.lost(i) for i in losses}, reverse=True))
                self.assertGreater(len(a["curve"]), 500)
                self.assertGreater(a["curve"][0][1], 0)
                for years, level in a["return_levels"].items():
                    drawn = next((x for x, rate in a["curve"] if rate >= 1 / int(years)), 0)
                    self.assertEqual(drawn, level, f"{years} years")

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


class Replays(unittest.TestCase):
    def test_simulated_years_average_the_annual_loss(self) -> None:
        weights, before, after = [3.0, 0.5, 0.02, 0.0], [10, 400, 90_000, 7], [0, 100, 50_000, 7]
        years = replay.simulate(weights, before, after, 20_000, 5)
        self.assertEqual(years.before, [sum(before[i] for i in y) for y in years.events])
        self.assertEqual(years.after, [sum(after[i] for i in y) for y in years.events])
        # A compound Poisson sum with rates w and losses x has mean Σwx and variance Σwx²; the
        # number of events is the case x = 1. Five standard errors hold for this seed and any other
        # but one in a million.
        for values, losses in ((years.before, before), (years.after, after), ([len(y) for y in years.events], [1] * 4)):
            mean = math.fsum(w * x for w, x in zip(weights, losses, strict=True))
            error = math.sqrt(math.fsum(w * x * x for w, x in zip(weights, losses, strict=True)) / len(years.events))
            self.assertAlmostEqual(statistics.fmean(values), mean, delta=5 * error)
        self.assertNotIn(3, {i for y in years.events for i in y})
        self.assertEqual(replay.simulate(weights, before, after, 20_000, 5), years)
        for count, rates in ((0, weights), (5, [0.0, 0.0, 0.0, 0.0])):
            with self.assertRaisesRegex(ValueError, "must be positive"):
                replay.simulate(rates, before, after, count, 1)

    def test_percentiles_pick_an_existing_year(self) -> None:
        rng = random.Random(8)
        for n in (1, 2, 7, 30):
            values = [rng.randrange(12) for _ in range(n)]
            for q in (0.0, 0.1, 0.5, 0.9, 0.99, 1.0):
                wanted = min(v for v in values if sum(x <= v for x in values) >= q * n)
                self.assertEqual(replay.percentile(values, q), values.index(wanted), (values, q))

    def test_events_come_in_their_season(self) -> None:
        starts = [0, *itertools.accumulate(replay.MONTH_DAYS)]
        for kind, season in replay.SEASON.items():
            days = replay.dated([kind] * 6000, 3)
            self.assertTrue(all(0 <= d < 365 for d in days))
            for m, weight in enumerate(season):
                share = sum(starts[m] <= d < starts[m + 1] for d in days) / len(days)
                wanted = weight / sum(season)
                self.assertAlmostEqual(share, wanted, delta=5 * math.sqrt(wanted * (1 - wanted) / len(days)))

    def strikes(self, fx: Small) -> list[tuple[int, hazards.Event]]:
        """Events within weeks of each other in the same few places, so that repairs overlap."""
        keys = ["earthquake/Tokyo inland/M7", "flood/Tokyo/Tokyo", "typhoon/0-0-1", "typhoon/0-1-0"]
        events = lossy_sample(fx, keys, 3, 41)
        days = random.Random(6).choices(range(3, 60), k=len(events))
        return sorted(zip(days, events, strict=True), key=lambda x: x[0])

    def network_on(self, fx: Small, strikes: list[tuple[int, hazards.Event]], day: int) -> tuple[Any, Any, int]:
        """The arcs with their capacities and the lanes with their minutes on ``day``, straight from
        the actions of the events and the repair day of every element; and how many of the elements
        broken that day are broken by more than one event."""
        reg, current = fx.net.registry, fx.current
        gone: set[Any] = set()
        slowed: dict[network.LinkKey, tuple[float, float]] = {}
        hits: Counter[Any] = Counter()
        for start, e in strikes:
            down = {a.site for a in e.actions if a.op == "outage" and current.cap.has_node(a.site)}
            for a in e.actions:
                # An event does nothing more to the lanes of a site it takes down.
                if a.op != "outage" and not (current.has_lane(*a.lane) and down.isdisjoint(a.lane)):
                    continue
                element: Any = a.site or a.lane
                damage = a.op
                if a.op == "outage":
                    damage = reg.sites[a.site].kind
                elif a.op == "fail":
                    damage = recovery.damage_class(reg.links[a.lane].kind)
                back = start + recovery.repair_day(e, damage, a.site or "|".join(a.lane))
                if not start <= day < back or (a.op == "outage" and a.site not in down):
                    continue
                hits[element] += 1
                if a.op == "degrade":
                    c, m = slowed.get(a.lane, (1.0, 1.0))
                    slowed[a.lane] = (min(c, a.capacity), max(m, a.minutes))
                else:
                    gone.add(element)

        def scaled(edges: list[tuple[str, str, int]], which: int) -> dict[tuple[str, str], int]:
            out = {}
            for u, v, w in edges:
                k = network.key(u, v)
                if gone.isdisjoint((u, v, k)):
                    factor = slowed.get(k, (1.0, 1.0))[which]
                    out[k if which else (u, v)] = (math.ceil if which else math.floor)(w * factor)
            return out

        return scaled(current.cap.edges(), 0), scaled(current.time.edges(), 1), sum(n > 1 for n in hits.values())

    def test_overlapping_events_match_networks_built_arc_by_arc(self) -> None:
        fx = small()
        keys = ["earthquake/Tokyo inland/M7", "flood/Tokyo/Tokyo", "typhoon/0-0-1", "typhoon/0-1-0"]
        events = lossy_sample(fx, keys, 3, 41)
        days = random.Random(6).choices(range(3, 60), k=len(events))
        strikes = sorted(zip(days, events, strict=True), key=lambda x: x[0])
        analyzer = engine.Analyzer(fx.current, {s: network.prefecture(s) for s in fx.net.points})
        modes: dict[str, int] = {}
        states = replay.follow(strikes, analyzer, fx.net.registry, fx.counters, modes)
        self.assertEqual((states[0].day, states[0].version, states[0].unserved), (0, fx.current, 0))
        self.assertGreater(modes["incremental"], modes.get("rebuild", 0))
        final = states[-1]
        intact = {network.key(u, v): w for u, v, w in fx.current.time.edges()}
        total, twice, lost = 0, 0, 0
        for day in range(final.day + 3):
            state = [s for s in states if s.day <= day][-1]
            cap, minutes, overlaps = self.network_on(fx, strikes, day)
            self.assertEqual({(u, v): w for u, v, w in state.version.cap.edges()}, cap, day)
            self.assertEqual({network.key(u, v): w for u, v, w in state.version.time.edges()}, minutes, day)
            twice += overlaps
            # The damage reported is exactly what differs from the intact network: a lane is gone
            # with its site, cut or slowed, never two of them.
            down, slow = set(state.damage.outages), {a.lane for a in state.damage.degraded}
            self.assertEqual(down, {n for n in fx.current.cap.nodes() if not state.version.cap.has_node(n)})
            self.assertEqual(
                sorted(state.damage.failed), sorted(k for k in intact if k not in minutes and down.isdisjoint(k))
            )
            self.assertTrue(slow <= set(minutes))
            self.assertTrue({k for k, w in minutes.items() if w != intact[k]} <= slow)
            # The chain is a timeline: the network of a day is as_of(day) on its last version.
            for tip, layer in ((final.version.cap, state.version.cap), (final.version.time, state.version.time)):
                found = tip.as_of(day)
                assert found is not None
                self.assertEqual(found.version_id, layer.version_id)
            # Demand reached by no plant, by a search over the oracle's lanes.
            near: dict[str, list[str]] = {}
            for u, v in minutes:
                near.setdefault(u, []).append(v)
                near.setdefault(v, []).append(u)
            seen, queue = {network.SRC}, [network.SRC]
            for node in queue:
                fresh = [n for n in near.get(node, []) if n not in seen]
                seen.update(fresh)
                queue.extend(fresh)
            self.assertEqual(state.cut_off, tuple(sorted(n for n in analyzer.demand if n not in seen)))
            self.assertEqual(
                state.unserved, analyzer.kpi.demand - cg.max_flow(state.version.cap, network.SRC, network.SINK).value
            )
            total += len(state.cut_off)
            lost += state.unserved
        self.assertEqual(replay.lost_days(states), lost)
        self.assertGreater(min(total, twice, lost), 0)  # the sample has all of it
        self.assertEqual(final.damage, hazards.Effect((), (), ()))
        self.assertEqual(replay.verify(states, analyzer, 1), len(states))

    def test_courses_tell_every_day_of_every_event_on_both_networks(self) -> None:
        # The page replays an event from its course; the states must be those of following it.
        fx = small()
        reg = fx.net.registry
        events = lossy_sample(fx, LOSSY, 3, 43)
        planned = fx.current
        for pid in ("okinawa-dc-s", "kanto-ring", "osaka-kyushu-ferry", "ariake-ferry", "naha-roro"):
            planned = network.merge(planned, fx.projects[pid].version, "plan", fx.counters)
        prefecture = {s: network.prefecture(s) for s in fx.net.points}
        analyzers = (engine.Analyzer(fx.current, prefecture), engine.Analyzer(planned, prefecture))
        outcomes, bases = [], []
        for a in analyzers:
            telemetry = engine.Telemetry()
            outcomes.append([a.evaluate(e, fx.counters, telemetry)[0] for e in events])
            planner = planning.Planner(events, [1.0] * len(events), reg, fx.counters, a.version, lab._conflicts)
            bases.append(planner.base(a.version, a.flow))
        lanes = [k for k, link in sorted(reg.links.items()) if link.kind != "last"]
        places = replay.Places({k: i for i, k in enumerate(lanes)}, {s: i for i, s in enumerate(reg.sites)}, {})
        table = replay.courses(
            events, (outcomes[0], outcomes[1]), (bases[0], bases[1]), analyzers, reg, fx.counters, places
        )
        new_lanes = 0
        for i, e in enumerate(events):
            course = dict(zip(replay.COURSE_COLUMNS, table[i], strict=True))
            effect = hazards.Hazards.effect(e, fx.current)
            hit = {
                "failed": [places.lanes[k] for k in effect.failed if k in places.lanes],
                "degraded": [places.lanes[a.lane] for a in effect.degraded if a.lane in places.lanes],
                "outages": [places.sites[s] for s in effect.outages],
                "isolated_points": [places.sites[s] for s in outcomes[0][i].isolated_points],
            }
            for a, plan in zip(analyzers, (False, True), strict=True):
                told = course_states(course, hit, plan=plan)
                states = replay.follow([(0, e)], a, reg, fx.counters)
                for k, day in enumerate(recovery.DAYS):
                    s = [s for s in states if s.day <= day][-1]
                    wanted = {
                        "failed": [places.lanes[k] for k in s.damage.failed if k in places.lanes],
                        "degraded": [places.lanes[x.lane] for x in s.damage.degraded if x.lane in places.lanes],
                        "outages": [places.sites[n] for n in s.damage.outages],
                        "isolated": [places.sites[n] for n in s.cut_off],
                        "unserved": s.unserved,
                    }
                    wanted = {k: sorted(v) if isinstance(v, list) else v for k, v in wanted.items()}
                    self.assertEqual(told[k], wanted, (e.label, plan, day))
                self.assertEqual(course["done_after" if plan else "done"], states[-1].day)
            new_lanes += len(course["plan_failed"]) + len(course["plan_degraded"])
        self.assertGreater(new_lanes, 0)

    def test_goods_take_the_quickest_routes_of_a_maximum_flow(self) -> None:
        # The routing's own flow on every arc follows from the lanes (what a point keeps, what a
        # plant sends out). It is maximum if it leaves the demand a maximum flow leaves, and the
        # quickest of all maximum flows if no cycle of the residual network saves time.
        fx = small()
        cases = [fx.current] + [
            hazards.Hazards.apply(e, fx.current, fx.counters) for e in lossy_sample(fx, LOSSY, 1, 33)
        ]
        demand, short_cases = sum(fx.current.demand().values()), 0
        for version in cases:
            r = replay.route(version)
            cap = {(u, v): w for u, v, w in version.cap.edges()}
            minutes = {network.key(u, v): w for u, v, w in version.time.edges()}
            flow = {(k if f > 0 else k[::-1]): abs(f) for k, f in r.lanes.items()}
            balance: Counter[str] = Counter()
            for (u, v), f in flow.items():
                balance[u] -= f
                balance[v] += f
            short: Counter[str] = Counter()
            for n in version.cap.nodes():
                if (n, network.SINK) in cap:
                    flow[n, network.SINK] = balance[n]
                    short[network.prefecture(n)] += cap[n, network.SINK] - balance[n]
                elif (network.SRC, n) in cap:
                    flow[network.SRC, n] = -balance[n]
                elif n not in (network.SRC, network.SINK):
                    self.assertEqual(balance[n], 0, n)
            self.assertTrue(all(0 <= f <= cap[arc] for arc, f in flow.items()))
            self.assertEqual({p: s for p, s in short.items() if s}, r.short)
            self.assertEqual(r.unserved, demand - cg.max_flow(version.cap, network.SRC, network.SINK).value)
            self.assertEqual(sum(r.short.values()), r.unserved)
            short_cases += r.unserved > 0
            residual = []
            for (u, v), c in cap.items():
                cost = 0 if network.SRC in (u, v) or network.SINK in (u, v) else minutes[network.key(u, v)]
                f = flow.get((u, v), 0)
                if f < c:
                    residual.append((u, v, cost))
                if f:
                    residual.append((v, u, -cost))
            distance = dict.fromkeys(version.cap.nodes(), 0)
            for _ in distance:
                shorter = {v: distance[u] + w for u, v, w in residual if distance[u] + w < distance[v]}
                if not shorter:
                    break
                for u, v, w in residual:
                    distance[v] = min(distance[v], distance[u] + w)
            else:
                self.fail("a cycle of the residual network saves time")
        self.assertGreater(short_cases, 2)

    def test_checks_reject_a_wrong_replay(self) -> None:
        fx = small()
        analyzer = engine.Analyzer(fx.current, {s: network.prefecture(s) for s in fx.net.points})
        replays = [
            replay.follow([(0, e)], analyzer, fx.net.registry, fx.counters) for e in lossy_sample(fx, LOSSY, 1, 44)
        ]
        states = next(s for s in replays if s[0].unserved)
        self.assertEqual([r.unserved for r in replay.route_all(states, analyzer.demand)], [s.unserved for s in states])
        self.assertEqual(replay.verify(states, analyzer, 1), len(states))
        wrong = dataclasses.replace(states[0], unserved=states[0].unserved - 1)
        with self.assertRaisesRegex(AssertionError, "quickest routes leave"):
            replay.route_all([wrong, *states[1:]], analyzer.demand)
        with self.assertRaisesRegex(AssertionError, "differ from fresh ones"):
            replay.verify([wrong, *states[1:]], analyzer, 1)
        with self.assertRaisesRegex(AssertionError, "not the version as_of finds"):
            replay.verify([dataclasses.replace(states[0], day=states[1].day), *states[1:]], analyzer, 1)
        with self.assertRaisesRegex(AssertionError, "did not end with the intact network"):
            replay.verify(states[:-1], analyzer, 1)


def course_states(course: dict[str, Any], hit: dict[str, list[int]], *, plan: bool) -> list[dict[str, Any]]:
    """What is still broken, cut off and undelivered at every checkpoint, read from the course of an
    event (:data:`replay.COURSE_COLUMNS`) that hit the given elements."""
    after = "_after" if plan else ""
    parts = {"failed": "failed_until", "degraded": "degraded_until", "outages": "outages_until"}
    until = {part: dict(zip(hit[part], map(int, course[name]), strict=True)) for part, name in parts.items()}
    until["isolated"] = dict(zip(hit["isolated_points"], map(int, course[f"isolated_until{after}"]), strict=True))
    if plan:
        for part in ("failed", "degraded"):
            flat = course[f"plan_{part}"]
            until[part].update(zip(flat[::2], flat[1::2], strict=True))
    unserved = course[f"unserved{after}"]
    return [
        {part: sorted(x for x, b in back.items() if b > k) for part, back in until.items()}
        | {"unserved": unserved[k] if k < len(unserved) else 0}
        for k in range(len(recovery.DAYS))
    ]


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
