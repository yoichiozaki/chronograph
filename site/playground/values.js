// Exact values for the Playground: what the forms read and what the panels show stays exact
// (64-bit integers as BigInt, integral floats as Float64), as in the engine. This module has no
// DOM access, so tests/wasm/playground.mjs checks it under Node.js.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { Float64 } from "./chronograph.js";

const MAX_SAFE = BigInt(Number.MAX_SAFE_INTEGER);

/** The exact value of a decimal integer literal: a number inside the safe range, a BigInt
 * outside it (where `Number(text)` would round). */
function integer(text) {
  const big = BigInt(text);
  return big >= -MAX_SAFE && big <= MAX_SAFE ? Number(big) : big;
}

/** Parses a signed decimal integer (a timestamp, for example) without rounding: a number inside
 * the safe range, a BigInt outside it. Throws an Error naming `what` on any other text. */
export function parseInteger(text, what = "the value") {
  const t = String(text).trim();
  if (!/^-?\d+$/.test(t)) throw new Error(`${what} must be an integer`);
  return integer(t);
}

/** Parses a nonnegative decimal integer (an edge weight) without rounding. */
export function parseWeight(text) {
  const t = String(text).trim();
  if (!/^\d+$/.test(t)) throw new Error("the weight must be a nonnegative integer");
  return integer(t);
}

function numberText(x) {
  if (Number.isNaN(x)) return "NaN";
  if (!Number.isFinite(x)) return x > 0 ? "Infinity" : "-Infinity";
  return Object.is(x, -0) ? "-0.0" : String(x);
}

/** Characters that cannot be seen: controls and line breaks, format characters, every space but
 * the ordinary one, unassigned and private ones; and ordinary spaces after the first of a run,
 * which HTML and SVG collapse. */
const HIDDEN = /[\p{C}\p{Zl}\p{Zp}]|(?! )\p{Zs}|(?<= ) /u;
const ALL_HIDDEN = new RegExp(HIDDEN, "gu");
/** The same and accents that are characters of their own: "e\u0301" looks like "\u00e9". */
const HIDDEN_OR_MARK = new RegExp(`${HIDDEN.source}|\\p{M}`, "gu");
const composed = (text) => text.normalize("NFC") === text;

/** `text` as a JSON string that shows every character and looks like no other string. */
function quote(text) {
  const escape = (c) => [...Array(c.length).keys()].map((i) => `\\u${c.charCodeAt(i).toString(16).padStart(4, "0")}`).join("");
  return JSON.stringify(text).replace(composed(text) ? ALL_HIDDEN : HIDDEN_OR_MARK, escape);
}

/** Display text for a value read by parseJson or returned by the engine, JSON-like but exact:
 * BigInt digits, `1.0` for a Float64, NaN (with its bits if they are not the ordinary ones),
 * infinities and `-0.0`. parseJson reads it back as the same value, so that a form can show a value
 * for editing. Never throws on BigInt, unlike JSON.stringify. */
export function formatValue(value) {
  switch (typeof value) {
    case "bigint":
      return value.toString();
    case "number":
      return numberText(value);
    case "string":
      return quote(value);
    case "object": {
      if (value === null) return "null";
      if (value instanceof Float64) {
        const text = numberText(value.value);
        if (value.bits) return `${text}(${value.bits})`;
        return /^-?\d+$/.test(text) ? `${text}.0` : text;
      }
      if (Array.isArray(value)) return `[${value.map(formatValue).join(", ")}]`;
      return `{${Object.entries(value).map(([k, v]) => `${quote(k)}: ${formatValue(v)}`).join(", ")}}`;
    }
    default:
      return String(value);
  }
}

/** Whether a value is a map, as attributes are. */
export const isMap = (v) => v !== null && typeof v === "object" && !Array.isArray(v) && !(v instanceof Float64);

/** Whether two values are one to the engine: `1` and `1.0` are not, nor are two NaNs with different
 * bits, but the order of the keys of a map makes no difference. */
export function sameValue(a, b) {
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((x, i) => sameValue(x, b[i]));
  if (isMap(a) && isMap(b)) {
    const keys = Object.keys(a);
    return keys.length === Object.keys(b).length && keys.every((k) => Object.hasOwn(b, k) && sameValue(a[k], b[k]));
  }
  return formatValue(a) === formatValue(b);
}

/** Like formatValue, on several lines where one would be longer than `width`. */
export function formatPretty(value, width = 80) {
  const lines = (v, indent, key) => {
    const flat = key + formatValue(v);
    const holds = v !== null && typeof v === "object" && !(v instanceof Float64) && Object.keys(v).length > 0;
    if (!holds || indent.length + flat.length <= width) return flat;
    const inner = `${indent}  `;
    const items = Array.isArray(v) ? v.map((x) => lines(x, inner, "")) : Object.entries(v).map(([k, x]) => lines(x, inner, `${quote(k)}: `));
    const [open, close] = Array.isArray(v) ? "[]" : "{}";
    return `${key}${open}\n${items.map((item) => inner + item).join(",\n")}\n${indent}${close}`;
  };
  return lines(value, "", "");
}

/** The first `limit` characters of `text`, and how many more there are. */
export function truncate(text, limit) {
  if (text.length <= limit) return text;
  const end = /[\ud800-\udbff]/.test(text[limit - 1]) ? limit - 1 : limit;
  return `${text.slice(0, end)}… (${text.length - end} more characters)`;
}

/** How a node ID, an attribute key or the key of a parallel edge is written in a field and in
 * labels: as it is, or as a JSON string if it is empty, starts with a quote, or has characters
 * that one cannot see or that a field would drop (a line break, a space at an end). readText
 * reads every such text back as the same string. */
export function fieldText(text) {
  return text === "" || /^["\s]|\s$/.test(text) || HIDDEN.test(text) || !composed(text) ? quote(text) : text;
}

/** The string that the text of a field stands for: exactly the text, or if it starts with a quote
 * the JSON string that it is. Throws an Error naming `what` on a quote that starts no JSON
 * string. */
export function readText(text, what = "the text") {
  if (!text.startsWith('"')) return text;
  try {
    if (!text.endsWith('"')) throw new SyntaxError("JSON.parse would pass over blanks at the end");
    return JSON.parse(text);
  } catch {
    throw new Error(`${what}: a text that starts with a quote is read as a JSON string, but this is not one; write ${quote(text)} for the text itself`);
  }
}

/** `text`, which the engine takes for a name. Throws an Error naming `what` for one that no graph can hold,
 * because it has halves of characters (surrogates that are not in pairs). */
export function wellFormed(text, what = "the text") {
  if (text.isWellFormed()) return text;
  throw new Error(`${what}: ${quote(text)} has half of a character (a surrogate that is not in a pair), which no graph can hold`);
}

const OTHER_VALUE = /^(?:-?\d+(?:\.\d+)?(?:e[-+]?\d+)?|-?Infinity|NaN(?:\(.*\))?|true|false|null|[[{].*)$/i;

/** One cell of a table of results: a string as fieldText writes it, but quoted as well if it
 * could be taken for another value (`null`, `42`, `[a]`); anything else as formatValue does. */
export function formatCell(value) {
  if (typeof value !== "string") return formatValue(value);
  return OTHER_VALUE.test(value) ? quote(value) : fieldText(value);
}

/** An exact rational of the engine, `"p/q"`, without a denominator of 1. */
export function formatRational(text) {
  return text.endsWith("/1") ? text.slice(0, -2) : text;
}

const plain = (v) => (v instanceof Float64 ? v.value : v);

/** A key for the edge between `u` and `v` (in either order when undirected). Node IDs may hold
 * any character, the separators of a joined string included, so the key is the JSON text of
 * the pair, which is unique for every pair of strings. */
export function edgeKey(u, v, directed) {
  return JSON.stringify(directed || u <= v ? [u, v] : [v, u]);
}

/** A node ID or attribute key for descriptions such as the staged edits: a plain word as is,
 * anything else (whitespace, arrows, quotes, control characters, the empty string) as a JSON
 * string, so that every character stays visible and an ID never reads as an edge. */
export function formatId(id) {
  return /^[\p{L}\p{N}_.:-]+$/u.test(id) && !id.includes("->") ? id : quote(id);
}

/** A number for scales and colors only (BigInt beyond 2^53 rounds): never show or compare it. */
export function toNumber(value) {
  return Number(plain(value));
}

/** Orders numeric results exactly — numbers, BigInts (64-bit integers and 128-bit distances)
 * and Float64 — with NaN last. Mixed comparisons between number and BigInt are exact in
 * JavaScript, while subtracting them would need a lossy conversion. */
export function compareValues(a, b) {
  const [x, y] = [plain(a), plain(b)];
  if (Number.isNaN(x) || Number.isNaN(y)) return Number.isNaN(x) - Number.isNaN(y);
  return x < y ? -1 : x > y ? 1 : 0;
}

/** The order of a table that begins with the largest value. NaN is last there, too. */
export function largestFirst(a, b) {
  return Number.isNaN(plain(a)) || Number.isNaN(plain(b)) ? compareValues(a, b) : compareValues(b, a);
}

/** Short display text for a numeric result: integers (number or BigInt) with every digit,
 * fractions with four decimals or three significant digits. */
export function formatNumber(value) {
  const x = plain(value);
  if (typeof x !== "number") return formatValue(x);
  if (Number.isInteger(x) || !Number.isFinite(x)) return numberText(x);
  return Math.abs(x) >= 1000 || Math.abs(x) < 0.001 ? x.toExponential(3) : x.toFixed(4);
}

/** Short display text for a guaranteed upper bound: three digits, rounded up. The nearest number can be
 * smaller than the bound, and is none then. */
export function formatBound(x) {
  const text = x.toExponential(2);
  if (Number(text) >= x) return text;
  const [digits, exponent] = text.split("e");
  return Number(`${Number(digits) + 0.01}e${exponent}`).toExponential(2);
}

const WORDS = [["true", true], ["false", false], ["null", null], ["Infinity", Infinity], ["-Infinity", -Infinity], ["NaN", NaN]];
const NAN_BITS = /\(0x[\da-f]{16}\)/iy;
const NUMBER = /-?(?:0|[1-9]\d*)(\.\d+)?([eE][+-]?\d+)?/y;
const SPACE = /[ \t\n\r]*/y;
const STRING = /"(?:[^"\\\u0000-\u001f]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*"/y;

/** Parses JSON text like `JSON.parse`, but reads numbers the way the engine does instead of
 * rounding them: integer literals stay exact (BigInt outside the safe range) and literals with
 * a fraction or an exponent are floats (Float64 when the value is integral, so that `1.0` is not
 * sent as the integer 1). The numbers that JSON lacks are read as formatValue writes them:
 * `Infinity`, `-Infinity`, `NaN`, and `NaN(0xfff8000000000001)` for one with bits of its own.
 * Duplicate keys are an error rather than silently dropped. */
export function parseJson(text) {
  let i = 0;
  const fail = (message) => {
    throw new SyntaxError(`${message} at position ${i}`);
  };
  const skip = () => {
    SPACE.lastIndex = i;
    SPACE.exec(text);
    i = SPACE.lastIndex;
  };
  const value = (depth) => {
    if (depth > 256) fail("nesting too deep");
    skip();
    const c = text[i];
    if (c === "{") {
      i++;
      const out = {};
      const keys = new Set();
      skip();
      if (text[i] === "}") {
        i++;
        return out;
      }
      for (;;) {
        skip();
        if (text[i] !== '"') fail("expected a string key");
        const key = string();
        if (keys.has(key)) fail(`duplicate key ${JSON.stringify(key)}`);
        keys.add(key);
        skip();
        if (text[i] !== ":") fail("expected ':'");
        i++;
        // defineProperty: a "__proto__" key is an ordinary key, as with JSON.parse.
        Object.defineProperty(out, key, { value: value(depth + 1), enumerable: true, writable: true, configurable: true });
        skip();
        if (text[i] === ",") i++;
        else if (text[i] === "}") {
          i++;
          return out;
        } else fail("expected ',' or '}'");
      }
    }
    if (c === "[") {
      i++;
      const out = [];
      skip();
      if (text[i] === "]") {
        i++;
        return out;
      }
      for (;;) {
        out.push(value(depth + 1));
        skip();
        if (text[i] === ",") i++;
        else if (text[i] === "]") {
          i++;
          return out;
        } else fail("expected ',' or ']'");
      }
    }
    if (c === '"') return string();
    const word = WORDS.find(([w]) => text.startsWith(w, i));
    if (word) {
      i += word[0].length;
      return word[0] === "NaN" && text[i] === "(" ? nan() : word[1];
    }
    NUMBER.lastIndex = i;
    const m = NUMBER.exec(text);
    if (!m) fail("unexpected character");
    i = NUMBER.lastIndex;
    if (m[1] === undefined && m[2] === undefined) return integer(m[0]);
    const x = Number(m[0]);
    if (!Number.isFinite(x)) fail(`number ${m[0]} out of range`);
    return Number.isInteger(x) && !Object.is(x, -0) ? new Float64(x) : x;
  };
  /** A NaN by its bits. */
  const nan = () => {
    NAN_BITS.lastIndex = i;
    const m = NAN_BITS.exec(text);
    const x = m && Float64.fromBits(m[0].slice(1, -1));
    if (!m || !Number.isNaN(x.value)) fail("expected the 64 bits of a NaN, as in NaN(0xfff8000000000001),");
    i = NAN_BITS.lastIndex;
    return x.bits === undefined ? NaN : x;
  };
  const string = () => {
    STRING.lastIndex = i;
    const m = STRING.exec(text);
    if (!m) fail("invalid string");
    const s = JSON.parse(m[0]);
    if (!s.isWellFormed()) fail("a string has half of a character (a surrogate that is not in a pair), which no graph can hold,");
    i = STRING.lastIndex;
    return s;
  };
  const result = value(0);
  skip();
  if (i !== text.length) fail("unexpected characters after the value");
  return result;
}
