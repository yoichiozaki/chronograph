// Smoke test of the real WebAssembly module through the JavaScript wrapper. CI's `wasm` job runs
// it; no `scripts/verify.py` profile does (see docs/verification.md). By hand:
//   cargo build --locked --profile wasm --target wasm32-unknown-unknown -p chronograph-wasm
//   node tests/wasm/smoke.mjs [path/to/chronograph_wasm.wasm]
//
// It exercises what only the wasm32 build can get wrong: the exports and memory protocol,
// memory growth during a request, the single-threaded fallback of the parallel algorithms,
// hashing and allocation at runtime, exact integers through BigInt, error reporting, and
// floating-point results that must have the same bits as those of the native library.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { runInNewContext } from "node:vm";
import { Chronograph, ChronographError, decode, encode, float, Float64, load } from "../../site/playground/chronograph.js";

const path = process.argv[2] ?? "target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm";
const bytes = await readFile(path);
const module = await WebAssembly.compile(bytes);
const { exports } = await WebAssembly.instantiate(module);
const cg = new Chronograph({ exports });
/** One request and its response as they cross the boundary, without the wrapper's conversions. */
const raw = (fields) => {
  const request = Buffer.from(JSON.stringify(fields));
  new Uint8Array(exports.memory.buffer, exports.cg_input(request.length), request.length).set(request);
  const length = exports.cg_call(request.length);
  return JSON.parse(Buffer.from(exports.memory.buffer, exports.cg_output(), length).toString()).ok;
};
let checks = 0;
const check = (label, fn) => {
  fn();
  checks += 1;
  console.log(`ok - ${label}`);
};

check("version and algorithm list", () => {
  const v = cg.version();
  assert.match(v.version, /^\d+\.\d+\.\d+/);
  assert.ok(v.algorithms.length >= 150, `${v.algorithms.length} algorithms`);
  assert.ok(v.algorithms.includes("pagerank"));
});

check("exchange refuses half a character, which UTF-8 cannot hold", () => {
  const request = (id) => `{"op":"create","edits":[{"op":"add_node","id":"${id}"}]}`;
  const handles = cg.call("handles");
  for (const id of ["\ud800", "a\udc00", "\udc00\ud800"]) {
    const { ok, error } = JSON.parse(cg.exchange(request(id)));
    assert.deepEqual([ok, error?.name, error?.kind], [undefined, "RequestError", "InvalidValue"]);
  }
  assert.throws(() => cg.exchange({ op: "version" }), TypeError);
  assert.deepEqual(cg.call("handles"), handles);
  const { snapshot } = JSON.parse(cg.exchange(request("\u{1f600}"))).ok;
  assert.equal(cg.content(snapshot).nodes[0].id, "\u{1f600}");
  cg.release([snapshot]);
});

check("RDF, SPARQL, SHACL, Datalog and linear program shorthands", () => {
  const data = "<urn:a> <urn:p> <urn:b> .";
  const { snapshot } = cg.rdfParse(data, "turtle");
  assert.equal(cg.rdfSerialize(snapshot, "ntriples").data.trim(), data);
  const query = "ASK { <urn:a> <urn:p> <urn:c> }";
  assert.equal(cg.sparqlQuery(snapshot, query).boolean, false);
  assert.equal(cg.sparqlExplain(snapshot, query).steps[0].rows, null);
  assert.equal(cg.sparqlExplain(snapshot, "SELECT * { ?s ?p ?o }", {}, true, { max_solutions: 5 }).steps[0].rows, 1);
  assert.throws(() => cg.sparqlExplain(snapshot, "SELECT * { ?s ?p ?o }", {}, true, { max_solutions: 0 }), { name: "LimitExceededError" });
  assert.equal(cg.sparqlReadResults('{"head":{},"boolean":true}', "json").boolean, true);
  const next = cg.sparqlUpdate(snapshot, "INSERT DATA { <urn:a> <urn:p> <urn:c> }", {}, { message: "add c" });
  assert.equal(cg.sparqlQuery(next.snapshot, query).boolean, true);
  assert.deepEqual(cg.sparqlQueryHistory(next.snapshot, query), cg.call("sparql_query_history", { snapshot: next.snapshot, query }));
  assert.deepEqual(cg.shaclValidate(snapshot, { shapes_data: "" }), { conforms: true, results: [], missing_imports: [] });
  // The shapes are in the graph that is imported, and that one imports another, which nobody has given.
  const sh = "PREFIX sh: <http://www.w3.org/ns/shacl#> PREFIX owl: <http://www.w3.org/2002/07/owl#>";
  const library = `${sh} <urn:lib> owl:imports <urn:more> . <urn:S> sh:targetNode <urn:a> ; sh:node [ sh:property [ sh:path <urn:p> ; sh:maxCount 0 ] ] .`;
  const shapes = { shapes_data: `${sh} <urn:mine> owl:imports <urn:lib> .`, shapes_imports: { "urn:lib": { data: library, format: "turtle" } } };
  const checked = cg.shaclValidate(snapshot, shapes);
  assert.deepEqual([checked.conforms, checked.missing_imports], [false, ["urn:more"]]);
  const spans = cg.shaclHistory(snapshot, shapes);
  assert.deepEqual([spans.spans.map(({ row }) => row), spans.missing_imports], [checked.results, ["urn:more"]]);
  const validator = cg.call("index", { kind: "shacl", snapshot, ...shapes });
  for (const details of [false, true]) {
    const report = cg.shaclReport(validator.index, { details });
    assert.equal(cg.rdfSerialize(report.snapshot, "ntriples").data.includes("<http://www.w3.org/ns/shacl#detail>"), details);
    cg.release([report.snapshot]);
  }
  cg.release([], [validator.index]);
  const program = "p(X) :- node(X).";
  assert.deepEqual(cg.datalog(snapshot, program), cg.call("datalog", { snapshot, program }));
  const constraints = [[[1], "<=", 3]];
  assert.deepEqual(cg.linearProgram([1], constraints, new Map([["maximize", true]])),
    cg.call("linear_program", { objective: [1], constraints, maximize: true }));
  assert.throws(() => cg.rdfSerialize(snapshot, "turtle", { snapshot }), TypeError);
  cg.release([snapshot, next.snapshot]);
});

const base = cg.create({
  directed: false,
  message: "base",
  edits: [
    ..."abcdef".split("").map((id) => ({ op: "add_node", id })),
    { op: "add_edge", u: "a", v: "b", weight: 1 },
    { op: "add_edge", u: "b", v: "c", weight: 2 },
    { op: "add_edge", u: "a", v: "c", weight: 2 },
    { op: "add_edge", u: "c", v: "d", weight: 1 },
    { op: "add_edge", u: "d", v: "e", weight: 3 },
    { op: "add_edge", u: "e", v: "f", weight: 1 },
  ],
});

check("create, commit, diff and merge", () => {
  assert.equal(base.nodes, 6);
  assert.equal(base.edges, 6);
  const left = cg.commit(base.snapshot, [{ op: "set_weight", u: "a", v: "b", weight: 9 }], "left");
  const right = cg.commit(base.snapshot, [{ op: "add_node", id: "g" }], "right");
  const d = cg.diff(base.snapshot, left.snapshot);
  assert.deepEqual(d.weight_changes, [["a", "b", 1, 9]]);
  const changes = cg.mergeChanges(left.snapshot, right.snapshot);
  const merged = cg.merge(left.snapshot, right.snapshot, "both");
  assert.equal(merged.nodes, 7);
  assert.deepEqual(changes, cg.diff(left.snapshot, merged.snapshot));
  assert.deepEqual(cg.call("merge_bases", { a: merged.snapshot, b: right.snapshot }), [right.version]);
  assert.deepEqual(
    cg.history(merged.snapshot).map((e) => e.message),
    ["base", "left", "both"],
  );
});

check("merge conflicts throw ChronographError with details", () => {
  const x = cg.commit(base.snapshot, [{ op: "set_weight", u: "a", v: "b", weight: 5 }]);
  const y = cg.commit(base.snapshot, [{ op: "set_weight", u: "a", v: "b", weight: 6 }]);
  assert.throws(
    () => cg.merge(x.snapshot, y.snapshot),
    (e) =>
      e instanceof ChronographError &&
      e.name === "MergeConflictError" &&
      e.details.conflicts[0].kind === "edge" &&
      e.details.conflicts[0].ours === 5,
  );
});

check("exact 64-bit weights through BigInt", () => {
  const max = 18446744073709551615n;
  const s = cg.commit(base.snapshot, [{ op: "set_weight", u: "e", v: "f", weight: max }]);
  const edge = cg.content(s.snapshot).edges.find((e) => e.u === "e" && e.v === "f");
  assert.equal(edge.weight, max);
  assert.throws(
    () => cg.commit(base.snapshot, [{ op: "set_weight", u: "e", v: "f", weight: max + 1n }]),
    (e) => e.name === "RequestError",
  );
  assert.throws(
    () => cg.commit(base.snapshot, [{ op: "set_weight", u: "e", v: "f", weight: 1.5 }]),
    (e) => e.name === "RequestError",
  );
});

check("integral numbers beyond the safe range are sent as the integers they hold", () => {
  for (const sign of [1n, -1n]) {
    const exact = sign * 1000000000000000128n;
    const w = Number(exact);
    assert.equal(BigInt(w), exact, "the number holds this integer exactly");
    assert.deepEqual(encode(w), { $int: exact.toString() });
    const s = cg.commit(base.snapshot, [{ op: "set_node_attr", id: "a", key: "num", value: { n: w, list: [w] } }]);
    const num = cg.content(s.snapshot).nodes.find((n) => n.id === "a").attrs.num;
    assert.equal(num.n, exact);
    assert.equal(num.list[0], exact);
  }
  const s = cg.commit(base.snapshot, [{ op: "set_weight", u: "e", v: "f", weight: Number(1000000000000000128n) }]);
  assert.equal(cg.content(s.snapshot).edges.find((e) => e.u === "e" && e.v === "f").weight, 1000000000000000128n);
  assert.equal(encode(Number.MAX_SAFE_INTEGER), Number.MAX_SAFE_INTEGER);
  assert.equal(encode(-Number.MAX_SAFE_INTEGER), -Number.MAX_SAFE_INTEGER);
  assert.deepEqual(encode(2 ** 53), { $int: "9007199254740992" });
  assert.deepEqual(encode(-0), { $float: "0x8000000000000000" });
  assert.equal(encode(2.5), 2.5);
  // float() keeps an integral value a float, and float fields accept integral numbers of any size.
  const f = cg.commit(base.snapshot, [{ op: "set_node_attr", id: "a", key: "f", value: float(2 ** 60) }]);
  const stored = cg.content(f.snapshot).nodes.find((n) => n.id === "a").attrs.f;
  assert.equal(typeof stored, "number", "a float comes back as a number, an integer beyond 2^53 as a BigInt");
  assert.equal(stored, 2 ** 60);
  const layout = cg.run(base.snapshot, "circular_layout", { scale: 1e300 });
  assert.ok(layout.every(([, [x, y]]) => Number.isFinite(x) && Number.isFinite(y) && Math.abs(x) <= 1e300));
  assert.ok(layout.some(([, [x]]) => Math.abs(x) > 1e299));
});

check("attribute values round-trip (BigInt, NaN, -0, tag-like keys)", () => {
  const value = { big: -9223372036854775808n, nan: NaN, inf: -Infinity, zero: -0, esc: { $int: "x" }, list: [1, 2.5, null] };
  const s = cg.commit(base.snapshot, [{ op: "set_node_attr", id: "a", key: "v", value }]);
  const node = cg.content(s.snapshot).nodes.find((n) => n.id === "a");
  assert.deepEqual(node.attrs.v, value);
  assert.ok(Object.is(node.attrs.v.zero, -0));
  assert.deepEqual(decode(JSON.parse(JSON.stringify(encode(value)))), value);
  const asInt = cg.commit(base.snapshot, [{ op: "set_node_attr", id: "a", key: "k", value: 1 }]);
  const asFloat = cg.commit(base.snapshot, [{ op: "set_node_attr", id: "a", key: "k", value: float(1) }]);
  assert.notEqual(asInt.digest, asFloat.digest, "Int(1) and Float(1.0) are different values");
});

check("a tag name as the only key of attrs, of params or of a node-keyed map keeps its meaning", () => {
  for (const key of ["$int", "$float", "$map"]) {
    for (const value of ["5", 5, { inner: 1 }, { [key]: "x" }]) {
      const attrs = { [key]: value };
      const multi = cg.create({ multigraph: true, edits: [
        { op: "add_node", id: "a", attrs }, { op: "add_node", id: "b" },
        { op: "add_parallel_edge", u: "a", v: "b", key: "k", weight: 1, attrs },
      ] });
      const c = cg.content(multi.snapshot);
      assert.deepEqual(c.nodes.find((n) => n.id === "a").attrs, attrs);
      assert.deepEqual(c.parallel[0].attrs, attrs);
      const simple = cg.create({ edits: [{ op: "add_node", id: "a" }, { op: "add_node", id: "b" }, { op: "add_edge", u: "a", v: "b", weight: 1, attrs }] });
      assert.deepEqual(cg.content(simple.snapshot).edges[0].attrs, attrs);
      cg.release([multi.snapshot, simple.snapshot]);
    }
    const s = cg.create({ edits: [{ op: "add_node", id: key }, { op: "add_node", id: "z" }, { op: "add_edge", u: key, v: "z", weight: 1 }, { op: "add_edge", u: "z", v: key, weight: 1 }] });
    const ppr = new Map(cg.run(s.snapshot, "personalized_pagerank", { personalization: { [key]: 1 } }));
    assert.ok(ppr.get(key) > ppr.get("z"), `${key}: ${[...ppr]}`);
    assert.deepEqual(cg.query(s.snapshot, "RETURN 1", { [key]: "5" }).rows, [[1]]);
    cg.release([s.snapshot]);
  }
});

check("change sets keep integral floats floats when replayed", () => {
  const nested = (x) => ({ list: [float(x), 1, [float(x)]], map: { f: float(x), i: 1, $int: float(x) } });
  const start = cg.commit(base.snapshot, [
    { op: "set_node_attr", id: "b", key: "old", value: float(3) },
    { op: "set_edge_attr", u: "a", v: "b", key: "old", value: nested(3) },
  ]);
  const target = cg.commit(start.snapshot, [
    { op: "set_node_attr", id: "a", key: "x", value: float(1) },
    { op: "set_node_attr", id: "a", key: "n", value: nested(2) },
    { op: "set_node_attr", id: "b", key: "old", value: float(4) },
    { op: "remove_edge_attr", u: "a", v: "b", key: "old" },
    { op: "set_edge_attr", u: "c", v: "d", key: "y", value: nested(5) },
  ]);
  for (const op of ["diff", "diff_by_content"]) {
    const diff = cg.call(op, { old: start.snapshot, new: target.snapshot });
    assert.equal(cg.call("apply_diff", { snapshot: start.snapshot, diff }).digest, target.digest, op);
  }
  const diff = cg.diff(start.snapshot, target.snapshot);
  const x = diff.node_attr_changes.find(([n, k]) => n === "a" && k === "x");
  assert.deepEqual(x, ["a", "x", null, float(1)]);
  assert.ok(x[3] instanceof Float64);
  assert.equal(x[3] + 1, 2, "Float64 works in arithmetic");
  // A replacement and a removal apply on their exact base (the old value is the float 1.0).
  const next = cg.commit(target.snapshot, [{ op: "set_node_attr", id: "a", key: "x", value: float(2) }]);
  assert.equal(cg.call("apply_diff", { snapshot: target.snapshot, diff: cg.diff(target.snapshot, next.snapshot) }).digest, next.digest);
  const back = cg.diff(target.snapshot, start.snapshot);
  assert.equal(cg.call("apply_diff", { snapshot: target.snapshot, diff: back }).digest, cg.call("info", { snapshot: start.snapshot }).digest);
  // Int(1) and Float(1.0) stay distinct through a replay.
  const asInt = cg.commit(start.snapshot, [{ op: "set_node_attr", id: "a", key: "x", value: 1 }]);
  const intDiff = cg.diff(start.snapshot, asInt.snapshot);
  assert.deepEqual(intDiff.node_attr_changes, [["a", "x", null, 1]]);
  assert.equal(cg.call("apply_diff", { snapshot: start.snapshot, diff: intDiff }).digest, asInt.digest);
  assert.notEqual(asInt.digest, cg.commit(start.snapshot, [{ op: "set_node_attr", id: "a", key: "x", value: float(1) }]).digest);
});

check("NaNs keep their sign and payload through the wrapper", () => {
  // Quiet and signalling, positive and negative; JavaScript numbers hold none of them reliably.
  const bits = ["0x7ff8000000000042", "0xfff8000000000000", "0xffffffffffffffff", "0x7ff0000000000001", "0xfff4000000000abc", "0x7ff8000000000000"];
  const tag = (i) => (i % 6 === 5 ? { $float: "NaN" } : { $float: bits[i % 6] });
  const attrs = (i) => ({ score: tag(i), list: [tag(i + 1), 1, [tag(i + 2)]], map: { inner: tag(i + 3), $int: tag(i + 4) } });
  const commit = (parent, edits) => raw({ op: "commit", parent, edits });
  const start = commit(raw({ op: "create", edits: ["a", "b"].map((id) => ({ op: "add_node", id })) }).snapshot, [
    { op: "add_edge", u: "a", v: "b", weight: 1, attrs: attrs(0) },
    { op: "set_node_attr", id: "a", key: "v", value: attrs(1) },
    { op: "set_node_attr", id: "b", key: "gone", value: tag(3) },
  ]);
  const target = commit(start.snapshot, [
    ...Object.entries(attrs(2)).map(([key, value]) => ({ op: "set_edge_attr", u: "a", v: "b", key, value })),
    { op: "set_node_attr", id: "a", key: "v", value: attrs(4) },
    { op: "remove_node_attr", id: "b", key: "gone" },
    ...bits.map((_, i) => ({ op: "set_node_attr", id: "b", key: `k${i}`, value: tag(i) })),
  ]);
  for (const op of ["diff", "diff_by_content"]) {
    for (const [from, to] of [[start, target], [target, start]]) {
      const diff = cg.call(op, { old: from.snapshot, new: to.snapshot });
      const replayed = cg.call("apply_diff", { snapshot: from.snapshot, diff });
      assert.equal(replayed.digest, to.digest, op);
      const content = (snapshot) => raw({ op: "content", snapshot });
      assert.deepEqual(content(replayed.snapshot), content(to.snapshot));
      assert.deepEqual(encode(diff), raw({ op, old: from.snapshot, new: to.snapshot }));
    }
  }
  // Read, they are Float64 objects that say which NaN they are; the ordinary one is a number.
  const read = cg.content(target.snapshot).nodes.find((n) => n.id === "b").attrs;
  bits.forEach((b, i) => {
    if (i === 5) return assert.ok(Object.is(read.k5, NaN));
    assert.ok(read[`k${i}`] instanceof Float64 && Number.isNaN(read[`k${i}`] + 1));
    assert.equal(read[`k${i}`].bits, b);
    assert.deepEqual(Float64.fromBits(BigInt(b)), read[`k${i}`]);
  });
  assert.notDeepEqual(read.k0, read.k1);
  const ours = cg.commit(target.snapshot, [{ op: "set_node_attr", id: "b", key: "k0", value: read.k1 }]);
  const theirs = cg.commit(target.snapshot, [{ op: "set_node_attr", id: "b", key: "k0", value: read.k2 }]);
  assert.throws(() => cg.merge(ours.snapshot, theirs.snapshot), ({ details: { conflicts: [c] } }) => c.ours.bits === bits[1] && c.theirs.bits === bits[2]);
  // Other floats have no bits to remember, and what is not 64 bits is refused.
  assert.deepEqual(Float64.fromBits("0x3FF0000000000000"), float(1));
  assert.ok(!("bits" in Float64.fromBits(0x7ff8000000000000n)) && !("bits" in float(NaN)));
  for (const bad of ["0x1", "NaN", -1n, 2n ** 64n, 5, undefined]) assert.throws(() => Float64.fromBits(bad), RangeError);
});

check("queries with parameters", () => {
  const r = cg.query(base.snapshot, "MATCH (a)-[r]-(b) WHERE weight(r) >= $min AND id(a) < id(b) RETURN id(a) AS a, id(b) AS b ORDER BY a", { min: 2 });
  assert.deepEqual(r.columns, ["a", "b"]);
  assert.deepEqual(r.kinds, ["node", "node"]);
  assert.deepEqual(r.rows, [["a", "c"], ["b", "c"], ["d", "e"]]);
  assert.throws(() => cg.query(base.snapshot, "MATCH (n) RETURN 😀"), (e) => e.name === "QuerySyntaxError" && e.details.position === 17);
});

check("execute commits a statement on a branch", () => {
  const text = "MATCH (a) WHERE id(a) = $a CREATE (a)-[:T {weight: 5}]->(n:New {name: 'x'}) RETURN id(n) AS n";
  const r = cg.execute(base.snapshot, text, { a: "a" }, "add", 9);
  assert.deepEqual([r.columns, r.kinds, r.rows, r.message, r.timestamp, r.nodes], [["n"], ["node"], [["6"]], "add", 9, 7]);
  assert.deepEqual(r.counters, {
    nodes_created: 1, nodes_deleted: 0, edges_created: 1, edges_deleted: 0, properties_set: 2, labels_added: 1, labels_removed: 0,
  });
  assert.deepEqual(cg.query(r.snapshot, "MATCH (n:New)-[e:T]-(a) RETURN id(a), weight(e), n.name").rows, [["a", 5, "x"]]);
  const handles = cg.call("handles");
  assert.throws(() => cg.execute(base.snapshot, "MATCH (n) DELETE n"), (e) => e.name === "InvalidValueError");
  assert.throws(() => cg.execute(base.snapshot, "CREATE (n {s: '😀'}) SET"), (e) => e.name === "QuerySyntaxError" && e.details.position === 24);
  assert.deepEqual(cg.call("handles"), handles);
  assert.throws(() => cg.query(base.snapshot, "CREATE (n)"), (e) => e.name === "QuerySyntaxError" && /execute/.test(e.message));
});

check("statements nest up to the limit on the module's 1 MiB stack", () => {
  const nest = (open, inner, close, n) => open.repeat(n) + inner + close.repeat(n);
  const value = (text) => cg.query(base.snapshot, text).rows[0][0];
  // Everything that one level of nesting can hold, and the constructs that take the most stack.
  assert.equal(value(`RETURN ${nest("(", "1", ")", 128)}`), 1);
  assert.equal(value(`RETURN ${nest("EXISTS { MATCH (n)-->(m) WHERE ", "true", " }", 128)}`), true);
  assert.equal(value(`RETURN ${nest("EXISTS { MATCH (n) WITH n ORDER BY n WHERE ", "true", " }", 128)}`), true);
  const all = "false OR false XOR true AND true = 1 IN [1, 2] + 1 * CASE WHEN ";
  assert.equal(value(`RETURN ${nest(all, "true", " THEN 1 END", 128)}`), true);
  // (These multiply by a boolean, which is an error, but only once the innermost level has a value.)
  const operators = "false OR false XOR true AND true = 1 IN [1, 2] + 1 * ";
  for (const [open, inner, close] of [["EXISTS { MATCH (n)-[{k: ", "1", "}]->() }"], ["EXISTS { MATCH (n) WITH n ORDER BY n WHERE ", "true", " }"]]) {
    assert.throws(() => value(`RETURN ${nest(operators + open, inner, close, 128)}`), (e) => e.name === "InvalidValueError" && /cannot apply Mul/.test(e.message));
  }
  const loops = Array.from({ length: 127 }, (_, i) => `FOREACH (x${i} IN [1] | `).join("");
  assert.equal(cg.execute(base.snapshot, `${loops}CREATE (:T)${")".repeat(127)}`).counters.nodes_created, 1);
  for (const [open, inner, close] of [["(", "1", ")"], ["[", "1", "]"], ["{k: ", "1", "}"], ["NOT ", "true", ""], [all, "true", " THEN 1 END"]]) {
    for (const levels of [129, 100_000]) {
      assert.throws(() => value(`RETURN ${nest(open, inner, close, levels)}`), (e) => e.name === "QuerySyntaxError" && /nested more than 128 levels deep/.test(e.message));
    }
  }
  // Operands, clauses and steps do not nest.
  assert.equal(value(`RETURN ${Array(100_000).fill("1").join(" + ")}`), 100_000);
  assert.equal(value(`MATCH (a) ${"MATCH (a) ".repeat(20_000)}RETURN count(*)`), 6);
  assert.equal(value(`MATCH (a)${"-->()".repeat(20_000)} RETURN count(*)`), 0);
  // The stack is as it was: the module still works.
  assert.equal(value("RETURN 1 + 2"), 3);
});

check("query counts and length bounds at 2^32 do not wrap", () => {
  // usize has 32 bits here; the native query tests expect the same rows.
  const ab = cg.create({
    directed: true,
    edits: [
      { op: "add_node", id: "a" },
      { op: "add_node", id: "b" },
      { op: "add_edge", u: "a", v: "b", weight: 1 },
    ],
  }).snapshot;
  const rows = (text, params) => cg.query(ab, text, params).rows;
  for (const k of ["4294967295", "4294967296", "4294967297", "9223372036854775807"]) {
    assert.deepEqual(rows(`MATCH (n) RETURN n SKIP ${k}`), [], k);
    assert.deepEqual(rows(`MATCH (n) RETURN n LIMIT ${k}`), [["a"], ["b"]], k);
    for (const p of [`[*${k}]`, `[*${k}..]`, `[*2..${k}]`]) {
      assert.deepEqual(rows(`MATCH (n)-${p}->(m) RETURN n, m`), [], p);
    }
    assert.deepEqual(rows(`MATCH (n)-[*0..${k}]->(m) RETURN n, m`), [["a", "a"], ["a", "b"], ["b", "b"]], k);
    assert.deepEqual(rows(`MATCH (n)-[*1..${k}]->(m) RETURN n, m`), [["a", "b"]], k);
  }
  assert.deepEqual(rows("MATCH (n) RETURN n SKIP $k", { k: 4294967296 }), []);
  assert.deepEqual(rows("MATCH (n) RETURN n LIMIT $k", { k: 4294967296 }), [["a"], ["b"]]);
  cg.release([ab]);
});

check("time travel and snapshots as bytes", () => {
  const t1 = cg.commit(base.snapshot, [{ op: "add_node", id: "x" }], "t1", 100);
  const t2 = cg.commit(t1.snapshot, [{ op: "remove_node", id: "x" }], "t2", 200);
  assert.equal(cg.call("as_of", { snapshot: t2.snapshot, timestamp: 150 }).nodes, 7);
  const { data } = cg.call("to_bytes", { snapshot: t2.snapshot });
  const back = cg.call("from_bytes", { data });
  assert.equal(back.digest, t2.digest);
});

check("parallel algorithms fall back to one thread; results are deterministic", () => {
  // Large enough to take the threaded path of betweenness on native targets.
  const n = 400;
  const edits = [];
  for (let i = 0; i < n; i++) edits.push({ op: "add_node", id: `n${i}` });
  for (let i = 0; i < n; i++) {
    for (const step of [1, 7, 31]) edits.push({ op: "add_edge", u: `n${i}`, v: `n${(i + step) % n}`, weight: 1 + ((i * step) % 5) });
  }
  const big = cg.create({ directed: false, edits });
  const a = cg.run(big.snapshot, "betweenness_centrality");
  const b = cg.run(big.snapshot, "betweenness_centrality");
  assert.equal(a.length, n);
  assert.deepEqual(a, b);
  const pr = cg.run(big.snapshot, "pagerank");
  assert.ok(pr.converged);
  const total = pr.scores.reduce((sum, [, x]) => sum + x, 0);
  assert.ok(Math.abs(total - 1) < 1e-9, `PageRank sums to ${total}`);
  cg.release([big.snapshot]);
});

check("memory growth during a request", () => {
  const edits = [];
  for (let i = 0; i < 30000; i++) edits.push({ op: "add_node", id: `node-${i}-${"x".repeat(20)}` });
  const before = cg.call("handles").snapshots;
  const huge = cg.create({ edits });
  assert.equal(huge.nodes, 30000);
  assert.equal(cg.content(huge.snapshot).nodes.length, 30000);
  cg.release([huge.snapshot]);
  assert.equal(cg.call("handles").snapshots, before);
});

check("products of two counts need not fit 32 bits", () => {
  // A hub with 70,000 neighbors, of which two are adjacent.
  const star = cg.call("generate", { generator: "star_graph", args: { n: 70_000 } });
  const s = cg.commit(star.snapshot, [{ op: "add_edge", u: "1", v: "2", weight: 1 }]);
  const pairs = 70_000 * 69_999;
  assert.equal(new Map(cg.run(s.snapshot, "clustering")).get("0"), 2 / pairs);
  assert.equal(cg.run(s.snapshot, "transitivity"), 6 / (pairs + 4));
  cg.release([star.snapshot, s.snapshot]);
});

check("incremental shortest paths move between versions", () => {
  const index = cg.call("index", { snapshot: base.snapshot, kind: "shortest_paths", source: "a" });
  const next = cg.commit(base.snapshot, [{ op: "add_edge", u: "a", v: "e", weight: 1 }]);
  const moved = cg.call("index_at", { index: index.index, snapshot: next.snapshot });
  assert.equal(moved.mode, "incremental");
  assert.deepEqual(cg.call("index_read", { index: moved.index, node: "f" }), { distance: 2, path: ["a", "e", "f"] });
});

check("components_changes lists the nodes whose component has another name", () => {
  const index = cg.call("index", { snapshot: base.snapshot, kind: "components" });
  const cut = cg.commit(base.snapshot, [{ op: "remove_edge", u: "c", v: "d" }]);
  const moved = cg.call("index_at", { index: index.index, snapshot: cut.snapshot });
  const changes = cg.call("components_changes", { index: index.index, other: moved.index });
  assert.deepEqual(changes, [["d", "a", "d"], ["e", "a", "d"], ["f", "a", "d"]]);
  assert.deepEqual(cg.call("index_read", { index: moved.index, node: "f" }), { component_size: 3, representative: "d" });
  cg.release([cut.snapshot], [index.index, moved.index]);
});

check("the indexes of the structure move between versions and answer for nodes and pairs", () => {
  const next = cg.commit(base.snapshot, [{ op: "add_edge", u: "b", v: "d", weight: 2n ** 60n }]);
  const move = (kind, args = {}) => {
    const built = cg.call("index", { snapshot: base.snapshot, kind, policy: "dynamic", ...args });
    const moved = cg.call("index_at", { index: built.index, snapshot: next.snapshot });
    const read = (of = {}) => cg.call("index_read", { index: moved.index, ...of });
    return { built, moved, read, release: () => cg.release([], [built.index, moved.index]) };
  };
  const triangles = move("triangles");
  assert.deepEqual([triangles.built.triangle_count, triangles.moved.triangle_count], [1, 2]);
  assert.deepEqual(triangles.read({ node: "b" }), { triangles: 2, clustering: 2 / 3 });
  const cores = move("core_numbers");
  assert.deepEqual([cores.moved.degeneracy, cores.read({ node: "f" })], [2, { core_number: 1 }]);
  const flow = move("max_flow", { source: "a", sink: "d" });
  assert.deepEqual([flow.built.value, flow.moved.value], [1, 3]);
  assert.deepEqual(flow.read({ node: "d" }), { on_source_side: false });
  const forest = move("spanning_forest");
  assert.deepEqual([forest.moved.total_weight, forest.read({ node: "b", other: "d" })], [8, { in_forest: false }]);
  const tree = move("dominators", { root: "a" });
  assert.deepEqual([tree.built.reachable_count, tree.read({ node: "d", other: "f" })], [6, { dominates: true }]);
  for (const index of [triangles, cores, flow, forest, tree]) index.release();

  const ring = cg.create({ directed: true, edits: ["a", "b"].map((id) => ({ op: "add_node", id })) });
  const strong = cg.call("index", { snapshot: ring.snapshot, kind: "strong_components" });
  const arc = cg.commit(ring.snapshot, [{ op: "add_edge", u: "a", v: "b", weight: 1 }]);
  const moved = cg.call("index_at", { index: strong.index, snapshot: arc.snapshot });
  assert.deepEqual(
    cg.call("index_read", { index: moved.index, node: "a", other: "b" }),
    { strongly_connected: false, reaches: true },
  );
  assert.throws(() => cg.call("index_read", { index: moved.index, other: "b" }), /request\.node/);
  cg.release([next.snapshot, ring.snapshot, arc.snapshot], [strong.index, moved.index]);
});

check("minimum-cost flows take demands and capacities", () => {
  const unit = 2n ** 60n;
  const demand = { a: -2n * unit, c: 2n * unit };
  // Half goes by a-c for 2, half by a-b-c for 3 per unit.
  assert.deepEqual(cg.run(base.snapshot, "min_cost_flow", { demand, capacity: [["c", "a", unit]] }), {
    cost: 5n * unit,
    flows: [["a", "b", unit], ["a", "c", unit], ["b", "c", unit]],
  });
});

check("advance commits a stream, one version per entry, and moves indexes through it", () => {
  const paths = cg.call("index", { snapshot: base.snapshot, kind: "shortest_paths", source: "a", policy: "dynamic" });
  const parts = cg.call("index", { snapshot: base.snapshot, kind: "components", policy: "dynamic" });
  const r = cg.call("advance", {
    parent: base.snapshot,
    commits: [
      { edits: [{ op: "set_weight", u: "a", v: "c", weight: 9 }], message: "slower", timestamp: 1 },
      { edits: [{ op: "remove_edge", u: "c", v: "d" }], message: "cut", timestamp: 2 },
      { message: "nothing", timestamp: 3 },
      { edits: [{ op: "add_edge", u: "a", v: "d", weight: 2n ** 60n }], message: "far", timestamp: 4 },
    ],
    indexes: [paths.index, parts.index],
    watch: ["c", "f"],
  });
  assert.deepEqual([r.versions, r.depth, r.message], [4, 4, "far"]);
  assert.deepEqual(cg.history(r.snapshot).map((e) => e.message), ["base", "slower", "cut", "nothing", "far"]);
  const [p, c] = r.indexes;
  assert.deepEqual(p.watched, [[0, "c", 3], [0, "f", 8], [1, "f", null], [3, "f", 2n ** 60n + 4n]]);
  // The first change reaches more than half of the six labels, so that index is built anew.
  assert.deepEqual([p.moves.incremental, p.moves.rebuild, c.count, "watched" in c], [3, 1, 1, false]);
  const fresh = cg.call("index", { snapshot: r.snapshot, kind: "shortest_paths", source: "a" });
  assert.deepEqual(cg.call("paths_changes", { index: fresh.index, other: p.index }), []);
  assert.deepEqual(cg.call("paths_changes", { index: paths.index, other: p.index })[0], ["c", 2, 3]);
  const handles = cg.call("handles");
  assert.throws(
    () => cg.call("advance", { parent: r.snapshot, commits: [{}, { edits: [{ op: "add_node", id: "a" }] }] }),
    (e) => e.name === "NodeExistsError" && e.details.commit === 1 && e.details.index === 0,
  );
  assert.deepEqual(cg.call("handles"), handles);
  cg.release([r.snapshot], [paths.index, parts.index, p.index, c.index, fresh.index]);
});

check("an endless stream needs no more memory when its history is cut", () => {
  const n = 200;
  const ring = [...Array(n).keys()];
  let head = cg.create({
    directed: false,
    edits: [
      ...ring.map((i) => ({ op: "add_node", id: `r${i}` })),
      ...ring.map((i) => ({ op: "add_edge", u: `r${i}`, v: `r${(i + 1) % n}`, weight: 50 })),
    ],
  });
  const start = cg.call("handles");
  let index = cg.call("index", { snapshot: head.snapshot, kind: "shortest_paths", source: "r0", policy: "dynamic" });
  let time = 0;
  const run = (versions) => {
    for (let done = 0; done < versions; done += 5000) {
      const commits = Array.from({ length: 5000 }, () => {
        const i = (time * 7919) % n;
        const weight = 40 + ((time * 31) % 23);
        return { edits: [{ op: "set_weight", u: `r${i}`, v: `r${(i + 1) % n}`, weight }], timestamp: time++ };
      });
      const r = cg.call("advance", { parent: head.snapshot, commits, indexes: [index.index], digest: false });
      const cut = cg.call("without_history", { snapshot: r.snapshot, digest: false });
      const moved = cg.call("index_at", { index: r.indexes[0].index, snapshot: cut.snapshot });
      assert.deepEqual([moved.mode, moved.stats.changed_labels], ["incremental", 0]);
      cg.release([head.snapshot, r.snapshot], [index.index, r.indexes[0].index]);
      [head, index] = [cut, moved];
    }
  };
  run(20_000);
  const settled = cg.memoryBytes;
  run(200_000);
  assert.ok(cg.memoryBytes <= settled + 2 ** 20, `${cg.memoryBytes - settled} bytes more after 200,000 versions`);
  assert.deepEqual([head.depth, head.timestamp], [0, 219_999]);
  const fresh = cg.call("index", { snapshot: head.snapshot, kind: "shortest_paths", source: "r0" });
  assert.deepEqual(cg.call("paths_changes", { index: fresh.index, other: index.index }), []);
  cg.release([head.snapshot], [index.index, fresh.index]);
  assert.equal(cg.call("handles").snapshots, start.snapshots - 1);
});
check("Datalog indexes follow versions and explain their facts", () => {
  const program = "reach(X, Y) :- edge(X, Y). reach(X, Z) :- reach(X, Y), edge(Y, Z).";
  const index = cg.call("index", { snapshot: base.snapshot, kind: "datalog", program, policy: "dynamic" });
  assert.equal(index.relations.reach, 36);
  const next = cg.commit(base.snapshot, [{ op: "remove_edge", u: "d", v: "e" }]);
  const moved = cg.call("index_at", { index: index.index, snapshot: next.snapshot });
  assert.equal(moved.mode, "incremental");
  assert.equal(moved.relations.reach, 4 * 4 + 2 * 2);
  const changes = cg.call("datalog_changes", { index: index.index, other: moved.index });
  assert.deepEqual([changes.version, changes.added, changes.removed.reach.length], [moved.version, { reach: [] }, 4 * 4]);
  assert.deepEqual(changes.removed.reach[0], ["a", "e"]);
  assert.deepEqual(cg.call("datalog_timeline", { index: index.index, snapshots: [next.snapshot] }), [changes]);
  const history = cg.datalogHistory(next.snapshot, program, "reach");
  assert.deepEqual(history.spans.filter(s => s.until === next.version).map(s => s.row), changes.removed.reach);
  const toE = cg.datalogHistory(next.snapshot, program, "reach", [null, "e"], undefined, { policy: "conservative" });
  assert.deepEqual(toE.spans, history.spans.filter(s => s.row[1] === "e"));
  assert.deepEqual(cg.datalogHistory(next.snapshot, program, "reach", ["a", "e"], next.version).spans, []);
  const steps = cg.call("index_explain", { index: moved.index, relation: "reach", fact: ["a", "d"] });
  assert.equal(steps[0].kind, "rule");
  assert.ok(steps.every((s) => s.kind === "rule" || s.relation === "edge"));
  const once = cg.call("datalog", { snapshot: next.snapshot, program: "w(W) :- edge(_, _, W), W >= 2." });
  assert.deepEqual(once.relations.w, [[2]]);
  const plan = cg.datalogExplain(next.snapshot, program, true);
  const reach = cg.call("datalog", { snapshot: next.snapshot, program }).relations.reach;
  assert.deepEqual([plan.rules.length, plan.facts], [2, reach.length]);
  assert.equal(cg.datalogExplain(next.snapshot, program).work, null);
  assert.throws(() => cg.call("datalog", { snapshot: next.snapshot, program: "p(X) :- q(X)." }), (e) => e.name === "QuerySyntaxError" && e.details.position === 8);
  cg.release([next.snapshot], [index.index, moved.index]);
});

check("a relation of half a million facts is built with 32-bit sizes", () => {
  const edits = Array.from({ length: 1024 }, (_, i) => ({ op: "add_node", id: String(i), attrs: i < 512 ? { label: "L" } : {} }));
  const { snapshot } = cg.create({ edits });
  const index = cg.call("index", { snapshot, kind: "datalog", program: 'pair(X, Y) :- node(X), label(Y, "L").' });
  assert.deepEqual([index.facts, index.relations.pair], [1024 * 512, 1024 * 512]);
  cg.release([snapshot], [index.index]);
});

check("Datalog facts and standing-query rows keep the type of their numbers", () => {
  const nested = { list: [float(1), 1, [float(2)]], map: { f: float(0), i: 0, $int: float(3) } };
  const { snapshot } = cg.create({ edits: [{ op: "add_node", id: "a", attrs: { x: 1, zero: -0, half: 0.5, inf: Infinity, big: 2n ** 62n, nested } }] });
  const program = 'r(1). r(1.0). v(K, V) :- attr("a", K, V).';
  const { index } = cg.call("index", { snapshot, kind: "datalog", program });
  const { relations } = cg.call("datalog", { snapshot, program });
  const why = (relation, fact) => cg.call("index_explain", { index, relation, fact })[0];
  for (const relation of ["r", "v"]) {
    const { facts } = cg.call("index_read", { index, relation });
    assert.deepEqual(facts, relations[relation]);
    for (const fact of facts) {
      assert.deepEqual(cg.call("index_read", { index, relation, fact }), { contains: true }, String(fact));
      assert.deepEqual(why(relation, fact).fact, fact);
    }
  }
  assert.deepEqual(relations.r, [[1], [float(1)]]);
  assert.deepEqual(relations.r.map((fact) => why("r", fact).text), ["r(1).", "r(1.0)."]);
  assert.deepEqual(why("v", ["nested", nested]).bindings, { K: "nested", V: nested });
  // A change of type is a change, and a feed applies to the rows it follows.
  const query = "MATCH (n) RETURN n.x, n.nested";
  const before = cg.call("index", { snapshot, kind: "standing_query", query });
  const next = cg.execute(snapshot, "MATCH (n) SET n.x = 1.0");
  const after = cg.call("index_at", { index: before.index, snapshot: next.snapshot });
  const rows = (q) => cg.call("index_read", { index: q.index }).rows;
  const feed = cg.call("standing_changes", { index: before.index, other: after.index });
  assert.deepEqual([rows(before), rows(after)], [[[1, nested]], [[float(1), nested]]]);
  assert.deepEqual([feed.removed, feed.added], [rows(before), rows(after)]);
  assert.deepEqual(cg.call("standing_timeline", { index: before.index, snapshots: [next.snapshot] }), [feed]);
  cg.release([snapshot, next.snapshot], [index, before.index, after.index]);
});

check("Cypher row limits apply before aggregation but respect early stops", () => {
  const { snapshot } = cg.create({ edits: [{ op: "add_node", id: "x" }, { op: "add_node", id: "y" }] });
  const query = "MATCH (n) RETURN count(*)";
  const limit = (e) => e.name === "LimitExceededError" && e.message.includes("max_rows");
  assert.throws(() => cg.query(snapshot, query, {}, 1), limit);
  assert.throws(() => cg.queryHistory(snapshot, query, {}, undefined, 1), limit);
  assert.throws(() => cg.execute(snapshot, query, {}, "", undefined, 1), limit);
  assert.throws(() => cg.call("index", { snapshot, kind: "standing_query", query, max_rows: 1 }), limit);
  assert.deepEqual(cg.query(snapshot, "MATCH (n) RETURN n LIMIT 1", {}, 1).rows, [["x"]]);
  assert.throws(() => cg.explain(snapshot, query, {}, true, 1), limit);
  const [match] = cg.explain(snapshot, "MATCH (n) WHERE id(n) = $id RETURN n", { id: "x" }, true).steps;
  assert.deepEqual([match.steps[0].access, match.steps[0].rows, match.steps[0].tried], ["id", 1, 1]);
  cg.release([snapshot]);
});

check("statements look nodes up, and standing queries follow every clause that reads", () => {
  const query = `MATCH (a) OPTIONAL MATCH (a)-[*1..2]->(b) WITH a, count(b) AS n ORDER BY n DESC, a LIMIT 2
    UNWIND [n, 10] AS k RETURN a, k UNION MATCH (a:City) RETURN a, a.pop AS k`;
  const { snapshot } = cg.create({ edits: [{ op: "add_node", id: "x" }, { op: "add_node", id: "y" }, { op: "add_edge", u: "x", v: "y", weight: 1 }] });
  const before = cg.call("index", { snapshot, kind: "standing_query", query, policy: "dynamic" });
  assert.equal(before.maintained, true);
  // The third row finds the node that the first one created, by its label and name.
  const text = "UNWIND ['Nara', 'Kobe', 'Nara'] AS name MERGE (c:City {name: name}) ON MATCH SET c.pop = 2 RETURN id(c) AS id";
  const next = cg.execute(snapshot, text);
  assert.deepEqual(next.rows, [["2"], ["3"], ["2"]]);
  const after = cg.call("index_at", { index: before.index, snapshot: next.snapshot });
  assert.equal(after.mode, "incremental");
  const rows = cg.call("index_read", { index: after.index }).rows;
  assert.deepEqual(rows, cg.call("query", { snapshot: next.snapshot, query }).rows);
  assert.deepEqual(rows, [["x", 1], ["x", 10], ["2", 0], ["2", 10], ["2", 2], ["3", null]]);
  cg.release([snapshot, next.snapshot], [before.index, after.index]);
});

check("Datalog rules read named graphs and follow them", () => {
  const parse = (data) => cg.call("rdf_parse", { data: `PREFIX : <urn:> ${data}`, format: "trig" });
  const v1 = parse(":a :v 1 . :g1 { :a :v 2 . :b :v 3 } :g2 { :b :v 3 }");
  const program = "size(G, N) :- quad(_, _, _, G), N = count : { quad(_, <urn:v>, _, G) }.";
  const index = cg.call("index", { snapshot: v1.snapshot, kind: "datalog", program, policy: "dynamic" });
  const sizes = (i) => cg.call("index_read", { index: i.index, relation: "size" }).facts;
  assert.deepEqual(sizes(index), [["", 1], ["urn:g1", 2], ["urn:g2", 1]]);
  const v2 = cg.call("sparql_update", { parent: v1.snapshot, update: "MOVE <urn:g1> TO <urn:g3>" });
  const moved = cg.call("index_at", { index: index.index, snapshot: v2.snapshot });
  assert.equal(moved.mode, "incremental");
  assert.deepEqual(sizes(moved), [["", 1], ["urn:g2", 1], ["urn:g3", 2]]);
  cg.release([v1.snapshot, v2.snapshot], [index.index, moved.index]);
});

check("Datalog refuses deep nesting and evaluates long chains within the module's stack", () => {
  const { snapshot } = cg.create({ edits: [{ op: "add_node", id: "a" }] });
  const start = "p(Y) :- node(N), X = 7, ";
  const rules = (body) => cg.call("datalog", { snapshot, program: `${start}${body}.` }).relations.p;
  const refused = (body, message, offset) =>
    assert.throws(() => rules(body), (e) => e.name === "QuerySyntaxError" && message.test(e.message) && e.details.position === start.length + offset, body.slice(0, 40));
  for (const [open, close] of [["(", ")"], ["-", ""], ["to_int(", ")"], ["(X - 1 * ", ")"]]) {
    const nest = (n) => `Y = ${open.repeat(n)}X${close.repeat(n)}`;
    assert.deepEqual(rules(nest(128)), [[7]], open);
    for (const n of [129, 5000, 100000]) refused(nest(n), /nested more than 128 levels deep/, 4 + 128 * open.length);
  }
  refused("Y = count : { ".repeat(5000), /aggregates cannot be nested/, 14);
  const many = (x, by, n) => Array(n).fill(x).join(by);
  assert.deepEqual(rules(`Y = ${many("X", " + ", 100000)}`), [[700000]]);
  assert.deepEqual(rules(`Y = 1, ${many("X > Y", ", ", 100000)}`), [[1]]);
  assert.deepEqual(rules(`Y = 1, ${many("node(N)", ", ", 127)}`), [[1]]);
  refused(many("node(N)", ", ", 100000), /more than 128 atoms/, 127 * 9);
  cg.release([snapshot]);
});

check("JSON-LD uses only supplied contexts and expands named graphs", () => {
  const base = "https://example.org/";
  const format = "json-ld";
  const contexts = { [`${base}ctx`]: { "@context": { count: "urn:count" } } };
  const data = JSON.stringify({ "@context": "ctx", "@id": "g", "@graph": [{ "@id": "x", count: 5 }] });
  const request = { format, data, base, contexts };
  const expected = [`${base}x`, "urn:count", '"5"^^<http://www.w3.org/2001/XMLSchema#integer>', `${base}g`];
  assert.deepEqual(cg.call("rdf_parse_dataset", request).quads, [expected]);
  const { snapshot } = cg.call("rdf_parse", request);
  const expanded = cg.jsonldExpand(data, { base, contexts }).data;
  assert.deepEqual(JSON.parse(expanded), [{ "@id": base + "g", "@graph": [{ "@id": base + "x", "urn:count": [{ "@value": 5 }] }] }]);
  const indexed = '{"@id":"_:original","@index":"slot","urn:count":5}';
  const ctx = { count: "urn:count" };
  assert.deepEqual(JSON.parse(cg.jsonldCompact(indexed, ctx).data),
    { "@context": ctx, "@id": "_:original", "@index": "slot", count: 5 });
  assert.throws(() => cg.jsonldExpand(data, { base }), (e) => e.name === "RdfSyntaxError");
  const line = `<${base}x> <urn:count> ${expected[2]} .\n`;
  assert.equal(cg.rdfSerialize(snapshot, "nt", { graph: null }).data, "");
  assert.equal(cg.rdfSerialize(snapshot, "nt", { graph: base + "g" }).data, line);
  assert.equal(cg.call("rdf_canonicalize", { snapshot, graph: "union" }).data, line);
  assert.equal(cg.call("rdf_canonicalize", { ...request, graph: [null, base + "g"] }).data, line);
  const written = cg.call("rdf_serialize", { snapshot, format: "application/ld+json", use_native_types: true });
  assert.deepEqual(JSON.parse(written.data), [{ "@id": base + "g", "@graph": [{ "@id": base + "x", "urn:count": [{ "@value": 5 }] }] }]);
  const options = { snapshot, format, use_native_types: true, context: base + "ctx" };
  const compact = cg.call("rdf_serialize", { ...options, contexts });
  assert.deepEqual(JSON.parse(compact.data), {
    "@context": base + "ctx", "@id": base + "g", "@graph": [{ "@id": base + "x", count: 5 }],
  });
  assert.deepEqual(cg.call("rdf_parse_dataset", { format, contexts, data: compact.data }).quads, [expected]);
  assert.throws(() => cg.call("rdf_serialize", options), (e) => e.name === "RdfSyntaxError");
  assert.throws(() => cg.call("rdf_serialize", { ...options, context: '{"😀":0,\n"x":]}' }), (e) =>
    e.name === "RdfSyntaxError" && e.details.line === 2 && e.details.column === 5 && e.details.offset === 13);
  for (const context of [{ count: "urn:count" }, '{"count":"urn:count"}']) {
    const arrays = cg.call("rdf_serialize", { ...options, context, compact_arrays: false });
    assert.deepEqual(JSON.parse(arrays.data)["@graph"][0]["@graph"], [{ "@id": base + "x", count: [5] }]);
  }
  assert.throws(() => cg.call("rdf_serialize", { ...options, context: 1 }), (e) => e.name === "RequestError");
  assert.throws(() => cg.call("rdf_serialize", { ...options, compact_arrays: 1 }), (e) => e.name === "RequestError");
  const next = cg.call("rdf_commit", { ...request, parent: snapshot });
  const more = cg.call("rdf_append", { parent: next.snapshot, format, data: '{"@id":"urn:y","p":"text"}', expand_context: { p: "urn:p" } });
  assert.equal(more.edges, 2);
  assert.equal(cg.call("rdf_canonicalize", request).data, `<${base}x> <urn:count> ${expected[2]} <${base}g> .\n`);
  assert.throws(() => cg.call("rdf_parse", { format, data, base }), (e) =>
    e.name === "RdfSyntaxError" && e.message.includes(base + "ctx"));
  assert.throws(() => cg.call("rdf_parse", { format, data: '{"😀":0,\n"x":]}' }), (e) =>
    e.name === "RdfSyntaxError" && e.details.line === 2 && e.details.column === 5 && e.details.offset === 13);
  assert.throws(() => cg.call("rdf_parse", { format, data: "[".repeat(50000) }), /nesting/);
  assert.throws(() => cg.call("rdf_parse", { format, data: '{"urn:p":'.repeat(40) + '1' + '}'.repeat(40) }), /nesting/);
  const label = { "@value": "a", "@language": "en", "@direction": "rtl" };
  const spec = { format, rdf_direction: "i18n-datatype" };
  const text = JSON.stringify({ "@id": "urn:s", "@type": "urn:C", "urn:p": label });
  const tagged = cg.call("rdf_parse", { ...spec, data: text });
  const full = cg.call("rdf_serialize", { ...spec, snapshot: tagged.snapshot, use_rdf_type: true });
  assert.deepEqual(JSON.parse(full.data), [{
    "@id": "urn:s", "urn:p": [label], "http://www.w3.org/1999/02/22-rdf-syntax-ns#type": [{ "@id": "urn:C" }],
  }]);
  assert.throws(() => cg.call("rdf_parse", { ...request, contexts: { "urn:c": 1 } }), (e) => e.name === "RequestError");
  const terms = { format, data: '{"@id":"urn:s","$int":"o"}' };
  for (const expand_context of ['{"$int":"urn:p"}', { $int: "urn:p" }, { "@context": { $int: "urn:p" } }]) {
    assert.deepEqual(cg.call("rdf_parse_dataset", { ...terms, expand_context }).quads, [["urn:s", "urn:p", '"o"', null]]);
  }
  for (const expand_context of [3, 3n, Infinity]) {
    assert.throws(() => cg.call("rdf_parse_dataset", { ...terms, expand_context }), (e) => e.name === "RequestError");
  }
  assert.throws(() => cg.call("rdf_serialize", { format, snapshot, use_native_types: 1 }), (e) => e.name === "RequestError");
  cg.release([snapshot, next.snapshot, more.snapshot, tagged.snapshot]);
});

check("RDF readers report dropped properties at JavaScript string positions", () => {
  const data = '{\n"@id":"urn:s","urn:p":"😀","lost":0}';
  const offset = data.indexOf('"lost"');
  const column = offset - data.indexOf("\n");
  const doc = { format: "jsonld", data };
  const { snapshot } = cg.call("rdf_parse", doc);
  const handles = [snapshot];
  for (const op of ["rdf_parse", "rdf_commit", "rdf_append", "rdf_parse_dataset", "rdf_canonicalize"]) {
    const request = op === "rdf_commit" || op === "rdf_append" ? { ...doc, parent: snapshot } : doc;
    const result = cg.call(op, { ...request, dropped: "collect" });
    if (result.snapshot) handles.push(result.snapshot);
    assert.equal(result.dropped_count, 1);
    assert.deepEqual(result.dropped, [{ reason: "unmapped_property", value: "lost", line: 2, column, offset }]);
    assert.throws(() => cg.call(op, { ...request, dropped: "error" }), (e) =>
      e.name === "RdfSyntaxError" && e.details.line === 2 && e.details.column === column && e.details.offset === offset);
  }
  const xml = '<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:e="urn:">\n' +
    '<e:p rdf:parseType="Triple"><rdf:Description><e:q>v</e:q></rdf:Description></e:p></rdf:Description>';
  const parsed = cg.call("rdf_parse_dataset", { format: "rdfxml", data: xml, dropped: "collect" });
  assert.deepEqual(parsed.quads, []);
  assert.deepEqual(parsed.dropped, [
    { reason: "unknown_parse_type", value: "Triple", line: 2, column: 6, offset: xml.indexOf("rdf:parseType") },
  ]);
  cg.release(handles);
});

check("versions of RDF are merged by their triples", () => {
  const nt = (snapshot) => cg.call("rdf_serialize", { snapshot, format: "nt" }).data;
  const v1 = cg.call("rdf_parse", { format: "turtle", data: '<urn:x> <urn:p> "a", "b" . <urn:y> <urn:p> "c" .' });
  const update = (text) => cg.call("sparql_update", { parent: v1.snapshot, update: text }).snapshot;
  const [one, two] = [
    update('DELETE DATA { <urn:x> <urn:p> "a" . <urn:y> <urn:p> "c" }'),
    update('DELETE DATA { <urn:x> <urn:p> "b" } ; INSERT DATA { <urn:y> <urn:q> "d" }'),
  ];
  // One has nothing about y left, and neither side alone has taken the last triple of x.
  assert.throws(() => cg.merge(one, two), (e) => e.name === "MergeConflictError" && e.details.conflicts[0].node === "urn:y");
  const implied = { implied_nodes: true };
  const merged = cg.merge(one, two, "both", undefined, implied);
  assert.equal(nt(merged.snapshot), '<urn:y> <urn:q> "d" .\n');
  assert.equal(cg.merge(two, one, "both", undefined, implied).digest, merged.digest);
  assert.deepEqual(cg.mergeChanges(one, two, implied), cg.diff(one, merged.snapshot));
  // A field that the operation does not know is no wish that gets lost.
  assert.throws(() => cg.merge(one, one, "both", undefined, { impliedNodes: true }), (e) => e.name === "RequestError");
});

check("RDF documents are appended with blank nodes of their own", () => {
  const person = (name) => `_:person <http://ex/name> "${name}" . <http://ex/lab> <http://ex/staff> _:person .`;
  const ann = cg.call("rdf_parse", { format: "turtle", data: person("Ann") });
  const both = cg.call("rdf_append", { parent: ann.snapshot, format: "turtle", data: person("Ben"), message: "Ben joins" });
  assert.deepEqual([both.message, both.nodes, both.edges], ["Ben joins", ann.nodes + 2, 4]);
  const change = cg.call("diff", { old: ann.snapshot, new: both.snapshot });
  assert.deepEqual([change.removed_nodes, change.added_edges.length], [[], 2]);
  // The same document as a replacement leaves one person.
  const only = cg.call("rdf_commit", { parent: both.snapshot, format: "turtle", data: person("Ben") });
  assert.equal(only.nodes, ann.nodes);
  const xml = cg.call("rdf_serialize", { snapshot: only.snapshot, format: "rdfxml", prefixes: { ex: "http://ex/" } }).data;
  assert.ok(xml.includes("<rdf:RDF") && xml.includes("ex:name"));
  const fromXml = cg.call("rdf_parse", { format: "application/rdf+xml", data: xml });
  assert.equal(fromXml.digest, only.digest);
  assert.throws(() => cg.call("rdf_parse", { format: "rdfxml", data: "<rdf:RDF>" }),
    (e) => e.name === "RdfSyntaxError" && e.details.line === 1);
  assert.throws(() => cg.call("rdf_append", { parent: both.snapshot, format: "turtle", data: "_:person <http://ex/name> ." }),
    (e) => e.name === "RdfSyntaxError" && e.details.column === 27);
  cg.release([ann.snapshot, both.snapshot, only.snapshot, fromXml.snapshot]);
});

check("standing SPARQL moves with index_at, including ASK, row feeds and timelines", () => {
  const { snapshot } = cg.call("rdf_parse", { format: "nt", data: "<urn:a> <urn:p> <urn:b> ." });
  const next = cg.call("sparql_update", { parent: snapshot, update: "INSERT DATA { <urn:a> <urn:q> <urn:c> }" });
  const indexes = [];
  for (const query of ["SELECT ?o ?x { ?s <urn:p> ?o OPTIONAL { ?s <urn:q> ?x } }", "ASK { ?s <urn:q> ?x }"]) {
    const params = { s: "urn:a" };
    const before = cg.call("index", { kind: "standing_sparql", snapshot, query, params, policy: "dynamic" });
    const after = cg.call("index_at", { index: before.index, snapshot: next.snapshot });
    assert.deepEqual([before.maintained, after.mode, after.stats.changed_triples], [true, "incremental", 1]);
    for (const [index, v] of [[before.index, snapshot], [after.index, next.snapshot]]) {
      assert.deepEqual(cg.call("index_read", { index }), cg.call("sparql_query", { snapshot: v, query, params }));
    }
    const feed = cg.call("standing_changes", { index: before.index, other: after.index });
    assert.deepEqual(feed.added, query.startsWith("ASK") ? [[]] : [["urn:b", "urn:c"]]);
    assert.deepEqual(feed.removed, query.startsWith("ASK") ? [] : [["urn:b", null]]);
    assert.deepEqual(cg.call("standing_timeline", { index: before.index, snapshots: [next.snapshot] }), [feed]);
    indexes.push(before.index, after.index);
  }
  assert.throws(() => cg.call("standing_changes", { index: indexes[0], other: indexes[2] }),
    (e) => e.name === "IndexMismatchError");
  cg.release([snapshot, next.snapshot], indexes);
});

check("SPARQL nests 128 levels on the module's stack and no deeper; length costs none", () => {
  const { snapshot } = cg.call("rdf_parse", { format: "nt", data: "<http://ex/a> <http://ex/p> <http://ex/b> ." });
  const run = (query) => cg.call("sparql_query", { snapshot, query });
  // What comes before, what opens a level, the innermost part, what closes a level and what comes
  // after; the levels before the repeated part and those that one repetition adds.
  const nested = [
    ["SELECT * ", "{", "", "}", "", 0, 1],
    ["SELECT * { ", "OPTIONAL { ", "", " }", " }", 1, 1],
    [
      "SELECT * { ", "{ SELECT DISTINCT ?x { ", "VALUES ?x { 1 }",
      " } GROUP BY ?x HAVING (COUNT(*) > 0) ORDER BY SUM(?x) LIMIT 1 }", " }", 1, 2,
    ],
    ["SELECT * { ", "FILTER(true && NOT EXISTS { ", "", " })", " }", 1, 2],
    ["SELECT (", "true && 1 = 1 + (false || ", "1", ")", " AS ?x) {}", 0, 1],
    ["SELECT (", "IF(true, ", "1", ", 0)", " AS ?x) {}", 0, 1],
    ["ASK { ?x ", "^(<http://ex/q>?/", "<http://ex/p>", ")*", " ?y }", 1, 1],
    ["ASK { ", "[ <http://ex/p> ", "1", " ]", " }", 1, 1],
    ["ASK { ", "<< ", "<http://ex/a>", " <http://ex/p> 1 >>", " }", 1, 1],
  ];
  for (const [before, open, inner, close, after, outside, levels] of nested) {
    const text = (n) => before + open.repeat(n) + inner + close.repeat(n) + after;
    const deepest = Math.floor((128 - outside) / levels);
    run(text(deepest));
    for (const n of [deepest + 1, 5000]) {
      assert.throws(
        () => run(text(n)),
        (e) => e.name === "QuerySyntaxError" && e.message.includes("nested more than 128 levels deep"),
        open,
      );
    }
  }
  const n = 100_000;
  for (const [first, next, value] of [["1", " + 1", `${n + 1}`], ["false", " || false", "false"]]) {
    const [row] = run(`SELECT (${first}${next.repeat(n)} AS ?x) {}`).results.bindings;
    assert.equal(row.x.value, value);
  }
  assert.equal(run(`SELECT * { ${"OPTIONAL {} ".repeat(n)}}`).results.bindings.length, 1);
  cg.release([snapshot]);
});

check("SPARQL matches inside triple terms and annotations", () => {
  const data = 'PREFIX : <http://ex/> :flu :causedBy :virus {| :source :icd |} . :bob :says <<( :flu :isCalled "grippe"@fr--ltr )>> .';
  const { snapshot } = cg.call("rdf_parse", { format: "turtle", data });
  const rows = (query, version = snapshot) =>
    cg.call("sparql_query", { snapshot: version, query: `PREFIX : <http://ex/> SELECT * { ${query} }` }).results.bindings;
  const iri = (name) => ({ type: "uri", value: `http://ex/${name}` });
  assert.deepEqual(rows("?what :causedBy ?cause {| :source ?source |}"), [{ what: iri("flu"), cause: iri("virus"), source: iri("icd") }]);
  const [said] = rows(':bob :says ?t FILTER(?t = TRIPLE(:flu, :isCalled, STRLANGDIR("grippe", "fr", "ltr"))) BIND(LANGDIR(OBJECT(?t)) AS ?dir)');
  const called = { type: "literal", value: "grippe", "xml:lang": "fr", "its:dir": "ltr" };
  assert.deepEqual(said.t, { type: "triple", value: { subject: iri("flu"), predicate: iri("isCalled"), object: called } });
  assert.equal(said.dir.value, "ltr");
  const update = "PREFIX : <http://ex/> INSERT { ?s ?p ?o ~ ?r {| :checked true |} } WHERE { ?s ?p ?o ~ ?r {| :source :icd |} }";
  const checked = cg.call("sparql_update", { parent: snapshot, update });
  assert.equal(rows(":flu :causedBy ?cause {| :source :icd ; :checked true |}", checked.snapshot).length, 1);
  const nested = (n) => `?s ?p ${"<<( :a :p ".repeat(n)}?x${" )>>".repeat(n)}`;
  assert.deepEqual(rows(nested(64)), []);
  assert.throws(() => rows(nested(65)), (e) => e.name === "QuerySyntaxError" && e.message.includes("64 levels"));
  cg.release([snapshot, checked.snapshot]);
  // A result can nest deeper than a request may: every level is two objects.
  for (const depth of [61, 62, 64]) {
    const deep = `<urn:a> <urn:p> ${"<<( <urn:x> <urn:y> ".repeat(depth)}"z"${" )>>".repeat(depth)} .`;
    const { snapshot: s } = cg.call("rdf_parse", { format: "nt", data: deep });
    let [{ o }] = cg.call("sparql_query", { snapshot: s, query: "SELECT ?o { ?s ?p ?o }" }).results.bindings;
    for (let level = 0; level < depth; level++) o = o.value.object;
    assert.deepEqual(o, { type: "literal", value: "z" });
    cg.release([s]);
  }
});

check("SPARQL results have their formats, and graphs have none of them", () => {
  const { snapshot } = cg.call("rdf_parse", { format: "nt", data: "<urn:a> <urn:p> <urn:b> ." });
  const ask = (query, options) => cg.call("sparql_query", { snapshot, query, ...options });
  assert.equal(ask("SELECT ?s { ?s ?p ?o }", { format: "csv" }).text, "s\r\nurn:a\r\n");
  assert.match(ask("ASK { ?s ?p ?o }", { format: "xml" }).text, /<boolean>true<\/boolean>/);
  const live = cg.call("handles");
  const refused = (query, options) => assert.throws(() => ask(query, options), (e) => e.name === "InvalidValueError", query);
  for (const format of ["csv", "tsv"]) refused("ASK { ?s ?p ?o }", { format });
  for (const query of ["CONSTRUCT WHERE { ?s ?p ?o }", "DESCRIBE <urn:a>"]) {
    for (const format of ["csv", "tsv", "xml"]) {
      for (const graph of ["triples", "snapshot"]) refused(query, { format, graph });
    }
  }
  refused("SELECT * {}", { format: "tsv", params: { "x\ty": "urn:a" } });
  assert.deepEqual(cg.call("handles"), live);
  cg.release([snapshot]);
});

check("SHACL indexes follow RDF versions", () => {
  const shapes = '@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex/> . ' +
    'ex:S sh:targetSubjectsOf ex:name ; sh:property [ sh:path ex:name ; sh:pattern "^\\\\p{Lu}" ; sh:maxCount 1 ] .';
  const v1 = cg.call("rdf_parse", { format: "turtle", data: '@prefix ex: <http://ex/> . ex:a ex:name "alice" . ex:b ex:name "Bob" .' });
  const index = cg.call("index", { snapshot: v1.snapshot, kind: "shacl", shapes_data: shapes, policy: "dynamic" });
  assert.deepEqual([index.conforms, index.results, index.focus_nodes], [false, 1, 2]);
  const [result] = cg.call("index_read", { index: index.index }).results;
  assert.deepEqual([result.focus_node, result.path, result.value], ["http://ex/a", "http://ex/name", '"alice"']);
  assert.equal(result.constraint_component, "http://www.w3.org/ns/shacl#PatternConstraintComponent");
  const v2 = cg.call("rdf_commit", { parent: v1.snapshot, format: "turtle", data: '@prefix ex: <http://ex/> . ex:a ex:name "Alice" . ex:b ex:name "Bob" .' });
  const moved = cg.call("index_at", { index: index.index, snapshot: v2.snapshot });
  assert.deepEqual([moved.mode, moved.conforms, moved.stats.affected_focus_nodes], ["incremental", true, 1]);
  const changes = cg.call("shacl_changes", { index: index.index, other: moved.index });
  assert.deepEqual(changes, { version: moved.version, added: [], removed: [result] });
  assert.deepEqual(cg.call("shacl_timeline", { index: index.index, snapshots: [v2.snapshot] }), [changes]);
  const history = cg.call("shacl_history", { snapshot: v2.snapshot, shapes_data: shapes });
  assert.deepEqual(history.spans.map(s => [s.row, s.since, s.until]), [[result, v1.version, v2.version]]);
  const report = cg.call("shacl_report", { index: index.index });
  assert.equal(report.multigraph, true);
  assert.deepEqual(cg.call("shacl_validate", { snapshot: v2.snapshot, shapes_data: shapes }), { conforms: true, results: [], missing_imports: [] });
  assert.throws(() => cg.call("shacl_validate", { snapshot: v2.snapshot, shapes_data: shapes.replace("^", "(") }), (e) => e.name === "InvalidValueError");
  cg.release([v1.snapshot, v2.snapshot, report.snapshot], [index.index, moved.index]);
});

check("SHACL indexes validate what a reasoner entails and follow it", () => {
  const shapes = "PREFIX sh: <http://www.w3.org/ns/shacl#> PREFIX : <http://ex/> " +
    ":S sh:targetClass :Person ; sh:property [ sh:path :name ; sh:minCount 1 ] .";
  const doc = "PREFIX : <http://ex/> PREFIX owl: <http://www.w3.org/2002/07/owl#>\n" +
    ":Human owl:equivalentClass :Person . :ann a :Human .\n";
  const v1 = cg.call("rdf_parse", { format: "turtle", data: doc });
  assert.equal(cg.call("shacl_validate", { snapshot: v1.snapshot, shapes_data: shapes }).conforms, true);
  const reasoner = cg.call("index", { snapshot: v1.snapshot, kind: "reasoner", policy: "dynamic" });
  const index = cg.call("index", { reasoner: reasoner.index, kind: "shacl", shapes_data: shapes, policy: "dynamic" });
  assert.deepEqual([index.profile, index.results, index.focus_nodes], ["owl-rl", 1, 1]);
  const v2 = cg.call("rdf_commit", { parent: v1.snapshot, format: "turtle", data: `${doc}:ann :name "Ann" . :bob a :Human .` });
  const ahead = cg.call("index_at", { index: reasoner.index, snapshot: v2.snapshot });
  const moved = cg.call("index_at", { index: index.index, reasoner: ahead.index });
  assert.deepEqual([moved.mode, moved.version], ["incremental", ahead.version]);
  const { results } = cg.call("index_read", { index: moved.index });
  assert.deepEqual(results.map((r) => r.focus_node), ["http://ex/bob"]);
  assert.deepEqual(cg.call("shacl_validate", { reasoner: ahead.index, shapes_data: shapes }).results, results);
  const { spans } = cg.call("shacl_history", { reasoner: ahead.index, shapes_data: shapes });
  assert.deepEqual(spans.map((s) => [s.row.focus_node, s.since, s.until]),
    [["http://ex/ann", v1.version, v2.version], ["http://ex/bob", v2.version, null]]);
  const closure = cg.call("ontology_materialize", { index: ahead.index });
  assert.deepEqual(cg.call("shacl_validate", { snapshot: closure.snapshot, shapes_data: shapes }).results, results);
  cg.release([v1.snapshot, v2.snapshot, closure.snapshot], [reasoner.index, index.index, ahead.index, moved.index]);
});

check("SHACL shapes hold SPARQL queries and may be recursive", () => {
  const prefix = "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex/> . ";
  const select = (query) => prefix + 'ex:S sh:targetSubjectsOf ex:p ; sh:sparql ex:Q . ' +
    `ex:Q sh:message "{$this}: {?value}" ; sh:select """PREFIX ex: <http://ex/> ${query}""" .`;
  const v1 = cg.call("rdf_parse", { format: "turtle", data: prefix + "ex:a ex:p 1 , 5 . ex:b ex:p 2 ." });
  const shapes = select("SELECT $this ?value { $this ex:p ?value FILTER (?value > 3) }");
  const index = cg.call("index", { snapshot: v1.snapshot, kind: "shacl", shapes_data: shapes, policy: "dynamic" });
  const integer = (n) => `"${n}"^^<http://www.w3.org/2001/XMLSchema#integer>`;
  assert.deepEqual(cg.call("index_read", { index: index.index }).results, [{
    focus_node: "http://ex/a", path: null, value: integer(5), source_shape: "http://ex/S",
    constraint_component: "http://www.w3.org/ns/shacl#SPARQLConstraintComponent",
    severity: "http://www.w3.org/ns/shacl#Violation", messages: ['"http://ex/a: 5"'], source_constraint: "http://ex/Q",
  }]);
  const v2 = cg.call("rdf_commit", { parent: v1.snapshot, format: "turtle", data: prefix + "ex:a ex:p 1 . ex:b ex:p 2 , 7 ." });
  const moved = cg.call("index_at", { index: index.index, snapshot: v2.snapshot });
  assert.deepEqual([moved.mode, moved.results, moved.stats.validated_focus_nodes], ["incremental", 1, 2]);
  const validate = (shapes_data) => cg.call("shacl_validate", { snapshot: v1.snapshot, shapes_data });
  assert.throws(() => validate(select("SELECT $this { $this ex:p ?o MINUS { ?s ex:p 1 } }")),
    (e) => e.name === "InvalidValueError" && /shape http:\/\/ex\/S: .*MINUS/.test(e.message));
  // Nested as deep as the parser allows, on the module's stack: the levels before and in a repetition.
  for (const [before, open, inner, close, after, outside, levels, results] of [
    ["SELECT $this { ", "OPTIONAL { ", "$this ex:p ?o", " }", " }", 1, 1, 3],
    ["SELECT $this { ", "{ $this ex:q ?x } UNION { ", "$this ex:p ?o", " }", " }", 1, 1, 3],
    ["SELECT $this { ", "FILTER(true && EXISTS { ", "$this ex:p ?o", " })", " }", 1, 2, 2],
    [
      "SELECT $this { ", "{ SELECT $this { ", "$this ex:p ?o",
      " } GROUP BY $this HAVING (COUNT(*) > 0) ORDER BY SUM(?o) LIMIT 1 }", " }", 1, 2, 2,
    ],
    ["SELECT $this (", "true && 1 = 1 + (false || ", "1", ")", " AS ?x) { }", 0, 1, 2],
    ["SELECT $this { $this ", "^(ex:q?/", "^ex:p", ")*", " ex:a }", 1, 1, 1],
  ]) {
    const text = (n) => select(before + open.repeat(n) + inner + close.repeat(n) + after);
    const deepest = Math.floor((128 - outside) / levels);
    assert.equal(validate(text(deepest)).results.length, results, open);
    assert.throws(() => validate(text(deepest + 1)), (e) => e.name === "InvalidValueError" && /more than 128 levels/.test(e.message));
  }
  // The deepest query below 256 levels of shapes, each of them a cycle; and a shape that refers to itself
  // along 20,000 nodes.
  const subqueries = "{ SELECT $this { ".repeat(63) + "$this ?p 5" +
    " } GROUP BY $this HAVING (COUNT(*) > 0) ORDER BY SUM(?o) LIMIT 1 }".repeat(63);
  const levels = (n) => prefix + "ex:s0 sh:targetNode ex:a . " +
    Array.from({ length: n - 1 }, (_, i) => `ex:s${i} sh:node ex:t${i} , ex:s${i + 1} . ex:t${i} sh:node ex:s${i} .`).join(" ") +
    ` ex:s${n - 1} sh:sparql ex:Q . ex:Q sh:select "SELECT $this { ${subqueries} }" .`;
  assert.equal(validate(levels(256)).results.length, 2);
  assert.throws(() => validate(levels(257)), (e) => e.name === "InvalidValueError" && /256 levels/.test(e.message));
  const chain = Array.from({ length: 20_000 }, (_, i) => `<http://ex/n${i}> <http://ex/next> <http://ex/n${i + 1}> .`).join("\n");
  const long = cg.call("rdf_parse", { format: "nt", data: chain });
  const endless = "ex:E sh:targetNode ex:n0 ; sh:property [ sh:path ex:next ; sh:minCount 1 ; sh:node ex:E ] .";
  const [result] = cg.call("shacl_validate", { snapshot: long.snapshot, shapes_data: prefix + endless }).results;
  assert.deepEqual([result.focus_node, result.value], ["http://ex/n0", "http://ex/n1"]);
  assert.throws(() => validate(prefix + "ex:E sh:not ex:E ."),
    (e) => e.name === "InvalidValueError" && e.message.includes("#not> (http://ex/E -> http://ex/E)"));
  cg.release([v1.snapshot, v2.snapshot, long.snapshot], [index.index, moved.index]);
});

check("regular expressions that nest too deep are errors, and the module goes on", () => {
  const data = cg.call("rdf_parse", { format: "nt", data: '<http://ex/a> <http://ex/p> "x" .' });
  const shapes = (pattern) => `@prefix sh: <http://www.w3.org/ns/shacl#> . <http://ex/S> sh:targetNode "x" ; sh:pattern "${pattern}" .`;
  const ask = (pattern) => cg.call("sparql_query", { snapshot: data.snapshot, query: `ASK { ?s ?p ?o FILTER(REGEX(?o, "${pattern}")) }` }).boolean;
  const groups = (n) => "(a|b".repeat(n) + "x" + ")*x".repeat(n);
  const classes = (n) => "[x-".repeat(n) + "[b]" + "]".repeat(n);
  assert.deepEqual([ask(groups(128)), ask(classes(127)), ask(classes(128))], [true, true, false]);
  assert.equal(cg.call("shacl_validate", { snapshot: data.snapshot, shapes_data: shapes(groups(128)) }).conforms, true);
  for (const pattern of [groups(129), groups(50_000), classes(129), classes(50_000)]) {
    assert.equal(ask(pattern), false, "an invalid pattern is an expression error");
    assert.throws(() => cg.call("shacl_validate", { snapshot: data.snapshot, shapes_data: shapes(pattern) }),
      (e) => e.name === "InvalidValueError" && /at character \d+: .* nested more than 128 levels deep/.test(e.message));
  }
  assert.equal(ask("^x$"), true);
  cg.release([data.snapshot]);
});

check("ontology reasoners follow versions; alignments are evaluated, repaired and integrated", () => {
  const ex = (name) => `http://ex/${name}`;
  const type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
  const doc = "PREFIX : <http://ex/>\nPREFIX owl: <http://www.w3.org/2002/07/owl#>\n" +
    "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>\n" +
    ":Cat rdfs:subClassOf :Animal ; owl:disjointWith :Dog .\n:CatDog rdfs:subClassOf :Cat, :Dog .\n:tom a :Cat .\n";
  const root = cg.call("rdf_parse", { data: doc, format: "turtle" });
  const index = cg.call("index", { snapshot: root.snapshot, kind: "reasoner", policy: "dynamic" });
  assert.deepEqual([index.kind, index.profile, index.unsatisfiable], ["reasoner", "owl-rl", 1]);
  assert.deepEqual(cg.call("index_read", { index: index.index, query: "unsatisfiable_classes" }).classes, [ex("CatDog")]);
  assert.deepEqual(cg.call("index_read", { index: index.index, query: "subclasses", class: ex("Animal") }).classes,
    [ex("Animal"), ex("Cat"), ex("CatDog")]);
  const steps = cg.call("index_explain", { index: index.index, triple: [ex("tom"), type, ex("Animal")] });
  assert.deepEqual([steps[0].rule, steps[0].kind], ["cax-sco", "inferred"]);
  const next = cg.call("rdf_commit", { parent: root.snapshot, data: `${doc}:kitty a :Cat .\n`, format: "turtle" });
  const moved = cg.call("index_at", { index: index.index, snapshot: next.snapshot });
  assert.equal(moved.mode, "incremental");
  assert.equal(cg.call("index_read", { index: moved.index, query: "contains", triple: [ex("kitty"), type, ex("Animal")] }).contains, true);
  const changes = cg.call("ontology_changes", { index: index.index, other: moved.index });
  assert.ok(changes.added.triples.some(([s, p, o]) => s === ex("kitty") && p === type && o === ex("Animal")));
  assert.deepEqual(changes.removed, { triples: [], unsatisfiable_classes: [], inconsistencies: [] });
  assert.deepEqual(cg.call("ontology_timeline", { index: index.index, snapshots: [next.snapshot] }), [changes]);
  const history = cg.ontologyHistory(next.snapshot, ex("kitty"), type, ex("Animal"));
  assert.deepEqual(history.spans.map(s => [s.row, s.since, s.until]), [[[ex("kitty"), type, ex("Animal")], next.version, null]]);
  assert.deepEqual(cg.ontologyHistory(next.snapshot, ex("kitty"), undefined, ex("Animal"), next.version, { profile: "rdfs" }).spans,
    history.spans);
  const materialized = cg.call("ontology_materialize", { index: moved.index });
  const closed = cg.call("index", { snapshot: materialized.snapshot, kind: "reasoner" });
  assert.deepEqual([closed.triples, closed.inferred], [moved.triples, 0]);
  assert.throws(() => cg.call("index", { snapshot: root.snapshot, kind: "reasoner", profile: "owl-dl" }), (e) => e.name === "RequestError");

  const pair = cg.call("ontology_generate", { seed: 3, classes: 30, label_noise: 0.2 });
  const a = cg.call("rdf_parse", { data: pair.a, format: "turtle" });
  const b = cg.call("rdf_parse", { data: pair.b, format: "turtle" });
  const found = cg.call("ontology_align", { a: a.snapshot, b: b.snapshot });
  const scores = cg.call("ontology_evaluate", { found, reference: pair.reference });
  assert.ok(scores.f1 >= 0.8, JSON.stringify(scores));
  const repaired = cg.call("ontology_repair", { a: a.snapshot, b: b.snapshot, alignment: found });
  assert.equal(repaired.unsatisfiable.length, 0);
  const merged = cg.call("ontology_integrate", { a: a.snapshot, b: b.snapshot, alignment: found });
  assert.deepEqual([merged.report.correspondences, merged.report.removed], [found.length, repaired.removed.length]);
  assert.ok(merged.taxonomy.nodes.length > 0 && merged.edges > a.edges);
  cg.release([root.snapshot, next.snapshot, materialized.snapshot, a.snapshot, b.snapshot, merged.snapshot], [index.index, moved.index, closed.index]);
});

check("layouts and operators", () => {
  const layout = new Map(cg.run(base.snapshot, "spring_layout", { seed: 1 }));
  assert.equal(layout.size, 6);
  const ego = cg.run(base.snapshot, "ego_graph", { n: "c" });
  assert.equal(ego.nodes, 4);
});

// tests/python/test_alg_extra.py checks the native library against the same digests.
const parity = JSON.parse(await readFile(new URL("parity.json", import.meta.url), "utf8"));
check("floating-point results and the orders they decide are the same bits as in Python", () => {
  let state = 415n;
  const wrap = (x) => BigInt.asUintN(64, x);
  const below = (n) => {
    state = wrap(state + 0x9e3779b97f4a7c15n);
    let z = state;
    z = wrap((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n);
    z = wrap((z ^ (z >> 27n)) * 0x94d049bb133111ebn);
    return Number((z ^ (z >> 31n)) % BigInt(n));
  };
  const name = (v) => `v${String(v).padStart(2, "0")}`;
  const graphs = [];
  for (let i = 0; i < 40; i += 1) {
    const n = 4 + below(9);
    const edges = new Map();
    const end = n + below(n);
    for (let k = 1; k < end; k += 1) {
      const v = k < n ? k : 1 + below(n - 1);
      const u = below(v);
      edges.set(`${u} ${v}`, [name(u), name(v), 1 + below(9)]);
    }
    const nodes = Array.from({ length: n }, (_, v) => ({ op: "add_node", id: name(v) }));
    const links = [...edges.values()].map(([u, v, weight]) => ({ op: "add_edge", u, v, weight }));
    graphs.push(cg.create({ directed: false, edits: [...nodes, ...links] }).snapshot);
  }
  const flat = (x) => {
    if (typeof x === "string") return [Buffer.from(`${x}\0`)];
    if (Array.isArray(x)) return x.flatMap(flat);
    const bytes = Buffer.alloc(8);
    bytes.writeDoubleLE(Number(x));
    return [bytes];
  };
  const differ = parity.filter(({ function: f, args, digest }) => {
    const hash = createHash("sha256");
    for (const g of graphs) hash.update(Buffer.concat(flat(cg.run(g, f, args))));
    return hash.digest("hex") !== digest;
  });
  assert.deepEqual(differ, []);
  cg.release(graphs);
  // tests/python/test_query.py checks the native library against the same digest.
  const { rows } = cg.query(base.snapshot, "UNWIND range(1, 4000) AS i RETURN exp(i * 0.3625 - 742), log(i * 0.731), exp(1.0 / i), log(1 + 1.0 / i)");
  const queried = createHash("sha256").update(Buffer.concat(flat(rows))).digest("hex");
  assert.equal(queried, "43e7776fd3b0a0000162d002602ee19fa0e58b00e0512c7e17f84c3197b13add");
  // Nodes 3 and 4 have the same neighbors.
  const twins = cg.create({ directed: false, edits: [
    ..."01234".split("").map((id) => ({ op: "add_node", id })),
    ...["01", "13", "14", "23", "24"].map(([u, v]) => ({ op: "add_edge", u, v, weight: 1 })),
  ] });
  assert.deepEqual(cg.run(twins.snapshot, "spectral_ordering"), ["0", "1", "3", "4", "2"]);
  cg.release([twins.snapshot]);
});

check("Python's optional arguments and names reach the algorithms", () => {
  const pr = new Map(cg.run(base.snapshot, "personalized_pagerank", { personalization: { a: 1 }, nstart: { a: 0.5, f: 0.5 }, dangling: { a: 1 } }));
  assert.equal(pr.size, 6);
  const sampled = cg.run(base.snapshot, "betweenness_centrality", { k: 3, seed: 7 });
  assert.deepEqual(sampled, cg.run(base.snapshot, "betweenness_centrality", { k: 3, seed: 7 }), "seeded sampling is deterministic");
  assert.ok(sampled.every(([, x]) => Number.isFinite(x)));
  const all = new Map(cg.run(base.snapshot, "eccentricity"));
  assert.equal(cg.run(base.snapshot, "eccentricity", { v: "c" }), all.get("c"));
  assert.throws(() => cg.run(base.snapshot, "eccentricity", { v: "zz" }), (e) => e.name === "NodeNotFoundError");
  assert.deepEqual(new Map(cg.run(base.snapshot, "single_source_shortest_path_length", { node: "a", cutoff: 1 })), new Map([["a", 0], ["b", 1]]));
  const hh = cg.call("generate", { generator: "havel_hakimi_graph", args: { degree_sequence: [2, 2, 2] } });
  assert.deepEqual([hh.nodes, hh.edges], [3, 3]);
  cg.release([hh.snapshot]);
});

check("distance bounds take any unsigned 128-bit BigInt", () => {
  const cycle = cg.create({ edits: [{ op: "add_node", id: "a" }, { op: "add_node", id: "b" },
    { op: "add_edge", u: "a", v: "b", weight: 1 }, { op: "add_edge", u: "b", v: "a", weight: 1 }] });
  for (const bound of [2n ** 127n - 1n, 2n ** 127n, 2n ** 128n - 1n]) {
    assert.deepEqual(cg.run(cycle.snapshot, "single_source_shortest_path_length", { node: "a", cutoff: bound }), [["a", 0], ["b", 1]]);
    assert.equal(cg.run(cycle.snapshot, "ego_graph", { n: "a", radius: bound }).nodes, 2);
  }
  for (const bad of [-1n, -1, 2n ** 128n]) {
    assert.throws(() => cg.run(cycle.snapshot, "single_source_shortest_path_length", { node: "a", cutoff: bad }), (e) => e.name === "RequestError");
    assert.throws(() => cg.run(cycle.snapshot, "ego_graph", { n: "a", radius: bad }), (e) => e.name === "RequestError");
  }
  cg.release([cycle.snapshot]);
});

check("release frees exactly the listed live handles, BigInt or number", () => {
  const before = cg.call("handles");
  const { snapshot: h } = cg.create({ edits: [{ op: "add_node", id: "a" }] });
  const { index: i } = cg.call("index", { snapshot: h, kind: "shortest_paths", source: "a" });
  assert.equal(cg.call("info", { snapshot: BigInt(h) }).nodes, 1);
  for (const [snapshots, indexes] of [[[h, 99999], []], [[h], [h]], [[i], []], [[h, h], []], [[h], [i, -1]]]) {
    assert.throws(() => cg.release(snapshots, indexes), (e) => e.name === "HandleError", JSON.stringify([snapshots, indexes]));
  }
  assert.deepEqual(cg.call("handles"), { snapshots: before.snapshots + 1, indexes: before.indexes + 1 }, "nothing was released");
  assert.deepEqual(cg.release([BigInt(h)], [BigInt(i)]), { released: 2 });
  assert.deepEqual(cg.call("handles"), before);
  assert.throws(() => cg.release([h]), (e) => e.name === "HandleError", "already released");
});

check("summaries skip the digest on request", () => {
  const quick = cg.call("commit", { parent: base.snapshot, edits: [{ op: "add_node", id: "q" }], digest: false });
  assert.equal(quick.digest, null);
  assert.equal(quick.nodes, 7);
  assert.match(cg.call("info", { snapshot: quick.snapshot }).digest, /^[0-9a-f]{64}$/);
  assert.equal(cg.commit(base.snapshot, []).digest, cg.call("info", { snapshot: base.snapshot }).digest);
  assert.throws(() => cg.call("info", { snapshot: base.snapshot, digest: false }), (e) => e.name === "RequestError");
  cg.release([quick.snapshot]);
});

check("exact rationals cross as p/q strings", () => {
  const flow = cg.run(base.snapshot, "multicommodity_flow", {
    commodities: [["a", "f", 3n], ["b", "e", "3/2"]],
    objective: "max_concurrent",
  });
  // Both commodities cross c-d (capacity 1): 4.5 units of demand, so λ = 2/9.
  assert.deepEqual([flow.status, flow.value, flow.bound], ["optimal", "2/9", "2/9"]);
  const lp = cg.call("linear_program", {
    objective: [3, 2],
    constraints: [[[1, 1], "<=", 4], [{ 0: 1, 1: 3 }, "<=", 9]],
    bounds: [[0, 3], [0, null]],
    maximize: true,
  });
  assert.deepEqual([lp.status, lp.objective, lp.x], ["optimal", "11/1", ["3/1", "1/1"]]);
  const [p, q] = lp.duals[0].split("/").map(BigInt);
  assert.equal(p / q, 2n);
  // Every finite number is one, also -0 (as computed by -x for x = 0) and wrapped floats.
  const zero = 0;
  const same = cg.call("linear_program", {
    objective: [float(3), 2, -zero],
    constraints: [[[1, float(1), -zero], "<=", float(4)], [{ 0: float(1), 1: 3, 2: -zero }, "<=", 9]],
    bounds: [[-zero, float(3)], [-zero, null], [-zero, float(0.5)]],
    maximize: true,
  });
  assert.deepEqual([same.objective, same.x.slice(0, 2), same.duals], ["11/1", lp.x, lp.duals]);
  const demand = (x) => cg.run(base.snapshot, "multicommodity_flow", { commodities: [["a", "f", x]] }).value;
  assert.deepEqual([demand(float(1)), demand(-zero), demand(0.5)], ["1/1", "0/1", "1/2"]);
  for (const x of [NaN, Infinity, -Infinity, float(NaN)]) {
    assert.throws(() => demand(x), (e) => e.name === "RequestError" && /must be finite/.test(e.message));
    assert.throws(() => cg.call("linear_program", { objective: [x] }), (e) => e.name === "RequestError" && /must be finite/.test(e.message));
  }
});

check("a linear program changes and is solved again from its basis", () => {
  const before = cg.call("handles");
  const { program, variable_count, constraint_count } = cg.call("lp_create", {
    objective: [3, 2],
    constraints: [[[1, 1], "<=", 4], [{ 0: 1, 1: 3 }, "<=", 9]],
    bounds: [[0, 3], [0, null]],
    maximize: true,
  });
  assert.deepEqual([variable_count, constraint_count], [2, 2]);
  assert.deepEqual(cg.call("handles"), { ...before, programs: 1 });
  const today = cg.call("lp_solve", { program });
  assert.deepEqual([today.objective, today.basis], ["11/1", { variables: "UB", constraints: "UB" }]);
  cg.call("lp_update", { program, rhs: { 0: 5n }, costs: { 1: float(2) } });
  const then = cg.call("lp_solve", { program, basis: today.basis });
  assert.deepEqual([then.objective, then.stats.float_pivots, then.stats.exact_pivots], ["13/1", 0, 0]);
  assert.throws(() => cg.call("lp_update", { program, rhs: { 0: 1, 7: 1 } }), (e) => e.name === "InvalidValueError" && /unknown constraint 7/.test(e.message));
  assert.deepEqual(cg.call("lp_solve", { program, basis: today.basis }), then);
  assert.equal(cg.release([], [], [program]).released, 1);
  assert.deepEqual(cg.call("handles"), before);
});

check("an integer program comes with its tree, and a limit with the best answer so far", () => {
  const program = { objective: [5, 4], constraints: [[[6, 5], "<=", 9]], maximize: true, integers: [0, 1n] };
  const { objective, x, tree, stats } = cg.call("linear_program", program);
  assert.deepEqual([objective, x], ["5/1", ["1/1", "0/1"]]);
  assert.deepEqual([tree[0].kind, tree[0].variable, tree[0].at], ["branch", 0, "1/1"]);
  assert.ok(stats.nodes >= tree.length);
  assert.throws(() => cg.call("linear_program", { ...program, max_nodes: 1 }),
    (e) => e.name === "ConvergenceError" && e.details.bound === "15/2" && e.details.best_objective === "5/1");
});

check("names, ranges and the start of a flow cross as they are", () => {
  const plan = cg.call("linear_program", {
    objective: { x: 3, y: 2 },
    constraints: { sum: [{ x: 1, y: 1 }, "<=", 4], rest: [{ x: 1, y: 3 }, "<=", 9] },
    bounds: { x: [0, 3] },
    maximize: true,
    rhs_ranges: ["sum", 1n],
    cost_ranges: ["x", 1],
  });
  assert.deepEqual(plan.by_name.x, { x: "3/1", y: "1/1" });
  assert.deepEqual(plan.by_name.duals, { sum: "2/1", rest: "0/1" });
  assert.deepEqual(plan.rhs_ranges, [["3/1", "5/1"], ["6/1", null]]);
  assert.deepEqual(plan.cost_ranges, [["2/1", null], ["0/1", "3/1"]]);
  const args = { commodities: [["a", "f", 3], ["b", "e", "3/2"]], objective: "max_concurrent" };
  const earlier = cg.run(base.snapshot, "multicommodity_flow", args);
  const again = cg.run(base.snapshot, "multicommodity_flow", { ...args, start: earlier });
  assert.deepEqual([again.value, again.bound, earlier.stats.start_columns], ["2/9", "2/9", 0]);
  assert.ok(again.stats.start_columns > 0);
});

/** Settings that only the prototype holds. */
class Settings extends null {
  get directed() {
    return false;
  }
  get edits() {
    return [{ op: "add_node", id: "a" }];
  }
}
/** Objects that inherit their settings: sent as own properties, nothing would be left of them. */
const inheriting = () => [
  Object.create(Settings.prototype),
  Object.assign(Object.create(Settings.prototype), { message: "m" }),
  Object.create({ directed: false }),
  Object.create(Object.assign(Object.create(null), { directed: false })),
  Object.create(Object.assign(Object.create(null), { directed: false, constructor: Object })),
  runInNewContext("Object.create((class extends null { get directed() { return false; } }).prototype)"),
];

check("create() reports unknown options instead of ignoring them", () => {
  const before = cg.call("handles").snapshots;
  for (const options of [{ directd: false }, { edit: [{ op: "add_node", id: "a" }] }, { directed: false, mesage: "x" }]) {
    assert.throws(() => cg.create(options), (e) => e.name === "RequestError" && e.message.startsWith("unknown field request."), JSON.stringify(options));
  }
  assert.throws(() => cg.call("create", { op: "commit" }), TypeError);
  assert.throws(() => cg.call("create", new Map([["op", "commit"]])), TypeError);
  // Options in a container that cannot hold them would otherwise be lost without a word.
  const { snapshot: s } = cg.create();
  for (const options of [false, true, 42, 5n, "directed", null, [], [["directed", false]], Symbol("x"), () => {}, new Set(["directed"]), new Date(0), new (class { directed = false; })(), ...inheriting()]) {
    assert.throws(() => cg.create(options), TypeError);
    assert.throws(() => cg.call("info", options), TypeError);
  }
  assert.throws(() => cg.create(new Map([[1, false]])), TypeError);
  for (const text of ["[[1, false]]", "[['directed', false], ['op', 'create']]", "[['op', undefined]]"]) {
    assert.throws(() => cg.create(runInNewContext(`new Map(${text})`)), TypeError, text);
  }
  assert.equal(cg.call("handles").snapshots, before + 1, "a rejected create allocates nothing");
  cg.release([s]);
  const edits = [{ op: "add_node", id: "a" }];
  const map = new Map([["directed", false], ["edits", edits]]);
  /** A Map that keeps its entries elsewhere, like the drafts of immutable-state libraries. */
  class Draft extends Map {
    has(key) {
      return map.has(key);
    }
    [Symbol.iterator]() {
      return map[Symbol.iterator]();
    }
  }
  const bound = (target, key) => (typeof target[key] === "function" ? target[key].bind(target) : target[key]);
  for (const options of [
    map,
    new (class Options extends Map {})(map),
    new Draft(),
    // Reactive state of a framework.
    new Proxy(map, { get: bound }),
    Object.assign(Object.create(null), { directed: false, edits }),
    // What a frame or a context of Node.js makes has classes of its own.
    runInNewContext("({ directed: false, edits: [{ op: 'add_node', id: 'a' }] })"),
    runInNewContext("new Map([['directed', false], ['edits', [new Map([['op', 'add_node'], ['id', 'a']])]]])"),
  ]) {
    const made = cg.create(options);
    assert.deepEqual([made.directed, made.nodes], [false, 1]);
    cg.release([made.snapshot]);
  }
  const plain = cg.create();
  assert.deepEqual([plain.directed, plain.multigraph, plain.message, plain.nodes, plain.timestamp], [true, false, "", 0, null]);
  const full = cg.create({ directed: false, multigraph: true, message: "m", timestamp: 5, edits: [{ op: "add_node", id: "a" }], unused: undefined });
  assert.deepEqual([full.directed, full.multigraph, full.message, full.nodes, full.timestamp], [false, true, "m", 1, 5]);
  cg.release([plain.snapshot, full.snapshot]);
});

check("the options of a merge are fields like those of call", () => {
  const { snapshot: parent } = cg.call("rdf_parse", { format: "turtle", data: '<urn:a> <urn:p> "1980" . <urn:b> <urn:p> "1980" .' });
  const without = (id) => cg.call("sparql_update", { parent, update: `DELETE WHERE { <urn:${id}> ?p ?o }` }).snapshot;
  // Each side has deleted another one of the two triples that have the term "1980".
  const [ours, theirs] = [without("a"), without("b")];
  const nt = (snapshot) => cg.call("rdf_serialize", { snapshot, format: "nt" }).data;
  const merged = cg.call("merge", { ours, theirs, implied_nodes: true });
  const changes = cg.call("merge_changes", { ours, theirs, implied_nodes: true });
  assert.deepEqual([merged.nodes, nt(merged.snapshot), changes.removed_nodes], [0, "", ['"1980"', "urn:b"]]);
  const implied = new Map([["implied_nodes", true]]);
  for (const options of [
    { implied_nodes: true },
    Object.assign(Object.create(null), { implied_nodes: true }),
    implied,
    new (class Options extends Map {})(implied),
    runInNewContext("({ implied_nodes: true })"),
    runInNewContext("new Map([['implied_nodes', true]])"),
  ]) {
    const made = cg.merge(ours, theirs, "both", 2n ** 60n, options);
    assert.deepEqual([made.digest, nt(made.snapshot), made.message, made.timestamp], [merged.digest, "", "both", 2n ** 60n]);
    assert.deepEqual(cg.mergeChanges(ours, theirs, options), changes);
    cg.release([made.snapshot]);
  }
  for (const options of [undefined, {}, new Map(), { implied_nodes: undefined }, new Map([["implied_nodes", false]])]) {
    const made = cg.merge(ours, theirs, undefined, undefined, options);
    assert.deepEqual([made.nodes, made.message, made.timestamp, cg.mergeChanges(ours, theirs, options).removed_nodes], [1, "", null, ["urn:b"]]);
    cg.release([made.snapshot]);
  }
  const before = cg.call("handles");
  for (const options of [false, true, 42, 5n, "implied_nodes", null, [], [["implied_nodes", true]], Symbol("x"), () => {}, new Set(["implied_nodes"]), new Date(0), new (class { implied_nodes = true; })(), new Map([[1, true]]), ...inheriting()]) {
    assert.throws(() => cg.merge(ours, theirs, "both", undefined, options), TypeError);
    assert.throws(() => cg.mergeChanges(ours, theirs, options), TypeError);
  }
  // One that is an argument as well would be lost, on one side or the other.
  for (const [name, value] of Object.entries({ op: "info", ours: parent, theirs: parent, message: "mine", timestamp: 5 })) {
    for (const options of [{ [name]: value }, { [name]: undefined }, new Map([[name, value]]), runInNewContext("new Map([[name, value]])", { name, value })]) {
      assert.throws(() => cg.merge(ours, theirs, undefined, undefined, options), (e) => e instanceof TypeError && e.message.includes(`"${name}"`), name);
    }
  }
  for (const name of ["op", "ours", "theirs"]) assert.throws(() => cg.mergeChanges(ours, theirs, { [name]: parent }), TypeError, name);
  // What mergeChanges has no argument for is for the engine to judge.
  assert.throws(() => cg.mergeChanges(ours, theirs, { message: "mine" }), (e) => e.name === "RequestError" && e.message === "unknown field request.message");
  assert.deepEqual(cg.call("handles"), before, "a refused merge leaves nothing");
  cg.release([parent, ours, theirs, merged.snapshot]);
});

check("values without an exact form are refused, not emptied", () => {
  for (const value of [new Set([1, 2]), new Date(0), /abc/, new Uint8Array([1]), new WeakMap(), new Error("x"), Promise.resolve(1), Object(1), Object("ab"), new URL("http://a"), new (class A { x = 1; })(), ...inheriting()]) {
    for (const holder of [value, [value], { a: value }, { a: [{ b: value }] }, new Map([["a", value]])]) assert.throws(() => encode(holder), TypeError);
    assert.throws(() => cg.commit(base.snapshot, [{ op: "set_node_attr", id: "a", key: "k", value }]), TypeError);
  }
  for (const value of [Symbol("x"), () => {}]) assert.throws(() => encode({ a: value }), TypeError);
  assert.throws(() => encode(Object.create({ a: 1 })), { message: "cannot encode an object that inherits from another one" });
  assert.throws(() => encode(Object.create(Settings.prototype)), { message: "cannot encode a Settings" });
  assert.deepEqual(encode([undefined, { a: undefined, b: null }]), [null, { b: null }]);
  assert.deepEqual(encode(Object.assign(Object.create(null), { a: { constructor: 1 }, constructor: null })), { a: { constructor: 1 }, constructor: null });
  assert.deepEqual(encode(runInNewContext("({ a: [1, { b: 2 }] })")), { a: [1, { b: 2 }] });
  assert.deepEqual(encode(runInNewContext("[new Map([['a', new Map([['$int', 1]])]])]")), [{ a: { $map: { $int: 1 } } }]);
});

check("a number is refused where a dictionary belongs, however it is sent", () => {
  const before = cg.call("handles");
  for (const [x, kind] of [
    [3, "an integer"],
    [3n, "an integer"],
    [2n ** 53n + 1n, "an integer"],
    [2 ** 60, "an integer"],
    [0.5, "a number"],
    [-0, "a number"],
    [Infinity, "a number"],
    [-Infinity, "a number"],
    [NaN, "a number"],
    [float(1), "a number"],
  ]) {
    for (const [what, call] of [
      ["edits[0]", () => cg.commit(base.snapshot, [x])],
      ["edits[0].attrs", () => cg.commit(base.snapshot, [{ op: "add_node", id: "x", attrs: x }])],
      ["diff", () => cg.call("apply_diff", { snapshot: base.snapshot, diff: x })],
      ["params", () => cg.query(base.snapshot, "RETURN 1", x)],
      ["params", () => cg.execute(base.snapshot, "CREATE (n:X {id: 'x'})", x)],
      ["request.args", () => cg.run(base.snapshot, "pagerank", x)],
      ["request.args.personalization", () => cg.run(base.snapshot, "personalized_pagerank", { personalization: x })],
    ]) {
      assert.throws(call, (e) => e.name === "RequestError" && e.message.startsWith(`${what} must be an object`) && e.message.endsWith(`, not ${kind}`), `${what}: ${String(x)}`);
    }
  }
  assert.deepEqual(cg.call("handles"), before);
});

const realm = runInNewContext("({ ArrayBuffer, WebAssembly })");
const buffer = new realm.ArrayBuffer(bytes.length);
new Uint8Array(buffer).set(bytes);
const loaded = await Promise.all([bytes, buffer, module, new realm.WebAssembly.Module(bytes), new Response(bytes)].map(load));
check("the module loads from bytes, a buffer, a response and a compiled module, of any realm", () => {
  for (const other of loaded) assert.equal(other.version().version, cg.version().version);
});

check("two different standing queries have no changes between them", () => {
  const index = (query, params) => cg.call("index", { snapshot: base.snapshot, kind: "standing_query", query, params }).index;
  const made = [index("MATCH (n) RETURN n"), index("MATCH (n) RETURN id(n)"), index("MATCH (n) WHERE id(n) > $x RETURN n", { x: "a" }), index("MATCH (n) WHERE id(n) > $x RETURN n", { x: "b" })];
  for (const [i, j] of [[0, 1], [2, 3]]) {
    assert.throws(() => cg.call("standing_changes", { index: made[i], other: made[j] }), (e) => e.name === "IndexMismatchError" && e.kind === "InvalidValue");
  }
  assert.deepEqual(cg.call("standing_changes", { index: made[2], other: made[2] }).added, []);
  cg.release([], made);
});

check("typed results tell integral floats from integers", () => {
  const { snapshot } = cg.create({ edits: [{ op: "add_node", id: "a", attrs: { one: 1, float: float(1), half: 0.5, list: [float(2), [2]] } }] });
  const typed = { one: 1, float: float(1), half: 0.5, list: [float(2), [2]] };
  const plain = { one: 1, float: 1, half: 0.5, list: [2, [2]] };
  assert.deepEqual([cg.content(snapshot), cg.call("content", { snapshot, typed: true })].map((c) => c.nodes[0].attrs), [plain, typed]);
  const query = "MATCH (n) RETURN n.float, n.one, n.list, properties(n)";
  assert.deepEqual([cg.query(snapshot, query), cg.call("query", { snapshot, query, typed: true })].map((r) => r.rows[0]), [[1, 1, [2, [2]], plain], [float(1), 1, [float(2), [2]], typed]]);
  // What is read that way can be sent back: the content stays the same.
  const again = cg.commit(snapshot, Object.entries(typed).map(([key, value]) => ({ op: "set_node_attr", id: "a", key, value })));
  assert.deepEqual(cg.diff(snapshot, again.snapshot).node_attr_changes, []);
  cg.release([snapshot, again.snapshot]);
});

check("a rejected request changes nothing that a later one could see or pay for", () => {
  const node = (id) => ({ op: "add_node", id });
  const names = Array.from({ length: 1200 }, (_, i) => String(i));
  const ring = names.map((u, i) => ({ op: "add_edge", u, v: names[(i + 1) % names.length], weight: 1 }));
  const strangers = Array.from({ length: 9000 }, (_, i) => node(`extra${i}`));
  /** The same work in a module of its own, with or without rejected requests in between. */
  const work = (rejected) => {
    const own = new Chronograph(new WebAssembly.Instance(module));
    const reject = (op, fields, name) => {
      if (!rejected) return;
      const handles = own.call("handles");
      assert.throws(() => own.call(op, fields), (e) => e.name === name);
      assert.deepEqual(own.call("handles"), handles);
    };
    reject("create", { edits: strangers, messsage: "unknown field" }, "RequestError");
    reject("create", { edits: [...strangers, node("extra0")] }, "NodeExistsError");
    const start = own.create({ directed: false, edits: [...names.map(node), ...ring] });
    const index = own.call("index", { snapshot: start.snapshot, kind: "components", policy: "dynamic" });
    reject("commit", { parent: start.snapshot, edits: strangers, messsage: "unknown field" }, "RequestError");
    reject("commit", { parent: start.snapshot, edits: [...strangers, { op: "remove_node", id: "missing" }] }, "NodeNotFoundError");
    reject("advance", { parent: start.snapshot, commits: [{ edits: strangers }, { edits: [node("0")] }], indexes: [index.index] }, "NodeExistsError");
    const after = own.commit(start.snapshot, [node("new"), { op: "remove_edge", u: "0", v: "1" }]);
    const moved = own.call("index_at", { index: index.index, snapshot: after.snapshot });
    return { start, index, after, moved, unrelated: own.create({ edits: [node("z")] }), size: own.call("to_bytes", { snapshot: after.snapshot }).data.length };
  };
  // The search for another way around the ring exceeds its budget, which depends on how many node
  // IDs the lineage knows.
  const clean = work(false);
  assert.equal(clean.moved.mode, "rebuild");
  assert.deepEqual(work(true), clean);
});

check("malformed requests never break the instance", () => {
  assert.throws(() => cg.call("no_such_op"), (e) => e.name === "RequestError");
  assert.throws(() => cg.call("info", { snapshot: 99999 }), (e) => e.name === "HandleError");
  assert.equal(cg.version().algorithms.length > 0, true);
});

console.log(`${checks} checks passed`);

// The Playground's own logic, then the Ontology Studio's, against the same module.
await import("./playground.mjs");
await import("./ontology_studio.mjs");
