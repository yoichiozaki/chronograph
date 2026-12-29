# Slow queries

`cg.explain(snapshot, text, params=None)` shows how [`cg.query`](query.md) answers a Cypher query, and
`sparql.explain(snapshot, text, ...)` how [`sparql.query`](sparql.md) answers a SPARQL query: in which order the
parts of the query are searched, how each finds its candidates, and how many there are. The plan comes from
the code that runs the query, so it is what a query does on that snapshot. This page reads the plans of three
slow queries and makes them fast.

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
the neighbors of a node that the step before has bound. Steps that are inside another one are indented. The last line says
whether a [standing query](standing-queries.md#what-is-maintained) of this text is maintained, and if not, what is
in the way.

The query does not run for this. With `run=True` it does, and each step also says how many rows it gave and
how many candidates it looked at, as `[15 rows from 30]`. **A step that looks at many candidates and gives few
rows is where the time goes.** So is one that gives many rows of which a later step keeps few.

The plan is a frozen dataclass, `cg.QueryPlan`, with `steps`, `maintained` and `reason`. Each `cg.PlanStep` has
`kind`, `part`, `binds` (the variables that it binds), `access`, `lookup`, `estimate`, `rows`, `tried` and the `steps`
inside it:

```python
start = plan.steps[0].steps[0]
assert (start.kind, start.part, start.binds) == ("start", "(p:Person)", ("p",))
assert (start.access, start.estimate, start.rows, start.tried) == ("neighbors", 15, None, None)
assert plan.maintained and plan.reason is None
```

| `access` in Cypher | Candidates |
|---|---|
| `"all nodes"` | every node |
| `"id"`, `"label"`, `"attribute"` | the nodes with this ID, label or value of a property ([lookups](query.md#results-and-errors)) |
| `"neighbors"` | the neighbors of a node that is bound or was looked up |
| `"bound"` | the node that an earlier step has bound |
| `"per row"` | decided for each row, because the value comes from the row |

| `access` in SPARQL | Candidates |
|---|---|
| `"subject"`, `"object"`, `"ends"` | the triples at a bound subject, object, or both; the number counts the neighbors of the node, in all graphs |
| `"predicate"` | the triples with this predicate, from an index |
| `"all triples"` | every triple |
| `"path"`, `"parts"`, `"graph"` | the ends of a property path, the parts of a triple term, the named graphs |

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
assert not plan.maintained
```

```text
MATCH (a:Person), (b:Person) WHERE a.age = 20 AND b.age = 21 AND (a)-[:KNOWS]->(b)  [6 rows]
  (a:Person)  <- attribute age = 20, 6 candidates  [6 rows from 6]
  (b:Person)  <- attribute age = 21, 6 candidates  [6 rows from 36]
  EXISTS { (a)-[:KNOWS]->(b) }  [6 rows from 36]
    (a)  <- a, bound before  [36 rows from 36]
    -[:KNOWS]->(b)  <- neighbors of a  [6 rows from 72]
RETURN a, b  [6 rows]
standing query: not maintained, the query uses a pattern predicate or an EXISTS subquery, which standing queries evaluate from scratch on every version
```

Both people are looked up, but every `a` is tried with every `b`: 6 × 6 pairs here, and a million when a thousand
people have each age. The last line shows a second cost: a standing query would do all of it again on every
version. With the relationship in the `MATCH`, the second person is found among the neighbors of the first:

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

## What a plan does not say

- It is the plan for this snapshot. Another version, or other parameters, can have another one.
- `explain` changes nothing and keeps nothing. An index that the choice needs is built for the plan and dropped
  again, unless the snapshot has it already, so `explain` can take as long as a pass over the data. The first query
  that needs the index builds it, and later ones use it: a plan does not show this difference.
- Without `run=True`, an error that comes from the data, such as text plus a number, does not appear.
- The last line is about the text of the query. A maintained query is still evaluated again when an update is
  too large; `stats["reason"]` of the [standing query](standing-queries.md#stats) says so.
- The wording of the text can change with any release ([stability](stability.md#what-is-covered)). Programs should read
  the fields.

In Rust: `query::explain(&snapshot, text, &params)`, `query::explain_with` with
`ExplainOptions { run: true, max_rows: None }`, and `sparql::explain(&snapshot, text, &options, run)`. They return a
`QueryPlan`, whose `Display` is the text. In WebAssembly: [`query_explain` and `sparql_explain`](wasm.md#operations).
