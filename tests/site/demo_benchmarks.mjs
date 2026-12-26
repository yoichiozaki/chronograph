// Tests of the demos' benchmarks (scripts/bench_constellation.mjs, scripts/bench_ontology_studio.mjs):
// a command line that asks for nothing and a repetition that measured nothing end them without a report.
//   node tests/site/demo_benchmarks.mjs [path/to/chronograph_wasm.wasm]

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import * as constellation from "../../scripts/bench_constellation.mjs";
import * as studio from "../../scripts/bench_ontology_studio.mjs";
import { UsageError } from "../../scripts/demo_bench.mjs";

const wasm = process.argv[2] ?? "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm";
const root = fileURLToPath(new URL("../../", import.meta.url));
const out = `${root}build/test-demo-benchmarks`;
let checks = 0;
const check = async (label, fn) => {
  await fn();
  checks += 1;
  console.log(`ok - benchmarks of the demos: ${label}`);
};

/** Runs `fn` with an earlier report in the output directory, and nothing on the console. Returns what is
 * in the directory then, by name. */
async function withReport(fn) {
  await rm(out, { recursive: true, force: true });
  await mkdir(out, { recursive: true });
  await writeFile(`${out}/runs.json`, "earlier\n");
  const { log, error } = console;
  Object.assign(console, { log: () => {}, error: () => {} });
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
  const good = { figures: { "the network flat out, versions per second": 1, b: 2.5 } };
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
  const { seconds, runs } = JSON.parse(reports["runs.json"]);
  assert.deepEqual({ seconds, runs }, { seconds: 1.5, runs: [good.figures, good.figures] });
  const { "runs.json": kept, ...other } = await withReport(() => studio.main(["--repetitions", "2", "--wasm", wasm, "--out", out], () => good));
  assert.equal(kept, "earlier\n");
  assert.deepEqual(Object.values(other).map((text) => JSON.parse(text).runs.length), [2]);
});

await check("a run of the scripts writes what it measured", async () => {
  const work = { warmup: 0.3, seconds: 0.3, events: 400, tables: [0, 2], anew: 0.01, past: 11, moments: 4 };
  const small = (cg) => constellation.measure(cg, work);
  const { "runs.json": text } = await withReport(() => constellation.main(["--repetitions", "1", "--wasm", wasm, "--out", out], small));
  assert.ok(JSON.parse(text).runs[0]["the network flat out, versions per second"] > 100);
});

await rm(out, { recursive: true, force: true });
console.log(`all ${checks} checks passed`);
