// The timeline of the Constellation demo: the latency of one route at every version, as a step
// function, and how many links came and went in every second; and single versions, a cell each.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { FAILS } from "./history.js";
import { APPEARS, CHANGES, DISAPPEARS } from "./orbits.js";

const SECOND = 1_000_000;
const PAD = { left: 46, right: 14, top: 10, bottom: 18 };
const BARS = 26; // height of the lower part, in CSS pixels

export const clockText = (time, digits = 0) => {
  const seconds = Math.floor((Math.max(0, time) * 10 ** digits) / SECOND) / 10 ** digits;
  const minutes = Math.floor(seconds / 60);
  const rest = (seconds - 60 * minutes).toFixed(digits).padStart(digits ? digits + 3 : 2, "0");
  return minutes < 60 ? `${minutes}:${rest}` : `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, "0")}:${rest}`;
};

export class Strip {
  constructor(canvas) {
    this.canvas = canvas;
    this.context = canvas.getContext("2d");
    this.range = null;
  }

  resize(width, height, ratio) {
    [this.width, this.height, this.ratio] = [width, height, ratio];
    [this.canvas.width, this.canvas.height] = [Math.round(width * ratio), Math.round(height * ratio)];
  }

  x(time) {
    return PAD.left + ((time - this.from) / (this.to - this.from)) * (this.width - PAD.left - PAD.right);
  }

  /** The moment under a point of the strip. */
  time(x) {
    return this.from + ((x - PAD.left) / (this.width - PAD.left - PAD.right)) * (this.to - this.from);
  }

  /** `lines`: `{ curve: { times, values }, end, begin }` with the network as it is first; `shown`
   * is the line on display, `clock` the moment. */
  draw({ from, to, clock, lines, shown, activity, live }, colors) {
    const { context: draw, width, height } = this;
    [this.from, this.to] = [from, to];
    draw.setTransform(this.ratio, 0, 0, this.ratio, 0, 0);
    draw.clearRect(0, 0, width, height);
    const bottom = height - PAD.bottom;
    const floor = bottom - BARS;

    // Links that came or went, per second of network time.
    const most = Math.max(20, ...activity.map(([, links]) => links));
    draw.fillStyle = colors.bars;
    const wide = Math.max(1, this.x(from + SECOND) - this.x(from) - 0.6);
    for (const [second, links] of activity) {
      const x = this.x(second * SECOND);
      if (x + wide < PAD.left || x > width - PAD.right) continue;
      const tall = (links / most) * (BARS - 4);
      draw.fillRect(Math.max(PAD.left, x), bottom - tall, wide, tall);
    }

    // The latencies share one axis that follows them softly.
    let [low, high] = [Infinity, -Infinity];
    for (const { curve } of lines) {
      curve.values.forEach((value, i) => {
        if (value === null || (curve.times[i + 1] ?? Infinity) < from) return;
        low = Math.min(low, value);
        high = Math.max(high, value);
      });
    }
    if (low <= high) {
      const middle = (low + high) / 2;
      const half = Math.max(1500, (high - low) * 0.56);
      const goal = [middle - half, middle + half];
      this.range = this.range === null ? goal : this.range.map((x, i) => x + (goal[i] - x) * 0.18);
    }
    const [min, max] = this.range ?? [0, 1];
    const y = (value) => floor - 4 - ((value - min) / (max - min)) * (floor - 4 - PAD.top);
    draw.font = "11px system-ui, sans-serif";
    draw.textBaseline = "middle";
    draw.textAlign = "right";
    draw.lineWidth = 1;
    const step = [1, 2, 5, 10, 20, 50, 100].find((s) => (max - min) / 1000 / s <= 4) ?? 200;
    for (let ms = Math.ceil(min / 1000 / step) * step; ms * 1000 <= max; ms += step) {
      draw.strokeStyle = colors.grid;
      draw.beginPath();
      draw.moveTo(PAD.left, Math.round(y(ms * 1000)) + 0.5);
      draw.lineTo(width - PAD.right, Math.round(y(ms * 1000)) + 0.5);
      draw.stroke();
      draw.fillStyle = colors.text;
      draw.fillText(`${ms} ms`, PAD.left - 6, y(ms * 1000));
    }

    draw.save();
    draw.beginPath();
    draw.rect(PAD.left, 0, width - PAD.left - PAD.right, height);
    draw.clip();
    lines.forEach(({ curve, end, begin }, i) => {
      const color = i ? colors.branch : lines.length > 1 && shown ? colors.other : colors.line;
      draw.strokeStyle = color;
      draw.lineWidth = i === shown ? 1.8 : 1.2;
      draw.lineJoin = "round";
      draw.beginPath();
      let pen = false;
      for (let k = 0; k < curve.times.length; k++) {
        const until = Math.min(end, curve.times[k + 1] ?? end);
        const since = Math.max(i ? begin : -Infinity, curve.times[k]);
        const value = curve.values[k];
        if (until < from || since > until) continue;
        if (value === null) {
          // Nothing gets through: a gap in the line, and a mark on top.
          draw.fillStyle = colors.cut;
          draw.fillRect(this.x(since), 2, Math.max(1, this.x(until) - this.x(since)), 4);
          pen = false;
          continue;
        }
        if (pen) draw.lineTo(this.x(since), y(value));
        else draw.moveTo(this.x(since), y(value));
        draw.lineTo(this.x(until), y(value));
        pen = true;
      }
      draw.stroke();
    });
    draw.restore();

    draw.fillStyle = colors.text;
    draw.textBaseline = "alphabetic";
    const every = [10, 30, 60, 120].find((s) => ((width - PAD.left) * s * SECOND) / (to - from) > 64) ?? 300;
    draw.textAlign = "center";
    for (let s = Math.ceil(from / SECOND / every) * every; s * SECOND <= to; s += every) {
      const x = this.x(s * SECOND);
      if (s < 0 || x < PAD.left + 14 || x > width - PAD.right - 14) continue;
      draw.fillText(clockText(s * SECOND), x, height - 5);
      draw.fillStyle = colors.grid;
      draw.fillRect(Math.round(x), bottom, 1, 4);
      draw.fillStyle = colors.text;
    }

    const x = this.x(clock);
    draw.fillStyle = live ? colors.live : colors.head;
    draw.fillRect(x - 1, 2, 2, bottom - 2);
    draw.beginPath();
    draw.arc(x, 6, 4.5, 0, 2 * Math.PI);
    draw.fill();
  }
}
/** The versions around the one on display, a cell each: tall for a link that appears, tall and hollow
 * for one that disappears, short for a new latency. A line joins those of one microsecond. */
export class Cells {
  constructor(canvas) {
    this.canvas = canvas;
    this.context = canvas.getContext("2d");
    this.around = null;
  }

  resize(width, height, ratio, cell) {
    [this.width, this.height, this.ratio, this.cell] = [width, height, ratio, cell];
    [this.canvas.width, this.canvas.height] = [Math.round(width * ratio), Math.round(height * ratio)];
  }

  /** The left end of a version's cell; the one on display is in the middle. */
  x(version) {
    return Math.round((this.width - this.cell) / 2) + (version - this.version) * this.cell;
  }

  /** The version under a point, `null` where there is none. */
  at(x) {
    if (this.around === null) return null;
    const version = this.version + Math.floor((x - this.x(this.version)) / this.cell);
    const { first, times } = this.around;
    return version >= first && version < first + times.length ? version : null;
  }

  /** `around`: `{ first, times, kinds }` of the versions to show, or `null` for none. */
  draw(around, version, colors) {
    const { context: draw, width, height, cell } = this;
    [this.around, this.version] = [around, version];
    draw.setTransform(this.ratio, 0, 0, this.ratio, 0, 0);
    draw.clearRect(0, 0, width, height);
    if (around === null) return;
    const { first, times, kinds } = around;
    const [top, floor] = [3, height - 6];
    const color = { [APPEARS]: colors.appear, [DISAPPEARS]: colors.vanish, [CHANGES]: colors.change, [FAILS]: colors.branch };
    for (let i = 0; i < times.length; i++) {
      const x = this.x(first + i);
      if (x < 0 || x + cell > width) continue;
      const tall = kinds[i] === CHANGES ? (floor - top) / 2 : floor - top;
      draw.fillStyle = draw.strokeStyle = color[kinds[i]] ?? colors.text;
      if (kinds[i] === DISAPPEARS) {
        draw.lineWidth = 1.5;
        draw.strokeRect(x + 2.25, floor - tall + 0.75, cell - 4.5, tall - 1.5);
      } else {
        draw.fillRect(x + 1.5, floor - tall, cell - 3, tall);
      }
      if (i && times[i] === times[i - 1] && x >= cell) {
        draw.fillStyle = colors.text;
        draw.fillRect(x - cell / 2, floor + 3, cell, 1.5);
      }
    }
    draw.strokeStyle = colors.live;
    draw.lineWidth = 1.5;
    draw.strokeRect(this.x(version) - 0.75, 0.75, cell + 1.5, height - 1.5);
  }
}
