# WebAssembly and JavaScript

Chronograph runs in browsers and JavaScript runtimes as a WebAssembly module built from the
`chronograph-wasm` crate: the same core library, compiled for `wasm32-unknown-unknown`, behind a
JSON request/response protocol. The module has no dependencies and imports nothing from its host,
so it runs in any WebAssembly engine with no access to the network, files or clock. The
[Playground](https://yoichiozaki.github.io/chronograph/playground/) is a complete application
built on it, and so are the [Ontology Studio](ontology-studio.md), which integrates two
ontologies with the RDF, ontology, SHACL, SPARQL and standing-query operations, and
[Constellation](constellation.md), which commits tens of thousands of versions per second. What other
libraries for browsers have, and what they lack: [compared with them](alternatives.md#in-a-browser).

```js
import { load } from "./chronograph.js";

const cg = await load(new URL("./chronograph.wasm", import.meta.url));
const v1 = cg.create({
  directed: true,
  message: "v1",
  edits: [
    { op: "add_node", id: "Tokyo" },
    { op: "add_node", id: "Osaka" },
    { op: "add_edge", u: "Tokyo", v: "Osaka", weight: 3 },
  ],
});
const v2 = cg.commit(v1.snapshot, [{ op: "set_weight", u: "Tokyo", v: "Osaka", weight: 2 }], "faster");
cg.diff(v1.snapshot, v2.snapshot).weight_changes; // [["Tokyo", "Osaka", 3, 2]]
cg.run(v2.snapshot, "shortest_path_length", { source: "Tokyo", target: "Osaka" }); // 2
cg.query(v2.snapshot, "MATCH (a)-[r]->(b) RETURN id(a), weight(r)").rows; // [["Tokyo", 2]]
const v3 = cg.execute(v2.snapshot, "MATCH (o) WHERE id(o) = 'Osaka' CREATE (o)-[:FERRY {weight: 4}]->(k {name: 'Kobe'}) RETURN id(k)");
v3.rows; // [["2"]]; v3.snapshot is the new version, v3.counters what changed
```

## Building and loading

```bash
rustup target add wasm32-unknown-unknown
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p chronograph-wasm
# -> target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm
node tests/wasm/smoke.mjs   # checks the module through the JavaScript wrapper, then the logic of the pages that use it
```

The `wasm` profile is the release profile with symbols stripped, optimized as a whole (one codegen unit, fat LTO). The wrapper, [`site/playground/chronograph.js`](../site/playground/chronograph.js),
is a dependency-free ES module (MIT OR Apache-2.0): `load(source)` accepts a URL, a `Response`, bytes
or a compiled `WebAssembly.Module` and returns a `Chronograph` object whose `call(op, fields)` sends
one request. `fields` is a plain object or a `Map` with string keys (of any realm, so also one that a
frame or a Node.js context made), without `op`; anything else (`null`, an array, a number, …) is a
`TypeError`, and the engine never sees the request.
Shorthands: `version()`, `create({...})` (the options
are sent as they are, so a misspelled one is a `RequestError` like in `call`), `commit(parent,
edits, message, timestamp)`, `merge(ours, theirs, message, timestamp, options)` and `mergeChanges(ours,
theirs, options)` (`options` are more fields, such as `{ implied_nodes: true }`, in a plain object or a
`Map` like those of `call`; one that is an argument already, such as `message`, is a `TypeError`),
`diff(old, new)`, `content(snapshot)`, `history(snapshot)`, `query(snapshot, text, params, max_rows)`,
`explain(snapshot, text, params, run, max_rows)`,
`queryHistory(snapshot, text, params, since, max_rows)`, `execute(parent, text, params, message, timestamp, max_rows)`,
`run(snapshot, algorithm, args)` and `release(snapshots, indexes, programs)`.

The following shorthands also work in a worker that calls `load`. Use handles from that same instance.
As for `merge`, `options` is optional and holds the remaining [request fields](#operations)
in a plain object or a `Map`. Results are the same as for `call`.

| Method | Result |
|---|---|
| `rdfParse(data, format, options)` | Root snapshot of the RDF document |
| `rdfSerialize(snapshot, format, options)` | `{data}` in the requested format (default: Turtle) |
| `jsonldExpand(data, options)` | `{data}`: expanded JSON-LD text |
| `jsonldCompact(data, context, options)` | `{data}`: compact JSON-LD text |
| `sparqlQuery(snapshot, query, params, options)` | Query results or a graph, according to the query and options |
| `sparqlExplain(snapshot, query, params, run, options)` | How the query is evaluated, with the numbers of a run for `run` (default: false) |
| `sparqlReadResults(data, format)` | A `SELECT` or `ASK` result that another program has written, as `sparqlQuery` gives one |
| `sparqlUpdate(parent, update, params, options)` | Child snapshot with `operations`, `deleted` and `inserted` |
| `sparqlQueryHistory(snapshot, query, params, since, options)` | Solution spans from `since` (default: the beginning) |
| `shaclValidate(snapshot, options)` | `{conforms, results, missing_imports}` for a snapshot and `options.shapes` or `options.shapes_data`, with `options.shapes_imports` for what these import; pass `undefined` for `snapshot` with `options.reasoner` |
| `shaclHistory(snapshot, options)` | `spans` of the validation results along the history of a snapshot, with the shapes as for `shaclValidate` |
| `shaclReport(index, options)` | Snapshot of the report graph of a `shacl` index, with `sh:detail` for `{ details: true }` |
| `datalog(snapshot, program, options)` | `{relations}` with the facts of each relation |
| `datalogExplain(snapshot, program, run, options)` | How the program is evaluated, with the numbers of a run for `run` (default: false) |
| `datalogHistory(snapshot, program, relation, pattern, since, options)` | Spans of the facts of a relation that fit `pattern` (a value or `null` for each column; default: all) from `since` (default: the beginning) |
| `ontologyHistory(snapshot, subject, predicate, object, since, options)` | Spans of the triples that hold or follow; omit a subject, predicate or object for all node IDs there |
| `linearProgram(objective, constraints, options)` | Status and exact solution of the program (default: no constraints) |

`exchange(text)` takes a whole request as JSON text and returns the response as JSON text, an error too, for a worker
that passes both on between its engine and the page. The pages of this site do so. A string with an unpaired
surrogate, which UTF-8 cannot hold, gets a `RequestError`.

`memoryBytes` is the size of the module's memory.
In Node.js:
`load(await readFile("chronograph_wasm.wasm"))`.

SPARQL `params` defaults to `{}`. For example, `cg.sparqlUpdate(parent, update, {}, { message: "import" })`
records a message without binding any variables.

The raw ABI, for hosts without the wrapper: the module exports `memory` and three functions.
`cg_input(len)` reserves `len` bytes and returns their address; the host writes a UTF-8 request
there; `cg_call(len)` handles it and returns the response length; `cg_output()` returns the
response address. Re-read `memory.buffer` after every call, because handling a request may grow
the memory.

Licenses: the module and the wrapper are part of Chronograph (MIT OR Apache-2.0). The module has
no dependencies of its own but statically links the Rust standard library of
`wasm32-unknown-unknown` (core, alloc, std, panic_abort and compiler_builtins with its libm math
code) and the two crates that library uses there, dlmalloc and hashbrown. The site build
(`scripts/build_site.py`) puts `LICENSE-MIT`, `LICENSE-APACHE` and the module's own
`THIRD-PARTY-NOTICES.txt` with these components' notices next to `chronograph.wasm` and
`chronograph.js` in the Playground
([notices](https://yoichiozaki.github.io/chronograph/playground/THIRD-PARTY-NOTICES.txt)); keep the
three files with the pair when you redistribute it. The build stops when the module names a
crates.io crate whose notice it does not have.

## Protocol

A request is a JSON object with an `op` field; the response is `{"ok": result}` or
`{"error": {"name", "kind", "message", ...details}}`. The wrapper returns `result` or throws a
`ChronographError` with `name`, `kind` and `details`. Requests are checked strictly: unknown
fields, unknown operations and mistyped values are errors (`RequestError`), never ignored, and a
rejected request changes nothing. That includes what one cannot see: the node IDs that it was
the first to use and the version numbers that it got to are taken back, so a later request does
the same work (`mode`, `stats`) and returns the same versions as if the rejected one had never been
sent, whether it failed at an unknown field, at the last of many edits or in the middle of
`advance`.

**Handles.** Snapshots, incremental indexes and linear programs live in the module and are addressed
by integer handles (numbers, or `$int` tags like any integer). Handles are never reused, so a released
or unknown handle is a `HandleError`. Release handles you no longer need with `release`, which checks
its whole request first: every entry must be a live handle of the listed kind (`snapshots`,
`indexes` or `programs`), listed once, or nothing is released; `handles` reports how many are alive.

**Values.** Requests and responses are standard JSON with three tagged forms, each an object with
exactly one key, that keep values exact where JSON or JavaScript cannot:

| Form | Meaning |
|---|---|
| `{"$int": "<decimal>"}` | an integer outside ±(2^53 − 1) (JavaScript's safe range), for example a `u64` weight or a distance; accepted on input for any integer |
| `{"$float": "NaN" \| "inf" \| "-inf" \| "0x<16 hex digits>"}` | a non-finite float; the hex form carries exact IEEE 754 bits (output: NaNs with a nonstandard payload, and integral floats in change sets, conflicts, Datalog facts and standing queries; input: any float) |
| `{"$map": {...}}` | an object whose only key is itself one of the three tag names: an attribute map at any depth, the `attrs` of an edit, query `params`, a map keyed by node IDs (`personalization`, `node_labels`), an `args` object or a context of JSON-LD; the wrapper escapes every such object |

The forms mean the same everywhere. Where an object belongs, `{"$int": "3"}` and `{"$float": "inf"}`
are numbers, and refused like `3`, not objects with a key `$int` or `$float`.

The wrapper converts `$int` to `BigInt` and `$float` to numbers (integral ones to `Float64`, see
change sets below), and encodes `BigInt`, non-finite numbers and `-0` the same way. A NaN other
than the ordinary one has a sign and a payload that a JavaScript number does not keep: it comes as
a `Float64` whose `bits` property holds its 64 bits (`"0x7ff8000000000042"`) and is sent back with
them; `Float64.fromBits(bits)` makes one. Objects are plain objects (`{...}` or
`Object.create(null)`, of which the own enumerable properties are sent, as by `JSON.stringify`),
`Map`s with string keys and arrays; the wrapper refuses everything else (a `Set`, a `Date`, a typed
array, an instance of a class, an object that inherits from another one) with a `TypeError` instead
of sending it without its content. JavaScript has
one number type, so integral numbers are sent as integers: wrap a value with `float(x)` to store
an attribute as the float `x.0`. An integral number outside the safe range is sent as `$int` with
the exact integer it holds (never its shortest decimal form, which names a different integer);
such numbers are often already rounded (`Number("9007199254740993")` is 2^53), so pass exact
integers as `BigInt`. Float fields accept integers of any size and convert them to the nearest
float; distance bounds (`cutoff`, `radius`) accept every unsigned 128-bit integer, like the
distances they bound.
Integer literals stay integers and literals with a fraction or exponent are floats, so `3.0` is
not a valid weight. Attribute values follow [the core rules](semantics.md#attributes): `null`
only inside lists and maps, nesting at most 32 levels; integers are signed 64-bit.

**Results.** Node maps (centralities, distances, layouts) are arrays of `[id, value]` pairs in
the library's ID order, which `new Map(result)` turns into a JavaScript `Map`; edge maps are
arrays of `[u, v, value]`; tuples are arrays; node IDs are strings. Where Python returns a tuple of
different things, or an object, the parts have names:

| Algorithm | Result |
|---|---|
| `maximum_flow` | `{value, flows}` |
| `minimum_cut`, `stoer_wagner` | `{value, partition}`, the partition as two arrays of nodes |
| `multicommodity_flow` | see below |
| `min_cost_flow` | `{cost, flows}` |
| `bidirectional_dijkstra` | `{length, path}`, or `null` if there is no path |
| `pagerank` | `{scores, iterations, converged}` |
| `hits` | `{hubs, authorities}` |
| `label_propagation` | `{labels, communities, iterations, converged}` |
| `voronoi_cells` | `{cells, unreachable}` |
| `densest_subgraph` | `{density, nodes}` |

**Kinds of columns.** In the rows of `query` and `execute` a node is its ID and a relationship
`[u, v]`, a string and a list like any other. `kinds` has an entry for each column: `"node"` or
`"relationship"` if the statement makes sure that the column holds nothing else, alone or in lists,
apart from `null`, and otherwise `null`. It makes sure of the variables of patterns, of `id`,
`startNode` and `endNode`, of what lists, indexes, `CASE`, `coalesce`, `collect`, `min` and `max` make
of these (the elements of the ID of a relationship are nodes), and of what `WITH` and `UNWIND` hand on,
but not of a property, a literal or a parameter in which the ID of a node is written.

**Exact rationals.** The [exact linear programs](linear-programming.md) (`linear_program`) and
`multicommodity_flow` return rationals as strings `"p/q"` in lowest terms, always with the
denominator (`"5/1"`), so that no digit is lost: `const [p, q] = s.split("/").map(BigInt)`.
Their inputs accept the same strings, `"p"`, integers (`$int` tags of any size) and finite floats,
as numbers or `$float` tags (their exact binary value, as in Python: `0.1` is
`3602879701896397/36028797018963968`, and `-0` is `0`). A
`linear_program` constraint is `[coefficients, relation, rhs]` with a dense coefficient array or
a sparse object `{"index": value}` and a relation `"<="`, `"=="` or `">="`; `bounds` is one
`[lower, upper]` pair for every variable or one pair per variable (`null` for no bound; default
`[0, null]`), or `{index: [lower, upper]}` for some of them. With [names](linear-programming.md#names),
`objective` is `{name: cost}` and `constraints` is `{name: [coefficients, relation, rhs]}`; the names
then serve as keys wherever an index does, and the answer has `by_name`: `{x, duals, reduced_costs,
ray}`, each `{name: "p/q"}`. A name that looks like an index, such as `"7"`, is refused, because the key
of an object could mean either. An unknown name is a `RequestError`. `rhs_ranges` and `cost_ranges` list
constraints and variables, by index or name; the answer has
[how far each number can move](linear-programming.md#how-far-a-price-holds) under the same key,
`[lower, upper]` each with `null` for no end, or `null` for all if there is no optimal solution. The
`basis` of a result, `{variables, constraints}` with
[one letter](linear-programming.md#scenarios) for each, is where a later request with that `basis`
starts, for a program that has changed. `max_pivots`, here and for `multicommodity_flow`, is the
[budget of pivots](linear-programming.md#a-budget-of-pivots), beyond which the request ends with a
`ConvergenceError`. `integers` lists the variables that have to be
[integers](linear-programming.md#integer-programs), by index or name (in `lp_update`:
`{index: true or false}`); `max_nodes` limits the search, and the `ConvergenceError` of an integer
program has `best_objective`, `best_x` and `bound`. (That of `louvain_communities` and
`leiden_communities` beyond their `max_moves` has `best_communities`.) The answer has the `tree` that proves it (`null`
without integers), a list of `{kind: "branch", variable, at, children}`, `{kind: "bound", bound, duals}`
and `{kind: "infeasible", duals}` with `duals` as `{index: "p/q"}`. A `multicommodity_flow` result is `{objective, status, value, routed, flows,
lengths, potentials, bound, stats}`, with `flows` one `[u, v, flow]` list per commodity and
`lengths` the certificate's `[u, v, length]` entries. The argument `start` takes such a result, from which
the [search starts](linear-programming.md#a-flow-from-an-earlier-result); only its `flows`
are used, but the other fields, which may be left out, must be of such a result.

**Errors.** `name` is the error class of the [Python bindings](python-api.md#errors)
(`NodeNotFoundError`, `MergeConflictError`, `QuerySyntaxError`, `GraphKindError`, …) plus
`RequestError` (malformed request) and `HandleError` (unknown handle); `kind` is `InvalidValue`,
`NotFound`, `Overflow` or `Io`. Details carry the structured fields: `node`, `edge`, `key`,
`cycle`, `iterations`, `conflicts` (each with `kind` = `edge`, `node_in_use`, `missing_endpoint`,
`attribute`, `missing_attribute_target` or `attributes_in_use`, the values involved and a
`message`), `version`, for a `TimeOrderError` the `timestamp` and the `parent_time`, the failing
edit's `index` (in `advance` with the entry's `commit`), for query syntax errors the `position` (in
`query`, or `update` for `sparql_update`) as a UTF-16 offset (a JavaScript string index), and
for `RdfSyntaxError` the `line`, the `column` (UTF-16 code units, 1-based) and the `offset`
(UTF-16 code units from the start of `data`). For a mistake in `expand_context` they
are the place in `data` that needs it (the start of `data`, or where a scoped context is applied), and
the message has the line and the column in `expand_context` (in characters).

## Operations

For a list of `resolve` decisions, copy each conflict and add `take: "ours"` or `take: "theirs"`.
Only `edge` and `attribute` also accept `value` instead of `take`. Each decision needs `kind` and
the target fields of that conflict: `edge` (two node IDs) for `edge`, `node` for `node_in_use`,
both for `missing_endpoint`, and either `node` or `edge` for attribute conflicts. Include `key`
for `attribute` and `missing_attribute_target`. Descriptive fields such as `message`, `edges` for
`node_in_use` and `keys` for `attributes_in_use` may be left out.

Snapshot results are summaries: `{snapshot, version, parent, depth, message, timestamp, directed,
multigraph, nodes, edges, digest}` (`digest` is the hex content digest). The digest of a new
snapshot costs one pass over all its nodes, edges and attributes (then it is cached), so every
operation that returns a snapshot also takes `"digest": false`, which skips it (`digest` is
`null`; `info` computes it when needed), for example
`cg.call("commit", { parent, edits, digest: false })` before moving an index along a large
graph. A commit without edits (or an `execute` that changes nothing) reports its parent's
digest, as the content is the same.

For `query`, `query_explain`, `execute`, `query_history` and `standing_query` indexes, `max_rows` (an unsigned
64-bit integer, omitted for no limit) bounds the rows of each step, including intermediate
results. Exceeding it raises `LimitExceededError`. A `LIMIT` that stops the search early
counts only the matches needed. [Standing queries and histories](standing-queries.md#row-limits) are
maintained while no step has more complete rows than that, and evaluate the other versions from
scratch. For example:

```js
cg.query(v2.snapshot, "MATCH (n) RETURN n LIMIT 1", {}, 1);
```

| `op` | Fields | Result |
|---|---|---|
| `version` | | `{version, snapshot_format, algorithms, generators}` |
| `create` | `directed` (true), `multigraph` (false), `edits` ([]), `message` (""), `timestamp` | root snapshot of a new lineage |
| `commit` | `parent`, `edits`, `message`, `timestamp` | child snapshot of `parent` |
| `advance` | `parent`, `commits`: `[{edits, message, timestamp}, ...]`, `indexes` ([]), `watch` ([]) | the entries committed in turn on `parent`, a version each, and `indexes` moved through all of them ([below](#streams-of-commits)) |
| `without_history` | `snapshot` | the same content as the root of a new history, in constant time ([semantics](semantics.md#endless-histories-without_history)): bounds the memory of an endless stream |
| `apply_diff` | `snapshot`, `diff`, `message`, `timestamp`, `implied_nodes` (false), `resolve` | `diff` applied with the three-way rule. Here and below, `implied_nodes` says whether [nodes are implied by their edges](semantics.md#nodes-implied-by-their-edges), always `true` for [RDF](rdf.md#merging-versions), and `resolve` [settles conflicts](semantics.md#settling-conflicts): `"ours"`, `"theirs"`, or a list with the `conflicts` of the error, each with `take` (`"ours"` or `"theirs"`) or `value` (a weight or an attribute, `null` to remove it) |
| `merge` | `ours`, `theirs`, `message` (""), `timestamp`, `implied_nodes` (false), `resolve` | three-way merge commit |
| `rebase` | `snapshot`, `onto`, `implied_nodes` (false), `resolve`, `times` ("keep" or "move": a commit older than its new parent [gets the time of the parent](python-api.md#time-travel-timestamps-ancestor-and-as_of)) | `snapshot`'s commits that `onto` does not contain, replayed onto `onto` |
| `amend` | `snapshot`, `version`, `diff`, `message` ("amend"), `implied_nodes` (false), `resolve` | history corrected at `version` |
| `revert` | `snapshot`, `version`, `message` ("revert"), `implied_nodes` (false), `resolve` | commit undoing `version`, a commit of the snapshot's history or one that a merge brought in (`LineageError` otherwise) |
| `ancestor` | `snapshot`, `version` | that version of the history |
| `parent` | `snapshot` | the parent version, or `null` |
| `as_of` | `snapshot`, `timestamp` | newest version at or before `timestamp`, or `null` |
| `info` | `snapshot` | the summary without `snapshot` |
| `content` | `snapshot`, `typed` (false) | `{directed, multigraph, nodes: [{id, attrs}], edges: [{u, v, weight, attrs}], parallel}` (`parallel` for multigraphs: `[{u, v, key, weight, attrs}]`); with `typed`, integral floats as in [change sets](#operations) |
| `history` | `snapshot` | `[{version, timestamp, message}]`, root first |
| `node_history` | `snapshot`, `id` | `[{version, before, after}]` presence changes |
| `edge_history` | `snapshot`, `u`, `v` | `[{version, before, after}]` weights (`null` = absent) |
| `node_attr_history` | `snapshot`, `id`, `key`, `typed` (false) | `[{version, before, after}]` values of one attribute (`null` = absent) |
| `edge_attr_history` | `snapshot`, `u`, `v`, `key`, `typed` (false) | the same for an edge |
| `parallel_edge_history` | `snapshot`, `u`, `v`, `key`, `typed` (false) | `[{version, before, after}]` `{weight, attrs}` of one parallel edge of a multigraph (`null` = absent) |
| `diff`, `diff_by_content` | `old`, `new` | change set (below) |
| `merge_changes` | `ours`, `theirs`, `implied_nodes` (false), `resolve` | what `merge`, with the same options, changes in `ours`, or cannot decide ([semantics](semantics.md#changes-and-merges)), as a change set (below) |
| `merge_bases` | `a`, `b` | the IDs of the versions that a merge of the two starts from, newest first: one, unless branches have merged each other |
| `common_ancestor` | `a`, `b` | version ID, from the parents alone |
| `is_ancestor` | `a`, `b` | whether `a` is an ancestor of (or equal to) `b` |
| `query` | `snapshot`, `query`, `params` ({}), `max_rows`, `typed` (false) | `{columns, kinds, rows}` ([query language](query.md); [kinds of columns](#protocol)) |
| `query_explain` | `snapshot`, `query`, `params` ({}), `run` (false), `max_rows` | `{steps, maintained, reason, rebuilds, text}`: [how the query is answered](slow-queries.md). Each step is `{kind, part, binds, access, lookup, estimate, rows, tried, steps}`; `rows` and `tried` are `null` without `run`. A statement for `execute` has a plan too, but `run` is an error for it |
| `query_history` | `snapshot`, `query`, `params` ({}), `since` (a version of the history), `max_rows`, `typed` (false) | `{columns, spans: [{row, since, until, since_time, until_time}], stats}`: every row that the query has had along the history, with the versions in which it came and went ([details](standing-queries.md#what-a-query-has-returned-query_history)) |
| `sparql_query_history` | `snapshot`, `query`, `params`, `base`, `now`, `seed`, `max_solutions` as for `sparql_query`, `since` | the same for the solutions of a SPARQL `SELECT` or `ASK`, with node IDs in the rows ([details](sparql.md#what-a-query-has-returned-query_history)) |
| `datalog_history` | `snapshot`, `program`, `relation`, `pattern` (as for `index_read`: `null` for any value), `since`, `policy` ("dynamic"), `max_facts`, `max_work` | as for `query_history`, with a fact of the relation as `row` and columns `"0"`, `"1"`, … |
| `ontology_history` | `snapshot`, `subject`, `predicate`, `object` (omit any to match all node IDs there), `since`, `profile`, `graph`, `policy` ("dynamic"), `max_facts`, `max_work`, `rules` | as for `query_history`, with an entailed triple `[subject, predicate, object]` as `row`, including asserted triples |
| `shacl_history` | `snapshot` and `graph`, or `reasoner` (an index); `shapes` or `shapes_data`, `shapes_format`, `shapes_base`, `shapes_graph`, `shapes_imports`, `since`, `policy` ("dynamic"), `max_solutions` | as for `query_history`, with one column `"result"` and a validation result object as `row`, and `missing_imports`; validates the asserted data, or what the reasoner entails in each version, against fixed shapes |
| `execute` | `parent`, `query`, `params` ({}), `max_rows`, `edits` ([]), `message` (""), `timestamp`, `typed` (false) | child snapshot of `parent` with the `edits` and then the statement applied ([changing a workspace](query.md#changing-a-workspace)): the summary plus `columns`, `kinds`, `rows` and `counters` (`{nodes_created, nodes_deleted, edges_created, edges_deleted, properties_set, labels_added, labels_removed}`); nothing is registered when it fails |
| `run` | `snapshot`, `algorithm`, `args` ({}) | the algorithm's result; operators return a snapshot |
| `linear_program` | `objective`, `constraints` ([]), `bounds`, `maximize` (false), `float_guidance` (true), `basis`, `max_pivots`, `integers` ([]), `max_nodes`, `rhs_ranges`, `cost_ranges` | an exact linear program's `{status, objective, x, duals, reduced_costs, ray, basis, stats, tree}`, with `by_name` if it has names and the ranges asked for ([above](#protocol)) |
| `lp_create` | `objective`, `constraints` ([]), `bounds`, `maximize` (false), `integers` ([]) | `{program, variable_count, constraint_count}`: a program under the handle `program`, to change and solve again ([scenarios](linear-programming.md#scenarios)), and its size |
| `lp_update` | `program`; by index or name `costs` (`{index: cost}`), `bounds` (`{index: [lower, upper]}`), `rhs` (`{index: value}`); `add_variables` (`[[cost, lower, upper], ...]` or `{name: [cost, lower, upper]}`), `integers` (`{index: true or false}`, new variables too), `add_constraints` | the same, after all of the changes, or none if one is refused |
| `lp_solve` | `program`, `basis`, `float_guidance` (true), `max_pivots`, `max_nodes`, `rhs_ranges`, `cost_ranges` | as `linear_program` |
| `generate` | `generator`, `args` ({}) | snapshot of a generated graph |
| `to_bytes` | `snapshot` | `{data}`: the [snapshot format](format.md), base64 |
| `from_bytes` | `data` | snapshot read from base64 bytes |
| `rdf_parse` | `data` (an [RDF](rdf.md) document as text), `format` (`ntriples`, `nquads`, `turtle`, `trig`, `rdfxml`, `jsonld`), `base`, `message` (""), `timestamp`, `max_work` | root snapshot of a new lineage (a directed multigraph) |
| `rdf_parse_dataset` | `data`, `format`, `base` | `{quads: [[subject, predicate, object, graph], ...]}`: sorted distinct quads as node IDs without a snapshot; `null` for the default graph |
| `rdf_commit` | `parent`, `data`, `format`, `base`, `message` (""), `timestamp`, `max_work` | child of `parent` holding the document; its diff from `parent` is the triple-level change |
| `rdf_append` | as for `rdf_commit` | child of `parent` with the document [added](rdf.md#the-mapping): the RDF merge, in which the document's blank nodes are new ones |
| `rdf_serialize` | `snapshot`, `format` ("turtle"), `prefixes` ({prefix: namespace}), `graph` | `{data}`: the document |
| `rdf_canonicalize` | `snapshot`, or `data`, `format` and `base`; `graph`, `hash` ("sha256" or "sha384"), `max_work` | `{data, work}`: RDFC-1.0 canonical N-Quads and the work it took |
| `jsonld_expand` | `data`, `base`, `contexts`, `expand_context` | `{data}`: expanded JSON-LD text without RDF conversion |
| `jsonld_compact` | as for `jsonld_expand`, plus `context` (required), `compact_arrays` and `compact_to_relative` (both true) | `{data}`: compact JSON-LD text without RDF conversion |
| `sparql_explain` | `snapshot`, `query`, `params`, `base`, `now`, `seed`, `max_solutions` as for `sparql_query`, `run` (false) | the same as for `query_explain`, for a SPARQL query |
| `sparql_query` | `snapshot`, `query` ([SPARQL](sparql.md) 1.1 with the triple terms of 1.2), `params` ({variable: node ID}), `base`, `now`, `seed` (0), `max_solutions`, `format` ("json", "csv", "tsv" or "xml"); `output` ("triples" or "snapshot") and `message` ("") for `CONSTRUCT` and `DESCRIBE` | `SELECT` and `ASK`: the SPARQL 1.1 Query Results JSON Format (`{head, results}`, `{head, boolean}`), or `{text}` with the document in another [results format](sparql.md#results-formats) (`InvalidValueError` for CSV or TSV of an `ASK`, and for any of them of a graph); `CONSTRUCT` and `DESCRIBE`: `{triples: [[s, p, o]]}` (node IDs), or with `output: "snapshot"` the root snapshot of a new lineage holding them |
| `sparql_read_results` | `data` (a document as text), `format` ("json", "xml" or "tsv") | the `SELECT` or `ASK` result that [another program](sparql.md#reading-results) has written, as `sparql_query` gives one; `RdfSyntaxError` for malformed data |
| `sparql_update` | `parent`, `update` (a [SPARQL 1.1 Update](sparql.md#updates) request), `params` ({variable: node ID}, for every operation), `base`, `now`, `seed` (0), `max_solutions`, `message` (""), `timestamp` | child snapshot of `parent` with the request applied: the summary plus `operations`, `deleted` and `inserted` (quads); nothing is registered when it fails |
| `index` | `snapshot`, `kind`, and per kind: `source`, `direction` ("forward"), `policy` ("conservative") for `shortest_paths`; `weak` (false), `policy` for `components`; `damping` (0.85), `tolerance` (1e-6) for `pagerank`; `policy` for `strong_components`, `triangles`, `core_numbers` and `spanning_forest`, with `source` and `sink` for `max_flow` and with `root` for `dominators` ([below](#indexes-of-the-structure)); `program`, `policy`, `max_facts`, `max_work` for `datalog` ([Datalog](datalog.md#webassembly)); `shapes` (a snapshot) or `shapes_data`, `shapes_format` ("turtle"), `shapes_base`, `shapes_contexts`, `shapes_expand_context` and `shapes_rdf_direction`, `shapes_graph`, `shapes_imports`, `policy`, `graph`, `max_solutions` for `shacl`, which takes `reasoner` (an index) instead of `snapshot` and `graph` to validate its entailments ([SHACL](shacl.md#webassembly)); `profile` ("owl-rl" or "rdfs"), `graph`, `policy`, `max_facts`, `max_work`, `rules` for `reasoner` ([ontologies](ontology.md#webassembly)) | index summary `{index, kind, version, mode, stats, ...}` |
| `index_at` | `index`, `snapshot` (or `reasoner`, the moved index, for a `shacl` index that validates its entailments) | the index moved to a descendant version (`mode` = `incremental` or `rebuild`, with work counters) |
| `index_read` | `index`, `node` (optional), `other` (optional, for [some kinds](#indexes-of-the-structure)); `relation` and `fact`, or `pattern` and `count` (all three optional) for `datalog`; `query` ("triples") and its arguments for `reasoner` | distances and tree, or one `{distance, path}`; components or one `{component_size, representative}`; PageRank `{scores, error_bound}`; the [indexes of the structure](#indexes-of-the-structure); Datalog `{facts}`, `{count}` or `{contains}`; SHACL `{conforms, results}` (of the focus node `node` only if given); the reasoner's answer |
| `paths_changes` | `index`, `other`: two `shortest_paths` indexes of one source and direction in one lineage | `[[node, distance in index, distance in other], ...]`: the nodes of both versions whose distance differs (`null` = unreachable) |
| `components_changes` | `index`, `other`: two `components` indexes in one lineage | `[[node, name in index, name in other], ...]`: the nodes of both versions whose component is named differently, by its smallest node ID (`representative`) |
| `datalog_changes` | `index`, `other`: two `datalog` indexes of one program (`IndexMismatchError` otherwise) in one lineage | `{version, added, removed}`: the facts that only `other` has and those that only `index` has, `{name: [facts]}` with an entry for every relation of the program |
| `index_explain` | `index`, and `relation`, `fact` for a `datalog` index; `triple`, `class` or `inconsistency` for a `reasoner` | the steps of a derivation, or `null` |
| `datalog` | `snapshot`, `program`, `max_facts`, `max_work` | `{relations: {name: [facts]}}` |
| `datalog_explain` | `snapshot`, `program`, `run` (false), `max_facts`, `max_work` | `{rules, facts, work, rounds, text}`: [how the program is evaluated](slow-queries.md#the-rules-of-a-datalog-program). Each rule is `{relation, clause, text, recursive, steps, matches, facts, work, rounds}`, with `steps` as for `query_explain`; what is counted is `null` without `run` |
| `index` with `kind` `"standing_query"` | `snapshot`, `query`, `params` ({}), `policy` ("conservative"), `max_rows` ([standing queries](standing-queries.md#rust-and-webassembly)) | index summary with `maintained`, `columns` and `row_count`; `index_at` moves it, `index_read` returns `{columns, rows}` like `query`, with [typed values](#operations) |
| `index` with `kind` `"standing_sparql"` | `snapshot`, `query` (a [standing SPARQL](sparql.md#standing-queries) `SELECT` or `ASK`), `params`, `base`, `now`, `seed`, `max_solutions` as for `sparql_query`; `policy` ("conservative") | index summary with `maintained`, `variables` and `row_count`; `index_at` moves it, `index_read` returns the same SPARQL results JSON as `sparql_query` |
| `standing_changes` | `index`, `other`: two `standing_query` or two `standing_sparql` indexes of one query with the same options (`IndexMismatchError` otherwise; policies, `max_rows` and `max_solutions` may differ) in one lineage | `{version, added, removed}`: multiset difference of the result pages; SPARQL rows are arrays of RDF node IDs in `variables` order (`null` for unbound, one empty row for `ASK` true) |
| `standing_timeline` | `index` (either kind of standing query), `snapshots`: handles of versions, each the same as or a descendant of the one before, starting at the index | `[{version, added, removed}, ...]`, one feed per version |
| `datalog_timeline` | `index` (`datalog`), `snapshots` as for `standing_timeline` | one `datalog_changes` feed per version |
| `shacl_timeline` | `index` (`shacl`), `snapshots` as for `standing_timeline` (also for a validator of entailments, which moves its reasoner itself) | one `shacl_changes` feed per version |
| `ontology_timeline` | `index` (`reasoner`), `snapshots` as for `standing_timeline` | one `ontology_changes` feed per version |
| `shacl_validate` | `snapshot` and `graph`, or `reasoner` (an index); `shapes` or `shapes_data`, `shapes_format`, `shapes_base`, `shapes_contexts`, `shapes_expand_context`, `shapes_rdf_direction`, `shapes_graph`, `shapes_imports`, `max_solutions` | `{conforms, results, missing_imports}` ([SHACL](shacl.md#webassembly)) |
| `shacl_changes` | `index`, `other`: two `shacl` indexes with the same shapes and data graph, or entailments of the same profile (`IndexMismatchError` otherwise), in one lineage | `{version, added, removed}`: the results that only `other` has and those that only `index` has |
| `shacl_check` | `index` (a `shacl` index), `node`, `shape` | an array of the results of one node for one shape ([SHACL](shacl.md#one-node)) |
| `shacl_explain` | `index` (a `shacl` index), `result` (one of its results) | an array of the results of the shapes inside ([SHACL](shacl.md#why-a-value-does-not-conform-to-a-nested-shape)) |
| `shacl_report` | `index` (a `shacl` index), `details` (false) | snapshot of the validation report graph, with `sh:detail` if `details` |
| `ontology_changes` | `index`, `other`: two `reasoner` indexes with the same profile, rules and graphs (`IndexMismatchError` otherwise) in one lineage | `{version, added, removed}`: what only `other` entails and what only `index` does, `{triples, unsatisfiable_classes, inconsistencies}` |
| `ontology_materialize` | `index` (a `reasoner`), `message` (""), `graph` | child snapshot with the inferred triples, in the graph the reasoner reads or in `graph` |
| `ontology_rules` | `profile` ("owl-rl") | `[{name, table, covered, note}]` |
| `ontology_align` | `a`, `b`, `left_graph`, `right_graph`, `threshold` (0.6), `structural` (true), `properties` (true), `subsumptions` (false) | correspondences `[{source, target, relation, confidence, kind, matcher}]` |
| `ontology_evaluate` | `found`, `reference` | `{precision, recall, f1, true_positives, false_positives, false_negatives}` |
| `ontology_repair` | `a`, `b`, `alignment`, `left_graph`, `right_graph`, `method` ("auto"), `profile`, `exact_limit` (40), `max_nodes`, `max_updates` (10000), `max_facts`, `max_work` | `{alignment, kept, removed, conflicts, method, optimal, loss, ...}` |
| `ontology_integrate` | `a`, `b`, `alignment`, `left_graph`, `right_graph`, `graph`, `repair` (true) and the options of `ontology_repair`, `vocabulary` ("owl" or "skos"), `provenance`, `message` ("integrate") | the integrated snapshot's summary with `taxonomy`, `correspondences`, `repair` and `report` |
| `ontology_generate` | `seed` (0), `classes`, `properties`, `synonyms`, `label_noise`, `structure_noise`, `drop`, `extra`, `disjointness` | `{a, b, reference}`: two Turtle documents and the reference alignment |
| `release` | `snapshots` ([]), `indexes` ([]), `programs` ([]) | `{released}` |
| `handles` | | `{snapshots, indexes}`, and `programs` if there are any |

`rdf_parse`, `rdf_parse_dataset`, `rdf_commit`, `rdf_append` and `rdf_canonicalize` on a
document accept `dropped` for statements that [JSON-LD or RDF/XML](rdf.md) leaves out:

- `"ignore"` (default): no change to the result.
- `"error"`: stop with `RdfSyntaxError` at the first omission. No snapshot is registered.
- `"collect"`: the result also has `dropped_count` (the total) and `dropped` (the first
  100 entries, each `{reason, value, line, column, offset}`). As for syntax errors, line
  and column start at one, offset at zero. Column and offset count UTF-16 code units in
  `data`. If nothing was dropped, the count is zero and the list is empty.

Omit `graph` in `rdf_serialize` and `rdf_canonicalize` to keep the dataset. Pass `null` for
the default graph, a graph name, an array of these or `"union"` for all. A selection merges
the graphs, including their reifiers, into one default graph with each triple once.

For [JSON-LD 1.1](rdf.md#json-ld-11) (`jsonld`, `json-ld`, `application/ld+json`),
the same operations accept `contexts` (absolute URL → document with `@context`, as text or an object)
and `expand_context` (an initial context). The module makes no requests. `rdf_serialize`
writes expanded JSON-LD by default. For compact output, pass `context` as an object, array,
JSON text or a URL in `contexts`. The result includes `@context`. Set `compact_arrays: false`
to keep single values in arrays. The writer also accepts `use_native_types` and `use_rdf_type`
(both false by default). Readers and writer accept `rdf_direction` (`"i18n-datatype"` or `"compound-literal"`).
For `shapes_data` in JSON-LD the options of reading are `shapes_contexts`, `shapes_expand_context` and
`shapes_rdf_direction`.
Pass the document itself as a string to keep its number tokens and syntax error positions.

SPARQL's `SERVICE` and `LOAD` are errors here (with `SILENT`, one solution without bindings and nothing). In
Rust and Python the caller hands over [functions that answer them](sparql.md#other-endpoints-service), but a call
of this module cannot wait in the middle for an answer that JavaScript gets with `fetch`, which comes later. Make
the request before the call: `sparql_read_results` reads what an endpoint sends, and `rdf_append` adds a document
to a snapshot.

Version IDs are strings (`"3:7"`), valid within the module instance.

**Edits** (the `edits` list of `create`, `commit`, `execute` and each entry of `advance`) apply in
order to a fresh workspace and then commit; if one fails, the error names its `index` and nothing is
committed:

| `op` | Fields |
|---|---|
| `add_node` | `id`, `attrs` |
| `remove_node` | `id` |
| `add_edge` | `u`, `v`, `weight`, `attrs` |
| `remove_edge` | `u`, `v` |
| `set_weight` | `u`, `v`, `weight` |
| `set_node_attr`, `remove_node_attr` | `id`, `key`, `value` (set only) |
| `set_edge_attr`, `remove_edge_attr` | `u`, `v`, `key`, `value` (set only) |
| `add_parallel_edge` | `u`, `v`, `key` (generated if omitted), `weight`, `attrs` (multigraphs) |
| `set_parallel_edge` | `u`, `v`, `key`, `weight`, `attrs` (either one stays as it is if omitted) |
| `remove_parallel_edge` | `u`, `v`, `key` |

Consecutive `add_parallel_edge` edits are applied as one batch, which writes the parallel edges of
each pair of nodes once.

### Indexes of the structure

Six kinds of `index` keep the structure of the graph up to date, as the
[incremental analytics](python-api.md#incremental-analytics-strong-components-triangles-cores-flows)
of Python do, with the same arguments, defaults and errors. `policy` is `"conservative"` (the default) or `"dynamic"`. The summary holds `mode`, `stats`
and the numbers of the second column; `index_read` gives the whole answer, what one `node` has, or
the relation between `node` and `other`:

| Kind | In the summary | `index_read` | with `node` | with `node` and `other` |
|---|---|---|---|---|
| `strong_components` (directed) | `component_count` | `{components, component_count}` | `{component_size, representative}` | `{strongly_connected, reaches}`: `reaches` if a path leads from `node` to `other` |
| `triangles` (undirected) | `triangle_count` | `{triangles, triangle_count}`: `[[node, triangles], ...]` | `{triangles, clustering}` | |
| `core_numbers` (undirected) | `degeneracy` | `{core_numbers, degeneracy}`: `[[node, core number], ...]` | `{core_number}` | |
| `max_flow` | `source`, `sink`, `value` | `{value, source_side, cut_edges, flow}`: a minimum cut, its edges as `[[u, v, capacity], ...]`, and the flow that the index holds, as `[[from, to, amount], ...]` | `{on_source_side}` | |
| `spanning_forest` (undirected) | `edge_count`, `total_weight` | `{edges, total_weight}`: `[[u, v, weight], ...]` | `{neighbors}`: `[[node, weight], ...]` along edges of the forest | `{in_forest}`: whether the edge between them is in the forest |
| `dominators` | `root`, `reachable_count` | `{tree, reachable_count}`: `[[node, immediate dominator], ...]` without the root | `{reachable, idom}`: `idom` is `null` for the root and for a node that the root does not reach | `{dominates}`: whether `node` dominates `other` |

`other` needs `node`, and the kinds without an entry in the last column refuse it.

### Streams of commits

`advance` is `commit` and `index_at` for a whole list of changes in one request. Every entry becomes
a version of its own, and every index goes through every version, which costs a few microseconds per
entry instead of one JSON round trip for each commit and each index
([a quarter of the time](performance.md#a-version-per-event-05)):

```js
const reply = cg.call("advance", {
  parent: head.snapshot,
  commits: [
    { edits: [{ op: "set_weight", u: "a", v: "b", weight: 9 }], timestamp: 1 },
    { edits: [{ op: "remove_edge", u: "c", v: "d" }], timestamp: 2 },
  ],
  indexes: [paths.index],
  watch: ["d"],
  digest: false,
});
```

The result is the summary of the last version (that of `parent` for an empty list) with

- `versions`: the number of versions made;
- `indexes`: the summaries of the moved indexes, in the order given, under new handles. Each has
  `moves`: how many versions it reached by an `incremental` update or a `rebuild`, and for
  `shortest_paths` the sum of their `changed_labels`;
- in the summary of a `shortest_paths` index, if `watch` names nodes, `watched`:
  `[[i, node, distance], ...]`, one entry for every version (of `commits[i]`) in which the distance
  of a watched node is not what it was before; `null` when it is unreachable or not in the graph. The
  nodes must exist in `parent`.

An index of an ancestor of `parent` first moves to `parent`. If an entry or an index fails,
nothing is registered; the error names the entry (`commit`) and, for a failing edit, its `index`.
The given handles stay valid, so release those you no longer need. For a stream that never ends, call
`without_history` on the last version now and then, move the indexes to it with `index_at` and go on
from there. [Constellation](constellation.md) runs like this.

**Change sets** (`diff` results, `apply_diff` and `amend` input):
`{added_nodes, removed_nodes, added_edges: [[u, v, w]], removed_edges, weight_changes: [[u, v,
old, new]], node_attr_changes: [[node, key, old, new]], edge_attr_changes: [[u, v, key, old,
new]]}`, with `null` for "not set"; missing lists are empty. A change set replays exactly: its
integral float values (at any depth) are `$float` tags, which the wrapper returns as `Float64`
objects (usable in arithmetic through `valueOf()`) and sends back as floats, so the float `1.0`
never becomes the integer `1`. The same form keeps the types of conflict details (`base`, `ours`,
`theirs`), of [Datalog](datalog.md#webassembly) facts and bindings (including `datalog_changes`,
`datalog_timeline` and `datalog_history`), which
can be sent back to `index_read` and `index_explain`, and of the rows of [standing Cypher queries](standing-queries.md)
(`index_read`, `standing_changes`, `standing_timeline`), where a change from `1` to `1.0` removes one
row and adds another. The attributes of `content` and the rows of `query` and `execute` have it when
the request says `"typed": true`: use it when you send attributes back, for example with
`set_parallel_edge`, or show their type. Everywhere else integral floats are plain numbers.

## Algorithms and generators

`run` exposes 164 functions of the [algorithm library](library.md) with the argument names and
defaults of the Python bindings (`version` lists the names, not their signatures; the API reference
of the [algorithms](https://yoichiozaki.github.io/chronograph/docs/reference/algorithms.html) and
[generators](https://yoichiozaki.github.io/chronograph/docs/reference/generators.html) gives the arguments): centralities and PageRank,
components and structure, communities (Louvain, Leiden, label propagation, Girvan–Newman, …),
clustering and cores, cliques, coloring and covers, shortest paths (integer weights, or Dijkstra
and Bellman–Ford on an attribute), distances, traversals and random walks, cycles and DAGs, flows
and cuts, spanning trees, matchings and tours, spectral measures, statistics and link prediction,
isomorphism and hashing, time-respecting paths, the layouts, and the operators that build a new
graph (`subgraph`, `ego_graph`, `complement`, `reverse`, `line_graph`, `transitive_closure`,
`transitive_reduction`). Required arguments:

| Algorithms | Required `args` |
|---|---|
| `shortest_path`, `shortest_path_length`, `all_shortest_paths`, `bidirectional_dijkstra`, `has_path`, `dijkstra_path`, `dijkstra_path_length`, `bellman_ford_path` | `source`, `target` |
| `k_shortest_paths` | `source`, `target`, `k` |
| `bfs`, `dfs`, `bfs_edges` | `source` |
| `single_source_shortest_path_length` | `node` |
| `bfs_layers` | `sources` |
| `descendants`, `ancestors` | `node` |
| `dominator_tree` | `root` |
| `maximum_flow`, `maximum_flow_value`, `minimum_cut` | `source`, `sink` |
| `multicommodity_flow` | `commodities` (`[[source, sink], [source, sink, demand], ...]`) |
| `min_cost_flow` | `demand` (`{node: integer}`, negative for a supply) |
| `voronoi_cells` | `centers` |
| `steiner_tree` | `terminals` |
| `common_neighbors` | `u`, `v` |
| `k_clique_communities`, `k_truss` | `k` |
| `modularity` | `communities` |
| `random_walks` | `walk_length` |
| `is_isomorphic` | `other` (a snapshot handle) |
| `earliest_arrival_times` | `source`, `start` |
| `earliest_arrival_path` | `source`, `target`, `start` |
| `shortest_temporal_distances` | `source` |
| `subgraph` | `nodes` |
| `ego_graph` | `n` |

Every optional Python argument is accepted under its Python name (for example `nstart` and
`dangling` of `personalized_pagerank`, the sampled `k` and `seed` of `betweenness_centrality`,
`v` of `eccentricity`), and the native test suite checks this against the Python stubs. The
differences are structural: the graph argument is the request's `snapshot`;
`is_isomorphic` takes the second graph as the snapshot handle `other` (Python's `b`);
`kernighan_lin_bisection` takes the optional initial `side` (one half) instead of Python's
`partition` pair; `generate`'s `complete_multipartite_graph` takes the list `sizes` instead of
Python's positional sizes; `min_cost_flow` takes `capacity` as a list `[[u, v, capacity], ...]`
instead of Python's mapping of pairs. `transitive_closure` takes `reflexive` as in Python: `false` by
default (self-loops at the nodes on cycles), `true` (at every node) or `null` (none); here and in
the `graph` of `ontology_materialize` and the `graph` and `right_graph` of `ontology_integrate` an
explicit `null` differs from a missing field (elsewhere `null` counts as absent). `generate` builds the 38 graphs of the generator module (`karate_club_graph`,
`barabasi_albert_graph`, `stochastic_block_model`, `havel_hakimi_graph` with `degree_sequence`,
…) with the Python argument names; generated graphs are root snapshots of new lineages.

## In a worker

The Playground runs the module in a worker. [`worker.js`](../site/playground/worker.js) is the worker, and
[`engine.js`](../site/playground/engine.js) the side of the page: an `Engine` with the calls of the wrapper
that the page needs (`create`, `commit`, `merge`, `diff`, `history`, `run`, `release` and `call` for any
other operation), which return promises and are answered in the order in which they were made. Between the
two goes the text of the protocol: `Chronograph.exchange(text)` answers a request that is JSON text already
with the text of the response, and throws only if the module itself breaks.

```js
import { Engine } from "./engine.js";

const engine = await Engine.load(await WebAssembly.compileStreaming(fetch("./chronograph.wasm")));
const g = await engine.call("generate", { generator: "complete_graph", args: { n: 20 } });
const run = engine.run(g.snapshot, "simple_cycles");
setTimeout(() => engine.stop(), 1000);
await run; // a StoppedError, unless it had an answer before; `g` is still there
```

`engine.stop()` ends the worker and gives the next one the same history: it sends again the requests that
have made the versions, the indexes and the linear programs in use. An index that was moved is built and moved
again, since a PageRank that was moved differs within its tolerance from one that is built anew. Of a new graph that was
made of something else, such as the result of an algorithm or a validation report, it sends the snapshot
bytes. Handles and version IDs are the same as before, so the page goes on as if the call had never been
made. Meanwhile `engine.restarting` is `{done, total}`, and `engine.onrestart` is called when it changes. The calls
that were waiting are answered after that. This works because equal requests give equal versions: a request
that fails, or succeeds without a new handle, uses up no version ID.

`Engine` belongs to the Playground and is no part of the stable interface. It keeps every request that it needs
for the history, so memory is used twice for large documents, and it takes as long to come back as the
requests took in the first place, those excepted whose snapshot bytes it has.

## Limits

- **One thread.** WebAssembly without shared memory has no threads, so the algorithms that use
  scoped threads natively run their 16 fixed chunks on the calling thread. Results are
  bit-identical to native builds, floats included: the algorithms bring their own exponentials,
  logarithms and trigonometric functions, which platforms round differently. Long computations block the calling
  JavaScript thread: run the module in a Web Worker to keep a page responsive, as the Playground
  [does](#in-a-worker).
- **No cancellation.** Nothing stops a call before its end: the [tokens](semantics.md#cancellation) of
  the native library unwind the stack, which WebAssembly modules cannot do. To give up a call that
  takes too long, end its worker with `worker.terminate()` and start another one, which gets the
  versions that the page still needs again: from the requests that made them, as the Playground
  [does](#in-a-worker), or from copies outside of the module (`to_bytes`, `from_bytes`), which hold
  one version each and not its history.
  Limits of single functions (`max_facts`, `max_solutions`, `limit`) end them with an error instead.
- **Memory.** `wasm32` addresses at most 4 GiB; every live handle keeps its snapshot alive, and a
  snapshot the changes of its history (about 220 bytes for a commit of one weight), until
  `without_history` starts a new one.
- **Not available:** [repositories](semantics.md#repositories) (no file system), local indexes
  with a host callback, and the extension API (`IncrementalAlgorithm` is a Rust trait; compile it
  into your own module instead).
- **Failures.** The API never panics on malformed input; a trap (for example running out of
  memory) leaves the instance unusable, so instantiate the module again.
