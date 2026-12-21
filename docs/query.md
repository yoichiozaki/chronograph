# Query language

`cg.query(snapshot, text, params=None)` (Rust `chronograph_core::query`) runs a **read-only
query** written in a subset of [openCypher](https://opencypher.org/), the language of Neo4j and
the basis of ISO GQL, on one snapshot. Because a query reads only the snapshot it is given,
running the same query on `snapshot.as_of(t)` or any other version is time travel.

```python
import chronograph as cg

g = cg.Graph(directed=True)
g.add_node("Tokyo", {"label": "City", "pop": 37})
g.add_node("Osaka", {"labels": ["City", "Port"], "pop": 19})
g.add_node("Fuji", {"label": "Mountain", "height": 3776})
g.add_edge("Tokyo", "Osaka", 500, {"type": "RAIL"})
g.add_edge("Tokyo", "Fuji", 100, {"type": "ROAD"})
g.add_edge("Osaka", "Fuji", 300, {"type": "ROAD"})
japan = g.commit("japan", timestamp=2026)

roads = cg.query(japan, "MATCH (c:City)-[r:ROAD]->(m:Mountain) RETURN c, weight(r) AS km ORDER BY km")
assert roads.columns == ("c", "km")
assert list(roads) == [{"c": "Tokyo", "km": 100}, {"c": "Osaka", "km": 300}]
assert roads.column("c") == ["Tokyo", "Osaka"]

busy = cg.query(
    japan,
    "MATCH (a)-[r]->(b) WHERE weight(r) >= $min RETURN a, count(*) AS out, collect(b) AS to ORDER BY out DESC, a",
    {"min": 200},
)
assert busy.rows == (("Osaka", 1, ["Fuji"]), ("Tokyo", 1, ["Osaka"]))
```

## Clauses

```text
MATCH pattern, pattern, ...   [WHERE condition]     -- zero or more MATCH clauses
RETURN [DISTINCT] item [AS name], ... | *
[ORDER BY expression [ASC | DESC], ...] [SKIP n] [LIMIT n]
```

- Each `MATCH` finds every way to bind its patterns; variables shared between patterns or
  clauses join them, and `WHERE` keeps only the bindings for which the condition is `true`
  (its conjuncts are checked as soon as their variables are bound).
- `RETURN` items without aggregates group the rows when any item aggregates; outside its
  aggregates, an item that aggregates may read only these grouping keys
  (`RETURN n.x, n.x + count(*)` is allowed, `RETURN n.x + count(*)` is an error). `DISTINCT`
  removes duplicate rows. `ORDER BY` may use the column names and the variables of the row;
  after aggregation or `DISTINCT` only the columns are left, so it may use the column names,
  expressions equal to `RETURN` items (`RETURN DISTINCT n ORDER BY n.pop`) and, after
  aggregation, aggregates. `SKIP` and `LIMIT` take nonnegative integers (literals or parameters;
  like variable-length bounds they are 64-bit on every platform, WebAssembly included). Without
  `MATCH`, `RETURN` evaluates once (`RETURN 1 + 2`).
- Queries are read-only: `CREATE`, `SET`, `DELETE`, `MERGE`, `WITH`, `UNWIND` and
  `OPTIONAL MATCH` are rejected. `//` and `/* */` comments are allowed.

## Patterns

| Pattern | Matches |
|---|---|
| `(n)`, `()` | any node, bound to `n` or anonymous |
| `(n:City)`, `(n:City:Port)` | nodes with every label: the `label` attribute equals it or the `labels` list attribute contains it |
| `(n {pop: 37, name: $name})` | nodes whose attributes equal the values |
| `(a)-[r]->(b)`, `(a)<-[r]-(b)`, `(a)-[r]-(b)` | an edge followed forward, backward or either way; on an undirected graph every direction matches each edge in both orientations |
| `-->`, `<--`, `--` | the same without a variable |
| `[r:ROAD]`, `[r:ROAD\|RAIL]`, `[r {lanes: 2}]` | edges whose `type` attribute is one of the types, and whose attributes equal the values |
| `[p*]`, `[p*2]`, `[p*1..3]`, `[p*..4]`, `[p*0..]` | 1 or more, exactly 2, 1 to 3, up to 4, 0 or more edges; `p` is the list of edges |

Within one `MATCH`, an edge is used at most once (openCypher's relationship isomorphism), so
variable-length patterns enumerate trails and `(a)-->(b)-->(c)-->(a)` finds each directed
triangle once per starting node. A pattern variable reused in a later `MATCH` joins on its
value; edges may then repeat. In a [multigraph](semantics.md#multigraphs) an edge is a projected
edge whose attributes are its parallel edges.

```python
two_hops = cg.query(japan, "MATCH (a {pop: 37})-[p*2]->(b) RETURN p, b")
assert two_hops.rows == (([["Tokyo", "Osaka"], ["Osaka", "Fuji"]], "Fuji"),)
before = japan.as_of(2026)
assert before is not None and cg.query(before, "MATCH (n:Port) RETURN n").value() == "Osaka"
```

## Expressions

- **Literals**: integers, floats, strings in single or double quotes (with `\n`, `\t`, `\\`,
  `\'`, `\"`, `\uXXXX` escapes), `true`, `false`, `null`, lists `[1, 2]` and maps `{k: 1}`.
  `$name` is a parameter from `params` (any attribute value, or `None`).
- **Access**: `n.key` and `r.key` read attributes (`null` if absent), `m.key` reads a map,
  `list[i]` an element (negative from the end; `null` out of range).
- **Operators** by precedence: `OR`, `XOR`, `AND`, `NOT`, comparisons (`=`, `<>` or `!=`, `<`,
  `<=`, `>`, `>=`; `1 < x < 5` chains), the predicates `IN`, `STARTS WITH`, `ENDS WITH`,
  `CONTAINS` and `IS [NOT] NULL` (applied left to right, as in openCypher: `x IN list IS NULL`
  is `(x IN list) IS NULL` and `a = x IN list` is `a = (x IN list)`), `+` and `-`, `*`, `/` and
  `%`, unary `-`. Integer arithmetic is exact and checked (overflow and division by zero are
  errors; `/` truncates); `+` also concatenates strings (with numbers and booleans as text) and
  lists.
- **Null and logic**: comparisons involving `null` are `null`, `AND`/`OR`/`XOR`/`NOT` use
  three-valued logic, `x IN list` is `null` if `x` is not found but the list contains `null`, and
  `WHERE` keeps only `true`. Numbers compare by their exact values across integers and floats
  (`1 = 1.0`, `9223372036854775807 < 9223372036854775808.0`); values of different types are
  unequal and unordered (`null` for `<`). NaN equals no number and is ordered with none: `=`,
  `<`, `<=`, `>` and `>=` between NaN and a number are `false` (`ORDER BY` sorts NaN after
  every number). Lists compare element by element: the first pair that is not equal decides, a
  pair that cannot be compared makes the result `null` (`[1, null] < [1, 2]` is `null`,
  `[1, 2] >= [3, null]` is `false`), and after an equal prefix the shorter list is smaller.
- **Ordering** (`ORDER BY`, `min`, `max`, grouping, `DISTINCT`): maps, nodes, edges, lists,
  strings (UTF-8 byte order), booleans, numbers, then `null`; descending reverses it.

| Functions | |
|---|---|
| `id(x)` | the ID of a node; `[u, v]` for a relationship |
| `weight(r)`, `startNode(r)`, `endNode(r)`, `type(r)` | of a relationship: its weight (a signed integer, see below); endpoints; the `type` attribute |
| `labels(n)`, `degree(n)`, `in_degree(n)`, `out_degree(n)` | of a node: its labels; neighbors (in plus out if directed) |
| `properties(x)`, `keys(x)` | of a node, a relationship or a map: attributes as a map; attribute names |
| `size(x)`, `length(x)` | the elements of a list, the characters of a string or the entries of a map |
| `head(l)`, `last(l)`, `tail(l)` | of a list: the first or last element (`null` if empty); all elements but the first |
| `reverse(x)` | a list or a string, reversed |
| `range(a, b[, step])` | a list of integers (see below) |
| `coalesce(x, ...)` | the first argument that is not `null` |
| `abs`, `sign`, `ceil`, `floor`, `round`, `sqrt`, `exp`, `log` | of a number: `abs` keeps its type, `sign` is an integer, the others are floats |
| `toInteger`, `toFloat`, `toString`, `toLower`, `toUpper`, `trim` | conversions (see below for which return `null` and which raise) |
| `count(*)`, `count(x)`, `sum`, `avg`, `min`, `max`, `collect` | aggregates (`DISTINCT` allowed: `count(DISTINCT x)`, but not `count(DISTINCT *)`), ignoring `null` |

Function names are case-insensitive. `range(a, b, step)` lists `a`, `a + step`, ... as far as
`b` inclusive (`step` defaults to 1 and must not be 0); it is empty when `b` lies behind `a` in
the direction of `step` (`range(2, 1)` and `range(1, 2, -1)` are `[]`). Its arguments must be
integers (`null` is an error too), and a range of more than 10,000,000 values is an error. `sum`
adds integers exactly (an integer result outside 64 bits is an error) and returns a float when
any value is a float; `avg` returns a float computed from the exact integer total (`avg` of
`2^62 + 1` and `-2^62` is `0.5`) and never overflows on finite values. A global aggregate over
no rows returns one row (`count(*) = 0`, `sum = 0`, `avg`, `min`, `max = null`, `collect = []`).

Query integers are signed 64-bit (`-2**63` to `2**63 - 1`; a larger literal is a syntax error),
like integer attributes, but edge weights are unsigned 64-bit (up to `2**64 - 1`). `weight(r)`
returns weights up to `2**63 - 1` and raises `InvalidValueError` ("weight() above 2**63 - 1")
for larger ones; read those with `Snapshot.weight(u, v)` (Rust `Snapshot::weight`), which
returns every weight exactly.

Apart from the aggregates, `coalesce` and `range`, every function returns `null` for a `null`
argument. Only `toInteger` and `toFloat` return `null` for a value they cannot convert; every
other function raises `InvalidValueError` for an argument of a type it does not take
(`size(5)`, `head('abc')`, `trim(2)`), and `abs` of `-2**63` overflows.

| Conversion | Converts | Returns `null` for | Raises for |
|---|---|---|---|
| `toInteger(x)` | integers; floats, truncated toward zero, and numeric strings (`' 42 '`, `'4.7'`, `'1e3'`) whose integer part fits in 64 bits; `true` and `false` to 1 and 0 | `null`, NaN, infinities, floats and strings out of range or not numeric, lists, maps, nodes, relationships | nothing |
| `toFloat(x)` | integers (to the nearest float), floats, numeric strings (`' 2.5 '`, `'nan'`, `'inf'`) | `null`, booleans, other strings, lists, maps, nodes, relationships | nothing |
| `toString(x)` | strings, integers, floats (`'1.0'`, `'1e20'`, `'NaN'`), booleans, nodes (their ID) | `null` | lists, maps, relationships |
| `toLower(x)`, `toUpper(x)`, `trim(x)` | strings | `null` | every other type |

```python
w = cg.Graph(directed=True)
w.add_nodes(["u", "v", "x"])
w.add_edge("u", "v", 2**63 - 1)
w.add_edge("v", "x", 2**63)
heavy = w.commit("weights")
assert cg.query(heavy, "MATCH (a)-[r]->() WHERE id(a) = 'u' RETURN weight(r)").value() == 2**63 - 1
assert heavy.weight("v", "x") == 2**63
converted = cg.query(heavy, "RETURN toInteger('4.7'), toInteger('x'), toFloat(true), toString(1.0), trim(null)")
assert converted.rows == ((4, None, None, "1.0", None),)
for text in [
    "MATCH (a)-[r]->() WHERE id(a) = 'v' RETURN weight(r)",
    "RETURN toString([1, 2])",
    "RETURN trim(2)",
    "RETURN range(1, 10000001)",
]:
    try:
        cg.query(heavy, text)
        raise AssertionError(f"{text} should raise")
    except cg.InvalidValueError:
        pass
```

## Results and errors

`query` returns a `QueryResult` with `columns` (the `AS` names, otherwise the item texts as
written, without a comment or `;` that follows them; the names must be distinct, so
`RETURN n.x, n.x` needs an `AS` on one item) and `rows`; iterating yields `{column: value}`
dicts, `column(name)` one column and `value()` the single value of a one-by-one result. Nodes are
returned as IDs, edges as `[u, v]` lists (the tail first; the smaller ID first if undirected),
variable-length relationships as lists of edges.
Without `ORDER BY` rows come in a deterministic order: nodes and neighbors in ID order (an
undirected pattern on a directed graph merges outgoing and incoming arcs by neighbor ID, the
outgoing arc first when both exist), groups in order of first appearance.

```python
try:
    cg.query(japan, "MATCH (a RETURN a")
except cg.QuerySyntaxError as exc:
    assert exc.position == 9
try:
    cg.query(japan, "RETURN $missing")
except cg.InvalidValueError as exc:
    assert "missing parameter" in str(exc)
```

`QuerySyntaxError` (an `InvalidValueError`) reports malformed text with the character
`position`; errors while running (unknown variables or functions, missing parameters, two
columns with the same name, type errors, overflow, a weight above `2**63 - 1`, a non-boolean
`WHERE`) raise `InvalidValueError`. Unknown variables and functions, calls with a wrong number of arguments (or a
`*` or `DISTINCT` the function does not take), missing parameters, duplicate column names and
misplaced aggregates are reported whether or not any row matches, so a query that works on an
empty snapshot is valid; type errors and overflow are found when a row reaches the expression. Rust returns `Error::QuerySyntax { message, position }` (a byte offset) and
`Error::InvalidArgument`.

`SKIP` and `LIMIT` are evaluated before matching. Without `ORDER BY`, `DISTINCT` or aggregates,
only the rows of the page reach `RETURN` and the search stops once the page is complete: the
skipped rows are found (their `WHERE` conditions are checked) but not kept or evaluated by
`RETURN`, and the rows after the page are not looked for. So `MATCH (n) RETURN 1 / n.d LIMIT 1`
returns the first node's value even if a later node has `d = 0`, and its cost does not grow with
the number of matches after the page. `ORDER BY`, `DISTINCT` and aggregates need every row, so
with them every row is found and evaluated before the page is taken.

Evaluation enumerates matches depth first from each candidate start node over the snapshot's
cached adjacency, so cost grows with the number of partial matches: anchor patterns with
selective labels, properties or `WHERE` conditions on early variables, and bound variable-length
patterns. Each row that completes a `MATCH` continues straight into the next one, so only
complete rows are kept, and without `ORDER BY`, `DISTINCT` or aggregates only those of the page.
Extending a variable-length trail by one edge takes constant time; a relationship
variable on it (`[p*1..5]`) also copies the trail into `p` at every match, so leave it out when
only the end nodes matter.
