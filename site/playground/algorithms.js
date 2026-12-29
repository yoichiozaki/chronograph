// What the Playground knows about single algorithms: the arguments it proposes, and the marks it
// draws over the graph for a result, also of a query. No DOM access, so tests/wasm/playground.mjs
// runs every algorithm of the engine through it.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { edgeKey, fieldText, formatNumber, formatRational, formatValue, largestFirst } from "./values.js";

/** The algorithms listed first. */
export const FEATURED = [
  "pagerank", "betweenness_centrality", "closeness_centrality", "louvain_communities", "leiden_communities", "label_propagation",
  "core_number", "shortest_path", "k_shortest_paths", "minimum_spanning_forest", "maximum_flow", "minimum_cut", "multicommodity_flow",
  "articulation_points", "bridges", "greedy_color", "max_clique", "topological_sort", "traveling_salesman_problem", "kamada_kawai_layout",
  "spring_layout",
];

/** Marks drawn over the graph; `version` is the version they were computed on, and they are
 * drawn only while that version is viewed. Edges are named by edgeKey. */
export function emptyMarks(version = null) {
  return {
    version,
    nodes: new Set(),
    edges: new Set(),
    path: [],
    values: null, // node -> number
    groups: null, // lists of nodes
    links: new Map(), // pairs of nodes that need not have an edge -> text beside them; also edgeKeys
    edgeLabels: new Map(), // edge -> text beside its weight
    edgeGroups: new Map(), // marked edge -> number of the group whose colour it has
    parts: [], // the names of those groups
    arrows: new Set(), // directed edges that something flows along, also in an undirected graph
    label: "",
    layout: null, // positions to move the nodes to, as the layout algorithms return them
  };
}

/** Algorithms that refuse the same node as both ends. All others have an answer for it, such as the path
 * of one node. */
const TWO_NODES = new Set(["maximum_flow", "maximum_flow_value", "minimum_cut", "multicommodity_flow", "edge_connectivity", "node_connectivity", "minimum_edge_cut", "minimum_node_cut"]);

/** Whether the algorithm cannot take the selected nodes as its ends, because they are one node. */
export const needsAnother = (name, selected) => TWO_NODES.has(name) && selected.length > 1 && selected[0] === selected[1];

/** Whether the arguments of `template` name one node as both ends of such an algorithm, because the graph
 * has no other. */
export function lacksAnother(name, args) {
  const [a, b] = args.commodities?.[0] ?? [args.source ?? args.s, args.sink ?? args.t];
  return TWO_NODES.has(name) && a !== undefined && a === b;
}

/** Arguments for the algorithm `name` on a graph with the nodes `ids`: all that it needs, and with
 * `optional` also those that only name nodes to begin with, to go between or to look at. They hold the
 * `selected` nodes and no other: one node twice as both ends, and as many as there are where it takes
 * any number. For what is not selected the page proposes the first and the last node, which are one in
 * a graph that has no other. "a" and "b" only show where nodes would stand in an empty graph. */
export function template(name, { ids, selected = [], snapshot, optional = false }) {
  const a = selected[0] ?? ids[0] ?? "a";
  const other = ids.slice().reverse().find((id) => id !== a) ?? (ids.length ? a : "b");
  const b = selected.length < 2 || needsAnother(name, selected) ? other : selected[1];
  const nodes = selected.length ? [...new Set(selected)] : [a];
  const chosen = optional && selected.length > 0;
  switch (name) {
    case "shortest_path": case "shortest_path_length": case "all_shortest_paths": case "bidirectional_dijkstra": case "has_path":
    case "dijkstra_path": case "dijkstra_path_length": case "bellman_ford_path":
      return { source: a, target: b };
    case "k_shortest_paths": return { source: a, target: b, k: 3 };
    case "single_source_shortest_path_length": return { node: a };
    case "bfs": case "dfs": case "bfs_edges": return { source: a };
    case "descendants": case "ancestors": return { node: a };
    case "dominator_tree": return { root: a };
    case "bfs_layers": return { sources: nodes };
    case "maximum_flow": case "maximum_flow_value": case "minimum_cut": return { source: a, sink: b };
    case "multicommodity_flow": return { commodities: [[a, b]] };
    // One unit from the first node to the second; a node alone needs none.
    case "min_cost_flow": return { demand: Object.fromEntries(a === b ? [[a, 0]] : [[a, -1], [b, 1]]) };
    case "voronoi_cells": return { centers: chosen || selected.length > 1 ? nodes : [...new Set([a, b])] };
    case "steiner_tree": return { terminals: chosen || selected.length > 1 ? nodes : [...new Set([a, b, ids[Math.floor(ids.length / 2)] ?? a])] };
    case "common_neighbors": return { u: a, v: b };
    case "k_clique_communities": case "k_truss": return { k: 3 };
    case "modularity": return { communities: [ids] };
    case "random_walks": return { walk_length: 6, seed: 1, ...(chosen ? { start: nodes } : {}) };
    case "is_isomorphic": return { other: snapshot };
    case "earliest_arrival_times": return { source: a, start: 0 };
    case "earliest_arrival_path": return { source: a, target: b, start: 0 };
    case "shortest_temporal_distances": return { source: a };
    case "subgraph": return { nodes: selected.length ? nodes : [...new Set([a, b])] };
    case "ego_graph": return { n: a, radius: 1 };
    case "personalized_pagerank": return { personalization: Object.fromEntries(nodes.map((id) => [id, 1])) };
    case "number_of_spanning_trees": return { root: a };
    case "spring_layout": return { seed: 1 };
    case "leiden_communities": return { metric: "modularity" };
    case "edge_connectivity": case "node_connectivity": case "minimum_edge_cut": case "minimum_node_cut":
      return chosen ? { s: a, t: b } : {};
    case "jaccard_coefficient": case "adamic_adar_index": case "resource_allocation_index": case "preferential_attachment":
      return chosen ? { pairs: [[a, b]] } : {};
    case "dfs_preorder_nodes": case "find_cycle": case "eulerian_circuit": case "eulerian_path": case "greedy_tsp":
      return chosen ? { source: a } : {};
    case "cycle_basis": case "minimum_spanning_arborescence": return chosen ? { root: a } : {};
    case "eccentricity": return chosen ? { v: a } : {};
    case "dominating_set": return chosen ? { start_with: a } : {};
    case "maximal_independent_set": case "constraint": case "traveling_salesman_problem":
      return chosen ? { nodes } : {};
    default: return {};
  }
}

/** The graphs that these arguments name beside the one that the algorithm runs on, by their handles. */
export const graphsIn = (name, args) => (name === "is_isomorphic" && args?.other !== undefined ? [args.other] : []);

const isNodeList = (x, ids) => Array.isArray(x) && x.every((v) => typeof v === "string" && ids.has(v));
const isGroups = (x, ids) => Array.isArray(x) && x.length > 0 && x.every((g) => isNodeList(g, ids));
const isLayout = (x, ids) => Array.isArray(x) && x.length > 0 && x.every((p) => Array.isArray(p) && ids.has(p[0]) && Array.isArray(p[1]) && p[1].length === 2);
const isEdgeList = (x, ids) => Array.isArray(x) && x.length > 0 && x.every((p) => Array.isArray(p) && p.length >= 2 && ids.has(p[0]) && ids.has(p[1]));

/** The algorithms that give nodes a number. Their results cannot be told from others by the look of them:
 * the pairs of triadic_census, a kind of triad and how many there are, are the same in a graph with nodes
 * of these names. */
const NODE_NUMBERS = new Set([
  "pagerank", "personalized_pagerank", "degree_centrality", "in_degree_centrality", "out_degree_centrality", "closeness_centrality",
  "harmonic_centrality", "betweenness_centrality", "eigenvector_centrality", "katz_centrality", "hits", "laplacian_centrality",
  "triangles", "clustering", "square_clustering", "average_neighbor_degree", "core_number", "onion_layers", "greedy_color",
  "single_source_shortest_path_length", "eccentricity", "fiedler_vector", "constraint", "earliest_arrival_times", "shortest_temporal_distances",
]);

/** The `[node, number]` pairs of a result, for the canvas and for a table alike, or null if the algorithm
 * has given no numbers to nodes. Of the two numbers that hits gives to each it is the authority. */
export function nodeValues(name, result) {
  const pairs = result?.scores ?? result?.authorities ?? result;
  return NODE_NUMBERS.has(name) && Array.isArray(pairs) && pairs.length > 0 ? pairs : null;
}

/** What such a number is, where that is not said by the name of the algorithm. */
export const valueName = (name) => (name === "hits" ? "authority" : "value");

/** Results that name the nodes of a cycle once each. Tours and closed walks end with the node that
 * they begin with. */
const CYCLES = /^(simple_cycles|cycle_basis|minimum_cycle_basis)$/;
const EDGE_RESULTS = /^(find_cycle|eulerian_circuit|eulerian_path|bridges|max_weight_matching|min_weight_matching|maximal_matching|minimum_spanning_forest|minimum_spanning_edges|maximum_spanning_edges|minimum_spanning_arborescence|bfs_edges|k_truss|minimum_edge_cut|steiner_tree|truss_numbers|edge_betweenness_centrality)$/;

/** Scores of pairs that have no edge (or of those in the arguments), of which the page draws the best. */
const LINK_SCORES = /^(jaccard_coefficient|adamic_adar_index|resource_allocation_index|preferential_attachment)$/;
const MOST_LINKS = 10;

/** The edges between neighbours on the path, as edgeKey names them. */
export const pathEdges = (path, directed) => new Set(path.slice(1).map((v, i) => edgeKey(path[i], v, directed)));

function markEdges(marks, list, directed) {
  for (const e of list) {
    const key = edgeKey(e[0], e[1], directed);
    marks.edges.add(key);
    if (e.length > 2 && typeof e[2] !== "object") marks.edgeLabels.set(key, formatNumber(e[2]));
  }
}

/** Marks that something flows from `u` to `v`, and returns the key of the edge. */
function markFlow(marks, u, v, directed) {
  const key = edgeKey(u, v, directed);
  marks.edges.add(key);
  marks.arrows.add(edgeKey(u, v, true));
  return key;
}

/** The edges that every commodity uses, with the exact amounts: `flow 1 + 1/2` where two share an
 * edge (whichever way each goes; the capacity counts both), and one colour per commodity where it
 * is alone. */
function markCommodities(marks, name, result, args, directed) {
  const uses = new Map(); // edge -> [commodity, amount]
  result.flows.forEach((flow, k) => {
    for (const [u, v, amount] of flow) {
      if (amount.startsWith("0/")) continue;
      const key = markFlow(marks, u, v, directed);
      uses.set(key, [...(uses.get(key) ?? []), [k, amount]]);
    }
  });
  for (const [key, list] of uses) {
    marks.edgeLabels.set(key, `flow ${list.map(([, amount]) => formatRational(amount)).join(" + ")}`);
    if (list.every(([k]) => k === list[0][0])) marks.edgeGroups.set(key, list[0][0]);
  }
  marks.parts = result.routed.map((amount, k) => {
    const [source, sink, demand] = args.commodities[k];
    const of = demand === undefined || demand === null ? "" : ` of ${typeof demand === "string" ? formatRational(demand) : formatValue(demand)}`;
    return `${fieldText(source)} → ${fieldText(sink)}: ${formatRational(amount)}${of}`;
  });
  marks.label = result.value === null ? `${name}: ${result.status}` : `${name}: value ${formatRational(result.value)}`;
  return marks;
}

/** The marks for what a query has returned: the nodes and edges in the columns that hold them, alone or
 * in lists. In the rows themselves the ID of a node is a text like any other. */
export function visualizeRows({ kinds, rows }, { directed, version }) {
  const marks = emptyMarks(version);
  const mark = (value, kind) => {
    if (kind === "node" && typeof value === "string") marks.nodes.add(value);
    else if (kind === "relationship" && typeof value?.[0] === "string") marks.edges.add(edgeKey(value[0], value[1], directed));
    else if (kind && Array.isArray(value)) value.forEach((v) => mark(v, kind));
  };
  for (const row of rows) row.forEach((value, i) => mark(value, kinds[i]));
  marks.label = `query: ${rows.length} row(s)`;
  return marks;
}

/** The marks for `result`, which the algorithm `name` returned for `args` on a version with the
 * nodes `ids` (a Set). */
export function visualize(name, result, args, { ids, directed, version }) {
  const marks = emptyMarks(version);
  marks.label = name;
  if (name === "multicommodity_flow") return markCommodities(marks, name, result, args, directed);
  if (name === "dominator_tree") {
    // A pair is a node and its immediate dominator, which can be further up than the node before it.
    for (const [node, dominator] of result) marks.links.set(edgeKey(dominator, node, directed), "");
    marks.label = `${name}: from the immediate dominator of a node to the node`;
    return marks;
  }
  if (LINK_SCORES.test(name) && isEdgeList(result, ids)) {
    const best = [...result].sort((p, q) => largestFirst(p[2], q[2])).slice(0, MOST_LINKS);
    for (const [u, v, score] of best) marks.links.set(edgeKey(u, v, directed), formatNumber(score));
    if (best.length < result.length) marks.label = `${name}: the best ${best.length} of ${result.length} pairs`;
    return marks;
  }
  const values = nodeValues(name, result);
  if (values) {
    marks.values = new Map(values);
    if (name === "hits") marks.label = `${name} (${valueName(name)})`;
    return marks;
  }
  const asPath = /path|tsp|christofides|traveling|hamiltonian|walk|cycle|dijkstra/.test(name);
  let r = result;
  if (EDGE_RESULTS.test(name) && isEdgeList(r, ids)) {
    // A search against the arcs names them from their end to their start.
    if (name === "bfs_edges" && args.reverse) r = r.map(([u, v]) => [v, u]);
    markEdges(marks, r, directed);
    return marks;
  }
  if (r && typeof r === "object" && !Array.isArray(r)) {
    if (r.communities) r = r.communities;
    else if (r.cells) r = r.cells.map(([, members]) => members);
    else if (r.partition) r = r.partition;
    else if (r.flows) {
      for (const [u, v, f] of r.flows) if (f > 0) marks.edgeLabels.set(markFlow(marks, u, v, directed), `flow ${f}`);
      marks.label = r.cost === undefined ? `${name}: value ${r.value}` : `${name}: cost ${r.cost}`;
      return marks;
    } else if (r.path) r = r.path;
    else if (r.nodes) r = r.nodes;
  }
  if (isLayout(r, ids)) {
    marks.layout = r;
    marks.label = `${name} applied to the canvas`;
  } else if (asPath && isNodeList(r, ids)) {
    marks.path = r;
  } else if (asPath && Array.isArray(r) && r.length && Array.isArray(r[0]) && (isNodeList(r[0], ids) || isNodeList(r[0][1], ids))) {
    marks.path = isNodeList(r[0], ids) ? r[0] : r[0][1];
    // The edge back to the first node is part of a cycle, and all there is of a loop.
    if (CYCLES.test(name)) marks.path = [...marks.path, marks.path[0]];
    marks.label = `${name}: first of ${r.length} shown`;
  } else if (isGroups(r, ids)) {
    marks.groups = r;
  } else if (isNodeList(r, ids)) {
    r.forEach((id) => marks.nodes.add(id));
  } else if (isEdgeList(r, ids)) {
    markEdges(marks, r, directed);
  } else {
    marks.label = "";
  }
  return marks;
}
