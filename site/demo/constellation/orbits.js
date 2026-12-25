// The network of the Constellation demo as a pure function of time: satellites on circular
// orbits, cities on the turning Earth, and the links between them. No engine, no DOM, no
// randomness; examples/constellation.py computes the same network, event by event.
//
// Every link is weighted with its one-way latency, the distance at the speed of light, rounded to
// PRECISION. The network therefore changes at moments that the geometry decides: a satellite rises
// or sets over a city, or a latency crosses to the next multiple of PRECISION. `Cursor` walks
// through these events in the order of time.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

export const EARTH_RADIUS = 6371; // km
const GRAVITY = 398600.4418; // the Earth's gravitational parameter, km^3/s^2
const SPIN = 7.2921159e-5; // the Earth's rotation, rad/s
const LIGHT = 0.299792458; // km/µs
/** Latencies are multiples of this many microseconds (20 µs of light are 6 km). */
export const PRECISION = 20;
/** Microseconds between the positions that events are computed from. */
export const STEP = 250_000;
/** A city reaches the satellites at least this many degrees above its horizon. */
export const MIN_ELEVATION = 25;
/** Candidate satellites of the cities are looked up again after this many steps. */
const REFRESH = 80;
/** No satellite moves faster than this relative to the ground, in km/s. */
const TOP_SPEED = 9;

/** The first-generation Starlink shells that the FCC authorized in April 2021: 4,408 satellites.
 * Altitude, inclination, planes and satellites per plane are from the authorization; `phase`, the
 * offset between neighboring planes in units of 360° / (planes * slots), is not public and
 * was chosen for even coverage. `across`: whether lasers reach the next plane. The planes of the
 * polar shells are 60° and 90° apart, so far that the Earth is in between. */
export const SHELLS = [
  { altitude: 550, inclination: 53, planes: 72, slots: 22, phase: 17, across: true },
  { altitude: 540, inclination: 53.2, planes: 72, slots: 22, phase: 17, across: true },
  { altitude: 570, inclination: 70, planes: 36, slots: 20, phase: 11, across: true },
  { altitude: 560, inclination: 97.6, planes: 6, slots: 58, phase: 3, across: false },
  { altitude: 560, inclination: 97.6, planes: 4, slots: 43, phase: 1, across: false },
];

export const APPEARS = 1;
export const CHANGES = 2;
export const DISAPPEARS = 3;

const RADIANS = Math.PI / 180;
const two = (n) => String(n).padStart(2, "0");
const rounded = (distance) => Math.floor(distance / LIGHT / PRECISION + 0.5) * PRECISION;

/** Position of a place on the ground, km from the center of the Earth: x towards 0° N 0° E, y
 * towards 0° N 90° E, z towards the north pole. */
export function onGround(latitude, longitude) {
  const [lat, lon] = [latitude * RADIANS, longitude * RADIANS];
  return [
    EARTH_RADIUS * Math.cos(lat) * Math.cos(lon),
    EARTH_RADIUS * Math.cos(lat) * Math.sin(lon),
    EARTH_RADIUS * Math.sin(lat),
  ];
}

/** Length in km of the shortest way over the ground between two places. */
export function overGround([, latA, lonA], [, latB, lonB]) {
  const [a, b, d] = [latA * RADIANS, latB * RADIANS, (lonA - lonB) * RADIANS];
  const cosine = Math.sin(a) * Math.sin(b) + Math.cos(a) * Math.cos(b) * Math.cos(d);
  return EARTH_RADIUS * Math.acos(Math.max(-1, Math.min(1, cosine)));
}

/** One-way latency in µs over `km` of glass fibre (light travels 1.47 times slower in it). */
export const inFibre = (km) => (km * 1.47) / LIGHT;

export class Constellation {
  /** `cities` are `[name, latitude, longitude]`. Nodes are numbered: satellites first, then
   * cities; `ids` holds their names in the graph. */
  constructor(cities, shells = SHELLS) {
    this.cities = cities;
    this.shells = shells;
    this.ids = [];
    /** Shell and orbital plane of every satellite; the planes are numbered through all shells. */
    this.shellOf = [];
    this.planeOf = [];
    /** Angle of every plane's ascending node and of every satellite in its plane at time 0. */
    this.nodeAngle = [];
    this.slotAngle = [];
    /** Laser links as pairs of satellites: to the next satellite in the plane, whose distance
     * never changes, and to the one with the same number in the next plane, if it is in reach. */
    this.alongPlane = [];
    this.acrossPlanes = [];
    shells.forEach(({ planes, slots, phase, across }, shell) => {
      const [first, firstPlane] = [this.ids.length, this.nodeAngle.length];
      for (let p = 0; p < planes; p++) {
        this.nodeAngle.push((2 * Math.PI * p) / planes);
        // Behind the last plane follows the first one; there the phases add up to `phase` slots.
        const [next, shift] = p + 1 < planes ? [p + 1, 0] : [0, phase];
        for (let s = 0; s < slots; s++) {
          const satellite = first + p * slots + s;
          this.ids.push(`S${shell + 1}-${two(p)}-${two(s)}`);
          this.shellOf.push(shell);
          this.planeOf.push(firstPlane + p);
          this.slotAngle.push((2 * Math.PI * s) / slots + (2 * Math.PI * phase * p) / (planes * slots));
          this.alongPlane.push([satellite, first + p * slots + ((s + 1) % slots)]);
          if (across) this.acrossPlanes.push([satellite, first + next * slots + ((s + shift) % slots)]);
        }
      }
    });
    this.satellites = this.ids.length;
    for (const [name] of cities) this.ids.push(name);
    this.nodes = this.ids.length;
    this.ground = cities.map(([, latitude, longitude]) => onGround(latitude, longitude));
    /** Per shell: orbit radius, angular speed, and the longest link to the ground. */
    this.radius = shells.map((s) => EARTH_RADIUS + s.altitude);
    this.rate = this.radius.map((r) => Math.sqrt(GRAVITY / (r * r * r)));
    const elevation = MIN_ELEVATION * RADIANS;
    const horizontal = EARTH_RADIUS * Math.cos(elevation);
    this.reach = this.radius.map((r) => Math.sqrt(r * r - horizontal * horizontal) - EARTH_RADIUS * Math.sin(elevation));
    this.tilt = shells.map(({ inclination }) => [Math.cos(inclination * RADIANS), Math.sin(inclination * RADIANS)]);
  }

  /** Positions of all satellites `seconds` after time 0, in km, relative to the turning Earth. */
  positions(seconds, out = new Float64Array(3 * this.satellites)) {
    const turned = this.nodeAngle.map((angle) => angle - SPIN * seconds);
    const cosNode = turned.map(Math.cos);
    const sinNode = turned.map(Math.sin);
    const travelled = this.rate.map((rate) => rate * seconds);
    const { shellOf, planeOf, slotAngle, radius, tilt } = this;
    for (let i = 0; i < this.satellites; i++) {
      const shell = shellOf[i];
      const plane = planeOf[i];
      const angle = slotAngle[i] + travelled[shell];
      const along = Math.cos(angle);
      const up = Math.sin(angle);
      const flat = up * tilt[shell][0];
      const r = radius[shell];
      out[3 * i] = r * (cosNode[plane] * along - sinNode[plane] * flat);
      out[3 * i + 1] = r * (sinNode[plane] * along + cosNode[plane] * flat);
      out[3 * i + 2] = r * (up * tilt[shell][1]);
    }
    return out;
  }

  /** The satellites within reach of a city plus `margin` km, in the order of their numbers. */
  near(city, positions, margin = 0) {
    const [x, y, z] = this.ground[city];
    const out = [];
    for (let i = 0; i < this.satellites; i++) {
      const dx = positions[3 * i] - x;
      const dy = positions[3 * i + 1] - y;
      const dz = positions[3 * i + 2] - z;
      const limit = this.reach[this.shellOf[i]] + margin;
      if (dx * dx + dy * dy + dz * dz <= limit * limit) out.push(i);
    }
    return out;
  }

  /** Every link at the start of step `step` as `[a, b, latency in µs]`. */
  links(step) {
    const positions = this.positions((step * STEP) / 1e6);
    const out = [];
    for (const pairs of [this.alongPlane, this.acrossPlanes]) {
      for (const [a, b] of pairs) out.push([a, b, rounded(between(positions, a, b))]);
    }
    this.ground.forEach((place, city) => {
      for (const i of this.near(city, positions)) out.push([this.satellites + city, i, rounded(above(positions, i, place))]);
    });
    return out;
  }
}

function between(positions, a, b) {
  const dx = positions[3 * a] - positions[3 * b];
  const dy = positions[3 * a + 1] - positions[3 * b + 1];
  const dz = positions[3 * a + 2] - positions[3 * b + 2];
  return Math.sqrt(dx * dx + dy * dy + dz * dz);
}

function above(positions, i, place) {
  const dx = positions[3 * i] - place[0];
  const dy = positions[3 * i + 1] - place[1];
  const dz = positions[3 * i + 2] - place[2];
  return Math.sqrt(dx * dx + dy * dy + dz * dz);
}

/** Walks through the events of a constellation, step by step, from the start of step `step`. */
export class Cursor {
  constructor(constellation, step = 0) {
    this.constellation = constellation;
    this.step = step;
    this.before = constellation.positions((step * STEP) / 1e6);
    this.after = new Float64Array(this.before.length);
    this.near = null;
  }

  /** Time in µs up to which the events have been handed out. */
  get time() {
    return this.step * STEP;
  }

  /** The events of the current step in the order of time, `{ time, kind, a, b, latency }` with the
   * time in µs, and moves on to the next step. The links at the start of a step and its events
   * give the links at the start of the next one. */
  next() {
    const net = this.constellation;
    const { step, before, after } = this;
    net.positions(((step + 1) * STEP) / 1e6, after);
    if (this.near === null || step % REFRESH === 0) {
      const margin = (TOP_SPEED * (REFRESH + 1) * STEP) / 1e6;
      this.near = net.ground.map((_, city) => net.near(city, before, margin));
    }
    const events = [];
    // The first microsecond after the fraction `done` of the step has passed.
    const at = (done) => step * STEP + Math.max(1, Math.min(STEP, Math.ceil(done * STEP)));
    const changes = (a, b, from, to) => {
      const old = rounded(from);
      const latency = rounded(to);
      if (old === latency) return;
      const edge = (latency + (latency > old ? -PRECISION / 2 : PRECISION / 2)) * LIGHT;
      events.push({ time: at((edge - from) / (to - from)), kind: CHANGES, a, b, latency });
    };
    for (const pair of net.acrossPlanes) changes(pair[0], pair[1], between(before, pair[0], pair[1]), between(after, pair[0], pair[1]));
    net.ground.forEach((place, city) => {
      const a = net.satellites + city;
      for (const b of this.near[city]) {
        const from = above(before, b, place);
        const to = above(after, b, place);
        const reach = net.reach[net.shellOf[b]];
        if (from <= reach && to <= reach) changes(a, b, from, to);
        else if (to <= reach) events.push({ time: at((from - reach) / (from - to)), kind: APPEARS, a, b, latency: rounded(to) });
        else if (from <= reach) events.push({ time: at((reach - from) / (to - from)), kind: DISAPPEARS, a, b, latency: 0 });
      }
    });
    events.sort((x, y) => x.time - y.time);
    [this.before, this.after, this.step] = [after, before, step + 1];
    return events;
  }
}
