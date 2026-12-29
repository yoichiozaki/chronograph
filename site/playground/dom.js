import { ChronographError } from "./chronograph.js";
import { fieldText, formatValue, isMap, parseJson, readText, wellFormed } from "./values.js";

export const $ = (id) => document.getElementById(id);
const NS = "http://www.w3.org/2000/svg";

export function h(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (v !== undefined && v !== null && v !== false) e.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat()) if (c !== null && c !== undefined) e.append(c instanceof Node ? c : String(c));
  return e;
}

export function svg(tag, attrs = {}, parent) {
  const e = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  if (parent) parent.appendChild(e);
  return e;
}

export function describe(e) {
  if (!(e instanceof ChronographError)) return String(e?.message ?? e);
  let text = `${e.name}: ${e.message}`;
  for (const c of e.details.conflicts ?? []) text += `\n  • ${c.message}`;
  return text;
}

export function setStatus(text, error = false) {
  const s = $("status");
  s.textContent = text;
  s.className = error ? "error" : "";
}

export function showError(box, e, more = "") {
  const el = $(box);
  el.hidden = !e;
  el.textContent = e ? describe(e) + more : "";
}

export const field = (form, name) => form.elements.namedItem(name);

/** The string that a field for an ID or a key holds, exactly; the forms never trim or parse it
 * otherwise (see readText). It is one that the engine takes, so the page can ask about it. */
export const textOf = (form, name, what) => wellFormed(readText(field(form, name).value, what), what);

export function jsonInput(text, what) {
  if (!text.trim()) return undefined;
  try {
    return parseJson(text);
  } catch (e) {
    throw new Error(`${what} is not valid JSON: ${e.message}`);
  }
}

/** The attributes that a field holds, or undefined if it is empty. */
export function attrsInput(text) {
  const attrs = jsonInput(text, "Attributes");
  if (attrs !== undefined && !isMap(attrs)) throw new Error(`Attributes must be a JSON object, not ${formatValue(attrs)}`);
  return attrs;
}

/** A field of one line drops the line breaks of what is pasted or dropped into it, so that the ID
 * "A\nB" would become AB, another node's. It becomes the JSON string "A\nB" instead. */
export function keepLineBreaks(input) {
  const insert = (event, data) => {
    if (!/[\r\n]/.test(data)) return;
    event.preventDefault();
    const pasted = event.type === "paste";
    const before = pasted ? input.value.slice(0, input.selectionStart) : "";
    const after = pasted ? input.value.slice(input.selectionEnd) : "";
    input.value = before.startsWith('"') ? before + JSON.stringify(data).slice(1, -1) + after : fieldText(before + data + after);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  };
  input.addEventListener("paste", (event) => insert(event, event.clipboardData.getData("text/plain")));
  input.addEventListener("drop", (event) => insert(event, event.dataTransfer.getData("text/plain")));
}
