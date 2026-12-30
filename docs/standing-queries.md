# Standing queries

This page covers Cypher. For RDF snapshots, [standing SPARQL queries](sparql.md#standing-queries)
offer the same operations for `SELECT` and `ASK`.

`cg.standing_query(snapshot, text, params=None, *, policy="conservative", max_rows=None)` (Rust
`chronograph_core::StandingQuery`) evaluates a [query](query.md) once and returns a
`StandingQuery` that follows versions like an index: `at(target)` moves it to a descendant
version, normally by evaluating only the matches that involve changed elements. Its `result` always equals
`cg.query(target, text, params, max_rows=max_rows)` — the same rows in the same order — and `changes(other)` lists
the rows that appeared and disappeared between two versions. A result is the caller's: one whose
rows hold lists or dicts (relationships, `labels(n)`, `collect(...)`, maps) is made anew every time
`result` is read, so changing a value in it changes neither the standing query nor what others read.
What graph databases and streaming engines offer for this:
[compared with other tools](alternatives.md#answers-that-stay-up-to-date).

```python
import chronograph as cg

g = cg.Graph(directed=True)
g.add_node("Tokyo", {"label": "City"})
g.add_node("Osaka", {"label": "City"})
g.add_node("Kyoto", {"label": "City"})
g.add_edges([("Tokyo", "Osaka", 5), ("Osaka", "Kyoto", 1)])
v1 = g.commit("v1")

trips = cg.standing_query(v1, "MATCH (a:City)-[r]->(b)-[s]->(c) RETURN a, c, weight(r) + weight(s) AS km", policy="dynamic")
assert trips.result.rows == (("Tokyo", "Kyoto", 6),)

g.add_edge("Kyoto", "Tokyo", 2)
g.set_weight("Tokyo", "Osaka", 4)
v2 = g.commit("v2")
later = trips.at(v2)
assert later.mode == "incremental"
assert later.result == cg.query(v2, trips.text)
assert later.result.rows == (("Kyoto", "Osaka", 6), ("Osaka", "Tokyo", 3), ("Tokyo", "Kyoto", 5))

changes = trips.changes(later)
assert changes.added.rows == (("Kyoto", "Osaka", 6), ("Osaka", "Tokyo", 3), ("Tokyo", "Kyoto", 5))
assert changes.removed.rows == (("Tokyo", "Kyoto", 6),)
assert later.stats["seeds"] > 0 and later.stats["delta_rows"] == 4  # 1 match lost, 3 gained
```

## What is maintained

Every clause that reads:

| Construct | |
|---|---|
| `MATCH` | patterns of any shape — chains, cycles, several patterns joined by shared variables — with labels, property maps, relationship types and directions; relationship isomorphism within a clause, as for `query` |
| relationships of variable length | `-[*1..3]->`, `-[:ROAD*]-`, with or without a variable that holds the trail |
| `OPTIONAL MATCH` | its matches, and the row of nulls where it has none |
| `WHERE` | any condition on the matched elements, parameters and literals, including label tests and `degree(n)`, `in_degree(n)`, `out_degree(n)` |
| `EXISTS { ... }`, `COUNT { ... }`, pattern predicates, pattern comprehensions | wherever a query can have one, with one or several `MATCH ... WHERE ...` inside, also as parts of a `UNION`, and with or without variables from outside |
| `UNWIND` | lists from anywhere: literals, properties, `collect(...)`, trails |
| `WITH` | projections and filters, `DISTINCT`, aggregates, `ORDER BY`, `SKIP`, `LIMIT`, `WHERE`, and all that follows |
| `RETURN` | items, `DISTINCT`, aggregates, `ORDER BY`, `SKIP`, `LIMIT` |
| `UNION`, `UNION ALL` | of any such parts |

```python
hubs = cg.standing_query(
    v2,
    "MATCH ()-->(a) WITH a, count(*) AS arrivals ORDER BY arrivals DESC, a LIMIT 2 "
    "OPTIONAL MATCH (a)-[*2]->(b) RETURN a, arrivals, collect(b) AS in_two_steps",
    policy="dynamic",
)
assert hubs.result.rows == (("Kyoto", 1, ["Osaka"]), ("Osaka", 1, ["Tokyo"]))
w = v2.branch()
w.add_edge("Kyoto", "Osaka", 3)
busier = hubs.at(w.commit("busier"))
assert busier.mode == "incremental" and busier.result == cg.query(busier.snapshot, hubs.text)
assert busier.result.rows == (("Osaka", 2, ["Osaka", "Tokyo"]), ("Kyoto", 1, ["Kyoto", "Osaka"]))
```

Every change between the two versions is followed: added and removed nodes and edges, weights
(when the query reads `weight(r)`), the attributes the query reads (labels are the `label` and
`labels` attributes, relationship types the `type` attribute; `properties`, `keys` and computed
indexes read every attribute) and, when it reads a degree, the edges at a node. In
`MATCH (n) RETURN n.x` that is the attribute `x` of nodes, and in `MATCH ()-[r]->() RETURN r.x`
that of edges. Where the text of the query does not say what a value is (a parameter, an item of a
list, the result of a function), `.x` reads the attribute of both. A multigraph is
read through its projected edges, as `query` reads it. Changes the query does not read (another
attribute, or a weight it does not use) leave its matches alone.

`count(*)`, `count(x)` and `sum(x)` of integers are maintained through counts. `min`, `max`,
`avg`, `collect`, `stDev`, `stDevP`, the percentiles, aggregates with `DISTINCT` and `sum` of floats are computed again for the
groups whose matches changed, from the group's matches in the order of the query, so a `collect`
lists its values in the order `query` lists them and a float `sum` rounds the same way.
Aggregates are evaluated only where `query` evaluates them (inside a `CASE`, only in the branch
taken), so an update raises an aggregate's error exactly when `query` does. `SKIP` and `LIMIT`
are applied when the rows are read, by the caller or by what follows a `WITH`.

**Subqueries** follow the changes as well: customers without an order, machines that nobody is
responsible for.

```python
dead_ends = cg.standing_query(v1, "MATCH (a) WHERE NOT (a)-->() RETURN a", policy="dynamic")
assert dead_ends.maintained and dead_ends.result.rows == (("Kyoto",),)
moved = dead_ends.at(v2)
assert moved.mode == "incremental" and moved.result.rows == ()

roads = cg.standing_query(v1, "MATCH (a) RETURN a, COUNT { MATCH (a)--(b) } AS n", policy="dynamic")
assert roads.result.rows == (("Kyoto", 1), ("Osaka", 2), ("Tokyo", 1))
assert roads.at(v2).result.rows == (("Kyoto", 2), ("Osaka", 2), ("Tokyo", 2))
```

**Recomputed.** `shortestPath`, `allShortestPaths` and some subqueries make a query that standing
queries do not maintain: those that contain `OPTIONAL MATCH`, `WITH` or `UNWIND`. For such a query, every version that
has changed in something that it reads is evaluated from scratch,
`maintained` is `False`, and such an `at` reports `mode == "rebuild"` with the construct in
`stats["reason"]`. If `changed_nodes` and `changed_edges` are both 0, `at` keeps the result
(`"incremental"`, no `work`). Evaluated like that is also a query one of whose
parts has more than 128 steps: the start of each pattern is one, and so is each hop from there (a
relationship together with the node after it), each `UNWIND` and each `WITH`. The same limit holds for each part of
a subquery. [`cg.explain`](slow-queries.md) says the
same of a query without running it: `maintained`, and the construct in `reason`. A subquery within a subquery often
says the same as an `UNWIND` or a `WITH` there:

```python
through = "MATCH (a) WHERE EXISTS { MATCH (a)-->(b) WITH b WHERE (b)-->() RETURN b } RETURN a"
onward = cg.standing_query(v1, through, policy="dynamic")
assert not onward.maintained
assert "a WITH in a subquery" in cg.explain(v1, through).reason
moved = onward.at(v2)
assert moved.mode == "rebuild" and "a WITH in a subquery" in moved.stats["reason"]
assert moved.result == cg.query(v2, through)

same = cg.standing_query(v1, "MATCH (a) WHERE EXISTS { MATCH (a)-->(b) WHERE (b)-->() } RETURN a", policy="dynamic")
assert same.maintained and same.result == onward.result
assert same.at(v2).mode == "incremental" and same.at(v2).result == moved.result
```

A standing query goes through every match, also where `query` stops at a page: `MATCH (a)-[*]->(b)
RETURN a, b LIMIT 1` has far more trails than anybody can wait for. A full evaluation that takes more than
`max(1,000,000, 64 × edge_count)` units of [work](#stats) is given up. The version is then evaluated
as `query` does it, `maintained` is `False`, and the `reason` of the next rebuild says so. Every later
version that has changed in what the query reads tries again. The work in subqueries counts for this only if the query has a
`LIMIT`: without one `query` does all of it, too, and what a subquery matches is not kept. This bounds the standing state and not the
query: use `max_rows` or a [time limit](python-api.md#stopping-long-calls) for that.

### Row limits

`max_rows` bounds each step of a [fresh query](query.md), not just the result. For example, counting
the three cities needs three matches even though the result has one row. Asking for just the first
city stops after one match:

```python
first = cg.standing_query(v1, "MATCH (n:City) RETURN n LIMIT 1", max_rows=1)
assert len(first.result.rows) == 1
try:
    cg.standing_query(v1, "MATCH (n:City) RETURN count(*)", max_rows=1)
except cg.LimitExceededError as error:
    assert "max_rows" in str(error)
else:
    raise AssertionError("the count needs all three matches")
```

A standing query counts the complete rows of every step, also those that a fresh query does not
reach because a `LIMIT` stops it. As long as no step has more than `max_rows`, a fresh query cannot
fail, and the result is maintained like any other. Once a step has more, the version is evaluated as
a fresh query, which may succeed or raise `LimitExceededError`. If it succeeds, `maintained` is
`False` and `stats["reason"]` names `max_rows`. Later versions try again, and the result is
maintained once every step fits:

```python
counted = cg.standing_query(v1, "MATCH (n:City) RETURN n LIMIT 1", policy="dynamic", max_rows=3)
assert counted.maintained
more = counted.snapshot.branch()
more.add_node("Sapporo", {"label": "City"})
beyond = counted.at(more.commit("a fourth city"))
assert not beyond.maintained and "max_rows" in beyond.stats["reason"]
assert len(beyond.result.rows) == 1
more.remove_node("Sapporo")
again = beyond.at(more.commit("three cities again"))
assert again.maintained and again.result == counted.result
```

An update stops as soon as a step has gained more rows than the limit allows. For a relationship of
variable length, every trail counts, before the node at its end is tested, as in a fresh query.

Copies and `with_policy` keep the limit. If an update raises an error, the previous version stays
usable. `changes` can compare results even when the limits differ.

## Moving to a version: `at`

`at(target)` takes the same version (the same standing query) or a descendant in the same
lineage (`LineageError` otherwise), like the other indexes. The result is identical to a fresh
`query` on the target in every case; `mode` and `stats` say how it was obtained.

| Target | Result |
|---|---|
| only insertions on the way (new nodes and edges, with their attributes) | `"incremental"` under both policies |
| a removed node or edge, or a changed weight or attribute the query reads, `policy="conservative"` | `"rebuild"`; `stats["reason"]` names the first such change |
| the same, `policy="dynamic"` | `"incremental"` |
| the graph gets as many edges as a variable-length relationship needs at least (two or more, like `*2`), and a property in its pattern can raise an error | `"rebuild"` with that reason under both policies: `query` looks at none of the edges before |
| an update whose work exceeds that of the last full evaluation in the query's history (at least 4,096 units) | `"rebuild"` with that reason |
| a change in a subquery that can concern every row (see [subqueries](#how-it-works)) | `"rebuild"` with that reason under both policies |
| a query that standing queries recompute, or one with too many matches to go through, if something that it reads has changed | `"rebuild"` with that reason |
| the same, if nothing has changed that it reads | `"incremental"` with the result from before |

An update raises an error exactly when `query` raises one on the target (an overflow, a
division by zero, a type error), with the same message, and the standing query is unchanged.
A standing query evaluates every match of its query, so an error in a row that `query` never
evaluates because it stops after its `SKIP` and `LIMIT` page (see
[results and errors](query.md#results-and-errors)) is not raised: such a standing query is
evaluated from scratch (with that reason) until a full evaluation succeeds again, and its
results stay equal to `query`'s.

`with_policy(policy)` returns the same standing query with another policy for later `at` calls.
Repeated `at` calls from one version are independent, and every version stays usable.

## Change feeds and timelines

`changes(other)` compares this version's result with `other`'s, a version of the same query
(text and parameters; `IndexMismatchError` otherwise) anywhere in the lineage: a descendant, an
ancestor or a sibling. It returns a `QueryChanges` with `version_id` (`other`'s), `added` (the
rows of `other`'s result that this one lacks) and `removed` (the rows this one has that
`other`'s lacks), both `QueryResult`s with the query's columns.

- The feed is the **multiset** difference of the two results: a row that occurs twice in one and
  once in the other counts once. Rows compare by exact value: `1` and `1.0` differ, and floats
  compare by their bits.
- **Ordered queries**: the feed ignores positions, so a row that only moves within the order is
  not a change. **Paged queries** (`SKIP`, `LIMIT`): the feed compares the pages, so a row that
  enters or leaves the page is a change even if it did not change in the full result.
- Each list is in a fixed order of rows, not in the result's order (which is not defined for
  rows that occur twice): column by column, values of different types in the order `None`,
  booleans, integers, floats, strings, lists, dicts, and values of one type by value (strings in
  UTF-8 byte order).
- From a version to one that `at` derived from it, or back, the feed was recorded by the update
  and costs `O(c log c)` for `c` changed rows; between other versions it is computed from both
  results, `O(r log r)`.

`timeline(versions)` moves along `versions`, each the same as or a descendant of the one before
(the first of this version), and returns one `QueryChanges` per version, from the version before. An
error names the version where it happened:

```python
g.remove_edge("Osaka", "Kyoto")
v3 = g.commit("v3")
steps = trips.timeline([v2, v3])
assert [s.version_id for s in steps] == [v2.version_id, v3.version_id]
assert steps[1].removed.rows == (("Osaka", "Tokyo", 3), ("Tokyo", "Kyoto", 5))
assert steps[1].added.rows == ()

counted = cg.standing_query(v1, "MATCH (a)-->(b) RETURN count(*) AS n")  # conservative
moved = counted.at(v3)
assert moved.mode == "rebuild" and moved.stats["reason"].startswith('edge ("Osaka", "Kyoto") removed')
assert moved.result.value() == 2 and counted.changes(moved).added.rows == ()
```

## What a query has returned: `query_history`

`cg.query_history(snapshot, text, params=None, *, since=None, max_rows=None)` (Rust `chronograph_core::query_history`) looks
back: it tells for every row that the query has had in the history of `snapshot` with which version it came
and with which one it went.

```python
history = cg.query_history(v3, trips.text)
assert [(span.row, span.since, span.until) for span in history.spans] == [
    (("Tokyo", "Kyoto", 6), v1.version_id, v2.version_id),
    (("Kyoto", "Osaka", 6), v2.version_id, None),               # v3 still has it
    (("Osaka", "Tokyo", 3), v2.version_id, v3.version_id),
    (("Tokyo", "Kyoto", 5), v2.version_id, v3.version_id),
]
assert history.stats["versions"] == 3 and history.stats["incremental"] == 2
```

- The versions are those along the line of parents from the first one, or from `since` (a version ID), to
  `snapshot`. A row of the version where it begins may have been there before. What a merge brought in came
  with the merge.
- The result is what running the query on each of the versions would give. A row that goes and comes back
  has a `RowSpan` for each time. If a result has a row several times, the second one is there as long as
  there are at least two of them, and so on. The order of a result does not matter, and with `SKIP` and
  `LIMIT` the rows are those of the page.
- `since_time` and `until_time` are the [times](semantics.md#timestamps-and-time-travel) of the two versions:
  their timestamps or, without one, those of their nearest ancestors that have one.
- The spans are in the order in which the rows came. Those that came with the same version are in the order of
  a feed.
- One standing query with the dynamic policy moves from version to version, so the cost follows what the
  commits have changed. The versions are rebuilt from the newest one back, some of them at a time: at most
  about twice the square root of their number are in memory. `stats` counts the `versions`, for how many of
  them the result was moved (`incremental`) or `evaluated` from scratch, and says the `reason` of the first
  such evaluation after the first version. A query that is not [maintained](#what-is-maintained) runs on every
  version that has changed in something that it reads.
- An error of a later version than the first one names it: `version 1:2: limit exceeded: ...`.
- `max_rows` applies to every version in the requested history separately, and those on which a step
  has more rows are [evaluated from scratch](#row-limits). The limit does not bound the total number of spans. If the query fails
  on one of the versions, the call raises its error.

## How it works

**Stages.** `query` takes rows through its clauses one by one, except where a `WITH` or `RETURN`
needs all of them: for `ORDER BY`, `DISTINCT`, aggregates, `SKIP` and `LIMIT`. A standing query keeps
the rows at these places, and what lies between two of them is a *stage* that goes on from the rows
of the one before. An update goes through the stages in order: each one takes what the changed
elements do to its own patterns and the rows that the stage before lost and gained, and hands on what
its own rows lost and gained. A `UNION` is one more stage behind its parts, which removes duplicates;
with `UNION ALL` the parts stay next to each other.

**Keys.** `query` enumerates matches depth first: the nodes of a pattern's start in ID order,
the neighbors of an edge step in ID order (on a directed graph `-[]-` takes the outgoing arc
before the incoming one), a trail before the longer ones that start with it, the elements of a list
in their order, the clauses one inside the other, and returns rows in that order unless
`ORDER BY` sorts them (stably). A standing query gives every match a *key*: the position of the row
that it goes on from, if there is one, and what each step chose, nodes compared by ID. Node
handles are lineage-wide, so keys compare the same way on every version, and ordering matches by
key reproduces the order of `query` exactly. The rows of a stage are a persistent B+ tree ordered by
their `ORDER BY` values and then by the key of their (first) match; aggregation and `DISTINCT`
keep a persistent tree of groups, each with its matches by key.

**Delta queries.** A match whose elements did not change exists in both versions or in neither,
with the same values. The matches that did change are found with delta queries in the style of
Delta Generic Join (Kankanamge et al., SIGMOD 2017): for every step of the patterns and every
changed element that step can bind — a changed node at a pattern's start, a changed edge in each
orientation the step's direction allows, a changed node reached through an unchanged edge, if its type and labels fit the step —
a search finds the *prefixes* that bind the steps before it to unchanged elements only (starting
from the nodes the seed fixes), and the query's own depth-first search then runs from the
beginning, forced through that prefix and the seed and free after it. A match is found exactly
once, from the first of its steps that binds a changed element (inclusion–exclusion within a
batch: a match with two changed edges, or a new node and its new edge, counts once). Run on the
previous version this finds the matches lost, on the target the matches gained. Every check
(labels, properties, `WHERE` conjuncts) is evaluated on exactly the partial matches that `query`
evaluates it on, which is why errors agree too.

- A changed edge can be any of the relationships of a **variable-length** one: the search goes back
  from it along unchanged edges to every start, and the run goes on with every extension. A changed
  node matters at the end of a trail, and inside one only if a variable holds the trail or the path
  (`p = (a)-[*]->(b)`), because only then can the query read it.
- An **`OPTIONAL MATCH`** also changes what follows where its matches come and go: a row whose clause
  got its first match loses the row of nulls, and one that lost its last match gets it back. These are
  the rows for which the delta queries found a changed match and for which no unchanged one is left.
- What connects a seed to the steps before it may come after it in its pattern: with
  `MATCH (a:A) MATCH (c)-[:T]->(a)`, a new `c` leads to the `a` that it needs. The search for prefixes
  starts from these nodes too, and at each step from the end with fewer relationships. If the pattern
  leads to none of them, there is nothing to do.
- What a seed is not connected to — an `UNWIND`, a pattern without a common variable, or one that only a
  later pattern or clause connects — is enumerated again, over unchanged elements only.
- For a **later stage**, the search back from a seed may end at a node in a column of the rows it goes
  on from. An index of these columns finds the rows.

**Subqueries.** What a subquery answers depends on the version and on the nodes and relationships
that it takes from outside. An update looks for those whose answer may be another one, and evaluates
the rows that hold them again, as if these elements had changed themselves. It starts from every
element that has changed in something that the subquery itself reads and that the patterns inside can bind, as their
types and labels say, and follows their relationships to the nearest variable from outside, on both versions. What
its `RETURN` makes of the matches (`DISTINCT`, aggregates, an order, a page) changes only with them.

- With one such variable the subquery is asked for the element on both versions, and if the
  answers are equal, no row is looked at: the second match of an `EXISTS` costs a look at the node. A
  `COUNT`, a comprehension or an `EXISTS` that has become false reads what the subquery matches from that node
  again: numbers of matches are not kept.
- With several of them, as in `NOT (a)-[:KNOWS]->(b)`, all rows with the element that has the fewest
  relationships are evaluated again.
- A subquery within a subquery is followed in the same way, at any depth. If the nearest variable is one that the
  outer subquery binds, as `b` in `EXISTS { MATCH (a)-->(b) WHERE NOT (b)-->(a) }`, the way goes on from there.
- A subquery without any has one answer for all rows, which stays with the version. If something changes that its
  patterns can bind, the new version asks once, and nothing else if the answer is the same. If it is another one, the
  version is evaluated from scratch, with this answer.
- So it is if a change can concern every row since the patterns do not lead from it to a variable from
  outside (`EXISTS { MATCH (x), (y) WHERE y.k = a.k }`), or if a condition that is checked before
  such a variable is reached can raise an error, which `query` would raise for every row. (`q.age > p.age` cannot, if
  `p` is a node or a relationship that a pattern outside has bound.) [`cg.explain`](slow-queries.md#how-to-read-a-plan)
  says so before anything changes: its `rebuilds` are the steps from which nothing leads outside.

The work in subqueries counts for the budget of an update like all other work.

**The first evaluation**, and every one from scratch, begins with the [lookups](query.md#results-and-errors) of `query`:
the nodes of an ID, a label, a value or a range, or the relationships of a type.

**Cost.** An update costs the work of the delta queries — proportional to the partial matches
through changed elements, not to the graph — plus `O(log n)` per changed row or group member in
the persistent result, plus the groups recomputed for `min`, `max`, `avg`, `collect` and
`DISTINCT` aggregates. Patterns before the seed that its own pattern does not reach
(`MATCH (a)-->(b), (c)`, or `MATCH (a) MATCH (b) MATCH (a)-->(b)` for a new `b`) and lists that are unwound before it still enumerate what
`query` enumerates there. So do those that it reaches only through a relationship or node whose
condition can raise an error, such as `{x: 1 / b.x}`, because `query` would raise it. A row that a stage loses or gains is taken through the later stages as a
whole: when `count(*)` of a hub changes, so does everything that is matched from the hub. Versions
share every node of the persistent result an update does not touch (`stats["copied_blocks"]`).
Each version holds its result's matches and the rows of every stage: for aggregation and `DISTINCT`,
every match of every group. A trail, a path with a name, and the list of a variable on the
relationships (`-[r*]->`) are links, each to the one that is shorter by a relationship, so the matches
hold what their trails have in common once: on a chain, `MATCH (a {k: 0})-[*]->(b)` takes
memory for every relationship, not for every pair of them. What an update finds goes on from the trails of the matches beside it in
the order of the result (and in its group), so an `ORDER BY` or groups that part trails which begin alike cost memory.
A path has links of its own, beside those of the match, if its pattern has a single relationship too, or comes after another
one of variable length. A list that is made
from others (`r + s`, `[x IN r | x]`, `reverse(r)`) is written out for every row, and so is what `result()` returns.

## Stats

`stats` returns a new dict on every access. For a rebuild after an abandoned update the counters
add up both.

| Key | Meaning |
|---|---|
| `mode`, `reason`, `version_steps` | As for the other indexes (see [stats](semantics.md#stats)). |
| `changed_nodes`, `changed_edges` | Nodes and edges whose state, as far as the query reads it, differs between the two versions, also when the query is evaluated from scratch. |
| `seeds` | Seeds the delta queries started from (a changed element at a step whose type and labels it fits), in both versions. |
| `delta_rows` | Matches that the stages lost on the previous version plus those they gained on the target. |
| `added_rows`, `removed_rows` | Rows of the change feed from the previous version (of the page, for a paged query); a build counts its rows as added. |
| `affected_groups` | Groups (aggregation or `DISTINCT`) whose row was evaluated again. |
| `work` | Candidate nodes and edges the matcher examined, and seeds: in the update, and in the evaluation of a build or rebuild, also of a query that is evaluated from scratch. If that started over after it had read much of the graph, only what the second attempt examined counts. The update budget is the `work` of the last full evaluation. |
| `copied_blocks` | Nodes of the persistent result (of every stage) copied or allocated by an update; every other node is shared with the previous version. 0 for builds and rebuilds. |

## Rust and WebAssembly

```rust
use std::collections::BTreeMap;
use chronograph_core::query::{StandingOptions, StandingQuery};
use chronograph_core::UpdatePolicy;

let options = StandingOptions::new().with_policy(UpdatePolicy::Dynamic);
let sq = StandingQuery::build_with(&v1, "MATCH (a)-->(b)-->(c)-->(a) RETURN count(*)", &BTreeMap::new(), options)?;
let later = sq.at(&v2)?;                  // mode(), stats(), result(), row_count()
let feed = sq.changes(&later)?;           // QueryChanges { version_id, columns, added, removed }
let line = sq.timeline(&[v2.clone()])?;   // Vec<QueryChanges>
let past = chronograph_core::query_history(&v2, "MATCH (a)-->(b) RETURN b", &BTreeMap::new(), None)?;
for span in &past.spans {}                // RowSpan { row, since, until, since_time, until_time }
```

In Rust, set `StandingOptions::new().with_max_rows(Some(1000))` for `build_with`. For history,
pass `&chronograph_core::query::QueryOptions { max_rows: Some(1000) }` as the last argument to
`chronograph_core::query_history_with`, after `since`.

In the [WebAssembly protocol](wasm.md#operations) a standing query is an index of kind
`"standing_query"` (`query`, `params`, `policy`, `max_rows`), moved with `index_at` and read with
`index_read` (`{columns, rows}`); `standing_changes` (`index`, `other`) and `standing_timeline`
(`index`, `snapshots`) return `{version, added, removed}` feeds, and `query_history` (`snapshot`, `query`,
`params`, `since`, `max_rows`) returns `{columns, spans, stats}`. Integral floats in the rows of an index are `$float`
tags, `Float64` objects in the JavaScript wrapper, so that a feed tells `1.0` from `1` and applies to
the rows read before it.

Measurements: [performance](performance.md#standing-queries-05). Decisions:
[71 and 98](decisions.md).
