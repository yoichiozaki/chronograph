// Checks of the Playground's pure logic (site/playground/values.js) under Node.js, against the
// real WebAssembly module where the engine is involved. Run by tests/wasm/smoke.mjs (and so by
// CI), or alone: node tests/wasm/playground.mjs [path/to/chronograph_wasm.wasm]

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { float, Float64, load } from "../../site/playground/chronograph.js";
import { compareValues, edgeKey, formatId, formatNumber, formatValue, parseInteger, parseJson, parseWeight, toNumber } from "../../site/playground/values.js";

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

check("exact distances label, sort and scale without rounding", () => {
  const u64 = 18446744073709551615n;
  const one = cg.create({ edits: [{ op: "add_node", id: "a" }, { op: "add_node", id: "b" }, { op: "add_edge", u: "a", v: "b", weight: 9007199254740993n }] });
  const run = cg.run(one.snapshot, "single_source_shortest_path_length", { source: "a" });
  assert.deepEqual(run, [["a", 0], ["b", 9007199254740993n]]);
  assert.equal(formatNumber(run[1][1]), "9007199254740993");
  const index = cg.call("index", { snapshot: one.snapshot, kind: "shortest_paths", source: "a" });
  const read = cg.call("index_read", { index: index.index });
  assert.equal(formatNumber(new Map(read.distances).get("b")), "9007199254740993");
  // A two-edge path longer than u64::MAX: a 128-bit distance.
  const two = cg.create({ edits: [..."abc"].map((id) => ({ op: "add_node", id })).concat(
    [{ op: "add_edge", u: "a", v: "b", weight: u64 }, { op: "add_edge", u: "b", v: "c", weight: u64 }]) });
  const far = new Map(cg.run(two.snapshot, "single_source_shortest_path_length", { source: "a" }));
  assert.equal(formatNumber(far.get("c")), (2n * u64).toString());
  // Adjacent large values keep their order, mixed with numbers, Float64 and NaN.
  const values = [9007199254740993n, 2.5, NaN, 9007199254740992, 2n * u64, float(3), 9007199254740994n, -1];
  assert.deepEqual([...values].sort(compareValues).map(formatNumber),
    ["-1", "2.5000", "3", "9007199254740992", "9007199254740993", "9007199254740994", (2n * u64).toString(), "NaN"]);
  assert.equal(compareValues(9007199254740993n, 9007199254740992), 1);
  assert.equal(compareValues(9007199254740992n, 9007199254740992), 0);
  assert.equal(toNumber(float(2)), 2);
  assert.equal(formatNumber(0.25), "0.2500");
  assert.equal(formatNumber(12345.678), "1.235e+4");
  cg.release([one.snapshot, two.snapshot], [index.index]);
});
check("attributes of any size display without throwing", () => {
  const attrs = { count: 9007199254740992n, nested: { low: -9223372036854775808n, list: [9007199254740993n, -9007199254740993n] } };
  const s = cg.create({ edits: [{ op: "add_node", id: "x", attrs }, { op: "add_node", id: "y" },
    { op: "add_edge", u: "x", v: "y", weight: 1, attrs: { big: -9007199254740993n } }] });
  const data = cg.content(s.snapshot);
  assert.throws(() => JSON.stringify(data.nodes[0].attrs), TypeError, "JSON.stringify cannot show BigInt");
  assert.equal(formatValue(data.nodes[0].attrs),
    '{"count": 9007199254740992, "nested": {"list": [9007199254740993, -9007199254740993], "low": -9223372036854775808}}');
  assert.equal(formatValue(data.edges[0].attrs), '{"big": -9007199254740993}');
  // An imported copy of the same snapshot displays the same text.
  const copy = cg.call("from_bytes", cg.call("to_bytes", { snapshot: s.snapshot }));
  assert.equal(formatValue(cg.content(copy.snapshot).nodes[0].attrs), formatValue(data.nodes[0].attrs));
  cg.release([s.snapshot, copy.snapshot]);
});
check("edge keys never collide, whatever the node IDs contain", () => {
  const ids = ["a", "b\0c", "a\0b", "c", 'x","y', "x", "y", "\u0000", ""];
  const keys = new Map();
  for (const directed of [true, false]) {
    for (const u of ids) {
      for (const v of ids) {
        const key = edgeKey(u, v, directed);
        const pair = directed || u <= v ? `${u}|${v}` : `${v}|${u}`;
        assert.equal(keys.get(`${directed}:${key}`) ?? pair, pair, `${JSON.stringify([u, v])} collides`);
        keys.set(`${directed}:${key}`, pair);
      }
    }
    assert.notEqual(edgeKey("a", "b\0c", directed), edgeKey("a\0b", "c", directed));
  }
  assert.equal(edgeKey("b", "a", false), edgeKey("a", "b", false));
  assert.notEqual(edgeKey("b", "a", true), edgeKey("a", "b", true));
  // The engine keeps both edges of the issue's graph; their keys stay apart.
  const s = cg.create({ edits: [...["a", "b\0c", "a\0b", "c"].map((id) => ({ op: "add_node", id })),
    { op: "add_edge", u: "a", v: "b\0c", weight: 1 }, { op: "add_edge", u: "a\0b", v: "c", weight: 2 }] });
  const edges = cg.content(s.snapshot).edges;
  assert.equal(new Map(edges.map((e) => [edgeKey(e.u, e.v, true), e.weight])).size, 2);
  cg.release([s.snapshot]);
});
check("IDs in edit descriptions stay visible and never read as edges", () => {
  assert.equal(formatId("Tokyo"), "Tokyo");
  assert.equal(formatId("Shin-Osaka"), "Shin-Osaka");
  assert.equal(formatId("n1"), "n1");
  assert.equal(formatId("a->b"), '"a->b"');
  assert.equal(formatId(" a -> b -> c "), '" a -> b -> c "');
  assert.equal(formatId("b\0c"), '"b\\u0000c"');
  assert.equal(formatId(""), '""');
  assert.equal(formatId("東京"), "東京");
});
console.log(`${checks} playground checks passed`);
