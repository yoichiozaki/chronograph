// Checks of the Playground's pure logic (values.js, algorithms.js, drawing.js and staging.js in
// site/playground) under Node.js, against the real WebAssembly module where the engine is involved.
// Run by tests/wasm/smoke.mjs (and so by CI), or alone:
//   node tests/wasm/playground.mjs [path/to/chronograph_wasm.wasm]

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { Worker } from "node:worker_threads";
import { graphsIn, lacksAnother, nodeValues, pathEdges, template, visualize, visualizeRows } from "../../site/playground/algorithms.js";
import { decode, encode, float, Float64, load } from "../../site/playground/chronograph.js";
import { APART, ARROW, edgeShape, freeAngle, freePlace, loopShape } from "../../site/playground/drawing.js";
import { Engine } from "../../site/playground/engine.js";
import { chooseNodes, indexFound, indexName, markIndex } from "../../site/playground/indexes.js";
import { decisions, withChoices } from "../../site/playground/merging.js";
import { changeOf, describeEdit, freeKey, replay } from "../../site/playground/staging.js";
import { compareValues, edgeKey, fieldText, formatBound, formatCell, formatId, formatNumber, formatPretty, formatValue, largestFirst, parseInteger, parseJson, parseWeight, readText, sameValue, toNumber, truncate, wellFormed } from "../../site/playground/values.js";

const path = process.argv[2] ?? "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm";
const cg = await load(await readFile(path));
let checks = 0;
const check = (label, fn) => {
  fn();
  checks += 1;
  console.log(`ok - playground: ${label}`);
};
/** A sequence of whole numbers below `n` that is the same in every run. */
const random = (state) => (n) => {
  state = (state * 1103515245 + 12345) % 2 ** 31;
  return Math.floor((state / 2 ** 31) * n);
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
  for (const bad of ["", "{", "[1,]", '{"a":1,"a":2}', "01", "1.", "'a'", "1e400", '"\\x"', "[1] 2", '"a\nb"',
    '{"k": "\\ud800"}', '{"\\ud800": 1}', '"\\udfff"', '"\\udc00\\ud800"', '"\ud800"',
    "nan", "-NaN", "Infinity1", "+Infinity", "- Infinity", "inf", "{NaN: 1}", "NaN()", "NaN(0x1)", "NaN(7ff8000000000001)", "NaN(0x7ff8000000000001", "NaN(0x7ff0000000000000)", "NaN(0x3ff0000000000000)"]) {
    assert.throws(() => parseJson(bad), SyntaxError, bad);
  }
  assert.throws(() => parseJson('{"k": "\\ud800"}'), /half of a character.* 6/, "with the place where the string starts");
  assert.equal(parseJson('"\\ud83d\\ude00"'), "😀");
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

check("what is shown can be entered: every value reads back as itself", () => {
  const nan = Float64.fromBits("0xfff8000000000001");
  assert.deepEqual(parseJson("[NaN, Infinity, -Infinity, -0.0, NaN(0xfff8000000000001), NaN(0xFFF8000000000001), NaN(0x7ff8000000000000)]"), [NaN, Infinity, -Infinity, -0, nan, nan, NaN]);
  const next = random(7);
  const bits = () => Array.from({ length: 16 }, () => next(16).toString(16)).join("");
  const special = ["0x7ff8000000000000", "0xfff8000000000000", "0x7ff0000000000001", "0x7ff0000000000000", "0xfff0000000000000", "0x8000000000000000", "0x0000000000000000", "0x0000000000000001", "0x7fefffffffffffff", "0x4340000000000001"];
  const texts = ["", " ", '"', "\\", "\n", "\u200b", "e\u0301", "NaN", "Infinity", "$int", "$float", "$map", "__proto__", "constructor", "1.0", "\u{1f600}", "a  b"];
  /** A value as the engine returns it, without a map or list deeper than three. */
  const any = (depth) => {
    switch (next(depth < 3 ? 9 : 7)) {
      case 0: return decode({ $float: special[next(special.length)] });
      case 1: return decode({ $float: `0x${bits()}` });
      case 2: return decode({ $float: `0x${next(2) ? "7" : "f"}ff${bits().slice(3)}` });
      case 3: return parseInteger(BigInt.asIntN(64, BigInt(`0x${bits()}`) >> BigInt(next(64))).toString());
      case 4: return next(2) === 1;
      case 5: return next(100) / 8;
      case 6: return texts[next(texts.length)];
      case 7: return Array.from({ length: next(4) }, () => any(depth + 1));
      default: return Object.fromEntries(Array.from({ length: next(4) }, () => [texts[next(texts.length)], any(depth + 1)]));
    }
  };
  const wire = (value) => JSON.stringify(encode(value));
  for (let i = 0; i < 4000; i++) {
    const value = any(0);
    for (const text of [formatValue(value), formatPretty(value, 20)]) assert.equal(wire(parseJson(text)), wire(value), text);
    const other = any(0);
    assert.equal(sameValue(value, parseJson(formatValue(value))), true);
    assert.equal(sameValue(value, other), wire(value) === wire(other), `${formatValue(value)} and ${formatValue(other)}`);
  }
  assert.ok(sameValue({ a: 1, b: { c: 2, d: [] } }, { b: { d: [], c: 2 }, a: 1 }) && !sameValue({ a: 1 }, { a: float(1) }) && !sameValue([1, 2], [2, 1]) && !sameValue({}, []) && !sameValue({ a: null }, { b: null }));
  // Into the engine and back: the same bits.
  const attrs = parseJson('{"a": NaN(0xfff8000000000001), "b": [-Infinity, {"c": NaN, "d": -0.0}], "e": Infinity, "f": 1.0, "g": 1}');
  const s = cg.create({ edits: [{ op: "add_node", id: "x", attrs }] });
  assert.equal(formatValue(cg.call("content", { snapshot: s.snapshot, typed: true }).nodes[0].attrs), formatValue(attrs));
  cg.release([s.snapshot]);
});

check("results show every value as it is", () => {
  // As a snapshot from Python or Rust brings them: through its bytes.
  const attrs = { pos: Infinity, neg: -Infinity, m0: -0, zero: float(0), one: float(1), int: 1, big: 2n ** 60n, nan: NaN, odd: Float64.fromBits("0xfff8000000000001"), list: [-Infinity, [null, -0, float(2)]] };
  const made = cg.create({ edits: [{ op: "add_node", id: "a", attrs }] });
  const { snapshot } = cg.call("from_bytes", cg.call("to_bytes", { snapshot: made.snapshot }));
  const exact = '{"big": 1152921504606846976, "int": 1, "list": [-Infinity, [null, -0.0, 2.0]], "m0": -0.0, "nan": NaN, "neg": -Infinity, "odd": NaN(0xfff8000000000001), "one": 1.0, "pos": Infinity, "zero": 0.0}';
  assert.equal(formatValue(cg.call("content", { snapshot, typed: true }).nodes[0].attrs), exact);
  const query = "MATCH (n) RETURN n.pos, n.neg, n.m0, n.unknown, n.one, n.int, n.odd, n.list, properties(n)";
  const { rows } = cg.call("query", { snapshot, query, typed: true });
  assert.deepEqual(rows[0].map(formatCell), ["Infinity", "-Infinity", "-0.0", "null", "1.0", "1", "NaN(0xfff8000000000001)", "[-Infinity, [null, -0.0, 2.0]]", exact]);
  cg.release([made.snapshot, snapshot]);
  // A string never looks like another value, nor like another string.
  const values = [null, "null", true, "true", 42, "42", "-1", -1, NaN, "NaN", Infinity, "Infinity", "-Infinity", [], "[]", {}, "{}", float(1), "1.0", 1, "", " ", "x", " x ", '"x"', "A\nB", "AB", "A\\nB", "\u00e9", "e\u0301", "a b", "a  b", "a\u00a0b", "a\u200bb", "1:5", "1e5", 100000];
  const texts = values.map(formatCell);
  assert.equal(new Set(texts).size, values.length, texts.join(" | "));
  assert.deepEqual([formatCell("Shin-Osaka"), formatCell("New York"), formatCell("1:5")], ["Shin-Osaka", "New York", "1:5"]);
});

check("a query marks the nodes and edges that it returns, and no text that equals an ID", () => {
  const { snapshot } = cg.create({ directed: true, edits: [{ op: "add_node", id: "hub" }, { op: "add_node", id: "x", attrs: { kind: "hub", pair: ["x", "hub"] } }, { op: "add_node", id: "y" },
    { op: "add_edge", u: "y", v: "x", weight: 1 }, { op: "add_edge", u: "x", v: "hub", weight: 2 }] });
  const marked = (what, directed = true) => {
    // The one match is y, x, hub.
    const result = cg.call("query", { snapshot, query: `MATCH (a)-[r]->(b)-[q]->(c) RETURN ${what}`, typed: true });
    const { nodes, edges } = visualizeRows(result, { directed });
    return [...nodes, ...edges].sort().join(" ");
  };
  for (const [what, expected] of [
    ["b.kind, b.pair, 'y', ['y', 'x'], properties(b)", ""],
    ["b.kind, id(b)", "x"],
    ["null, a, collect(c)", "hub y"],
    ["[id(a), b]", "x y"],
    ["r, b.pair", '["y","x"]'],
    ["collect([r, q])", '["x","hub"] ["y","x"]'],
  ]) assert.equal(marked(what), expected, what);
  assert.equal(marked("r", false), '["x","y"]', "an undirected edge has one name");
  cg.release([snapshot]);
});

check("long results break into lines and are cut with a note", () => {
  const result = { status: "optimal", value: "2/1", flows: [[["Tokyo", "Shinagawa", "1/1"], ["Shinagawa", "Shin-Yokohama", "1/2"]], []], bounds: [-Infinity, -0, 2n ** 70n, float(3)], none: {} };
  const text = formatPretty(result);
  assert.equal(text, `{
  "status": "optimal",
  "value": "2/1",
  "flows": [
    [["Tokyo", "Shinagawa", "1/1"], ["Shinagawa", "Shin-Yokohama", "1/2"]],
    []
  ],
  "bounds": [-Infinity, -0.0, 1180591620717411303424, 3.0],
  "none": {}
}`);
  assert.equal(formatPretty([1, 2]), "[1, 2]");
  const flows = parseJson(text.replace(/^ {2}"bounds.*\n/m, "")).flows;
  assert.deepEqual(flows, result.flows);
  assert.equal(truncate("abcdef", 6), "abcdef");
  assert.equal(truncate("abcdef", 4), "abcd… (2 more characters)");
  assert.equal(truncate("abc\u{1f600}d", 4), "abc… (3 more characters)", "no half characters");
});

check("exact distances label, sort and scale without rounding", () => {
  const u64 = 18446744073709551615n;
  const one = cg.create({ edits: [{ op: "add_node", id: "a" }, { op: "add_node", id: "b" }, { op: "add_edge", u: "a", v: "b", weight: 9007199254740993n }] });
  const run = cg.run(one.snapshot, "single_source_shortest_path_length", { node: "a" });
  assert.deepEqual(run, [["a", 0], ["b", 9007199254740993n]]);
  assert.equal(formatNumber(run[1][1]), "9007199254740993");
  const index = cg.call("index", { snapshot: one.snapshot, kind: "shortest_paths", source: "a" });
  const read = cg.call("index_read", { index: index.index });
  assert.equal(formatNumber(new Map(read.distances).get("b")), "9007199254740993");
  // A two-edge path longer than u64::MAX: a 128-bit distance.
  const two = cg.create({ edits: [..."abc"].map((id) => ({ op: "add_node", id })).concat(
    [{ op: "add_edge", u: "a", v: "b", weight: u64 }, { op: "add_edge", u: "b", v: "c", weight: u64 }]) });
  const far = new Map(cg.run(two.snapshot, "single_source_shortest_path_length", { node: "a" }));
  assert.equal(formatNumber(far.get("c")), (2n * u64).toString());
  // Adjacent large values keep their order, mixed with numbers, Float64 and NaN.
  const values = [9007199254740993n, 2.5, NaN, 9007199254740992, 2n * u64, float(3), 9007199254740994n, -1];
  assert.deepEqual([...values].sort(compareValues).map(formatNumber),
    ["-1", "2.5000", "3", "9007199254740992", "9007199254740993", "9007199254740994", (2n * u64).toString(), "NaN"]);
  assert.deepEqual([...values].sort(largestFirst).map(formatNumber),
    [(2n * u64).toString(), "9007199254740994", "9007199254740993", "9007199254740992", "3", "2.5000", "-1", "NaN"], "no table of the largest values begins with NaN");
  assert.equal(compareValues(9007199254740993n, 9007199254740992), 1);
  assert.equal(compareValues(9007199254740992n, 9007199254740992), 0);
  assert.equal(toNumber(float(2)), 2);
  assert.equal(formatNumber(0.25), "0.2500");
  assert.equal(formatNumber(12345.678), "1.235e+4");
  cg.release([one.snapshot, two.snapshot], [index.index]);
});
check("a guaranteed bound is never shown smaller than it is", () => {
  assert.deepEqual([1.004e-5, 1.006e-5, 1.01e-5, 1e-5, 9.991e-10, 0.25, 0].map(formatBound), ["1.01e-5", "1.01e-5", "1.01e-5", "1.00e-5", "1.00e-9", "2.50e-1", "0.00e+0"]);
  const next = random(690);
  for (let i = 0; i < 5000; i++) {
    const x = (1 + (9 * next(2 ** 30)) / 2 ** 30) * 10 ** -next(300);
    const shown = Number(formatBound(x));
    assert.ok(shown >= x && shown <= 1.0101 * x, `${x} as ${formatBound(x)}`);
  }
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
check("a field names every string, and shows each in a form that can be entered", () => {
  const plain = ["Tokyo", "Shin-Osaka", "New York", "a->b", "null", "42", "{}", "\\n", "it's", 'say "hi"', "東京", "\u00e9", "\u{1f600}"];
  const quoted = [["", '""'], [" x ", '" x "'], ["x ", '"x "'], ["A\nB", '"A\\nB"'], ["A\rB", '"A\\rB"'], ["\t", '"\\t"'], ['"x"', '"\\"x\\""'], ["a  b", '"a \\u0020b"'],
    ["a\u00a0b", '"a\\u00a0b"'], ["\u200b", '"\\u200b"'], ["e\u0301", '"e\\u0301"'], ["\ud800", '"\\ud800"']];
  for (const text of plain) assert.equal(fieldText(text), text);
  for (const [text, shown] of quoted) assert.equal(fieldText(text), shown);
  // Whatever is entered stands for itself, and what is shown for the string that it names.
  for (const text of [...plain, " x ", "a  b", "  "]) assert.equal(readText(text), text);
  const letters = ["a", " ", '"', "\\", "\n", "\u0301", "e", "\u200b", "\ud83d", "\ude00", "{", "0"];
  const all = [""];
  for (let i = 0; all.length < 3000; i++) all.push(...letters.map((c) => all[i] + c));
  assert.ok(all.every((text) => readText(fieldText(text)) === text));
  assert.equal(new Set(all.map(fieldText)).size, new Set(all).size);
  for (const bad of ['"', '"a', '"a" ', '"x"@en', '"a\nb"']) assert.throws(() => readText(bad, "Key"), (e) => e.message.startsWith("Key: ") && readText(e.message.match(/write (".*") for/)[1]) === bad);
});
check("a name with half of a character is refused before it is staged", () => {
  for (const name of ["", "東京", "\u{1f600}"]) assert.equal(wellFormed(name), name);
  for (const half of ["\ud83d", "x\ude00", "\ude00\ud83d"]) assert.throws(() => wellFormed(half, "ID"), (e) => /^ID: ".*" has half of a character/.test(e.message) && e.message.includes(fieldText(half)));
});
check("a new node gets a free place, as close as there is one", () => {
  const start = { x: 100, y: -40 };
  assert.deepEqual(freePlace(start, []), start);
  assert.deepEqual(freePlace(start, [{ x: 171, y: -40 }, { x: 100, y: 1 }]), start);
  const apart = (p, q) => Math.hypot((p.x - q.x) / APART.x, (p.y - q.y) / APART.y);
  const next = random(3);
  for (const others of [0, 40]) {
    const taken = Array.from({ length: others }, () => ({ x: start.x + next(600) - 300, y: start.y + next(600) - 300 }));
    for (let i = 0; i < 60; i++) {
      const p = freePlace(start, taken);
      assert.ok(taken.every((q) => apart(p, q) >= 1));
      // Nothing closer to the start was free, but for the gaps between the points that are tried.
      for (let far = 0; far < Math.hypot(p.x - start.x, p.y - start.y) - 25; far += 10) {
        const ring = Array.from({ length: 36 }, (_, j) => ({ x: start.x + far * Math.cos(j / 5.73), y: start.y + far * Math.sin(j / 5.73) }));
        assert.ok(ring.every((q) => taken.some((o) => apart(q, o) < 1.3)), `${i} at ${far}`);
      }
      taken.push(p);
    }
  }
  assert.ok(Number.isFinite(freePlace(start, [{ x: NaN, y: 0 }]).x), "a node without a place hides nothing");
});
check("opposite arcs and loops are drawn apart from each other and from the nodes", () => {
  const distance = (p, q) => Math.hypot(p.x - q.x, p.y - q.y);
  /** Points along the path, which is one line or one Bezier curve. */
  const points = ({ d }) => {
    const [start, ...rest] = [...d.matchAll(/(-?[\d.e-]+),(-?[\d.e-]+)/g)].map(([, x, y]) => ({ x: Number(x), y: Number(y) }));
    const between = (p, q, t) => ({ x: p.x + (q.x - p.x) * t, y: p.y + (q.y - p.y) * t });
    const curve = (list, t) => (list.length === 1 ? list[0] : curve(list.slice(1).map((q, i) => between(list[i], q, t)), t));
    return Array.from({ length: 41 }, (_, i) => curve([start, ...rest], i / 40));
  };
  /** The box of a label 40 wide, whose baseline starts, ends or is centred at its place. */
  const box = ({ label: { x, y, anchor } }) => ({ left: x - { start: 0, middle: 20, end: 40 }[anchor], top: y - 7, right: x + { start: 40, middle: 20, end: 0 }[anchor], bottom: y });
  const apart = (p, q) => p.right <= q.left || q.right <= p.left || p.bottom <= q.top || q.bottom <= p.top;
  /** How far from the node the arrowhead at the end of the path ends. */
  const tip = (list, n) => {
    const [p, end] = list.slice(-2);
    const s = (ARROW.size - ARROW.inside) / distance(p, end);
    return distance({ x: end.x + (end.x - p.x) * s, y: end.y + (end.y - p.y) * s }, n) - n.r;
  };
  const outside = (b, n) => Math.hypot(n.x - Math.max(b.left, Math.min(n.x, b.right)), n.y - Math.max(b.top, Math.min(n.y, b.bottom))) >= n.r;
  for (let turn = 0; turn < 24; turn++) {
    for (const length of [60, 120, 400]) {
      const angle = (turn * Math.PI) / 12;
      const a = { x: 10, y: -5, r: 8 };
      const b = { x: a.x + length * Math.cos(angle), y: a.y + length * Math.sin(angle), r: 14 };
      const [there, back] = [edgeShape(a, b, { end: true, twin: true }), edgeShape(b, a, { end: true, twin: true })];
      const label = `${turn * 15} degrees, ${length} long`;
      assert.ok(apart(box(there), box(back)), label);
      assert.ok(distance(points(there)[20], points(back)[20]) > 20, label);
      for (const [shape, from, to] of [[there, a, b], [back, b, a]]) {
        const list = points(shape);
        assert.ok(Math.abs(distance(list[0], from) - from.r) < 1e-9 && tip(list, to) > 0 && tip(list, to) < 3, label);
        assert.ok(outside(box(shape), a) && outside(box(shape), b), label);
      }
      const line = edgeShape(a, b);
      const straight = points(line);
      const clear = ({ left, top, right, bottom }) => straight.every((p) => p.x < left || p.x > right || p.y < top || p.y > bottom);
      // Between nodes 38 apart a label of 40 has no place that is free.
      assert.ok(clear(box(line)) && (length === 60 || (outside(box(line), a) && outside(box(line), b))), `${label}: weight beside the line`);
      assert.ok(Math.abs(distance(straight[0], a) - a.r) < 1e-9 && Math.abs(distance(straight[40], b) - b.r) < 1e-9, label);
      const flow = points(edgeShape(a, b, { start: true, end: true }));
      assert.ok(Math.abs(tip(flow, b) - 1) < 1e-9 && Math.abs(tip([...flow].reverse(), a) - 1) < 1e-9, label);
      // A loop goes where there is room: here away from b and from the node's own label.
      const free = freeAngle(a, [b]);
      const loop = loopShape(a, free, { end: true });
      const list = points(loop);
      assert.ok(list.every((p) => distance(p, a) > a.r - 1e-9) && Math.max(...list.map((p) => distance(p, a))) > a.r + 18, label);
      assert.ok(distance(list[13], list[27]) > 15 && outside(box(loop), a) && tip(list, a) > 0 && tip(list, a) < 3, label);
      assert.ok(Math.cos(free - angle) < Math.SQRT1_2 && Math.cos(free) < Math.SQRT1_2, label);
    }
  }
  // An arrow points the right way however close the nodes are.
  const near = points(edgeShape({ x: 0, y: 0, r: 8 }, { x: 12, y: 0, r: 8 }, { end: true }));
  assert.ok(near[40].x > near[0].x);
  // Halfway in the widest gap: between 0 (the label) and the neighbours below and to the left.
  const p = { x: 0, y: 0, r: 8 };
  assert.ok(Math.abs(freeAngle(p, [{ x: 0, y: 9 }, { x: -9, y: 0 }]) - 1.5 * Math.PI) < 1e-9);
  assert.ok(Math.abs(freeAngle(p, [p]) - Math.PI) < 1e-9, "a loop is no neighbour");
});
/** A small graph; `edges` are `[u, v, weight]`. */
const graph = (directed, ids, edges, options = {}) => cg.create({ directed, ...options, edits: [
  ...ids.map((id) => ({ op: "add_node", id })),
  ...edges.map(([u, v, weight]) => ({ op: options.multigraph ? "add_parallel_edge" : "add_edge", u, v, weight })),
] });
/** Runs an algorithm the way the page does. */
const drawn = ({ snapshot, directed, version }, name, args) => {
  const ids = new Set(cg.content(snapshot).nodes.map((n) => n.id));
  return visualize(name, cg.run(snapshot, name, args), args, { ids, directed, version });
};
check("every algorithm runs with the arguments that the page proposes, and its result can be drawn", () => {
  const triangle = [["a", "b", 2], ["b", "c", 3], ["a", "c", 4], ["c", "d", 1], ["d", "e", 2]];
  const samples = [
    graph(false, [..."abcde"], triangle), graph(true, [..."abcde"], triangle),
    // Arcs against the order of the IDs, as well as with it.
    graph(true, [..."abcde"], [["d", "b", 2], ["b", "a", 3], ["a", "d", 4], ["b", "c", 1], ["c", "e", 2], ["e", "b", 1]]),
    graph(true, [..."abc"], [["a", "b", 2], ["b", "c", 3], ["c", "a", 4]]), graph(false, [..."abc"], [["a", "b", 2], ["b", "c", 3], ["a", "c", 4]]),
    graph(false, [..."abcd"], [["a", "b", 2], ["b", "c", 3], ["c", "d", 4]]),
    graph(true, ["a", "b"], [["a", "b", 2], ["a", "b", 3]], { multigraph: true }),
  ];
  const { algorithms } = cg.version();
  assert.ok(algorithms.includes("multicommodity_flow"));
  for (const name of algorithms) {
    let runs = 0;
    for (const rec of samples) {
      const { nodes, edges } = cg.content(rec.snapshot);
      const ids = nodes.map((n) => n.id);
      const present = new Set(edges.map((e) => edgeKey(e.u, e.v, rec.directed)));
      for (const selected of [[], ["b"], ["b", "a"], ["b", "b"]]) {
        const args = template(name, { ids, selected, snapshot: rec.snapshot });
        try {
          const { edges: marked, path } = drawn(rec, name, args);
          // What is marked as an edge is one, and points the right way.
          for (const key of [...marked, ...pathEdges(path, rec.directed)]) assert.ok(present.has(key), `${name} marks ${key}`);
          runs += 1;
        } catch (e) {
          // Some need a tree, a graph without cycles and so on, but none misses an argument.
          assert.ok(e.kind && e.name !== "RequestError", `${name} ${JSON.stringify(args)}: ${e}`);
        }
      }
    }
    assert.ok(runs, `${name} runs on none of the samples`);
    // A snapshot that it proposes is known as one, so that it stays as long as the arguments name it.
    const args = template(name, { ids: [..."abcde"], snapshot: 987654321 });
    assert.deepEqual(graphsIn(name, args), JSON.stringify(args).includes("987654321") ? [987654321] : [], name);
  }
  assert.deepEqual([null, 5, {}, { graph: 1 }].map((args) => graphsIn("is_isomorphic", args)), [[], [], [], []]);
  cg.release([...new Set(samples.map((s) => s.snapshot))]);
});
check("numbers of nodes are those that the engine gives to nodes, whatever these are called", () => {
  const every = [["a", "b", 1], ["a", "c", 1], ["a", "d", 1], ["b", "c", 1], ["b", "d", 1], ["c", "d", 1]];
  const shapes = [
    [false, [["a", "b", 2], ["b", "c", 3], ["a", "c", 4], ["c", "d", 1]]], [true, [["a", "b", 2], ["b", "c", 3], ["a", "c", 4], ["c", "d", 1]]],
    [true, [["a", "b", 1], ["b", "c", 1], ["c", "d", 1], ["d", "a", 1]]], [false, every.filter(([u, v]) => v.charCodeAt() - u.charCodeAt() === 1)], [false, every], [true, every],
  ];
  // The same graph twice, the second time with the names of triads, which triadic_census counts.
  const names = new Map([["a", "003"], ["b", "012"], ["c", "021C"], ["d", "021D"]]);
  const twins = shapes.map(([directed, edges]) => [[...names.keys()], [...names.values()]].map((ids, i) => ({ ids, ...graph(directed, ids, i ? edges.map(([u, v, w]) => [names.get(u), names.get(v), w]) : edges) })));
  const pairs = (x) => (Array.isArray(x) && x.length > 0 && x.every((p) => Array.isArray(p) && p.length === 2 && typeof p[0] === "string" && /^(number|bigint)$/.test(typeof p[1])) ? x : null);
  const scoring = [];
  for (const name of cg.version().algorithms) {
    let runs = 0;
    for (const twin of twins) {
      try {
        const [one, two] = twin.map(({ ids, directed, version, snapshot }) => {
          const args = template(name, { ids, snapshot });
          const result = cg.run(snapshot, name, args);
          // A string is no node because there happens to be one of that name: all could be.
          const drawings = [new Set(ids), { has: (x) => typeof x === "string" }].map((known) => visualize(name, result, args, { ids: known, directed, version }));
          assert.deepEqual(drawings[1], drawings[0], name);
          assert.equal(drawings[0].values !== null, nodeValues(name, result) !== null, name);
          if (result?.snapshot !== undefined) cg.release([result.snapshot]);
          return { found: pairs(result?.scores ?? result?.authorities ?? result), said: nodeValues(name, result) };
        });
        // The names of nodes are others in the second graph; all other names stay.
        const ofNodes = one.found !== null && JSON.stringify(two.found.map(([id]) => id)) === JSON.stringify(one.found.map(([id]) => names.get(id)));
        assert.deepEqual([one.said, two.said], ofNodes ? [one.found, two.found] : [null, null], name);
        if (ofNodes && !scoring.includes(name)) scoring.push(name);
        runs += 1;
      } catch (e) {
        if (!e.kind) throw e; // not every algorithm takes every kind of graph
      }
    }
    assert.ok(runs, `${name} runs on none of the samples`);
  }
  assert.ok(scoring.length > 20 && scoring.includes("greedy_color") && !scoring.includes("triadic_census"), scoring.join());
  // Where the arguments name one node there is one number, and no ranking.
  assert.equal(nodeValues("eccentricity", cg.run(twins[0][0].snapshot, "eccentricity", { v: "a" })), null);
  cg.release(twins.flat().map((t) => t.snapshot));
});
check("the selected nodes are the arguments, one node twice wherever the engine takes it", () => {
  const edges = [["a", "b", 2], ["b", "c", 3], ["c", "a", 4], ["c", "d", 1], ["b", "b", 1]];
  const samples = [graph(false, [..."abcd"], edges), graph(true, [..."abcd"], edges)];
  /** Whether the engine runs it, an error that names what is wrong with the arguments, or neither (the graph is of the wrong kind). */
  const answer = (rec, name, args) => {
    try {
      const result = cg.run(rec.snapshot, name, args);
      if (result?.snapshot !== undefined) cg.release([result.snapshot]);
      return true;
    } catch (e) {
      return /^(InvalidValueError|RequestError)$/.test(e.name) ? e.message : null;
    }
  };
  const fill = (rec, name, selected, optional = true) => template(name, { ids: [..."abcd"], selected, snapshot: rec.snapshot, optional });
  /** The arguments with "b" in the place of "d", as one node in every list or map of nodes. */
  const doubled = (x, key) => {
    if (x === "d") return "b";
    if (Array.isArray(x)) return key === "pair" ? x.map((v) => doubled(v)) : x.some(Array.isArray) ? x.map((v) => doubled(v, "pair")) : [...new Set(x.map((v) => doubled(v)))];
    if (x === null || typeof x !== "object") return x;
    return Object.fromEntries(Object.entries(x).map(([k, v]) => [k === "d" ? "b" : k, doubled(v)]));
  };
  const refused = new Set();
  for (const name of cg.version().algorithms) {
    for (const rec of samples) {
      const [two, one] = [fill(rec, name, ["b", "d"]), fill(rec, name, ["b", "b"])];
      if (JSON.stringify(two) === JSON.stringify(fill(rec, name, ["b"])) && !JSON.stringify(two).includes('"d"')) continue; // it takes one node at most
      const same = doubled(two);
      const verdict = answer(rec, name, same);
      if (verdict === true) assert.deepEqual(one, same, name);
      else if (verdict && /must differ|no node cut between adjacent/.test(verdict)) {
        refused.add(name);
        assert.ok(!/must differ/.test(answer(rec, name, one)) && JSON.stringify(one).includes('"b"'), `${name} ${JSON.stringify(one)}`);
      }
    }
  }
  assert.deepEqual([...refused].sort(), ["edge_connectivity", "maximum_flow", "maximum_flow_value", "minimum_cut", "minimum_edge_cut", "minimum_node_cut", "multicommodity_flow", "node_connectivity"]);
  // Every argument that names nodes gets the selected ones. Which there are says the engine, on a graph
  // that the algorithm is made for: with all edges, without a cycle, a ring of arcs, or a line.
  const [ends, first] = [["target", "sink", "t"], ["source", "root", "node", "n", "u", "s", "v", "start_with"]];
  const every = [["a", "b", 1], ["a", "c", 1], ["a", "d", 1], ["b", "c", 1], ["b", "d", 1], ["c", "d", 1]];
  samples.push(graph(false, [..."abcd"], every), graph(true, [..."abcd"], every), graph(true, [..."abcd"], [["a", "b", 1], ["b", "c", 1], ["c", "d", 1], ["d", "a", 1]]), graph(false, [..."abcd"], every.filter(([u, v]) => v.charCodeAt() - u.charCodeAt() === 1)));
  const named = new Set();
  for (const name of cg.version().algorithms) {
    const rec = samples.find((sample) => answer(sample, name, fill(sample, name, ["b", "d"])) === true);
    assert.ok(rec, `${name} runs on none of the samples`);
    const filled = fill(rec, name, ["b", "d"]);
    for (const [key, value] of [...first.map((k) => [k, "b"]), ...ends.map((k) => [k, "d"]), ...["nodes", "sources", "start", "centers", "terminals"].map((k) => [k, ["b", "d"]]), ["pairs", [["b", "d"]]]]) {
      if (/unknown field/.test(answer(rec, name, { ...filled, [key]: value }))) continue;
      // These have such a name, but are the kind of a degree, a point in time and an earlier flow.
      if (name === "average_neighbor_degree" || (key === "start" && /^earliest|temporal|^multicommodity_flow$/.test(name))) continue;
      assert.deepEqual(filled[key], key === "v" && "u" in filled ? "d" : value, `${name} ${key}`);
      named.add(name);
    }
  }
  assert.ok(named.size > 40, [...named].join());
  // What is not selected is proposed only where it is needed.
  const [{ snapshot }] = samples;
  const propose = (name, selected, optional) => template(name, { ids: [..."abcd"], selected, snapshot, optional });
  assert.deepEqual(propose("shortest_path", ["d"], true), { source: "d", target: "c" });
  assert.deepEqual(propose("shortest_path", ["b"]), { source: "b", target: "d" });
  assert.deepEqual([propose("subgraph", ["c"]), propose("subgraph", [])], [{ nodes: ["c"] }, { nodes: ["a", "d"] }]);
  assert.deepEqual([propose("eccentricity", ["c"]), propose("eccentricity", ["c"], true), propose("eccentricity", [], true)], [{}, { v: "c" }, {}]);
  assert.deepEqual([propose("steiner_tree", ["d", "a"]), propose("steiner_tree", ["b"])], [{ terminals: ["d", "a"] }, { terminals: ["b", "d", "c"] }]);
  cg.release(samples.map((s) => s.snapshot));
});
check("a graph with one node gets proposals for that node, whatever it is called", () => {
  /** What the engine makes of every proposal for a graph with this node alone, with "?" in the place of its name. */
  const outcomes = (id) => [false, true].flatMap((directed) => {
    const { snapshot } = cg.create({ directed, edits: [{ op: "add_node", id }] });
    const out = [];
    for (const name of cg.version().algorithms) {
      for (const [selected, optional] of [[[], false], [[], true], [[id], false], [[id], true], [[id, id], true]]) {
        const args = template(name, { ids: [id], selected, snapshot, optional });
        let says = "ok";
        try {
          const result = cg.run(snapshot, name, args);
          if (result?.snapshot !== undefined) cg.release([result.snapshot]);
        } catch (e) {
          says = e.message;
          assert.ok(!/^(NodeNotFoundError|RequestError)$/.test(e.name), `${name} ${JSON.stringify(args)}: ${e}`);
        }
        // Only flows and cuts need a second node, and there is none. The page says so beforehand.
        assert.equal(/must differ|no node cut between adjacent/.test(says), lacksAnother(name, args), `${name} ${JSON.stringify(args)}: ${says}`);
        out.push([name, selected.length, optional, says, JSON.stringify(args).replaceAll(JSON.stringify(id), "?").replace(String(snapshot), "#")]);
      }
    }
    cg.release([snapshot]);
    return out;
  });
  const [a, b, other] = ["a", "b", "x y"].map(outcomes);
  assert.deepEqual([b, other], [a, a]);
  const refused = new Set(a.filter(([, , , says]) => says.includes("must differ") || says.includes("no node cut between")).map(([name]) => name));
  assert.deepEqual([...refused].sort(), ["edge_connectivity", "maximum_flow", "maximum_flow_value", "minimum_cut", "minimum_edge_cut", "minimum_node_cut", "multicommodity_flow", "node_connectivity"]);
  // Where an algorithm takes any number of nodes, the one that is selected is enough, also among others.
  const propose = (name, options) => template(name, { ids: [..."abcd"], ...options });
  const lists = new Set();
  for (const name of cg.version().algorithms) {
    for (const [key, value] of Object.entries(propose(name, { selected: ["b"], optional: true }))) {
      if (key === "communities" || !Array.isArray(value) || Array.isArray(value[0])) continue;
      assert.deepEqual(value, ["b"], `${name} ${key}`);
      lists.add(key);
    }
  }
  assert.deepEqual([...lists].sort(), ["centers", "nodes", "sources", "start", "terminals"]);
  assert.deepEqual([propose("voronoi_cells", { selected: ["b"] }), propose("voronoi_cells", {})], [{ centers: ["b", "d"] }, { centers: ["a", "d"] }]);
  // An empty graph has no node to propose, so the arguments only show what they look like.
  assert.deepEqual(["shortest_path", "maximum_flow", "voronoi_cells"].map((name) => template(name, { ids: [] })), [{ source: "a", target: "b" }, { source: "a", sink: "b" }, { centers: ["a", "b"] }]);
});
check("a cycle is drawn with the edge that closes it, a path without one", () => {
  const ring = [["a", "b", 1], ["b", "c", 1], ["c", "a", 1]];
  const all = ['["a","b"]', '["b","c"]', '["c","a"]'];
  for (const [directed, ids, edges, name, args, marked] of [
    [true, "abc", ring, "simple_cycles", {}, all],
    [false, "abc", ring, "simple_cycles", {}, ['["a","b"]', '["a","c"]', '["b","c"]']],
    [false, "abcd", [...ring, ["c", "d", 1]], "cycle_basis", {}, ['["a","b"]', '["a","c"]', '["b","c"]']],
    [false, "abcd", [...ring, ["c", "d", 1]], "minimum_cycle_basis", {}, ['["a","b"]', '["a","c"]', '["b","c"]']],
    [true, "ab", [["a", "b", 1], ["b", "a", 1]], "simple_cycles", {}, ['["a","b"]', '["b","a"]']],
    [true, "ab", [["a", "a", 1], ["a", "b", 1]], "simple_cycles", {}, ['["a","a"]']],
    [false, "ab", [["a", "a", 1], ["a", "b", 1]], "simple_cycles", {}, ['["a","a"]']],
    // These end where they begin already, or do not come back.
    [false, "abc", ring, "traveling_salesman_problem", {}, ['["a","b"]', '["a","c"]', '["b","c"]']],
    [false, "abc", ring, "christofides", {}, ['["a","b"]', '["a","c"]', '["b","c"]']],
    [true, "abc", ring, "shortest_path", { source: "a", target: "c" }, all.slice(0, 2)],
    [true, "abc", ring, "all_shortest_paths", { source: "b", target: "a" }, all.slice(1)],
    [true, "abc", ring, "shortest_path", { source: "a", target: "a" }, []],
    [true, "abc", ring, "hamiltonian_path", {}, null],
  ]) {
    const made = graph(directed, [...ids], edges);
    const path = pathEdges(drawn(made, name, args).path, directed);
    const label = `${name} ${JSON.stringify([args, edges])}`;
    if (marked) assert.deepEqual([...path].sort(), marked, label);
    else assert.equal(path.size, 2, label);
    const present = new Set(edges.map(([u, v]) => edgeKey(u, v, directed)));
    assert.ok([...path].every((key) => present.has(key)), label);
    cg.release([made.snapshot]);
  }
});
check("pairs that need not be edges are links: dominators, by the definition of the word, and likely edges", () => {
  const next = random(5);
  for (let run = 0; run < 60; run++) {
    const ids = [..."abcdefg"];
    const arcs = new Map(Array.from({ length: 6 + next(8) }, () => [ids[next(7)], ids[next(7)]]).map(([u, v]) => [edgeKey(u, v, true), [u, v, 1]]));
    const made = graph(true, ids, [...arcs.values()]);
    /** The nodes that can be reached from a without passing `without`. */
    const reached = (without) => {
      const seen = new Set(without === "a" ? [] : ["a"]);
      for (const x of seen) for (const [u, v] of arcs.values()) if (u === x && v !== without) seen.add(v);
      return seen;
    };
    const dominators = new Map([...reached()].map((n) => [n, ids.filter((d) => d !== n && reached().has(d) && !reached(d).has(n))]));
    // The immediate one is dominated by all others.
    const expected = [...dominators].filter(([, list]) => list.length).map(([n, list]) => edgeKey(list.find((d) => list.every((o) => o === d || dominators.get(d).includes(o))), n, true));
    const marks = drawn(made, "dominator_tree", { root: "a" });
    assert.deepEqual([[...marks.links.keys()].sort(), marks.edges.size], [expected.sort(), 0], JSON.stringify([...arcs.keys()]));
    // A search against the arcs marks arcs, one into each node that reaches the source from there.
    const back = drawn(made, "bfs_edges", { source: "a", reverse: true });
    assert.ok([...back.edges].every((key) => arcs.has(key)) && back.links.size === 0);
    assert.deepEqual([...back.edges].map((key) => JSON.parse(key)[0]).sort(), cg.run(made.snapshot, "ancestors", { node: "a" }).sort());
    cg.release([made.snapshot]);
  }
  const line = graph(false, [..."abcdefg"], [..."abcdef"].map((u, i) => [u, "bcdefg"[i], 1]));
  for (const name of ["jaccard_coefficient", "adamic_adar_index", "resource_allocation_index", "preferential_attachment"]) {
    const scores = new Map(cg.run(line.snapshot, name, {}).map(([u, v, score]) => [edgeKey(u, v, false), score]));
    const { links, edges, label } = drawn(line, name, {});
    const best = [...links.keys()].map((key) => scores.get(key));
    assert.deepEqual([links.size, edges.size, label], [10, 0, `${name}: the best 10 of 15 pairs`]);
    assert.ok(Math.min(...best) >= Math.max(...[...scores].filter(([key]) => !links.has(key)).map(([, score]) => score)), name);
    assert.deepEqual([...links.values()], best.map(formatNumber));
    const given = drawn(line, name, { pairs: [["c", "a"], ["a", "b"]] });
    assert.deepEqual([[...given.links.keys()].sort(), given.label], [['["a","b"]', '["a","c"]'], name]);
  }
  cg.release([line.snapshot]);
});
check("every index is drawn as the library's algorithm says, at the version it is built on and at the next", () => {
  const query = "MATCH (n)-[r]-(m) RETURN n, count(m) AS degree";
  const sizes = (groups) => groups.map((g) => [...g].sort()).sort();
  const pairs = (list) => new Map(list.map(([id, n]) => [id, n]));
  const cuts = { source: "a", sink: "e" };
  /** kind -> [the request, whether the graph is directed, what the marks have to be] */
  const kinds = {
    strong_components: [{}, true, (run) => ({ groups: sizes(run("strongly_connected_components")) })],
    triangles: [{}, false, (run) => ({ values: pairs(run("triangles")) })],
    core_numbers: [{}, false, (run) => ({ values: pairs(run("core_number")) })],
    dominators: [{ root: "a" }, true, (run) => ({ links: visualizeDominators(run("dominator_tree", { root: "a" })) })],
  };
  const visualizeDominators = (tree) => new Map(tree.map(([node, dominator]) => [edgeKey(dominator, node, true), ""]));
  const arcs = [["a", "b", 2], ["b", "c", 3], ["a", "c", 4], ["c", "d", 1], ["d", "e", 2], ["d", "b", 1]];
  const next = [{ op: "add_edge", u: "b", v: "e", weight: 5 }, { op: "remove_edge", u: "c", v: "d" }];
  for (const kind of [...Object.keys(kinds), "max_flow", "spanning_forest", "standing_query"]) {
    const directed = kinds[kind]?.[1] ?? kind === "max_flow";
    const first = graph(directed, [..."abcde"], arcs);
    const second = cg.commit(first.snapshot, next, "next");
    const request = { kind, policy: "dynamic", ...kinds[kind]?.[0], ...(kind === "max_flow" ? cuts : kind === "standing_query" ? { query } : {}) };
    const built = cg.call("index", { snapshot: first.snapshot, ...request });
    const moved = cg.call("index_at", { index: built.index, snapshot: second.snapshot });
    for (const [rec, info] of [[first, built], [second, moved]]) {
      const run = (name, args = {}) => cg.run(rec.snapshot, name, args);
      const answer = kind === "standing_query" ? cg.call("query", { snapshot: rec.snapshot, query, typed: true }) : null;
      const data = cg.call("index_read", { index: info.index });
      const index = { ...request, ...info, kind, kinds: answer?.kinds };
      const marks = markIndex(data, index, directed);
      assert.equal(marks.version, rec.version);
      assert.ok(marks.label.endsWith("(index)") && indexName(index) && /\d/.test(indexFound(index)), kind);
      const { edges } = cg.content(rec.snapshot);
      if (kinds[kind]) {
        for (const [part, expected] of Object.entries(kinds[kind][2](run))) assert.deepEqual(part === "groups" ? sizes(marks.groups) : new Map([...marks[part]].sort()), part === "groups" ? expected : new Map([...expected].sort()), `${kind} ${part}`);
      } else if (kind === "max_flow") {
        // The edges that are marked are those that leave the marked side, and carry as much as the flow.
        const leaving = edges.filter((e) => marks.nodes.has(e.u) && !marks.nodes.has(e.v));
        assert.deepEqual([...marks.edges].sort(), leaving.map((e) => edgeKey(e.u, e.v, true)).sort());
        const value = run("maximum_flow_value", cuts);
        assert.equal(leaving.reduce((sum, e) => sum + e.weight, 0), value);
        // They are full. What the edges carry arrives at the sink, and nothing is left on the way.
        const carried = new Map([...marks.edgeLabels].map(([key, label]) => [key, Number(label.replace(/^flow /, ""))]));
        assert.ok(leaving.every((e) => carried.get(edgeKey(e.u, e.v, true)) === e.weight));
        const left = Object.fromEntries([..."abcde"].map((id) => [id, 0]));
        for (const [key, amount] of carried) {
          const [u, v] = JSON.parse(key);
          assert.ok(amount <= edges.find((e) => e.u === u && e.v === v).weight);
          left[u] -= amount;
          left[v] += amount;
        }
        assert.deepEqual(left, { a: -value, b: 0, c: 0, d: 0, e: value });
        assert.deepEqual([...marks.arrows].sort(), [...carried.keys()].sort());
        assert.equal(indexFound(index), `flow ${value}`);
      } else if (kind === "spanning_forest") {
        const marked = edges.filter((e) => marks.edges.has(edgeKey(e.u, e.v, false)));
        const weight = run("minimum_spanning_edges").reduce((sum, [, , w]) => sum + w, 0);
        assert.equal(marked.length, marks.edges.size);
        assert.equal(indexFound(index), `${marked.length} edges, total weight ${weight}`);
        assert.equal(marked.reduce((sum, e) => sum + e.weight, 0), weight);
      } else {
        assert.deepEqual(marks.nodes, visualizeRows(answer, { directed, version: rec.version }).nodes);
        assert.ok(marks.nodes.size);
        assert.equal(indexFound(index), `${answer.rows.length} rows`);
      }
    }
    cg.release([first.snapshot, second.snapshot], [built.index, moved.index]);
  }
});
check("an index starts from the nodes that are typed, then from the selected ones, and from two different ones if there are", () => {
  const ids = [..."abc"];
  const flow = (typed, selected = [], of = ids) => Object.values(chooseNodes("max_flow", { source: undefined, sink: undefined, ...typed }, { ids: of, selected }));
  assert.deepEqual([flow({}), flow({}, ["b"]), flow({}, ["b", "a"]), flow({}, ["c", "c"]), flow({ source: "c" }), flow({ sink: "a" }), flow({ source: "" }), flow({}, [], ["a"])],
    [["a", "c"], ["b", "c"], ["b", "a"], ["c", "b"], ["c", "b"], ["b", "a"], ["", "c"], ["a", "a"]]);
  assert.deepEqual(chooseNodes("triangles", {}, { ids, selected: ["b"] }), {});
  assert.deepEqual(chooseNodes("shortest_paths", { source: undefined }, { ids: [], selected: [] }), { source: "" });
});
check("each choice about a conflict is what the merge keeps, and earlier choices stay with their conflicts", () => {
  const base = graph(false, [..."abc"], [["a", "b", 1], ["b", "c", 1]]);
  const side = (weight, colour) => cg.commit(base.snapshot, [{ op: "set_weight", u: "a", v: "b", weight }, { op: "set_weight", u: "b", v: "c", weight }, { op: "set_node_attr", id: "a", key: "colour", value: colour }], colour);
  const [ours, theirs] = [side(2, "red"), side(3, "blue")];
  const attempt = (resolve) => cg.merge(ours.snapshot, theirs.snapshot, "merge", undefined, { resolve });
  const conflictsOf = (resolve) => {
    try {
      attempt(resolve);
    } catch (e) {
      assert.equal(e.name, "MergeConflictError");
      return e.details.conflicts;
    }
    return assert.fail("no conflict");
  };
  const merge = { into: "main", from: "other", ours: ours.version, theirs: theirs.version };
  const first = withChoices({ ...merge, conflicts: conflictsOf() }, null);
  assert.deepEqual([first.conflicts.length, first.choices], [3, Array(3).fill({ keep: "ours", text: "" })]);
  const kept = (choose) => {
    const { snapshot } = attempt(decisions(first.conflicts, first.conflicts.map(choose)));
    const { nodes, edges } = cg.content(snapshot);
    return [...edges.map((e) => e.weight), nodes[0].attrs.colour];
  };
  assert.deepEqual(kept(() => ({ keep: "ours" })), [2, 2, "red"]);
  assert.deepEqual(kept(() => ({ keep: "theirs" })), [3, 3, "blue"]);
  assert.deepEqual(kept((c) => ({ keep: "value", text: c.kind === "edge" ? "7" : '"green"' })), [7, 7, "green"]);
  assert.deepEqual(kept(() => ({ keep: "value", text: "null" })), [undefined], "null is no edge and no attribute");
  for (const text of ["", "x", '"\\ud800"']) assert.throws(() => decisions(first.conflicts, first.conflicts.map(() => ({ keep: "value", text }))), /^Error: Conflict 1/);
  // The engine names only what is still open, and wants to hear about the others again.
  first.choices[0].keep = "theirs";
  const open = conflictsOf(decisions(first.conflicts.slice(0, 1), first.choices));
  assert.equal(open.length, 2);
  const second = withChoices({ ...merge, conflicts: open }, first);
  assert.deepEqual([second.conflicts, second.choices.map((c) => c.keep)], [first.conflicts, ["theirs", "ours", "ours"]]);
  // With another version only what is in conflict there is listed; the choice about the same conflict stays.
  const later = withChoices({ ...merge, theirs: "another", conflicts: first.conflicts.slice(0, 1) }, first);
  assert.deepEqual(later.choices.map((c) => c.keep), ["theirs"]);
  assert.equal(withChoices({ ...merge, from: "third", conflicts: first.conflicts }, first).choices[0].keep, "ours");
});
check("flows mark the edges they use, their direction and the amounts of every commodity", () => {
  const line = graph(false, [..."abcd"], [["a", "b", 2], ["b", "c", 3], ["c", "d", 5]]);
  const back = drawn(line, "maximum_flow", { source: "c", sink: "a" });
  assert.deepEqual([[...back.edgeLabels], [...back.arrows], back.label], [[['["a","b"]', "flow 2"], ['["b","c"]', "flow 2"]], ['["b","a"]', '["c","b"]'], "maximum_flow: value 2"]);
  const cheap = drawn(line, "min_cost_flow", { demand: { c: -2, a: 2 } });
  assert.deepEqual([[...cheap.edgeLabels], [...cheap.arrows].sort(), cheap.label], [[...back.edgeLabels], ['["b","a"]', '["c","b"]'], "min_cost_flow: cost 10"]);
  assert.deepEqual([["a", "c"], ["a", "a"]].map((selected) => template("min_cost_flow", { ids: [..."abcd"], selected })), [{ demand: { a: -1, c: 1 } }, { demand: { a: 0 } }]);
  const both = drawn(line, "multicommodity_flow", { commodities: [["d", "a", 1], ["a", "c", "1/2"]] });
  assert.deepEqual(Object.fromEntries(both.edgeLabels), { '["a","b"]': "flow 1 + 1/2", '["b","c"]': "flow 1 + 1/2", '["c","d"]': "flow 1" });
  assert.deepEqual([...both.arrows].sort(), ['["a","b"]', '["b","a"]', '["b","c"]', '["c","b"]', '["d","c"]']);
  assert.deepEqual([[...both.edgeGroups], both.parts, both.label], [[['["c","d"]', 0]], ["d → a: 1 of 1", "a → c: 1/2 of 1/2"], "multicommodity_flow: value 3/2"]);
  // In a directed graph the opposite ways are two edges, one for each.
  const ring = graph(true, ["x", "y"], [["x", "y", 3], ["y", "x", 1]]);
  const apart = drawn(ring, "multicommodity_flow", { commodities: [["x", "y"], ["y", "x", float(2)]] });
  assert.deepEqual([[...apart.edgeLabels], [...apart.edgeGroups], apart.parts], [[['["x","y"]', "flow 3"], ['["y","x"]', "flow 1"]], [['["x","y"]', 0], ['["y","x"]', 1]], ["x → y: 3", "y → x: 1 of 2.0"]]);
  // Nothing flows: nothing is marked, and the label says why.
  const none = drawn(line, "multicommodity_flow", { commodities: [["a", "d", 10]], objective: "min_cost" });
  assert.deepEqual([none.edges.size, none.arrows.size, none.label, none.parts], [0, 0, "multicommodity_flow: infeasible", ["a → d: 0 of 10"]]);
  cg.release([line.snapshot, ring.snapshot]);
});
/** What the engine makes of the staged edits when each is a commit of its own on `version`: the last
 * version, and which edits it refuses. Edits of the page for a part of a parallel edge are put
 * together from what the engine holds at that point. */
const oneByOne = (version, staged) => {
  let at = version;
  const made = [];
  const refused = [];
  staged.forEach((e, i) => {
    let edit = e;
    if (/^(change|set|remove)_parallel_edge(_attr)?$/.test(e.op) && e.op !== "remove_parallel_edge") {
      const now = cg.call("content", { snapshot: at.snapshot, typed: true }).parallel?.find((x) => x.key === e.key && edgeKey(x.u, x.v, at.directed) === edgeKey(e.u, e.v, at.directed));
      const attrs = new Map(Object.entries(now?.attrs ?? {}));
      if (e.op === "remove_parallel_edge_attr" && !attrs.has(e.attr)) return refused.push(i);
      for (const [name, value] of Object.entries(e.set ?? {})) attrs.set(name, value);
      for (const name of e.unset ?? []) attrs.delete(name);
      if (e.op === "set_parallel_edge_attr") attrs.set(e.attr, e.value);
      if (e.op === "remove_parallel_edge_attr") attrs.delete(e.attr);
      edit = { op: "set_parallel_edge", u: e.u, v: e.v, key: e.key, weight: e.weight, attrs };
    }
    try {
      at = cg.commit(at.snapshot, [edit]);
      made.push(at.snapshot);
    } catch (x) {
      assert.ok(x.kind && x.name !== "RequestError", `${describeEdit(e)}: ${x}`);
      refused.push(i);
    }
  });
  return { at, made, refused };
};
check("staged edits have the result of applying them one by one, whichever are taken out again", () => {
  const next = random(11);
  const pick = (list) => list[next(list.length)];
  const [ids, keys, names] = [["a", "b", "c", "n"], ["rail", "", "0", "1", "2", "3"], ["fare", "x y", "__proto__"]];
  const values = [1, float(1), 2n ** 60n, NaN, Float64.fromBits("0xfff8000000000001"), -Infinity, "1", [null, { a: -0 }], {}, true];
  const weights = [0, 1, 4, 2n ** 53n + 1n, 2n ** 64n - 1n];
  const attrs = () => Object.fromEntries(names.filter(() => next(3) === 0).map((name) => [name, pick(values)]));
  const seen = { applied: 0, dependent: 0, refused: 0 };
  for (let run = 0; run < 160; run++) {
    const [directed, multigraph] = [run % 2 === 0, run % 8 < 6];
    const version = cg.create({ directed, multigraph, edits: ["a", "b", "c"].map((id) => ({ op: "add_node", id })) });
    const first = (multigraph ? [["a", "b", "rail"], ["a", "b", "0"], ["b", "a", "1"], ["c", "c", "rail"]] : [["a", "b"], ["c", "c"]])
      .map(([u, v, key]) => (multigraph ? { op: "add_parallel_edge", u, v, key: directed || u < v ? key : `${key}*`, weight: 10, attrs: attrs() } : { op: "add_edge", u, v, weight: 10, attrs: attrs() }));
    const head = cg.commit(version.snapshot, first);
    const content = cg.call("content", { snapshot: head.snapshot, typed: true });
    const handles = [version.snapshot, head.snapshot];
    let staged = [];
    for (let step = 0; step < 18; step++) {
      const now = replay(head, content, staged);
      const [id, u, v, name, value] = [pick(ids), pick(ids.slice(0, 3)), pick(ids.slice(0, 3)), pick(names), pick(values)];
      const present = now.edges(u, v);
      const key = present.size && next(4) ? pick([...present.keys()]) : pick(keys);
      const edge = present.get(key);
      const edit = [
        () => ({ op: "add_node", id, attrs: attrs() }),
        () => ({ op: "remove_node", id }),
        () => (next(2) ? { op: "set_node_attr", id, key: name, value } : { op: "remove_node_attr", id, key: name }),
        ...(multigraph ? [
          () => ({ op: "add_parallel_edge", u, v, key: next(2) ? freeKey(present) : key, weight: pick(weights), attrs: attrs() }),
          () => ({ op: "remove_parallel_edge", u, v, key }),
          () => ({ op: "set_parallel_edge_attr", u, v, key, attr: name, value }),
          () => ({ op: "remove_parallel_edge_attr", u, v, key, attr: name }),
          // The edge form: only what differs from the edge is staged.
          () => edge && changeOf({ u, v, key }, edge, { weight: next(3) ? pick(weights) : edge.weight, attrs: next(3) ? { ...edge.attrs, ...attrs() } : attrs() }),
        ] : [
          () => ({ op: "add_edge", u, v, weight: pick(weights), attrs: attrs() }),
          () => ({ op: "remove_edge", u, v }),
          () => ({ op: "set_weight", u, v, weight: pick(weights) }),
          () => (next(2) ? { op: "set_edge_attr", u, v, key: name, value } : { op: "remove_edge_attr", u, v, key: name }),
        ]),
      ][next(multigraph ? 8 : 7)]();
      if (next(4) === 0 && staged.length) staged = staged.filter((_, i, { length }) => i !== step % length);
      else if (edit) staged = [...staged, edit];

      const { steps, edges, nodes } = replay(head, content, staged);
      const { at, made, refused } = oneByOne(head, staged);
      const label = `${directed ? "directed" : "undirected"} ${JSON.stringify(staged.map(describeEdit))}`;
      const problems = steps.flatMap((s, i) => (s.problem ? [i] : []));
      // The first edit whose fault only the engine sees; what follows may depend on it.
      const unseen = refused.find((i) => !steps[i].problem) ?? staged.length;
      assert.deepEqual(problems.filter((i) => i < unseen), refused.filter((i) => i < unseen), label);
      assert.ok(unseen === staged.length || !/^(change|set|remove)_parallel_edge/.test(staged[unseen].op), label);
      if (refused.length === 0) {
        const all = cg.commit(head.snapshot, steps.map((s) => s.edit));
        assert.equal(all.digest, at.digest, label);
        handles.push(all.snapshot);
        seen.applied += 1;
      } else if (problems.length === 0) {
        assert.throws(() => cg.commit(head.snapshot, steps.map((s) => s.edit)), (e) => e.details.index === unseen, label);
        seen.refused += 1;
      }
      if (unseen === staged.length) {
        const after = cg.call("content", { snapshot: at.snapshot, typed: true });
        const text = (list) => list.map((e) => formatValue([e.key ?? null, e.weight, Object.entries(e.attrs).sort(([p], [q]) => (p < q ? -1 : 1))])).sort();
        for (const [p, q] of ["a", "b", "c"].flatMap((x) => ["a", "b", "c"].map((y) => [x, y]))) {
          const there = (multigraph ? after.parallel : after.edges).filter((e) => edgeKey(e.u, e.v, directed) === edgeKey(p, q, directed));
          assert.deepEqual(text([...edges(p, q)].map(([k, e]) => ({ key: k, ...e }))), text(there), `${p}-${q} of ${label}`);
        }
        for (const [added, held] of nodes) assert.ok(sameValue(held, after.nodes.find((n) => n.id === added)?.attrs), `${added} of ${label}`);
        for (const n of after.nodes) assert.ok(nodes.has(n.id) || content.nodes.some((m) => m.id === n.id), label);
        // The engine chooses the same key for an edge that has none.
        if (multigraph && [u, v].every((x) => after.nodes.some((n) => n.id === x))) {
          const more = cg.commit(at.snapshot, [{ op: "add_parallel_edge", u, v, weight: 1 }]);
          const between = cg.content(more.snapshot).parallel.filter((e) => edgeKey(e.u, e.v, directed) === edgeKey(u, v, directed)).map((e) => e.key);
          assert.deepEqual(between.filter((k) => !edges(u, v).has(k)), [freeKey(edges(u, v))], label);
          made.push(more.snapshot);
        }
        if (problems.length) seen.dependent += 1;
      }
      handles.push(...made);
    }
    cg.release(handles);
  }
  // Every kind of outcome came up often enough to mean something.
  assert.ok(Object.values(seen).every((n) => n > 200), JSON.stringify(seen));
});
check("an edit holds what the user changed, and says so in a line", () => {
  const version = cg.create({ multigraph: true, edits: [{ op: "add_node", id: "a" }, { op: "add_node", id: "b c" }, { op: "add_parallel_edge", u: "a", v: "b c", key: "rail", weight: 10, attrs: { fare: 11, ratio: float(1) } }] });
  const content = cg.call("content", { snapshot: version.snapshot, typed: true });
  const names = { u: "a", v: "b c", key: "rail" };
  const edge = replay(version, content, []).edges("a", "b c").get("rail");
  const change = (weight, attrs) => changeOf(names, edge, { weight, attrs });
  assert.equal(change(10, { ratio: float(1), fare: 11 }), null);
  const lighter = change(23, edge.attrs);
  assert.deepEqual(lighter, { op: "change_parallel_edge", ...names, weight: 23, set: {}, unset: [] });
  const dearer = { op: "set_parallel_edge_attr", ...names, attr: "fare", value: 41 };
  assert.deepEqual([lighter, dearer, change(10, { fare: 11, ratio: 1 }), change(1, { fare: 12 }), change(10, {}), { ...dearer, op: "remove_parallel_edge_attr" }].map(describeEdit), [
    '~ weight a \u2192 "b c" [rail] = 23',
    '~ edge (a \u2192 "b c" [rail]).fare = 41',
    '~ edge a \u2192 "b c" [rail]: .ratio = 1',
    '~ weight a \u2192 "b c" [rail] = 1, .fare = 12, \u2212 .ratio',
    '~ edge a \u2192 "b c" [rail]: \u2212 .fare, \u2212 .ratio',
    '\u2212 edge (a \u2192 "b c" [rail]).fare',
  ]);
  // Two independent edits, one of them taken out: the other one alone is left, in both orders.
  for (const [staged, weight, fare] of [[[lighter, dearer], 23, 41], [[dearer, lighter], 23, 41], [[dearer], 10, 41], [[lighter], 23, 11]]) {
    const { steps } = replay(version, content, staged);
    const made = cg.commit(version.snapshot, steps.map((s) => s.edit));
    const [{ weight: w, attrs }] = cg.call("content", { snapshot: made.snapshot, typed: true }).parallel;
    assert.deepEqual([w, attrs], [weight, { fare, ratio: float(1) }]);
    cg.release([made.snapshot]);
  }
  // What an edit depends on may be gone, or never fit: the others go on without it.
  const added = { op: "add_parallel_edge", u: "a", v: "b c", key: "1", weight: 5, attrs: { x: 1 } };
  const onAdded = [{ ...dearer, key: "1" }, { ...dearer, op: "remove_parallel_edge_attr", key: "1", attr: "x" }, { op: "remove_parallel_edge", ...names, key: "1" }];
  const problems = (staged) => replay(version, content, staged).steps.map((s) => s.problem ?? null);
  assert.deepEqual(problems([added, ...onAdded]), [null, null, null, null]);
  assert.deepEqual(problems([lighter, ...onAdded]), [null, ...onAdded.map(() => 'no edge with the key 1 connects a and b c')]);
  assert.deepEqual(problems([added, added, { ...onAdded[1], attr: "" }, { op: "set_weight", u: "a", v: "b c", weight: 1 }]), [null, "an edge with the key 1 connects a and b c already", 'the edge has no attribute ""', "this graph is a multigraph: its edges are changed by their keys"]);
  const simple = cg.create({ edits: [{ op: "add_node", id: "a" }, { op: "add_node", id: "b c" }, { op: "add_edge", u: "a", v: "b c", weight: 1 }] });
  assert.deepEqual(replay(simple, cg.call("content", { snapshot: simple.snapshot, typed: true }), [added, lighter]).steps.map((s) => s.problem), Array(2).fill("this graph is no multigraph: its edges have no keys"));
  cg.release([version.snapshot, simple.snapshot]);
});

const threads = [];
/** worker.js in a thread of Node.js, which names the two ends of its channel otherwise than a browser. */
function spawn() {
  const url = new URL("../../site/playground/worker.js", import.meta.url).href;
  const thread = new Worker(`const { parentPort } = require("node:worker_threads");
    globalThis.postMessage = (data) => parentPort.postMessage(data);
    globalThis.onmessage = null; // a module cannot assign to what is not declared
    const early = [];
    parentPort.on("message", (data) => (globalThis.onmessage ? onmessage({ data }) : early.push(data)));
    import(${JSON.stringify(url)}).then(() => { for (const data of early) onmessage({ data }); });`, { eval: true });
  threads.push(thread);
  const worker = { postMessage: (data) => thread.postMessage(data), terminate: () => thread.terminate() };
  thread.on("message", (data) => worker.onmessage({ data }));
  thread.on("error", (e) => worker.onerror({ message: e.message }));
  return worker;
}
/** A dense graph, on which exact betweenness takes far longer than the test waits. */
const slowGraph = { generator: "gnp_random_graph", args: { n: 3000, p: 0.2, seed: 1 } };

await (async () => {
  const engine = await Engine.load(await WebAssembly.compile(await readFile(path)), spawn);
  const node = (id) => ({ op: "add_node", id });
  const edge = (u, v, weight = 1) => ({ op: "add_edge", u, v, weight });
  const gone = await engine.create({ edits: [node("sample")] });
  const later = await engine.commit(gone.snapshot, [node("more")], "of the sample");
  const root = await engine.create({ directed: false, message: "root", timestamp: 7, edits: [..."abcd"].map(node).concat(edge("a", "b"), edge("b", "c"), edge("c", "d")) });
  await engine.release([gone.snapshot, later.snapshot]);
  const passing = await engine.commit(root.snapshot, [node("x")], "released, but what follows stands on it");
  const ours = await engine.commit(passing.snapshot, [edge("a", "x", 2n ** 60n), { op: "set_node_attr", id: "a", key: "float", value: float(1) }], "ours");
  await assert.rejects(engine.commit(root.snapshot, [node("unused"), node("a"), edge("a", "missing")]), { name: "NodeExistsError" });
  const components = await engine.call("index", { snapshot: root.snapshot, kind: "components", policy: "dynamic" });
  await engine.run(root.snapshot, "girvan_newman"); // builds graphs of its own on the way
  const theirs = await engine.commit(root.snapshot, [{ op: "remove_edge", u: "c", v: "d" }], "theirs", 9);
  const merged = await engine.merge(ours.snapshot, theirs.snapshot, "merged");
  const followed = await engine.call("index_at", { index: components.index, snapshot: merged.snapshot });
  await engine.release([passing.snapshot], [components.index]);
  const derived = await engine.run(merged.snapshot, "line_graph");
  const onDerived = await engine.commit(derived.snapshot, [node("new")], "on the derived graph");
  const generated = await engine.call("generate", { generator: "karate_club_graph" });
  const reverted = await engine.call("revert", { snapshot: merged.snapshot, version: ours.version, message: "revert" });
  const early = await engine.call("ancestor", { snapshot: merged.snapshot, version: passing.version });
  const omitting = '{"@id": "http://e/a", "http://e/p": 1, "nothing": 2}';
  const document = await engine.call("rdf_parse", { data: omitting, format: "jsonld", message: "a.jsonld", dropped: "collect" });
  const onDocument = await engine.commit(document.snapshot, [node("http://e/b")], "on the document");
  assert.equal(document.dropped_count, 1);
  const all = [root, ours, theirs, merged, derived, onDerived, generated, reverted, early, document, onDocument];
  const state = async () => encode([
    ...await Promise.all(all.flatMap(({ snapshot }) => [engine.call("to_bytes", { snapshot }), engine.history(snapshot), engine.call("content", { snapshot, typed: true })])),
    await engine.diff(root.snapshot, reverted.snapshot),
    await engine.call("node_history", { snapshot: reverted.snapshot, id: "x" }),
    await engine.call("index_read", { index: followed.index }),
    await engine.call("handles"),
  ]);
  const before = await state();
  for (const round of [1, 2]) {
    const slow = await engine.call("generate", slowGraph);
    const long = engine.run(slow.snapshot, "betweenness_centrality");
    const waiting = engine.history(merged.snapshot);
    const stop = setInterval(() => engine.stop(), 1500);
    await assert.rejects(long, { name: "StoppedError", message: "Stopped." });
    clearInterval(stop);
    await engine.release([slow.snapshot]);
    assert.equal((await waiting).length, 4, `the call behind it is answered (round ${round})`);
  }
  const after = await state();
  // The next version gets the number that it would have had.
  const next = await engine.commit(theirs.snapshot, [node("next")], "next");
  engine.release([next.snapshot]);
  check("an engine that was stopped has the same versions, histories, differences and indexes again", () => {
    assert.deepEqual(after, before);
    assert.equal(next.version, `${root.version.split(":")[0]}:${Number(reverted.version.split(":")[1]) + 1}`);
  });
})();
/** Ends a call of the engine on purpose, and so its worker. */
const interrupt = async (engine) => {
  const call = engine.create();
  engine.stop();
  await assert.rejects(call, { name: "StoppedError", message: "Stopped." });
};
const module = await WebAssembly.compile(await readFile(path));
const SHACL = `PREFIX : <http://e/> PREFIX sh: <http://www.w3.org/ns/shacl#> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
  PREFIX owl: <http://www.w3.org/2002/07/owl#>`;
const SHAPES = `${SHACL} :S sh:targetClass :P ; sh:property [ sh:path :name ; sh:minCount 1 ] .`;

await (async () => {
  const node = (id) => ({ op: "add_node", id });
  const edge = (u, v) => ({ op: "add_edge", u, v, weight: 1 });
  /** What `read` gives before the engine is stopped and after it, and that the handles are those that there were. */
  const same = async (label, engine, read) => {
    const state = async () => encode([await read(), await engine.call("handles")]);
    const before = await state();
    await interrupt(engine);
    const after = await state();
    // Also from the history that the first restart has left.
    await interrupt(engine);
    const again = await state();
    check(`${label} is there again after a stop`, () => {
      assert.deepEqual(after, before);
      assert.deepEqual(again, before);
    });
  };
  const ring = { edits: [..."abc"].map(node).concat(edge("a", "b"), edge("b", "c")) };

  let engine = await Engine.load(module, spawn);
  let first = await engine.create(ring);
  const cold = await engine.call("index", { snapshot: first.snapshot, kind: "pagerank", tolerance: 1e-3 });
  const next = await engine.commit(first.snapshot, [edge("c", "a")]);
  const warm = await engine.call("index_at", { index: cold.index, snapshot: next.snapshot });
  await engine.release([first.snapshot], [cold.index]);
  await same("a PageRank that was moved, with its scores and their error bound,", engine, () => engine.call("index_read", { index: warm.index }));

  engine = await Engine.load(module, spawn);
  first = await engine.create({ directed: false, edits: [node("a")] });
  const components = await engine.call("index", { snapshot: first.snapshot, kind: "components" });
  const advanced = await engine.call("advance", { parent: first.snapshot, commits: [{ edits: [node("b")] }, { edits: [node("c")] }], indexes: [components.index] });
  const after = await engine.commit(advanced.snapshot, [node("d")]);
  await engine.release([advanced.snapshot], [components.index]);
  await same("an index that a stream of commits has moved", engine, async () => [await engine.call("index_read", { index: advanced.indexes[0].index }), await engine.call("content", { snapshot: after.snapshot })]);

  // The program has the first handle of all, and one that is gone stands between two graphs.
  engine = await Engine.load(module, spawn);
  const program = await engine.call("lp_create", { objective: [1, 1], maximize: true, constraints: [[[1, 2], "<=", 4], [[3, 1], "<=", 6]] });
  const gone = await engine.create({ edits: [node("gone")] });
  await engine.release([gone.snapshot]);
  await engine.call("lp_update", { program: program.program, rhs: { 0: 8 } });
  const passing = await engine.call("lp_create", { objective: [1] });
  await engine.call("release", { programs: [passing.program] });
  first = await engine.create(ring);
  await engine.call("lp_update", { program: program.program, costs: { 1: 5 } });
  await same("a linear program with all its changes", engine, async () => [await engine.call("lp_solve", { program: program.program }), await engine.history(first.snapshot)]);

  engine = await Engine.load(module, spawn);
  const data = await engine.call("rdf_parse", { format: "turtle", data: `${SHACL} :Q rdfs:subClassOf :P . :a a :Q .` });
  const more = await engine.call("rdf_append", { parent: data.snapshot, format: "turtle", data: `${SHACL} :b a :Q . :a :name "A" .` });
  const reasoner = await engine.call("index", { snapshot: data.snapshot, kind: "reasoner" });
  const validator = await engine.call("index", { kind: "shacl", reasoner: reasoner.index, shapes_data: SHAPES });
  const moved = await engine.call("index_at", { index: reasoner.index, snapshot: more.snapshot });
  const follows = await engine.call("index_at", { index: validator.index, reasoner: moved.index });
  await engine.release([data.snapshot], [reasoner.index, validator.index, moved.index]);
  await same("a validator that has followed a reasoner", engine, () => engine.call("index_read", { index: follows.index }));

  const report = await engine.call("shacl_report", { index: follows.index });
  const constructed = await engine.call("sparql_query", { snapshot: more.snapshot, query: "CONSTRUCT { ?s a ?o } WHERE { ?s a ?o }", output: "snapshot" });
  const short = await engine.call("without_history", { snapshot: more.snapshot });
  await engine.release([more.snapshot], [follows.index]);
  const results = [report, constructed, short];
  await same("a graph that outlives what it was made of", engine, () => Promise.all(results.flatMap(({ snapshot }) => [engine.call("content", { snapshot, typed: true }), engine.history(snapshot)])));
})();

/** The operations that make or release handles, each with fields for one request, or null if there is nothing yet to
 * make it of. `one` picks from a list, `version` a version from the history of a snapshot. */
const makers = {
  create: ({ one }) => ({ directed: one([true, false]), edits: [..."abcd"].map((id) => ({ op: "add_node", id })), message: "new" }),
  commit: ({ graph, edits, documents }) => {
    const parent = graph();
    return parent && !documents.has(parent) ? { parent, edits: edits(), message: "commit" } : null;
  },
  advance: ({ graph, edits, snapshots, indexes, one, documents }) => {
    const index = one([...indexes].filter(([, { snapshot }]) => snapshots.has(snapshot) && !documents.has(snapshot)));
    const parent = index ? index[1].snapshot : graph();
    return parent && !documents.has(parent) ? { parent, commits: [{ edits: edits() }, { edits: edits() }], indexes: index ? [index[0]] : [] } : null;
  },
  without_history: ({ graph }) => ({ snapshot: graph() }),
  apply_diff: ({ graph, related, twin }) => {
    const snapshot = graph();
    return { snapshot, diff: twin("diff", { old: related(snapshot), new: snapshot }) };
  },
  merge: ({ graph, related }) => {
    const ours = graph();
    return { ours, theirs: related(ours), resolve: "ours", implied_nodes: true };
  },
  rebase: ({ graph, related }) => {
    const snapshot = graph();
    return { snapshot, onto: related(snapshot), resolve: "ours", implied_nodes: true };
  },
  amend: ({ graph, version, twin }) => {
    const snapshot = graph();
    return { snapshot, version: version(snapshot), diff: twin("diff", { old: snapshot, new: snapshot }) };
  },
  revert: ({ graph, version }) => {
    const snapshot = graph();
    return { snapshot, version: version(snapshot), resolve: "ours", implied_nodes: true };
  },
  ancestor: ({ graph, version }) => {
    const snapshot = graph();
    return { snapshot, version: version(snapshot) };
  },
  parent: ({ graph }) => ({ snapshot: graph() }),
  as_of: ({ graph }) => ({ snapshot: graph(), timestamp: 2 ** 50 }),
  execute: ({ graph, one }) => ({ parent: graph(), query: `CREATE (n {id: 'made ${one([1, 2, 3])}'}) RETURN n` }),
  run: ({ graph, one }) => ({ snapshot: graph(), algorithm: one(["line_graph", "complement", "transitive_closure"]) }),
  generate: ({ one }) => ({ generator: one(["karate_club_graph", "petersen_graph"]) }),
  from_bytes: ({ graph, twin }) => twin("to_bytes", { snapshot: graph() }),
  rdf_parse: ({ triples }) => ({ format: "turtle", data: `${SHACL} :Q rdfs:subClassOf :P . ${triples()}` }),
  rdf_commit: ({ document, triples }) => ({ parent: document(), format: "turtle", data: `${SHACL} :Q rdfs:subClassOf :P . ${triples()}` }),
  rdf_append: ({ document, triples }) => ({ parent: document(), format: "turtle", data: `${SHACL} ${triples()}` }),
  sparql_update: ({ document, triples }) => ({ parent: document(), update: `PREFIX : <http://e/> INSERT DATA { ${triples()} } ; DELETE DATA { :a a :Q }` }),
  sparql_query: ({ document }) => ({ snapshot: document(), query: "CONSTRUCT { ?s a ?o } WHERE { ?s a ?o }", output: "snapshot" }),
  index: ({ plain, document, kindOf, one, rarely }) => {
    const [kind, options] = one(kindOf("reasoner") && one([true, false]) ? KINDS.filter(([kind]) => kind === "shacl") : rarely(KINDS, ([kind]) => kind));
    const about = { shacl: { reasoner: kindOf("reasoner") }, shaclGiven: { snapshot: document(), shapes: document(), shapes_imports: { "urn:i": document() } } };
    return { kind: kind === "shaclGiven" ? "shacl" : kind, ...about[kind] ?? { snapshot: ["reasoner", "standing_sparql"].includes(kind) ? document() : plain() }, ...options };
  },
  index_at: ({ indexes, one, within, kindOf, rarely }) => {
    const [index, { lineage, reasoner }] = one(rarely([...indexes], ([, { kind }]) => kind)) ?? [undefined, {}];
    return reasoner && one([true, false]) ? { index, reasoner: kindOf("reasoner") } : { index, snapshot: within(lineage) };
  },
  shacl_report: ({ kindOf }) => ({ index: kindOf("shacl") }),
  ontology_materialize: ({ kindOf }) => ({ index: kindOf("reasoner") }),
  ontology_integrate: ({ document }) => ({ a: document(), b: document(), alignment: [] }),
  lp_create: ({ one }) => ({ objective: [one([1, 2]), 3], maximize: true, constraints: [[[1, 2], "<=", 4], [[3, 1], "<=", 6]] }),
  lp_update: ({ programs, one }) => ({ program: one([...programs]), rhs: { 0: one([3, 5, 8]) } }),
  release: ({ snapshots, indexes, programs, one }) => {
    const some = (list) => [...list].filter(() => one([true, false, false]));
    return { snapshots: some(snapshots.keys()), indexes: some(indexes.keys()), programs: some(programs) };
  },
};
const KINDS = [
  ["pagerank", { tolerance: 1e-3 }], ["components", { weak: true, policy: "dynamic" }], ["shortest_paths", { source: "a" }], ["strong_components", {}],
  ["max_flow", { source: "a", sink: "c" }], ["dominators", { root: "a" }], ["core_numbers", {}], ["triangles", {}], ["spanning_forest", {}],
  ["datalog", { program: "reach(X, Y) :- edge(X, Y). reach(X, Z) :- reach(X, Y), edge(Y, Z)." }], ["standing_query", { query: "MATCH (n) RETURN n" }],
  ["standing_sparql", { query: "SELECT ?s ?o { ?s a ?o }" }], ["reasoner", { policy: "dynamic" }], ["reasoner", {}],
  ["shacl", { shapes_data: SHAPES }], ["shacl", { shapes_data: SHAPES }], ["shaclGiven", {}],
];
/** Those that leave no handle. */
const readers = new Set(`version info content history node_history edge_history node_attr_history edge_attr_history parallel_edge_history diff
  diff_by_content merge_changes merge_bases common_ancestor is_ancestor query query_explain query_history sparql_query_history datalog_history
  ontology_history shacl_history linear_program lp_solve to_bytes rdf_parse_dataset rdf_serialize rdf_canonicalize jsonld_expand jsonld_compact sparql_explain
  sparql_read_results index_read paths_changes components_changes datalog_changes datalog_explain index_explain datalog standing_changes standing_timeline
  datalog_timeline shacl_timeline ontology_timeline shacl_validate shacl_changes shacl_check shacl_explain ontology_changes ontology_rules
  ontology_align ontology_evaluate ontology_repair ontology_generate handles`.split(/\s+/));

const page = await readFile(new URL("../../docs/wasm.md", import.meta.url), "utf8");
const operations = new Set(page.split("\n| `op` | Fields | Result |\n")[1].split("\n\n")[0].split("\n")
  .flatMap((row) => [...row.split("|")[1].matchAll(/`(\w+)`/g)].map(([, name]) => name)).filter((name) => name !== "kind"));
check("the test of stopped engines makes everything that the engine can hold", () => {
  assert.ok(operations.size > 80);
  // A new operation belongs into `makers` if it leaves a handle, and `Holdings` in engine.js has to know what it uses.
  assert.deepEqual([...operations].filter((name) => !Object.hasOwn(makers, name) && !readers.has(name)), []);
  assert.deepEqual([...Object.keys(makers), ...readers].filter((name) => !operations.has(name)), []);
});

await (async () => {
  const worked = new Set();
  const moved = new Set();
  for (let seed = 1; seed <= 20; seed++) {
    const below = random(seed * 7919);
    const one = (list) => list[below(list.length)];
    // The twin is never stopped. It is asked first, so that it says what the next requests can be about.
    const twin = await load(module);
    const engine = await Engine.load(module, spawn);
    const snapshots = new Map(); // handle -> its lineage
    const indexes = new Map(); // handle -> { kind, snapshot, lineage, reasoner }
    const programs = new Set();
    const documents = new Set();
    const ask = (op, fields) => twin.call(op, fields);
    const context = {
      one, snapshots, indexes, programs, documents,
      twin: ask,
      graph: () => one([...snapshots.keys()]),
      document: () => one([...documents]),
      plain: () => one([...snapshots.keys()].filter((handle) => !documents.has(handle))),
      related: (snapshot) => context.within(snapshots.get(snapshot)),
      within: (lineage) => one([...snapshots.keys()].filter((handle) => snapshots.get(handle) === lineage)),
      // Half of the time only those of a list whose kind of index has not been moved yet.
      rarely: (list, kindOf) => {
        const left = list.filter((item) => !moved.has(kindOf(item)));
        return left.length && one([true, false]) ? left : list;
      },
      kindOf: (kind) => one([...indexes].filter(([, index]) => index.kind === kind).map(([handle]) => handle)),
      version: (snapshot) => one(ask("history", { snapshot })).version,
      edits: () => {
        const [u, v] = [one([..."abc"]), one([..."bcd"])];
        return one([[{ op: "add_edge", u, v, weight: 1 + below(3) }], [{ op: "set_node_attr", id: u, key: "k", value: below(9) }], []]);
      },
      triples: () => one([":a a :Q .", ":b a :Q .", ":c a :P .", ":a :name 'A' .", ":b :name 'B' ."]),
    };
    const settled = async (call) => {
      try {
        return encode({ ok: await call() });
      } catch (e) {
        assert.equal(e.name === "StoppedError" || !e.kind, false, `${e}`);
        return encode({ error: { ...e, name: e.name, message: e.message } });
      }
    };
    /** Everything that can be read of what is held, by `send`. */
    const everything = async (send) => {
      const read = (op, fields) => settled(() => send(op, fields));
      const all = [await read("handles", {})];
      for (const snapshot of snapshots.keys()) {
        for (const [op, fields] of [["info"], ["to_bytes"], ["history"], ["content", { typed: true }]]) all.push([op, snapshot, await read(op, { snapshot, ...fields })]);
        for (const id of ["a", "http://e/a"]) all.push(["node_history", snapshot, await read("node_history", { snapshot, id })]);
      }
      for (const [index, { kind }] of indexes) all.push([kind, index, await read("index_read", { index })]);
      for (const program of programs) all.push(["program", program, await read("lp_solve", { program })]);
      return all;
    };
    const compare = async (when) => {
      const [expected, actual] = [await everything(async (op, fields) => ask(op, fields)), await everything((op, fields) => engine.call(op, fields))];
      for (const [i, item] of expected.entries()) assert.deepEqual(actual[i], item, `seed ${seed}, ${when}`);
    };
    const log = [];
    for (let step = 1; step <= 90; step++) {
      const op = step === 1 ? "create" : step === 2 ? "rdf_parse" : one([...Object.keys(makers), "release", "release", "index", "index", "index_at", "index_at", "shacl_report"]);
      let fields;
      try {
        fields = makers[op](context);
      } catch (e) {
        if (!(e instanceof Error) || !e.kind) throw e;
      }
      if (!fields || Object.values(fields).includes(undefined)) continue;
      log.push(`${op} ${JSON.stringify(encode(fields)).slice(0, 200)}`);
      const expected = await settled(async () => ask(op, fields));
      const actual = await settled(() => engine.call(op, fields));
      assert.deepEqual(actual, expected, `seed ${seed}: ${log.join("\n")}`);
      const result = expected.ok;
      if (!result) continue;
      worked.add(op);
      const of = fields.snapshot ?? indexes.get(fields.reasoner ?? fields.index)?.snapshot;
      const held = (made, kind) => {
        const at = op === "advance" ? result.snapshot : of;
        const lineage = made.version?.split(":")[0] ?? snapshots.get(at);
        indexes.set(made.index, { kind, snapshot: at, lineage, reasoner: fields.reasoner ?? indexes.get(fields.index)?.reasoner });
        worked.add(kind);
        if (op !== "index") moved.add(kind);
      };
      if (op === "release") {
        for (const snapshot of fields.snapshots) snapshots.delete(snapshot), documents.delete(snapshot);
        for (const index of fields.indexes) indexes.delete(index);
        for (const program of fields.programs) programs.delete(program);
      } else if (op === "index" || op === "index_at") held(result, fields.kind ?? indexes.get(fields.index).kind);
      else if (Number.isInteger(result.program)) programs.add(result.program);
      else if (Number.isInteger(result.snapshot)) {
        snapshots.set(result.snapshot, result.version.split(":")[0]);
        const source = fields.parent ?? fields.snapshot ?? fields.ours;
        if (op.startsWith("rdf_") || op.startsWith("sparql_") || op.startsWith("shacl_") || op.startsWith("ontology_") || documents.has(source)) documents.add(result.snapshot);
        for (const [i, made] of (result.indexes ?? []).entries()) held(made, indexes.get(fields.indexes[i]).kind);
      }
      if (step % 15 === 0) {
        await interrupt(engine);
        await compare(`stopped after\n${log.join("\n")}`);
      }
    }
    await interrupt(engine);
    await compare(`stopped after\n${log.join("\n")}`);
    await threads.at(-1).terminate();
  }
  check("an engine that is stopped again and again holds what one holds that never was", () => {
    assert.deepEqual(Object.keys(makers).filter((op) => !worked.has(op)), []);
    assert.deepEqual(KINDS.map(([kind]) => kind).filter((kind) => kind !== "shaclGiven" && !(worked.has(kind) && moved.has(kind))), []);
  });
})();
for (const thread of threads) await thread.terminate(); // the last one waits for calls, and Node.js for it
console.log(`${checks} playground checks passed`);

