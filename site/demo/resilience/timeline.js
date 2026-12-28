// Playback logic of the Resilience Lab: timelines, states and texts made from the report. No DOM and
// no simulation: every figure comes from the report, and the page (app.js, player.js) and the tests
// (tests/site/resilience_lab.mjs) share this module.
//
// A timeline is a list of segments measured in playback seconds. A segment of type
//   "before"  shows the intact network;
//   "strike"  shows an event arriving on one day (`progress` runs from 0 to 1);
//   "run"     lets the days pass from `from` to `to`, evenly or, for a single event, slowly at first;
//   "hold"    shows one step (`index`) of a timeline without days (quarters, planning rounds).
// position() says where a clock is, stateAt() which state of the report holds there.

export const NETWORKS = ["now", "plan"];
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const KM_PER_DEGREE = 110.57;
/** Seconds of a year without its events, of the strikes with and without an effect on deliveries. */
const YEAR_SECONDS = 34;
const STRIKE_SECONDS = { loss: 2.4, damage: 1.2, none: 0.7 };
const EVENT_SECONDS = { before: 1.6, strike: 3.4 };
/** Playback seconds for which a repair is news: its lanes light up and the caption tells of it. */
const NEWS_SECONDS = 1.6;

const named = (columns, row) => Object.fromEntries(columns.map((name, i) => [name, row[i]]));
const number = (n) => Math.round(n).toLocaleString("en-US");
export const plural = (n, one, many = `${one}s`) => `${number(n)} ${n === 1 ? one : many}`;

// ------------------------------------------------------------------ states

function applyGoods(goods, changes) {
  const out = Int32Array.from(goods);
  for (let i = 0; i < changes.length; i += 2) out[changes[i]] = changes[i + 1];
  return out;
}

function pairs(flat) {
  const out = new Map();
  for (let i = 0; i < flat.length; i += 2) out.set(flat[i], flat[i + 1]);
  return out;
}

// The states name the damaged lanes and sites that the map draws. It draws no last-mile lanes; `left` tells
// whether anything is still to be repaired, those included.

/** The network without damage: every lane's goods and nothing missing. The lab makes no report of networks
 * that fall short while they are intact. */
export function intactState(report, network) {
  return {
    day: 0, unserved: 0, cutOff: 0, lost: 0, short: new Map(),
    goods: applyGoods(new Int32Array(report.geo.lanes.length), report.replay.intact[network]),
    failed: new Set(), degraded: new Set(), outages: new Set(), isolated: new Set(), left: false,
  };
}

/** Adds the pallet-days lost before each state (the state's demand counts from its day on). */
function withLosses(states) {
  let lost = 0;
  states.forEach((s, i) => {
    if (i) lost += states[i - 1].unserved * (s.day - states[i - 1].day);
    s.lost = lost;
  });
  return states;
}

/** The states of a track of the report (a year, or an event replayed with its goods). */
export function trackStates(report, rows, network) {
  let goods = intactState(report, network).goods;
  return withLosses(
    rows.map((row) => {
      const s = named(report.replay.state_columns, row);
      goods = applyGoods(goods, s.flow);
      return {
        day: s.day, unserved: s.unserved, cutOff: s.cut_off, goods, short: pairs(s.short),
        failed: new Set(s.failed), degraded: new Set(s.degraded), outages: new Set(s.outages), isolated: new Set(s.isolated),
        left: s.failed.length + s.degraded.length + s.outages.length + s.local_failed + s.local_degraded > 0,
      };
    }),
  );
}

/** The states of any main event from its course: the same as trackStates() without goods and
 * without the prefectures that go short (`goods` and `short` are null), and without the days on
 * which only last-mile lanes are repaired, which the map does not draw. */
export function courseStates(report, position, network) {
  const e = named(report.events.columns, report.events.rows[position]);
  const c = named(report.replay.course_columns, report.replay.courses[position]);
  const days = report.annual.days;
  const plan = network === "plan";
  const back = (elements, digits) => elements.map((x, i) => [x, Number(digits[i])]);
  const failed = [...back(e.failed, c.failed_until), ...(plan ? pairs(c.plan_failed) : [])];
  const degraded = [...back(e.degraded, c.degraded_until), ...(plan ? pairs(c.plan_degraded) : [])];
  const outages = back(e.outages, c.outages_until);
  const isolated = back(e.isolated_points, plan ? c.isolated_until_after : c.isolated_until).filter(([, k]) => k > 0);
  const unserved = plan ? c.unserved_after : c.unserved, done = plan ? c.done_after : c.done;
  const steps = new Set([0, days.indexOf(done), ...[...failed, ...degraded, ...outages, ...isolated].map(([, k]) => k)]);
  for (let k = 1; k <= unserved.length; k++) if ((unserved[k] ?? 0) !== unserved[k - 1]) steps.add(k);
  const left = (elements, k) => new Set(elements.filter(([, until]) => until > k).map(([x]) => x));
  return withLosses(
    [...steps].sort((a, b) => a - b).map((k) => {
      const cut = left(isolated, k);
      return {
        day: days[k], unserved: unserved[k] ?? 0, goods: null, short: null,
        cutOff: [...cut].reduce((sum, i) => sum + report.geo.sites[i][5], 0),
        failed: left(failed, k), degraded: left(degraded, k), outages: left(outages, k), isolated: cut, left: days[k] < done,
      };
    }),
  );
}

// ------------------------------------------------------------------ networks

/** The networks that the map draws: `now`, `plan`, those of the `quarters`, of which the last one is `now`, and of the
 * planner's `rounds`, which go from `now` to `plan`. Each has a `name`; its lanes with their `capacity` and `minutes`,
 * null for a lane that is not there; and its sites, whether they are `present`, with their `demand` and `production`.
 * The report has today's network and change sets, which lead back to every quarter and on to every round. */
export function networks(report) {
  const { geo } = report;
  const lane = new Map(geo.lanes.map(({ u, v }, i) => [`${u}|${v}`, i]));
  const site = new Map(geo.sites.map(([id], i) => [id, i]));
  const now = {
    name: "current network",
    lanes: geo.lanes.map(({ capacity, minutes }) => ({ capacity, minutes })),
    sites: geo.sites.map(([id, , , , , demand, present]) => ({ present: Boolean(present), demand, production: geo.production[id] ?? 0 })),
  };
  /** The other end of a change set, from the network before it or, with `back`, after it. */
  const follow = (network, changes, name, back = false) => {
    const [lanes, sites] = [[...network.lanes], [...network.sites]];
    const set = (list, i, values) => (list[i] = { ...list[i], ...values });
    for (const [kind, u, v, before, after, minutes] of changes.rows) {
      const value = back ? before : after, i = lane.get(`${u}|${v}`);
      if (kind === "supply") set(sites, site.get(v), { production: value ?? 0 });
      else if (kind === "demand") set(sites, site.get(u), { demand: value ?? 0 });
      else if (i === undefined) continue; // the map has no lanes of the last mile
      else if (kind === "capacity" || kind === "minutes") set(lanes, i, { [kind]: value });
      else set(lanes, i, { capacity: value, minutes: value == null ? null : minutes });
    }
    for (const id of changes.added_sites) set(sites, site.get(id), { present: !back });
    for (const id of changes.removed_sites) set(sites, site.get(id), { present: back });
    return { name, lanes, sites };
  };
  const quarters = [now], rounds = [now];
  for (let i = report.quarters.length - 1; i > 0; i--) quarters.unshift(follow(quarters[0], report.quarters[i].changes, `network of ${report.quarters[i - 1].label}`, true));
  report.plan.changes.forEach((changes, i, { length }) => rounds.push(follow(rounds[i], changes, i + 1 < length ? `network of round ${i + 1}` : "network with the plan")));
  return { now, plan: rounds.at(-1), quarters, rounds };
}

// ------------------------------------------------------------------ timelines

function finish(timeline) {
  let clock = 0;
  for (const s of timeline.segments) {
    s.start = clock;
    clock += s.seconds;
  }
  timeline.seconds = clock;
  timeline.peak = Math.max(0, ...NETWORKS.flatMap((n) => (timeline.tracks[n] || []).map((s) => s.unserved)));
  return timeline;
}

/** One of the simulated years: days pass evenly and wait while an event strikes. */
export function yearTimeline(report, id) {
  const y = report.replay.years.find((x) => x.id === id);
  if (!y) throw new Error(`no year ${id} in the report`);
  const tracks = Object.fromEntries(NETWORKS.map((n) => [n, trackStates(report, y[n], n)]));
  const strikes = [];
  for (const [day, kind, label, severity, fp, lost, lostAfter, done] of y.events) {
    const event = { kind, label, severity, fp, lost, lostAfter, done };
    if (strikes.at(-1)?.day === day) strikes.at(-1).events.push(event);
    else strikes.push({ day, events: [event] });
  }
  const months = report.replay.month_days;
  const year = months.reduce((a, b) => a + b, 0);
  const end = Math.max(year, ...NETWORKS.map((n) => tracks[n].at(-1).day));
  const timeline = { kind: "year", id, end, year, tracks, strikes, segments: [], intact: intactStates(report), goods: true, source: y };
  let day = 0;
  const run = (to) => timeline.segments.push({ type: "run", from: day, to, seconds: ((to - day) / year) * YEAR_SECONDS });
  for (const strike of strikes) {
    run(strike.day);
    const [before, after] = around(timeline, "now", strike);
    const damaged = after.failed.size + after.degraded.size + after.outages.size > before.failed.size + before.degraded.size + before.outages.size;
    strike.effect = after.unserved > before.unserved ? "loss" : damaged ? "damage" : "none";
    timeline.segments.push({ type: "strike", strike, seconds: STRIKE_SECONDS[strike.effect] });
    day = strike.day;
  }
  run(end);
  timeline.ticks = [];
  for (let at = 0, m = 0; at < end; at += months[m % 12], m++) timeline.ticks.push({ day: at, label: MONTHS[m % 12] });
  return finish(timeline);
}

/** One main event: the intact network, the strike, then the recovery until the last repair.
 * `goods` tells whether the report knows the goods all along: it does for the worst events of all and
 * of every hazard, and for those that damage neither network, which leave the goods as they were. An event
 * can spare today's network and hit a lane that only the plan has. */
export function eventTimeline(report, position) {
  const e = named(report.events.columns, report.events.rows[position]);
  const full = report.replay.events[String(e.id)];
  const course = named(report.replay.course_columns, report.replay.courses[position]);
  const harmless = !course.done && !course.done_after;
  const intact = intactStates(report);
  const tracks = Object.fromEntries(
    NETWORKS.map((n) => [n, full ? trackStates(report, full[n], n) : courseStates(report, position, n)]),
  );
  if (!full) for (const n of NETWORKS) {
    if (harmless) tracks[n].forEach((s) => Object.assign(s, { goods: intact[n].goods, short: new Map() }));
    else intact[n].goods = null;
  }
  const end = Math.max(...NETWORKS.map((n) => tracks[n].at(-1).day));
  const event = { id: e.id, kind: e.kind, label: e.label, severity: e.severity, fp: e.footprint, lost: e.lost, lostAfter: e.lost_after, done: end };
  const strike = { day: 0, events: [event], effect: e.unserved ? "loss" : "damage" };
  const steps = new Set(NETWORKS.flatMap((n) => tracks[n].map((s) => s.day))).size - 1;
  const timeline = {
    kind: "event", id: e.id, end, tracks, strikes: [strike], intact, goods: Boolean(full) || harmless,
    segments: [
      { type: "before", seconds: EVENT_SECONDS.before },
      { type: "strike", strike, seconds: EVENT_SECONDS.strike },
      { type: "run", from: 0, to: end, eased: true, seconds: end ? Math.min(13, Math.max(5, 2.4 + 1.9 * steps)) : 1.5 },
    ],
  };
  timeline.ticks = [...new Set(NETWORKS.flatMap((n) => tracks[n].map((s) => s.day)))].sort((a, b) => a - b).map((day) => ({ day, label: day ? String(day) : "day 0" }));
  return finish(timeline);
}

/** The quarters of the network's history (the first figure: expected undelivered demand). */
export function quarterTimeline(report) {
  return steps("quarters", report.replay.quarters, report.quarters.map((q) => ({ value: q.risk.expected_unserved, label: q.label })), 2.8, report);
}

/** The planner's rounds: the network of today, then one more project at a time. */
export function roundTimeline(report) {
  const merged = report.plan.steps.filter((s) => s.result === "merged");
  const values = [{ value: report.plan.baseline.eal, label: "Today" }, ...merged.map((s) => ({ value: s.eal_after, label: `Round ${s.round}`, project: s.project }))];
  return steps("rounds", report.replay.rounds, values, 2.8, report);
}

function steps(kind, changes, values, seconds, report) {
  let goods = new Int32Array(report.geo.lanes.length);
  const list = values.map((v, i) => ({ ...v, goods: (goods = applyGoods(goods, changes[i])) }));
  const timeline = { kind, id: kind, steps: list, tracks: {}, strikes: [], segments: list.map((_, index) => ({ type: "hold", index, seconds })), ticks: [] };
  finish(timeline);
  timeline.peak = Math.max(...values.map((v) => v.value));
  return timeline;
}

const intactStates = (report) => Object.fromEntries(NETWORKS.map((n) => [n, intactState(report, n)]));

// ------------------------------------------------------------------ time

/** Where `clock` (playback seconds) is: its segment, the day (null before an event and on
 * timelines without days), and how far a strike has come. */
export function position(timeline, clock) {
  const at = Math.min(Math.max(clock, 0), timeline.seconds);
  let i = timeline.segments.findIndex((s) => at < s.start + s.seconds);
  if (i < 0) i = timeline.segments.length - 1;
  const segment = timeline.segments[i];
  const t = segment.seconds ? Math.min(1, (at - segment.start) / segment.seconds) : 1;
  const where = { clock: at, segment, day: null, strike: null, progress: 1, index: segment.index ?? null };
  if (segment.type === "strike") Object.assign(where, { day: segment.strike.day, strike: segment.strike, progress: t });
  if (segment.type === "run") {
    const day = segment.from + (segment.to - segment.from) * (segment.eased ? t * t : t);
    // A clock computed from a day comes back as that day, not as a hair before it.
    where.day = Math.abs(day - Math.round(day)) < 1e-6 ? Math.round(day) : day;
  }
  return where;
}

/** The clock at which `day` begins, after everything that happens on it. */
export function clockOfDay(timeline, day) {
  for (const s of [...timeline.segments].reverse()) {
    if (s.type !== "run" || s.from > day) continue;
    const t = s.to > s.from ? Math.min(1, (day - s.from) / (s.to - s.from)) : 0;
    return s.start + s.seconds * (s.eased ? Math.sqrt(t) : t);
  }
  return 0;
}

/** Position on the axis (0 to 1): by the day in a year, by playback time otherwise. */
export function axis(timeline, clock) {
  if (timeline.kind !== "year") return timeline.seconds ? clock / timeline.seconds : 0;
  return position(timeline, clock).day / timeline.end;
}

/** The clock of a position on the axis. */
export function clockAt(timeline, x) {
  const at = Math.min(1, Math.max(0, x));
  return timeline.kind === "year" ? clockOfDay(timeline, at * timeline.end) : at * timeline.seconds;
}

/** The clocks at which something changes: every state of either network, or every step. */
export function stops(timeline) {
  if (timeline.steps) return timeline.segments.map((s) => s.start);
  const days = new Set([0, timeline.end, ...timeline.strikes.map((s) => s.day), ...NETWORKS.flatMap((n) => timeline.tracks[n].map((s) => s.day))]);
  const out = [...days].sort((a, b) => a - b).map((day) => clockOfDay(timeline, day));
  return timeline.kind === "event" ? [0, ...out] : out;
}

/** The next (or, with -1, the previous) of stops() from `clock`. */
export function neighbour(timeline, clock, direction) {
  const list = stops(timeline);
  const found = direction > 0 ? list.find((c) => c > clock + 1e-6) : list.findLast((c) => c < clock - 1e-6);
  return found ?? (direction > 0 ? timeline.seconds : 0);
}

/** The states just before and right after a strike on one network. */
export function around(timeline, network, strike) {
  const states = timeline.tracks[network];
  const before = states.findLast((s) => s.day < strike.day) ?? timeline.intact[network];
  return [before, states.findLast((s) => s.day <= strike.day) ?? timeline.intact[network]];
}

/** The state that holds at a position: an event changes the network once it has passed. */
export function stateAt(timeline, network, where) {
  if (where.segment.type === "before") return timeline.intact[network];
  if (where.strike) return around(timeline, network, where.strike)[where.progress < 1 ? 0 : 1];
  return timeline.tracks[network].findLast((s) => s.day <= where.day) ?? timeline.intact[network];
}

/** Whether the network came into its current state just now, as playback goes. */
export const isNews = (timeline, state, where) => where.clock - clockOfDay(timeline, state.day) < NEWS_SECONDS;

/** Pallet-days lost until a position. While an event strikes, the state before it is still the one that
 * counts, up to the day of the strike. */
export function lostUntil(timeline, network, where) {
  const s = stateAt(timeline, network, where);
  return s.lost + (where.day == null ? 0 : s.unserved * (where.day - s.day));
}

/** The undelivered demand of a network over the axis: steps [from, to, value]. */
export function profile(timeline, network) {
  if (timeline.steps) return timeline.steps.map((s, i) => [i / timeline.steps.length, (i + 1) / timeline.steps.length, s.value]);
  const states = timeline.tracks[network];
  const x = (day) => axis(timeline, clockOfDay(timeline, day));
  return states.map((s, i) => [x(s.day), i + 1 < states.length ? x(states[i + 1].day) : 1, s.unserved]);
}

// ------------------------------------------------------------------ strikes

/** Share of a typhoon's track at which it is closest to a point, or the distance of a point from
 * the centre of any other event in radii (both clamped to 0–1). */
export function arrival(fp, lat, lon) {
  const [shape, lat0, lon0, radius, lat1, lon1] = fp;
  const k = KM_PER_DEGREE * Math.cos((lat0 * Math.PI) / 180);
  const x = (lon - lon0) * k, y = (lat - lat0) * KM_PER_DEGREE;
  let share;
  if (shape === "band") {
    const dx = (lon1 - lon0) * k, dy = (lat1 - lat0) * KM_PER_DEGREE;
    share = (x * dx + y * dy) / (dx * dx + dy * dy);
  } else share = Math.hypot(x, y) / radius;
  return Math.min(1, Math.max(0, share));
}

/** What a strike breaks on one network, in the order the event reaches it: `at` is the progress
 * of the strike. The model applies an event at once; the order is drawn from its footprint. */
export function hits(report, timeline, network, strike) {
  const [before, after] = around(timeline, network, strike);
  const sites = report.geo.sites;
  const index = new Map(sites.map((s, i) => [s[0], i]));
  const reach = (lat, lon) => 0.06 + 0.86 * Math.min(...strike.events.map((e) => arrival(e.fp, lat, lon)));
  const out = [];
  for (const type of ["failed", "degraded"]) {
    for (const i of after[type]) {
      if (before[type].has(i)) continue;
      const a = sites[index.get(report.geo.lanes[i].u)], b = sites[index.get(report.geo.lanes[i].v)];
      out.push({ type, index: i, at: reach((a[3] + b[3]) / 2, (a[4] + b[4]) / 2) });
    }
  }
  for (const i of after.outages) if (!before.outages.has(i)) out.push({ type: "outages", index: i, at: reach(sites[i][3], sites[i][4]) });
  return out.sort((a, b) => a.at - b.at || a.index - b.index);
}

// ------------------------------------------------------------------ texts

/** A day of a year as a date: "12 Sep", or "12 Jan, next year". */
export function dateOf(day, months) {
  let left = Math.floor(day), m = 0;
  while (left >= months[m % 12]) left -= months[m++ % 12];
  return `${left + 1} ${MONTHS[m % 12]}${m >= 12 ? ", next year" : ""}`;
}

/** The time shown for a position: "Before", "Day 3", "12 Sep" or a step's label. */
export function clockText(report, timeline, where) {
  if (timeline.steps) return timeline.steps[where.index].label;
  if (where.day == null) return "Before";
  return timeline.kind === "year" ? dateOf(where.day, report.replay.month_days) : `Day ${Math.floor(where.day)}`;
}

/** The prefectures that miss most, e.g. "Osaka 2,199, Hyogo 1,676 and 2 more". */
export function places(report, state, most = 2) {
  if (!state.short?.size) return "";
  const list = [...state.short].sort((a, b) => b[1] - a[1] || a[0] - b[0]);
  const names = list.slice(0, most).map(([p, n]) => `${report.geo.prefectures[p].name} ${number(n)}`);
  const more = list.length - names.length;
  return names.join(", ") + (more > 0 ? ` and ${number(more)} more` : "");
}

const missing = (report, s) => {
  const where = places(report, s);
  return `${number(s.unserved)} pallets a day do not arrive${where ? ` (${where})` : ""}.`;
};

/** What a strike did: the damage that is new, and the deliveries it costs. */
export function strikeText(report, before, after) {
  const fresh = (name) => [...after[name]].filter((x) => !before[name].has(x)).length;
  const parts = [];
  if (fresh("failed")) parts.push(`${plural(fresh("failed"), "lane")} cut`);
  if (fresh("degraded")) parts.push(`${number(fresh("degraded"))} slowed`);
  if (fresh("outages")) parts.push(`${plural(fresh("outages"), "site")} down`);
  const damage = parts.length ? `${parts.join(", ")}. ` : "No trunk or depot lane is hit. ";
  if (after.unserved > before.unserved) return damage + missing(report, after);
  return damage + (after.unserved ? `Still ${missing(report, after)}` : "Every delivery still arrives.");
}

/** What changed since the state before, when nothing struck: repairs and what they bring back. */
export function repairText(report, before, after) {
  const back = (name) => [...before[name]].filter((x) => !after[name].has(x)).length;
  const lanes = back("failed") + back("degraded"), parts = [];
  if (lanes) parts.push(`${plural(lanes, "lane")} repaired`);
  if (back("outages")) parts.push(`${plural(back("outages"), "site")} reopened`);
  const repairs = parts.length ? `${parts.join(", ")}. ` : "Local repairs. ";
  if (after.unserved) return `${repairs}Still ${missing(report, after)}`;
  const local = !(after.failed.size + after.degraded.size + after.outages.size);
  const more = after.left ? `; ${local ? "local " : ""}repairs go on` : "";
  if (before.unserved) return `${repairs}Everything arrives again${more}.`;
  return repairs + (more ? `Every delivery arrives${more}.` : "Everything is repaired.");
}

/** One sentence for what the map shows at a position. */
export function caption(report, timeline, network, where) {
  if (where.segment.type === "before") return timeline.goods ? "Goods flow from the plants to every customer." : "Every delivery arrives.";
  if (where.strike && where.progress < 1) return where.strike.events.map((e) => e.label).join(" · ");
  const states = timeline.tracks[network];
  const state = stateAt(timeline, network, where);
  const calm = !state.unserved && !(state.failed.size + state.degraded.size + state.outages.size);
  // Between the events of a year, nothing is left to tell but that all is well.
  if (calm && timeline.kind === "year" && !isNews(timeline, state, where)) return "Every delivery arrives.";
  const strike = timeline.strikes.find((s) => s.day === state.day);
  if (strike) return strikeText(report, ...around(timeline, network, strike));
  const i = states.indexOf(state);
  return i > 0 ? repairText(report, states[i - 1], state) : "Every delivery arrives.";
}

/** One sentence for a step of a timeline without days. */
export function stepCaption(report, timeline, index) {
  const step = timeline.steps[index];
  if (timeline.kind === "quarters") return `${report.quarters[index].note}. ${number(step.value)} pallets a day undelivered per event on average.`;
  if (!step.project) return `Before the plan: ${number(step.value)} pallet-days lost in an average year.`;
  const project = report.plan.projects.find((p) => p.id === step.project);
  return `${project.name} (¥${number(project.cost)}B): the average yearly loss falls from ${number(timeline.steps[index - 1].value)} to ${number(step.value)} pallet-days.`;
}

/** The chapters of a timeline for the page's list: `day`, `clock` to jump to, `text` for one of the
 * networks, and the undelivered demand on both from then on. A year lists its events, an event the
 * days on which either network changes. */
export function chapters(report, timeline, network) {
  if (timeline.kind === "year") {
    return timeline.strikes.map((strike) => ({
      day: strike.day, clock: clockOfDay(timeline, strike.day), kind: strike.events[0].kind, effect: strike.effect,
      title: strike.events.map((e) => e.label).join(" · "),
      text: strikeText(report, ...around(timeline, network, strike)), unserved: NETWORKS.map((n) => around(timeline, n, strike)[1].unserved),
    }));
  }
  const days = [...new Set(NETWORKS.flatMap((n) => timeline.tracks[n].map((s) => s.day)))].sort((a, b) => a - b);
  const at = (day, n) => stateAt(timeline, n, position(timeline, clockOfDay(timeline, day)));
  return days.map((day, i) => {
    const [before, state] = [i ? at(days[i - 1], network) : timeline.intact[network], at(day, network)];
    const text = !i ? strikeText(report, before, state) : state === before ? "No change on this network." : repairText(report, before, state);
    return { day, clock: clockOfDay(timeline, day), title: `Day ${day}`, text, unserved: NETWORKS.map((n) => at(day, n).unserved) };
  });
}

// ------------------------------------------------------------------ goods

/** How the goods of a lane are drawn: the distance between two dots and their radius in pixels,
 * and their speed (a slowed lane at half speed). Dots show direction and volume, not a time
 * scale: the days pass much faster than any lorry. */
export function dots(pallets, slowed) {
  const share = Math.min(1, Math.sqrt(Math.abs(pallets) / 9000));
  return { gap: 40 - 27 * share, radius: 1.4 + 2.2 * share, speed: slowed ? 14 : 30 };
}

/** Positions (0–1 along the lane) of a lane's dots at a moment of the flow clock. */
export function dotPositions(length, { gap, speed }, seconds, seed) {
  if (length <= 0) return [];
  const out = [];
  const shift = (((seed * 0.618034) % 1) * gap + seconds * speed) % gap;
  for (let at = shift; at < length; at += gap) out.push(at / length);
  return out;
}
