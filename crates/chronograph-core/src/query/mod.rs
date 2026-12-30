//! A graph query language: a subset of [openCypher](https://opencypher.org/) (the language of
//! Neo4j and the basis of ISO GQL). [`query`] reads one [`Snapshot`]; [`execute`] runs a
//! statement that may also change a [`Graph`] workspace.
//!
//! ```text
//! MATCH (a:City {country: 'JP'})-[r:ROAD]->(b)    patterns: nodes, relationships, directions
//! MATCH (b)-[*1..3]-(c)                           more MATCH clauses join on shared variables
//! OPTIONAL MATCH (c)-[:PORT]->(p)                 null when nothing matches
//! WHERE weight(r) < $limit AND b.name STARTS WITH 'O'
//! WITH a, count(*) AS roads, collect(DISTINCT b) AS to   project, aggregate and filter
//! WHERE roads > 1
//! UNWIND to AS city                               one row per list element
//! RETURN a.name AS from, roads, city ORDER BY roads DESC, from SKIP 0 LIMIT 10
//! UNION RETURN 'none', 0, null                    the rows of several queries
//! ```
//!
//! * **Patterns.** `(v)` matches a node, `(v:Label {key: expr})` one with every label and
//!   property; `-[e]->`, `<-[e]-` and `-[e]-` follow an edge forward, backward or either way
//!   (any direction matches an undirected edge, in both orientations), `-->`, `<--` and `--` are
//!   anonymous, `[e:A|B {key: expr}]` restricts the type and properties, and `[e*min..max]` (`*`,
//!   `*n`, `*n..`, `*..m`) follows `min` to `max` edges, binding `e` to the list of edges. Within
//!   one `MATCH`, an edge is used at most once (Cypher's relationship isomorphism), so variable
//!   lengths enumerate trails. Variables shared between patterns or clauses join them.
//!   `p = pattern` names the path of a match. `shortestPath((a)-[*]->(b))` and
//!   `allShortestPaths(...)` in `MATCH` match one or all of the shortest paths between two nodes,
//!   over one relationship pattern with a least length of 0 or 1; `WHERE` filters what they gave.
//! * **Graph mapping.** Chronograph has no labels or relationship types of its own: a node has
//!   label `L` if its attribute `label` is `L` or its attribute `labels` is a list containing
//!   `L`, and an edge has type `T` if its attribute `type` is `T`. Properties are attributes;
//!   `weight(e)` is the edge weight and `id(n)` the node ID. Query integers are `i64`, so
//!   `weight(e)` is an error for a weight above `2^63 - 1` ([`Snapshot::weight`] reads it). In a
//!   multigraph a relationship is a projected edge, whose properties are its parallel edges.
//! * **Clauses.** `MATCH` and `OPTIONAL MATCH` (which keeps a row whose pattern has no match,
//!   with its new variables null), each with `WHERE`; `UNWIND list AS x`; `WITH` (a projection
//!   like `RETURN`, after which only its items are in scope, with `ORDER BY`, `SKIP`, `LIMIT` and
//!   then `WHERE`); `RETURN`; and `UNION` or `UNION ALL` between queries with the same columns.
//! * **Expressions.** Literals (integers, floats, strings, `true`, `false`, `null`, lists, maps),
//!   `$parameters`, `x.key`, `x[i]`, `x[from..to]`, arithmetic (`+ - * / % ^`, `+` also
//!   concatenates strings and lists), comparisons (`= <> < <= > >=`, chains like `1 < x < 5`),
//!   `IN`, `STARTS WITH`, `ENDS WITH`, `CONTAINS`, `IS [NOT] NULL` (binding tighter than
//!   comparisons: `x IN list IS NULL` is `(x IN list) IS NULL`), label tests `n:Label` (`r:TYPE`), and
//!   `AND`, `OR`, `XOR`, `NOT` with three-valued logic: comparisons involving `null` are `null`,
//!   and `WHERE` keeps only rows where the condition is `true`. Numbers compare by their exact
//!   values (`1 = 1.0`, even beyond `2^53`). `CASE` (simple and searched), list comprehensions
//!   `[x IN list WHERE p | e]`, the quantifiers `all`, `any`, `none` and `single`, and pattern
//!   predicates, true when the pattern (or query) has a result for the row: `(a)-->(b)` in
//!   `WHERE` (of a clause, a comprehension or a quantifier) and `exists((a)-->(b))` anywhere
//!   (both over bound variables only), and `EXISTS { MATCH ... }` and `COUNT { MATCH ... }` subqueries,
//!   which may be a `UNION`. `EXISTS`, and `COUNT` compared with a number, stop when the answer is certain. A pattern
//!   comprehension `[(a)-->(b) WHERE p | e]` lists `e` for every match. They read the
//!   variables of the row and of the comprehensions around them.
//! * **Functions.** `id`, `weight`, `startNode`, `endNode`, `type`, `labels`, `properties`, `keys`,
//!   `degree`, `in_degree`, `out_degree`, `nodes`, `relationships`, `size`, `length`, `head`, `last`, `tail`, `reverse`,
//!   `range`, `coalesce`, `abs`, `sign`, `ceil`, `floor`, `round`, `sqrt`, `exp`, `log`,
//!   `log10`, `sin`, `cos`, `tan`, `cot`, `asin`, `acos`, `atan`, `atan2`, `degrees`, `radians`,
//!   `haversin`, `pi`, `e`, `substring`, `left`, `right`, `replace`, `split`, `toInteger`,
//!   `toFloat`, `toString`, `toBoolean`, `toLower`, `toUpper`, `trim`, `ltrim`, `rtrim` (names are
//!   case-insensitive), and the aggregates `count(*)`, `count`, `sum`, `avg`, `min`, `max`,
//!   `collect`, `stDev`, `stDevP`, `percentileDisc` and `percentileCont`, optionally with `DISTINCT`. Items of `RETURN` and `WITH` without aggregates group
//!   the rows, and outside its aggregates an item that aggregates may read only these grouping
//!   keys. Aggregates are allowed in those items and in `ORDER BY` only, and not in each other;
//!   their arguments read the rows before the projection. `avg` is the float nearest to the
//!   exact mean. Functions return `null` for a `null` argument (except the aggregates, `coalesce`
//!   and `range`); `toInteger` and `toFloat` return `null` for a value they cannot convert
//!   (`toInteger` truncates the decimal digits of a string), while the other functions reject
//!   arguments of a type they do not take, and `range` returns at most 10,000,000 values.
//! * **Results.** `RETURN` items are named by their `AS` alias or their text (the names must be
//!   distinct); `RETURN *` returns every variable. Nodes are returned as their IDs, edges as
//!   `[u, v]` lists (`u` the tail; the smaller ID first if undirected), variable-length
//!   relationships as lists of edges, paths as maps of their `nodes` and `relationships`. Without `ORDER BY` the order is deterministic: nodes and
//!   neighbors in ID order, groups in order of first appearance, the parts of a `UNION` in
//!   order. `ORDER BY` sorts maps, nodes, edges, lists, paths, strings, booleans, numbers, then `null`; after
//!   aggregation or `DISTINCT` it reads only the projected columns (by name, or as expressions
//!   equal to items) and aggregates. `SKIP` and `LIMIT` are evaluated before matching; without
//!   `ORDER BY`, `DISTINCT` or aggregates the search stops once the page is complete, and only
//!   the rows of the page are kept and evaluated by `RETURN` (or `WITH`).
//!
//! [`query`] is read-only: `CREATE`, `MERGE`, `SET`, `REMOVE`, `DELETE` and `FOREACH` are syntax
//! errors that point to [`execute`]. Syntax errors are
//! [`Error::QuerySyntax`] with the byte offset of the problem; errors
//! while running (an unknown variable or function, a missing parameter, two columns with the
//! same name, a type error, an integer overflow) are `InvalidArgument`.
//!
//! # Changing a workspace
//!
//! [`execute`] runs a statement on a [`Graph`] workspace and returns its rows with
//! [`UpdateCounters`]. Its clauses that change the graph follow the revised semantics of
//! Green et al. (*Updating Graph Databases with Cypher*, PVLDB 12(12), 2019): each clause reads
//! the graph that the clauses before it left, and
//!
//! * `CREATE` creates its pattern for each row in turn: the new nodes first, in pattern order,
//!   then the relationships. A relationship needs exactly one type and a direction.
//! * `MERGE pattern [ON CREATE SET ...] [ON MATCH SET ...]` works row by row, in the order of
//!   the rows: a row binds every match of the pattern in the graph as the earlier rows left it,
//!   and creates the pattern (like `CREATE`) where there is none. `ON MATCH SET` applies to the
//!   matches of a row, `ON CREATE SET` to what the row created, each atomically. Where `MERGE`
//!   would create what its pattern cannot match, it is an error: a property that is null or NaN or
//!   holds one of them (they equal nothing, not even themselves), one with two different values, or a
//!   list `labels` without a label of the pattern. A property of the pattern that uses a degree
//!   function, a pattern, `EXISTS` or `COUNT { ... }` is an error whatever the graph, because creating the pattern
//!   can change its value; compute it before the clause or set it with `ON CREATE SET`.
//! * `SET` (`x.key = v`, `x = map`, `x += map`, `n:Label`) is atomic: every item is evaluated
//!   for every row on the graph before the clause, then all changes apply at once, so
//!   `SET a.x = b.x, b.x = a.x` swaps. Two different values for the same property are an error
//!   (assigning one value twice is not). Setting a property to null removes it; `x = map` also
//!   sets every property that the map does not name to null, whether or not `x` has it.
//! * `REMOVE` (`x.key`, `n:Label`) applies its removals at once.
//! * `DELETE` deletes the nodes and relationships it names, or those in the lists it names, at
//!   once; a node that keeps a relationship the clause does not delete is an error, unless the
//!   clause is `DETACH DELETE`, which deletes the node's relationships too. Afterwards every
//!   reference to a deleted element in the rows (in lists and maps too) is null. Null targets are
//!   ignored.
//! * `FOREACH (x IN list | clauses)` runs its clauses (which change the graph) once per element
//!   of each row's list, in order. What an iteration deletes is null in everything after it.
//!
//! The model maps as for reading, with these rules for writes:
//!
//! * **Node IDs.** A created node gets the decimal string of a counter that starts at the
//!   number of nodes of the workspace when the statement starts and skips the IDs of the nodes
//!   it had then and of the nodes the statement created (an ID is never reused within a
//!   statement). `RETURN id(n)` reports it.
//! * **Labels** that a statement adds go to the `labels` list attribute (created when missing;
//!   an error if it is not a list); removing a label also clears a `label` attribute equal to
//!   it. **Types** are the `type` attribute of a created relationship.
//! * **Weights.** The property `weight` of a relationship pattern in `CREATE` and `MERGE` (to
//!   match, too), and of a relationship in `SET`, is the edge weight, a nonnegative integer
//!   (default 1); it is not stored as an attribute and cannot be removed. `SET r = s` of two
//!   relationships copies neither the type nor the weight. Weights above `2^63 - 1` need the
//!   typed workspace API.
//! * **Edges.** A simple graph holds one edge per pair, so creating an existing edge is
//!   `EdgeExists`. In a multigraph `CREATE` adds a parallel edge with the key
//!   [`Graph::add_parallel_edge`] would pick; its relationships are projected edges, so `SET` and
//!   `REMOVE` on relationships and `MERGE` of relationships raise `RequiresSimpleGraph`, and
//!   `DELETE` of a relationship deletes every parallel edge between the pair.
//! * **Values.** Properties take attribute values (no nodes or relationships, nested at most
//!   [`crate::MAX_VALUE_DEPTH`] levels); nulls are not stored.
//!
//! A statement is **atomic** and **deterministic**: it runs on a working copy of the
//! workspace (the workspace's state is shared, not copied) and its changes are applied, in one
//! transaction, only after it succeeded, so an error leaves the workspace and its pending
//! changes untouched and interns no node ID. Rows are processed in their deterministic order,
//! so the same statement on the same graph gives the same rows, IDs and changes.
//!
//! ```
//! use std::collections::BTreeMap;
//! use chronograph_core::{Graph, Value, execute, query};
//!
//! let mut g = Graph::directed();
//! g.add_nodes(["Tokyo", "Nagoya", "Osaka"])?;
//! g.add_edges([("Tokyo", "Nagoya", 3), ("Nagoya", "Osaka", 2), ("Tokyo", "Osaka", 9)])?;
//! let s = g.commit("network");
//! let params = BTreeMap::from([("limit".to_string(), Value::Int(5))]);
//! let r = query(&s, "MATCH (a)-[e]->(b) WHERE weight(e) < $limit RETURN a, b ORDER BY a", &params)?;
//! assert_eq!(r.columns, ["a", "b"]);
//! assert_eq!(r.rows, [
//!     vec![Value::from("Nagoya"), Value::from("Osaka")],
//!     vec![Value::from("Tokyo"), Value::from("Nagoya")],
//! ]);
//!
//! let mut w = s.branch();
//! let done = execute(
//!     &mut w,
//!     "MATCH (a) WHERE id(a) = 'Osaka' CREATE (a)-[:FERRY {weight: 7}]->(p:Port {name: 'Kobe'}) RETURN id(p)",
//!     &BTreeMap::new(),
//! )?;
//! assert_eq!(done.rows, [vec![Value::from("3")]]);
//! assert_eq!((done.counters.nodes_created, done.counters.edges_created), (1, 1));
//! assert_eq!(w.weight("Osaka", "3")?, 7);
//! # Ok::<(), chronograph_core::Error>(())
//! ```
//!
//! # Structure
//!
//! A statement is parsed (`syntax`) into clauses and expressions, then planned (`exec`): every
//! clause becomes an operator over rows of variable slots, the variables of each segment
//! between two projections get their slots, and every variable, parameter and call is checked
//! before anything runs. The pattern matcher (`matcher`) binds one clause's patterns in a row by
//! a depth-first search that starts from the nodes it is given and the edges next to bound
//! nodes, and gives one complete binding after the other; reading operators stream rows, one
//! row through all of them before the next, so a `LIMIT` stops the search, while projections
//! that need every row (`ORDER BY`, `DISTINCT`, aggregates) and the clauses that change the graph
//! (`update`) collect all rows first. Where a pattern starts at a node that is not bound, the
//! search takes the nodes that its checks ask for from the symbol table or an index (`seek`), and
//! every node only without such a check. The indexes, of labels and of the values of
//! attributes, are persistent trees that the first statement to use one builds and that then
//! follow the versions (`crate::lookup`). [`explain`] shows these choices, made by the same code.
//!
//! Expressions (`eval`) and the matcher read the graph only through a small trait (`view`),
//! implemented by the content of a version or a workspace and by the working copy of [`execute`]
//! (`store`), which keeps the created, deleted and changed elements beside the workspace and
//! applies them at the end. The content is read as it is, by node handles, until a statement has
//! followed the relationships of so many nodes that building the dense adjacency costs less; the
//! statement then starts over on that, with the same result.
//!
//! **Stack.** Only nesting takes stack: a statement nests at most 128 levels (parentheses,
//! lists, calls, subqueries, `FOREACH`, `NOT`, signs, `.key` and the like), and so do the lists
//! and maps it builds. The matcher and the operators keep stacks of their own, and operators of
//! one precedence form one node of the syntax tree, so the numbers of clauses, of steps in a
//! pattern and of operands in `a AND b AND ...` are not limited.

mod analysis;
mod eval;
mod exec;
mod explain;
mod links;
mod lists;
mod matcher;
mod seek;
pub mod standing;
mod store;
mod syntax;
mod update;
mod value;
mod view;

pub use crate::plan::{PlanStep, QueryPlan};
pub use explain::{ExplainOptions, explain, explain_with};
pub use standing::{HistoryStats, QueryHistory, RowSpan, query_history, query_history_with};
pub use standing::{QueryChanges, StandingOptions, StandingQuery, StandingStats, standing_query};
pub(crate) use value::{cmp_values, value_prefix};

/// The order of attribute values as an `ORDER BY` has it, for tests.
#[cfg(test)]
pub(crate) fn cmp_total_of(a: &Value, b: &Value) -> std::cmp::Ordering {
    value::cmp_total(&value::V::from_value(a), &value::V::from_value(b))
}

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::attrs::Value;
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};

/// The result of [`query`]: column names and rows of values (nodes as IDs, edges as `[u, v]`
/// lists, `Value::Null` for null).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryResult {
    /// Column names, from the `AS` aliases or the item texts.
    pub columns: Vec<String>,
    /// One vector of values per row, in column order.
    pub rows: Vec<Vec<Value>>,
}

/// What a column holds in every row, alone or in lists, or null (see [`column_kinds`]).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnKind {
    /// Nodes: their IDs.
    Node,
    /// Relationships: `[u, v]`.
    Relationship,
}

/// What a statement run by [`execute`] did. Elements count once each; a property or label
/// counts when the clause changed it (writing a property's current value, or adding a label
/// a node has, does not count).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdateCounters {
    /// Nodes created by `CREATE` and `MERGE`.
    pub nodes_created: u64,
    /// Nodes deleted by `DELETE` and `DETACH DELETE`.
    pub nodes_deleted: u64,
    /// Relationships created (parallel edges in a multigraph).
    pub edges_created: u64,
    /// Relationships deleted, those `DETACH DELETE` removes included (parallel edges in a
    /// multigraph).
    pub edges_deleted: u64,
    /// Properties written by `CREATE`, `MERGE` and `SET` (a relationship's weight included)
    /// and removed by `SET` and `REMOVE`.
    pub properties_set: u64,
    /// Labels added to nodes by `CREATE`, `MERGE` and `SET`.
    pub labels_added: u64,
    /// Labels removed from nodes by `REMOVE`.
    pub labels_removed: u64,
}

/// The result of [`execute`]: the rows of its `RETURN` (none without one) and what it changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecuteResult {
    /// Column names, from the `AS` aliases or the item texts (empty without `RETURN`).
    pub columns: Vec<String>,
    /// One vector of values per row, in column order.
    pub rows: Vec<Vec<Value>>,
    /// What the statement changed.
    pub counters: UpdateCounters,
}

/// `params` by their names in a statement, where a name may be given with its sign (`$a`), but not with two.
/// Refuses parameters that nest deeper than the lists and maps a statement can build, so that everything
/// that walks a value has a bounded depth.
fn named_params(params: &BTreeMap<String, Value>) -> Result<Cow<'_, BTreeMap<String, Value>>> {
    let limit = syntax::MAX_DEPTH;
    let bare = |name: &String| name.strip_prefix('$').unwrap_or(name).to_owned();
    if let Some((name, _)) = params.iter().find(|(_, value)| value.depth() > limit) {
        return Err(value::err(format!(
            "parameter ${} is nested more than {limit} levels deep",
            bare(name)
        )));
    }
    if !params.keys().any(|name| name.starts_with('$')) {
        return Ok(Cow::Borrowed(params));
    }
    let mut named = BTreeMap::new();
    for (name, value) in params {
        let name = bare(name);
        if name.starts_with('$') {
            return Err(value::err(format!(
                "${name} is not the name of a parameter"
            )));
        }
        if named.contains_key(&name) {
            return Err(value::err(format!("parameter ${name} is bound twice")));
        }
        named.insert(name, value.clone());
    }
    Ok(Cow::Owned(named))
}

/// Limits for a Cypher query or statement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueryOptions {
    /// Maximum rows per step, including intermediate rows and variable-length paths.
    /// `None` imposes no limit. Rows not needed because the search stops early do not count.
    pub max_rows: Option<u64>,
}

impl QueryOptions {
    #[inline]
    fn check(self, rows: u64, clause: &str) -> Result<()> {
        if let Some(limit) = self.max_rows
            && rows > limit
        {
            return Err(Error::LimitExceeded(format!(
                "{clause} exceeded max_rows={limit}"
            )));
        }
        Ok(())
    }
}

/// Runs a query (see the [module documentation](self)) on `snapshot` with `params` for
/// `$name` references (by `name` or `$name`). `QuerySyntax` for malformed text, and for clauses that change the graph
/// (run those with [`execute`]); `InvalidArgument` for errors while running. Reads only
/// `snapshot`, so the same query on another version is time travel.
pub fn query(
    snapshot: &Snapshot,
    text: &str,
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult> {
    query_with(snapshot, text, params, &QueryOptions::default())
}

/// Like [`query`], returning `LimitExceeded` if a step exceeds [`QueryOptions::max_rows`].
pub fn query_with(
    snapshot: &Snapshot,
    text: &str,
    params: &BTreeMap<String, Value>,
    options: &QueryOptions,
) -> Result<QueryResult> {
    let params = named_params(params)?;
    let parsed = syntax::parse(text, true)?;
    Ok(exec::run_counted_with(snapshot, &parsed, &params, options)?.0)
}

/// What each column of the result of a statement holds, as far as the statement says so. (In the
/// rows, a node is a string and a relationship a list like others. Hidden: this is for the
/// WebAssembly binding, whose callers draw the graph beside the rows.)
#[doc(hidden)]
pub fn column_kinds(
    text: &str,
    params: &BTreeMap<String, Value>,
) -> Result<Vec<Option<ColumnKind>>> {
    let parsed = syntax::parse(text, false)?;
    let params = named_params(params)?;
    Ok(exec::plan(&parsed, &params, QueryOptions::default())?.column_kinds)
}

/// Runs a statement (see [Changing a workspace](self#changing-a-workspace)) on the workspace
/// `graph` with `params` for `$name` references and returns its rows and counters. The
/// changes join the workspace's pending changes (commit them with [`Graph::commit`]); on any
/// error the workspace is unchanged. Errors: `QuerySyntax` for malformed text;
/// `InvalidArgument` for errors while running (including conflicting `SET`s and deleting a node
/// that keeps relationships); `EdgeExists` for creating an edge a simple graph has;
/// `RequiresSimpleGraph` for relationship updates on a multigraph; `CapacityExceeded`.
pub fn execute(
    graph: &mut Graph,
    text: &str,
    params: &BTreeMap<String, Value>,
) -> Result<ExecuteResult> {
    execute_with(graph, text, params, &QueryOptions::default())
}

/// Like [`execute`], leaving the workspace unchanged also on `LimitExceeded`.
pub fn execute_with(
    graph: &mut Graph,
    text: &str,
    params: &BTreeMap<String, Value>,
    options: &QueryOptions,
) -> Result<ExecuteResult> {
    execute_after_with(graph, text, params, options, Ok)
}

/// [`execute`], which changes the workspace only after `prepare` has made of the result what the caller
/// wants. If that fails or does not return, the workspace is unchanged. (Hidden: for the Python
/// binding, where making the objects of the rows can take long and can be interrupted.)
#[doc(hidden)]
pub fn execute_after<T, E: From<Error>>(
    graph: &mut Graph,
    text: &str,
    params: &BTreeMap<String, Value>,
    prepare: impl FnOnce(ExecuteResult) -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    execute_after_with(graph, text, params, &QueryOptions::default(), prepare)
}

/// [`execute_after`] with the limits of [`execute_with`].
#[doc(hidden)]
pub fn execute_after_with<T, E: From<Error>>(
    graph: &mut Graph,
    text: &str,
    params: &BTreeMap<String, Value>,
    options: &QueryOptions,
    prepare: impl FnOnce(ExecuteResult) -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let params = &*named_params(params)?;
    let parsed = syntax::parse(text, false)?;
    let mut program = exec::plan(&parsed, params, *options)?;
    if graph.is_multigraph() && program.parts.iter().any(update::merges_relationships) {
        return Err(Error::RequiresSimpleGraph.into());
    }
    let reading = program.reading(&graph.lineage, &graph.state, &graph.state.lookups);
    let make = |reading: &_| store::Store::new(graph, reading);
    let (store, results) = exec::on_a_view(&mut program, reading, make, |store, program| {
        update::run(store, program, params)
    });
    store.tell_untyped();
    let results = results?;
    let rows = {
        let cx = eval::Cx {
            view: &store,
            params,
            program: Some(&program),
        };
        exec::combine(&program, results)
            .iter()
            .map(|values| values.iter().map(|v| cx.to_value(v)).collect())
            .collect()
    };
    let result = prepare(ExecuteResult {
        columns: std::mem::take(&mut program.columns),
        rows,
        counters: store.counters,
    })?;
    if store.has_changes() {
        // It takes the store along, because releasing that is part of what can still be stopped.
        graph.transaction(move |g| store.apply(g))?;
    }
    Ok(result)
}
