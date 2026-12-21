// Checks of the Playground's pure logic (site/playground/values.js) under Node.js, against the
// real WebAssembly module where the engine is involved. Run by tests/wasm/smoke.mjs (and so by
// CI), or alone: node tests/wasm/playground.mjs [path/to/chronograph_wasm.wasm]

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { float, Float64, load } from "../../site/playground/chronograph.js";
import { formatValue, parseInteger, parseJson, parseWeight } from "../../site/playground/values.js";

const path = process.argv[2] ?? "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm";
const cg = await load(await readFile(path));
let checks = 0;
const check = (label, fn) => {
  fn();
  checks += 1;
  console.log(`ok - playground: ${label}`);
};

check("integers typed into forms are not rounded", () => {
  const limit = 2n ** 53n + 1n;
  for (const value of [limit, -limit, 2n ** 63n - 1n, -(2n ** 63n)]) {
    assert.equal(parseInteger(value.toString()), value);
  }
  assert.equal(parseInteger(" 9007199254740991 "), 9007199254740991);
  assert.equal(parseInteger("-12"), -12);
  assert.equal(parseWeight("18446744073709551615"), 18446744073709551615n);
  for (const bad of ["", "1.5", "1e3", "0x10", "--1", "9007199254740993n"]) {
    assert.throws(() => parseInteger(bad), /must be an integer/, bad);
  }
  assert.throws(() => parseWeight("-1"), /nonnegative/);
});

check("timestamps beyond 2^53 reach the engine exactly", () => {
  for (const text of ["9007199254740993", "-9007199254740993", "9223372036854775807", "-9223372036854775808"]) {
    const root = cg.create({ message: "empty" });
    const v = cg.commit(root.snapshot, [], "t", parseInteger(text, "the timestamp"));
    assert.equal(v.timestamp, BigInt(text));
    assert.equal(cg.history(v.snapshot).at(-1).timestamp, BigInt(text));
    const back = cg.call("from_bytes", cg.call("to_bytes", { snapshot: v.snapshot }));
    assert.equal(back.timestamp, BigInt(text));
    cg.release([root.snapshot, v.snapshot, back.snapshot]);
  }
  // Outside the signed 64-bit range the engine refuses the commit (nothing is created).
  const root = cg.create({ message: "empty" });
  const before = cg.call("handles").snapshots;
  assert.throws(() => cg.commit(root.snapshot, [], "t", parseInteger("9223372036854775808")), (e) => e.name === "RequestError");
  assert.equal(cg.call("handles").snapshots, before);
  cg.release([root.snapshot]);
});

check("JSON typed into forms keeps integers exact and floats floats", () => {
  const parsed = parseJson('{"a": 9007199254740992, "b": 9007199254740993, "n": [-9223372036854775808, 1.0, 2.5, 1e2, -0.0, 7], "s": "\\u00e9\\"x", "t": true, "z": null}');
  assert.deepEqual(parsed, {
    a: 9007199254740992n, b: 9007199254740993n,
    n: [-9223372036854775808n, float(1), 2.5, float(100), -0, 7],
    s: 'é"x', t: true, z: null,
  });
  assert.ok(Object.is(parsed.n[4], -0));
  assert.deepEqual(parseJson("12"), 12);
  assert.deepEqual(parseJson(' [ ] '), []);
  const proto = parseJson('{"__proto__": 1}');
  assert.equal(Object.getPrototypeOf(proto), Object.prototype);
  assert.deepEqual(Object.keys(proto), ["__proto__"]);
  for (const bad of ["", "{", "[1,]", '{"a":1,"a":2}', "01", "1.", "NaN", "'a'", "1e400", '"\\x"', "[1] 2", '"a\nb"']) {
    assert.throws(() => parseJson(bad), SyntaxError, bad);
  }
  // Adjacent large integers stay distinct in the engine, and integral floats stay floats.
  const { z, ...valid } = parsed;
  assert.equal(z, null);
  const s = cg.create({ edits: [{ op: "add_node", id: "x", attrs: valid }] });
  const attrs = cg.content(s.snapshot).nodes[0].attrs;
  assert.equal(attrs.a, 9007199254740992n);
  assert.equal(attrs.b, 9007199254740993n);
  assert.equal(attrs.n[0], -9223372036854775808n);
  const asFloat = cg.create({ edits: [{ op: "add_node", id: "x", attrs: parseJson('{"v": 1.0}') }] });
  const asInt = cg.create({ edits: [{ op: "add_node", id: "x", attrs: parseJson('{"v": 1}') }] });
  assert.notEqual(asFloat.digest, asInt.digest);
  assert.equal(asFloat.digest, cg.create({ edits: [{ op: "add_node", id: "x", attrs: { v: float(1) } }] }).digest);
  // A value outside the 64-bit attribute range is refused before anything is committed.
  assert.throws(() => cg.create({ edits: [{ op: "add_node", id: "x", attrs: parseJson('{"v": 9223372036854775808}') }] }), (e) => e.name === "RequestError");
});

check("staged values display exactly", () => {
  assert.equal(formatValue(parseJson('{"count": 9007199254740993, "f": 1.0, "l": [2.5, -0.0, "x"]}')),
    '{"count": 9007199254740993, "f": 1.0, "l": [2.5, -0.0, "x"]}');
  assert.equal(formatValue(new Float64(1e21)), "1e+21");
  assert.equal(formatValue([NaN, Infinity, -Infinity, null, true]), "[NaN, Infinity, -Infinity, null, true]");
});

console.log(`${checks} playground checks passed`);
