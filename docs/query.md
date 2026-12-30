# Query language

`cg.query(snapshot, text, params=None, *, max_rows=None)` (Rust `chronograph_core::query`) runs a **read-only
query** written in a subset of [openCypher](https://opencypher.org/), the language of Neo4j and
the basis of ISO GQL, on one snapshot. Because a query reads only the snapshot it is given,
running the same query on `snapshot.as_of(t)` or any other version is time travel.
`cg.execute(graph, text, params=None, *, max_rows=None)` (Rust `chronograph_core::execute`) runs a statement in
the same language that may also create, change and delete nodes and edges, atomically, on a
`Graph` workspace: see [changing a workspace](#changing-a-workspace). A graph database does this too;
what one gains here are [answers that stay up to date](alternatives.md#answers-that-stay-up-to-date) and
[the history of an answer](alternatives.md#since-when).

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
[OPTIONAL] MATCH pattern, pattern, ... [WHERE condition]
UNWIND expression AS name
WITH [DISTINCT] item [AS name], ... | *  [ORDER BY ...] [SKIP n] [LIMIT n] [WHERE condition]
RETURN [DISTINCT] item [AS name], ... | *
[ORDER BY expression [ASC | DESC], ...] [SKIP n] [LIMIT n]
query UNION [ALL] query
```

A query is a sequence of reading clauses that ends with `RETURN`; each clause transforms the
rows of the clauses before it, starting from one empty row.

- Each `MATCH` finds every way to bind its patterns; variables shared between patterns or
  clauses join them, and `WHERE` keeps only the bindings for which the condition is `true`
  (its conjuncts are checked as soon as their variables are bound; one that can raise an error waits
  for those before it, so they can guard it).
- `OPTIONAL MATCH` matches like `MATCH`, but keeps a row for which its patterns (with its
  `WHERE`) have no match, once, with the clause's new variables `null`. A pattern that starts
  from a `null` node matches nothing.
- `UNWIND list AS x` replaces each row by one row per element of `list`, in order; an empty list
  or `null` removes the row, and any other value counts as a list of one element.
- `WITH` projects the rows like `RETURN` (the same items, grouping, `DISTINCT` and `*`), after
  which only its items are in scope; an item other than a variable needs an `AS` name. Its
  `ORDER BY`, `SKIP` and `LIMIT` apply first, then its `WHERE` filters the projected rows. When
  the `WITH` neither aggregates nor uses `DISTINCT`, `ORDER BY` and `WHERE` may also read the
  variables before the projection (openCypher allows this for `ORDER BY`); otherwise they read
  only the projected columns, by name or as expressions equal to items (and after aggregation
  `ORDER BY` may use aggregates).
- `RETURN` items without aggregates group the rows when any item aggregates; outside its
  aggregates, an item that aggregates may read only these grouping keys
  (`RETURN n.x, n.x + count(*)` is allowed, `RETURN n.x + count(*)` is an error). `DISTINCT`
  removes duplicate rows. `ORDER BY` may use the column names and the variables of the row;
  after aggregation or `DISTINCT` only the columns are left, so it may use the column names,
  expressions equal to `RETURN` items (`RETURN DISTINCT n ORDER BY n.pop`) and, after
  aggregation, aggregates. A column hides a variable of the same name, except inside an
  aggregate: that goes through the rows of the group as they were before the projection, so in
  `RETURN m AS n, count(*) ORDER BY sum(n.pop)` it reads the variable `n`, and it cannot read
  columns. `SKIP` and `LIMIT` take nonnegative integers (literals or parameters;
  like variable-length bounds they are 64-bit on every platform, WebAssembly included). Without
  `MATCH`, `RETURN` evaluates once (`RETURN 1 + 2`).
- `UNION` concatenates the rows of queries that return the same columns in the same order and
  removes duplicate rows; `UNION ALL` keeps them. A statement uses one of the two.
- `query` is read-only: the clauses that change the graph (`CREATE`, `MERGE`, `SET`, `REMOVE`,
  `DELETE`, `FOREACH`) are a `QuerySyntaxError` at the clause that points to `execute`. `//`
  and `/* */` comments are allowed. Procedure calls (`CALL`) and temporal or spatial
  values are not supported.

```python
rail = cg.query(japan, "MATCH (c:City) OPTIONAL MATCH (c)-[:RAIL]->(d) RETURN c, d ORDER BY c")
assert rail.rows == (("Osaka", None), ("Tokyo", "Osaka"))

peaks = cg.query(
    japan,
    "MATCH (c:City)-[r:ROAD]->(m) WITH m, sum(weight(r)) AS km, collect(c) AS cities WHERE km > 150 "
    "UNWIND cities AS city RETURN m, km, city ORDER BY city",
)
assert peaks.rows == (("Fuji", 400, "Osaka"), ("Fuji", 400, "Tokyo"))

places = cg.query(japan, "MATCH (c:City) RETURN c AS place UNION MATCH (m:Mountain) RETURN m AS place")
assert places.column("place") == ["Osaka", "Tokyo", "Fuji"]
```

## Patterns

| Pattern | Matches |
|---|---|
| `(n)`, `()` | any node, bound to `n` or anonymous |
| `(n:City)`, `(n:City:Port)` | nodes with every label: the `label` attribute equals it or the `labels` list attribute contains it |
| `(n {pop: 37, name: $name})` | nodes whose attributes equal the values |
| `(a)-[r]->(b)`, `(a)<-[r]-(b)`, `(a)-[r]-(b)` | an edge followed forward, backward or either way; on an undirected graph every direction matches each edge in both orientations |
| `-->`, `<--`, `--` | the same without a variable; two arrowheads (`<-->`, `<-[r]->`) also match either direction |
| `[r:ROAD]`, `[r:ROAD\|RAIL]`, `[r {lanes: 2}]` | edges whose `type` attribute is one of the types, and whose attributes equal the values |
| `[p*]`, `[p*2]`, `[p*1..3]`, `[p*..4]`, `[p*0..]` | 1 or more, exactly 2, 1 to 3, up to 4, 0 or more edges; `p` is the list of edges |

A missing lower bound means 1. A lower bound above the upper bound (`*2..1`, `*..0`)
matches nothing, and so does a pattern that names one relationship twice. A variable already bound to a non-null value must hold a relationship to
match a single edge.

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

### Paths

`p = pattern` names the whole match of a pattern, in `MATCH` and `OPTIONAL MATCH` (where `p` is `null` if nothing matches)
and in the `CREATE` and `MERGE` of `execute`. `p` must be a new name. A path has nodes and the relationships between them:
`nodes(p)` and `relationships(p)` list them in the order of the pattern, and `length(p)` is the number of relationships. A
node alone, `p = (a)`, is a path of length 0. A path is returned as the map
`{"nodes": [ID, ...], "relationships": [[u, v], ...]}`; a relationship is `[u, v]` as everywhere, also where the path goes
through it from `v` to `u`.

`shortestPath((a)-[*]->(b))` matches one shortest path from `a` to `b` and `allShortestPaths(...)` all of them, for each
pair of ends that the rest of the statement leaves open. They stand in `MATCH` and `OPTIONAL MATCH`, with a name or without:

- The pattern in them has exactly one relationship. It may have types, properties, any direction and an upper bound; its
  least length is 0 or 1. Anything else is a `QuerySyntaxError`.
- Labels and properties in the pattern restrict the search. `WHERE` goes through the paths that were found, so
  `WHERE length(p) > 2` keeps those of the shortest paths that are longer than 2, and does not look for longer ones.
- From a node to itself the shortest path has length 0. It is a match if the pattern allows this length (`[*0..]`), and
  otherwise there is none.
- They share no edge with the other patterns of their `MATCH`: a shortest path that uses such an edge is left out, and no longer
  one takes its place.
- `shortestPath` takes the same one of several paths every time: the first one that a breadth-first search in the order of IDs
  finds. The ends come by their distance.

Paths are equal if they have the same nodes and relationships in the same order.

```python
road = cg.Graph(directed=False)
road.add_nodes(["a", "b", "c", "d"])
road.add_edges([("a", "b", 1), ("a", "c", 1), ("b", "d", 1), ("c", "d", 1)])
square = road.commit("square")

between = "WHERE id(a) = 'a' AND id(d) = 'd'"
one = cg.query(square, f"MATCH p = shortestPath((a)-[*]-(d)) {between} RETURN p")
assert one.value() == {"nodes": ["a", "b", "d"], "relationships": [["a", "b"], ["b", "d"]]}
every = cg.query(square, f"MATCH p = allShortestPaths((a)-[*]-(d)) {between} RETURN nodes(p) AS way, length(p) AS n")
assert every.rows == ((["a", "b", "d"], 2), (["a", "c", "d"], 2))
```

## Expressions

- **Literals**: integers (`31`, `0x1F`, `0o37`), finite floats (`0.5`, `.5`, `1e3`), strings in single or
  double quotes (with `\n`, `\t`, `\\`, `\'`, `\"`, `\uXXXX` escapes), `true`, `false`, `null`, lists
  `[1, 2]` and maps `{k: 1}`.
  `$name` is a parameter from `params` (any attribute value, or `None`); its key there is `name` or
  `$name`, and giving both is an error.
- **Names** of variables, columns, properties, labels and types are identifiers, or any characters
  between backquotes: `` n.`zip code` AS `Zip code` ``. Double a backquote inside a name.
- **Access**: `n.key` and `r.key` read attributes (`null` if absent), `m.key` reads a map,
  `list[i]` an element (negative from the end; `null` out of range).
- **Operators** by precedence: `OR`, `XOR`, `AND`, `NOT`, comparisons (`=`, `<>` or `!=`, `<`,
  `<=`, `>`, `>=`; `1 < x < 5` chains), the predicates `IN`, `STARTS WITH`, `ENDS WITH`,
  `CONTAINS` and `IS [NOT] NULL` (applied left to right, as in openCypher: `x IN list IS NULL`
  is `(x IN list) IS NULL` and `a = x IN list` is `a = (x IN list)`), `+` and `-`, `*`, `/` and
  `%`, `^`, unary `+` and `-` on numbers. `x ^ y` is always a float (`pow` of IEEE 754: `0 ^ 0` is
  `1.0`, a fractional power of a negative number NaN), goes from the left (`2 ^ 3 ^ 2` is `64.0`) and
  takes a sign with its number (`-3 ^ 2` is `9.0`). Integer arithmetic is exact and checked (overflow and division by zero are
  errors; `/` truncates); `+` also concatenates strings (with numbers and booleans as text) and
  lists.
- **Null and logic**: comparisons involving `null` are `null`, `AND`/`OR`/`XOR`/`NOT` use
  three-valued logic on booleans. `AND` and `OR` go from left to right and stop when the result is certain,
  so a condition can guard the next one: `n.y <> 0 AND n.x / n.y > 1`. A number, a string, a list or a map
  that stands there as such (`false AND 1`) is an error before the query runs.
  `x IN list` is `true` if an item equals `x` and otherwise `null` if comparing
  `x` with an item is `null` (as for a `null` in the list), and `WHERE` keeps only `true`.
  Numbers compare by their exact values across integers and floats
  (`1 = 1.0`, `9223372036854775807 < 9223372036854775808.0`); values of different types are
  unequal and unordered (`null` for `<`). NaN equals no number and is ordered with none: `=`,
  `<`, `<=`, `>` and `>=` between NaN and a number are `false` (`ORDER BY` sorts NaN after
  every number). Lists compare element by element: the first pair that is not equal decides, a
  pair that cannot be compared makes the result `null` (`[1, null] < [1, 2]` is `null`,
  `[1, 2] >= [3, null]` is `false`), and after an equal prefix the shorter list is smaller.
- **Ordering** (`ORDER BY`, `min`, `max`, grouping, `DISTINCT`): maps, nodes, edges, lists,
  paths, strings (UTF-8 byte order), booleans, numbers, then `null`; descending reverses it. Paths go by their
  first node, then by each relationship and the node after it, and the shorter one first.
- **Conditionals**: `CASE x WHEN v THEN r ... [ELSE d] END` returns the `r` of the first `v`
  equal to `x`, `CASE WHEN condition THEN r ... [ELSE d] END` the `r` of the first condition
  that is `true`; without a match and an `ELSE` the result is `null`.
- **Lists**: `list[from..to]` slices (either bound may be omitted or negative);
  `[x IN list WHERE p | e]` builds a list from the elements for which `p` is `true` (both parts
  are optional); `all(x IN list WHERE p)`, `any(...)`, `none(...)` and `single(...)` test the
  elements with three-valued logic (`null` when elements for which `p` is `null` decide).
- **Labels and patterns**: `n:City` (or `n:City:Port`) is whether node `n` has the labels, and
  `r:ROAD` whether the `type` of relationship `r` is `ROAD` (`null` for `null`). In
  `WHERE` (of a clause, a comprehension or a quantifier), a pattern such as `(a)-[:ROAD]->(b)` or
  `(a)-->()` is whether it has a match for the row; `exists((a)-->(b))` is the same anywhere, and
  `exists(n.key)` whether the property is set. A bare pattern outside `WHERE` is a
  `QuerySyntaxError`. These patterns use only variables already bound (and anonymous elements);
  with new variables write a subquery, `EXISTS { MATCH pattern [WHERE condition] }` (it may also
  end with `RETURN`, and join several queries that do with `UNION` or `UNION ALL`), which reads the graph with the row's
  variables and is whether it has a row. It stops at the first one, so an error that only a later match raises is not raised.
  In the `WHERE` of a `WITH` that aggregates or is `DISTINCT` these are the columns and the
  variables that are items; the name of any other variable before it is a new variable there.
  Both see the variables of the comprehensions and quantifiers around them:
  `[x IN ns WHERE (x)-->()]`.
- **Counting**: `COUNT { (a)-->(b) WHERE b.x > 1 }` is how many matches the pattern has for the row, and
  `COUNT { MATCH ... RETURN ... }` how many rows the clauses give (with `RETURN DISTINCT` the different ones), also those
  of a `UNION`, without duplicates, or of a `UNION ALL`. It is written, reads
  the variables of the row and may stand like `EXISTS { ... }`. It says the same as `size([(a)-->(b) WHERE b.x > 1 | 1])` without
  making the list. Where it is compared with a number that is the same for every row (`COUNT { ... } > 0`, `3 <= COUNT { ... }`,
  `COUNT { ... } > $k + 1`), it stops as soon as the answer is certain, and like `EXISTS` does not raise an error that only a later match raises. (`count(...)` with parentheses is the aggregate.)
- **Pattern comprehensions**: `[(a)-->(b) WHERE b.x > 1 | b.name]` evaluates the pattern for the row, as a subquery does, and
  lists the expression after `|` for its matches, in their order (`[]` without a match). `WHERE` is optional and `|` is not. The
  pattern has at least one relationship, may bring new variables, which exist only between the brackets, and may have a name
  (`[p = (a)-[*]->() | length(p)]`). It may stand wherever an expression may, in another comprehension too. It has no
  aggregates: aggregate over its list instead, or count with `COUNT { (a)-->(b) }`.

| Functions | |
|---|---|
| `id(x)` | the ID of a node; `[u, v]` for a relationship |
| `weight(r)`, `startNode(r)`, `endNode(r)`, `type(r)` | of a relationship: its weight (a signed integer, see below); endpoints; the `type` attribute |
| `labels(n)`, `degree(n)`, `in_degree(n)`, `out_degree(n)` | of a node: its labels; neighbors (in plus out if directed) |
| `properties(x)`, `keys(x)` | of a node, a relationship or a map: attributes as a map; attribute names |
| `size(x)`, `length(x)` | the elements of a list, the characters of a string or the entries of a map; `length` also of a path: its relationships |
| `nodes(p)`, `relationships(p)` | the nodes and the relationships of a path, as lists |
| `head(l)`, `last(l)`, `tail(l)` | of a list: the first or last element (`null` if empty); all elements but the first |
| `reverse(x)` | a list or a string, reversed |
| `range(a, b[, step])` | a list of integers (see below) |
| `substring(s, start[, length])`, `left(s, n)`, `right(s, n)` | a part of a string, from position `start` (the first is 0) or from an end; what lies beyond the end is left out, and a negative number is an error |
| `replace(s, old, new)`, `split(s, by)` | every `old` replaced (an empty one stands between all characters and at both ends); the parts between the separators (an empty one gives the characters) |
| `coalesce(x, ...)` | the first argument that is not `null` |
| `abs`, `sign`, `ceil`, `floor`, `round`, `sqrt`, `exp`, `log` | of a number: `abs` keeps its type, `sign` is an integer, the others are floats; `round` takes the nearest integer, ties away from zero |
| `log10`, `sin`, `cos`, `tan`, `cot`, `asin`, `acos`, `atan`, `atan2(y, x)`, `degrees`, `radians`, `haversin`, `pi()`, `e()` | floats, in radians; the same bits on every platform; NaN outside the domain |
| `toInteger`, `toFloat`, `toString`, `toBoolean`, `toLower`, `toUpper`, `trim`, `ltrim`, `rtrim` | conversions (see below for which return `null` and which raise) |
| `count(*)`, `count(x)`, `sum`, `avg`, `min`, `max`, `collect` | aggregates (`DISTINCT` allowed: `count(DISTINCT x)`, but not `count(DISTINCT *)`), ignoring `null` |
| `stDev(x)`, `stDevP(x)`, `percentileDisc(x, p)`, `percentileCont(x, p)` | aggregates of numbers: the standard deviation of a sample and of a population; the value at percentile `p` (see below) |

Function names are case-insensitive. Positions and lengths in strings count characters. `range(a, b, step)` lists `a`, `a + step`, ... as far as
`b` inclusive (`step` defaults to 1 and must not be 0); it is empty when `b` lies behind `a` in
the direction of `step` (`range(2, 1)` and `range(1, 2, -1)` are `[]`). Its arguments must be
integers (`null` is an error too), and a range of more than 10,000,000 values is an error. `sum`
adds integers exactly (an integer result outside 64 bits is an error) and returns a float when
any value is a float; `avg` is the float nearest to the exact mean of its values, whatever their
order and size (`avg` of `2^62 + 1` and `-2^62` is `0.5`; finite values never give an infinity,
which only infinities and NaN among the values do). `stDev` and `stDevP` are computed exactly and
rounded at the end; they are `0.0` for fewer than two values and NaN if a value is not finite.
`percentileDisc` is the first value in order with at least the share `p` of the values up to it,
`percentileCont` a float between the two values next to `p * (n - 1)`. `p` is one number from 0 to 1
for the whole group (another one is an error, and `null` gives `null`). A global aggregate over
no rows returns one row (`count(*) = 0`, `sum = 0`, `avg`, `min`, `max` and percentiles `null`, `stDev = 0.0`, `collect = []`).
Aggregates need the groups of a projection: they are allowed in the items of `RETURN` and `WITH`
and in their `ORDER BY`, not inside each other, and nowhere else (property maps of patterns,
`WHERE`, `UNWIND`, `SKIP`, `LIMIT`, comprehensions, the clauses that change the graph). Aggregate
first and use the column: `WITH collect(n) AS ns UNWIND ns AS n`.

Query integers are signed 64-bit (`-2**63` to `2**63 - 1`; a larger literal is a syntax error),
like integer attributes, but edge weights are unsigned 64-bit (up to `2**64 - 1`). `weight(r)`
returns weights up to `2**63 - 1` and raises `InvalidValueError` ("weight() above 2**63 - 1")
for larger ones; read those with `Snapshot.weight(u, v)` (Rust `Snapshot::weight`), which
returns every weight exactly.

Apart from the aggregates, `coalesce` and `range`, every function returns `null` for a `null`
argument. Only `toInteger` and `toFloat` return `null` for a value they cannot convert, and `toBoolean` for
such a string; every other function raises `InvalidValueError` for an argument of a type it does not take
(`size(5)`, `head('abc')`, `trim(2)`), and `abs` of `-2**63` overflows.

| Conversion | Converts | Returns `null` for | Raises for |
|---|---|---|---|
| `toInteger(x)` | integers; floats, truncated toward zero, and numeric strings (`' 42 '`, `'4.7'`, `'1e3'`), truncated on their decimal digits without rounding, if the integer part fits in 64 bits; `true` and `false` to 1 and 0 | `null`, NaN, infinities, floats and strings out of range or not numeric, lists, maps, nodes, relationships, paths | nothing |
| `toFloat(x)` | integers (to the nearest float), floats, numeric strings (`' 2.5 '`, `'nan'`, `'inf'`) | `null`, booleans, other strings, lists, maps, nodes, relationships, paths | nothing |
| `toString(x)` | strings, integers, floats (`'1.0'`, `'1e20'`, `'NaN'`), booleans, nodes (their ID) | `null` | lists, maps, relationships, paths |
| `toBoolean(x)` | booleans, integers (0 is `false`), `'true'` and `'false'` in any case, with spaces around | `null`, other strings | floats, lists, maps, nodes, relationships, paths |
| `toLower(x)`, `toUpper(x)`, `trim(x)`, `ltrim(x)`, `rtrim(x)` | strings | `null` | every other type |

```python
kinds = cg.query(
    japan,
    "MATCH (n) RETURN n, CASE WHEN n:Mountain THEN 'peak' WHEN n.pop > 30 THEN 'big' ELSE 'city' END AS kind, "
    "[x IN labels(n) WHERE x <> 'City' | toLower(x)] AS other, EXISTS { MATCH (n)-[:RAIL]-() } AS rail",
)
assert kinds.rows == (
    ("Fuji", "peak", ["mountain"], False),
    ("Osaka", "city", ["port"], True),
    ("Tokyo", "big", [], True),
)
roads = cg.query(japan, "MATCH (n) RETURN n, [(n)-[r:ROAD]->(m) WHERE weight(r) > 0 | m] AS next")
assert roads.rows == (("Fuji", []), ("Osaka", ["Fuji"]), ("Tokyo", ["Fuji"]))
```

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
variable-length relationships as lists of edges, and [paths](#paths) as maps with their nodes and relationships.
Without `ORDER BY` rows come in a deterministic order: nodes and neighbors in ID order (an
undirected pattern on a directed graph merges outgoing and incoming arcs by neighbor ID, the
outgoing arc first when both exist), groups in order of first appearance, list elements in
order, and the parts of a `UNION` one after the other.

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

**Limits.** A statement nests at most 128 levels: parentheses, lists, maps, indexes, calls,
`CASE`, list and pattern comprehensions, quantifiers, subqueries, `FOREACH`, `NOT` and signs open a level
each, and `.key`, `[i]`, `:Label` and `IS NULL` after an expression put it one level deeper.
Deeper text is a `QuerySyntaxError` ("nested more than 128 levels deep") at the level that is
too many. The lists and maps that a statement builds nest at most 128 levels, too
(`InvalidValueError`). What does not nest has no limit: the clauses of a statement, the
relationships of a pattern, the elements of a list, and operators in a row
(`a AND b AND ...`, `1 + 2 + ...`).

`SKIP` and `LIMIT` are evaluated before matching. Without `ORDER BY`, `DISTINCT` or aggregates,
only the rows of the page reach `RETURN` (or `WITH`) and the search stops once the page is
complete: the skipped rows are found (their `WHERE` conditions are checked) but not kept or
evaluated by `RETURN`, and the rows after the page are not looked for. So
`MATCH (n) RETURN 1 / n.d LIMIT 1` returns the first node's value even if a later node has
`d = 0`, and its cost does not grow with the number of matches after the page. (The nodes of a
graph are put in the order of their IDs once, by the first query that asks for it; later
versions use that order.) `ORDER BY`,
`DISTINCT` and aggregates need every row, so with them every row is found and evaluated before
the page is taken. (Only the `RETURN DISTINCT` of an `EXISTS`, or of a `COUNT` that is compared with a number, gives its
rows as they come: the search stops once there are enough different ones.)

A subquery that takes nothing from outside, such as `COUNT { (q:Person) WHERE q.age > 40 }`, has the same answer for every
row and is asked once. In a statement that changes the graph it is asked again after each clause that does so.

**Limiting intermediate rows.** `max_rows` is a nonnegative integer or `None` (no limit).
It bounds each step separately, not the sum of the steps. Count the rows each clause passes
on, including matches a later clause discards or skips, and the rows collected for `ORDER BY`,
aggregation, `DISTINCT` or `UNION` before taking a page or removing duplicates. For each
variable-length relationship count the paths in its length range, even before testing the
end node; of `shortestPath` and `allShortestPaths` count the shortest paths they find to any node. The same
limits apply inside each invocation of a subquery and of a pattern comprehension, whose list has one element for each row
counted. A search that stops
early (a full page, a successful `EXISTS` or a `COUNT` whose comparison is settled) does not count rows it never produces.
This is not a limit on candidates examined, list sizes or elapsed time.

What counts depends on the statement and the graph alone, and not on how the matches are found. So with `max_rows` a
pattern is never searched backwards over a relationship of variable length or a shortest path. Begin it at the end that can be
looked up: `(b {name: 'Osaka'})<-[*1..3]-(a)` counts the paths from Osaka, and `(a)-[*1..3]->(b {name: 'Osaka'})` those from
every node.

Here the page needs one match, but counting needs all three, even though both return one row:

```python
assert len(cg.query(japan, "MATCH (n) RETURN n LIMIT 1", max_rows=1).rows) == 1
try:
    cg.query(japan, "MATCH (n) RETURN count(*)", max_rows=2)
except cg.LimitExceededError as exc:
    assert "MATCH" in str(exc) and "max_rows" in str(exc)
else:
    raise AssertionError("expected a third match")
```

`LimitExceededError` names the limit and the clause. `execute` leaves the workspace unchanged.
For `standing_query` and `query_history` the limit applies afresh on each version. In Rust pass
`&QueryOptions { max_rows: Some(2) }` as the last argument of `query_with`, `execute_with` or
`query_history_with`, or use `StandingOptions::new().with_max_rows(Some(2))` with `StandingQuery::build_with`.

Evaluation enumerates matches depth first from each candidate start node, so cost grows with the
number of partial matches: anchor patterns with selective labels, properties or `WHERE`
conditions on early variables, and bound variable-length patterns. Each row that completes a
`MATCH` continues straight into the next one, so only complete rows are kept, and without
`ORDER BY`, `DISTINCT` or aggregates only those of the page. Extending a variable-length trail by
one edge takes constant time, also with a relationship variable on it (`[r*1..5]`) or a name for the
path: every match shares the trail with the ones before it. `size(r)`, `length(p)`, `head(r)`, `last(r)`, `r[i]`,
`tail(r)` and slices of `r` do not write the list out; whatever else reads it, such as a comprehension, `UNWIND`
or the result, takes time for its whole length in every row. A single relationship
between two nodes that are both bound is looked up, however many others they have, and one that is
bound itself is taken as it is: `MATCH (a)-[r]->(b)` after `WITH r` starts at its ends. (If its
properties may raise an error, as `{x: 1 / $d}` does, all relationships are compared.)

**Lookups.** The start of a pattern is looked up instead of tried on every node when the
pattern or a condition of the `WHERE` (one of those joined by `AND`) asks for one of these:

| Asked of the node | Examples |
|---|---|
| its ID | `id(n) = 'Tokyo'`, `id(n) IN $ids` |
| a label | `(n:City)`, `n:City` |
| the value of a property | `(n {name: 'Tokyo'})`, `n.name = $name`, `n.pop IN [2, 3]` |
| a range or a prefix, if at most a quarter of the nodes are in it | `n.pop > 10`, `10 <= n.pop < 20`, `n.name STARTS WITH 'T'` |
| a relationship with a type, or one of several, if few have it | `(n)-[:OWNS]->()`, `()-[:OWNS\|RENTS]->(n)`, `type(r) = 'OWNS'`, `type(r) IN $types`, `r:OWNS` |
| a relationship with a value of another property, if nothing is asked of the nodes | `()-[r {id: 7}]->()`, `r.id IN $ids`, `r.since > 2020`, `r.code STARTS WITH 'T'` |

The other side of a comparison may be any expression on what is bound by then, like `row.name` after
`UNWIND $rows AS row`. An `OR` whose sides all are `=` or `IN` for the same property or for the ID,
or all are labels, is looked up like one list: `n.pop = 2 OR n.pop = 3`. Of several checks, the one
that takes the least counts: the nodes with one label or one value come in the order of their IDs,
while those of a range, a prefix or a list have to be sorted, which takes about as long as trying
four times as many nodes. A pattern that asks nothing of its first node, or little, but leads to a
node that is bound or can be looked up is searched from there: `MATCH (a)-[:ROAD]->(b {name:
'Osaka'})` takes the nodes with a road to Osaka. In the same way, `MATCH (a)-[:OWNS]->(b)` begins with
the relationships of the type `OWNS` if there are fewer of them than nodes to try otherwise, and goes from their
ends to both sides. (Their ends have to be sorted, too.) A relationship of a variable length has to have at least
one step for this, `[:OWNS*]` but not `[:OWNS*0..]`. A condition on the type or on another property of a relationship counts
only for one without a variable length, and only if the conditions before it cannot raise an error. The property `weight` has no
index, nor have the relationships of a multigraph, whose properties are their parallel edges. If the way back leads through a node that very many are connected
to, the next best one is taken. At a node with many relationships, those of a type are taken from the index as
well, whichever way they lead. A statement does not make the index of the types for that alone, and not for a page or an `EXISTS` either, which often
has its rows at once: it is made when statements have tried about as much without it as making it takes, also in the
middle of one, which starts over then. Lookups change what a statement costs and nothing
else: each node found passes all checks in their order, and the rows, their order and the errors are
those of trying every node. To that end, a condition that may raise an error, such as `n.pop + 1 >
3`, keeps the conditions after it from being used, so write selective ones first. (A pattern predicate such as
`(n)-[:RAIL]-()` raises none, nor does a subquery in which nothing can.)
[`cg.explain`](slow-queries.md) shows which lookup a query or a `MERGE` uses, and how many nodes it leaves.

The indexes behind this need no care: there is nothing to create, name or drop. The first
statement that can use an index builds it, by sorting the values of the attribute (or the labels)
of all nodes, or the types (or the values of another property) of all relationships. From there it follows the versions. A workspace updates it with every write, its
commits and their branches share it, and a version without it takes the index of its nearest
ancestor and applies the changes in between. Like the graph, the indexes are persistent trees: a
change copies one path of each, and versions share the rest
([measurements](performance.md#lookups-by-property-and-label)).

**Long lists.** `x IN list` does not go through the list for every row. A list that is the same for
every row, such as a parameter or a literal, is put into a set once for the run of a statement (and
once for all versions of a [standing query](#standing-queries)). A list from an earlier clause, as in
`MATCH (n:City) WITH collect(n) AS cities MATCH (m) WHERE NOT m IN cities`, is put into a set once
for all rows that come with it. These rows share the list, so it takes memory once, however many
there are. A pattern starts from the nodes that a list names if the list has at most a quarter as
many items as the graph has nodes, and otherwise asks every node whether it is in the list.

## Changing a workspace

`cg.execute(graph, text, params=None, *, max_rows=None)` runs a statement on the `Graph` workspace `graph` and
returns an `ExecuteResult`: a `QueryResult` with the rows of the statement's `RETURN` (none
without one) and `counters`, an `UpdateCounters` with `nodes_created`, `nodes_deleted`,
`edges_created`, `edges_deleted`, `properties_set`, `labels_added` and `labels_removed`. The
changes join the workspace's pending changes, which `graph.commit()` commits as usual. Rust:
`chronograph_core::execute(&mut graph, text, &params)` returns `ExecuteResult { columns, rows,
counters }`; WebAssembly: the [`execute` operation](wasm.md#operations).

A statement mixes the reading clauses above with the clauses that change the graph, and ends
with any clause (a `RETURN` is optional):

```text
CREATE pattern, ...
MERGE pattern [ON CREATE SET item, ...] [ON MATCH SET item, ...]
SET x.key = value | x = map | x += map | n:Label[:Label...], ...
REMOVE x.key | n:Label[:Label...], ...
[DETACH] DELETE expression, ...
FOREACH (name IN list | clause ...)
```

The semantics are the revised ones of Green et al., *Updating Graph Databases with Cypher*
(PVLDB 12(12), 2019): clauses apply one after the other, each to all rows of the clause before
it and to the graph that clause left, so a later clause (even a `MATCH` without `WITH`
between) sees the changes of the earlier ones, and rows are processed in their deterministic
order.

- `CREATE` creates its patterns for each row in turn: the new nodes, in pattern order, then the
  relationships. A node variable bound before can only be the end of a new relationship (with
  no labels or properties there); a relationship needs exactly one type and a direction, also
  in an undirected graph, where the direction only orders its endpoints. The properties of each are evaluated right before it is
  created. So a `COUNT { ... }`, an `EXISTS` or a `degree(n)` among them sees what the clause has created before, also for earlier rows:
  `UNWIND [1, 2] AS i CREATE (:N {n: COUNT { (m:N) }})` stores 0 and 1. Compute the value in a `WITH` before the clause to have it for
  every row as the graph was.
- `MERGE` works row by row: a row binds every match of the pattern in the graph as the earlier
  rows left it, and where there is none creates the whole pattern like `CREATE`, so a value
  that occurs on several rows is created once and then matched. `ON MATCH SET` applies to the
  row's matches, `ON CREATE SET` to what the row created, each like one `SET` clause. A pattern
  that could not match what it creates is an error where `MERGE` would create it, since every row
  would create it once more: one with a property that is `null` or NaN, or a list or map that holds
  one of them, because these equal nothing, not even themselves (Neo4j refuses `null` and NaN here,
  too); one that gives a property two different values (`{x: 1, x: 2}`); and one with a list `labels`
  that lacks a label of the pattern. For a part of a key that may be missing, write
  `coalesce(row.unit, '')`.
- What a pattern of `MERGE` asks for must also stay as it is when the pattern is created. A
  property may depend on the properties, labels, types and weights of other elements, also of a
  node that the pattern names before it (`MERGE (a:A {k: 1})-[:OF {k: a.k}]->(:B)`), since creating
  something leaves these alone. But it changes how nodes are connected:
  `MERGE (a:A)-[:R {d: out_degree(a)}]->(:B)` would ask for 0, create the relationship, and ask for
  1 the next time. So a property that uses `degree`, `in_degree`, `out_degree`, a pattern predicate,
  an `EXISTS` or `COUNT` subquery or a pattern comprehension is an error before the statement runs, whatever the graph. Compute the
  value before the clause if the statement does not change it, as in
  `MATCH (h:Hub) WITH h, degree(h) AS d MERGE (:Report {hub: id(h), roads: d})`, or set it
  afterwards: `MERGE (a:A)-[r:R]->(:B) ON CREATE SET r.d = out_degree(a)`. A `SET` may change what
  the pattern asked for, `ON CREATE SET` too:
  `MERGE (j:Job {state: 'new'}) ON CREATE SET j.state = 'taken'` creates a job for every row and
  every time, because it never finds a new one.
- `SET` is atomic: every item is evaluated for every row on the graph before the clause, then
  all changes apply at once, so `SET a.x = b.x, b.x = a.x` swaps. (Where the element is null, from an `OPTIONAL MATCH`, there is nothing to
  set and nothing is evaluated.) Two different values for one
  property of one element are an error, the same value twice is not. Setting a property to
  `null` removes it; `x = map` replaces all properties (keeping the `label` and `labels` of a
  node, the `type` and weight of a relationship) and `x += map` updates the properties the map
  names; `n:Label` adds labels. The map may be a node or a relationship, whose properties are
  copied without its labels, type and weight. Replacing sets every property that the map leaves
  out to `null`, whether or not the element has it, so `SET x = {a: 1}, x.b = 2` is a conflict on
  `b`, and so is `SET x = {b: 2}` for another row. Properties are applied before labels.
- `REMOVE` removes the properties and labels it names, at once.
- `DELETE` deletes the nodes and relationships its expressions give, at once; `null` is ignored.
  An expression may also give a list of them, with lists in it too, such as a collected one
  (`WITH collect(n) AS ns DETACH DELETE ns`) or the trail of a variable-length relationship
  (`MATCH ()-[p*2]->() DELETE p`); a path (`MATCH p = ()-->() DELETE p`)
  stands for its nodes and relationships. openCypher takes only single elements and paths. One whose form
  shows that it never gives an element, like `1 + 1`, is an error whether or not a row reaches it,
  and so is a list that is written with anything else in it, like `[n, 1]`. Where an expression takes
  a part of a list (`head(l)`, `l[..2]`, `[x IN l WHERE x <> 1]`), only that part counts. A node that
  still has a relationship that the clause does not delete is an error unless the clause is
  `DETACH DELETE`, which deletes the node's relationships too. Afterwards every reference to a
  deleted element in the rows, in lists and maps too, is `null`, as is a path with a deleted element, and stays so if a relationship is
  created again between the same nodes.
- `FOREACH (x IN list | clauses)` runs its clauses, which must change the graph, once per
  element of each row's list, in order. What an iteration deletes is `null` in the later ones, in
  the elements still to come and in the rows after the clause.
- After a clause that changes the graph, `RETURN ... LIMIT n` limits the rows returned, not the
  changes: the changes of a clause are complete before the next clause starts.

**The property-graph model.** Chronograph's graphs have string node IDs, `u64` edge weights and
attributes, and no labels or relationship types of their own, so statements map onto them as
follows:

- **Node IDs.** A created node gets the decimal string of a counter that starts at the number
  of nodes of the workspace when the statement starts and skips every ID in use (`"3"` for the
  fourth node of `Tokyo`, `Osaka` and `Fuji`). An ID is never reused within a statement, even
  after a `DELETE`. `id(n)` reports it.
- **Labels** are the `label` and `labels` attributes, as for reading. Added labels are appended
  to the `labels` list attribute (created when missing; an error if it is not a list);
  removing a label removes it from that list and removes a `label` attribute equal to it.
- **Types.** A created relationship's type is its `type` attribute (`type` in a property map of
  `CREATE` or `MERGE` is an error, whether or not a row reaches it: write the type as
  `-[:TYPE]->`).
- **Weights.** The `weight` property of a relationship is its edge weight, not an attribute:
  `CREATE` and `MERGE` take it from the pattern's properties (default 1), `MERGE` also matches a
  relationship by it (one of any weight if the pattern has none), `SET r.weight = n` and
  `SET r = {weight: n}` change it, and it cannot be removed. It must be a nonnegative integer;
  query integers are signed 64-bit, so weights above `2**63 - 1` need `Graph.set_weight`.
  Reading is unchanged: `weight(r)` is the weight, and `r.weight` and the pattern
  `MATCH ()-[r {weight: n}]->()` read an attribute named `weight` (normally absent), which
  statements cannot write. `SET r = s` and `SET r += s` of another relationship copy neither, so
  that a copy never changes the cost of an edge; a map with the key `weight` sets the weight,
  wherever it comes from (`properties(s)` included).
- **Edges.** A simple graph holds one edge per pair of nodes (and direction, if directed), so
  creating an edge that exists is an `EdgeExistsError`, also for a `MERGE` whose pattern (type
  or properties) does not match the existing edge. In a
  [multigraph](semantics.md#multigraphs) `CREATE` adds a parallel edge with the key that
  `Graph.add_parallel_edge` would pick; its relationships are projected edges, so `SET` and
  `REMOVE` on relationships and `MERGE` of relationships raise `GraphKindError`, and `DELETE` of
  a relationship deletes all its parallel edges (each counts in `edges_deleted`).
- **Values.** Properties take attribute values: no nodes or relationships, and `null` is not
  stored.

**Atomicity and determinism.** A statement runs on a working copy of the workspace (which
shares the workspace's state instead of copying it) and its changes are applied in one
transaction only after the whole statement succeeded. Any error, from a syntax error to a
conflict in the last clause, leaves the workspace and its pending changes as they were. The
same statement on the same graph gives the same rows, IDs and changes, so commits with the same
message and timestamp have the same `commit_id`.

**Counters.** Elements count once each; a property counts when a clause changed or removed it
(a relationship's weight included), and a label when it was added or removed: writing a
property's current value, or adding a label the node has, does not count.

**Cost.** A statement costs what its patterns look at, not the size of the workspace, as long as
they start from [lookups](#results-and-errors) or bound nodes. `MERGE` finds its node the same way,
row by row, and sees what the rows before it created. A statement (or a query on a new version)
that goes on to follow the relationships of a good part of the graph first builds its dense
adjacency, one pass over the nodes and edges, which a snapshot keeps for later queries. To import
data in bulk, the batch methods of `Graph` are still faster
([measurements](performance.md#query-engine-05)).

```python
w = japan.branch()
kobe = cg.execute(
    w,
    "MATCH (o) WHERE id(o) = 'Osaka' "
    "CREATE (o)-[:FERRY {weight: 90}]->(k:City:Port {name: 'Kobe', pop: 2}) RETURN id(k) AS kobe",
)
assert kobe.value() == "3"
assert kobe.counters == cg.UpdateCounters(nodes_created=1, edges_created=1, properties_set=3, labels_added=2)
assert w.node_attrs("3") == {"labels": ["City", "Port"], "name": "Kobe", "pop": 2}
assert (w.weight("Osaka", "3"), w.edge_attrs("Osaka", "3")) == (90, {"type": "FERRY"})

merged = cg.execute(
    w,
    "UNWIND ['Kobe', 'Nara', 'Nara'] AS name MERGE (c:City {name: name}) "
    "ON MATCH SET c.seen = true ON CREATE SET c.pop = 0 RETURN id(c) AS id",
)
assert merged.column("id") == ["3", "4", "4"]  # the third row matches the node the second created
cg.execute(w, "MATCH (a), (b) WHERE id(a) = 'Tokyo' AND id(b) = 'Osaka' SET a.pop = b.pop, b.pop = a.pop")
assert (w.node_attrs("Tokyo")["pop"], w.node_attrs("Osaka")["pop"]) == (19, 37)

for statement in [
    "MATCH (c:City), (m:Mountain) SET m.city = id(c)",  # four values for one property
    "MATCH (m:Mountain) DELETE m",  # Fuji still has edges
    "CREATE (x:Temp) WITH x MATCH (n) RETURN 1 / 0",  # any error undoes the whole statement
]:
    try:
        cg.execute(w, statement)
        raise AssertionError(f"{statement} should raise")
    except cg.InvalidValueError:
        pass
assert w.node_count == 5 and "city" not in w.node_attrs("Fuji")

gone = cg.execute(w, "MATCH (m:Mountain) DETACH DELETE m RETURN m")
assert gone.rows == ((None,),) and gone.counters.edges_deleted == 2
kansai = w.commit("Kansai")
assert cg.query(kansai, "MATCH (c:City) RETURN count(*)").value() == 4
```

Errors: `QuerySyntaxError` for malformed text; `InvalidValueError` for errors while running,
among them conflicting `SET` values, deleting a node that keeps relationships, a pattern that
`MERGE` would create and not find again, a relationship pattern without one type and a direction,
labels on a relationship, and a negative weight; `EdgeExistsError` for creating an edge that a
simple graph has; `GraphKindError` for relationship updates in a multigraph. Calls on one
`Graph` from several threads are serialized like its other methods.

## Standing queries

A query that is asked again on every version can be registered once:
`cg.standing_query(snapshot, text, params=None, *, policy="conservative", max_rows=None)` returns a
`StandingQuery` whose `at(target)` evaluates only the matches that involve changed elements and
whose `result` always equals `query` on the version; `changes(other)` and `timeline(versions)`
list the rows that appeared and disappeared. Every clause that reads is maintained, and so
are subqueries of `MATCH`, `WHERE`, `RETURN` and `UNION`, also within each other; queries with `shortestPath`,
`allShortestPaths` or other subqueries are evaluated from scratch on every version that has changed in what they read. See
[standing queries](standing-queries.md#what-is-maintained).

`cg.query_history(snapshot, text, params=None, *, since=None, max_rows=None)` looks back instead: every row that the query
has had along the history of `snapshot`, with the versions in which it came and went
([details](standing-queries.md#what-a-query-has-returned-query_history)).

## Conformance

The [openCypher Technology Compatibility Kit](https://github.com/opencypher/openCypher/tree/main/tck)
(TCK) defines the language by scenarios: a graph, a query, and the expected rows, side effects
or error. [`tests/data/tck`](../crates/chronograph-core/tests/data/tck/README.md) of the core crate
vendors, unmodified and with their Apache-2.0
license and notice, the 185 feature files of the clauses this page describes (`MATCH`, `RETURN`,
`WITH`, their `WHERE`, `ORDER BY`, `SKIP` and `LIMIT`, `UNWIND`, `UNION`, `CREATE`, `MERGE`, `SET`,
`REMOVE`, `DELETE`) and of literals, lists, maps, strings, mathematics, comparisons, precedence,
conversions, aggregation, `CASE`, quantifiers, paths, pattern predicates, pattern
comprehensions and existential subqueries: 1,355 scenarios (2,556 cases once scenario outlines are expanded), which
`cargo test -p chronograph-core --test tck` runs against `execute`. A scenario that expects an
error passes only with that error, raised in the phase the TCK names: an error of compile time
before the statement runs, even when no row reaches the clause. 1,255 pass. The other 100 are
listed with their reasons in [`exclusions.txt`](../crates/chronograph-core/tests/data/tck/exclusions.txt), and the
runner fails when a listed scenario passes, or fails for another reason, or another one fails:

| Reason | Scenarios |
|---|---|
| temporal values (`date()`, `datetime()`, durations) are not supported | 31 |
| `rand()` is not supported (results depend only on the graph and the parameters) | 21 |
| a simple graph holds one relationship per pair and direction (a second one is `EdgeExistsError`) | 12 |
| labels and types are attributes, so `keys()` and `properties()` list them; attributes may hold maps | 9 |
| type errors are raised when a row reaches the expression, not before the statement runs | 13 |
| the grouping rules above accept expressions that the TCK rejects | 6 |
| a deleted element is `null` from then on, its type and its properties too | 4 |
| `toInteger` and `toFloat` give `null` for what they cannot convert, and `toString` the ID of a node | 3 |
| a pattern that names one relationship twice matches nothing instead of being an error | 1 |

A scenario tests one rule. How rules work together is tested with random queries: a second interpreter does what this page
says, with nested loops and nothing else, and [must give the same rows](verification.md#test-inventory)
(`tests/python/test_cypher_model.py`).
