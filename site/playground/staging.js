// The staged edits of the Playground: a list of operations, each with what the user changed and
// nothing else. The list is applied anew to the head of the branch whenever one of the two changes,
// so an edit that is unstaged, a merge or a revert leaves no trace in what the other edits do. No DOM
// access, so tests/wasm/playground.mjs compares the result with the engine's.
//
// Most edits are those of the protocol (docs/wasm.md). It replaces the attributes of a parallel edge
// all at once, so an edit of one of them is one of the page, which holds the names and the change:
//
//   { op: "change_parallel_edge", u, v, key, weight?, set: { name: value }, unset: [name] }
//   { op: "set_parallel_edge_attr", u, v, key, attr, value }
//   { op: "remove_parallel_edge_attr", u, v, key, attr }
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { edgeKey, fieldText, formatId, formatValue, sameValue } from "./values.js";

/** The edges of a version by pair of nodes (see edgeKey) and by key, which is undefined for the
 * single edge of a pair in a graph that is no multigraph. */
const indexed = new WeakMap();
function pairsOf(content, { directed, multigraph }) {
  if (!indexed.has(content)) {
    const pairs = new Map();
    for (const { u, v, key, weight, attrs } of multigraph ? content.parallel : content.edges) {
      const pair = edgeKey(u, v, directed);
      if (!pairs.has(pair)) pairs.set(pair, { u, v, edges: new Map() });
      pairs.get(pair).edges.set(key, { weight, attrs });
    }
    indexed.set(content, pairs);
  }
  return indexed.get(content);
}

/** Attributes with some of them set and some removed. */
const withChanges = (attrs, set, unset = []) => Object.fromEntries(Object.entries({ ...attrs, ...set }).filter(([name]) => !unset.includes(name)));

/** Why nothing can be done to an edge that is not there. */
export const noEdge = ({ u, v, key }) => `no edge with the key ${fieldText(key)} connects ${fieldText(u)} and ${fieldText(v)}`;

/** The key of a new parallel edge beside `edges`, as the engine chooses it: their number, or the
 * next one that is free. */
export function freeKey(edges) {
  let n = edges.size;
  while (edges.has(String(n))) n += 1;
  return String(n);
}

/** The edit that gives the parallel edge `edge` this weight and these attributes, or null if it has
 * them. It holds what differs only. */
export function changeOf({ u, v, key }, edge, { weight, attrs }) {
  const set = Object.fromEntries(Object.entries(attrs).filter(([name, value]) => !Object.hasOwn(edge.attrs, name) || !sameValue(edge.attrs[name], value)));
  const unset = Object.keys(edge.attrs).filter((name) => !Object.hasOwn(attrs, name));
  const same = sameValue(weight, edge.weight);
  if (same && unset.length === 0 && Object.keys(set).length === 0) return null;
  return { op: "change_parallel_edge", u, v, key, ...(same ? {} : { weight }), set, unset };
}

/** Applies the staged edits to a version, given by its summary (`directed`, `multigraph`) and its
 * typed `content`. The result:
 *
 * - `steps`: for each edit the `edit` to send to the engine, or a `problem` if it cannot be applied;
 *   those after it are applied as if it were not there. That is found out for parallel edges only.
 *   Everything else is left to the engine, which checks all of them when they are committed.
 * - `edges(u, v)`: the edges between two nodes in the end, key -> { weight, attrs }.
 * - `nodes` (id -> attrs) and `pairs`: the nodes that were added, and the pairs with changes. */
export function replay(version, content, staged) {
  const { directed, multigraph } = version;
  const nodes = new Map();
  const pairs = new Map();
  const edges = (u, v) => {
    const pair = edgeKey(u, v, directed);
    return (pairs.get(pair) ?? pairsOf(content, version).get(pair))?.edges ?? new Map();
  };

  const applyToNode = (e) => {
    if (e.op === "add_node") nodes.set(e.id, e.attrs ?? {});
    else if (e.op === "remove_node") {
      nodes.delete(e.id);
      for (const [pair, { u, v }] of [...pairsOf(content, version), ...pairs]) if (u === e.id || v === e.id) pairs.set(pair, { u, v, edges: new Map() });
    } else if (nodes.has(e.id)) {
      nodes.set(e.id, e.op === "set_node_attr" ? withChanges(nodes.get(e.id), { [e.key]: e.value }) : withChanges(nodes.get(e.id), {}, [e.key]));
    }
    return { edit: e };
  };

  const applyToEdge = (e) => {
    const { u, v } = e;
    const parallel = e.op.includes("parallel");
    if (parallel && !multigraph) return { problem: "this graph is no multigraph: its edges have no keys" };
    if (!parallel && multigraph) return { problem: "this graph is a multigraph: its edges are changed by their keys" };
    const key = parallel ? e.key : undefined;
    const all = new Map(edges(u, v));
    const edge = all.get(key);
    const done = (edit = e) => {
      pairs.set(edgeKey(u, v, directed), { u, v, edges: all });
      return { edit };
    };
    if (e.op === "add_edge" || e.op === "add_parallel_edge") {
      if (edge) return parallel ? { problem: `an edge with the key ${fieldText(key)} connects ${fieldText(u)} and ${fieldText(v)} already` } : { edit: e };
      all.set(key, { weight: e.weight, attrs: e.attrs ?? {} });
      return done();
    }
    if (!edge) return parallel ? { problem: noEdge(e) } : { edit: e };
    if (e.op === "remove_edge" || e.op === "remove_parallel_edge") {
      all.delete(key);
      return done();
    }
    const change = {
      set_weight: () => ({ weight: e.weight }),
      set_edge_attr: () => ({ set: { [e.key]: e.value } }),
      remove_edge_attr: () => ({ unset: [e.key] }),
      change_parallel_edge: () => e,
      set_parallel_edge_attr: () => ({ set: { [e.attr]: e.value } }),
      remove_parallel_edge_attr: () => ({ unset: [e.attr] }),
    }[e.op]();
    if (e.op === "remove_parallel_edge_attr" && !Object.hasOwn(edge.attrs, e.attr)) return { problem: `the edge has no attribute ${fieldText(e.attr)}` };
    const { weight = edge.weight } = change;
    const attrs = withChanges(edge.attrs, change.set, change.unset);
    all.set(key, { weight, attrs });
    return done(parallel ? { op: "set_parallel_edge", u, v, key, weight, attrs } : e);
  };

  return { steps: staged.map((e) => (e.u === undefined ? applyToNode(e) : applyToEdge(e))), edges, nodes, pairs };
}

/** A staged edit in a line. */
export function describeEdit(e) {
  const attrs = e.attrs && Object.keys(e.attrs).length ? ` ${formatValue(e.attrs)}` : "";
  const [id, u, v, key, attr] = [e.id, e.u, e.v, e.key, e.attr].map((x) => (x === undefined ? x : formatId(x)));
  switch (e.op) {
    case "add_node": return `+ node ${id}${attrs}`;
    case "remove_node": return `− node ${id}`;
    case "add_edge": return `+ edge ${u} → ${v} (${e.weight})${attrs}`;
    case "set_weight": return `~ weight ${u} → ${v} = ${e.weight}`;
    case "remove_edge": return `− edge ${u} → ${v}`;
    case "set_node_attr": return `~ node ${id}.${key} = ${formatValue(e.value)}`;
    case "remove_node_attr": return `− node ${id}.${key}`;
    case "set_edge_attr": return `~ edge (${u} → ${v}).${key} = ${formatValue(e.value)}`;
    case "remove_edge_attr": return `− edge (${u} → ${v}).${key}`;
    case "add_parallel_edge": return `+ edge ${u} → ${v} [${key}] (${e.weight})${attrs}`;
    case "remove_parallel_edge": return `− edge ${u} → ${v} [${key}]`;
    case "set_parallel_edge_attr": return `~ edge (${u} → ${v} [${key}]).${attr} = ${formatValue(e.value)}`;
    case "remove_parallel_edge_attr": return `− edge (${u} → ${v} [${key}]).${attr}`;
    case "change_parallel_edge": {
      const changes = [...Object.entries(e.set).map(([name, value]) => `.${formatId(name)} = ${formatValue(value)}`), ...e.unset.map((name) => `− .${formatId(name)}`)];
      if (e.weight === undefined) return `~ edge ${u} → ${v} [${key}]: ${changes.join(", ")}`;
      return [`~ weight ${u} → ${v} [${key}] = ${e.weight}`, ...changes].join(", ");
    }
    default: return formatValue(e);
  }
}
