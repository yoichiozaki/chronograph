// Chronograph for JavaScript: a small wrapper over the WebAssembly module's JSON protocol.
//
//   import { load } from "./chronograph.js";
//   const cg = await load(new URL("./chronograph.wasm", import.meta.url));
//   const v1 = cg.create({ directed: true, message: "v1", edits: [
//     { op: "add_node", id: "a" }, { op: "add_node", id: "b" },
//     { op: "add_edge", u: "a", v: "b", weight: 3 } ] });
//   cg.run(v1.snapshot, "shortest_path_length", { source: "a", target: "b" }); // 3
//
// Every operation of docs/wasm.md is available through `call(op, fields)`; the methods below
// are shorthands. Integers outside Number.MAX_SAFE_INTEGER come back as BigInt and may be
// passed as BigInt; NaN, infinities and -0 round-trip as numbers; integral numbers are sent as
// the exact integers they hold unless wrapped with `float(x)`, and the integral floats of change
// sets, Datalog facts and standing queries and every NaN with bits of its own come back wrapped, so
// a diff replays exactly and a fact can be looked up and explained. Failures throw ChronographError,
// and a value that has no exact form in a request a TypeError.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

const TAGS = new Set(["$int", "$float", "$map"]);

/** An error reported by Chronograph: `name` is the error class (as in the Python bindings),
 * `kind` the broad category and `details` every structured field of the error. */
export class ChronographError extends Error {
  constructor(error) {
    super(error.message);
    this.name = error.name;
    this.kind = error.kind;
    this.details = error;
  }
}

function soleKey(object) {
  let only;
  for (const key in object) {
    if (!Object.hasOwn(object, key)) continue;
    if (only !== undefined) return undefined;
    only = key;
  }
  return only;
}

function floatTag(x) {
  if (Number.isNaN(x)) return "NaN";
  if (!Number.isFinite(x)) return x > 0 ? "inf" : "-inf";
  const view = new DataView(new ArrayBuffer(8));
  view.setFloat64(0, x);
  return `0x${view.getBigUint64(0).toString(16).padStart(16, "0")}`;
}

/** The bits of JavaScript's (and the engine's) ordinary NaN. */
const NAN_BITS = "0x7ff8000000000000";

/** A number to send as a float even when its value is integral (JavaScript has one number
 * type, so integral numbers are sent as integers): `float(1)` is the float `1.0`. Change sets,
 * conflicts, Datalog facts and standing queries return their integral float values as Float64 too,
 * so that they can be sent back unchanged; `valueOf()` makes it usable in arithmetic.
 *
 * A NaN has a sign and 51 bits of payload that a JavaScript number does not keep. One that
 * differs from the ordinary NaN comes from the engine as a Float64 whose `bits` hold all 64
 * (`"0x"` and 16 hexadecimal digits); no other Float64 has this property. */
export class Float64 {
  constructor(value) {
    this.value = Number(value);
  }
  /** The float with these 64 bits: a BigInt, or `"0x"` and 16 hexadecimal digits. */
  static fromBits(bits) {
    const text = typeof bits === "bigint" && bits >= 0n ? `0x${bits.toString(16).padStart(16, "0")}` : String(bits).toLowerCase();
    if (!/^0x[0-9a-f]{16}$/.test(text)) throw new RangeError(`${String(bits)} is not 64 bits`);
    const view = new DataView(new ArrayBuffer(8));
    view.setBigUint64(0, BigInt(text));
    const float = new Float64(view.getFloat64(0));
    if (Number.isNaN(float.value) && text !== NAN_BITS) float.bits = text;
    return float;
  }
  valueOf() {
    return this.value;
  }
  toString() {
    return String(this.value);
  }
}

/** Shorthand for `new Float64(value)`. */
export const float = (value) => new Float64(value);

/** What a value is, for error messages. */
function kindOf(value) {
  if (value === null || value === undefined) return String(value);
  if (Array.isArray(value)) return "an array";
  const name = typeof value === "object" ? value.constructor?.name : typeof value;
  if (!name || name === "Object") return "an object that inherits from another one";
  return `${/^[aeio]/i.test(name) ? "an" : "a"} ${name}`;
}

const sourceOf = (f) => Function.prototype.toString.call(f);
const OBJECT_SOURCE = sourceOf(Object);

/** Whether `value` is an object like `{...}` or `Object.create(null)`, of any realm: everything it
 * holds is its own. The Object.prototype of a frame is another object. Its constructor tells it from
 * the prototype of a `class ... extends null`, which has nothing above it either, but from which an
 * instance may inherit what it is asked for. */
function isPlain(value) {
  if (value === null || typeof value !== "object") return false;
  const prototype = Object.getPrototypeOf(value);
  if (prototype === null || prototype === Object.prototype) return true;
  if (Object.getPrototypeOf(prototype) !== null || !Object.hasOwn(prototype, "constructor")) return false;
  const { constructor } = prototype;
  return typeof constructor === "function" && constructor.prototype === prototype && sourceOf(constructor) === OBJECT_SOURCE;
}

/** Whether `value` is an instance of this built-in class, of any realm: the classes of a frame or of
 * a Node.js context are other ones, but their instances have the same tag. */
const isA = (value, builtin, name) => value instanceof builtin || Object.prototype.toString.call(value) === `[object ${name}]`;

/** The protocol's form of a plain object (its own enumerable properties, as in JSON.stringify) or a
 * Map with string keys; entries that are undefined are left out. Anything else is a TypeError: a Set
 * or a Date would arrive empty, and an instance of a class, or an object that inherits from another
 * one, without what its prototype holds. `checkKey` may throw for a key that must not be there. */
function encodeRecord(value, what, checkKey) {
  const plain = isPlain(value);
  if (!plain && !isA(value, Map, "Map")) throw new TypeError(`${what} ${kindOf(value)}`);
  const out = {};
  // A Map says itself what it holds: a proxy or a subclass may keep its entries elsewhere.
  for (const [key, item] of plain ? Object.entries(value) : value) {
    if (typeof key !== "string") throw new TypeError("object keys must be strings");
    checkKey?.(key);
    if (item === undefined) continue;
    // Assigning to `__proto__` would set the prototype instead of a key.
    if (key !== "__proto__") out[key] = encode(item);
    else Object.defineProperty(out, key, { value: encode(item), enumerable: true, writable: true, configurable: true });
  }
  return out;
}

/** Converts a JavaScript value into the protocol's JSON form (BigInt, integral numbers outside
 * the safe range, non-finite numbers, `-0` and Float64 become tags; maps whose only key is a tag
 * name are escaped). Objects are plain objects, Maps with string keys, arrays and Float64;
 * everything else is a TypeError. */
export function encode(value) {
  switch (typeof value) {
    case "bigint":
      return { $int: value.toString() };
    case "number":
      // JSON.stringify would turn -0 into 0, an integer.
      if (!Number.isFinite(value) || Object.is(value, -0)) return { $float: floatTag(value) };
      // Beyond the safe range JSON.stringify writes the shortest decimal that reads back as the
      // same double (1000000000000000128 becomes "1000000000000000100"), which is a different
      // integer: send the exact integer the number holds instead.
      return Number.isInteger(value) && !Number.isSafeInteger(value) ? { $int: BigInt(value).toString() } : value;
    case "string":
    case "boolean":
      return value;
    case "undefined":
      return null;
    case "object": {
      if (value === null) return null;
      if (value instanceof Float64) return { $float: Number.isNaN(value.value) && value.bits ? value.bits : floatTag(value.value) };
      if (Array.isArray(value)) return Array.from(value, (item) => encode(item));
      const out = encodeRecord(value, "cannot encode");
      const only = soleKey(out);
      return only !== undefined && TAGS.has(only) ? { $map: out } : out;
    }
    default:
      throw new TypeError(`cannot encode a ${typeof value}`);
  }
}

function decodeFloat(tag) {
  if (tag === "NaN") return NaN;
  if (tag === "inf") return Infinity;
  if (tag === "-inf") return -Infinity;
  const x = Float64.fromBits(tag);
  // A plain number would be sent back as an integer, or as the ordinary NaN.
  return x.bits !== undefined || (Number.isInteger(x.value) && !Object.is(x.value, -0)) ? x : x.value;
}

/** Converts a protocol value (as parsed by JSON.parse) back into JavaScript values, in place:
 * `$int` tags become BigInt, `$float` tags numbers (Float64 where a plain number would not be sent
 * back as the same float: integral values, and NaNs with bits of their own) and `$map` escapes
 * plain objects. */
export function decode(value) {
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i++) value[i] = decode(value[i]);
    return value;
  }
  if (value === null || typeof value !== "object") return value;
  const only = soleKey(value);
  if (only === "$int") return BigInt(value.$int);
  if (only === "$float") return decodeFloat(value.$float);
  const target = only === "$map" ? value.$map : value;
  for (const key of Object.keys(target)) target[key] = decode(target[key]);
  return target;
}

/** One instance of the WebAssembly module and its session (snapshot, index and program handles). */
export class Chronograph {
  #exports;
  #encoder = new TextEncoder();
  #decoder = new TextDecoder("utf-8", { fatal: true });

  constructor(instance) {
    this.#exports = instance.exports;
  }

  /** Sends one request and returns its decoded result, or throws ChronographError. `fields` is a
   * plain object or a Map; a TypeError reports anything else before the engine sees it. */
  call(op, fields = {}) {
    return this.#request({ op }, fields);
  }

  /** Sends the request with the fields `given`, which are arguments of the method called, and with those
   * in `more`, the container that the user has passed. A field in both is a TypeError, because one of its
   * two values would be lost. */
  #request(given, more) {
    const what = `the fields of the request ${JSON.stringify(given.op)}`;
    const request = {
      ...encodeRecord(more, `${what} must be an object or a Map, not`, (key) => {
        if (Object.hasOwn(given, key)) throw new TypeError(`${what} must not contain "${key}", which is an argument`);
      }),
      ...encodeRecord(given),
    };
    const reply = JSON.parse(this.exchange(JSON.stringify(request)));
    if (reply.error) throw new ChronographError(decode(reply.error));
    return decode(reply.ok);
  }

  /** Sends a request as JSON text and returns the response as JSON text, an error too. A worker passes both
   * on as they are: a message between threads would take the class from a Float64 or a ChronographError. */
  exchange(text) {
    if (typeof text !== "string") throw new TypeError(`the request must be a string, not ${text === null ? "null" : typeof text}`);
    // UTF-8 has no lone surrogates, and the encoder would write U+FFFD for them without a word.
    if (!text.isWellFormed()) return JSON.stringify({ error: { name: "RequestError", kind: "InvalidValue", message: "the text of the request has an unpaired surrogate" } });
    const bytes = this.#encoder.encode(text);
    const wasm = this.#exports;
    const input = wasm.cg_input(bytes.length) >>> 0;
    new Uint8Array(wasm.memory.buffer, input, bytes.length).set(bytes);
    const length = wasm.cg_call(bytes.length) >>> 0;
    // Handling the request may have grown the memory, so take a fresh view of it.
    const output = new Uint8Array(wasm.memory.buffer, wasm.cg_output() >>> 0, length);
    return this.#decoder.decode(output);
  }

  /** Size of the module's memory in bytes. It grows with what the session holds and never shrinks;
   * what `release` frees is used again. */
  get memoryBytes() {
    return this.#exports.memory.buffer.byteLength;
  }

  version() {
    return this.call("version");
  }
  /** `create(options)` sends `options` unchanged, so that a misspelled field is reported like
   * any unknown field; omitted fields take the protocol's defaults. */
  create(options = {}) {
    return this.call("create", options);
  }
  commit(parent, edits = [], message = "", timestamp) {
    return this.call("commit", { parent, edits, message, timestamp });
  }
  /** `options` are more fields of the request, in a plain object or a Map as for `call`:
   * `{ implied_nodes: true }` for versions that hold RDF, and `{ resolve: "ours" }`, `{ resolve: "theirs" }`
   * or a list of the conflicts of the error, each with `take: "ours"`, `take: "theirs"` or a `value`, for
   * what the versions disagree about. */
  merge(ours, theirs, message = "", timestamp, options = {}) {
    return this.#request({ op: "merge", ours, theirs, message, timestamp }, options);
  }
  /** What `merge(ours, theirs)`, with the same `options`, changes in `ours`, or cannot decide, as a
   * change set like that of `diff`. */
  mergeChanges(ours, theirs, options = {}) {
    return this.#request({ op: "merge_changes", ours, theirs }, options);
  }
  diff(old, current) {
    return this.call("diff", { old, new: current });
  }
  content(snapshot) {
    return this.call("content", { snapshot });
  }
  history(snapshot) {
    return this.call("history", { snapshot });
  }
  /** The `columns` and `rows` of the result. In the rows a node is its ID, a string like any other, and a
   * relationship `[u, v]`; `kinds` says for each column whether it holds these: "node", "relationship"
   * or null. `max_rows` bounds each step here, in `queryHistory` and in `execute`. */
  query(snapshot, query, params = {}, max_rows) {
    return this.call("query", { snapshot, query, params, max_rows });
  }
  /** How `query` is answered: its `steps`, whether a standing query of it is `maintained`, the `reason` if
   * not, the steps whose changes `rebuilds` it, and the plan as `text`. The query does not run, unless `run` is true: then the steps have counts. */
  explain(snapshot, query, params = {}, run = false, max_rows) {
    return this.call("query_explain", { snapshot, query, params, run, max_rows });
  }
  /** The rows that `query` has had along the history of `snapshot`, from the version `since` (its
   * beginning if omitted): `spans`, each with its `row`, the version `since` which it is there and the
   * version `until` which it was (null if it still is), and their times. */
  queryHistory(snapshot, query, params = {}, since, max_rows) {
    return this.call("query_history", { snapshot, query, params, since, max_rows });
  }
  /** The new version, with what `query` returns for the statement and with `counters` of its changes. */
  execute(parent, query, params = {}, message = "", timestamp, max_rows) {
    return this.call("execute", { parent, query, params, message, timestamp, max_rows });
  }
  rdfParse(data, format, options = {}) {
    return this.#request({ op: "rdf_parse", data, format }, options);
  }
  rdfSerialize(snapshot, format = "turtle", options = {}) {
    return this.#request({ op: "rdf_serialize", snapshot, format }, options);
  }
  jsonldExpand(data, options = {}) {
    return this.#request({ op: "jsonld_expand", data }, options);
  }
  jsonldCompact(data, context, options = {}) {
    return this.#request({ op: "jsonld_compact", data, context }, options);
  }
  sparqlQuery(snapshot, query, params = {}, options = {}) {
    return this.#request({ op: "sparql_query", snapshot, query, params }, options);
  }
  sparqlUpdate(parent, update, params = {}, options = {}) {
    return this.#request({ op: "sparql_update", parent, update, params }, options);
  }
  sparqlExplain(snapshot, query, params = {}, run = false, options = {}) {
    return this.#request({ op: "sparql_explain", snapshot, query, params, run }, options);
  }
  /** Reads a SELECT or ASK result that another program has written. */
  sparqlReadResults(data, format) {
    return this.call("sparql_read_results", { data, format });
  }
  sparqlQueryHistory(snapshot, query, params = {}, since, options = {}) {
    return this.#request({ op: "sparql_query_history", snapshot, query, params, since }, options);
  }
  shaclValidate(snapshot, options = {}) {
    return this.#request({ op: "shacl_validate", snapshot }, options);
  }
  shaclHistory(snapshot, options = {}) {
    return this.#request({ op: "shacl_history", snapshot }, options);
  }
  shaclReport(index, options = {}) {
    return this.#request({ op: "shacl_report", index }, options);
  }
  datalog(snapshot, program, options = {}) {
    return this.#request({ op: "datalog", snapshot, program }, options);
  }
  datalogExplain(snapshot, program, run = false, options = {}) {
    return this.#request({ op: "datalog_explain", snapshot, program, run }, options);
  }
  /** `pattern`: a value or null (any value) for each column; undefined for all facts. */
  datalogHistory(snapshot, program, relation, pattern, since, options = {}) {
    return this.#request({ op: "datalog_history", snapshot, program, relation, pattern, since }, options);
  }
  /** Omit a subject, predicate or object to match all node IDs there. */
  ontologyHistory(snapshot, subject, predicate, object, since, options = {}) {
    return this.#request({ op: "ontology_history", snapshot, subject, predicate, object, since }, options);
  }
  linearProgram(objective, constraints = [], options = {}) {
    return this.#request({ op: "linear_program", objective, constraints }, options);
  }
  run(snapshot, algorithm, args = {}) {
    return this.call("run", { snapshot, algorithm, args });
  }
  release(snapshots = [], indexes = [], programs = []) {
    return this.call("release", { snapshots, indexes, programs });
  }
}

/** Compiles and instantiates the module from a URL, a Response, bytes or a compiled module. */
export async function load(source) {
  let module;
  if (isA(source, WebAssembly.Module, "WebAssembly.Module")) {
    module = source;
  } else if (isA(source, ArrayBuffer, "ArrayBuffer") || ArrayBuffer.isView(source)) {
    module = await WebAssembly.compile(source);
  } else {
    const response = isA(source, Response, "Response") ? source : await fetch(source);
    if (!response.ok) throw new Error(`cannot load ${response.url}: HTTP ${response.status}`);
    const streaming = response.headers.get("content-type")?.startsWith("application/wasm");
    module = streaming
      ? await WebAssembly.compileStreaming(response)
      : await WebAssembly.compile(await response.arrayBuffer());
  }
  return new Chronograph(await WebAssembly.instantiate(module, {}));
}
