// Where the Playground puts a new node, and where it draws an edge and its weight: a straight line
// between two nodes, an arc where another edge leads the opposite way, and a loop outside the node
// where both ends are one. No DOM access, so tests/wasm/playground.mjs checks it. Coordinates are
// those of SVG (y grows downwards); a node is `{ x, y, r }`.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The arrowheads of the page, `size` long and wide. A line ends `inside` its head, so that a thick
 * one does not show beside the tip. */
export const ARROW = { size: 9, inside: 3 };
/** From the end of such a line to the node. */
const ROOM = ARROW.size - ARROW.inside + 1;
/** A loop leaves and enters its node at FOOT to either side of its direction; the control points
 * of the curve are REACH beyond the node at WIDTH. That makes it about 20 wide and as high. */
const FOOT = 0.55;
const WIDTH = 0.85;
const REACH = 46;

const at = (p, angle, distance) => ({ x: p.x + distance * Math.cos(angle), y: p.y + distance * Math.sin(angle) });
const toward = (from, to, distance) => at(from, Math.atan2(to.y - from.y, to.x - from.x), distance);

/** How far apart two nodes have to be, so that neither hides the other or its name, which stands to
 * the right of it. */
export const APART = { x: 70, y: 40 };

/** A free place for a node close to `start`: the first point on a spiral from there that keeps its
 * distance from all points in `taken`. */
export function freePlace(start, taken) {
  const close = (p) => taken.some((q) => Math.hypot((p.x - q.x) / APART.x, (p.y - q.y) / APART.y) < 1);
  for (let i = 0; ; i++) {
    // Steps of the golden angle lead in every direction evenly.
    const p = at(start, i * 2.39996, 20 * Math.sqrt(i));
    if (!close(p)) return p;
  }
}

/** The place of a text 5 away from the point `p` in the direction `angle`: to the side of it the
 * text starts or ends there; above and below, where |cos| is less than `level`, it is centred. */
function beside(p, angle, level = 0.4) {
  const { x, y } = at(p, angle, 5);
  const [dx, dy] = [Math.cos(angle), Math.sin(angle)];
  // `y` is the baseline of letters about 7 high.
  if (Math.abs(dx) > level) return { x, y: y + 3.5 + 3.5 * dy, anchor: dx > 0 ? "start" : "end" };
  return { x, y: dy > 0 ? y + 7 : y, anchor: "middle" };
}

/** An edge from `a` to `b`: `d` is the data of an SVG path, `label` the place of its weight. `start`
 * and `end` leave room for an arrowhead there; `twin` says that an edge from `b` to `a` is drawn as
 * well, so that each bends to its own side (to the left, seen along it). */
export function edgeShape(a, b, { start = false, end = false, twin = false } = {}) {
  const length = Math.hypot(b.x - a.x, b.y - a.y) || 1;
  const middle = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
  const [out, gap] = [a.r + (start ? ROOM : 0), b.r + (end ? ROOM : 0)];
  if (!twin) {
    // Between nodes that nearly touch the ends must not change places.
    const share = Math.min(1, (0.95 * length) / (out + gap));
    const [s, e] = [toward(a, b, out * share), toward(b, a, gap * share)];
    // The weight goes to the left of the line, for the names of the nodes are on their right, and
    // above one that is almost level.
    let side = Math.atan2(b.y - a.y, b.x - a.x) + Math.PI / 2;
    if (Math.cos(side) + 0.2 * Math.sin(side) > 0) side += Math.PI;
    return { d: `M${s.x},${s.y} L${e.x},${e.y}`, label: beside(middle, side, 0.1) };
  }
  const left = Math.atan2(b.y - a.y, b.x - a.x) - Math.PI / 2;
  // The curve passes halfway between its control point and the straight line.
  const c = at(middle, left, 2 * Math.min(40, Math.max(12, length * 0.18)));
  const [s, e] = [toward(a, c, out), toward(b, c, gap)];
  const top = { x: (s.x + 2 * c.x + e.x) / 4, y: (s.y + 2 * c.y + e.y) / 4 };
  return { d: `M${s.x},${s.y} Q${c.x},${c.y} ${e.x},${e.y}`, label: beside(top, left) };
}

/** The loop of the node `p` in the direction `angle`. */
export function loopShape(p, angle, { end = false } = {}) {
  const [s, e] = [at(p, angle - FOOT, p.r), at(p, angle + FOOT, p.r + (end ? ROOM : 0))];
  const [c, f] = [at(p, angle - WIDTH, p.r + REACH), at(p, angle + WIDTH, p.r + REACH)];
  const top = { x: (s.x + 3 * c.x + 3 * f.x + e.x) / 8, y: (s.y + 3 * c.y + 3 * f.y + e.y) / 8 };
  return { d: `M${s.x},${s.y} C${c.x},${c.y} ${f.x},${f.y} ${e.x},${e.y}`, label: beside(top, angle) };
}

/** The direction with the most room around `p`, away from the points in `others` and from its own
 * label, which stands to its right. */
export function freeAngle(p, others) {
  const turn = 2 * Math.PI;
  const taken = [0, ...others.filter((o) => o.x !== p.x || o.y !== p.y).map((o) => (Math.atan2(o.y - p.y, o.x - p.x) + turn) % turn)].sort((x, y) => x - y);
  let best = { from: 0, gap: 0 };
  taken.forEach((from, i) => {
    const gap = (taken[i + 1] ?? taken[0] + turn) - from;
    if (gap > best.gap) best = { from, gap };
  });
  return best.from + best.gap / 2;
}
