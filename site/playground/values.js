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

/** Display text for a value read by parseJson or returned by the engine, JSON-like but exact:
 * BigInt digits, `1.0` for a Float64, NaN, infinities and `-0.0`. Never throws on BigInt, unlike
 * JSON.stringify. */
export function formatValue(value) {
  switch (typeof value) {
    case "bigint":
      return value.toString();
    case "number":
      return numberText(value);
    case "string":
      return JSON.stringify(value);
    case "object": {
      if (value === null) return "null";
      if (value instanceof Float64) {
        const text = numberText(value.value);
        return /^-?\d+$/.test(text) ? `${text}.0` : text;
      }
      if (Array.isArray(value)) return `[${value.map(formatValue).join(", ")}]`;
      return `{${Object.entries(value).map(([k, v]) => `${JSON.stringify(k)}: ${formatValue(v)}`).join(", ")}}`;
    }
    default:
      return String(value);
  }
}

const NUMBER = /-?(?:0|[1-9]\d*)(\.\d+)?([eE][+-]?\d+)?/y;
const SPACE = /[ \t\n\r]*/y;
const STRING = /"(?:[^"\\\u0000-\u001f]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*"/y;

/** Parses JSON text like `JSON.parse`, but reads numbers the way the engine does instead of
 * rounding them: integer literals stay exact (BigInt outside the safe range) and literals with
 * a fraction or an exponent are floats (Float64 when the value is integral, so that `1.0` is not
 * sent as the integer 1). Duplicate keys are an error rather than silently dropped. */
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
    for (const [word, v] of [["true", true], ["false", false], ["null", null]]) {
      if (text.startsWith(word, i)) {
        i += word.length;
        return v;
      }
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
  const string = () => {
    STRING.lastIndex = i;
    const m = STRING.exec(text);
    if (!m) fail("invalid string");
    i = STRING.lastIndex;
    return JSON.parse(m[0]);
  };
  const result = value(0);
  skip();
  if (i !== text.length) fail("unexpected characters after the value");
  return result;
}
