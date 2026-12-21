//! A read-only graph query language: a subset of [openCypher](https://opencypher.org/)
//! (the language of Neo4j and the basis of ISO GQL) evaluated on one [`Snapshot`].
//!
//! ```text
//! MATCH (a:City {country: 'JP'})-[r:ROAD]->(b)    patterns: nodes, relationships, directions
//! MATCH (b)-[*1..3]-(c)                           more MATCH clauses join on shared variables
//! WHERE weight(r) < $limit AND b.name STARTS WITH 'O'
//! RETURN a.name AS from, count(*) AS roads, collect(DISTINCT b) AS to
//! ORDER BY roads DESC, from SKIP 0 LIMIT 10
//! ```
//!
//! * **Patterns.** `(v)` matches a node, `(v:Label {key: expr})` one with every label and
//!   property; `-[e]->`, `<-[e]-` and `-[e]-` follow an edge forward, backward or either way
//!   (any direction matches an undirected edge, in both orientations), `-->`, `<--` and `--` are
//!   anonymous, `[e:A|B {key: expr}]` restricts the type and properties, and `[e*min..max]` (`*`,
//!   `*n`, `*n..`, `*..m`) follows `min` to `max` edges, binding `e` to the list of edges. Within
//!   one `MATCH`, an edge is used at most once (Cypher's relationship isomorphism), so variable
//!   lengths enumerate trails. Variables shared between patterns or clauses join them.
//! * **Graph mapping.** Chronograph has no labels or relationship types of its own: a node has
//!   label `L` if its attribute `label` is `L` or its attribute `labels` is a list containing
//!   `L`, and an edge has type `T` if its attribute `type` is `T`. Properties are attributes;
//!   `weight(e)` is the edge weight and `id(n)` the node ID. Query integers are `i64`, so
//!   `weight(e)` is an error for a weight above `2^63 - 1` ([`Snapshot::weight`] reads it). In a
//!   multigraph a relationship is a projected edge, whose properties are its parallel edges.
//! * **Expressions.** Literals (integers, floats, strings, `true`, `false`, `null`, lists, maps),
//!   `$parameters`, `x.key`, `x[i]`, arithmetic (`+ - * / %`, `+` also concatenates strings and
//!   lists), comparisons (`= <> < <= > >=`, chains like `1 < x < 5`), `IN`, `STARTS WITH`,
//!   `ENDS WITH`, `CONTAINS`, `IS [NOT] NULL` (binding tighter than comparisons:
//!   `x IN list IS NULL` is `(x IN list) IS NULL`), and `AND`, `OR`, `XOR`, `NOT` with
//!   three-valued logic: comparisons involving `null` are `null`, and `WHERE` keeps only rows
//!   where the condition is `true`. Numbers compare by their exact values (`1 = 1.0`, even beyond
//!   `2^53`).
//! * **Functions.** `id`, `weight`, `startNode`, `endNode`, `type`, `labels`, `properties`, `keys`,
//!   `degree`, `in_degree`, `out_degree`, `size`, `length`, `head`, `last`, `tail`, `reverse`,
//!   `range`, `coalesce`, `abs`, `sign`, `ceil`, `floor`, `round`, `sqrt`, `exp`, `log`,
//!   `toInteger`, `toFloat`, `toString`, `toLower`, `toUpper`, `trim` (names are
//!   case-insensitive), and the aggregates `count(*)`, `count`, `sum`, `avg`, `min`, `max` and
//!   `collect`, optionally with `DISTINCT`. Items of `RETURN` without aggregates group the rows,
//!   and outside its aggregates an item that aggregates may read only these grouping keys.
//!   Functions return `null` for a `null` argument (except the aggregates, `coalesce` and
//!   `range`); `toInteger` and `toFloat` return `null` for a value they cannot convert, while
//!   the other functions reject arguments of a type they do not take, and `range` returns at
//!   most 10,000,000 values.
//! * **Results.** `RETURN` items are named by their `AS` alias or their text (the names must be
//!   distinct); `RETURN *` returns every variable. Nodes are returned as their IDs, edges as
//!   `[u, v]` lists (`u` the tail; the smaller ID first if undirected), variable-length
//!   relationships as lists of edges. Without `ORDER BY` the order is deterministic: nodes and
//!   neighbors in ID order, groups in order of first appearance. `ORDER BY` sorts maps, lists,
//!   strings, booleans, numbers, then `null`; after aggregation or `DISTINCT` it reads only the
//!   returned columns (by name, or as expressions equal to `RETURN` items) and aggregates.
//!   `SKIP` and `LIMIT` are evaluated before matching; without `ORDER BY`, `DISTINCT` or
//!   aggregates the search stops once the page is complete, and only the rows of the page are
//!   kept and evaluated by `RETURN`.
//!
//! Queries are read-only: `CREATE`, `SET`, `DELETE`, `MERGE`, `WITH`, `UNWIND` and
//! `OPTIONAL MATCH` are rejected with a syntax error. Syntax errors are
//! [`Error::QuerySyntax`](crate::Error::QuerySyntax) with the byte offset of the problem; errors
//! while running (an unknown variable or function, a missing parameter, two columns with the
//! same name, a type error, an integer overflow) are `InvalidArgument`.
//!
//! ```
//! use std::collections::BTreeMap;
//! use chronograph_core::{Graph, Value, query};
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
//! # Ok::<(), chronograph_core::Error>(())
//! ```

mod exec;
mod syntax;

use std::collections::BTreeMap;

use crate::attrs::Value;
use crate::error::Result;
use crate::graph::Snapshot;

/// The result of [`query`]: column names and rows of values (nodes as IDs, edges as `[u, v]`
/// lists, `Value::Null` for null).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryResult {
    /// Column names, from the `AS` aliases or the item texts.
    pub columns: Vec<String>,
    /// One vector of values per row, in column order.
    pub rows: Vec<Vec<Value>>,
}

/// Runs a query (see the [module documentation](self)) on `snapshot` with `params` for
/// `$name` references. `QuerySyntax` for malformed text; `InvalidArgument` for errors while
/// running. Reads only `snapshot`, so the same query on another version is time travel.
pub fn query(
    snapshot: &Snapshot,
    text: &str,
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult> {
    let parsed = syntax::parse(text)?;
    exec::run(snapshot, &parsed, params)
}
