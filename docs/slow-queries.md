# Slow queries

`cg.explain(snapshot, text, params=None)` shows how [`cg.query`](query.md) answers a Cypher query, and
`sparql.explain(snapshot, text, ...)` how [`sparql.query`](sparql.md) answers a SPARQL query: in which order the
parts of the query are searched, how each finds its candidates, and how many there are. The plan comes from
the code that runs the query, so it is what a query does on that snapshot. This page reads the plans of three
slow queries and makes them fast. For the rules of [Datalog](datalog.md) there is
[`cg.datalog_explain`](#the-rules-of-a-datalog-program).

```python
import chronograph as cg
from chronograph import rdf, sparql

g = cg.Graph()
for i in range(20):
    g.add_node(f"c{i}", {"label": "City", "name": f"City {i}"})
for i in range(300):
    g.add_node(f"p{i}", {"label": "Person", "name": f"Person {i}", "age": 20 + i % 50})
for i in range(300):
    g.add_edge(f"p{i}", f"c{i % 20}", 1, {"type": "LIVES_IN"})
    g.add_edge(f"p{i}", f"p{(i + 1) % 300}", 1, {"type": "KNOWS"})
people = g.commit("people")

plan = cg.explain(people, "MATCH (p:Person)-[:LIVES_IN]->(c:City) WHERE c.name = 'City 3' RETURN p")
print(plan)
```

```text
MATCH (p:Person)-[:LIVES_IN]->(c:City) WHERE c.name = 'City 3'
  (p:Person)  <- neighbors of c, found by attribute name = "City 3", 15 candidates
  -[:LIVES_IN]->(c:City)  <- neighbors of p
RETURN p
standing query: maintained
```

## How to read a plan

Each line is a step: the part of the query, and after `<-` how the step finds its candidates. The number of
candidates is the one that the choice was based on. It is missing where it is known only for each row, such as
the neighbors of a node that the step before has bound. Steps that are inside another one are indented. The line that
begins with `standing query:` says
whether a [standing query](standing-queries.md#what-is-maintained) of this text is maintained, and if not, what is
in the way. Of a maintained one it says which changes nevertheless need an evaluation from scratch, if there are any.

The query does not run for this. With `run=True` it does, and each step also says how many rows it gave and
how many candidates it looked at, as `[15 rows from 30]`. A subquery (`EXISTS`, `COUNT` or a pattern comprehension) and a
`SERVICE` say how often they were asked instead. A subquery that takes nothing from outside is searched once and its answer kept,
so the steps inside it count one search. The filter of an `OPTIONAL` in SPARQL counts the matches that it
accepts, not the rows that stay without one. **A step that looks at many candidates and gives few
rows is where the time goes.** So is one that gives many rows of which a later step keeps few.

The plan is a frozen dataclass, `cg.QueryPlan`, with `steps`, `maintained`, `reason` and `rebuilds`. Each `cg.PlanStep` has
`kind`, `part`, `binds` (the variables that it binds), `access`, `lookup`, `estimate`, `rows`, `tried` and the `steps`
inside it:

```python
start = plan.steps[0].steps[0]
assert (start.kind, start.part, start.binds) == ("start", "(p:Person)", ("p",))
assert (start.access, start.estimate, start.rows, start.tried) == ("neighbors", 15, None, None)
assert plan.maintained and plan.reason is None and plan.rebuilds == ()
```

`rebuilds` has the steps of subqueries from which no relationship leads to a variable from outside. A change that such a
step can bind may concern every row, so the standing query evaluates that version from scratch:

```python
alike = "MATCH (p:Person) WHERE EXISTS { MATCH (q:Person) WHERE q.age > p.age } RETURN p"
assert cg.explain(people, alike).rebuilds == ("(q:Person) in EXISTS { MATCH (q:Person) WHERE q.age > p.age }",)
assert "maintained, but evaluated from scratch after every change" in str(cg.explain(people, alike))
```

A relationship to the outer variable in the pattern, if there is one that says what is meant, makes such a step disappear
from the list. A subquery without any variable from outside is not listed: its one answer is compared first.

The kinds of steps in Cypher are the clauses `"match"`, `"optional match"`, `"unwind"`, `"with"`, `"return"` and
`"union"`, and inside them `"start"` and `"expand"` (a node of a pattern, and a relationship with the node behind it),
`"exists"`, `"count"` and `"collect"` (a pattern comprehension). The clauses that [change a graph](#statements-that-change-a-graph) are
`"create"`, `"merge"`, `"set"`, `"remove"`, `"delete"` and `"foreach"`. In SPARQL they are `"triple"`, `"path"` and `"term"` (the parts of
a triple term), `"filter"`, `"join"`, `"optional"`, `"minus"`, `"union"` and its `"branch"`, `"graph"`, `"service"`,
`"bind"`, `"values"`, `"exists"`, `"group"`, `"order"`, `"distinct"`, `"limit"`, and the form of the query: `"select"`,
`"ask"`, `"construct"` or `"describe"`.

| `access` in Cypher | Candidates |
|---|---|
| `"all nodes"` | every node |
| `"id"`, `"label"`, `"attribute"` | the nodes with this ID, label or value of a property ([lookups](query.md#results-and-errors)) |
| `"type"` | the nodes at that end of the relationships with this type, where no node of the pattern is known and few relationships have it ([lookups](query.md#results-and-errors)) |
| `"relationship attribute"` | the nodes at that end of the relationships with this value of another property, where no node of the pattern is known ([lookups](query.md#results-and-errors)) |
| `"neighbors"` | the neighbors of a node that is bound or was looked up; `neighbors of a, found by type OWNS` if a run took only its relationships of this type from the index, and `... at 1 of 2 nodes` if it did so at some of the nodes |
| `"ends"` | the relationships between two nodes that are both bound, or the ends of a relationship that is |
| `"bound"` | the node or the relationship that an earlier step has bound |
| `"per row"` | decided for each row, because the value comes from the row |
| `"at most"` | of a `"count"`: `at most 3 rows` are counted, because the number that it is compared with needs no more (not if it ends with `ORDER BY` or an aggregate, which need all rows) |

`shortestPath` and `allShortestPaths` have the access `"neighbors"` too, and say `a shortest path from a to b`, or
`to every node` if nothing before them has bound the end. A search to one node stops when it is there, a search to
every node goes through everything that can be reached, whatever is asked of the end. So bind both ends first:

```python
ends = "MATCH (a {name: 'Person 0'}), (b {name: 'Person 3'}) MATCH p = shortestPath((a)-[:KNOWS*]->(b)) RETURN length(p)"
every = "MATCH (a {name: 'Person 0'}) MATCH p = shortestPath((a)-[:KNOWS*]->(b)) WHERE b.age = 23 RETURN length(p)"
one, all_of_them = (cg.explain(people, text, run=True).steps[1].steps[-1] for text in (ends, every))
assert (one.lookup, one.tried) == ("a shortest path from a to b", 6)
assert (all_of_them.lookup, all_of_them.tried) == ("a shortest path from a to every node", 600)
```

| `access` in SPARQL | Candidates |
|---|---|
| `"subject"`, `"object"`, `"ends"` | the triples at a bound subject, object, or both; the number counts the neighbors of the node, in all graphs |
| `"predicate"` | the triples with this predicate, from an index |
| `"all triples"` | every triple |
| `"path"`, `"parts"`, `"graph"` | the ends of a property path, the parts of a triple term, the named graphs |
| `"service"` | what another endpoint answers: `asked for ?who ?room, with the values of ?who` |

A variable can have a value in some rows only, after `UNDEF` or `OPTIONAL`. Then the first row decides whether
the triples of the next pattern are looked up for each row, or all matched once and joined. A run shows which it was; a
plan without a run names both.

A plan with [`SERVICE`](sparql.md#other-endpoints-service) takes the same `service=function` as the query, and calls it only
with `run=True`:

```python
near = rdf.parse("@prefix : <http://ex/> . :ann :age 40 . :bob :age 50 .", "turtle")
far = rdf.parse("@prefix : <http://ex/> . :ann :office 'A1' . :eve :office 'B2' .", "turtle")
text = """PREFIX : <http://ex/>
SELECT ?who ?room { ?who :age ?age SERVICE <http://far/sparql> { ?who :office ?room } }"""
plan = sparql.explain(near, text, run=True, service=lambda service, query: sparql.select(far, query))
assert plan.steps[1].tried == 1
print("\n".join(str(plan).splitlines()[:3]))
```

```text
?who :age ?age  <- predicate :age, 2 candidates  [2 rows from 2]
SERVICE <http://far/sparql>  <- asked for ?who ?room, with the values of ?who  [1 row from 1 request]
SELECT ?who ?room  [1 row]
```

`with the values of` names what was sent. Missing values and blank nodes are not, so without a run, or if only some requests
had a value, the plan adds `where they can be sent`. Inside `EXISTS` the values are `in the pattern`.

`tried` is the number of requests. Without a function, `explain` fails as the query does, and `SERVICE SILENT` is a step
with one solution and no request. A standing query asks no service: `reason` is the error that it gives, and with `SILENT` it is maintained,
with that one solution.

## A type that few relationships have

A pattern that says nothing about its nodes begins with the relationships of its type:

```python
g = cg.Graph()
g.add_nodes(f"p{i}" for i in range(5001))
for i in range(5000):
    g.add_edge(f"p{i}", f"p{i + 1}", 1, {"type": "KNOWS"})
g.add_edge("p7", "p9", 1, {"type": "REPORTS_TO"})
company = g.commit("company")
plan = cg.explain(company, "MATCH (a)-[:REPORTS_TO]->(b) RETURN a, b", run=True)
start = plan.steps[0].steps[0]
assert (start.access, start.estimate, start.tried) == ("type", 1, 1)
plan = cg.explain(company, "MATCH (a)-[:KNOWS]->(b) RETURN count(*)", run=True)
start = plan.steps[0].steps[0]
assert (start.access, start.tried) == ("all nodes", 5001)
print(start.lookup)
```

```text
all nodes (type KNOWS has 5000 relationships)
```

The index of the types is made by the first query that wants all matches of a pattern like these, whether it pays off or not, and
holds an entry for every relationship that has a type. Later versions share it but for what they change. A version keeps its
indexes as long as it lives.

Two kinds of queries use the index if it is there, and otherwise make it only when they, or those before them, have tried
about as much without it as making it takes: one that wants a few rows (`LIMIT`, `EXISTS`), because they often come at once,
and one that comes to the pattern with a node that is known, for example at a node with many relationships of other types.
The plan says `all nodes (or by the types of the relationships, if that takes long)` then.

Once the index is there, a node with many relationships costs what it has of the type, in either direction, however common the
type is elsewhere:

```python
w = company.branch()
for i in range(100, 3100):
    w.add_edge("p7", f"p{i}", 1, {"type": "KNOWS"})
hub = w.commit("a node with many relationships")
cg.query(hub, "MATCH (a)-[:REPORTS_TO]->(b) RETURN a, b")  # makes the index
plan = cg.explain(hub, "MATCH (a)-[r]->(b) WHERE id(a) = 'p7' AND type(r) = 'REPORTS_TO' RETURN b", run=True)
step = plan.steps[0].steps[1]
assert (step.access, step.lookup, step.tried) == ("neighbors", 'neighbors of a, found by type = "REPORTS_TO"', 1)
```

## A condition that hides a lookup

```python
slow = "MATCH (p:Person) WHERE p.age + 1 > 20 AND p.name = 'Person 7' RETURN p"
plan = cg.explain(people, slow, run=True)
print(plan)
assert plan.steps[0].steps[0].tried == 300
```

```text
MATCH (p:Person) WHERE p.age + 1 > 20 AND p.name = 'Person 7'  [1 row]
  (p:Person)  <- label Person, 300 candidates  [1 row from 300]
RETURN p  [1 row]
standing query: maintained
```

It asks for a name and looks at every person. The first condition computes with the age, which is an error for an
age that is text, and the query has to raise that error for every person who has one. So the conditions after it
cannot be used to find fewer. Write the selective one first:

```python
fast = "MATCH (p:Person) WHERE p.name = 'Person 7' AND p.age + 1 > 20 RETURN p"
plan = cg.explain(people, fast, run=True)
print(plan)
assert plan.steps[0].steps[0].tried == 1
assert cg.query(people, fast) == cg.query(people, slow)
```

```text
MATCH (p:Person) WHERE p.name = 'Person 7' AND p.age + 1 > 20  [1 row]
  (p:Person)  <- attribute name = "Person 7", 1 candidate  [1 row from 1]
RETURN p  [1 row]
standing query: maintained
```

A function around the property hides it as well: `toLower(p.name) = 'person 7'` is asked of every person. Store
the value in the form in which you look for it.

## Pairs that are checked afterwards

```python
slow = "MATCH (a:Person), (b:Person) WHERE a.age = 20 AND b.age = 21 AND (a)-[:KNOWS]->(b) RETURN a, b"
plan = cg.explain(people, slow, run=True)
print(plan)
assert plan.steps[0].steps[1].tried == 36
```

```text
MATCH (a:Person), (b:Person) WHERE a.age = 20 AND b.age = 21 AND (a)-[:KNOWS]->(b)  [6 rows]
  (a:Person)  <- attribute age = 20, 6 candidates  [6 rows from 6]
  (b:Person)  <- attribute age = 21, 6 candidates  [6 rows from 36]
  EXISTS { (a)-[:KNOWS]->(b) }  [6 rows from 36]
    (a)  <- a, bound before  [36 rows from 36]
    -[:KNOWS]->(b)  <- between a and b  [6 rows from 6]
RETURN a, b  [6 rows]
standing query: maintained
```

Both people are looked up, but every `a` is tried with every `b`: 6 × 6 pairs here, and a million when a thousand
people have each age. With the relationship in the `MATCH`, the second person is found among the neighbors of the first:

```python
fast = "MATCH (a:Person)-[:KNOWS]->(b:Person) WHERE a.age = 20 AND b.age = 21 RETURN a, b"
plan = cg.explain(people, fast, run=True)
print(plan)
assert plan.steps[0].steps[1].tried == 12
assert plan.maintained
assert cg.query(people, fast) == cg.query(people, slow)
```

```text
MATCH (a:Person)-[:KNOWS]->(b:Person) WHERE a.age = 20 AND b.age = 21  [6 rows]
  (a:Person)  <- attribute age = 20, 6 candidates  [6 rows from 6]
  -[:KNOWS]->(b:Person)  <- neighbors of a  [6 rows from 12]
RETURN a, b  [6 rows]
standing query: maintained
```

## A join in a filter

Who lives in the same city as `:p1`? In SPARQL:

```python
data = rdf.parse(
    "@prefix : <http://ex/> .\n" + "\n".join(f":p{i} :city :c{i % 20} ; :knows :p{(i + 1) % 300} ." for i in range(300)),
    "turtle",
)
slow = """PREFIX : <http://ex/>
SELECT ?q { ?p :city ?c . ?q :city ?d . FILTER(?c = ?d && ?p = :p1) }"""
plan = sparql.explain(data, slow, run=True)
print(plan)
assert plan.steps[1].tried == 90000
```

```text
?p :city ?c  <- predicate :city, 300 candidates  [300 rows from 300]
?q :city ?d  <- predicate :city, 300 candidates  [90000 rows from 90000]
FILTER ((?c = ?d) && (?p = :p1))  [15 rows]
SELECT ?q  [15 rows]
standing query: maintained
```

The two patterns share no variable, so every solution of the first meets every solution of the second, and the
filter throws nearly all of them away. A filter only checks what is there already; it finds nothing. Say the same
in the patterns, with one name for what is equal and the term itself in place of a variable:

```python
fast = "PREFIX : <http://ex/> SELECT ?q { :p1 :city ?c . ?q :city ?c }"
plan = sparql.explain(data, fast, run=True)
print(plan)
assert [step.tried for step in plan.steps[:2]] == [1, 15]
assert sorted(sparql.query(data, fast).rows) == sorted(sparql.query(data, slow).rows)
```

```text
:p1 :city ?c  <- subject :p1, 2 candidates  [1 row from 1]
?q :city ?c  <- object ?c  [15 rows from 15]
SELECT ?q  [15 rows]
standing query: maintained
```

`=` compares values and a shared variable compares terms: `1` and `1.0` are equal, but not the same term. For IRIs,
as here, there is no difference.

## The rules of a Datalog program

`cg.datalog_explain(snapshot, program)` shows for each rule in which order its atoms are looked up. Whom does `p1`
know, over any number of others?

```python
slow = """reach(X, Y) :- edge(X, Y).
reach(X, Z) :- reach(X, Y), edge(Y, Z).
found(Y) :- reach("p1", Y)."""
plan = cg.datalog_explain(people, slow, run=True)
print(plan)
assert plan.rules[1].matches == 180000
```

```text
reach(X, Y) :- edge(X, Y).  [600 matches, reach: 96000, work 600, 300 rounds]
  edge(X, Y)  <- every fact, 600 candidates  [600 rows from 600]
reach(X, Z) :- reach(X, Y), edge(Y, Z).  [180000 matches, reach: 96000, work 180000, 300 rounds]
  reach(X, Y)  <- the new facts of each round  [96000 rows from 96000]
    edge(Y, Z)  <- facts with Y, 2 candidates  [180000 rows from 180000]
found(Y) :- reach("p1", Y).  [320 matches, found: 320, work 320]
  reach("p1", Y)  <- facts with "p1", 320 candidates  [320 rows from 320]
3 rules: facts 96320, work 278440, rounds 300
```

A rule stands with how often its body held (`matches`), how many facts its relation has in the end, and what it
read (`work`). Its steps are read like those of a query; the estimate is the number of facts for each match of the
steps before it. A recursive rule starts from the new facts of each round, so its first step is of the
kind `"new"`, and the other literals stand below it. The other kinds are `"atom"`, `"negation"`,
`"aggregate"` (with its own body below it), `"test"`, `"comparison"` and `"assignment"`; `access` is `"all"`
for every fact of the relation, `"columns"` for those with the values that are bound, `"fact"` for a
single one, `"new"` and `"group"`.

Here no order is wrong. The program asks for too much: it finds what everybody reaches, and then keeps the facts
of one. Begin with that one:

```python
fast = """found(Y) :- edge("p1", Y).
found(Z) :- found(Y), edge(Y, Z)."""
plan = cg.datalog_explain(people, fast, run=True)
print(plan)
assert plan.work is not None and plan.work < 3000
assert cg.datalog(people, fast).relation("found") == cg.datalog(people, slow).relation("found")
```

```text
found(Y) :- edge("p1", Y).  [2 matches, found: 320, work 2, 300 rounds]
  edge("p1", Y)  <- facts with "p1", 2 candidates  [2 rows from 2]
found(Z) :- found(Y), edge(Y, Z).  [600 matches, found: 320, work 600, 300 rounds]
  found(Y)  <- the new facts of each round  [320 rows from 320]
    edge(Y, Z)  <- facts with Y, 2 candidates  [600 rows from 600]
2 rules: facts 320, work 2122, rounds 300
```

The order follows the sizes of the relations, those that other rules derive included. Without `run=True` no rule is
evaluated, so these are not known and the plan may show another order than an evaluation uses. An index
that follows the versions keeps its plans until a relation has 8 times the facts that they were made for, or an eighth of them.

## Statements that change a graph

Whether `MERGE` looks its node up or tries every node decides how long a load takes. `cg.explain` takes the statements of
[`cg.execute`](query.md#changing-a-workspace) too:

```python
plan = cg.explain(people, "MERGE (p:Person {name: $name}) SET p.seen = true", {"name": "Person 7"})
print(plan)
assert plan.steps[0].steps[0].estimate == 1
```

```text
MERGE (p:Person {name: $name})
  (p:Person {name: $name})  <- attribute name = "Person 7", 1 candidate
SET p.seen = true
standing query: not maintained, the statement changes the graph, and standing queries only read
```

The parts that read have the steps of a query, the pattern of a `MERGE` too, and the other clauses are named. The lookups
are those on the snapshot: what the clauses before would have changed is not in the numbers of candidates. `explain`
changes nothing, so `run=True` is an `InvalidValueError` for such a statement.

## What a plan does not say

- It is the plan for this snapshot. Another version, or other parameters, can have another one.
- `explain` changes nothing and keeps nothing. An index that the choice needs is built for the plan and dropped
  again, unless the snapshot has it already, so `explain` can take as long as a pass over the data. The first query
  that needs the index builds it, and later ones use it: a plan does not show this difference.
- Without `run=True`, an error that comes from the data, such as text plus a number, does not appear.
- What it says of a standing query is about the text of the query. A maintained query is still evaluated again when an update is
  too large, or while one of its steps gives more rows than [`max_rows`](standing-queries.md#row-limits); `stats["reason"]` of the [standing query](standing-queries.md#stats) says so.
- The wording of the text can change with any release ([stability](stability.md#what-is-covered)). Programs should read
  the fields.

In Rust: `query::explain(&snapshot, text, &params)`, `query::explain_with` with
`ExplainOptions { run: true, max_rows: None }`, and `sparql::explain(&snapshot, text, &options, run)`. They return a
`QueryPlan`, whose `Display` is the text; `datalog_explain(&snapshot, program, options, run)` returns a
`DatalogPlan`. In WebAssembly: [`query_explain`, `sparql_explain` and `datalog_explain`](wasm.md#operations).
