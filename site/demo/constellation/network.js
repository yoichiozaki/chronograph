// The Constellation demo's network on the Chronograph engine: every event of the constellation is
// a commit, and a route table (an incremental shortest-path index) follows from version to
// version. Lines of versions, the clock, time travel and what-if branches live here; there is no
// DOM and no worker in this file, so that tests drive it in Node.js.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { APPEARS, CHANGES, DISAPPEARS, Cursor, STEP } from "./orbits.js";

const SECOND = 1_000_000; // µs of network time
/** A new history starts after this much network time, so that old ones can be dropped. */
export const STRETCH = 10 * SECOND;
/** In the mode "refresh" the route table is computed this often and used until the next time. */
export const REFRESH = 15 * SECOND;
/** Commits per request to the engine. */
const BATCH = 500;
/** A table from scratch is computed this many times in a row to measure how long one takes: the
 * clocks of some browsers tick once per millisecond. */
const REPEAT = 4;
/** The three ways to keep a route table: move it along with every change, compute it anew at
 * every change, or compute it every REFRESH. */
export const MODES = ["follow", "recompute", "refresh"];

const OPS = { [APPEARS]: "add_edge", [CHANGES]: "set_weight", [DISAPPEARS]: "remove_edge" };
const NOWHERE = 0xffff;

/** A step function of time: `values[i]` holds from `times[i]` on; `null` means unreachable. */
export class Curve {
  constructor() {
    this.times = [];
    this.values = [];
  }
  push(time, value) {
    if (this.values.length && this.values.at(-1) === value) return;
    this.times.push(time);
    this.values.push(value);
  }
  /** Forgets what is over before `time`. */
  trim(time) {
    let keep = 0;
    while (keep + 1 < this.times.length && this.times[keep + 1] <= time) keep++;
    // Dropping a few entries at a time would copy the arrays again and again.
    if (keep > 256 || (keep && keep * 2 > this.times.length)) {
      this.times.splice(0, keep);
      this.values.splice(0, keep);
    }
  }
  /** The value at `time`, `undefined` before the first entry. */
  at(time) {
    let [low, high] = [0, this.times.length];
    while (low < high) {
      const middle = (low + high) >> 1;
      if (this.times[middle] <= time) low = middle + 1;
      else high = middle;
    }
    return low ? this.values[low - 1] : undefined;
  }
  copy() {
    const out = new Curve();
    out.times = this.times.slice();
    out.values = this.values.slice();
    return out;
  }
}

/** The routes of a table that is not kept up to date: what became of them since it was computed. */
class OldTable {
  /** `field` is the table when it was computed: latency and next node towards the source. */
  constructor(network, field, time) {
    this.time = time;
    this.latency = new Float64Array(network.net.cities.length).fill(NaN);
    this.missing = new Int32Array(network.net.cities.length);
    /** The latencies of all links in use, and the cities that use a link or a satellite. */
    this.weights = new Map();
    this.users = new Map();
    this.passing = new Map();
    this.cut = 0;
    const { net } = network;
    for (let city = 0; city < net.cities.length; city++) {
      const start = net.satellites + city;
      if (start === network.source) continue;
      if (field.next[start] === NOWHERE) {
        this.missing[city] = 1;
        this.cut++;
        continue;
      }
      this.latency[city] = field.latency[start];
      for (let node = start; node !== network.source; node = field.next[node]) {
        const link = this.link(node, field.next[node]);
        this.weights.set(link, field.latency[node] - field.latency[field.next[node]]);
        add(this.users, link, city);
        if (node < net.satellites) add(this.passing, node, city);
      }
    }
  }
  link(a, b) {
    return a < b ? a * 0x10000 + b : b * 0x10000 + a;
  }
  /** Takes note of an event; returns the cities whose route it changed. */
  apply(event) {
    const link = this.link(event.a, event.b);
    const cities = this.users.get(link);
    if (cities === undefined) return [];
    if (event.kind === DISAPPEARS) return this.lose(cities);
    const change = event.latency - this.weights.get(link);
    this.weights.set(link, event.latency);
    for (const city of cities) {
      this.latency[city] += change;
      if (event.kind === APPEARS && --this.missing[city] === 0) this.cut--;
    }
    return cities;
  }
  /** A satellite is gone: so are the routes through it. */
  fail(satellite) {
    return this.lose(this.passing.get(satellite) ?? []);
  }
  lose(cities) {
    for (const city of cities) if (this.missing[city]++ === 0) this.cut++;
    return cities;
  }
}

function add(map, key, value) {
  const list = map.get(key);
  if (list === undefined) map.set(key, [value]);
  else list.push(value);
}

/** One line of versions: the network as the orbits make it, or a branch in which satellites are
 * lost. It holds the version at `time`, the route table there, and the last versions of the
 * finished stretches of its history, from which every version in between can be opened. */
class Line {
  constructor(network, { head, time, from, stretches = [], losses = [], curves }) {
    this.network = network;
    this.head = head;
    this.time = time;
    /** When the history of `head` starts. */
    this.from = from;
    this.stretches = stretches;
    /** When this line began, and how many versions it has made since. */
    this.begin = time;
    this.versions = 0;
    /** The satellites to lose, in the order of time; those until `begin` are gone already. */
    this.losses = losses;
    this.lost = new Uint8Array(network.net.satellites);
    this.lostCount = 0;
    this.nextLoss = 0;
    while (this.nextLoss < losses.length && losses[this.nextLoss].time <= time) this.forget(losses[this.nextLoss++].satellite);
    this.cursor = new Cursor(network.net, Math.floor(time / STEP));
    this.events = [];
    this.position = 0;
    this.table = null;
    this.old = null;
    this.resetOutage();
    this.curves = curves ?? network.targets.map(() => new Curve());
    this.build();
  }

  forget(satellite) {
    this.lost[satellite] = 1;
    this.lostCount++;
  }

  /** Computes the route table of the current version from scratch. */
  build() {
    const { network } = this;
    const table = network.compute(this.head);
    if (this.table !== null) network.cg.release([], [this.table]);
    this.table = table;
    this.countOutage(this.time);
    this.old = network.mode === "refresh" ? new OldTable(network, network.read(table), this.time) : null;
    this.note(this.time);
  }

  /** How long an old table has cut cities off: the sum over the cities, counted until `until`. */
  resetOutage() {
    this.outage = { since: this.time, until: this.time, sum: 0 };
  }
  countOutage(time) {
    this.outage.sum += (this.old?.cut ?? 0) * (time - this.outage.until);
    this.outage.until = time;
  }
  /** The share of the cities that was cut off, on average over the time. */
  get cutOff() {
    const { since, until, sum } = this.outage;
    return until > since ? sum / (until - since) / (this.network.net.cities.length - 1) : 0;
  }

  /** Records the current latency of the targets, or of those among `cities`. */
  note(time, cities = this.network.targets) {
    const { network, old } = this;
    network.targets.forEach((city, i) => {
      if (!cities.includes(city)) return;
      if (old === null) this.curves[i].push(time, network.latency(this.table, city));
      else this.curves[i].push(time, old.missing[city] ? null : old.latency[city]);
    });
  }

  /** The next event, orbital or a loss, not later than `until`. */
  take(until) {
    for (;;) {
      while (this.position === this.events.length) {
        if (this.cursor.time >= until) {
          const loss = this.losses[this.nextLoss];
          if (loss === undefined || loss.time > until) return null;
          this.nextLoss++;
          return { time: loss.time, satellite: loss.satellite };
        }
        [this.events, this.position] = [this.cursor.next(), 0];
      }
      const event = this.events[this.position];
      const loss = this.losses[this.nextLoss];
      if (loss !== undefined && loss.time <= Math.min(event.time, until)) {
        this.nextLoss++;
        return { time: loss.time, satellite: loss.satellite };
      }
      if (event.time > until) return null;
      this.position++;
      // The version that the line began with holds what happened before, and lost satellites
      // have no links.
      if (event.time > this.begin && !this.lost[event.a] && !this.lost[event.b]) return event;
    }
  }

  /** Moves on to `until`, one version per event. */
  run(until) {
    const { network } = this;
    while (this.time < until) {
      let stop = Math.min(until, this.from + STRETCH);
      if (network.mode === "refresh") stop = Math.min(stop, this.old.time + REFRESH);
      const events = [];
      const size = network.mode === "recompute" ? 1 : BATCH;
      for (let event; events.length < size && (event = this.take(stop)) !== null; ) {
        if (event.satellite !== undefined) this.forget(event.satellite);
        events.push(event);
      }
      if (events.length) this.commit(events);
      if (events.length < size) this.time = stop;
      if (network.mode === "refresh" && this.time === this.old.time + REFRESH) this.build();
      if (this.time === this.from + STRETCH) this.cut();
    }
  }

  commit(events) {
    const { network } = this;
    const { cg, net } = network;
    const commits = events.map((event) => ({
      edits: [
        event.satellite !== undefined
          ? { op: "remove_node", id: net.ids[event.satellite] }
          : event.kind === DISAPPEARS
            ? { op: OPS[event.kind], u: net.ids[event.a], v: net.ids[event.b] }
            : { op: OPS[event.kind], u: net.ids[event.a], v: net.ids[event.b], weight: event.latency },
      ],
      timestamp: event.time,
    }));
    const follow = network.mode === "follow";
    const start = network.now();
    const reply = cg.call("advance", {
      parent: this.head,
      commits,
      indexes: follow ? [this.table] : [],
      watch: follow ? network.targets.map((city) => net.cities[city][0]) : [],
      digest: false,
    });
    let table = this.table;
    if (follow) table = reply.indexes[0].index;
    else if (network.mode === "recompute") table = network.compute(reply.snapshot);
    cg.release([this.head], table === this.table ? [] : [this.table]);
    network.spent(network.now() - start, events.length);
    [this.head, this.table, this.time] = [reply.snapshot, table, events.at(-1).time];
    this.versions += events.length;
    network.seen(this, events);
    if (follow) {
      for (const [commit, name, latency] of reply.indexes[0].watched) {
        this.curves[network.targetNamed.get(name)].push(events[commit].time, latency);
      }
    } else if (network.mode === "recompute") {
      this.note(this.time);
    } else {
      // What the events do to the routes of a table that nobody updates.
      for (const event of events) {
        this.countOutage(event.time);
        this.note(event.time, event.satellite !== undefined ? this.old.fail(event.satellite) : this.old.apply(event));
      }
    }
  }

  /** Starts a new history; the finished one can be opened through its last version. */
  cut() {
    const { cg } = this.network;
    const { snapshot } = cg.call("without_history", { snapshot: this.head, digest: false });
    if (this.old === null) {
      const { index } = cg.call("index_at", { index: this.table, snapshot });
      cg.release([], [this.table]);
      this.table = index;
    }
    this.stretches.push({ snapshot: this.head, from: this.from, to: this.time });
    [this.head, this.from] = [snapshot, this.time];
    const oldest = this.time - this.network.window;
    while (this.stretches.length && this.stretches[0].to <= oldest) cg.release([this.stretches.shift().snapshot]);
    for (const curve of this.curves) curve.trim(oldest);
  }

  /** The earliest time that can still be opened. */
  get oldest() {
    return Math.max(this.stretches[0]?.from ?? this.from, this.time - this.network.window);
  }

  /** The version at `time`, as a new handle. */
  open(time) {
    const { cg } = this.network;
    const stretch = time >= this.from ? { snapshot: this.head } : this.stretches.find((s) => time < s.to);
    return cg.call("as_of", { snapshot: stretch.snapshot, time: Math.min(time, this.time), digest: false }).snapshot;
  }

  /** A line of its own from the version at `time` on. */
  fork(time, losses) {
    const { cg } = this.network;
    const head = this.open(time);
    const stretches = this.stretches.filter((s) => s.to <= time);
    const start = this.stretches.find((s) => time < s.to)?.from ?? this.from;
    return new Line(this.network, {
      head,
      time,
      from: start,
      stretches: stretches.map((s) => ({ ...s, snapshot: cg.call("as_of", { snapshot: s.snapshot, time: s.to, digest: false }).snapshot })),
      losses: [...this.losses.filter((l) => l.time <= time), ...losses],
      curves: this.curves.map((curve) => {
        const out = curve.copy();
        while (out.times.length && out.times.at(-1) > time) out.times.pop(), out.values.pop();
        return out;
      }),
    });
  }

  close() {
    this.network.cg.release([this.head, ...this.stretches.map((s) => s.snapshot)], [this.table]);
  }
}

export class Network {
  /** `targets` are the cities (by number) whose latency from the source is recorded. */
  constructor(cg, net, { source = 0, targets = [1, 2, 3], window = 300 * SECOND, mode = "follow", now = () => performance.now() } = {}) {
    this.cg = cg;
    this.net = net;
    this.now = now;
    this.window = window;
    this.mode = mode;
    this.numbers = new Map(net.ids.map((id, i) => [id, i]));
    /** The network time shown, and whether and how fast it moves (network time per real time). */
    this.clock = 0;
    this.playing = false;
    this.speed = 30;
    this.achieved = 0;
    this.lines = [];
    this.shown = 0;
    /** The version that was opened to show a moment of the past, with its route table. */
    this.view = null;
    this.targetCities = targets;
    this.setSource(source);
    /** Links that appeared or disappeared on the line on display since the caller last emptied
     * the list, as `a, b, kind` in a row. */
    this.flashes = [];
    /** Events per second of network time on the main line: [links appearing or disappearing, all]. */
    this.activity = new Map();
    this.versions = 0;
    this.stats = { perVersion: 0, fromScratch: 0, checks: 0, wrong: 0 };
    this.fresh = [];
    const edits = net.ids.map((id) => ({ op: "add_node", id }));
    for (const [a, b, latency] of net.links(0)) edits.push({ op: "add_edge", u: net.ids[a], v: net.ids[b], weight: latency });
    const { snapshot } = cg.call("create", { directed: false, edits, message: "launch", timestamp: 0, digest: false });
    this.lines = [new Line(this, { head: snapshot, time: 0, from: 0 })];
  }

  get main() {
    return this.lines[0];
  }
  get branch() {
    return this.lines[1] ?? null;
  }
  /** The line on display. */
  get line() {
    return this.lines[this.shown];
  }
  /** Whether the display shows the newest version of its line. */
  get live() {
    return this.clock >= this.line.time;
  }
  /** Versions of the network as it is that can be opened. */
  get kept() {
    let sum = 0;
    for (const [second, [, events]] of this.activity) if ((second + 1) * SECOND > this.main.oldest) sum += events;
    return sum;
  }

  /** The city that the routes start from: new tables, and latencies recorded anew. */
  setSource(source) {
    this.sourceCity = source;
    this.source = this.net.satellites + source;
    this.targets = [];
    this.setTargets(this.targetCities);
    for (const line of this.lines) {
      line.curves = this.targets.map(() => new Curve());
      line.build();
      line.resetOutage();
    }
    this.look();
  }

  /** The cities whose latency is recorded, from now on for new ones. */
  setTargets(cities) {
    const before = this.targets;
    this.targetCities = cities;
    this.targets = cities.filter((city) => city !== this.sourceCity);
    this.targetNamed = new Map(this.targets.map((city, i) => [this.net.cities[city][0], i]));
    for (const line of this.lines) {
      const known = new Map(before.map((city, i) => [city, line.curves[i]]));
      line.curves = this.targets.map((city) => known.get(city) ?? new Curve());
      if (line.table !== null) line.note(line.time);
    }
  }

  setMode(mode) {
    this.mode = mode;
    this.stats.perVersion = 0;
    for (const line of this.lines) {
      line.build();
      line.resetOutage();
    }
    this.look();
  }

  /** A new route table for a version. */
  compute(snapshot) {
    return this.cg.call("index", {
      snapshot,
      kind: "shortest_paths",
      source: this.net.ids[this.source],
      policy: "dynamic",
    }).index;
  }

  /** The same, and takes note of how long it takes. */
  measure(snapshot) {
    const start = this.now();
    let index = this.compute(snapshot);
    for (let i = 1; i < REPEAT; i++) {
      this.cg.release([], [index]);
      index = this.compute(snapshot);
    }
    this.fresh.push((this.now() - start) / REPEAT);
    if (this.fresh.length > 15) this.fresh.shift();
    // The average without the slowest third: interruptions must not make the engine look better
    // than it is.
    const usual = [...this.fresh].sort((a, b) => a - b).slice(0, Math.ceil((2 * this.fresh.length) / 3));
    this.stats.fromScratch = (1000 * usual.reduce((sum, ms) => sum + ms, 0)) / usual.length;
    return index;
  }

  /** Takes note of the time that `count` versions took (ms). */
  spent(ms, count) {
    const each = (1000 * ms) / count;
    // An average over about the last ten thousand versions, whatever the size of a request.
    const weight = this.stats.perVersion === 0 ? 1 : 1 - Math.exp(-count / (this.mode === "recompute" ? 50 : 10_000));
    this.stats.perVersion += (each - this.stats.perVersion) * weight;
    this.versions += count;
  }

  seen(line, events) {
    const main = line === this.main;
    for (const event of events) {
      if (event.kind === CHANGES) {
        if (main) this.count(event.time, 0);
        continue;
      }
      if (main && event.satellite === undefined) this.count(event.time, 1);
      if (line === this.line && this.flashes.length < 1500) {
        if (event.satellite !== undefined) this.flashes.push(event.satellite, event.satellite, DISAPPEARS);
        else this.flashes.push(event.a, event.b, event.kind);
      }
    }
  }

  count(time, links) {
    const second = Math.floor(time / SECOND);
    let entry = this.activity.get(second);
    if (entry === undefined) {
      this.activity.set(second, (entry = [0, 0]));
      this.activity.delete(second - this.window / SECOND - STRETCH / SECOND);
    }
    entry[0] += links;
    entry[1]++;
  }

  /** The whole table: the latency of every node and its next node towards the source. */
  read(index) {
    const { distances, tree } = this.cg.call("index_read", { index });
    const latency = new Float32Array(this.net.nodes).fill(NaN);
    const next = new Uint16Array(this.net.nodes).fill(NOWHERE);
    for (const [id, distance] of distances) latency[this.numbers.get(id)] = distance;
    for (const [id, parent] of tree) next[this.numbers.get(id)] = this.numbers.get(parent);
    return { latency, next };
  }

  latency(index, city) {
    return this.cg.call("index_read", { index, node: this.net.cities[city][0] }).distance;
  }

  /** Advances the clock by `elapsed` real milliseconds, working for about `budget` at most. The
   * clock does not run ahead of the network: when the machine cannot keep up, it goes slower. A
   * line that is already further, because the clock was turned back, waits. */
  tick(elapsed, budget) {
    if (!this.playing || elapsed <= 0) return;
    const start = this.clock;
    const target = Math.round(start + elapsed * 1000 * this.speed);
    const deadline = this.now() + budget;
    const slice = this.mode === "recompute" ? STEP / 50 : STEP;
    do {
      this.clock = Math.min(target, this.clock + slice);
      for (const line of this.lines) line.run(this.clock);
    } while (this.clock < target && this.now() < deadline);
    this.look();
    const pace = (this.clock - start) / (elapsed * 1000);
    this.achieved += (pace - this.achieved) * Math.min(1, elapsed / 500);
  }

  /** Turns the clock to another moment: any that the line on display still keeps. */
  seek(time) {
    this.clock = Math.round(Math.max(this.line.oldest, Math.min(this.line.time, time)));
    this.look();
  }

  /** Shows line `i`: 0 the network as it is, 1 the branch. */
  show(i) {
    if (this.lines[i] === undefined) return;
    this.shown = i;
    this.seek(this.clock);
  }

  /** Loses satellites, `[{ after, satellite }]` in the order of the time that passes until then
   * (µs from the moment on display): a branch from the version on display, which replaces an
   * earlier branch. */
  lose(losses) {
    const { line } = this;
    const gone = new Set(line.losses.filter((l) => l.time <= this.clock).map((l) => l.satellite));
    const branch = line.fork(
      this.clock,
      losses.filter((l) => !gone.has(l.satellite)).map(({ after, satellite }) => ({ time: this.clock + Math.max(1, after), satellite })),
    );
    if (this.lines.length > 1) this.lines.pop().close();
    this.lines.push(branch);
    this.shown = 1;
    this.look();
  }

  /** Back to the network as it is, without the branch. */
  discard() {
    this.shown = 0;
    if (this.lines.length > 1) this.lines.pop().close();
    this.look();
  }

  /** Closes the older version that was opened for the display. */
  look() {
    if (this.view === null) return;
    this.cg.release([this.view.snapshot], [this.view.index]);
    this.view = null;
  }

  /** The route table on display: that of the line, or that of an older version, opened now. */
  table() {
    if (this.live) return this.line.table;
    if (this.view === null) {
      const start = this.now();
      const snapshot = this.line.open(this.clock);
      const opened = this.now() - start;
      this.view = { snapshot, index: this.compute(snapshot), opened };
    }
    return this.view.index;
  }

  /** The routes on display, one per target: `{ city, latency, path, cut }`. */
  routes() {
    const { line } = this;
    const index = this.table();
    return this.targets.map((city) => {
      const { distance, path } = this.cg.call("index_read", { index, node: this.net.cities[city][0] });
      const route = { city, latency: distance, path: path?.map((id) => this.numbers.get(id)) ?? [], cut: false };
      if (this.live && line.old !== null) {
        route.cut = line.old.missing[city] > 0;
        route.latency = route.cut ? null : line.old.latency[city];
      }
      return route;
    });
  }

  /** Compares the table of every line with one computed from scratch: the number of nodes whose
   * latency differs, which must be 0. */
  check() {
    let wrong = 0;
    if (this.mode === "refresh") return wrong;
    for (const line of this.lines) {
      const index = line === this.main ? this.measure(line.head) : this.compute(line.head);
      wrong += this.cg.call("paths_changes", { index, other: line.table }).length;
      this.cg.release([], [index]);
      this.stats.checks++;
    }
    this.stats.wrong += wrong;
    return wrong;
  }

  /** What the losses of the branch mean for the cities, when both lines are at the same moment. */
  compare() {
    if (this.branch === null || this.branch.time !== this.main.time || this.mode === "refresh") return null;
    const changes = this.cg.call("paths_changes", { index: this.main.table, other: this.branch.table });
    const out = { longer: 0, cut: 0, extra: 0 };
    for (const [id, before, after] of changes) {
      if (this.numbers.get(id) < this.net.satellites) continue;
      if (after === null) out.cut++;
      else if (after > before) {
        out.longer++;
        out.extra += after - before;
      }
    }
    if (out.longer) out.extra /= out.longer;
    return out;
  }

  close() {
    this.look();
    for (const line of this.lines) line.close();
    this.lines = [];
  }
}
