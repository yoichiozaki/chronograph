// What the Playground knows about the kinds of live indexes: the nodes that they start from, what they are
// called, what they have found, and the marks that they draw over the graph. No DOM access, so
// tests/wasm/playground.mjs runs each of them on the engine.

import { emptyMarks, visualizeRows } from "./algorithms.js";
import { edgeKey, fieldText, truncate } from "./values.js";

const count = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** kind -> `nodes`: the fields that name nodes; `name` of what the index maintains, from the request that built
 * it; `found`: the outcome in the summary; `mark`: draws what `index_read` returns. */
const KINDS = {
  shortest_paths: {
    nodes: ["source"],
    name: ({ source }) => `shortest paths from ${fieldText(source)}`,
    found: ({ reachable }) => `${count(reachable, "node")} reachable`,
    mark(marks, { distances, tree }, { source, directed }) {
      marks.values = new Map(distances);
      for (const [child, parent] of tree) marks.edges.add(edgeKey(parent, child, directed));
      marks.label = `distance from ${fieldText(source)} (index)`;
    },
  },
  components: {
    name: () => "connected components",
    found: (info) => count(info.count, "component"),
    mark(marks, { components }) {
      marks.groups = components;
      marks.label = "components (index)";
    },
  },
  pagerank: {
    name: () => "PageRank",
    mark(marks, { scores }) {
      marks.values = new Map(scores);
      marks.label = "PageRank (index)";
    },
  },
  strong_components: {
    name: () => "strongly connected components",
    found: ({ component_count: n }) => count(n, "strongly connected component"),
    mark(marks, { components }) {
      marks.groups = components;
      marks.label = "strong components (index)";
    },
  },
  triangles: {
    name: () => "triangles",
    found: ({ triangle_count: n }) => count(n, "triangle"),
    mark(marks, { triangles }) {
      marks.values = new Map(triangles);
      marks.label = "triangles (index)";
    },
  },
  core_numbers: {
    name: () => "core numbers",
    found: ({ degeneracy }) => `degeneracy ${degeneracy}`,
    mark(marks, { core_numbers: numbers }) {
      marks.values = new Map(numbers);
      marks.label = "core number (index)";
    },
  },
  max_flow: {
    nodes: ["source", "sink"],
    name: ({ source, sink }) => `maximum flow from ${fieldText(source)} to ${fieldText(sink)}`,
    found: ({ value }) => `flow ${value}`,
    /** The cut that limits the flow is drawn, and beside each edge what it carries. */
    mark(marks, { value, source_side: side, cut_edges: cut, flow }, { source, sink, directed }) {
      marks.nodes = new Set(side);
      for (const [u, v] of cut) marks.edges.add(edgeKey(u, v, directed));
      for (const [u, v, amount] of flow) {
        marks.edgeLabels.set(edgeKey(u, v, directed), `flow ${amount}`);
        marks.arrows.add(edgeKey(u, v, true));
      }
      marks.label = `minimum cut for flow ${value} from ${fieldText(source)} to ${fieldText(sink)}, with the source's side (index)`;
    },
  },
  spanning_forest: {
    name: () => "minimum spanning forest",
    found: ({ edge_count: n, total_weight: weight }) => `${count(n, "edge")}, total weight ${weight}`,
    mark(marks, { edges }, { directed }) {
      for (const [u, v] of edges) marks.edges.add(edgeKey(u, v, directed));
      marks.label = "minimum spanning forest (index)";
    },
  },
  dominators: {
    nodes: ["root"],
    name: ({ root }) => `dominators from ${fieldText(root)}`,
    found: ({ reachable_count: n }) => `${count(n, "node")} reachable`,
    mark(marks, { tree }, { directed }) {
      // A dominator can be further up than the node before, so there need not be an edge.
      for (const [node, dominator] of tree) marks.links.set(edgeKey(dominator, node, directed), "");
      marks.label = "from the immediate dominator of a node to the node (index)";
    },
  },
  standing_query: {
    name: ({ query }) => `query ${truncate(query.trim().replace(/\s+/g, " "), 80)}`,
    found: ({ row_count: n, maintained }) => count(n, "row") + (maintained ? "" : "; this query is not maintained: each version evaluates it from scratch"),
    /** `kinds` are those of the columns: a text is not a node for being the name of one. */
    mark(marks, { rows }, { kinds, directed, version }) {
      Object.assign(marks, visualizeRows({ kinds, rows }, { directed, version }), { label: `query: ${count(rows.length, "row")} (index)` });
    },
  },
};

/** What an index maintains, in words. */
export const indexName = (index) => KINDS[index.kind].name(index);

/** What it has found at its version, in words, or undefined. */
export const indexFound = (info) => KINDS[info.kind].found?.(info);

/** The fields of this kind that name nodes. */
export const indexNodes = (kind) => KINDS[kind].nodes ?? [];

/** The marks for `data`, which `index_read` returned for an index at `index.version`. */
export function markIndex(data, index, directed) {
  const marks = emptyMarks(index.version);
  KINDS[index.kind].mark(marks, data, { ...index, directed });
  return marks;
}

/** The nodes that an index is about: those that the user has `typed` (undefined for an empty field, which names
 * no node), and for the others the selected ones, or else the first and the last node. Two of them are different
 * if the graph has another. */
export function chooseNodes(kind, typed, { ids, selected }) {
  const chosen = { ...typed };
  const others = [ids, [...ids].reverse()];
  indexNodes(kind).forEach((name, i) => {
    if (chosen[name] !== undefined) return;
    const candidates = [selected[i], ...others[i]].filter((id) => id !== undefined);
    const taken = new Set(Object.values(chosen));
    chosen[name] = candidates.find((id) => !taken.has(id)) ?? candidates[0] ?? "";
  });
  return chosen;
}
