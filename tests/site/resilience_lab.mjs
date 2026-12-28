// Tests of the Resilience Lab's playback logic (site/demo/resilience/timeline.js), of how its page reads a
// report (report.js) and of what it says about one (claims.js), without a browser:
//
//   node tests/site/resilience_lab.mjs [data.json]
//
// The first tests use a small report written out below (two prefectures, three lanes), so every
// expected figure can be worked out by hand. With the path of a real report the rest follow every
// event and year of it, whatever its parameters: CI runs the first part, the Pages workflow both, before
// deploying, with the report of the site and with some of small networks.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import * as claims from "../../site/demo/resilience/claims.js";
import { checkFormat, FORMAT, readReport } from "../../site/demo/resilience/report.js";
import * as T from "../../site/demo/resilience/timeline.js";

const STATE = ["day", "unserved", "cut_off", "flow", "short", "failed", "degraded", "outages", "isolated", "local_failed", "local_degraded"];
const BAND = ["band", 30, 140, 100, 42, 140];
const CIRCLE = ["circle", 35, 140, 80];
const INTACT_AGAIN = (day, flow) => [day, 0, 0, flow, [], [], [], [], [], 0, 0];

/** The plant is in the north (hub 0). The south (hub 1, depot 2) gets its goods over lane 0 and the
 * feeder, lane 1; the plan adds a sea route from the plant to the depot, lane 2. */
const report = {
  geo: {
    prefectures: [{ name: "North", demand: 50 }, { name: "South", demand: 100 }],
    sites: [
      ["hub:North", "hub", "North", 40, 140, 0, 1],
      ["hub:South", "hub", "South", 35, 140, 0, 1],
      ["depot:South:Bay", "depot", "South", 34.5, 140, 0, 1],
      ["pt:South:1", "point", "South", 34.4, 140, 60, 1],
      ["pt:South:2", "point", "South", 34.6, 140.1, 40, 1],
    ],
    lanes: [
      { u: "hub:North", v: "hub:South", kind: "road", capacity: 100 },
      { u: "depot:South:Bay", v: "hub:South", kind: "feeder", capacity: 100 },
      { u: "depot:South:Bay", v: "hub:North", kind: "sea", capacity: null },
    ],
  },
  annual: { days: [0, 1, 3, 7, 14, 30, 60, 90, 180] },
  events: {
    columns: ["id", "kind", "label", "severity", "footprint", "unserved", "failed", "degraded", "outages", "isolated_points", "local_failed", "local_degraded", "lost", "lost_after"],
    rows: [
      [10, "typhoon", "Storm", 0.8, BAND, 100, [0], [1], [], [3, 4], 1, 0, 300, 120],
      [11, "earthquake", "Quake", 0.7, CIRCLE, 100, [], [0], [2], [3, 4], 0, 0, 700, 700],
      [12, "snow", "Snow", 0.6, CIRCLE, 0, [], [1], [], [], 0, 2, 0, 0],
      [13, "flood", "Rain", 0.2, CIRCLE, 0, [], [], [], [], 0, 0, 0, 0],
      [14, "typhoon", "Swell", 0.3, BAND, 0, [], [], [], [], 0, 0, 0, 0],
      [15, "flood", "Drizzle", 0.4, CIRCLE, 0, [0], [], [], [], 2, 0, 0, 0],
    ],
  },
  quarters: [
    { label: "2025 Q1", note: "Baseline", risk: { expected_unserved: 40, events: 400 } },
    { label: "2025 Q2", note: "Lane widened", risk: { expected_unserved: 30, events: 400 } },
  ],
  plan: {
    baseline: { eal: 900 },
    steps: [
      { result: "conflict", round: 1, project: "other" },
      { result: "merged", round: 1, project: "ferry", eal_after: 250 },
    ],
    projects: [{ id: "ferry", name: "Bay ferry", cost: 12 }],
  },
  replay: {
    month_days: [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31],
    state_columns: STATE,
    course_columns: ["failed_until", "degraded_until", "outages_until", "isolated_until", "isolated_until_after", "done", "done_after", "unserved", "unserved_after", "plan_failed", "plan_degraded"],
    intact: { now: [0, 100, 1, -100], plan: [0, 40, 1, -40, 2, -60] },
    events: {
      10: {
        now: [
          [0, 100, 100, [0, 0, 1, 0], [1, 100], [0], [1], [], [3, 4], 1, 0],
          [1, 100, 100, [], [1, 100], [0], [], [], [3, 4], 0, 0],
          INTACT_AGAIN(3, [0, 100, 1, -100]),
        ],
        plan: [
          [0, 40, 0, [0, 0, 1, 0], [1, 40], [0], [1], [], [], 1, 0],
          [1, 40, 0, [], [1, 40], [0], [], [], [], 0, 0],
          INTACT_AGAIN(3, [0, 40, 1, -40]),
        ],
      },
    },
    courses: [
      ["2", "1", "", "22", "00", 3, 3, [100, 100], [40, 40], [], []],
      ["", "1", "3", "33", "33", 7, 7, [100, 100, 100], [100, 100, 100], [], []],
      ["", "1", "", "", "", 1, 3, [], [], [], [2, 2]],
      ["", "", "", "", "", 0, 0, [], [], [], []],
      ["", "", "", "", "", 0, 3, [], [], [2, 2], []],
      ["2", "", "", "", "", 14, 7, [], [], [], []],
    ],
    quarters: [[0, 80, 1, -80], [0, 100, 1, -100]],
    rounds: [[0, 100, 1, -100], [0, 40, 1, -40, 2, -60]],
    years: [
      {
        id: "typical",
        added_up: [300, 120],
        lost: [300, 120],
        events: [
          [9, "typhoon", "Storm", 0.8, BAND, 300, 120, 12],
          [9, "flood", "Rain", 0.2, CIRCLE, 0, 0, 9],
          [10, "snow", "Flurry", 0.3, CIRCLE, 0, 0, 10],
          [363, "snow", "Late snow", 0.6, CIRCLE, 0, 0, 370],
        ],
        now: [INTACT_AGAIN(0, []), [9, 100, 100, [0, 0, 1, 0], [1, 100], [0], [1], [], [3, 4], 1, 0], INTACT_AGAIN(12, [0, 100, 1, -100]), [363, 0, 0, [], [], [], [1], [], [], 0, 2], INTACT_AGAIN(370, [])],
        plan: [INTACT_AGAIN(0, []), [9, 40, 0, [0, 0, 1, 0], [1, 40], [0], [1], [], [], 1, 0], INTACT_AGAIN(12, [0, 40, 1, -40]), [363, 0, 0, [], [], [], [1], [], [], 0, 2], INTACT_AGAIN(370, [])],
      },
    ],
  },
};

const sorted = (set) => [...set].sort((a, b) => a - b);
const at = (timeline, clock) => T.position(timeline, clock);
const near = (actual, expected, label) => assert.ok(Math.abs(actual - expected) < 1e-6, `${label ?? ""} ${actual} is not ${expected}`);
/** What the rows of a year or an event in the report say is lost until a day: each day counts with the
 * demand that goes undelivered on it. */
const lostBy = (rows, day) => rows.reduce((sum, [from, unserved], i) => sum + unserved * Math.max(0, Math.min(day, rows[i + 1]?.[0] ?? day) - from), 0);
/** Plays a whole year in small steps, strikes included, and compares what is lost so far with its rows. */
function assertLosses(timeline, year) {
  for (const network of T.NETWORKS) {
    let most = 0;
    for (let i = 0; i <= 4000; i++) {
      const where = at(timeline, (timeline.seconds * i) / 4000);
      const lost = T.lostUntil(timeline, network, where);
      near(lost, lostBy(year[network], where.day), `${year.id}, ${network}, day ${where.day}:`);
      assert.ok(lost >= most - 1e-6, `${year.id}, ${network}: from ${most} back to ${lost} on day ${where.day}`);
      most = Math.max(most, lost);
    }
  }
}

test("states add up the goods that changed and the pallet-days lost so far", () => {
  const states = T.trackStates(report, report.replay.events[10].now, "now");
  assert.deepEqual(states.map((s) => [s.day, s.unserved, s.lost]), [[0, 100, 0], [1, 100, 100], [3, 0, 300]]);
  assert.deepEqual(states.map((s) => [...s.goods]), [[0, 0, 0], [0, 0, 0], [100, -100, 0]]);
  assert.deepEqual(states[0].short, new Map([[1, 100]]));
  assert.deepEqual([...T.trackStates(report, report.replay.events[10].plan, "plan")[1].goods], [0, 0, -60]);
});

test("a course gives the states of a replay, all but its goods", () => {
  for (const network of T.NETWORKS) {
    const full = T.trackStates(report, report.replay.events[10][network], network);
    const course = T.courseStates(report, 0, network);
    assert.deepEqual(course, full.map((s) => ({ ...s, goods: null, short: null })));
  }
  // The depot is down until day 7 on both networks; the lane slowed by the quake only until day 1.
  const quake = T.courseStates(report, 1, "plan");
  assert.deepEqual(quake.map((s) => [s.day, s.unserved, s.cutOff, sorted(s.outages), sorted(s.degraded)]), [[0, 100, 100, [2], [0]], [1, 100, 100, [2], []], [7, 0, 0, [], []]]);
  // Only the plan's network has the sea route, slowed until day 3.
  assert.deepEqual(T.courseStates(report, 2, "now").map((s) => [s.day, sorted(s.degraded)]), [[0, [1]], [1, []]]);
  assert.deepEqual(T.courseStates(report, 2, "plan").map((s) => [s.day, sorted(s.degraded)]), [[0, [1, 2]], [1, [2]], [3, []]]);
});

test("an event plays from the intact network over the strike to the last repair", () => {
  const timeline = T.eventTimeline(report, 0);
  assert.deepEqual(timeline.segments.map((s) => s.type), ["before", "strike", "run"]);
  assert.equal(timeline.peak, 100);
  const [before, strike, run] = timeline.segments;
  assert.equal(T.clockText(report, timeline, at(timeline, 0)), "Before");
  assert.equal(T.stateAt(timeline, "now", at(timeline, 0)).goods[0], 100);
  // The event changes the network once it has passed, at the end of its strike.
  const middle = at(timeline, strike.start + strike.seconds / 2);
  near(middle.progress, 0.5);
  assert.equal(T.stateAt(timeline, "now", middle).unserved, 0);
  assert.equal(T.stateAt(timeline, "now", at(timeline, run.start)).unserved, 100);
  // Days pass until the last repair, and the losses grow with them.
  for (const [day, now, plan] of [[0, 0, 0], [0.5, 50, 20], [1, 100, 40], [2.25, 225, 90], [3, 300, 120]]) {
    const where = at(timeline, T.clockOfDay(timeline, day));
    near(where.day, day);
    near(T.lostUntil(timeline, "now", where), now, `day ${day}`);
    near(T.lostUntil(timeline, "plan", where), plan, `day ${day}`);
  }
  assert.equal(at(timeline, timeline.seconds + 9).day, 3);
  assert.equal(at(timeline, -1).segment, before);
});

test("events without computed goods show none, except those that change nothing", () => {
  const storm = T.eventTimeline(report, 0), quake = T.eventTimeline(report, 1), rain = T.eventTimeline(report, 3);
  assert.deepEqual([storm.goods, quake.goods, rain.goods], [true, false, true]);
  assert.equal(quake.intact.now.goods, null);
  assert.ok(quake.tracks.now.every((s) => s.goods === null));
  assert.deepEqual([...rain.tracks.plan[0].goods], [40, -40, -60]);
  assert.equal(rain.end, 0);
  assert.ok(rain.seconds > 0);
  // The swell spares today's network and stops the sea route that only the plan has: no goods go over that.
  const swell = T.eventTimeline(report, 4);
  assert.deepEqual([swell.goods, swell.end], [false, 3]);
  assert.deepEqual(T.NETWORKS.map((n) => swell.tracks[n].map((s) => [s.day, sorted(s.failed), s.goods])), [[[0, [], null]], [[0, [2], null], [3, [], null]]]);
});

test("a year waits at its strikes and joins events of one day", () => {
  const timeline = T.yearTimeline(report, "typical");
  assert.equal(timeline.end, 370); // the last repair falls into the next year
  assert.deepEqual(timeline.strikes.map((s) => [s.day, s.events.length, s.effect]), [[9, 2, "loss"], [10, 1, "none"], [363, 1, "damage"]]);
  assert.deepEqual(timeline.segments.map((s) => s.type), ["run", "strike", "run", "strike", "run", "strike", "run"]);
  const [run, strike] = timeline.segments;
  assert.equal(at(timeline, strike.start + 0.1).day, 9);
  // The axis goes by the day, not by the playback time: it stands still during a strike.
  near(T.axis(timeline, strike.start), 9 / 370);
  near(T.axis(timeline, strike.start + strike.seconds), 9 / 370);
  near(at(timeline, run.seconds / 3).day, 3);
  for (const day of [0, 4.5, 9, 10, 11, 200, 363, 366.5, 370]) near(at(timeline, T.clockAt(timeline, day / 370)).day, day);
  near(T.lostUntil(timeline, "now", at(timeline, timeline.seconds)), 300);
  assert.throws(() => T.yearTimeline(report, "lucky"), /no year lucky/);
});

test("what is lost so far grows day by day, and waits while an event strikes", () => {
  // The flurry comes a day after the storm: 100 pallets have been short for one day, 40 with the plan.
  const timeline = T.yearTimeline(report, "typical");
  const flurry = timeline.segments.filter((s) => s.type === "strike")[1];
  const lost = (clock) => T.NETWORKS.map((n) => Math.round(T.lostUntil(timeline, n, at(timeline, clock))));
  assert.deepEqual([9.5, 10.5].map((day) => lost(T.clockOfDay(timeline, day))), [[50, 20], [150, 60]]);
  for (const share of [0, 0.5, 0.999, 1]) assert.deepEqual(lost(flurry.start + share * flurry.seconds), [100, 40], `${share} of the strike`);
  assertLosses(timeline, report.replay.years[0]);
});

test("stepping visits every change in order, both ways", () => {
  for (const timeline of [T.yearTimeline(report, "typical"), T.eventTimeline(report, 0), T.quarterTimeline(report)]) {
    const forth = [0], back = [timeline.seconds];
    for (let guard = 0; forth.at(-1) < timeline.seconds && guard < 50; guard++) forth.push(T.neighbour(timeline, forth.at(-1), 1));
    for (let guard = 0; back.at(-1) > 0 && guard < 50; guard++) back.push(T.neighbour(timeline, back.at(-1), -1));
    assert.deepEqual(back.reverse(), forth);
    assert.deepEqual(forth.filter((c) => c < timeline.seconds), T.stops(timeline).filter((c) => c < timeline.seconds));
  }
  const year = T.yearTimeline(report, "typical");
  assert.deepEqual(T.stops(year).map((c) => Math.round(at(year, c).day)), [0, 9, 10, 12, 363, 370]);
});

test("the axis shows each network's undelivered demand", () => {
  const year = T.yearTimeline(report, "typical");
  const steps = T.profile(year, "plan").map(([a, b, v]) => [Math.round(a * 370), Math.round(b * 370), v]);
  assert.deepEqual(steps, [[0, 9, 0], [9, 12, 40], [12, 363, 0], [363, 370, 0], [370, 370, 0]]);
  assert.deepEqual(T.profile(T.quarterTimeline(report)), [[0, 0.5, 40], [0.5, 1, 30]]);
});

test("a storm breaks lanes along its track, other events from their centre", () => {
  near(T.arrival(BAND, 30, 140), 0);
  near(T.arrival(BAND, 36, 141), 0.5);
  assert.equal(T.arrival(BAND, 50, 140), 1);
  near(T.arrival(CIRCLE, 35, 140), 0);
  near(T.arrival(CIRCLE, 35 + 40 / 110.57, 140), 0.5);
  assert.equal(T.arrival(CIRCLE, 40, 140), 1);
  const timeline = T.eventTimeline(report, 0);
  const hits = T.hits(report, timeline, "now", timeline.strikes[0]);
  // The feeder in the south is reached before the lane that starts there.
  assert.deepEqual(hits.map((h) => [h.type, h.index]), [["degraded", 1], ["failed", 0]]);
  assert.ok(hits.every((h) => h.at > 0 && h.at < 1));
  // In a year, only what the strike itself breaks counts, not what the storm of the day before left.
  const year = T.yearTimeline(report, "typical");
  assert.deepEqual(T.hits(report, year, "now", year.strikes[1]), []);
  assert.deepEqual(T.hits(report, year, "now", year.strikes[2]).map((h) => h.index), [1]);
});

test("captions tell what happened, for the network on the map", () => {
  const event = T.eventTimeline(report, 0);
  const told = (timeline, network, clock) => T.caption(report, timeline, network, at(timeline, clock));
  const day = (timeline, d) => T.clockOfDay(timeline, d);
  assert.equal(told(event, "now", 0), "Goods flow from the plants to every customer.");
  assert.equal(told(event, "now", event.segments[1].start + 0.1), "Storm");
  assert.equal(told(event, "now", day(event, 0)), "1 lane cut, 1 slowed. 100 pallets a day do not arrive (South 100).");
  assert.equal(told(event, "plan", day(event, 0)), "1 lane cut, 1 slowed. 40 pallets a day do not arrive (South 40).");
  assert.equal(told(event, "now", day(event, 1)), "1 lane repaired. Still 100 pallets a day do not arrive (South 100).");
  assert.equal(told(event, "now", day(event, 3)), "1 lane repaired. Everything arrives again.");
  const year = T.yearTimeline(report, "typical");
  assert.equal(told(year, "now", year.segments[1].start), "Storm · Rain");
  // A repair is news for a moment only; between events all is well.
  assert.equal(told(year, "now", day(year, 12)), "2 lanes repaired. Everything arrives again.");
  assert.equal(told(year, "now", day(year, 150)), "Every delivery arrives.");
  // An event that breaks nothing new leaves the last word to the damage that is still there.
  assert.equal(told(year, "plan", day(year, 10)), "1 lane cut, 1 slowed. 40 pallets a day do not arrive (South 40).");
  assert.equal(told(year, "now", day(year, 363)), "1 slowed. Every delivery still arrives.");
  const quake = T.eventTimeline(report, 1);
  assert.equal(told(quake, "now", day(quake, 0)), "1 slowed, 1 site down. 100 pallets a day do not arrive.");
  assert.equal(told(quake, "now", day(quake, 7)), "1 site reopened. Everything arrives again.");
  assert.equal(told(T.eventTimeline(report, 3), "now", 99), "No trunk or depot lane is hit. Every delivery still arrives.");
});

test("everything is repaired once the last-mile lanes are, which the map does not draw", () => {
  // The drizzle cuts a trunk lane for 3 days and two last-mile lanes for 14, with the plan for 7.
  const drizzle = T.eventTimeline(report, 5);
  const told = T.NETWORKS.map((n) => T.chapters(report, drizzle, n).slice(1).map((c) => `${c.title}: ${c.text}`));
  assert.deepEqual(told, [
    ["Day 3: 1 lane repaired. Every delivery arrives; local repairs go on.", "Day 7: No change on this network.", "Day 14: Local repairs. Everything is repaired."],
    ["Day 3: 1 lane repaired. Every delivery arrives; local repairs go on.", "Day 7: Local repairs. Everything is repaired.", "Day 14: No change on this network."],
  ]);
  // The same from the states of a replay with goods, which count the last-mile lanes, also where goods were short.
  const state = (short, failed, local) => T.trackStates(report, [[0, short, 0, [], short ? [1, short] : [], failed, [], [], [], local, 0]], "now")[0];
  assert.equal(T.repairText(report, state(9, [0], 1), state(0, [], 1)), "1 lane repaired. Everything arrives again; local repairs go on.");
  assert.equal(T.repairText(report, state(9, [0, 1], 0), state(0, [1], 0)), "1 lane repaired. Everything arrives again; repairs go on.");
  assert.equal(T.repairText(report, state(9, [0], 0), state(0, [], 0)), "1 lane repaired. Everything arrives again.");
});

test("chapters list the days of an event and the events of a year", () => {
  const event = T.eventTimeline(report, 0);
  const plan = T.chapters(report, event, "plan");
  assert.deepEqual(plan.map((c) => [c.title, c.unserved]), [["Day 0", [100, 40]], ["Day 1", [100, 40]], ["Day 3", [0, 0]]]);
  assert.match(plan[0].text, /40 pallets/);
  assert.match(T.chapters(report, event, "now")[0].text, /100 pallets/);
  plan.forEach((c) => near(at(event, c.clock).day, c.day));
  // A day on which only the other network changes says so.
  const snow = T.NETWORKS.map((n) => T.chapters(report, T.eventTimeline(report, 2), n));
  assert.deepEqual(snow[0].map((c) => c.day), [0, 1, 3]);
  assert.deepEqual(snow.map((list) => list[2].text), ["No change on this network.", "1 lane repaired. Everything is repaired."]);
  const [now, then] = T.NETWORKS.map((n) => T.chapters(report, T.yearTimeline(report, "typical"), n));
  assert.deepEqual(now.map((c) => [c.day, c.title, c.effect]), [[9, "Storm · Rain", "loss"], [10, "Flurry", "none"], [363, "Late snow", "damage"]]);
  assert.match(now[0].text, /100 pallets/);
  assert.match(then[0].text, /40 pallets/);
  assert.equal(now[1].text, "No trunk or depot lane is hit. Still 100 pallets a day do not arrive (South 100).");
});

test("quarters and planning rounds are steps of equal length", () => {
  const quarters = T.quarterTimeline(report), rounds = T.roundTimeline(report);
  assert.deepEqual(quarters.steps.map((s) => [...s.goods]), [[80, -80, 0], [100, -100, 0]]);
  assert.equal(at(quarters, 0).index, 0);
  assert.equal(at(quarters, quarters.segments[1].start).index, 1);
  assert.equal(T.clockText(report, quarters, at(quarters, quarters.seconds)), "2025 Q2");
  assert.equal(T.stepCaption(report, quarters, 1), "Lane widened. 30 pallets a day undelivered per event on average.");
  assert.deepEqual(rounds.steps.map((s) => [s.label, s.value]), [["Today", 900], ["Round 1", 250]]);
  assert.deepEqual([...rounds.steps[1].goods], [40, -40, -60]);
  assert.equal(T.stepCaption(report, rounds, 1), "Bay ferry (¥12B): the average yearly loss falls from 900 to 250 pallet-days.");
});

test("the networks of the quarters and of the plan follow from today's", () => {
  // A depot opens with its feeder, then the road is widened and becomes faster. At last the ferry goes with the pier,
  // the south gets a plant and orders more. The plan brings the ferry back, faster, and widens the road; then the
  // depot becomes a plant.
  const lanes = [["North", "South", 150, 50], ["North", "Pier", null, null], ["Bay", "South", 40, 20], ["North", "Bay", null, null]];
  const sites = [["North", 0, 1], ["South", 0, 1], ["Bay", 0, 1], ["Pier", 0, 0], ["Shop", 45, 1]];
  const geo = {
    lanes: lanes.map(([u, v, capacity, minutes]) => ({ u, v, capacity, minutes })),
    sites: sites.map(([id, demand, present]) => [id, "", "", 0, 0, demand, present]),
    production: { North: 100, South: 20 },
  };
  const change = (rows, added_sites = [], removed_sites = []) => ({ rows, added_sites, removed_sites });
  const quarters = [
    null,
    change([["add", "Bay", "South", null, 40, 20], ["add", "Bay", "Shop", null, 9, 5]], ["Bay"]),
    change([["capacity", "North", "South", 100, 150], ["minutes", "North", "South", 60, 50]]),
    change([["remove", "North", "Pier", 70, null, 300], ["supply", "SRC", "North", 120, 100], ["supply", "SRC", "South", null, 20], ["demand", "Shop", "SINK", 30, 45]], [], ["Pier"]),
  ].map((changes, i) => ({ label: `Q${i + 1}`, changes }));
  const plan = { changes: [change([["add", "North", "Pier", null, 80, 200], ["capacity", "North", "South", 150, 210]], ["Pier"]), change([["supply", "SRC", "Bay", null, 5]])] };
  const given = JSON.stringify([geo, quarters, plan]);
  const all = T.networks({ geo, quarters, plan }), told = [...all.quarters, ...all.rounds.slice(1)];
  assert.ok(all.now === all.quarters.at(-1) && all.now === all.rounds[0] && all.plan === all.rounds.at(-1));
  assert.deepEqual(told.map((n) => n.name), ["network of Q1", "network of Q2", "network of Q3", "current network", "network of round 1", "network with the plan"]);
  assert.deepEqual(told.map((n) => n.lanes.map((l) => l.capacity)), [[100, 70, null, null], [100, 70, 40, null], [150, 70, 40, null], [150, null, 40, null], [210, 80, 40, null], [210, 80, 40, null]]);
  assert.deepEqual(told.map((n) => n.lanes.map((l) => l.minutes)), [[60, 300, null, null], [60, 300, 20, null], [50, 300, 20, null], [50, null, 20, null], [50, 200, 20, null], [50, 200, 20, null]]);
  assert.deepEqual(told.map((n) => n.sites.map((s) => Number(s.present)).join("")), ["11011", "11111", "11111", "11101", "11111", "11111"]);
  assert.deepEqual(told.map((n) => n.sites.map((s) => s.production).slice(0, 3)), [[120, 0, 0], [120, 0, 0], [120, 0, 0], [100, 20, 0], [100, 20, 0], [100, 20, 5]]);
  assert.deepEqual(told.map((n) => n.sites[4].demand), [30, 30, 30, 45, 45, 45]);
  assert.equal(JSON.stringify([geo, quarters, plan]), given);
  // Without a plan, its network is today's.
  const none = T.networks({ geo, quarters, plan: { changes: [] } });
  assert.ok(none.plan === none.now && none.rounds.length === 1);
});

test("days of a year read as dates", () => {
  const months = report.replay.month_days;
  assert.deepEqual([0, 30, 31, 58, 59, 364, 365, 400].map((d) => T.dateOf(d, months)), ["1 Jan", "31 Jan", "1 Feb", "28 Feb", "1 Mar", "31 Dec", "1 Jan, next year", "5 Feb, next year"]);
});

test("more goods make more and bigger dots, and a slowed lane carries them slower", () => {
  const few = T.dots(100, false), many = T.dots(-8000, false);
  assert.ok(many.gap < few.gap && many.radius > few.radius);
  assert.ok(T.dots(100, true).speed < few.speed);
  const start = T.dotPositions(300, few, 0, 7), later = T.dotPositions(300, few, 0.1, 7);
  assert.ok(start.length >= Math.floor(300 / few.gap));
  assert.ok([...start, ...later].every((x) => x >= 0 && x <= 1));
  near(later[0] - start[0], (0.1 * few.speed) / 300); // forward along the lane
  start.slice(1).forEach((x, i) => near(x - start[i], few.gap / 300));
  assert.deepEqual(T.dotPositions(0, few, 1, 1), []);
});

test("a report keeps every digit of its integers, and nothing else changes", () => {
  // The seed of the review, the last numbers on both sides of 2^53, and digits that are no integers.
  const text = '{"params":{"seed":9007199254740993,"budget":[-9007199254740993,9007199254740991,18446744073709551616]},"x":[0.30000000000000004,1e+300,-0.0,5.0,12345678901234567.0],"label":"M6 \\"9007199254740993\\" \\\\"}';
  const read = readReport(text);
  assert.deepEqual(read, {
    params: { seed: 9007199254740993n, budget: [-9007199254740993n, 9007199254740991, 18446744073709551616n] },
    x: [0.1 + 0.2, 1e300, -0, 5, 12345678901234567],
    label: 'M6 "9007199254740993" \\',
  });
  assert.equal(`${read.params.seed}`, "9007199254740993");
  assert.deepEqual(readReport(JSON.stringify(report)), JSON.parse(JSON.stringify(report)));
  // Beside such a budget, amounts are written as beside a small one.
  assert.match(claims.verdict({ budget: read.params.seed, greedy: { portfolio: [], spent: 0, eal: 1 }, best: { portfolio: [], spent: 0, eal: 1 }, gap: 0, nodes: 1, proved: true }, () => ""), /^At ¥9,007,199,254,740,993B the greedy/);
});

test("the page takes the reports of its own lab and says of others what they are", () => {
  const known = { meta: { format: FORMAT } };
  assert.equal(checkFormat(known), known);
  for (const [other, format] of [[{ meta: {} }, 1], [{}, 1], [{ meta: { format: FORMAT + 1 } }, FORMAT + 1]]) {
    assert.throws(() => checkFormat(other), new RegExp(`^Error: The report has format ${format}, and this page reads format ${FORMAT}: make it again`));
  }
});

/** A page's sentence without its markup. */
const words = (html) => html.replace(/<[^>]*>/g, "").replace(/\s+/g, " ");

test("only a search that has ended calls a portfolio the best one", () => {
  // Rows of `plan.exact` from examples/resilience_lab, --density 0.1 --events 4 --plan-events 30: the same
  // plans without a search, with one that stopped and with one that ended; and with --plan-floor 1, a
  // search that stopped after it had seen a better portfolio, which a longer one improves again.
  const greedy = { portfolio: ["ring", "ferry", "centre"], spent: 57, eal: 3202 };
  const best = { portfolio: ["ring", "tomei", "naha", "centre-l", "ferry"], spent: 117, eal: 2914 };
  const row = { budget: 150, greedy, bound: 32518.9, gap: 0.0089 };
  const skipped = { ...row, best: greedy, nodes: 0, proved: false };
  const stopped = { ...row, best: greedy, nodes: 4, proved: false };
  const improved = { budget: 150, greedy: { ...greedy, spent: 112, eal: 10270.7 }, best: { ...best, spent: 146, eal: 9557.5 }, bound: 11205.7, nodes: 40, proved: false, gap: 0.0783 };
  const ended = { ...row, best, nodes: 9, proved: true };
  const same = { ...row, best: { ...greedy, portfolio: ["ferry", "centre", "ring"] }, nodes: 1, proved: true, gap: 0 };
  const says = (r) => words(claims.verdict(r, (ids) => ids.join(" · ")));
  assert.equal(says(skipped), "At ¥150B nobody has looked for a better portfolio than the greedy one. The greedy portfolio saves at least 99.1% of what the best one does.");
  assert.equal(says(stopped), "At ¥150B the search stopped after 4 plans, none of them better than the greedy portfolio. There may be a better one. The greedy portfolio saves at least 99.1% of what the best one does.");
  assert.equal(
    says(improved),
    "At ¥150B the search stopped after 40 plans. The best that it saw is ring · tomei · naha · centre-l · ferry (¥146B, EAL 9,558), against the greedy ring · ferry · centre (¥112B, EAL 10,271). There may be a better one. The greedy portfolio saves at least 92.1% of what the best one does.",
  );
  assert.equal(says(ended), "At ¥150B the best portfolio is ring · tomei · naha · centre-l · ferry (¥117B, EAL 2,914), against the greedy ring · ferry · centre (¥57B, EAL 3,202).");
  assert.equal(says(same), "At ¥150B the greedy portfolio is the best one.");
  // A gap that is not proved is a bound, and stays one when it is written in tenths of a percent.
  assert.deepEqual([skipped, stopped, improved, ended].map(claims.searchResult), [
    { gap: "≤ 0.9%", end: "no search: bound" },
    { gap: "≤ 0.9%", end: "search stopped: bound" },
    { gap: "≤ 7.9%", end: "search stopped: bound" },
    { gap: "0.9%", end: "optimal" },
  ]);
  for (const [gap, shown] of [[0, "0.0"], [0.0001, "0.1"], [0.001, "0.1"], [0.009, "0.9"], [0.0091, "1.0"], [0.07, "7.0"], [1, "100.0"]]) {
    assert.equal(claims.searchResult({ gap, nodes: 1, proved: false }).gap, `≤ ${shown}%`);
  }
  // How it was done: without a search, with some that stopped, with all of them ended.
  assert.match(claims.searchText([skipped, skipped]), /This report was made without it/);
  assert.match(claims.searchText([ended, improved]), /if it comes to its end\. Where it stopped/);
  assert.match(claims.searchText([ended, same]), /finds the lowest EAL on the planning sample\.\s/);
});

test("the greedy planner's merges are those it asked for, not those of the whole run", () => {
  // `plan` of the site's report (6 rounds, 2 conflicts and 8 projects over budget), and of one without a budget, in
  // which the run made 32 merges.
  const steps = (merged, conflict, over) => [["merged", merged], ["conflict", conflict], ["over budget", over]].flatMap(([result, n]) => Array.from({ length: n }, () => ({ result })));
  assert.equal(claims.mergesText({ greedy_trials: 79, steps: steps(6, 2, 8) }), "greedy planner: 89 three-way merges tried, 6 kept, 2 conflicts");
  assert.equal(claims.mergesText({ greedy_trials: 0, steps: steps(0, 0, 17) }), "greedy planner: 17 three-way merges tried, 0 kept, 0 conflicts");
  assert.equal(claims.mergesText({ greedy_trials: 0, steps: steps(0, 1, 0) }), "greedy planner: 1 three-way merge tried, 0 kept, 1 conflict");
});

test("both planners are counted from the projects on their own", () => {
  // `plan` of the site's report (whose greedy planner evaluated 79 candidates, 17 of them alone), of one in which
  // the lazy greedy finds another portfolio, and of one without a budget.
  const names = (ids) => ids.join(" · ");
  const says = (trials, lazy) => words(claims.lazyText({ trials, lazy }, names)).split(" Its shortcut ")[0];
  const same = { same: true, portfolio: ["ring"], eal: 10916.1 };
  assert.equal(
    says({ standalone: 17, greedy: 62, lazy: 10 }, same),
    "Both planners start from the 17 projects evaluated on their own. From there the greedy one evaluated 62 merged plans. The lazy greedy (CELF), which re-evaluates a project only when its gain from an earlier round could still lead, evaluated 10 and chose the same portfolio.",
  );
  assert.match(says({ standalone: 17, greedy: 1, lazy: 1 }, { ...same, same: false }), /evaluated 1 merged plan\. .* evaluated 1 and chose ring \(EAL 10,916\)\.$/);
  assert.equal(says({ standalone: 17, greedy: 0, lazy: 0 }, same), "Both planners start from the 17 projects evaluated on their own. Neither the greedy one nor the lazy greedy (CELF) had a merged plan to evaluate after that; the latter chose the same portfolio.");
});

test("a sample stands for the strata that it has events of", () => {
  // `plan.sample` of the same reports, with --plan-floor 0 and 1.
  const partial = { events: 30, strata: 299, covered_strata: 28, coverage: 0.63444, size: 30, floor: 0, by_kind: { earthquake: 12, snow: 6, typhoon: 12 } };
  const whole = { events: 301, strata: 299, covered_strata: 299, coverage: 1, size: 30, floor: 1, by_kind: { earthquake: 111, flood: 137, snow: 41, typhoon: 12 } };
  assert.deepEqual([partial, whole].map(claims.isComplete), [false, true]);
  assert.equal(
    words(claims.sampleText(partial)),
    "30 events in proportion to the 299 strata of the event generator. Only 28 of the strata have any: they stand for 63.4% of the events that the generator draws. The EAL leaves out what the others cost, which are the rarest ones; the sample has no flood.",
  );
  assert.equal(
    claims.sampleText(whole),
    "301 events: 30 in proportion to the 299 strata of the event generator, plus enough for at least 1 in every stratum, so rare places and strong earthquakes are represented and weighted by how often they happen.",
  );
  // Without a floor, a large sample covers all strata as well, and a small one may lack several hazards.
  assert.match(claims.sampleText({ ...whole, events: 90_000, size: 90_000, floor: 0 }), /^90,000 events in proportion to the 299 strata of the event generator, none of which is empty, so rare places/);
  assert.match(words(claims.sampleText({ ...partial, events: 1, size: 1, covered_strata: 1, by_kind: { typhoon: 1 } })), /^1 event in .*; the sample has no earthquake and no snowfall and no flood\.$/);
  assert.match(words(claims.sampleText({ ...partial, by_kind: whole.by_kind })), /which are the rarest ones\.$/);
});

test("an error is given if the sample tells it, and a stratum with one event does not", () => {
  // The strata with a single event in the samples of --plan-events 30, with --plan-floor 0 and 1.
  const why = (n) => `${n} of the strata ${n === 1 ? "has" : "have"} a single event, which says nothing about how others would differ, so the standard errors are unknown; they take 2 events or more in every stratum (--plan-floor 2).`;
  const partial = { events: 30, strata: 299, covered_strata: 28, single_strata: 26, coverage: 0.63444, size: 30, floor: 0, by_kind: { earthquake: 12, snow: 6, typhoon: 12 } };
  const whole = { events: 301, strata: 299, covered_strata: 299, single_strata: 297, coverage: 1, size: 30, floor: 1, by_kind: { earthquake: 111, flood: 137, snow: 41, typhoon: 12 } };
  assert.ok(words(claims.sampleText(partial)).endsWith(`the sample has no flood. ${why(26)}`));
  assert.ok(words(claims.sampleText(whole)).endsWith(`weighted by how often they happen. ${why(297)}`));
  assert.ok(words(claims.sampleText({ ...whole, single_strata: 1 })).endsWith(why(1)));
  assert.doesNotMatch(claims.sampleText({ ...whole, events: 802, size: 400, floor: 2, single_strata: 0 }), /unknown/);
  // A measured zero is one, an unknown error is none.
  assert.deepEqual([[24915.3, 5158.9], [0, 0], [29541.1, null]].map((x) => claims.estimate(...x)), ["24,915 ± 5,159", "0 ± 0", "29,541"]);
});

test("a year stands where it is among the simulated ones, however many there are", () => {
  const same = { added_up: [11381, 6705], lost: [11381, 6705] };
  const places = [0.5, 0.9, 0.99].map((percentile) => claims.yearText({ percentile, ...same }, { years: 10_000 }));
  assert.deepEqual(places, [["half", "lose"], ["one in 10", "loses"], ["one in 100", "loses"]].map(([part, lose]) => `At most ${part} of the 10,000 simulated years ${lose} more.`));
  assert.equal(claims.yearText({ percentile: 0.99, ...same }, { years: 1 }), "It is the only year that was simulated.");
  // The worst year of --seed 3 --density 0.1 --events 1 --plan-events 100 --plan-floor 0 --replay-years 500: 5 years
  // add up to more than 101,237, but 8 to more than the 99,655 that its events lose together.
  const overlapping = { percentile: 0.99, added_up: [101237, 97271], lost: [99655, 95689] };
  assert.equal(
    claims.yearText(overlapping, { years: 500 }),
    "Counted one by one, its events lose 101,237 pallet-days on today's network. At most one in 100 of the 500 simulated years loses more. In the replay they strike on their days and their damage overlaps, so together they lose another amount.",
  );
  assert.match(claims.yearText(overlapping, { years: 1 }), /lose 101,237 pallet-days on today's network\. It is the only year that was simulated\. In the replay/);
  // `replay.simulated` of --replay-years 20: 9 years lose more than the typical one, none more than the worst.
  const simulated = { years: 20, events_per_year: 4.45, mean: [1677.3, 905.9], percentiles: [[0.1, 0, 0], [0.5, 480, 0], [0.99, 3994, 2013]] };
  const average = "events arrive at the annual rates (4.5 a year), and their losses add up. The average year loses 1,677 pallet-days, 906 with the plan, an estimate of the expected annual loss (1,877 and 1,007).";
  assert.equal(claims.yearsText(simulated, [1877, 1007]), `20 simulated years: ${average} Half of the years lose at most 480; the worst ones raise the average.`);
  assert.equal(claims.yearsText({ ...simulated, mean: [480, 480] }, [500, 500]).split(". ").at(-1), "Half of the years lose at most 480.");
  assert.equal(claims.yearsText({ ...simulated, years: 1 }, [1877, 1007]), `1 simulated year: ${average}`);
});

test("the command that makes a report again has all of its parameters", () => {
  assert.deepEqual(claims.optionsText({ seed: 9007199254740993n, density: 0.03, quarter_events: 1, plan_floor: 0 }), ["--seed 9007199254740993", "--density 0.03", "--quarter-events 1", "--plan-floor 0"]);
  assert.deepEqual(claims.optionsText({ seed: -3, density: 1e-300 }), ["--seed -3", "--density 1e-300"]);
});

test("cuts are unique only where there are any", () => {
  // `risk.criticality` of the report of the site, of --seed 0 and of --seed 1 with one event each, and one with two kinds.
  const says = (short, unique, unattributed) => claims.cutsText({ shortfall_events: short, unique, unattributed });
  assert.equal(says(303, 303, 0), "The minimum cut was unique in all 303 events with a shortfall.");
  assert.equal(says(1, 1, 0), "The minimum cut was unique in the only event with a shortfall.");
  assert.equal(says(0, 0, 0), "No event of the main sample leaves capacity short.");
  assert.match(says(1303, 1290, 2.778), /^The minimum cut was unique in 1,290 of 1,303 events with a shortfall\. 2\.78 pallets\/day per event stay unattributed: no lane lies in every minimum cut/);
});

test("the goods are those of events that are among the worst of all or of their hazard", () => {
  const text = (count, worst, each) => claims.goodsText(count, { top_events: worst, replay_per_kind: each });
  assert.equal(text(63, 40, 15), "the goods were computed for 63 events only: those with a loss among the 40 worst of all and the 15 worst of each hazard, by the demand that is unserved on the day");
  assert.equal(text(1, 40, 0), "the goods were computed for 1 event only: those with a loss among the 40 worst of all, by the demand that is unserved on the day");
  assert.match(text(4, 0, 1), /among the worst of each hazard, by/);
  assert.equal(text(0, 40, 15), "the goods of single events were not computed");
});

test("a replay says of goods and shortages only what the report has of them", () => {
  const params = { top_events: 1, replay_per_kind: 0 };
  const [storm, quake, year] = [T.eventTimeline(report, 0), T.eventTimeline(report, 1), T.yearTimeline(report, "typical")];
  assert.deepEqual([storm, quake, year].map((t) => t.goods), [true, false, true]);
  const says = (timeline) => [...claims.mapText(timeline, 1, params), claims.replayText(timeline, { states: 1848 })].map(words);
  const routed = /^Dots are goods|miss part of what they ordered|get what they would miss today|min_cost_flow|leave exactly the same demand/;
  for (const timeline of [storm, year]) {
    assert.equal(says(timeline).filter((x) => routed.test(x)).length, 4);
    assert.match(says(timeline).at(-1), /followed 1,848 such states with at\(\)/);
  }
  assert.match(says(storm)[2], /^With the plan shows the same disaster on/);
  assert.match(says(year)[2], /^With the plan shows the same year on/);
  assert.deepEqual(says(quake).filter((x) => routed.test(x)), []);
  assert.deepEqual(says(quake).slice(0, 3), [
    "No goods are on this map: the goods were computed for 1 event only: those with a loss among the worst of all, by the demand that is unserved on the day. It shows the lanes and sites that are damaged, until they are repaired.",
    "Red regions have customers whom no plant reaches, with the pallets a day that these ordered. Which regions go short because the remaining lanes are full, only the goods would tell: Not arriving counts that demand, but it is not on the map.",
    "With the plan shows the same disaster on the network after the investments (how they were chosen); green regions would be cut off today.",
  ]);
  assert.equal(claims.coarseText(0, params), "its replay shows lanes, sites and cut-off customers, but no goods and not which regions go short: the goods of single events were not computed");
  // Before it strikes, too: nothing flows on a map without goods.
  assert.deepEqual([storm, quake].map((t) => T.caption(report, t, "now", at(t, 0))), ["Goods flow from the plants to every customer.", "Every delivery arrives."]);
});

if (process.argv[2]) {
  const real = checkFormat(readReport(readFileSync(process.argv[2], "utf8")));
  const column = Object.fromEntries(real.events.columns.map((name, i) => [name, i]));
  const rows = real.events.rows;
  /** The report that scripts/resilience_data.py makes for the site has events for every scenario. */
  const ofSite = Boolean(real.provenance);

  test("whatever is lost is the loss of an event: undamaged networks deliver everything", () => {
    assert.deepEqual([real.network, ...real.quarters].map(({ kpi }) => [kpi.unserved, kpi.served]), [real.network, ...real.quarters].map(({ kpi }) => [0, kpi.demand]));
    for (const y of real.replay.years) {
      const timeline = T.yearTimeline(real, y.id);
      for (const network of T.NETWORKS) assert.equal(T.stateAt(timeline, network, at(timeline, timeline.seconds)).unserved, 0, y.id);
    }
  });

  test("every event of the report replays to its figures", () => {
    let compared = 0;
    rows.forEach((row, position) => {
      const timeline = T.eventTimeline(real, position);
      const end = at(timeline, timeline.seconds), label = row[column.label];
      T.NETWORKS.forEach((network, i) => {
        const states = timeline.tracks[network];
        assert.equal(states[0].unserved, row[column[i ? "unserved_after" : "unserved"]], label);
        near(T.lostUntil(timeline, network, end), row[column[i ? "lost_after" : "lost"]], label);
        const last = T.stateAt(timeline, network, end);
        assert.equal(last.unserved + last.failed.size + last.degraded.size + last.outages.size + last.isolated.size, 0, label);
        const full = real.replay.events[String(row[column.id])];
        if (full) {
          // The two descriptions of an event in the report agree on every day the map changes.
          const drawn = states.map((s) => ({ ...s, goods: null, short: null }));
          const look = ({ day, lost, ...rest }) => JSON.stringify(Object.values(rest).map((x) => (x instanceof Set ? sorted(x) : x)));
          const changes = drawn.filter((s, i) => !i || i === drawn.length - 1 || look(s) !== look(drawn[i - 1]));
          assert.deepEqual(T.courseStates(real, position, network), changes, label);
          compared += 1;
        }
        for (const h of T.hits(real, timeline, network, timeline.strikes[0])) assert.ok(h.at >= 0 && h.at < 1);
        for (const c of T.chapters(real, timeline, network)) assert.ok(c.text.length > 10 && !/undefined|NaN/.test(c.text), c.text);
      });
    });
    assert.equal(compared, 2 * Object.keys(real.replay.events).length);
    assert.ok(compared > 0 || !ofSite);
  });

  test("no event is said to be repaired before its last repair", () => {
    const done = ["done", "done_after"].map((name) => real.replay.course_columns.indexOf(name));
    rows.forEach((row, position) => {
      const timeline = T.eventTimeline(real, position);
      T.NETWORKS.forEach((network, i) => {
        const last = real.replay.courses[position][done[i]];
        for (const s of timeline.tracks[network]) assert.equal(s.left, s.day < last, `${row[column.label]}, ${network}, day ${s.day}`);
        for (const c of T.chapters(real, timeline, network)) assert.ok(c.day >= last || !c.text.includes("Everything is repaired."), `${row[column.label]}, ${network}, day ${c.day}: ${c.text}`);
      });
    });
  });

  test("no replay lets goods use a broken lane", () => {
    const timelines = [...rows.keys()].map((i) => T.eventTimeline(real, i)).concat(real.replay.years.map((y) => T.yearTimeline(real, y.id)));
    for (const { id, tracks } of timelines) {
      for (const n of T.NETWORKS) for (const s of tracks[n]) assert.ok(!s.goods || [...s.failed].every((lane) => !s.goods[lane]), `${id}, ${n}, day ${s.day}`);
    }
  });

  test("every network has room for its goods, and in every quarter the lanes of its history", () => {
    const all = T.networks(real), order = new Map(real.quarters.map((q, i) => [q.version_id, i]));
    const total = (list) => list.reduce((a, b) => a + b, 0);
    const carries = (network, goods, label) => goods.forEach((n, i) => assert.ok(Math.abs(n) <= (network.lanes[i].capacity ?? 0), `${label}: ${n} pallets on lane ${i} for ${network.lanes[i].capacity}`));
    T.quarterTimeline(real).steps.forEach(({ goods }, at) => carries(all.quarters[at], goods, all.quarters[at].name));
    T.roundTimeline(real).steps.forEach(({ goods }, at) => carries(all.rounds[at], goods, all.rounds[at].name));
    for (const n of T.NETWORKS) {
      for (const x of [...real.replay.years, ...Object.values(real.replay.events)]) for (const s of T.trackStates(real, x[n], n)) carries(all[n], s.goods, `${x.id ?? "event"}, ${n}, day ${s.day}`);
    }
    for (const [at, { lanes, sites, name }] of all.quarters.entries()) {
      lanes.forEach(({ capacity, minutes }, i) => {
        assert.equal(capacity, real.geo.lanes[i].history.filter(([version]) => order.get(version) <= at).at(-1)?.[2] ?? null, `${name}, lane ${i}`);
        assert.equal(minutes > 0, capacity != null, `${name}, lane ${i}`);
      });
      assert.equal(total(sites.map((s) => s.demand)), real.quarters[at].kpi.demand, name);
    }
    for (const { sites, name } of [...all.quarters, ...all.rounds]) {
      assert.ok(total(sites.map((s) => s.production)) >= total(sites.map((s) => s.demand)), name);
      assert.ok(sites.every((s) => s.present || !(s.demand || s.production)), name);
    }
    assert.equal(all.rounds.length, real.plan.portfolio.length + 1);
  });

  test("what is short is what is missing", () => {
    const tracks = [...real.replay.years, ...Object.values(real.replay.events)].flatMap((x) => T.NETWORKS.map((n) => T.trackStates(real, x[n], n)));
    for (const states of tracks) {
      for (const s of states) {
        assert.equal([...s.short.values()].reduce((a, b) => a + b, 0), s.unserved);
        assert.ok(s.cutOff <= s.unserved);
      }
    }
    assert.ok(tracks.length > 0);
  });

  test("the shown years lose what the report says, and never more with the plan", () => {
    for (const y of real.replay.years) {
      const timeline = T.yearTimeline(real, y.id);
      const end = at(timeline, timeline.seconds);
      T.NETWORKS.forEach((network, i) => near(T.lostUntil(timeline, network, end), y.lost[i], y.id));
      assertLosses(timeline, y);
      for (const clock of T.stops(timeline)) {
        const where = at(timeline, clock);
        assert.ok(T.stateAt(timeline, "plan", where).unserved <= T.stateAt(timeline, "now", where).unserved);
      }
      assert.equal(timeline.strikes.reduce((n, s) => n + s.events.length, 0), y.events.length);
      assert.ok(timeline.seconds > 30 && timeline.seconds < 120, `${timeline.seconds} s`);
    }
    assert.equal(real.replay.years.length, 3);
  });

  test("the goods are there for the events that the page names", () => {
    const { top_events: worst, replay_per_kind: each } = real.meta.params;
    const ranked = rows.filter((row) => row[column.unserved]).sort((a, b) => b[column.unserved] - a[column.unserved] || a[column.id] - b[column.id]);
    const place = (row, among) => among.indexOf(row);
    const chosen = ranked.filter((row) => place(row, ranked) < worst || place(row, ranked.filter((r) => r[column.kind] === row[column.kind])) < each);
    assert.deepEqual(sorted(chosen.map((row) => String(row[column.id]))), sorted(Object.keys(real.replay.events)));
  });

  test("the shown years are where the page says among the simulated ones", () => {
    const { years, percentiles } = real.replay.simulated;
    for (const y of real.replay.years) {
      assert.equal(y.added_up[0], percentiles.find(([q]) => q === y.percentile)[1], y.id);
      // The rank stands behind the figure that is ranked, or behind none if the replay has the same.
      const text = claims.yearText(y, { years });
      assert.match(text, /At most (half|one in \d+) of the [\d,]+ simulated years loses? more\.|only year/);
      assert.equal(text.startsWith(`Counted one by one, its events lose ${y.added_up[0].toLocaleString("en-US")} pallet-days`), y.added_up[0] !== y.lost[0], text);
    }
  });

  test("what the page says about the plan is what the report proves", () => {
    const { exact, sample, baseline } = real.plan;
    for (const row of exact) {
      const text = claims.verdict(row, (ids) => ids.join(" · "));
      assert.equal(/ is the best one\.$|the best portfolio is /.test(text), row.proved, text);
      const [greedy, best] = [row.greedy, row.best].map(({ eal }) => baseline.eal - eal);
      if (row.proved && best > 0) assert.ok(Math.abs(row.gap - (1 - greedy / best)) < 2e-4, `¥${row.budget}B: ${row.gap}`);
    }
    assert.ok(exact.length > 0);
    assert.equal(claims.isComplete(sample), sample.coverage === 1);
  });

  test("an estimate has a standard error unless a stratum has a single event", () => {
    const { plan, annual } = real;
    const errors = [[plan.sample, plan.baseline.eal_se], ...plan.projects.map((p) => [plan.sample, p.gain_se]), ...[annual.before, annual.after].map((a) => [annual.sample, a.eal_se])];
    for (const [sample, error] of errors) assert.equal(error === null, sample.single_strata > 0);
    assert.equal(plan.sample.single_strata > 0, /standard errors are unknown/.test(claims.sampleText(plan.sample)));
    assert.ok(!ofSite || plan.sample.single_strata === 0);
  });

  test("the page has something to show for every scenario", () => {
    const hazards = ["typhoon", "earthquake", "flood", "snow"].filter((kind) => ofSite || rows.some((r) => r[column.kind] === kind && r[column.unserved]));
    assert.deepEqual(real.replay.featured.map((id) => rows.find((r) => r[column.id] === id)[column.kind]), hazards);
    // Those of the site with their goods; others have them only if they were asked for.
    const routed = real.replay.featured.map((id) => T.eventTimeline(real, rows.findIndex((r) => r[column.id] === id)).goods);
    assert.deepEqual(routed, real.replay.featured.map((id) => ofSite || String(id) in real.replay.events));
    assert.equal(T.quarterTimeline(real).steps.length, real.quarters.length);
    const rounds = T.roundTimeline(real);
    assert.deepEqual([...rounds.steps.at(-1).goods], [...T.intactState(real, "plan").goods]);
    rounds.steps.forEach((_, i) => assert.ok(!/undefined|NaN/.test(T.stepCaption(real, rounds, i))));
  });
}
