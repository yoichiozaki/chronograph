// The town of the page "Side by side": streets, avenues and a river with a few bridges. It is made from
// its size alone, so the page and both workers have the same one.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Metres between two crossings, and metres per second in a street and on a main road. */
const BLOCK = 100;
const STREET = 30 / 3.6;
const MAIN = 60 / 3.6;
/** The part of the small streets that is not there, and the width of the river in blocks. */
const MISSING = 0.1;
const RIVER = 1.7;

/** Numbers in [0, 1) that depend on the seed only (mulberry32). */
function numbers(seed) {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) | 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Where something is on the map: nothing in a town is quite straight. */
const bent = (x, y) => [x + 0.8 * Math.sin(y / 7.3) + 1.3 * Math.sin(y / 31), y + 0.8 * Math.sin(x / 8.1 + 1) + 1.1 * Math.sin(x / 27)];

const ordinal = (n) => {
  const ending = n % 100 > 10 && n % 100 < 14 ? "th" : (["th", "st", "nd", "rd"][n % 10] ?? "th");
  return `${n}${ending}`;
};

/**
 * A town of `side` streets and as many avenues.
 *
 * @returns {{side: number, places: number, station: number, roads: [number, number, number][], order: Int32Array,
 *   x: Float64Array, y: Float64Array, main: Uint8Array, bridges: number[], river: [number, number][], name: (road: number) => string}}
 *   `places` crossings with positions `x` and `y` in blocks; `roads` between two of them, with the time that
 *   they take in tenths of a second; `order`, the roads from near to far from the fire `station`; the outline of
 *   the `river`
 */
export function town(side) {
  const random = numbers(side);
  const river = (avenue) => side * (0.4 + 0.045 * Math.sin((avenue / side) * 7));
  const south = (street, avenue) => street > river(avenue);
  const places = side * side;
  const [x, y] = [new Float64Array(places), new Float64Array(places)];
  for (let place = 0; place < places; place++) {
    const [street, avenue] = [Math.floor(place / side), place % side];
    const shift = () => 0.45 * (random() - 0.5);
    [x[place], y[place]] = bent(avenue + shift(), street + shift() + (south(street, avenue) ? RIVER : 0));
  }

  const roads = [];
  const main = [];
  const bridges = [];
  const road = (a, b, fast) => {
    const metres = BLOCK * Math.hypot(x[a] - x[b], y[a] - y[b]);
    main.push(fast ? 1 : 0);
    return roads.push([a, b, Math.max(1, Math.round((10 * metres) / (fast ? MAIN : STREET)))]) - 1;
  };
  for (let place = 0; place < places; place++) {
    const [street, avenue] = [Math.floor(place / side), place % side];
    const [fastStreet, fastAvenue] = [street % 10 === 5, avenue % 10 === 0];
    if (avenue + 1 < side && south(street, avenue) === south(street, avenue + 1) && (fastStreet || random() >= MISSING)) {
      road(place, place + 1, fastStreet);
    }
    if (street + 1 < side) {
      if (south(street, avenue) === south(street + 1, avenue)) {
        if (fastAvenue || random() >= MISSING) road(place, place + side, fastAvenue);
      } else if (avenue % 20 === 10) bridges.push(road(place, place + side, true));
    }
  }

  const middle = (n, first) => first + 10 * Math.round((n - first) / 10);
  const station = middle(side * 0.62, 5) * side + middle(side * 0.55, 0);
  const far = roads.map(([a, b]) => Math.hypot((x[a] + x[b]) / 2 - x[station], (y[a] + y[b]) / 2 - y[station]));
  const order = Int32Array.from(roads.keys()).sort((i, j) => far[i] - far[j] || i - j);

  const banks = [[], []];
  for (let avenue = -4; avenue <= side + 3; avenue += 0.5) {
    banks[0].push(bent(avenue, river(avenue) + 0.35));
    banks[1].push(bent(avenue, river(avenue) + RIVER - 0.05));
  }

  const name = (road) => {
    const [a, b] = roads[road];
    const [street, avenue] = [Math.floor(a / side) + 1, (a % side) + 1];
    if (bridges.includes(road)) return `Bridge on ${ordinal(avenue)} Avenue`;
    return b === a + 1
      ? `${ordinal(street)} Street, ${ordinal(avenue)} to ${ordinal(avenue + 1)} Avenue`
      : `${ordinal(avenue)} Avenue, ${ordinal(street)} to ${ordinal(street + 1)} Street`;
  };
  return { side, places, station, roads, order, x, y, main: Uint8Array.from(main), bridges, river: [...banks[0], ...banks[1].reverse()], name };
}
