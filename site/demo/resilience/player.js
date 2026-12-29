// Playback of the Resilience Lab: the transport bar (play, time axis, speed, network) and the canvas
// over the map that moves the goods and the hazards. What is shown when comes from timeline.js; the
// active tab paints lanes and sites on the SVG map through the `paint` callback in playback.js.

import * as T from "./timeline.js";

const SVGNS = "http://www.w3.org/2000/svg";
const PLAY = "M7 4.5v15l12.5-7.5z";
const PAUSE = "M6.5 4.5h4v15h-4zM13.5 4.5h4v15h-4z";
const AGAIN = "M12 5V1.8L6.8 6.4 12 11V7.6a4.9 4.9 0 1 1-4.9 4.9H4.5A7.5 7.5 0 1 0 12 5z";
const KM = 100 / 110.57; // map units per kilometre

const el = (tag, attrs, parent) => {
  const e = document.createElementNS(SVGNS, tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  parent?.appendChild(e);
  return e;
};
const text = (node, value) => {
  if (node.textContent !== value) node.textContent = value;
};

export class Player {
  /**
   * @param {object} report the report (data.json)
   * @param {object} map the page's map: `view()`, `project(lat, lon, inset)`, `insetBox`, `root`, `ends(lane)`
   * @param {{paint(scene): void, frame(where): void}} page callbacks: a scene changed; time moved
   */
  constructor(report, map, page) {
    this.report = report;
    this.map = map;
    this.page = page;
    this.timeline = null;
    this.clock = 0;
    this.speed = 1;
    this.playing = false;
    this.network = "now";
    this.flow = 0; // seconds the goods have moved
    this.calm = matchMedia("(prefers-reduced-motion: reduce)");
    const $ = (id) => document.getElementById(id);
    this.ui = {
      bar: $("transport"), play: $("play"), clock: $("clock"), strip: $("strip"), key: $("strip-key"), speed: $("speed"),
      networks: $("networks"), caption: $("caption"), say: $("say"), stage: $("stage"),
    };
    this.icon = this.ui.play.querySelector("path");
    this.ctx = this.ui.stage.getContext("2d");
    this.ui.play.addEventListener("click", () => this.toggle());
    this.ui.speed.addEventListener("change", () => (this.speed = Number(this.ui.speed.value)));
    for (const b of this.ui.networks.querySelectorAll("button")) b.addEventListener("click", () => this.show(b.dataset.network));
    this.#wireStrip();
    const redraw = () => (this.#colours(), this.render());
    matchMedia("(prefers-color-scheme: dark)").addEventListener("change", redraw);
    new ResizeObserver(() => (this.#resize(), this.render())).observe(this.ui.stage);
    new ResizeObserver(() => this.#drawStrip()).observe(this.ui.strip);
    // On a small screen the map may still be out of sight: wait for the visitor to reach it.
    this.inView = false;
    new IntersectionObserver(([e]) => ((this.inView = e.isIntersecting), this.#begin()), { threshold: 0.6 }).observe(this.ui.stage);
    this.#colours();
    this.#resize();
  }

  // ---------------------------------------------------------------- control

  /** Shows a timeline from `clock`. With `play` it starts once the map is in view, unless motion is
   * unwelcome. */
  load(timeline, { play = false, clock = 0 } = {}) {
    this.pause();
    this.timeline = timeline;
    this.clock = clock;
    this.scene = null;
    this.ui.bar.hidden = false;
    this.ui.caption.hidden = false;
    this.ui.networks.hidden = Boolean(timeline.steps);
    this.stops = T.stops(timeline);
    this.#drawStrip();
    this.render();
    this.waiting = play && !this.calm.matches;
    this.#begin();
  }

  #begin() {
    if (this.waiting && this.inView) this.play();
  }

  /** Hides the playback (views without a time axis). */
  unload() {
    this.pause();
    this.timeline = null;
    this.scene = null;
    this.ui.bar.hidden = true;
    this.ui.caption.hidden = true;
    this.#clear();
  }

  play() {
    this.waiting = false;
    if (!this.timeline || this.playing) return;
    if (this.clock >= this.timeline.seconds) this.clock = 0;
    this.playing = true;
    this.last = performance.now();
    this.#button();
    this.handle = requestAnimationFrame((now) => this.#tick(now));
  }

  pause() {
    this.playing = this.waiting = false;
    cancelAnimationFrame(this.handle);
    this.#button();
  }

  toggle() {
    if (this.playing) this.pause();
    else this.play();
  }

  /** Moves to a playback time; playing goes on from there. */
  seek(clock) {
    if (!this.timeline) return;
    this.clock = Math.min(this.timeline.seconds, Math.max(0, clock));
    this.render();
    this.#button();
  }

  step(direction) {
    if (!this.timeline) return;
    this.pause();
    this.seek(T.neighbour(this.timeline, this.clock, direction));
  }

  /** Switches the map between today's network and the one with the plan. */
  show(network) {
    this.network = network;
    for (const b of this.ui.networks.querySelectorAll("button")) b.setAttribute("aria-pressed", String(b.dataset.network === network));
    this.scene = null;
    this.render();
  }

  #tick(now) {
    if (!this.playing) return;
    // The first frame may carry a time before play(); a hidden page resumes where it was.
    const seconds = Math.min(0.1, Math.max(0, now - this.last) / 1000);
    this.last = now;
    this.clock += seconds * this.speed;
    if (!this.calm.matches) this.flow += seconds;
    if (this.clock >= this.timeline.seconds) {
      this.clock = this.timeline.seconds;
      this.render();
      this.pause();
      return;
    }
    this.render();
    this.handle = requestAnimationFrame((t) => this.#tick(t));
  }

  #button() {
    const over = this.timeline && this.clock >= this.timeline.seconds && !this.playing;
    this.icon.setAttribute("d", this.playing ? PAUSE : over ? AGAIN : PLAY);
    this.ui.play.setAttribute("aria-label", this.playing ? "Pause" : over ? "Play again" : "Play");
    this.ui.play.classList.toggle("playing", this.playing);
  }

  // ---------------------------------------------------------------- picture

  /** Draws the current moment: repaints the map when the scene changed, then the moving parts. */
  render() {
    const timeline = this.timeline;
    if (!timeline) return;
    const where = T.position(timeline, this.clock);
    const scene = timeline.steps ? { where, index: where.index, goods: timeline.steps[where.index].goods, key: `step ${where.index}` } : this.#replayScene(where);
    if (this.scene?.key !== scene.key) {
      this.scene = scene;
      this.page.paint(scene);
      this.#announce(scene);
    }
    this.scene.where = where;
    text(this.ui.clock, T.clockText(this.report, timeline, where));
    this.#head();
    this.page.frame(where);
    this.#draw(where);
  }

  /** The scene of a moment with days: the state, what the strike has reached, what was repaired. */
  #replayScene(where) {
    const { timeline, network, report } = this;
    const state = T.stateAt(timeline, network, where);
    let reached = 0, broken = [], back = new Set();
    if (where.strike && where.progress < 1) {
      const strike = where.strike;
      strike.hits ??= {};
      strike.hits[network] ??= T.hits(report, timeline, network, strike);
      broken = strike.hits[network].filter((h) => h.at <= where.progress);
      reached = broken.length;
    } else if (!where.strike && where.segment.type === "run" && !timeline.strikes.some((s) => s.day === state.day)) {
      const states = timeline.tracks[network], before = states[states.indexOf(state) - 1];
      if (before && T.isNews(timeline, state, where)) {
        back = new Set([...before.failed, ...before.degraded].filter((i) => !state.failed.has(i) && !state.degraded.has(i)));
      }
    }
    const phase = where.segment.type === "before" ? "before" : where.strike && where.progress < 1 ? `strike ${where.strike.day}` : "";
    const today = network === "plan" ? T.stateAt(timeline, "now", where) : null;
    const events = timeline.strikes.flatMap((s) => s.events.map((e) => ({ day: s.day, ...e })))
      .filter((e) => where.day != null && !(where.strike?.day === e.day && where.progress < 1) && e.day <= where.day && where.day < e.done);
    return {
      where, state, today, broken, back, network, events, goods: state.goods,
      caption: T.caption(report, timeline, network, where),
      key: [network, phase, timeline.tracks[network].indexOf(state), timeline.tracks.now.indexOf(today), reached, back.size, events.length, T.caption(report, timeline, network, where)].join("|"),
    };
  }

  #announce(scene) {
    const caption = scene.caption ?? T.stepCaption(this.report, this.timeline, scene.index);
    text(this.ui.caption.querySelector("span"), caption);
    const spoken = `${T.clockText(this.report, this.timeline, scene.where)}: ${caption}`;
    this.ui.strip.setAttribute("aria-valuetext", spoken);
    // While playing, only what costs deliveries is announced; every step is when stepping.
    if (!this.playing || (scene.where.strike?.effect === "loss" && scene.where.progress >= 1)) text(this.ui.say, spoken);
  }

  // ---------------------------------------------------------------- time axis

  #wireStrip() {
    const strip = this.ui.strip;
    const at = (e) => {
      const box = strip.getBoundingClientRect();
      return (e.clientX - box.left - this.pad) / Math.max(1, box.width - 2 * this.pad);
    };
    this.pad = 10;
    let resume = false, held = false;
    strip.addEventListener("pointerdown", (e) => {
      if (e.button !== 0 || !this.timeline) return;
      held = true;
      resume = this.playing;
      this.pause();
      strip.setPointerCapture(e.pointerId);
      this.seek(T.clockAt(this.timeline, at(e)));
    });
    strip.addEventListener("pointermove", (e) => {
      if (held) this.seek(T.clockAt(this.timeline, at(e)));
    });
    const release = () => {
      if (held && resume) this.play();
      held = false;
    };
    strip.addEventListener("pointerup", release);
    strip.addEventListener("pointercancel", release);
    strip.addEventListener("keydown", (e) => {
      const act = {
        ArrowRight: () => this.step(1), ArrowUp: () => this.step(1), ArrowLeft: () => this.step(-1), ArrowDown: () => this.step(-1),
        PageUp: () => (this.pause(), this.seek(this.clock + this.timeline.seconds / 10)), PageDown: () => (this.pause(), this.seek(this.clock - this.timeline.seconds / 10)),
        Home: () => (this.pause(), this.seek(0)), End: () => (this.pause(), this.seek(this.timeline.seconds)),
        " ": () => this.toggle(), Enter: () => this.toggle(),
      }[e.key];
      if (!act || !this.timeline) return;
      e.preventDefault();
      act();
    });
  }

  #drawStrip() {
    const { timeline, ui } = this;
    if (!timeline || !ui.strip.clientWidth) return;
    const W = ui.strip.clientWidth, H = ui.strip.clientHeight, P = this.pad, top = 16, base = H - 17;
    const x = (v) => P + v * (W - 2 * P), y = (v) => base - (v / Math.max(1, timeline.peak)) * (base - top);
    const svg = el("svg", { viewBox: `0 0 ${W} ${H}`, width: W, height: H, "aria-hidden": "true" });
    if (timeline.steps) {
      this.bars = T.profile(timeline).map(([a, b, v]) => el("rect", { class: "area now", x: x(a) + 2, width: Math.max(1, x(b) - x(a) - 4), y: y(v), height: base - y(v), rx: 2 }, svg));
      // Labels are up to 40 pixels wide: on a phone only every second or third step has one.
      const each = Math.ceil(44 / (x(1 / timeline.steps.length) - x(0)));
      timeline.steps.forEach((s, i) => {
        if (i % each) return;
        const middle = { x: x((i + 0.5) / timeline.steps.length), "text-anchor": "middle" };
        el("text", { ...middle, y: H - 4 }, svg).textContent = s.label.replace(/^20/, "’");
        el("text", { ...middle, y: y(s.value) - 4, class: "value" }, svg).textContent = Math.round(s.value).toLocaleString("en-US");
      });
    } else {
      this.bars = null;
      const curves = T.NETWORKS.map((network) => {
        const d = T.profile(timeline, network).reduce((path, [a, b, v]) => `${path}H${x(a)}V${y(v)}H${x(b)}`, `M${x(0)},${base}`);
        el("path", { class: `area ${network}`, d: `${d}V${base}Z` }, svg);
        return d;
      });
      // Where both networks miss the same, both must show: today's line lies on top.
      el("path", { class: "line now", d: curves[0] }, svg);
      let last = -Infinity;
      for (const t of timeline.ticks) {
        const at = x(T.axis(timeline, T.clockOfDay(timeline, t.day)));
        el("line", { class: "tick", x1: at, x2: at, y1: base, y2: base + 4 }, svg);
        const year = timeline.kind === "year";
        if (at - last < (year ? 24 : 16) || (year && at > W - 30)) continue;
        el("text", { x: year ? at + 3 : at, y: H - 4, "text-anchor": year ? "start" : "middle" }, svg).textContent = t.label;
        last = at;
      }
      if (timeline.peak) el("text", { x: P + 9, y: 11 }, svg).textContent = `${timeline.peak.toLocaleString("en-US")} a day`;
      for (const s of timeline.strikes) {
        // The mark of a single event sits where its strike begins on the axis.
        const clock = timeline.kind === "year" ? T.clockOfDay(timeline, s.day) : timeline.segments[1].start;
        const mark = el("circle", { class: `mark ${s.events[0].kind} ${s.effect}`, cx: x(T.axis(timeline, clock)), cy: base, r: s.effect === "loss" ? 4.5 : 2.6 }, svg);
        el("title", {}, mark).textContent = `${timeline.kind === "year" ? `${T.dateOf(s.day, this.report.replay.month_days)}: ` : ""}${s.events.map((e) => e.label).join(" · ")}`;
      }
    }
    el("line", { class: "base", x1: x(0), x2: x(1), y1: base, y2: base }, svg);
    this.headMark = el("g", { class: "head" }, svg);
    el("line", { y1: 2, y2: base + 5 }, this.headMark);
    el("circle", { cy: 6, r: 5 }, this.headMark);
    ui.strip.replaceChildren(svg);
    this.axisX = x;
    const key = {
      year: "Undelivered pallets a day through the year", event: "Undelivered pallets a day from the event to the last repair",
      quarters: `Undelivered pallets a day per event, on average over ${this.report.quarters[0].risk.events} events`, rounds: "Pallet-days lost in an average year, project by project",
    }[timeline.kind];
    ui.key.innerHTML = `${key}${timeline.steps ? "" : ': <span><i class="now"></i>today\'s network</span> <span><i class="plan"></i>with the plan</span>'}`;
    this.#head();
  }

  #head() {
    if (!this.headMark) return;
    const at = T.axis(this.timeline, this.clock);
    this.headMark.setAttribute("transform", `translate(${this.axisX(at).toFixed(1)} 0)`);
    this.ui.strip.setAttribute("aria-valuenow", String(Math.round(at * 100)));
    if (this.bars) this.bars.forEach((b, i) => b.classList.toggle("current", i === T.position(this.timeline, this.clock).index));
  }

  // ---------------------------------------------------------------- canvas

  #colours() {
    const style = getComputedStyle(this.map.root);
    this.colour = Object.fromEntries(["goods", "warn", "typhoon", "quake", "snow", "flood"].map((n) => [n, style.getPropertyValue(`--${n}`).trim()]));
  }

  #resize() {
    const { stage } = this.ui;
    const ratio = Math.min(2, devicePixelRatio || 1), w = stage.clientWidth, h = stage.clientHeight;
    stage.width = Math.round(w * ratio);
    stage.height = Math.round(h * ratio);
    this.ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
  }

  #clear() {
    this.ctx.clearRect(0, 0, this.ui.stage.clientWidth, this.ui.stage.clientHeight);
  }

  #draw(where) {
    this.#clear();
    const { k, x, y } = this.map.view();
    const screen = ([a, b]) => [a * k + x, b * k + y];
    if (this.scene.goods) this.#drawGoods(screen);
    if (where.strike && where.progress < 1) for (const e of where.strike.events) this.#drawHazard(e, where.progress, k, screen);
  }

  /** The goods: dots along every lane that carries any, in the direction they move. */
  #drawGoods(screen) {
    const { ctx, scene, flow } = this;
    const gone = new Set((scene.broken || []).filter((h) => h.type === "failed").map((h) => h.index));
    const slow = scene.state?.degraded ?? new Set();
    ctx.globalAlpha = 0.95;
    scene.goods.forEach((pallets, i) => {
      if (!pallets || gone.has(i)) return;
      let [a, b] = this.map.ends(i).map(screen);
      if (pallets < 0) [a, b] = [b, a];
      const length = Math.hypot(b[0] - a[0], b[1] - a[1]);
      const look = T.dots(pallets, slow.has(i));
      ctx.fillStyle = slow.has(i) ? this.colour.warn : this.colour.goods;
      ctx.beginPath();
      for (const s of T.dotPositions(length, look, flow, i)) {
        const px = a[0] + (b[0] - a[0]) * s, py = a[1] + (b[1] - a[1]) * s;
        ctx.moveTo(px + look.radius, py);
        ctx.arc(px, py, look.radius, 0, 2 * Math.PI);
      }
      ctx.fill();
    });
    ctx.globalAlpha = 1;
  }

  /** An event on its way, on the main map and in the Okinawa inset. */
  #drawHazard(event, progress, k, screen) {
    const { ctx, map } = this;
    const [x0, y0] = screen([map.insetBox.x, map.insetBox.y]);
    const w = map.insetBox.width * k, h = map.insetBox.height * k;
    for (const inset of [false, true]) {
      ctx.save();
      ctx.beginPath();
      if (!inset) ctx.rect(0, 0, this.ui.stage.clientWidth, this.ui.stage.clientHeight);
      ctx.rect(x0, y0, w, h);
      ctx.clip(inset ? "nonzero" : "evenodd");
      this.#hazard(event, progress, k, (lat, lon) => screen(map.project(lat, lon, inset)));
      ctx.restore();
    }
  }

  #hazard({ kind, fp }, progress, k, at) {
    const { ctx } = this;
    const [shape, lat, lon, radius, lat1, lon1] = fp;
    const colour = this.colour[kind === "earthquake" ? "quake" : kind];
    const r = radius * KM * k;
    const ease = 1 - (1 - progress) ** 2;
    ctx.strokeStyle = ctx.fillStyle = colour;
    const disc = (cx, cy, size, alpha) => {
      ctx.globalAlpha = alpha;
      ctx.beginPath();
      ctx.arc(cx, cy, Math.max(0, size), 0, 2 * Math.PI);
      ctx.fill();
    };
    if (shape === "band") {
      // The storm: its swath so far and a turning spiral at its head.
      const a = at(lat, lon), b = at(lat1, lon1);
      const head = [a[0] + (b[0] - a[0]) * progress, a[1] + (b[1] - a[1]) * progress];
      ctx.lineCap = "round";
      ctx.lineWidth = 2 * r;
      ctx.globalAlpha = 0.16;
      ctx.beginPath();
      ctx.moveTo(...a);
      ctx.lineTo(...head);
      ctx.stroke();
      disc(...head, r, 0.18);
      ctx.globalAlpha = 0.9;
      const turn = -this.flow * 5, size = Math.min(r, 46);
      for (let arm = 0; arm < 3; arm++) {
        ctx.lineWidth = Math.max(1.5, size / 13);
        ctx.beginPath();
        for (let i = 0; i <= 22; i++) {
          const s = i / 22, angle = turn + (arm * 2 * Math.PI) / 3 - s * 2.9, d = size * (0.16 + 0.84 * s);
          ctx[i ? "lineTo" : "moveTo"](head[0] + d * Math.cos(angle), head[1] + d * Math.sin(angle));
        }
        ctx.stroke();
      }
      disc(...head, size * 0.13, 1);
      return;
    }
    const [cx, cy] = at(lat, lon);
    if (kind === "earthquake") {
      disc(cx, cy, r * ease, 0.14);
      for (let ring = 0; ring < 4; ring++) {
        const d = ease * 1.25 - ring * 0.2;
        if (d <= 0 || d > 1.05) continue;
        ctx.globalAlpha = 0.95 * (1.1 - d);
        ctx.lineWidth = 2.4;
        ctx.beginPath();
        ctx.arc(cx, cy, d * r, 0, 2 * Math.PI);
        ctx.stroke();
      }
      disc(cx, cy, 4.5, 1);
      return;
    }
    disc(cx, cy, r, 0.2 * ease);
    ctx.save();
    ctx.beginPath();
    ctx.arc(cx, cy, r, 0, 2 * Math.PI);
    ctx.clip();
    if (kind === "snow") {
      for (let i = 0; i < 70; i++) {
        const u = (i * 0.754877) % 1, v = (i * 0.569840 + this.flow * (0.22 + 0.16 * ((i * 0.37) % 1))) % 1;
        disc(cx - r + 2 * r * u + 4 * Math.sin(this.flow * 2 + i), cy - r + 2 * r * v, 1.3 + 1.1 * ((i * 0.61) % 1), Math.min(0.95, 1.6 * progress));
      }
    } else {
      ctx.lineWidth = 1.8;
      for (let ring = 0; ring < 4; ring++) {
        const d = (this.flow * 0.45 + ring / 4) % 1;
        ctx.globalAlpha = 0.9 * (1 - d) * Math.min(1, 2 * progress);
        ctx.beginPath();
        ctx.arc(cx, cy, d * r, 0, 2 * Math.PI);
        ctx.stroke();
      }
    }
    ctx.restore();
  }
}
