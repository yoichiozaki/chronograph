// The engine side of the Constellation demo: runs the network in a worker, as fast as the clock
// asks for and the machine allows, and sends the page what it draws.
//
// The network here is the only one that knows what is on display. The page sends numbered commands.
// They are carried out in their order, and judged by the state of the network, because the page may
// have shown an older one when somebody clicked. A frame tells the whole state and the number of the
// last command in it.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { load } from "../../playground/chronograph.js";
import { Constellation } from "./orbits.js";
import { Network } from "./network.js";

/** Real time per round of work, in ms: commands from the page wait no longer than this. */
const ROUND = 10;
/** Pause between rounds, in ms, when the network keeps up with the clock. */
const REST = 7;
/** The whole route table is sent at most this often, and the curves too, in ms. */
const TABLE = 90;
const CURVES = 40;
/** While the network runs, the branch is compared with the network as it is, and all tables with new ones,
 * this often. */
const COMPARE = 200;
const CHECK = 1000;
/** While the network stands still, the page gets this many versions before and after the one on
 * display. */
const AROUND = 64;

let cg;
let network;
/** The number of the last command that was carried out, and what there is to say about commands since
 * the last frame, with their numbers `n`: `{ gone, target }`, the satellite that was taken out on the
 * way to a city, `null` if there was no way, or `{ missing }`, the number of a version that the line
 * does not have. */
let done = 0;
let answers = [];
let visible = true;
/** The page has drawn the last frame. */
let ready = true;
const sent = { table: 0, curves: 0, compare: 0, check: 0, versions: 0, time: 0, rate: 0 };
let changed = true;
let last = performance.now();
/** What `compared` found last, `undefined` if that does not count any more. */
let comparison;

const now = () => performance.now();
const { port1: wake, port2: bell } = new MessageChannel();
let ringing = false;
/** Runs `round` again after the messages that are waiting, or after a pause. */
function next(pause = 0) {
  if (ringing) return;
  ringing = true;
  if (pause) setTimeout(() => bell.postMessage(0), pause);
  else bell.postMessage(0);
}
wake.onmessage = () => {
  ringing = false;
  try {
    round();
  } catch (error) {
    fail(error);
  }
};

let failed = false;
function fail(error) {
  network = undefined;
  if (!failed) postMessage({ type: "error", message: `${error.name}: ${error.message}` });
  failed = true;
}

function round() {
  if (network === undefined) return;
  const time = now();
  const elapsed = Math.min(120, time - last);
  last = time;
  const working = network.playing && visible;
  if (working) network.tick(elapsed, ROUND);
  if (working && network.live && time - sent.check > CHECK) {
    network.check();
    sent.check = time;
  }
  if (ready && (working || changed) && visible) frame();
  if (working) next(now() - time < ROUND / 2 ? REST : 0);
}

/** What the failures on the branch mean for the cities at the newest versions, or `null`. At rest that is
 * computed for the very versions in the frame. While the network runs it may be COMPARE old, but not older than
 * the last command: whatever that was, it can have changed the source, the mode or the branch. */
function compared(time) {
  if (network.branch === null || !network.live) return null;
  if (comparison === undefined || !network.playing || time - sent.compare > COMPARE) {
    [comparison, sent.compare] = [network.compare(), time];
  }
  return comparison;
}

function frame() {
  const time = now();
  const { line } = network;
  const message = {
    type: "frame",
    done,
    answers,
    time: network.clock,
    version: network.version,
    first: line.first,
    last: line.last,
    live: network.live,
    playing: network.playing,
    speed: network.speed,
    achieved: network.achieved,
    mode: network.mode,
    source: network.sourceCity,
    target: network.target,
    shown: network.shown,
    lines: network.lines.map((l) => ({
      time: l.time,
      oldest: l.oldest,
      begin: l.begin,
      lost: l.failed(l === line ? network.version : l.versionAt(network.clock)),
    })),
    routes: network.routes(),
    outage: network.outage(),
    versions: network.versions,
    kept: network.kept,
    memory: cg.memoryBytes,
    stats: { ...network.stats },
    opened: network.view?.opened ?? null,
    comparison: compared(time),
  };
  if (!network.playing) [message.change, message.around] = [network.change(), network.around(AROUND)];
  const transfer = [];
  if (changed || time - sent.table > TABLE) {
    message.table = network.field();
    message.lost = line.losses.length ? lost(line) : null;
    transfer.push(message.table.latency.buffer, message.table.next.buffer);
    sent.table = time;
  }
  if (changed || time - sent.curves > CURVES) {
    const place = network.targets.indexOf(network.target);
    message.curves = network.lines.map((l) => {
      const { times, values } = (l.aged ?? l).curves[place];
      return { times: times.slice(), values: values.slice() };
    });
    message.activity = [...network.activity];
    sent.curves = time;
  }
  // Versions per second of real time, over about half a second.
  const passed = time - sent.time;
  if (passed > 0 && passed < 1000) sent.rate += ((1000 * (network.versions - sent.versions)) / passed - sent.rate) * Math.min(1, passed / 400);
  else sent.rate = 0;
  [sent.versions, sent.time] = [network.versions, time];
  message.rate = network.playing ? sent.rate : 0;
  message.flashes = new Uint16Array(network.flashes);
  network.flashes.length = 0;
  transfer.push(message.flashes.buffer);
  [changed, ready, answers] = [false, false, []];
  postMessage(message, transfer);
}

/** Which satellites are lost in the version on display (1), by number. */
function lost(line) {
  const out = new Uint8Array(network.net.satellites);
  for (const { satellite } of line.losses.slice(0, line.failed(network.version))) out[satellite] = 1;
  return out;
}

/** They return what there is to say, if anything. */
const commands = {
  async start({ cities, targets, seconds, engine, source, mode, speed, visible: on }) {
    cg = await load(new URL(engine, import.meta.url));
    network = new Network(cg, new Constellation(cities), { source, targets, window: seconds * 1e6, mode });
    network.speed = speed;
    commands.visible({ visible: on });
    postMessage({ type: "ready" });
  },
  play({ playing }) {
    network.playing = playing;
    last = now();
  },
  speed({ speed }) {
    network.speed = speed;
  },
  mode({ mode }) {
    network.setMode(mode);
  },
  source({ source }) {
    network.setSource(source);
  },
  target({ city }) {
    network.setTarget(city);
  },
  /** To a moment, or `by` microseconds further from the one on display. */
  seek({ time, by }) {
    network.seek(time ?? network.clock + by);
  },
  open({ version }) {
    if (!network.open(version)) return { missing: version };
  },
  step({ by }) {
    network.step(by);
  },
  show({ line }) {
    network.show(line);
  },
  lose({ losses }) {
    network.lose(losses);
  },
  /** Takes out the first satellite on the way to the target and goes on. */
  cut() {
    const { target } = network;
    const { path } = network.routes().find(({ city }) => city === target);
    const gone = path.length > 2 ? path[1] : null;
    if (gone !== null) {
      commands.lose({ losses: [{ after: 0, satellite: gone }] });
      commands.play({ playing: true });
    }
    return { gone, target };
  },
  discard() {
    network.discard();
  },
  visible({ visible: on }) {
    visible = on;
    last = now();
  },
  drawn() {
    ready = true;
  },
};

/** The start loads the engine, which takes a while; commands that come before it is done wait for it. */
let started = null;

onmessage = async ({ data }) => {
  try {
    if (data.type === "start") started = commands.start(data);
    await started;
    if (network === undefined) return;
    const answer = data.type === "start" ? undefined : commands[data.type](data);
    if (answer) answers.push({ n: data.n, ...answer });
    // What was drawn is no command: it has no number and changes nothing.
    if (data.n !== undefined) [done, changed, comparison] = [data.n, true, undefined];
    next();
  } catch (error) {
    fail(error);
  }
};
