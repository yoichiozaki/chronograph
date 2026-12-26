// What a line of versions remembers of its past: the changes that made its versions, and values that
// hold from one version to the next.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What can make a version besides the changes of links (orbits.js): a satellite is lost. */
export const FAILS = 4;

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
    const i = countUntil(this.times, this.times.length, time);
    return i ? this.values[i - 1] : undefined;
  }
  /** The part before `time`. */
  before(time) {
    const out = new Curve();
    const end = countUntil(this.times, this.times.length, time - 1);
    out.times = this.times.slice(0, end);
    out.values = this.values.slice(0, end);
    return out;
  }
  /** The average of the values from one time to a later one, each weighted with how long it held. */
  average(from, to) {
    let sum = 0;
    for (let i = Math.max(0, countUntil(this.times, this.times.length, from) - 1); this.times[i] < to; i++) {
      sum += this.values[i] * (Math.min(to, this.times[i + 1] ?? to) - Math.max(from, this.times[i]));
    }
    return sum / (to - from);
  }
}

/** How many of the first `length` of the ascending `times` are not later than `time`. */
function countUntil(times, length, time) {
  let [low, high] = [0, length];
  while (low < high) {
    const middle = (low + high) >> 1;
    if (times[middle] <= time) low = middle + 1;
    else high = middle;
  }
  return low;
}

/** The changes of a stretch of history, 11 bytes each. Every change makes a version, and the versions
 * are numbered: the launch is version 0, the first change makes version 1, and so on. The stretch
 * starts at the time `from` with version `first`; its changes come later. */
export class Log {
  constructor(from, first, room = 4096) {
    this.from = from;
    this.first = first;
    this.length = 0;
    this.resize(room);
  }
  resize(room) {
    const moved = (Type, old) => {
      const out = new Type(room);
      if (old !== undefined) out.set(old.subarray(0, this.length));
      return out;
    };
    /** Microseconds since `from`, what happened, to which link, and its latency since then. */
    this.times = moved(Uint32Array, this.times);
    this.kinds = moved(Uint8Array, this.kinds);
    this.a = moved(Uint16Array, this.a);
    this.b = moved(Uint16Array, this.b);
    this.latencies = moved(Uint16Array, this.latencies);
  }
  push({ time, kind, a, b, latency }) {
    if (this.length === this.times.length) this.resize(Math.max(64, 2 * this.length));
    const i = this.length++;
    this.times[i] = time - this.from;
    this.kinds[i] = kind;
    this.a[i] = a;
    this.b[i] = b;
    this.latencies[i] = latency;
  }
  /** The number of the last version. */
  get last() {
    return this.first + this.length;
  }
  /** The number of the version that holds at `time`: the last one of its microsecond. */
  versionAt(time) {
    return this.first + countUntil(this.times, this.length, time - this.from);
  }
  /** When a version came to be; for the first one, when the stretch starts. */
  timeOf(version) {
    return version === this.first ? this.from : this.from + this.times[version - this.first - 1];
  }
  /** The change that made a version, `null` for the one that the stretch starts with. */
  change(version) {
    const i = version - this.first - 1;
    if (i < 0) return null;
    return { time: this.from + this.times[i], kind: this.kinds[i], a: this.a[i], b: this.b[i], latency: this.latencies[i] };
  }
  /** The log until a version. */
  until(version) {
    const out = new Log(this.from, this.first, 0);
    out.length = version - this.first;
    for (const field of ["times", "kinds", "a", "b", "latencies"]) out[field] = this[field].slice(0, out.length);
    return out;
  }
}
