// Tests of the demos' benchmarks (scripts/bench_constellation.mjs, scripts/bench_ontology_studio.mjs):
// a command line that asks for nothing, a repetition that measured nothing and a wrong result end them
// without a report, every result that was timed is among those compared, and the comparisons are not
// part of the timings.
//   node tests/site/demo_benchmarks.mjs [path/to/chronograph_wasm.wasm]

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { load } from "../../site/playground/chronograph.js";
import { Network } from "../../site/demo/constellation/network.js";
import { PRECISION, STEP } from "../../site/demo/constellation/orbits.js";
import * as constellation from "../../scripts/bench_constellation.mjs";
import * as studio from "../../scripts/bench_ontology_studio.mjs";
import { UsageError } from "../../scripts/demo_bench.mjs";

const wasm = process.argv[2] ?? "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm";
const module = await WebAssembly.compile(await readFile(wasm));
const root = fileURLToPath(new URL("../../", import.meta.url));
const out = `${root}build/test-demo-benchmarks`;
let checks = 0;
const check = async (label, fn) => {
  await fn();
  checks += 1;
  console.log(`ok - benchmarks of the demos: ${label}`);
};

/** An engine whose answers pass through `change(op, fields, answer)`, which may return another. */
async function engine(change = () => undefined) {
  const cg = await load(module);
  const call = cg.call.bind(cg);
  cg.call = (op, fields = {}) => {
    const answer = call(op, fields);
    return change(op, fields, answer, call) ?? answer;
  };
  return cg;
}

/** Runs `fn` with an earlier report in the output directory, and nothing on the console: `say` gets what
 * it prints. Returns what is in the directory then, by name. */
async function withReport(fn, say = () => {}) {
  await rm(out, { recursive: true, force: true });
  await mkdir(out, { recursive: true });
  await writeFile(`${out}/runs.json`, "earlier\n");
  const { log, error } = console;
  Object.assign(console, { log: say, error: () => {} });
  try {
    await fn();
  } finally {
    Object.assign(console, { log, error });
  }
  const names = await readdir(out);
  return Object.fromEntries(await Promise.all(names.map(async (name) => [name, await readFile(`${out}/${name}`, "utf8")])));
}

const earlier = { "runs.json": "earlier\n" };

await check("a command line without work is refused, and an earlier report stays", async () => {
  const counts = ["0", "-1", "1.5", "1e3", "seven", ""].map((text) => ["--repetitions", text]);
  const times = ["0", "0.0", "-1", "NaN", "Infinity", "a minute", ""].map((text) => ["--seconds", text]);
  const every = [...counts, ["--repetitions"], ["--repetitions", "--out"], ["--out"], ["--repetition", "3"], ["3"], ["--repetitions", "1", "--repetitions", "2"]];
  for (const [script, { main }, bad] of [
    ["bench_constellation.mjs", constellation, [...every, ...times, ["--seconds"]]],
    ["bench_ontology_studio.mjs", studio, [...every, ["--seconds", "60"]]],
  ]) {
    const kept = await withReport(async () => {
      const says = ([option]) => `(${option} (needs a |is given twice)|unknown argument "${option}")`;
      for (const args of bad) {
        const refused = (error) => error instanceof UsageError && new RegExp(`^${says(args)}`).test(error.message);
        await assert.rejects(main(args, () => assert.fail("it began")), refused, `${script} ${args}`);
      }
      const { status, stdout, stderr } = spawnSync(process.execPath, [`${root}scripts/${script}`, ...bad[0]], { cwd: out, encoding: "utf8" });
      assert.deepEqual([status, stdout], [2, ""]);
      assert.match(stderr, new RegExp(`^${script}: ${says(bad[0])}`));
    });
    assert.deepEqual(kept, earlier);
  }
});

await check("a repetition that measured nothing, or failed, leaves the earlier report", async () => {
  const good = { figures: { "the network flat out, versions per second": 1, b: 2.5 }, compared: 3 };
  for (const { main } of [constellation, studio]) {
    for (const last of [0, -1, NaN, Infinity, undefined]) {
      const results = [good, good, { ...good, figures: { ...good.figures, b: last } }];
      const kept = await withReport(() => assert.rejects(main(["--repetitions", "3", "--wasm", wasm, "--out", out], () => results.shift()), /nothing was measured for "b"/));
      assert.deepEqual(kept, earlier);
    }
    const wrong = () => assert.fail("a wrong result");
    assert.deepEqual(await withReport(() => assert.rejects(main(["--wasm", wasm, "--out", out], wrong), /a wrong result/)), earlier);
  }
  const reports = await withReport(() => constellation.main(["--repetitions", "2", "--seconds", "1.5", "--wasm", wasm, "--out", out], () => good));
  assert.deepEqual(Object.keys(reports), ["runs.json"]);
  const { seconds, compared, runs } = JSON.parse(reports["runs.json"]);
  assert.deepEqual({ seconds, compared, runs }, { seconds: 1.5, compared: 3, runs: [good.figures, good.figures] });
  const { "runs.json": kept, ...other } = await withReport(() => studio.main(["--repetitions", "2", "--wasm", wasm, "--out", out], () => good));
  assert.equal(kept, "earlier\n");
  assert.deepEqual(Object.values(other).map((text) => JSON.parse(text).runs.length), [2]);
});

await check("both print the sample median: of an even number, the mean of the two in the middle", async () => {
  const name = "the network flat out, versions per second";
  for (const [samples, median] of [[[7], 7], [[10, 90], 50], [[90, 10, 20], 20], [[80, 10, 40, 20], 30]]) {
    // The Studio's first repetition is a warm-up.
    for (const [{ main }, before] of [[constellation, []], [studio, [1e6]]]) {
      const values = [...before, ...samples];
      let printed = "";
      const once = () => ({ figures: { [name]: values.shift() }, compared: 1 });
      const reports = await withReport(
        () => main(["--repetitions", String(samples.length), "--wasm", wasm, "--out", out], once),
        (text) => (printed += `${text}\n`),
      );
      const cells = printed.split("\n").find((line) => line.startsWith(`| ${name} |`)).split("|").map((cell) => cell.trim());
      assert.equal(parseFloat(cells[2]), median, printed);
      assert.deepEqual(cells[3].match(/[\d.]+/g).map(Number), [Math.min(...samples), Math.max(...samples)]);
      if (main !== studio.main) continue;
      const { summary } = JSON.parse(Object.entries(reports).find(([file]) => file.startsWith("node-"))[1]);
      assert.equal(summary.find(({ step }) => step === name).median, median);
    }
  }
});

// ---------------------------------------------------------------- Constellation

const WORK = { warmup: 0.3, seconds: 0.3, events: 400, tables: [0, 2], anew: 0.01, past: 11, moments: 4 };
/** The first table, the flat-out run, two tables that follow, one with requests of its own, those computed
 * anew, four moments and the end. */
const TABLES = 11;
const wholeTable = (op, fields) => op === "index_read" && fields.node === undefined;

await check("Constellation compares the tables that it timed, before they are released", async () => {
  const [read, moved, opened] = [new Set(), new Set(), new Set()];
  const modes = ["follow"];
  const cg = await engine((op, fields, answer) => {
    if (wholeTable(op, fields)) read.add(fields.index);
    if (op === "index_at") moved.add(fields.index);
    if (op === "advance") for (const index of fields.indexes) moved.add(index);
    if (op === "as_of") opened.add(answer.snapshot);
    // One that no other follows is the last of its phase, or that of a version of the past.
    if (op !== "release" || modes.at(-1) === "recompute") return;
    for (const index of fields.indexes) assert.ok(read.has(index) || moved.has(index), "a table is released unread");
  });
  const { setMode } = Network.prototype;
  Network.prototype.setMode = function (mode) {
    assert.ok(read.has(this.main.table), `the table before the mode ${mode} is unread`);
    setMode.call(this, mode);
    modes.push(mode);
  };
  let result;
  try {
    result = constellation.measure(cg, WORK);
  } finally {
    Network.prototype.setMode = setMode;
  }
  assert.deepEqual(modes, ["follow", "recompute", "follow"]);
  assert.deepEqual([result.compared, read.size, opened.size], [TABLES, TABLES, WORK.moments]);
  for (const [name, value] of Object.entries(result.figures)) assert.ok(Number.isFinite(value) && value > 0, name);
});

await check("its median of the versions that it opened is that of their times", async () => {
  // Only opening one takes any time on this clock, and always another.
  const times = [80, 10, 40, 20];
  let time = 0;
  const cg = await engine((op) => void (op === "as_of" && (time += times.shift())));
  const network = constellation.measure(cg, WORK, () => (time += 1e-6)).figures;
  const figures = Object.fromEntries(Object.entries(network).map(([name, value]) => [name, Math.round(1000 * value) / 1000]));
  assert.equal(times.length, 0);
  assert.deepEqual([figures["open a version of the past, ms (median of 4)"], figures["the same, slowest of 4"]], [30, 80]);
  assert.equal(figures["open it and compute its routes, ms (median of 4)"], 30);
});

await check("a wrong latency or route in any of these tables ends Constellation's run", async () => {
  for (let k = 0; k < TABLES; k++) {
    let reads = 0;
    const cg = await engine((op, fields, answer) => {
      if (!wholeTable(op, fields) || reads++ !== k) return;
      const i = 1234 + k;
      if (k % 2) answer.distances[i][1] += PRECISION;
      else answer.tree[i][1] = answer.tree[i + 1][0];
    });
    assert.throws(() => constellation.measure(cg, WORK), k % 2 ? / at \d+ µs from .* instead of \d+ µs$/ : /: the route of /, `table ${k}`);
  }
});

await check("a wrong version of the past, or the table of another one, ends Constellation's run", async () => {
  // As the engine would answer if it opened the version of a moment before.
  const early = await engine((op, fields, answer, call) => {
    if (op === "as_of") return call(op, { ...fields, time: Math.max(0, fields.time - STEP) });
  });
  assert.throws(() => constellation.measure(early, WORK), /^Error: the version of the past at \d+ µs: the version of \d+ µs instead of \d+ µs$/);
  // The version is right, the table that of the newest one.
  let opened = -1;
  let head;
  const other = await engine((op, fields, answer, call) => {
    if (op === "advance") head = answer.snapshot;
    if (op === "as_of") opened = answer.snapshot;
    if (op === "index" && fields.snapshot === opened) return call(op, { ...fields, snapshot: head });
  });
  assert.throws(() => constellation.measure(other, WORK), /^Error: the version of the past at \d+ µs: /);
  // A lost event: the tables fit the versions, which are not those of the network.
  let requests = 0;
  const lossy = await load(module);
  const call = lossy.call.bind(lossy);
  lossy.call = (op, fields) => {
    if (op !== "advance" || ++requests !== 3) return call(op, fields);
    const commits = fields.commits.with(7, { ...fields.commits[7], edits: [] });
    return call(op, { ...fields, commits });
  };
  assert.throws(() => constellation.measure(lossy, WORK), /^Error: the network flat out: other links than at that moment$/);
});

// ---------------------------------------------------------------- Ontology Studio

await check("the Ontology Studio's benchmark compares whole results, with the fresh indexes that it timed", async () => {
  let change = () => undefined;
  const cg = await engine((...request) => change(...request));
  const done = studio.run(cg);
  for (const [name, value] of Object.entries(done.figures)) assert.ok(Number.isFinite(value) && value > 0, name);
  const [integrated, , , accepted] = done.versions;
  const [fresh, freshShacl, rebuilt] = [integrated[2].reasoner, integrated[2].validator, accepted[2].reasoner].map(({ index }) => index);

  const reads = [];
  change = (op, { index, query }) => void (op === "index_read" && reads.push([index, query]));
  assert.equal(studio.verify(cg, done), 3 * done.versions.length);
  for (const index of [fresh, freshShacl, rebuilt]) assert.ok(reads.some(([read]) => read === index), "an index that was timed");
  for (const [what, record] of done.versions) {
    for (const kind of ["reasoner", "validator", "alignment"]) assert.ok(reads.some(([read]) => read === record[kind].index), `${what}: ${kind}`);
  }

  // The same numbers of results, one of them another: on each side of each comparison.
  const spoil = (answer) => {
    const list = answer.triples ?? answer.classes ?? answer.inconsistencies ?? answer.results ?? answer.rows;
    if (list.length === 0) list.push("another");
    else if (Array.isArray(list[0])) list[0] = list[0].with(-1, "another");
    else if (typeof list[0] === "string") list[0] = "another";
    else list[0] = { ...list[0], [Object.keys(list[0])[0]]: "another" };
  };
  for (const version of done.versions) {
    for (let k = 0; k < reads.length / done.versions.length; k++) {
      let read = 0;
      change = (op, fields, answer) => void (op === "index_read" && read++ === k && spoil(answer));
      const verify = () => studio.verify(cg, { ...done, versions: [version] });
      assert.throws(verify, new RegExp(`^Error: ${version[0]}: the .* and a fresh one differ in their `), `read ${k}`);
    }
  }
  // Everything that a validation result says counts, and how often it occurs.
  const fields = ["focus_node", "path", "value", "source_shape", "constraint_component", "severity", "messages", "source_constraint"];
  const results = cg.call("index_read", { index: freshShacl }).results;
  assert.deepEqual(Object.keys(results[0]).sort(), [...fields].sort());
  for (const [what, spoiled] of [
    ...fields.map((field) => [field, results.with(3, { ...results[3], [field]: field === "messages" ? ["another"] : "another" })]),
    ["multiplicity", results.with(3, results[4])],
  ]) {
    change = (op, { index }, answer) => void (op === "index_read" && index === freshShacl && (answer.results = spoiled));
    assert.throws(() => studio.verify(cg, done), /the integrated version: the validator .* in their validation results/, what);
  }
});

await check("the standing query is compared as a table, with its columns and rows in their order", async () => {
  let change = () => undefined;
  const cg = await engine((...request) => change(...request));
  const done = studio.run(cg);
  const once = () => ({ figures: done.figures, compared: studio.verify(cg, done) });
  const main = () => studio.main(["--repetitions", "1", "--wasm", wasm, "--out", out], once);
  const swap = (rows) => ([rows[7], rows[8]] = [rows[8], rows[7]]);
  for (const [question, spoil] of [
    ["columns", ({ columns }) => columns.reverse()],
    ["rows of the standing query", ({ rows }) => rows.reverse()],
    ["rows of the standing query", ({ rows }) => swap(rows)],
  ]) {
    // The index that followed is read first, then the fresh one.
    for (const side of [0, 1]) {
      let reads = 0;
      change = (op, fields, answer) => void (op === "index_read" && answer.columns && reads++ === side && spoil(answer));
      const differ = new RegExp(`^Error: the integrated version: the alignment .* and a fresh one differ in their ${question}: `);
      assert.deepEqual(await withReport(() => assert.rejects(main, differ)), earlier);
    }
  }
  // Triples, classes and validation results have no order.
  const followed = new Set(done.versions.flatMap(([, { reasoner, validator }]) => [reasoner.index, validator.index]));
  let reversed = 0;
  change = (op, { index }, answer) => {
    if (op !== "index_read" || !followed.has(index)) return;
    (answer.triples ?? answer.classes ?? answer.inconsistencies ?? answer.results).reverse();
    reversed++;
  };
  assert.deepEqual([studio.verify(cg, done), reversed], [3 * done.versions.length, 5 * done.versions.length]);
});

// ---------------------------------------------------------------- the clock

await check("comparing the results is not part of any figure", async () => {
  // A clock that only the engine's operations move. Those that compare results take long in one of two
  // runs, whose figures are the same all the same.
  const timed = async (measure, compares) => {
    const figures = [];
    for (const cost of [1, 1e6]) {
      let time = 0;
      const kinds = new Map();
      const cg = await engine((op, fields, answer) => {
        if (op === "index" || op === "index_at") kinds.set(answer.index, answer.kind);
        time += compares(op, fields, kinds.get(fields.index)) ? cost : 1;
      });
      figures.push(measure(cg, () => time).figures);
    }
    assert.deepEqual(figures[0], figures[1]);
  };
  await timed((cg, now) => constellation.measure(cg, WORK, now), (op, fields) => ["info", "content"].includes(op) || wholeTable(op, fields));
  await timed(studio.measure, (op, fields, kind) => op === "index_read" && ["reasoner", "shacl"].includes(kind));
});

await check("a run of the scripts writes what it measured", async () => {
  const small = (cg) => constellation.measure(cg, WORK);
  const { "runs.json": text } = await withReport(() => constellation.main(["--repetitions", "1", "--wasm", wasm, "--out", out], small));
  const { compared, runs } = JSON.parse(text);
  assert.equal(compared, TABLES);
  assert.ok(runs[0]["the network flat out, versions per second"] > 100);
});

await rm(out, { recursive: true, force: true });
console.log(`all ${checks} checks passed`);
