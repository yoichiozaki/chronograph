// The Constellation demo's network on the Chronograph engine: every event of the constellation is
// a commit, and a route table (an incremental shortest-path index) follows from version to
// version. Lines of versions, the clock, time travel and what-if branches live here; there is no
// DOM and no worker in this file, so that tests drive it in Node.js.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { Curve, FAILS, Log } from "./history.js";
import { APPEARS, CHANGES, DISAPPEARS, Cursor, STEP } from "./orbits.js";

const SECOND = 1_000_000; // µs of network time
/** In the mode "refresh" the route table is computed this often and used until the next time. */
export const REFRESH = 15 * SECOND;
/** A new history starts after this much network time, so that old ones can be dropped. Tables are
 * computed where one ends: that version is at hand. */
export const STRETCH = REFRESH / 2;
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

/** A route table that is not kept up to date: the routes stay what they were when it was computed,
 * while their links change their latency, disappear and return. */
class OldTable {
  /** `latency` and `next` are the table when it was computed: by node, how far it is from the source
   * and its next node on the way there. */
  constructor(net, source, { latency, next }) {
    [this.net, this.source, this.next] = [net, source, next];
    /** By node: the latency of the link to the next one, the last one if the link is gone. */
    this.links = latency.map((far, node) => (next[node] === NOWHERE ? NaN : far - latency[next[node]]));
    this.gone = new Uint8Array(net.nodes);
    /** By node: the cities whose route leads through it. */
    this.users = new Array(net.nodes).fill(null);
    /** By city: how far it is from the source, and how many links of its route are missing. */
    this.latency = new Float64Array(net.cities.length).fill(NaN);
    this.missing = new Int32Array(net.cities.length);
    /** How many cities are cut off. */
    this.cut = 0;
    net.cities.forEach((_, city) => {
      const start = net.satellites + city;
      if (start === source) return;
      this.latency[city] = latency[start];
      if (next[start] === NOWHERE) this.lose([city]);
      else for (let node = start; node !== source; node = next[node]) (this.users[node] ??= []).push(city);
    });
  }
  lose(cities) {
    for (const city of cities) if (this.missing[city]++ === 0) this.cut++;
  }

  /** Takes note of a change; returns the cities whose route it concerns. */
  apply({ kind, a, b, latency }) {
    // A satellite that is lost takes along its own link on the way, and with it all routes through it.
    const node = kind === FAILS || this.next[a] === b ? a : this.next[b] === a ? b : NOWHERE;
    if (node === NOWHERE) return [];
    const cities = this.users[node] ?? [];
    if (kind === DISAPPEARS || kind === FAILS) {
      this.gone[node] = 1;
      this.lose(cities);
      return cities;
    }
    const change = latency - this.links[node];
    this.links[node] = latency;
    this.gone[node] = 0;
    for (const city of cities) {
      this.latency[city] += change;
      if (kind === APPEARS && --this.missing[city] === 0) this.cut--;
    }
    return cities;
  }

  /** How far a city is from the source, `null` if a link of its route is missing. */
  reach(city) {
    return this.missing[city] ? null : this.latency[city];
  }

  /** The route to a city, as in `Network.routes`. */
  route(city) {
    const way = [];
    for (let node = this.net.satellites + city; node !== NOWHERE; node = this.next[node]) way.push(node);
    way.reverse();
    const whole = this.missing[city] === 0;
    return { city, latency: this.reach(city), path: whole ? way : [], broken: whole || way.length === 1 ? null : way };
  }

  /** The whole table as it is worth now: a node is unreachable if a link on its way is gone. */
  field() {
    const { net, source, next, links, gone } = this;
    const latency = new Float32Array(net.nodes).fill(NaN);
    const known = new Uint8Array(net.nodes);
    [latency[source], known[source]] = [0, 1];
    const way = [];
    for (let start = 0; start < net.nodes; start++) {
      let node = start;
      for (; node !== NOWHERE && !known[node]; node = next[node]) way.push(node);
      let far = node === NOWHERE ? NaN : latency[node];
      while (way.length) {
        node = way.pop();
        far = gone[node] ? NaN : far + links[node];
        [latency[node], known[node]] = [far, 1];
      }
    }
    return { latency, next: next.slice() };
  }
}

/** One line of versions: the network as the orbits make it, or a branch in which satellites are
 * lost. It holds the version at `time`, the route table there, and the last versions of the
 * finished stretches of its history, from which every version in between can be opened: the log of
 * a stretch says which change made which version, and when. */
class Line {
  constructor(network, { head, time, whole = true, log = new Log(time, 0), stretches = [], floor = 0, losses = [], known = 0, common = Infinity, curves, tables }) {
    this.network = network;
    this.head = head;
    this.time = time;
    /** Whether all changes of the microsecond `time` are made: not so where a branch begins between
     * them. */
    this.whole = whole;
    /** The changes since the history of `head` starts, and the finished stretches before:
     * `{ snapshot, to, log }`, the oldest first. */
    this.log = log;
    this.stretches = stretches;
    /** Versions before this one cannot be opened. */
    this.floor = floor;
    /** When this line began, and with which version. That one may lie between the changes of one
     * microsecond: `known` of them, not counting losses, are in it. */
    this.begin = time;
    this.beginning = log.last;
    this.known = known;
    /** Versions up to this one are also those of the network as it is. */
    this.common = common;
    /** The satellites to lose, in the order of time; those until `begin` are gone already. */
    this.losses = losses;
    this.lost = new Uint8Array(network.net.satellites);
    this.lostCount = 0;
    this.nextLoss = 0;
    while (this.nextLoss < losses.length && losses[this.nextLoss].time <= time) this.forget(losses[this.nextLoss++].satellite);
    // The events of a step come after its start, up to and with the start of the next one.
    this.cursor = new Cursor(network.net, Math.max(0, Math.ceil(time / STEP) - 1));
    this.events = [];
    this.position = 0;
    this.table = null;
    /** The latency of the targets at every version. */
    this.curves = curves ?? network.targets.map(() => new Curve());
    this.build();
    /** In the mode "refresh": the tables of the versions that are kept, `{ due, version, field }`, and
     * what they were worth until the next one: the latency of the targets and the number of cities
     * that were cut off, at every version. `now` is the table in use at `head`, as it is worth there,
     * and `next` the one that comes into use with the next change, or `null`. */
    this.aged = null;
    this.age(tables);
  }

  forget(satellite) {
    this.lost[satellite] = 1;
    this.lostCount++;
  }

  /** The number of the newest version, and how many versions this line has made. */
  get last() {
    return this.log.last;
  }
  get versions() {
    return this.last - this.beginning;
  }

  /** Computes the route table of the current version from scratch. */
  build() {
    const { network } = this;
    const table = network.compute(this.head);
    if (this.table !== null) network.cg.release([], [this.table]);
    this.table = table;
    this.note();
  }

  /** Records the current latency of the targets. */
  note() {
    const { network } = this;
    network.targets.forEach((city, i) => this.curves[i].push(this.time, network.latency(this.table, city)));
  }

  /** In the mode "refresh", works out from the log what tables were worth that are due at every multiple
   * of REFRESH and used until the next. It is the same whether one watched it or goes back to it.
   * `tables` are known already. */
  age(tables = []) {
    const { network } = this;
    if (network.mode !== "refresh") {
      this.aged = null;
      return;
    }
    this.aged = { tables: [], now: null, next: null, curves: network.targets.map(() => new Curve()), cuts: new Curve() };
    const until = this.whole ? this.time : this.time - 1;
    for (let due = this.start; due <= until; due += REFRESH) {
      const version = this.versionAt(due);
      const { field } = tables.find((t) => t.due === due && t.version === version) ?? { field: this.field(version) };
      this.refresh({ due, version, field });
      this.changes(version, this.versionAt(Math.min(this.time, due + REFRESH)), (change) => this.outdate(change));
    }
  }
  /** The table of a version, computed from scratch: in one that followed the changes, another of two
   * equally fast routes may have stayed. */
  field(version) {
    const { network } = this;
    const snapshot = version === this.last ? this.head : this.open(version);
    const index = network.compute(snapshot);
    const field = network.read(index);
    network.cg.release(snapshot === this.head ? [] : [snapshot], [index]);
    return field;
  }
  /** A table is due. The current version keeps the one that it has, whatever the clock says: a version
   * has one table. The new one comes into use with the next change, or at once if the current version was
   * made in the very microsecond in which the table is due. */
  refresh(table) {
    const { aged } = this;
    aged.tables.push(table);
    aged.next = table;
    if (aged.now === null || this.timeOf(table.version) === table.due) {
      this.renew();
      this.record(table.due);
    }
  }
  /** Goes over to the table that waits. */
  renew() {
    const { network, aged } = this;
    aged.now = new OldTable(network.net, network.source, aged.next.field);
    aged.next = null;
  }
  /** What a change does to the routes of the table in use. */
  outdate(change) {
    const { aged } = this;
    const renewed = aged.next !== null;
    if (renewed) this.renew();
    const cities = aged.now.apply(change);
    if (renewed) this.record(change.time);
    else if (cities.length) this.record(change.time, cities);
  }
  /** Notes what the table is worth now for those cities, of the targets, that a change concerns. */
  record(time, cities = this.network.targets) {
    const { now, curves, cuts } = this.aged;
    this.network.targets.forEach((city, i) => cities.includes(city) && curves[i].push(time, now.reach(city)));
    cuts.push(time, now.cut);
  }
  /** When the table was due that is in use at a version. */
  due(version) {
    const time = this.timeOf(version);
    const due = REFRESH * Math.floor(time / REFRESH);
    return due === time && !this.final(version) ? due - REFRESH : due;
  }
  /** The old table in use at a version, as it was worth there. */
  oldTable(version) {
    const { tables, now } = this.aged;
    if (version === this.last) return now;
    const due = this.due(version);
    const table = tables.find((t) => t.due === due);
    const old = new OldTable(this.network.net, this.network.source, table.field);
    this.changes(table.version, version, (change) => old.apply(change));
    return old;
  }

  /** The next event, orbital or a loss, not later than `until`. */
  take(until) {
    for (;;) {
      while (this.position === this.events.length) {
        if (this.cursor.time >= until) {
          const loss = this.losses[this.nextLoss];
          return loss === undefined || loss.time > until ? null : this.fail();
        }
        [this.events, this.position] = [this.cursor.next(), 0];
      }
      const event = this.events[this.position];
      const loss = this.losses[this.nextLoss];
      if (loss !== undefined && loss.time <= Math.min(event.time, until)) return this.fail();
      if (event.time > until) return null;
      this.position++;
      // The version that the line began with holds what happened before, and lost satellites
      // have no links.
      if (event.time < this.begin || this.lost[event.a] || this.lost[event.b]) continue;
      if (event.time > this.begin || this.known-- <= 0) return event;
    }
  }
  /** The next loss as an event. In a microsecond, losses come before what happens to links. */
  fail() {
    const { time, satellite } = this.losses[this.nextLoss++];
    this.forget(satellite);
    return { time, kind: FAILS, a: satellite, b: satellite, latency: 0 };
  }

  /** Moves on to `until`, one version per event. */
  run(until) {
    const { network } = this;
    while (this.time < until) {
      const end = this.log.from + STRETCH;
      let stop = Math.min(until, end);
      const refresh = this.aged === null ? Infinity : this.aged.tables.at(-1).due + REFRESH;
      stop = Math.min(stop, refresh);
      const size = network.mode === "recompute" ? 1 : BATCH;
      let events;
      do {
        events = [];
        for (let event; events.length < size && (event = this.take(stop)) !== null; ) events.push(event);
        if (events.length) this.commit(events);
      } while (events.length === size);
      [this.time, this.whole] = [stop, true];
      if (stop === refresh) this.refresh({ due: stop, version: this.last, field: this.field(this.last) });
      if (stop === end) this.cut();
    }
  }

  commit(events) {
    const { network } = this;
    const { cg, net } = network;
    const commits = events.map((event) => ({
      edits: [
        event.kind === FAILS
          ? { op: "remove_node", id: net.ids[event.a] }
          : event.kind === DISAPPEARS
            ? { op: OPS[event.kind], u: net.ids[event.a], v: net.ids[event.b] }
            : { op: OPS[event.kind], u: net.ids[event.a], v: net.ids[event.b], weight: event.latency },
      ],
      timestamp: event.time,
    }));
    // While old tables are on display, the exact one goes on following underneath.
    const follow = network.mode !== "recompute";
    const start = network.now();
    const reply = cg.call("advance", {
      parent: this.head,
      commits,
      indexes: follow ? [this.table] : [],
      watch: follow ? network.targets.map((city) => net.cities[city][0]) : [],
      digest: false,
    });
    const table = follow ? reply.indexes[0].index : network.compute(reply.snapshot);
    cg.release([this.head], [this.table]);
    network.spent(network.now() - start, events.length);
    [this.head, this.table, this.time] = [reply.snapshot, table, events.at(-1).time];
    for (const event of events) this.log.push(event);
    network.seen(this, events);
    if (follow) {
      for (const [commit, name, latency] of reply.indexes[0].watched) {
        this.curves[network.targetNamed.get(name)].push(events[commit].time, latency);
      }
    } else {
      this.note();
    }
    if (this.aged !== null) for (const event of events) this.outdate(event);
  }

  /** Starts a new history; the finished one can be opened through its last version. */
  cut() {
    const { cg } = this.network;
    const { snapshot } = cg.call("without_history", { snapshot: this.head, digest: false });
    const { index } = cg.call("index_at", { index: this.table, snapshot });
    cg.release([], [this.table]);
    this.table = index;
    this.log.resize(this.log.length);
    this.stretches.push({ snapshot: this.head, to: this.time, log: this.log });
    [this.head, this.log] = [snapshot, new Log(this.time, this.last)];
    while (this.stretches[0].to < this.start) cg.release([this.stretches.shift().snapshot]);
    for (const curve of this.curves) curve.trim(this.oldest);
    if (this.aged === null) return;
    const { tables, curves, cuts } = this.aged;
    while (tables[0].due < this.start) tables.shift();
    for (const curve of [...curves, cuts]) curve.trim(this.oldest);
  }

  /** The number of the oldest version that can be opened, the first one that was made in the window, or
   * the last one if none was. */
  get first() {
    const since = this.time - this.network.window;
    return since < 0 ? this.floor : Math.max(this.floor, Math.min(this.last, this.versionAt(since) + 1));
  }
  /** When that one was made: the earliest time that can be opened. */
  get oldest() {
    return this.timeOf(this.first);
  }
  /** When the table was due that the mode "refresh" uses there. What was made before is not needed. */
  get start() {
    return this.due(this.first);
  }

  /** The number of the version at `time`: the last one of its microsecond. */
  versionAt(time) {
    return (this.stretches.find((s) => time < s.to) ?? this).log.versionAt(time);
  }
  /** The stretch in which a version was made, or that starts with it if none is older. */
  stretch(version) {
    return this.stretches.find((s) => version <= s.log.last) ?? { snapshot: this.head, log: this.log };
  }
  /** When a version was made. */
  timeOf(version) {
    return this.stretch(version).log.timeOf(version);
  }
  /** Whether a version is the last one of its microsecond, which no change follows there. */
  final(version) {
    return version === this.last ? this.whole : version === this.versionAt(this.timeOf(version));
  }
  /** Calls `visit` with the changes that lead from one version to another. */
  changes(from, to, visit) {
    for (const { log } of [...this.stretches, this]) {
      const end = Math.min(to, log.last);
      for (let version = Math.max(from, log.first) + 1; version <= end; version++) visit(log.change(version));
    }
  }

  /** A version by its number, as a new handle. */
  open(version, { snapshot, log } = this.stretch(version)) {
    const { cg } = this.network;
    const time = log.timeOf(version);
    let opened = cg.call("as_of", { snapshot, timestamp: time, digest: false }).snapshot;
    // This is the last version of the microsecond; those before it are one change apart.
    for (let more = log.versionAt(time) - version; more > 0; more--) {
      const { snapshot: before } = cg.call("parent", { snapshot: opened, digest: false });
      cg.release([opened]);
      opened = before;
    }
    return opened;
  }

  /** How many satellites are lost in a version. */
  failed(version) {
    const time = this.timeOf(version);
    const before = this.losses.filter((l) => l.time < time).length;
    const now = this.losses.filter((l) => l.time === time).length;
    return before + Math.min(now, version - this.versionAt(time - 1));
  }

  /** A line of its own from a version on, in which satellites are lost: `[{ after, satellite }]`, in the
   * order of the time that passes until then (µs since the version was made). */
  fork(version, losses) {
    const { cg } = this.network;
    const time = this.timeOf(version);
    const failed = this.failed(version);
    const inside = this.stretches.findIndex((s) => time < s.to || (time === s.to && version < s.log.last));
    const older = inside < 0 ? this.stretches : this.stretches.slice(0, inside);
    const stretch = this.stretches[inside] ?? { snapshot: this.head, log: this.log };
    return new Line(this.network, {
      head: this.open(version, stretch),
      time,
      whole: this.final(version),
      log: stretch.log.until(version),
      stretches: older.map((s) => ({ ...s, snapshot: cg.call("as_of", { snapshot: s.snapshot, timestamp: s.to, digest: false }).snapshot })),
      floor: this.first,
      losses: [...this.losses.slice(0, failed), ...losses.map(({ after, satellite }) => ({ time: time + Math.max(1, after), satellite }))],
      known: version - this.versionAt(time - 1) - this.losses.slice(0, failed).filter((l) => l.time === time).length,
      common: Math.min(version, this.common),
      curves: this.curves.map((curve) => curve.before(time)),
      tables: this.aged?.tables.filter((t) => t.version <= version),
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
    /** The number of the version on display if it was chosen by its number: the clock alone stands
     * for the last version of its microsecond. */
    this.chosen = null;
    /** The version that was opened to show a moment of the past, with its route table, and the table of
     * the newest version at rest. */
    this.view = null;
    this.still = null;
    /** The cities whose latency is recorded: `targetCities` without the source. */
    this.targetCities = targets;
    this.targets = [];
    /** The one that the timeline shows. */
    this.target = undefined;
    this.setSource(source);
    /** Links that appeared or disappeared on the line on display since the caller last emptied
     * the list, as `a, b, kind` in a row. */
    this.flashes = [];
    /** Links that appear or disappear per second of network time on the main line. */
    this.activity = new Map();
    /** How many versions have been made on all lines, the launch included. */
    this.versions = 1;
    this.stats = { perVersion: 0, fromScratch: 0, checks: 0, wrong: 0 };
    this.fresh = [];
    const edits = net.ids.map((id) => ({ op: "add_node", id }));
    for (const [a, b, latency] of net.links(0)) edits.push({ op: "add_edge", u: net.ids[a], v: net.ids[b], weight: latency });
    const { snapshot } = cg.call("create", { directed: false, edits, message: "launch", timestamp: 0, digest: false });
    this.lines = [new Line(this, { head: snapshot, time: 0 })];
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
  /** The number of the version on display, and whether it is the newest of its line. */
  get version() {
    return this.chosen ?? this.line.versionAt(this.clock);
  }
  get live() {
    return this.version === this.line.last;
  }
  /** How many versions of the line on display can be opened: those with the numbers from its `first` to its
   * `last`. The launch is one of them, as version 0. */
  get kept() {
    const { first, last } = this.line;
    return last - first + 1;
  }

  /** The city that the routes start from: new tables, and latencies recorded anew. */
  setSource(source) {
    this.sourceCity = source;
    this.source = this.net.satellites + source;
    for (const line of this.lines) line.aged = null;
    this.setTargets(this.targetCities);
    for (const line of this.lines) {
      line.curves = this.targets.map(() => new Curve());
      line.build();
    }
    this.look();
  }

  /** The cities whose latency is recorded, from now on for new ones. The target stays if it is one of
   * them; otherwise the next one in the list, or the last, takes its place. */
  setTargets(cities) {
    const before = this.targets;
    this.targetCities = cities;
    this.targets = cities.filter((city) => city !== this.sourceCity);
    if (!this.targets.includes(this.target)) {
      const place = cities.indexOf(this.target);
      this.target = this.targets.find((city) => cities.indexOf(city) > place) ?? this.targets.at(-1);
    }
    this.targetNamed = new Map(this.targets.map((city, i) => [this.net.cities[city][0], i]));
    for (const line of this.lines) {
      const known = new Map(before.map((city, i) => [city, line.curves[i]]));
      line.curves = this.targets.map((city) => known.get(city) ?? new Curve());
      if (line.table !== null) line.note();
    }
    this.age();
  }

  /** Chooses the target. A city that is not recorded takes the last place in the list; the source has
   * no way to itself and is no target. */
  setTarget(city) {
    if (city === this.sourceCity) return;
    if (!this.targets.includes(city)) this.setTargets([...this.targetCities.slice(0, -1), city]);
    this.target = city;
  }

  setMode(mode) {
    this.mode = mode;
    this.stats.perVersion = 0;
    this.age();
    this.look();
  }

  /** Works out the old tables of the mode "refresh" for every line; those that are known stay. */
  age() {
    for (const line of this.lines) {
      const shared = line === this.main ? [] : (this.main.aged?.tables ?? []).filter((t) => t.version <= line.common);
      line.age([...(line.aged?.tables ?? []), ...shared]);
    }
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
    for (const { time, kind, a, b } of events) {
      if (kind === CHANGES) continue;
      if (line === this.main) this.count(time);
      if (line === this.line && this.flashes.length < 1500) this.flashes.push(a, b, kind === FAILS ? DISAPPEARS : kind);
    }
  }

  count(time) {
    const second = Math.floor(time / SECOND);
    if (!this.activity.has(second)) this.activity.delete(second - Math.ceil((this.window + STRETCH) / SECOND));
    this.activity.set(second, (this.activity.get(second) ?? 0) + 1);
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
    this.chosen = null;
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
    this.chosen = null;
    this.clock = Math.round(Math.max(this.line.oldest, Math.min(this.line.time, time)));
    this.look();
  }

  /** Shows a version by its number and returns whether there is one, among those that the line on
   * display still keeps. If not, nothing changes. If it is on display already, it is chosen now, and the clock
   * stays. */
  open(version) {
    const { line } = this;
    if (!Number.isInteger(version) || version < line.first || version > line.last) return false;
    if (version !== this.version) {
      this.clock = line.timeOf(version);
      this.look();
    }
    this.chosen = version;
    return true;
  }

  /** Shows the version `by` numbers further, or the first or last one of the line. */
  step(by) {
    const { line, version } = this;
    this.open(Math.max(line.first, Math.min(line.last, version + by)));
  }

  /** Shows line `i`: 0 the network as it is, 1 the branch. A version that was chosen by its number stays if
   * the other line has it as well; otherwise the clock tells which one of that line it is. */
  show(i) {
    if (this.lines[i] === undefined || i === this.shown) return;
    const { chosen } = this;
    this.turn(i);
    if (chosen !== null && chosen <= this.branch.common) this.open(chosen);
  }
  turn(i) {
    this.shown = i;
    this.seek(this.clock);
  }

  /** Loses satellites, `[{ after, satellite }]` as in `Line.fork`: a branch from the version on display,
   * which replaces an earlier branch. It begins when that version was made, so it is the same however
   * one got there. If all of them are gone in that version, nothing changes, and what is to fail later
   * on its line still does. */
  lose(losses) {
    const { line, version } = this;
    const gone = new Set(line.losses.slice(0, line.failed(version)).map((l) => l.satellite));
    const left = losses.filter((l) => !gone.has(l.satellite));
    if (!left.length) return;
    const branch = line.fork(version, left);
    if (this.lines.length > 1) this.lines.pop().close();
    this.lines.push(branch);
    this.turn(1);
  }

  /** Back to the network as it is, without the branch. */
  discard() {
    this.show(0);
    if (this.lines.length > 1) this.lines.pop().close();
  }

  /** Closes what was opened for the display. */
  look() {
    const { view, still } = this;
    if (view !== null) this.cg.release([view.snapshot], view.index === null ? [] : [view.index]);
    if (still !== null) this.cg.release([], [still]);
    [this.view, this.still] = [null, null];
  }

  /** The version on display if it is not the newest one, opened now; `opened` is how long that took. */
  past() {
    if (this.live) return null;
    if (this.view === null) {
      const start = this.now();
      const snapshot = this.line.open(this.version);
      this.view = { snapshot, opened: this.now() - start, index: null, old: null };
    }
    return this.view;
  }

  /** The exact route table of the version on display. While the network runs, that is the one that follows
   * it. At rest it is computed from scratch, for the newest version as for the older ones: of two equally
   * fast routes, a table that followed the changes may have kept the other one, and a version shows the
   * same whenever one comes back to it. */
  table() {
    const view = this.past();
    if (view !== null) return (view.index ??= this.compute(view.snapshot));
    return this.playing ? this.line.table : (this.still ??= this.compute(this.line.head));
  }

  /** The old table on display in the mode "refresh", `null` in the others. */
  old() {
    if (this.mode !== "refresh") return null;
    const view = this.past();
    const old = view?.old ?? this.line.oldTable(this.version);
    if (view !== null) view.old = old;
    return old;
  }

  /** The table on display: how far every node is from the source, and its next node on the way. */
  field() {
    return this.old()?.field() ?? this.read(this.table());
  }

  /** The routes on display, one per target: `{ city, latency, path, broken }`. Where there is none, `latency` is
   * `null` and `path` empty. An old table still has the way that led there: that is `broken`, which can be
   * drawn, but nothing gets through. Otherwise it is `null`. */
  routes() {
    const old = this.old();
    if (old !== null) return this.targets.map((city) => old.route(city));
    const index = this.table();
    return this.targets.map((city) => {
      const { distance, path } = this.cg.call("index_read", { index, node: this.net.cities[city][0] });
      return { city, latency: distance, path: path?.map((id) => this.numbers.get(id)) ?? [], broken: null };
    });
  }

  /** What an old table costs, `null` if the one on display is not old: how many cities are cut off,
   * and which share of them it was on average, from the oldest version that is kept until this one. */
  outage() {
    const old = this.old();
    if (old === null) return null;
    const { line, version } = this;
    const [from, to] = [line.oldest, line.timeOf(version)];
    return { cut: old.cut, share: (to > from ? line.aged.cuts.average(from, to) : old.cut) / (this.net.cities.length - 1) };
  }

  /** What made the version on display, as the engine tells it from the version before: when, what
   * happened, `kind`, between the nodes `a` and `b`, the latency `before` and `after`, or how many
   * links a satellite took along. `place` counts the versions of its microsecond, of which there are
   * `of`. The launch, and a version whose predecessor is no longer kept, have no `kind`. */
  change() {
    const { cg, line, version } = this;
    const time = line.timeOf(version);
    const earlier = line.versionAt(time - 1);
    const out = { time, place: version - earlier, of: line.versionAt(time) - earlier, kind: null };
    const snapshot = this.past()?.snapshot ?? line.open(version);
    const parent = cg.call("parent", { snapshot, digest: false });
    if (parent !== null) {
      const diff = cg.call("diff", { old: parent.snapshot, new: snapshot });
      const [failed] = diff.removed_nodes;
      const [link] = [...diff.weight_changes, ...diff.added_edges, ...diff.removed_edges];
      // Cities come first, as in the events.
      const nodes = (failed === undefined ? link.slice(0, 2) : [failed, failed]).map((id) => this.numbers.get(id));
      [out.a, out.b] = nodes[1] < this.net.satellites ? nodes : nodes.reverse();
      if (failed !== undefined) [out.kind, out.links] = [FAILS, diff.removed_edges.length];
      else if (diff.weight_changes.length) [out.kind, out.before, out.after] = [CHANGES, link[2], link[3]];
      else if (diff.added_edges.length) [out.kind, out.after] = [APPEARS, link[2]];
      else [out.kind, out.before] = [DISAPPEARS, link[2]];
      cg.release([parent.snapshot]);
    }
    if (this.live) cg.release([snapshot]);
    return out;
  }

  /** The versions around the one on display, `count` on each side: the number of the first one, when
   * they were made and by what kind of change, 0 for the launch. */
  around(count) {
    const { line, version } = this;
    const first = Math.max(line.first, version - count);
    const changes = Array.from({ length: Math.min(line.last, version + count) - first + 1 }, (_, i) => line.stretch(first + i).log.change(first + i));
    return { first, times: changes.map((c) => c?.time ?? 0), kinds: changes.map((c) => c?.kind ?? 0) };
  }

  /** Compares the table of every line with one computed from scratch: the number of nodes whose
   * latency differs, which must be 0. */
  check() {
    let wrong = 0;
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
