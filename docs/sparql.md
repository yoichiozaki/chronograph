# SPARQL

Chronograph runs [SPARQL 1.1] queries on snapshots that hold [RDF](rdf.md), and applies
[SPARQL 1.1 Update] requests to workspaces, both with what [SPARQL 1.2] adds for RDF 1.2: patterns,
templates and functions for [triple terms and annotations](#triple-terms-and-annotations). There is
no separate triple store: a query reads the snapshot's RDF mapping directly, so it sees exactly one
version, and an update is an ordinary change of a workspace, committed, diffed and merged like any
other. Results are typed rows of RDF terms, the [SPARQL 1.1 Query Results JSON Format], or, for
`CONSTRUCT`, triples and snapshots.

The Python module is `chronograph.sparql`, the Rust module `chronograph_core::sparql`, and the
WebAssembly API has the [`sparql_query` and `sparql_update` operations](wasm.md#operations).

[SPARQL 1.1]: https://www.w3.org/TR/sparql11-query/
[SPARQL 1.1 Update]: https://www.w3.org/TR/sparql11-update/
[SPARQL 1.2]: https://www.w3.org/TR/2026/WD-sparql12-query-20261222/
[SPARQL 1.1 Query Results JSON Format]: https://www.w3.org/TR/sparql11-results-json/

```python
import json

import chronograph as cg
from chronograph import rdf, sparql

EX = "http://example.org/"
v1 = rdf.parse(
    """
    PREFIX : <http://example.org/>
    :alice :knows :bob ; :age 34 .
    :bob :knows :carol ; :age 27 .
    :carol :age 41 ; :knows :alice {| :since 2019 |} .
    """,
    "turtle",
    message="v1",
)

# SELECT: one row per solution, each value the node ID of an RDF term (None when unbound).
rows = sparql.query(v1, f"""
    PREFIX : <{EX}>
    SELECT ?who ?age {{ :alice :knows+ ?who . ?who :age ?age }} ORDER BY DESC(?age)""")
assert rows.variables == ("who", "age")
assert [(who, rdf.value(age)) for who, age in rows.rows] == [(EX + "carol", 41), (EX + "alice", 34), (EX + "bob", 27)]
assert list(rows)[0] == {"who": EX + "carol", "age": rdf.literal(41)}
assert json.loads(sparql.to_json(rows))["results"]["bindings"][0]["age"] == {
    "type": "literal",
    "value": "41",
    "datatype": rdf.XSD + "integer",
}

# ASK is a bool; CONSTRUCT and DESCRIBE are triples, which can become a snapshot.
assert sparql.query(v1, f"ASK {{ <{EX}bob> <{EX}knows> <{EX}carol> }}") is True
inverse = sparql.query(v1, f"CONSTRUCT {{ ?b <{EX}knownBy> ?a }} WHERE {{ ?a <{EX}knows> ?b }}")
assert len(inverse) == 3
assert rdf.triples(inverse.to_snapshot("inverse"))[0].predicate == EX + "knownBy"

# Parameters bind variables before evaluation; Python values become literals.
older = f"PREFIX : <{EX}> SELECT ?who {{ ?who :age ?age FILTER(?age > ?min) }}"
assert sparql.query(v1, older, {"min": 30}).column("who") == [EX + "alice", EX + "carol"]

# An annotation is matched together with its triple.
since = sparql.query(v1, f"PREFIX : <{EX}> SELECT ?who ?year {{ ?who :knows ?whom {{| :since ?year |}} }}")
assert list(since) == [{"who": EX + "carol", "year": rdf.literal(2019)}]
```

## Queries

`sparql.query(snapshot, text, params=None, *, base=None, now=None, seed=0, max_solutions=None)`
runs a query on a snapshot that holds RDF (a directed multigraph, as `rdf.parse` and
`rdf.load_into` make) and returns:

- for `SELECT`, `Solutions`: `variables` (without `?`) and `rows`, tuples of node IDs or `None`
  for an unbound variable. Iterating yields one `{variable: node ID}` dict per row (without the
  unbound ones); `column(variable)` is one column, `value()` the only value of a one-by-one
  result, and `to_json()`, `to_xml()`, `to_csv()` and `to_tsv()` write a
  [results format](#results-formats). `rdf.term` and `rdf.value` decode node
  IDs (a literal's node ID is its canonical N-Triples form, an IRI is itself, a blank node is
  `_:label`);
- for `ASK`, a `bool` (`sparql.to_json` and `sparql.to_xml` write it);
- for `CONSTRUCT` and `DESCRIBE`, `Triples`: the triples (`rdf.Triple` of node IDs), without
  duplicates, in the order they were produced. `to_snapshot(message)` makes them the root of a
  new lineage under the RDF mapping, and `serialize(format)` writes them as a document.
  `DESCRIBE` gives the concise bounded description of each resource: its triples in the default
  graph and, recursively, those of the blank nodes they lead to.

`params`, any mapping, maps variables (`x`, or `?x` as in a query) to node IDs (`str`) or to Python values
that `rdf.literal` turns into literals (`int`, `float`, `bool`, `Decimal`, `date`, `datetime`); anything
else is a `TypeError`, and a name that no query can write (`"x y"`) is an `InvalidValueError`. They form the
initial solution of the outermost group pattern, as if it started with `VALUES`: a parameter joins on
RDF terms (the decimal `41.0` does not match the integer `41` in a triple pattern, though
`?x = 41.0` is true), and `SELECT *` and `DESCRIBE *` include it. A new blank node (of `BNODE()`, or of `[]`
in a template) is none of those in a parameter, not even inside a triple term. `base` resolves relative IRIs
(a `BASE` in the query takes precedence). `max_solutions` bounds the solutions any step of the evaluation
may produce: `LimitExceededError` beyond it, instead of a runaway join that exhausts the memory. A
step that [stops early](#stopping-early) does not produce the others.

Errors: `QuerySyntaxError` with `.position` (a character index into `text`) for malformed queries and for
invalid ones: a grouped query whose `SELECT` or `HAVING` names a variable that is neither grouped nor
aggregated (`HAVING` does not see the names `SELECT` assigns), `AS ?x` where `?x` is already in scope, a
variable listed twice in `VALUES`, a blank node label used in two basic graph patterns, ...;
`GraphKindError` for a snapshot that is not a directed multigraph; `InvalidValueError` for unsupported
features (below), whatever the data is, and where a pattern reads [data that is not
RDF](rdf.md#the-mapping): an edge that fits the pattern, but whose key is not a predicate IRI, whose subject
is a literal or whose ends are no terms, or an attribute that no literal can stand for. It does not depend
on what the query returns: `ASK`, `COUNT(*)`, `SELECT` of the other end and the `WHERE` of an update fail
like `SELECT *`, unless they [stop](#stopping-early) before they come to such an edge. Edges that do not fit
do not matter. (`?a :next* ?b` asks for every edge of the graph, because every node has a path of length
zero to itself, and `?a :next+ ?b` for those of `:next`.) Weights, attributes of nodes and nodes without
triples are not RDF either, but no pattern can ask for them: a query does not see them, and `rdf.serialize`
refuses such a snapshot.

No text can exhaust the stack. Groups, subqueries, brackets in expressions and paths, argument
lists, collections, blank node property lists, reified triples and annotations nest at most 128
levels, all counted together; the first delimiter beyond that is a `QuerySyntaxError`. Triple terms
nest at most 64 levels, as in RDF documents. What a text repeats side by side (the operands of `||`
or `+`, the elements of a group, the branches of a `UNION`) has no limit.

Queries release the GIL; a snapshot is immutable, so threads can query it in parallel. The
first query that reads a predicate without a subject or object (`?s :age ?a`) builds an index of
the snapshot's edge keys, which is kept with the snapshot for the next queries.

### Results formats

| Format | Method | Holds |
|---|---|---|
| JSON | `to_json()`, `sparql.to_json(result)` | everything; also the answer of `ASK` |
| XML | `to_xml()`, `sparql.to_xml(result)` | all but control characters, which XML 1.0 cannot write (`InvalidValueError`); also the answer of `ASK` |
| TSV | `to_tsv()` | everything, in the syntax of Turtle: `<http://ex/a>`, `"chat"@fr`, `41` |
| CSV | `to_csv()` | the text of the values only: an IRI looks like a string of the same characters, and an unbound variable like an empty string; a triple term is `<<( s p "o" )>>` |

```python
people = rdf.parse("@prefix : <http://ex/> . :ann :age 41 ; :says 'hi, you'@en .", "turtle")
said = sparql.query(people, "SELECT ?who ?age ?text { ?who <http://ex/age> ?age ; <http://ex/says> ?text }")
assert said.to_csv() == 'who,age,text\r\nhttp://ex/ann,41,"hi, you"\r\n'
assert said.to_tsv() == '?who\t?age\t?text\n<http://ex/ann>\t41\t"hi, you"@en\n'
```

Every method writes what the Rust library writes, also for `sparql.Solutions` that a program puts together
itself (`InvalidValueError` for a name that no variable can have, a row of another length or a string that is
no node ID). CSV writes values as they are, as the Recommendation asks. A spreadsheet runs a cell that starts
with `=`, `+`, `-` or `@` as a formula: do not open results from data you do not trust in one.

### Datasets

The default graph is the snapshot's triples without a graph name; the named graphs are the graph
names of its [edge keys](rdf.md#the-mapping), and `GRAPH ?g` visits them in name order. `FROM`
merges the named graphs it lists into the default graph of the query, and `FROM NAMED`
restricts the named graphs. A graph that is listed twice counts once. A graph exists while it
holds a triple: the mapping has no empty graphs, and `GRAPH :none {}` has no solution, also after
`FROM NAMED :none`.

Several `FROM` graphs are merged as RDF merges graphs: they do not share blank nodes. A blank node
that two of them have, or that one of them shares with a graph of `FROM NAMED`, becomes a
different node for each graph it comes from, with labels of its own in results (`_:b0-1`,
`_:b0-2`), so a pattern does not join the graphs through it; `GRAPH :g { ... } GRAPH :h { ... }`
on the snapshot's own graphs does. Other blank nodes keep their labels. `USING` in an update
means the same.

### Triple terms and annotations

A *triple term* `<<( s p o )>>` is a term that stands for a triple, whether the graph has that triple
or not. A *reifier* is a resource with the property `rdf:reifies` and such a value, so that other
triples can say something about the triple, and an *annotation* is the reifier of a triple that the
graph has. These are terms of [RDF 1.2](rdf.md); the patterns of SPARQL 1.2 reach inside them.

| Pattern | Matches |
|---|---|
| `?r rdf:reifies <<( ?s ?p ?o )>>` | every reifier, with the parts of its triple |
| `<< ?s ?p ?o >> :source ?x` | what is said about a triple, in the graph or not; short for `[] rdf:reifies <<( ?s ?p ?o )>> ; :source ?x` |
| `<< ?s ?p ?o ~ ?r >> :source ?x` | the same, with `?r` for the reifier |
| `?s ?p ?o {\| :source ?x \|}` | what is said about a triple of the graph; short for `?s ?p ?o . << ?s ?p ?o >> :source ?x` |
| `?s ?p ?o ~ ?r {\| :source ?x \|}` | the same, with `?r` for the reifier |

```python
claims = rdf.parse(
    """
    PREFIX : <http://example.org/>
    :flu :causedBy :virus {| :source :icd ; :confidence 0.9 |} .
    << :cold :causedBy :rain >> :source :folklore .
    :bob :doubts <<( :flu :causedBy :virus )>> .
    """,
    "turtle",
)
prologue = f"PREFIX : <{EX}> PREFIX rdf: <{rdf.RDF}> "


def causes(pattern):
    return sparql.query(claims, f"{prologue} SELECT ?what ?cause {{ {pattern} }} ORDER BY ?what").rows


flu, cold = (EX + "flu", EX + "virus"), (EX + "cold", EX + "rain")
assert causes("<< ?what :causedBy ?cause >> :source ?source") == (cold, flu)
assert causes("?what :causedBy ?cause {| :source ?source |}") == (flu,)  # :cold is only reified
assert causes(":bob :doubts <<( ?what :causedBy ?cause )>>") == (flu,)

# Functions take triple terms apart and put them together.
assert causes(":bob :doubts ?t BIND(SUBJECT(?t) AS ?what) BIND(OBJECT(?t) AS ?cause)") == (flu,)
assert causes("?what :causedBy ?cause . :bob :doubts ?t FILTER(?t = TRIPLE(?what, :causedBy, ?cause))") == (flu,)

# Templates write them. This one adds a property to an annotation that is there.
g = claims.branch()
sparql.update(g, prologue + """
    INSERT { ?s ?p ?o ~ ?r {| :doubtedBy ?who |} }
    WHERE { ?s ?p ?o ~ ?r {| :source ?source |} . ?who :doubts <<( ?s ?p ?o )>> }""")
who = "SELECT ?who { :flu :causedBy ?cause {| :source :icd ; :doubtedBy ?who |} }"
assert sparql.query(g.commit("doubts"), prologue + who).column("who") == [EX + "bob"]
```

One triple can have several reifiers and annotations, written one after the other
(`?s ?p ?o ~ ?r {| ... |} {| ... |}`), and a triple term can be the object inside another one. A
blank node in a triple term of a pattern matches any term, as elsewhere. Only a triple whose predicate
is an IRI or a variable can be annotated, not a path. RDF has no triples about literals or triple
terms as subjects, so a pattern that asks for them has no solution.

Templates (`CONSTRUCT`, `INSERT`, `DELETE`) and `INSERT DATA` and `DELETE DATA` use the same forms. A
reifier without a name is a new blank node there, for every solution. Nothing in the workspace can be
that node, so it is a syntax error in what `DELETE` takes; name the reifier, as in the example.

- `TRIPLE(s, p, o)`, or `<<( s p o )>>` with variables and terms, is the triple term of three terms, and
  an error if they make no triple. `SUBJECT`, `PREDICATE` and `OBJECT` are its parts, and `isTRIPLE`
  tells whether a term is one.
- `=` compares triple terms part by part, and each part by value: `<<( :a :p 1 )>> = <<( :a :p 1.0 )>>` is
  true. They are different terms all the same, which a pattern, `DISTINCT` and `sameTerm` keep apart.
- `LANGDIR` is the base direction of a string (`"ltr"`, `"rtl"`, or `""` without one),
  `STRLANGDIR(text, language, direction)` makes a string with one, and `hasLANG` and `hasLANGDIR` tell
  whether a string has a language and a direction.

A text with triple terms that nest more than 64 levels is a `QuerySyntaxError`, and an expression or a
template that makes one is a `LimitExceededError`: no document could hold it.

An annotation stored as edge attributes (`:a :p :b {| :since 2019 |}` in Turtle) is queried as
the reifier triples `rdf.serialize` writes for it: `?r rdf:reifies ?t ; :since ?year`, with `?t`
the triple term `<<( :a :p :b )>>` and `?r` a blank node with the same label as in the
serialization. That label, like those of `BNODE()` and of templates, is used by no blank node of
the data, inside triple terms and as names of graphs included. `CONSTRUCT` results that contain
such triples fold back into annotations when they become a snapshot.

### SPARQL 1.2 and SPARQL 1.1

SPARQL 1.2 is not finished. Chronograph follows the working drafts of 22 December 2026 for queries and
updates, and those of 17 December (JSON), 10 December (XML) and 19 November 2026 (CSV and TSV) for the
results formats. A text can say which version it needs (`VERSION "1.2"`, `"1.2-basic"` or `"1.1"` among
the prefixes). That changes nothing, except that an unknown version is an error.

With one exception, every query of SPARQL 1.1 keeps its answer. Where the draft gives another one than the
Recommendation, the Recommendation decides: as a condition, a string with a language is true unless it is
empty, and an ill-typed number or boolean is false (the draft makes both an error), and `EXISTS` puts the
values of the solution in place of the variables (section 18.6).

The exception is how codepoint escapes (`\u0041`, `\U0001F600`) are read. SPARQL 1.1 (section 19.2) allows them
anywhere in the text and replaces them before it reads anything else. The W3C tests of SPARQL 1.2 require that
they stand only in IRIs and strings, and Chronograph follows these: there an escape is the character itself
(`"\u0022"` is a string of one quotation mark), and in a keyword, a variable or a prefixed name it is a
`QuerySyntaxError`.

### Order and determinism

Without `ORDER BY` the order of solutions is still deterministic: it depends only on the query,
its options and the content of the snapshot, not on its history, on earlier queries, on the
platform or on hash seeds, so two snapshots with the same content digest give the same rows in
the same order.
`ORDER BY` is stable, and orders terms of different kinds as: unbound, blank nodes, IRIs,
numbers, booleans, date-times, dates, strings, language-tagged strings, other literals, triple
terms (by subject, then predicate, then object). In a grouped query it takes the `SAMPLE` of a
variable that is not grouped. Numbers compare by exact value across `xsd:integer`, `xsd:decimal`,
`xsd:float` and `xsd:double` (NaN last), date-times on the time line.

Nothing depends on the environment: `NOW()` is the `now` option (an `xsd:dateTime` lexical form
or a `datetime`; without it `NOW()` is an error, because Chronograph never reads a clock),
`RAND()`, `UUID()` and `STRUUID()` are reproducible sequences of `seed` (one for a whole update
request), and `BNODE()` labels are
counters checked against the snapshot. `BNODE("x")` is one blank node in all expressions for a
solution (`BIND`, `FILTER`, `GROUP BY`, aggregates, `SELECT`, `ORDER BY`) and another one for every
other solution; joining solutions makes new ones.

### Values

Integers and decimals are exact (arbitrary precision); a decimal division is exact when the
quotient terminates, and otherwise rounded half to even to 28 significant digits. `xsd:float`
and `xsd:double` are IEEE 754. Numeric types are promoted as in XPath, and computed decimals are
written in canonical form (`2.0`, not `2`). `=` and `!=` compare literals of the supported
datatypes (strings, numbers, booleans, date-times, dates) by value: literals of different value
spaces are different (`"a" = 2` is false), while two different literals of an unsupported or
ill-typed datatype cannot be compared (an error, so the `FILTER` rejects the solution).
`?x IN (a, b)` is `?x = a || ?x = b`, and `NOT IN` is its negation. Constants in the list are
looked up, so a long list costs a solution hardly more than a short one. Errors in
expressions follow the specification: a `FILTER` that raises one rejects the solution, `BIND`
leaves the variable unbound, `&&` and `||` use the three-valued logic of section 17.2, and
`COALESCE` and `IF` absorb them as specified. `EXISTS` puts the values of the solution at hand in
place of its variables in the whole pattern (section 18.6), also in triple terms and in subqueries,
whether they project the variable or not; for a `MINUS` in the pattern they are constants, not variables
that both sides share, and for a path of length zero as well (`<<( :a :p ?o )>> :next? ?x` leads from the
term to itself, whether the graph has it or not).

### Regular expressions

`REGEX(text, pattern, flags)` and `REPLACE(text, pattern, replacement, flags)` are XPath's
`fn:matches` and `fn:replace`, on the regular-expression engine Chronograph shares with SHACL
(`chronograph_core::regex`). The pattern language is XML Schema's (`\p{Lu}`, `\d` as
`\p{Nd}`, `\i`, `\c`, class subtraction `[a-z-[aeiou]]`) with the XPath anchors `^` and `$`,
reluctant quantifiers and non-capturing groups; the flags are `s`, `m`, `i` and `x`, and `q`
(the pattern is a plain string). The text may be any string literal, and `REPLACE` keeps its
language tag. Matching takes time linear in the length of the text, also for `REPLACE` (which does not
read the rest of the text again after each match), so no pattern can make a query hang. A pattern whose
groups or class subtractions nest more than 128 levels deep, or that has more than 100,000 instructions
once its counted repetitions are expanded, is invalid; so is a replacement that uses so many groups of so
large a pattern that their positions would take more than 16 MiB. Matches can have to wait for the rest of
the text: for `a.*z|a` each `a` is one, unless a `z` follows. Their groups count towards the 16 MiB, and
where that is not enough, `REPLACE` keeps 16 bytes for each and reads it again for its groups.

In a replacement, `$N` is what group `N` matched and `$0` the whole match, and `\$` and `\\` are a
literal `$` and `\`. As the Recommendation defines it, `N` is "the decimal number formed by taking
all the digits that consecutively follow the `$` character", so zeros in front do not count: `$01`
is `$1`, and `$00` is `$0`. If there is no group `N`, it stands for the empty string up to 9; beyond 9
its last digit is literal and the rule applies to the digits before it. To write a digit after the
whole match, put the pattern in a group: `REPLACE("ab", "(ab)", "$10")` is `"ab0"`.

As in XPath, an invalid pattern or flag, a `REPLACE` pattern that matches the empty string and
an invalid replacement are errors of the expression (a `FILTER` rejects the solution, a `BIND`
leaves its variable unbound), not of the query. Two differences from the XPath 2.0 functions
that SPARQL 1.1 cites: back-references (`(a)\1`) are not supported (such a pattern is an error;
they would make matching exponential, and XML Schema has none), and the `q` flag and
non-capturing groups `(?:...)`, which XPath 3.1 added (SPARQL 1.2 cites it), are accepted. A
pattern is compiled once per query.

## Updates

`sparql.update(graph, text, *, base=None, now=None, seed=0, max_solutions=None)` applies an
update request to a workspace (a directed multigraph) and returns an `UpdateResult` with the
number of `operations` and the quads (triples in a graph) `deleted` and `inserted`: those that
each operation removed from the dataset and added to it, summed over the operations. A quad that
one operation deletes and inserts again counts as neither. The request is all or nothing: if any
operation fails, the workspace and its pending changes are unchanged.
Each operation sees the workspace as the operations before it left it, and within one
`DELETE` / `INSERT ... WHERE` the `WHERE` clause is evaluated first, then every deletion is
applied, then every insertion. `BASE` and `PREFIX` hold for the operations after them, until they
are declared again: `<x>` and `IRI("x")` in one operation are the same IRI.

```python
g = v1.branch()
result = sparql.update(
    g,
    f"""PREFIX : <{EX}>
    DELETE {{ ?p :age ?a }} INSERT {{ ?p :age ?b }} WHERE {{ ?p :age ?a BIND(?a + 1 AS ?b) }} ;
    INSERT DATA {{ GRAPH :people {{ :dave :knows :alice }} }}""",
)
assert result == sparql.UpdateResult(operations=2, deleted=3, inserted=4)
v2 = g.commit("a year later")
assert rdf.graphs(v2) == [EX + "people"]
change = cg.diff(v1, v2)
assert sorted(rdf.value(n) for n in change.added_nodes if n.startswith('"')) == [28, 35, 42]

# All or nothing: the second operation fails, so the first one is not applied either.
try:
    sparql.update(g, f"INSERT DATA {{ <{EX}x> <{EX}p> 1 }} ; DROP GRAPH <{EX}missing>")
except cg.InvalidValueError:
    pass
assert not g.uncommitted
```

Supported: `INSERT DATA`, `DELETE DATA`, `DELETE WHERE`, `DELETE` / `INSERT ... WHERE` with
`WITH`, `USING` and `USING NAMED`, `CLEAR`, `DROP`, `CREATE`, `ADD`, `MOVE` and `COPY`, each with
`SILENT` where the grammar allows it. Because the mapping has no empty graphs, `CREATE` of a new
graph changes nothing (and fails for a graph that exists, unless `SILENT`), and `CLEAR`, `DROP`,
`ADD`, `MOVE` and `COPY` fail for a named graph without triples unless `SILENT`. `LOAD` fails,
because Chronograph does not fetch documents (`LOAD SILENT` does nothing); fetch them yourself and
use [`rdf.append_into`](rdf.md#the-mapping).

The workspace stays under the [RDF mapping](rdf.md#the-mapping): every blank node gets the
label loading the resulting dataset would give it, so equal content has equal snapshots, and
reifier triples fold into annotations (edge attributes) where they can. Templates with a blank
node create a new one for each solution, with a label that nothing in the workspace uses, also not
inside a triple term or as the name of a graph.

An update changes what it says and nothing else. A workspace can hold more than RDF sees, and all of
that stays as it is: weights, attributes of nodes, nodes without triples, and edges that are no triples.
(`CLEAR`, `DROP`, `COPY`, `MOVE` and `ADD` read all edges of a graph, so such an edge in it is an error, as
for the pattern `?s ?p ?o`.) In particular:

- a triple keeps its weight as long as no update deletes it; a new triple is a parallel edge of
  weight 1;
- a node goes with its last triple unless it has attributes (a merge has to be
  [told so](rdf.md#merging-versions));
- a blank node that has attributes, a weight on one of its triples or an edge that is no triple keeps
  its label, and so do the blank nodes connected to it. No document gives such a structure, so there
  is no label that loading would give. If it is a reifier, it stays a node;
- a deleted triple leaves its annotation behind, as the triples of a reifier. If an attribute of it
  has no literal form (a list), the update is an error.

```python
roads = cg.Graph(directed=True, multigraph=True)
roads.add_nodes([EX + "a", EX + "b", EX + "unused"])
roads.set_node_attr(EX + "a", "visits", 7)
roads.add_parallel_edge(EX + "a", EX + "b", 42, key=EX + "road")
before = roads.commit("roads")
sparql.update(roads, f'INSERT DATA {{ [] <{EX}note> "checked" }}')
after = roads.commit("a note")
assert after.weight(EX + "a", EX + "b") == 42 and after.node_attrs(EX + "a") == {"visits": 7}
change = cg.diff(before, after)
assert len(change.added_nodes) == 2 and change.removed_nodes == []  # the blank node and "checked"
```

An operation costs what its `WHERE` clause reads, like a query, and what it changes: the triples, all
triples of the blank nodes in them and of those connected to these, and the annotations of the
triples. The size of the workspace does not matter, except for two indexes:

- The index of edge keys, which a pattern needs whose subject is unbound, unless its object is an IRI
  or a blank node, and which `CLEAR`, `DROP`, `CREATE`, `ADD`, `MOVE` and `COPY` need. A snapshot
  keeps it for later queries, but every operation that needs it builds its own.
- The index of the blank nodes inside triple terms and in the names of graphs, which an update needs
  that involves a blank node or an annotation. The first such update reads every node ID and edge key.
  The workspace, its versions and their branches keep the index, and later updates read only what has
  changed.

## What is supported

| Feature | Status |
|---|---|
| Prologue (`BASE`, `PREFIX`, `VERSION`) | supported |
| `SELECT` (expressions, `*`), `ASK`, `CONSTRUCT` (and `CONSTRUCT WHERE`), `DESCRIBE` | supported |
| `OPTIONAL`, `UNION`, `MINUS`, `FILTER`, `BIND`, `VALUES`, subqueries, `EXISTS`, `NOT EXISTS` | supported |
| Property paths: `/`, `\|`, `^`, `*`, `+`, `?`, negated property sets | supported |
| `GROUP BY`, `HAVING`, `COUNT`, `SUM`, `MIN`, `MAX`, `AVG`, `SAMPLE`, `GROUP_CONCAT` | supported (`SAMPLE` is the first value, `GROUP_CONCAT` in solution order) |
| `ORDER BY`, `DISTINCT`, `REDUCED`, `LIMIT`, `OFFSET` | supported |
| `FROM`, `FROM NAMED`, `GRAPH` | supported |
| Functions: term tests and accessors, `sameTerm`, `IN`, comparisons, arithmetic, string functions, `ENCODE_FOR_URI`, `langMatches`, numeric, date and hash functions, `IRI`, `BNODE`, `STRDT`, `STRLANG`, `UUID`, `STRUUID`, `RAND`, `NOW`, `IF`, `COALESCE`, `BOUND`, XSD casts | supported |
| `REGEX`, `REPLACE` | supported: XPath's `fn:matches` and `fn:replace` (see [regular expressions](#regular-expressions)) |
| SPARQL 1.2: triple terms, reified triples and annotations in patterns, templates and expressions; `TRIPLE`, `SUBJECT`, `PREDICATE`, `OBJECT`, `isTRIPLE`, `LANGDIR`, `STRLANGDIR`, `hasLANG`, `hasLANGDIR` | supported, after the [working draft of 22 December 2026](#sparql-12-and-sparql-11) |
| Results: typed rows, the JSON, XML, CSV and TSV results formats, triples and snapshots | supported |
| Update: every operation but `LOAD` | supported (see above) |
| `SERVICE` (federation), `LOAD`, entailment regimes, the protocol | not supported |

## Rust

```rust
use chronograph_core::sparql::{self, QueryOptions, Query, UpdateOptions};

let result = sparql::query(&snapshot, "SELECT ?s { ?s ?p ?o }", &QueryOptions::default())?;
let rows = result.solutions().unwrap(); // rows.get(i, "s") -> Option<&Term>
let json = result.to_json()?; // also to_xml, to_csv and to_tsv

// A query parsed once can run on many snapshots, for example on every version of a history.
let q = Query::parse("ASK { ?s <http://ex/p> ?o }", None)?;
let answers: Vec<bool> = versions
    .iter()
    .map(|v| q.run(v, &QueryOptions::default()).map(|r| r.boolean().unwrap()))
    .collect::<Result<_, _>>()?;

let mut g = snapshot.branch();
let stats = sparql::update(&mut g, "DELETE WHERE { ?s <http://ex/obsolete> ?o }", &UpdateOptions::default())?;
```

`QueryResult` is `Solutions`, `Boolean` or `Graph` (triples), with `to_json`, `to_xml`, `to_csv`,
`to_tsv`, `to_dataset` and `to_snapshot`; `Solutions::new` makes solutions of rows of terms. See the
[Rust API](https://yoichiozaki.github.io/chronograph/rustdoc/chronograph_core/sparql/index.html).

## Conformance and verification

The SPARQL 1.1 query and update tests of the W3C [rdf-tests](https://github.com/w3c/rdf-tests)
repository (29 directories of `sparql/sparql11`) are vendored under
`crates/chronograph-core/tests/data/w3c-sparql` with their license, and run by
`crates/chronograph-core/tests/sparql_w3c.rs`: all 524 tests pass. They are 68 positive
and 49 negative query syntax tests, 42 positive and 13 negative update syntax tests, 254 query
evaluation tests (the variables of a result, bound or not; solutions compared as multisets up to
blank node renaming, in order for `ORDER BY`; graphs by RDFC-1.0 isomorphism), 94 update
evaluation tests and 4 CSV results tests; the numbers of tests of every kind are pinned and were
counted independently with rdflib. The result of every query evaluation test is also written as
XML, JSON and TSV and read back.

The same holds for the tests of SPARQL 1.2 in that repository (all 10 test directories of `sparql/sparql12`, as
of 21 December 2026): 102 positive and 81 negative query syntax tests, 18 positive and 2 negative update
syntax tests, 65 query evaluation and 3 update evaluation tests, 271 in all. One of them,
`expression/not-not`, expects two errors where SPARQL 1.1 has a value (see
[above](#sparql-12-and-sparql-11)); the harness expects these two values instead.

The entailment, federation, protocol and service description suites were not vendored. These are
an unmodified subset of the W3C suite, run for software development: they are not a claim of
conformance.

`tests/python/test_sparql.py` compares Chronograph with [rdflib](https://rdflib.readthedocs.io/)'s
SPARQL engine, an independent implementation: 700 generated queries (every pattern, property
paths, filters, expressions with `REGEX` and `REPLACE`, aggregates, named graphs, `FROM`) over
generated datasets must give the same solutions as multisets (up to blank node renaming, numbers
by value), the same booleans and isomorphic graphs, and 250 generated update requests must leave
the same dataset. rdflib departs from the specification in more than a dozen places
(multiplicities of joins and of `*`, `?` and `!` paths, the scope of variables in nested groups,
error handling of `&&`, `DELETE WHERE` and the order of deletions and insertions among others);
the test module lists them, the generators avoid them, and a test pins each one, so that a fixed
rdflib shows up. For 250 more queries, with triple terms, reified triples and annotations, rdflib, which
has no triple terms, reads a copy of the data in which each one is an IRI and its parts are in a graph of
their own. The same module transcribes the definitions of property paths (section 18.4) and
compares the multisets they give for 500 generated paths, alone, joined with bindings of their
ends, in `OPTIONAL` and in `EXISTS`. The generated update requests run a second time on graphs with
weights, attributes and isolated nodes, which must stay.

Rust tests check that results do not depend on the history of a snapshot, atomicity, the
regular-expression functions and the results formats, patterns with nested triple terms against a
search that tries every triple for every pattern, and updates against a model: random datasets
with blank nodes (also in triple terms and as names of graphs), annotations and copies of the same
structure, and random updates of them. The result must have the content digest of loading the dataset
that a set of quads gives, and on graphs that hold more than RDF the same triples and all of the rest.

## Performance

### Stopping early

Solutions are found one after the other, and nothing is computed that nobody asks for. `LIMIT`, `ASK` and
`EXISTS` therefore cost what their answer needs, not what the whole pattern would: `LIMIT 10` of a chain of
joins follows ten chains, and `EXISTS` ends with the first solution. This holds for basic graph patterns,
joins, `OPTIONAL`, `UNION`, `GRAPH`, `FILTER`, `BIND`, `DISTINCT`, subqueries and paths from or to a node,
whatever operators are in them (`LIMIT 1` of `:n0 (:next+)? ?x` is `:n0` and follows no link). It changes no
order: `LIMIT 10` gives the first ten of the solutions that the query has without it. An edge that is no
triple is an error only where the evaluation comes to it.

```python
nodes = " . ".join(f":n{i} :next :n{i + 1}" for i in range(2000))
chain = rdf.parse(f"PREFIX : <{EX}> {nodes} .", "turtle")
first = f"PREFIX : <{EX}> SELECT ?a ?c {{ ?a :next ?b . ?b :next ?c }}"
assert len(sparql.query(chain, first + " LIMIT 5", max_solutions=5)) == 5  # no step went further
assert sparql.query(chain, first + " LIMIT 5").rows == sparql.query(chain, first).rows[:5]
path = f"PREFIX : <{EX}> SELECT ?x {{ :n0 (:next+)? ?x }}"
assert len(sparql.query(chain, path + " LIMIT 3", max_solutions=3)) == 3
```

Some answers need everything first: `ORDER BY`, `GROUP BY` and aggregates, the right side of a `MINUS`,
where a path between two variables can start (`?a :next+ ?b` at every subject of `:next`, and `?a :next* ?b`
at every node of the graph), and a predicate in a merge of several `FROM` graphs (its triples are sorted). A
query with `RAND`, `UUID`, `STRUUID` or `BNODE` is evaluated completely as well, because their values depend
on the order of the calls, except for subqueries without them.

### Measurements

On a generated dataset of 1,090,000 triples (200,000 entities) in one snapshot, selective stars
take about 10 ms, a chain of three joins over every entity (200,000 solutions) 0.77 s, a
closure from one node over the whole graph 0.57 s, and a ground update of 4,000 quads 38 ms. The
first query that reads a predicate alone or creates blank nodes (whose labels must occur nowhere in
the data) builds an index of the snapshot's edge keys (0.18 s here), which later queries on the
same version reuse. An update that creates 2,000 blank nodes took 0.2 s, most of it for the index
of blank nodes that the workspace keeps from then on, and a later one that creates a single one
0.1 ms. `LIMIT 10` of that chain took 0.03 ms and `ASK` 0.01 ms, and both 1.1 s before the engine stopped
early. See [the measurements](performance.md#sparql-05).
