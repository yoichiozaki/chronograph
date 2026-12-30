# SHACL

`chronograph.shacl` (Rust `chronograph_core::shacl`) validates the RDF a snapshot holds against
a [SHACL](https://www.w3.org/TR/shacl/) shapes graph (Shapes Constraint Language, W3C
Recommendation, 20 July 2017), whose constraints may be
[SPARQL queries](#constraints-that-are-sparql-queries), and keeps the validation current as the data
changes: a data-quality gate for versioned knowledge graphs.
`shacl.validator(snapshot, shapes, *, policy="conservative", graph=None, max_solutions=None)` returns an immutable `Validator`
index. Like the other
[incremental indexes](semantics.md#advancing-an-index-attarget-and-update-policies), its
`at(target)` moves it to a descendant version: only the focus nodes whose results the commits'
changes can affect are validated again, found by following the shapes' paths backwards from the
changed triples, and the results always equal a fresh validation of the target. How pySHACL, RDF4J and
GraphDB deal with changes: [compared with other tools](alternatives.md#validation-after-every-change).

```python
import chronograph as cg
from chronograph import rdf, shacl

EX = "http://example.org/"
shapes = shacl.Shapes("""
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix ex: <http://example.org/> .

ex:PersonShape a sh:NodeShape ;
    sh:targetClass ex:Person ;
    sh:property [
        sh:path ex:name ; sh:minCount 1 ; sh:maxCount 1 ; sh:datatype xsd:string ;
        sh:message "A person has one name."@en ;
    ] ;
    sh:property [ sh:path ex:email ; sh:pattern "^[^@ ]+@[^@ ]+$" ] ;
    sh:property [ sh:path ex:knows ; sh:class ex:Person ] .
""")

release1 = """
@prefix ex: <http://example.org/> .
ex:alice a ex:Person ; ex:name "Alice" ; ex:email "alice@example.org" ; ex:knows ex:bob .
ex:bob a ex:Person ; ex:email "bob at example.org" .
"""
g = cg.Graph(directed=True, multigraph=True)
rdf.load_into(g, release1, "turtle")
v1 = g.commit("release 1")

v = shacl.validator(v1, shapes, policy="dynamic")
assert not v.conforms and v.focus_node_count == 2
missing, malformed = v.results
assert (missing.focus_node, missing.path, missing.value) == (EX + "bob", EX + "name", None)
assert missing.constraint_component == shacl.SH + "MinCountConstraintComponent"
assert missing.severity == shacl.VIOLATION and missing.messages == ('"A person has one name."@en',)
assert malformed.value == '"bob at example.org"'
assert malformed.constraint_component == shacl.SH + "PatternConstraintComponent"

# Release 2 fixes Bob: only Bob is validated again.
release2 = release1.replace('ex:email "bob at example.org"', 'ex:name "Bob" ; ex:email "bob@example.org"')
rdf.load_into(g, release2, "turtle")
v2 = v.at(g.commit("release 2"))
assert v2.conforms and v2.mode == "incremental"
assert v2.stats["changed_triples"] == 3 and v2.stats["affected_focus_nodes"] == 1
assert v2.stats["removed_results"] == 2
assert v.result_count == 2                      # the validation of release 1 is unchanged

# The report as an RDF graph.
report = rdf.serialize(v.report(), "turtle", prefixes={"sh": shacl.SH, "ex": EX})
assert "sh:conforms false" in report and "sh:focusNode ex:bob" in report
```

## Shapes graphs

`shacl.Shapes(source, format=None, *, base=None, graph=None, contexts=None, expand_context=None,
rdf_direction=None, imports=None)` compiles a shapes graph: a document
(text, UTF-8 bytes or a path, read like [`rdf.parse`](rdf.md); Turtle unless `format` or a path's
extension says otherwise) or a snapshot that holds RDF. The shapes graph is the default graph of
either, or [what `graph` selects](#the-data-graph). `validator` also takes a snapshot whose
default graph is the shapes graph directly. Compiled shapes are immutable and shared by every
validator built from them, and they do not follow versions: compile again after a commit that
changes the shapes. What they [import](#shapes-graphs-that-import-others) has to be given with them.

Shapes in JSON-LD get the contexts that they refer to as in [`rdf.parse`](rdf.md#json-ld-11), because nothing
is fetched: `contexts` has the documents by their URLs, `expand_context` is an initial context, and
`rdf_direction` says what becomes of `@direction`. These options are for documents in JSON-LD only.

```python
terms = {"sh": shacl.SH, "ex": EX, "class": {"@id": "sh:targetClass", "@type": "@id"},
         "path": {"@id": "sh:path", "@type": "@id"}, "least": "sh:minCount", "property": "sh:property"}
document = '{"@context": "https://example.org/terms", "class": "ex:Person", "property": {"path": "ex:name", "least": 1}}'
named = shacl.Shapes(document, "jsonld", contexts={"https://example.org/terms": {"@context": terms}})
assert named.shape_count == 2
```

SHACL Core is implemented in full:

- **Targets.** `sh:targetNode`, `sh:targetClass` (the SHACL instances of the class: nodes with an
  `rdf:type` that is the class or one of its subclasses through `rdfs:subClassOf*` in the data
  graph), `sh:targetSubjectsOf`, `sh:targetObjectsOf`, and implicit class targets (a node that is
  a SHACL instance of `rdfs:Class` and of `sh:NodeShape` or `sh:PropertyShape` in the shapes graph
  targets the instances of itself).
- **Shapes.** Node shapes and property shapes, recognized as section 2.1 of the Recommendation
  says (SHACL instances of `sh:NodeShape` or `sh:PropertyShape`, subjects of targets and of
  constraint parameters, and the shapes other shapes refer to). A shape that no target leads to
  validates nothing, and nothing it reads makes an update look at a node; it must be well-formed
  all the same, so a library of definitions can be checked before anything uses it.
- **Paths.** Predicate, inverse (`sh:inversePath`), sequence (an RDF list of at least two paths),
  alternative (`sh:alternativePath` with a list of at least two), `sh:zeroOrMorePath`,
  `sh:oneOrMorePath` and `sh:zeroOrOnePath`, nested in any way. The blank node of an operator has
  that triple and no other, so a path never reads in two ways; the blank node of a sequence may
  have more, which are ignored.
- **Every Core constraint component**, with severities (`sh:severity`, `sh:Violation` by default),
  messages (`sh:message`, copied into every result of the shape) and `sh:deactivated`:

| Group | Components |
|---|---|
| Value type | `sh:class`, `sh:datatype`, `sh:nodeKind` |
| Cardinality | `sh:minCount`, `sh:maxCount` |
| Value range | `sh:minExclusive`, `sh:minInclusive`, `sh:maxExclusive`, `sh:maxInclusive` |
| String | `sh:minLength`, `sh:maxLength`, `sh:pattern` (with `sh:flags`), `sh:languageIn`, `sh:uniqueLang` |
| Property pairs | `sh:equals`, `sh:disjoint`, `sh:lessThan`, `sh:lessThanOrEquals` |
| Logical | `sh:not`, `sh:and`, `sh:or`, `sh:xone` |
| Shape-based | `sh:node`, `sh:property`, `sh:qualifiedValueShape` with `sh:qualifiedMinCount`, `sh:qualifiedMaxCount` and `sh:qualifiedValueShapesDisjoint` |
| Other | `sh:closed` with `sh:ignoredProperties`, `sh:hasValue`, `sh:in` |

A shapes graph that is not well-formed raises `InvalidValueError` (Rust
`Error::InvalidArgument`) naming the shape and the reason. The
[syntax rules](https://www.w3.org/TR/shacl/#syntax-rules) of the Recommendation for SHACL Core
decide:

- **Kinds.** A shape with `sh:path` is a property shape, any other one a node shape, declared or
  not. An instance of `sh:NodeShape` has no path and an instance of `sh:PropertyShape` has one;
  `sh:node` refers to node shapes and `sh:property` to property shapes. Only property shapes have
  `sh:minCount`, `sh:maxCount`, `sh:uniqueLang`, `sh:lessThan`, `sh:lessThanOrEquals` and
  `sh:qualifiedValueShape`.
- **Numbers of values.** The targets, `sh:message`, `sh:class`, `sh:hasValue`, the property pairs,
  `sh:node`, `sh:property`, `sh:not`, `sh:and`, `sh:or` and `sh:xone` may repeat; each value of a
  parameter is a constraint of its own. Every other property has at most one value: two
  `sh:minCount`, or two `sh:pattern` in one shape, are an error.
- **Types.** Counts and lengths are `xsd:integer` literals (and not negative), bounds are literals,
  `sh:pattern` and `sh:flags` are strings and valid; messages are strings, with or without a
  language tag; classes, datatypes, the predicates of property pairs, ignored properties and
  severities are IRIs; a target node is an IRI or a literal; `sh:deactivated` is `true` or `false`;
  lists and paths are well-formed.

These rules hold for every shape: also for one that no target leads to, and for a deactivated one.

A shapes graph can say that it needs what follows from the data graph (`sh:entailment`, section 1.5
of the Recommendation). A snapshot is validated as it is, so `validator` refuses such shapes for one
(`InvalidValueError`) and takes them for a [reasoner](#validating-what-an-ontology-entails), if the
regime is `http://www.w3.org/ns/entailment/RDFS`.

SHACL Advanced Features (targets that are queries, rules, functions), SHACL JavaScript Extensions
and what the drafts of SHACL 1.2 add are not implemented: their triples are ignored.

Points where the Recommendation leaves room, or where implementations differ:

- **Values are compared as SPARQL compares them** (`sh:minInclusive` and the other range
  components, `sh:lessThan`, `sh:lessThanOrEquals`): numbers across types, strings by code point,
  dates and times on the time line, with the [XSD value space](rdf.md#terms-and-values) of
  `chronograph.rdf`. A pair that is not comparable — a string and a number, an IRI and anything,
  an ill-typed literal — fails the constraint.
- **`sh:datatype`** accepts a literal of that datatype whose lexical form is valid, for the XSD
  datatypes the [RDF module](rdf.md#terms-and-values) knows (`xsd:integer`, `xsd:dateTime`,
  `xsd:byte`, ...); literals of other datatypes are taken as well-formed.
- **Boolean parameters** (`sh:closed`, `sh:uniqueLang`, `sh:qualifiedValueShapesDisjoint`) are on
  only for the lexical form `true`: `"1"^^xsd:boolean` is off, as the W3C test `uniqueLang-002`
  expects, and a value that is not an `xsd:boolean` is an error.
- **Results are a multiset**, not deduplicated: a value that fails `sh:lessThan` against two
  values of the other property gives two results, as do the results of a property shape that two
  node shapes share for the same focus node.
- **Nested shapes** (`sh:node`, `sh:not`, the logical components, qualified value shapes) count as
  conforming when validating the value against them gives no result of any severity; their own
  results are none of the validation, only the one of the component that used them. `explain` and
  reports with details [have them](#why-a-value-does-not-conform-to-a-nested-shape).
- **A class that is a shape only because it has constraints**, without the type `sh:NodeShape` or
  `sh:PropertyShape`, does not target its instances: section 2.1.3.3 asks for the type. pySHACL
  validates them.
- **Triple terms** (RDF 1.2) are values like any other, but no `sh:nodeKind` matches them.
- A shape's `sh:message` values are copied as they are; only the results of queries have
  [messages with values in them](#constraints-that-are-sparql-queries).

### Shapes graphs that import others

A shapes graph can name others with `owl:imports`, which are then part of it (section 3.1 of the
Recommendation). Nothing is fetched here either: `imports` has the graphs by their IRIs, each a document
(Turtle text or bytes, or a path, whose extension says the format), a snapshot, whose default graph it
is, or other `Shapes`. `missing_imports` lists what the shapes graph names and nobody gave:

```python
library = """
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
<> owl:imports <http://example.org/shapes/contact> .
<http://example.org/Named> sh:property [ sh:path <http://example.org/name> ; sh:minCount 1 ] .
"""
staff = """
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix ex: <http://example.org/> .
<http://example.org/shapes/staff> owl:imports <http://example.org/shapes/library> .
ex:StaffShape sh:targetClass ex:Employee ; sh:node ex:Named .
"""
assert shacl.Shapes(staff).missing_imports == [EX + "shapes/library"]
joined = shacl.Shapes(staff, imports={EX + "shapes/library": library})
assert joined.missing_imports == [EX + "shapes/contact"]
assert joined.shape_count == 3
```

- **Imports of imports** are followed, each IRI once, so graphs may import each other. The shapes graph itself
  counts as read under its own IRIs: the `base` of its document, the name of the graph that `graph` selects,
  and the IRI of which it says what that imports (`staff` above), if there is just one that it does not
  import itself. If it says that of several, give the `base`. `Shapes` that are
  imported bring along what they were given themselves; `imports` comes first if both have an IRI.
  An entry that nothing imports is not used.
- **A missing import is no error**, because the rest can often be used without it. It means less validation than the author
  wanted, so look at `missing_imports`. A shapes graph that is ill-formed without its imports is an error
  that names them.
- **The keys** are absolute IRIs, exactly as `owl:imports` has them. The key is the base of its document.
- **Blank nodes** of an import are none of the data and none of another graph, even if the labels are the same.

## Constraints that are SPARQL queries

SHACL-SPARQL, the second part of the Recommendation (sections 5 and 6), is implemented on the
library's own [SPARQL engine](sparql.md). A value of `sh:sparql` is a constraint of one shape: a
`SELECT` query whose solutions are the violations. A *constraint component* makes a kind of constraint
with parameters of its own, to be used like those of SHACL Core:

```python
order_shapes = shacl.Shapes("""
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix ex: <http://example.org/> .

ex:queries sh:declare [ sh:prefix "ex" ; sh:namespace "http://example.org/"^^xsd:anyURI ] .

ex:OrderShape sh:targetClass ex:Order ;
    sh:sparql [
        sh:message "The total is {?total}, but the lines add up to {?sum}." ;
        sh:prefixes ex:queries ;
        sh:select '''
            SELECT $this ?total ?sum WHERE {
                $this ex:total ?total .
                { SELECT $this (SUM(?price) AS ?sum) { $this ex:line/ex:price ?price } GROUP BY $this }
                FILTER (?total != ?sum)
            }''' ;
    ] ;
    sh:property ex:CurrencyShape .
ex:CurrencyShape sh:path ex:currency ; ex:noInstanceOf ex:Retired .

ex:NoInstanceOfComponent a sh:ConstraintComponent ;
    sh:parameter [ sh:path ex:noInstanceOf ; sh:nodeKind sh:IRI ] ;
    sh:validator [
        a sh:SPARQLAskValidator ;
        sh:message "{$value} is {$noInstanceOf}." ;
        sh:ask "ASK { FILTER NOT EXISTS { $value a $noInstanceOf } }" ;
    ] .
""")
orders = """
@prefix ex: <http://example.org/> .
ex:o1 a ex:Order ; ex:currency ex:EUR ; ex:total 30 ; ex:line [ ex:price 10 ] , [ ex:price 20 ] .
ex:o2 a ex:Order ; ex:currency ex:DEM ; ex:total 12 ; ex:line [ ex:price 5 ] .
ex:DEM a ex:Retired .
"""
g = cg.Graph(directed=True, multigraph=True)
rdf.load_into(g, orders, "turtle")
checked = shacl.validator(g.commit("orders"), order_shapes, policy="dynamic")
retired, wrong = checked.results
assert (retired.focus_node, retired.value) == (EX + "o2", EX + "DEM")
assert retired.constraint_component == EX + "NoInstanceOfComponent"
assert retired.messages == ('"http://example.org/DEM is http://example.org/Retired."',)
assert wrong.constraint_component == shacl.SH + "SPARQLConstraintComponent"
assert wrong.messages == ('"The total is 12, but the lines add up to 5."',)

# The second order gets its missing line. Only that order is validated again.
orders = orders.replace("[ ex:price 5 ]", "[ ex:price 5 ] , [ ex:price 7 ]")
rdf.load_into(g, orders, "turtle")
checked = checked.at(g.commit("a missing line"))
assert checked.results == [retired]
assert checked.mode == "incremental" and checked.stats["affected_focus_nodes"] == 1
```

- **Variables with values.** `$this` is the focus node, and in the query of a property shape `$PATH`
  is the path of the shape, wherever it is the predicate of a triple pattern. An `ASK` query runs for
  every value node, which is `$value`, and says whether it conforms. The parameters of a component
  are variables with the local names of their predicates; an optional one without a value has none.
  `$currentShape` is the node of the shape being checked, including when several shapes use the
  same component. Its blank nodes and those read from the shapes graph follow the same
  [sharing rules](#the-data-graph) as parameters. These variables keep their values in the whole
  query, inside `EXISTS` and subqueries too.
- **Prefixes** are those that `sh:prefixes` leads to in the shapes graph, through `owl:imports` as
  well (`sh:declare` with `sh:prefix` and `sh:namespace`), and those that the query itself declares.
- **What a query sees** is the [data graph](#the-data-graph) as its default graph. A query that
  uses `$shapesGraph` also sees one named graph: `GRAPH $shapesGraph { ... }` reads the triples
  selected when the shapes were compiled. Its name is the selected graph's IRI for a single
  IRI-named graph, otherwise `urn:chronograph:shapes`. No named graph of the data is exposed,
  even one with that name. `at` moves only the data, not the shapes, even if they originally
  came from the same snapshot. Triple terms, `<< ... >>` and `{| ... |}`
  match the triples of reifiers that the data graph has, such as those of a reifier with an IRI, and not
  annotations that are [stored as edge attributes](rdf.md#the-mapping).
- **Results.** Every value node for which an `ASK` query is false gives a result with this value, and
  every solution of a `SELECT` query gives one, equal ones too. A solution can say more about its result:
  `?value` is the value (without it that is the focus node for a node shape, and nothing for a property
  shape), `?path` the path if it is an IRI, and `?message` the message. Otherwise the messages are those
  of the constraint or the validator, else those of the component, else those of the shape. In all of
  them `{?name}` and `{$name}` stand for the values of the solution and of the parameters. `?failure`
  with the value true is no result but an error of the validation, `InvalidValueError`, also in a shape
  that is only checked for another one (`sh:not`, `sh:or`, `sh:node`, ...). Such a check ends with the
  first violation unless there are queries: then all of them run.
- **Components.** If a component has one parameter, each value that a shape gives it is a constraint.
  With several parameters a shape has at most one value for each, and all together are one constraint.
  The declaration of a parameter is a property shape, whose constraints (`sh:nodeKind` above) hold for
  these values. `sh:nodeValidator` and `sh:propertyValidator` have `SELECT` queries for one kind of
  shape, and `sh:validator` has an `ASK` query for the kind without one. If there are several
  validators for a kind, the first one by node ID counts (blank nodes come in an order that depends on
  what they say and not on their labels); without any the constraint is ignored, as the
  Recommendation says. A shape needs something that makes it one ([above](#shapes-graphs)); a parameter
  of a component does not.
- **Results depend on the data alone.** `NOW`, `RAND`, `UUID`, `STRUUID` and `BNODE` are errors. Where
  the order of solutions decides about a result (`LIMIT`, `OFFSET`, `SAMPLE`, `GROUP_CONCAT`, sums of
  floating-point numbers), solutions that `ORDER BY` leaves tied are taken in the order of their terms.
  There no two terms are equal: the same time as an `xsd:dateTime` and as an `xsd:dateTimeStamp` has the
  first of its node IDs, for `MIN` and `MAX` too. (Other queries leave such solutions as they were found.)
- **What is an error.** The Recommendation does not allow `MINUS`, `VALUES`, `SERVICE`, `AS` with a
  variable that has a value already, and subqueries that do not return all of these variables. Queries
  read the data graph, so `FROM` is not allowed either. `$PATH` can be the predicate of a triple pattern
  and nothing else, not even the predicate of a triple term. All of this, a query that is not valid, a prefix without a
  declaration and values that break the declaration of a parameter are reported when the shapes are
  compiled, with the name of the shape or component.

## Recursive shapes

A shape is recursive if it refers to itself, directly or through others. SHACL leaves the validation
of such shapes undefined and lets every implementation decide. Here the shapes of a cycle have their
**greatest solution**: a node conforms unless something shows that it does not. So this shape says
that everybody whom Alice knows, over any number of steps, has an email address, and people who know
each other do no harm:

```python
circle = shacl.Shapes("""
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:Reachable sh:targetNode ex:alice ;
    sh:property [ sh:path ex:email ; sh:minCount 1 ] ;
    sh:property [ sh:path ex:knows ; sh:node ex:Reachable ] .
""")
people = """
@prefix ex: <http://example.org/> .
ex:alice ex:email "alice@example.org" ; ex:knows ex:bob .
ex:bob ex:email "bob@example.org" ; ex:knows ex:alice , ex:carol .
"""
g = cg.Graph(directed=True, multigraph=True)
rdf.load_into(g, people, "turtle")
reached = shacl.validator(g.commit("Carol has no address"), circle, policy="dynamic")
assert [(r.focus_node, r.value) for r in reached.results] == [(EX + "alice", EX + "bob")]
rdf.load_into(g, people + 'ex:carol ex:email "carol@example.org" .', "turtle")
assert reached.at(g.commit("Carol has one")).conforms

try:
    shacl.Shapes("""
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix ex: <http://example.org/> .
        ex:Wins sh:property [ sh:path ex:move ; sh:qualifiedMinCount 1 ; sh:qualifiedValueShape ex:Loses ] .
        ex:Loses sh:not ex:Wins .
    """)
except cg.InvalidValueError as error:
    why = str(error)
assert "recursive through <http://www.w3.org/ns/shacl#not> (http://example.org/Loses -> " in why
```

- **Negation ends it.** On a cycle through `sh:not`, `sh:xone`, `sh:qualifiedMaxCount` or
  `sh:qualifiedValueShapesDisjoint` a node could conform because it does not. The proposals for a
  meaning of such cycles differ, and under each of them some nodes have no answer or several. They are
  an error that names the parameter and the shapes on the cycle. Shapes outside the cycle may negate
  its shapes, and the cycle may negate shapes that do not lead back to it.
- **Results** are those of shapes without recursion. A property shape that leads back to itself through
  `sh:property` reports every node on its way, each of them once for a focus node.
- A deactivated shape ends a cycle: every node conforms to it, whatever it refers to.
- **An explanation** goes one step at a time, as [for other nested shapes](#why-a-value-does-not-conform-to-a-nested-shape):
  `reached.explain` says for Bob that Carol does not conform, and for that result that Carol has no
  address. If the data has a cycle, such steps can lead back to where they began. The details of a
  report do not. Where results explain each other, `sh:detail` leads only to those that are as near to
  a result without details or nearer. So no result is a detail of itself, and each leads to
  what is wrong in the end, but it need not have every reason that `explain` gives for it.

## The data graph

The data graph is the default graph of the snapshot (see [the mapping](rdf.md#the-mapping)), or
what `graph=` selects: the named graph whose node ID is given, or the union of several graphs,
given as an iterable of node IDs in which `None` is the default graph. In a union a triple counts
once, however many of its graphs hold it, and a blank node that occurs in several of them is one
node. So the ontology, the shapes and the data can live in graphs of one versioned dataset:

```python
kb = """
PREFIX ex: <http://example.org/>
PREFIX sh: <http://www.w3.org/ns/shacl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
<urn:onto> { ex:Employee rdfs:subClassOf ex:Person . }
<urn:shapes> { ex:Named sh:targetClass ex:Person ; sh:property [ sh:path ex:name ; sh:minCount 1 ] . }
<urn:data> { ex:carol a ex:Employee . }
"""
g = cg.Graph(directed=True, multigraph=True)
rdf.load_into(g, kb, "trig")
first = g.commit("ontology, shapes and data")

named = shacl.Shapes(first, graph="urn:shapes")
# Only the ontology says that employees are persons.
assert shacl.validator(first, named, graph="urn:data").conforms
check = shacl.validator(first, named, graph=["urn:onto", "urn:data"], policy="dynamic")
assert [r.focus_node for r in check.results] == [EX + "carol"]

rdf.load_into(g, kb.replace("ex:carol a ex:Employee", 'ex:carol a ex:Employee ; ex:name "Carol"'), "trig")
check = check.at(g.commit("Carol has a name"))
assert check.conforms and check.mode == "incremental"
```

A blank node that a shape names, in `sh:hasValue`, in `sh:in` or as a parameter of a constraint
component, alone or inside a triple term, is a node of the data only if shapes and data
[share it](rdf.md#the-mapping): if they are graphs of one snapshot, or of versions of one lineage that
have the node in common. The blank nodes of a document, or of a snapshot with a history of its own,
are none of the data, even where the labels are the same (as they are for nodes that are described
alike):

```python
plant = """
PREFIX ex: <http://example.org/>
PREFIX sh: <http://www.w3.org/ns/shacl#>
<urn:shapes> { ex:Pump sh:targetNode ex:pump ; sh:path ex:partOf ; sh:hasValue _:plant . }
<urn:data> { ex:pump ex:partOf _:plant . }
"""
site = rdf.parse(plant, "trig")
assert shacl.validator(site, shacl.Shapes(site, graph="urn:shapes"), graph="urn:data").conforms
elsewhere = shacl.Shapes(plant, "trig", graph="urn:shapes")          # another plant
assert not shacl.validator(site, elsewhere, graph="urn:data").conforms
```

Commits that change other graphs do not touch the validation. A graph that the snapshot does not
hold is empty, and `at` follows what later versions put into it; a string that cannot name a graph
(a literal, an IRI with a space) and a selection without any graph raise `InvalidValueError`.
Annotations that the mapping folds into edge attributes are not triples of the data graph, for queries
either.
Validators read the snapshot's persistent adjacency directly, so no version needs an index of its
own. Validating a snapshot that is not a directed multigraph raises `GraphKindError`, and a parallel
edge that the shapes read and that is [no triple](rdf.md#the-mapping) raises `InvalidValueError`: one with
the predicate of a path or of a target at a node that leads to a result, or any edge from a node with a
closed shape. (What a check for another shape does not read, because it has found a violation, is no
error.) `at` fails on the versions on which a new validation fails.

Results are `ValidationResult` named tuples whose terms are node IDs (an IRI, `_:label`, or a
literal in canonical N-Triples, see [terms](rdf.md#terms-and-values)):

| Field | Meaning |
|---|---|
| `focus_node` | `sh:focusNode` |
| `path` | `sh:resultPath`: the predicate IRI of a predicate path, any other path in SPARQL property path syntax with full IRIs (`^<http://ex/p>`, `(<http://ex/p>/<http://ex/q>)*`), the predicate of a triple that `sh:closed` does not allow, the `?path` of a query, or `None` |
| `value` | `sh:value`: the value node that caused the result, the `?value` of a query, or `None` (cardinality and other results about all the values) |
| `source_shape` | `sh:sourceShape` |
| `constraint_component` | `sh:sourceConstraintComponent`, such as `sh:MinCountConstraintComponent` (full IRIs), or the component that the shapes graph defines |
| `severity` | `sh:resultSeverity`: `shacl.VIOLATION`, `shacl.WARNING`, `shacl.INFO` or any IRI the shape gives |
| `messages` | `sh:resultMessage`: the shape's `sh:message` literals, or the [message of a query](#constraints-that-are-sparql-queries) |
| `source_constraint` | `sh:sourceConstraint`: the value of `sh:sparql` that the result comes from, `None` for other constraints |

`results` are sorted by focus node, source shape, component, path, value, severity, messages and
source constraint, and `results_for(node)` returns those of one focus node. `sh:property` validates
the values of the shape that has it as focus nodes of their own, so a person whose address has no
zip code gives a result for the address. `conforms` is true when there is no
result of any severity. `report()` returns the report graph (`sh:ValidationReport` with
`sh:conforms`, `sh:shapesGraphWellFormed` and one `sh:ValidationResult` per result, paths written as SHACL paths) as the
root snapshot of a new lineage, to serialize with `rdf.serialize`. `sh:shapesGraphWellFormed` is always
true, because an ill-formed shapes graph does not compile. A blank node of the shapes graph and
one of the data are two nodes there as well, unless they share it.

## How much was validated

Data without a focus node conforms, and so does every version if a target has a misspelled name.
`focus_node_counts` has the number of focus nodes of each shape in `Shapes.targeted_shapes`, zero
included, and `severity_counts` the number of results of each severity that has some (a `Counter`, so the
others are zero). `at` keeps both current with the results, without another walk over the data:

```python
staffed = rdf.parse("""
@prefix ex: <http://example.org/> .
ex:ann a ex:Person ; ex:manages ex:bob , ex:cy .
ex:bob ex:email "bob@example.org" .
""", "turtle")
rules = shacl.Shapes("""
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:BossShape sh:targetClass ex:Person ; sh:property ex:Manages .
ex:Manages sh:path ex:manages ; sh:node ex:Reachable .
ex:Reachable sh:or ( [ sh:path ex:email ; sh:minCount 1 ] [ sh:path ex:phone ; sh:minCount 1 ] ) .
ex:TeamShape sh:targetClass ex:Taem ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .
""")
boss = shacl.validator(staffed, rules)
assert boss.focus_node_counts == {EX + "BossShape": 1, EX + "TeamShape": 0}      # ex:Taem?
assert boss.severity_counts == {shacl.VIOLATION: 1}
assert boss.severity_counts[shacl.WARNING] == 0
```

## One node

`check(node, shape)` validates one node against one shape on the version at hand, for a form or an
editor. The shape needs no target, and its targets do not matter. The answer is a list of the results
that a validation with this `sh:targetNode` has, empty if the node conforms:

```python
assert boss.check(EX + "bob", EX + "Reachable") == ()
(unreachable,) = boss.check(EX + "cy", EX + "Reachable")
assert unreachable.constraint_component == shacl.SH + "OrConstraintComponent"
```

A name that is no shape of the shapes graph is an `InvalidValueError`; a deactivated shape gives no
results. A node that the data does not have is checked like one without triples. Queries have the
[limit](#costs-and-limits) of the validator, here and in `explain`. The first `check` or
`explain` compiles the shapes that no target leads to; this is kept for the versions that follow.

## Why a value does not conform to a nested shape

A result of `sh:node`, `sh:and`, `sh:or`, `sh:xone` or a qualified shape names the value and the
component. `explain(result)` gives the results of the shapes inside, which say what is missing. It
computes them when it is called, and each can be explained in turn:

```python
(managed,) = boss.results
assert (managed.focus_node, managed.value) == (EX + "ann", EX + "cy")
assert boss.explain(managed) == (unreachable,)
assert [r.path for r in boss.explain(unreachable)] == [EX + "email", EX + "phone"]

detailed = rdf.serialize(boss.report(details=True), "turtle", prefixes={"sh": shacl.SH, "ex": EX})
assert detailed.count("sh:detail") == 2
```

| Component | What `explain` gives |
|---|---|
| `sh:node`, `sh:and` | the results of the shapes to which the value does not conform |
| `sh:or` | the results of all members |
| `sh:xone` | the results of all members if the value conforms to none; nothing if it conforms to several |
| `sh:qualifiedValueShape` with `sh:qualifiedMinCount` | the results of the value nodes that do not conform to the qualified shape |
| `sh:not`, `sh:qualifiedMaxCount` | nothing: the fault is that a node conforms, and a node that conforms has no results |
| all others | nothing |

- **Results do not name the constraint**, only its shape and component. If a shape has several constraints of the
  component, such as two `sh:node`, the answer has the results for all of them that fail, each once.
- **The version** is the one of the validator. A result of another version is explained by what holds here, so
  the answer can be empty: if the value conforms now, or if the focus node does not have it any more.
- **`report(details=True)`** has the explanation of every result as `sh:detail` (section 3.6.2.4), and those of
  the details too. Equal details are one node. The details are no `sh:result` of the report. A report with details can be much larger.


## Validating what an ontology entails

Of an ontology, SHACL reads the class hierarchy only: `rdfs:subClassOf`, for `sh:targetClass` and
`sh:class`. A node that is a person by `owl:equivalentClass`, by the domain of one of its properties or
by an inverse property is none for the shapes. Give `validator` an
[`ontology.Reasoner`](ontology.md#reasoning) instead of a snapshot to validate everything that the
reasoner entails under its profile, asserted triples included:

```python
from chronograph import ontology

school = """
PREFIX ex: <http://example.org/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
ex:teaches rdfs:domain ex:Person ; owl:inverseOf ex:taughtBy .
ex:logic ex:taughtBy ex:ann .
"""
g = cg.Graph(directed=True, multigraph=True)
rdf.load_into(g, school, "turtle")
term1 = g.commit("Ann teaches logic")
assert shacl.validator(term1, shapes).conforms  # no triple says that Ann is a person

reasoner = ontology.reasoner(term1, "owl-rl", policy="dynamic")
entailed = shacl.validator(reasoner, shapes, policy="dynamic")
assert [(r.focus_node, r.path) for r in entailed.results] == [(EX + "ann", EX + "name")]

rdf.load_into(g, school + 'ex:ann ex:name "Ann" .', "turtle")
moved = entailed.at(g.commit("Ann has a name"))         # moves the reasoner along
assert moved.conforms and moved.mode == "incremental" and moved.reasoner.mode == "incremental"
assert moved.results == shacl.validator(moved.reasoner.materialize(), shapes).results

past = shacl.history(moved.reasoner, shapes)            # since when, and until when
assert [(s.row, s.since, s.until) for s in past.spans] == [
    (tuple(entailed.results), term1.version_id, moved.version_id)]
```

- **The results** are those of validating the snapshot that
  [`materialize`](ontology.md#reasoning) makes, for every version. That snapshot is not made: it would
  be a child of its version, on a branch that no later version descends from, so that a validator could
  not follow. The validator reads the triples from the relation in which the reasoner holds them.
- **Updates** start from the entailed triples that changed, and look for the focus nodes that they can
  affect as [below](#incremental-validation). `at` takes a snapshot and moves the validator's
  `reasoner`, or it takes a reasoner that has moved already, so that several validators, or a validator
  and your own code, share one: `v.at(reasoner.at(target))`.
- **The history** (`shacl.history`) of a reasoner goes through the versions of its snapshot, from the
  root or `since`. Each is validated with what the profile, the rules and the graphs of the reasoner
  entail there. For the first of these versions the reasoner is made anew, and from there it moves.
- **Two policies.** The reasoner maintains or rebuilds its entailments under its own policy. That of the
  validator says what it does with their changes: `"conservative"` rebuilds when a triple that the
  shapes read is not entailed any more. A change of the class hierarchy needs no rebuild here, because
  the types that nodes gain or lose by it are among the changed triples.
- **Queries** of a shapes graph read the entailments as well. The SPARQL engine reads snapshots, so an
  update or a validation that has to run a query writes the entailed triples of its version into one
  first, for itself alone. That costs a pass over all of them, however small the change is.
- **Closed shapes** (`sh:closed`) see every entailment: under OWL 2 RL that includes
  `x owl:sameAs x` for every node, which `sh:ignoredProperties` can allow.
- **Shapes that require entailments** (`sh:entailment`) are accepted for the regime
  `http://www.w3.org/ns/entailment/RDFS`, under both profiles. Any other regime is an error, also
  `OWL-RDF-Based` and `OWL-Direct`: OWL 2 RL gives only a part of what they entail. pySHACL ignores
  the property.
- The reasoner has the graphs that it was made for, so `validator` takes no `graph` with it, and
  `Validator.graph` returns them. `Validator.reasoner` is `None` for a validation of a snapshot.
  `at` and `changes` need the same profile, graphs and [rules of your own](ontology.md#rules-of-your-own)
  (`IndexMismatchError` otherwise).

## Incremental validation

The validation of a focus node against a shape reads the triples along the shape's paths, the
paths of the shapes it refers to, the `rdf:type` triples (and the class hierarchy) of the values
`sh:class` checks, and every triple of the focus node when the shape is closed. Compiling the
shapes builds one automaton over all of them: its transitions are the forward and inverse steps of
the paths (with the links from a value to the shapes that check it), and every state records what
the validation reads at a node in that state (`rdf:type`, every outgoing triple, or those of a
predicate). Recursive shapes are cycles of the automaton.

**Queries** read the triples that can match their patterns, before or after a change. A pattern that is
connected to `$this`, `$value` or another variable with a value, directly or through the variables of
other patterns that have to match with it, continues the automaton like the path of a shape:
`$this ex:line/ex:price ?price` concerns the orders that lead to a changed price. That works through
`OPTIONAL`, `UNION`, subqueries and `EXISTS`, and for a variable in the place of a predicate, which
reads every triple of the node. So does a path that may have length zero, such as `$this ex:partOf* ?x`:
it leads from a node of the graph to itself, and any triple can make `$this` one. Next to a constant, only
a sequence of such steps does, as in `$this ex:partOf*/ex:sameAs? ex:plant`: a constant matches itself
wherever it is, but the steps meet in variables.

A pattern without a connection to a variable with a value, such as `?limit ex:maximum ?max` beside
`$this ex:total ?total`, can matter to every focus node, so a change of a triple that matches it
(by its predicate and its constants) concerns all focus nodes of the shapes that lead to the query. A
variable inside a triple term is no connection either: `?r rdf:reifies <<( $this ex:p ?o )>>` concerns
all of them when a reifier changes. Connect patterns where you can. Nothing is assumed about the results
of a query: an affected focus node is validated again as a whole.

`at(target)` computes the triples added and removed between the two versions (the net change of
every commit on the way, in the data graph) and finds the **candidates**: the (shape, focus node)
pairs whose validation can read a changed triple in either version, by a backward search of the
automaton over the target version from every state that reads or steps through each changed
triple, plus the focus nodes that gain or lose a target. The search runs on the target version
alone, yet finds the pairs whose old validation read a triple that is now gone: on any walk from a
focus node to a changed triple, the first changed triple is a starting point of the search as
well, and the walk up to it only crosses unchanged triples, present in both versions. The
candidates are validated again on the target and their old results replaced; every other result
is kept. The results are stored in a persistent tree keyed by shape and focus node, so a version
shares every tree node its update did not rewrite with the version it came from
(`stats["copied_blocks"]`), and versions branched from one validator never affect each other.

`at` rebuilds — validates the target from scratch and says why in `stats["reason"]` — when the
change can reach an unbounded number of focus nodes:

- an `rdfs:subClassOf` change alters the subclasses of a class the shapes use (a class target or
  a `sh:class` value): every instance of the class can gain or lose the target or the type (a
  validator of a [reasoner's entailments](#validating-what-an-ontology-entails) knows which do);
- a new `rdfs:subClassOf` edge leads, over the classes above it, to an edge that is [no
  triple](rdf.md#the-mapping): a class check may read it, and then `at` fails as a new validation does;
- the search takes more than half the work of a full validation, and at least 4,096 units ([work
  budgets](semantics.md#work-budgets)). The candidates that it finds are validated however many they
  are, since a full validation validates them as well;
- under the `"conservative"` policy (the default), a commit on the way removes a triple whose
  predicate the shapes read from the data graph (in a union of graphs, from the last one that has it).
  That is any triple if a shape is closed, or
  if a query has a variable in the place of a predicate, a negated property set, or a path that may
  have length zero.
  `"dynamic"` maintains insertions and removals alike;
- a merge on the way, or a move to another branch, changes which blank nodes of the constants in the
  shapes the data [shares](#the-data-graph);
- a query can fail on the data graph. That is so if an edge that it may read, by its predicate, is [no
  triple](rdf.md#the-mapping), or if the triple terms that its expressions make can exceed the limit of 64
  levels because the data has a term that is nested nearly as deep. Whether the query comes to such an edge
  depends on more than its solutions (a branch of a `UNION` is evaluated whether anything joins it or not,
  and the order of patterns follows from the sizes of the data), so every version that has one is
  validated from scratch, and `at` fails where a new validation does. For queries that say no predicate
  (`$this ?p ?o`, a path that may be empty), any other edge in the data graph is one of these; in a named
  graph it does no harm. The first update of a validator with queries looks at every edge of its version
  once, and the later ones follow the changes.

```python
c = shacl.validator(v1, shapes)                 # conservative
moved = c.at(v2.snapshot)
assert moved.mode == "rebuild" and moved.results == v2.results
assert moved.stats["reason"].startswith(
    'triple <http://example.org/bob> <http://example.org/email> "bob at example.org" removed in version'
)
assert c.with_policy("dynamic").at(v2.snapshot).mode == "incremental"
```

`stats` describes the operation that produced the validator version:

| Key | Meaning |
|---|---|
| `mode`, `reason` | `"build"`, `"incremental"` or `"rebuild"`; the rebuild reason or `None` |
| `version_steps` | commits between the previous version and the target (0 for a build) |
| `changed_triples` | triples of the data graph, or entailed triples, added or removed between the two versions (net), also when the validator rebuilds |
| `affected_focus_nodes` | candidates: (shape, focus node) pairs whose targets or reads the change touches |
| `validated_focus_nodes` | (shape, focus node) pairs validated: the candidates that are focus nodes in the target, or every pair for a build |
| `inserted_results`, `removed_results` | results the version has and the previous one had not, and the reverse, as multisets: a result that stays counts in neither, whether the version was updated or rebuilt (every result for a build) |
| `search_steps` | (node, state) pairs the dependency searches visited |
| `work` | work units: adjacency entries (or facts of the reasoner) the validation and the searches examined, plus search steps; for queries every evaluation and every triple that a pattern matched until the answer was known |
| `copied_blocks` | tree nodes the update copied or allocated (0 for builds and rebuilds) |

### New and resolved violations

`changes(other)` lists the results that `stats` counts, and between any two versions: a
`ValidationChanges` with `version_id` (`other`'s), `added` (the results of `other` that this version
does not have) and `removed` (the results of this version that `other` does not have). A gate can so
reject the violations that a change introduces and let those pass that were there before:

```python
release3 = release2.replace("ex:knows ex:bob", "ex:knows ex:bob, ex:carol")
work = v2.snapshot.branch()
rdf.load_into(work, release3, "turtle")
v3 = v2.at(work.commit("release 3"))
(new,) = v2.changes(v3).added
assert (new.focus_node, new.value) == (EX + "alice", EX + "carol")      # not a person
since_release1 = v.changes(v3)
assert since_release1.added == (new,) and list(since_release1.removed) == [missing, malformed]
```

The feed is the difference of two multisets, each sorted like `results`. `other` validates the same
data graph against the same shapes (`IndexMismatchError` otherwise) anywhere in the lineage, so a
branch compares with the version that it leaves. Two compilations of one shapes graph are the same
shapes, and so are those of two documents that say the same with the same node IDs (if they name blank
nodes, the data must share those of both or of neither). The cost follows
the results that `at` replaced between the two versions, not the number of all results.

**Which release broke the shape?** `timeline` gives one `ValidationChanges` per step.
`shacl.history` follows the results along the [parent history](standing-queries.md#what-a-query-has-returned-query_history).
It takes what `validator` takes, a snapshot or a [reasoner](#validating-what-an-ontology-entails) with
the shapes, data graph, policy and limit, and an optional starting version ID `since`. Each occurrence
of a result has its own span.

```python
fixed, broken = v.timeline([v2.snapshot, v3.snapshot])
assert len(fixed.removed) == 2 and broken.added == (new,)
past = shacl.history(v3.snapshot, shapes, since=v.version_id)
(still_open,) = [s for s in past.spans if s.until is None]
assert still_open.row == (new,) and still_open.since == v3.version_id
```

### A gate for a shared graph

The `check` of a [repository's](semantics.md#repositories) `publish` and `transaction` sees each version
before it becomes the tip, also one that was put together from the changes of two writers. With a validator,
only valid graphs, or graphs without new violations, get that far:

```python
import tempfile

def person(name, more=""):
    return f"PREFIX ex: <{EX}> ex:{name} a ex:Person {more} ."

with tempfile.TemporaryDirectory() as tmp:
    repo = cg.Repository.init(tmp)
    repo.publish("people", rdf.parse(person("ann", '; ex:name "Ann"'), "turtle"), base=None)
    valid = shacl.validator(repo.checkout("people"), shapes, policy="dynamic")

    def no_new_violations(version):
        new = valid.changes(valid.at(version)).added
        if new:
            raise ValueError(f"{len(new)} new violations, first at {new[0].focus_node}")

    with repo.transaction("people", implied_nodes=True, check=no_new_violations) as work:
        rdf.append_into(work, person("cy", '; ex:name "Cy"'), "turtle")
    try:
        with repo.transaction("people", implied_nodes=True, check=no_new_violations) as work:
            rdf.append_into(work, person("dan"), "turtle")
        raise AssertionError("not reached")
    except ValueError as error:
        assert str(error) == f"1 new violations, first at {EX}dan"
    assert repo.checkout("people").has_node(EX + "cy") and not repo.checkout("people").has_node(EX + "dan")
```

`valid` stays at the version from which it was made. A writer that publishes for a long time moves it on
now and then, `valid = valid.at(repo.checkout("people"))`, so that the checks start from a recent version.

## Regular expressions

`sh:pattern` and `sh:flags` use `chronograph_core::regex`, a regular-expression engine for the
syntax of XML Schema 1.1 (Part 2, Appendix G) with the extensions of XPath and XQuery Functions
and Operators 3.1 (`fn:matches`, `fn:replace`), which SPARQL's `REGEX` and `REPLACE` share:

- branches, groups, non-capturing groups `(?:...)`, the quantifiers `? * + {n} {n,} {n,m}` (at
  most 1,000 repetitions) and their reluctant forms (`*?`), `.`, and the anchors `^` and `$`;
- character classes with ranges, negation and subtraction (`[a-z-[aeiou]]`), where a hyphen that is
  part of neither is a character (`[a-]`, `[a-k-z]`) and `[^]` is an error, the escapes of XML
  Schema (`\d`, `\w`, `\s`, `\i`, `\c` and their complements), and the Unicode 18.0 general
  categories (`\p{Lu}`) and blocks (`\p{IsBasicLatin}`), generated from the Unicode Character
  Database by `scripts/gen_unicode_tables.py`;
- the flags `s`, `m`, `i` (case variants of characters and ranges; categories are unaffected),
  `x` and `q`; any other flag is an error.

Back-references are rejected: XML Schema has none, and they would make matching exponential.
Matching is a Pike VM over Thompson's construction, linear in the length of the text, so no
pattern can make a validation hang. Groups and class subtractions may nest 128 levels deep, and a
pattern may have 100,000 instructions once its counted repetitions are expanded (`a{3}` is `aaa`);
one beyond that is an error. A pattern matches anywhere unless anchored, and among the matches that
start leftmost, alternatives and quantifiers are preferred as a backtracking engine prefers them,
with one exception: an iteration of an unbounded loop never starts where the previous one started,
so when a loop's body can match the empty string the extent of a match and its groups can differ
from Perl-style engines (whether a pattern matches, and where, cannot). Syntax errors raise
`InvalidValueError` with the position of the character, counted from 0 in the pattern as it is
written (also with the `x` flag, which ignores its white space).

## Conformance and verification

The SHACL Core and SHACL-SPARQL tests of the W3C [data-shapes test suite](https://w3c.github.io/data-shapes/data-shapes-test-suite/)
are vendored under `crates/chronograph-core/tests/data/shacl` with their license
(`LICENSE.md`; `scripts/vendor_w3c_shacl.py` fetches them). **All 98 of SHACL Core pass, none
excluded**: `core/complex` 2, `core/misc` 5, `core/node` 32, `core/path` 13, `core/property` 38,
`core/targets` 7 and `core/validation-reports` 1. **All 23 of SHACL-SPARQL pass**
(`sparql/component` 4, among them a proposed one that no manifest lists, `sparql/node` 4,
`sparql/pre-binding` 14 including `shapesGraph-001` and `sparql/property` 1).
The numbers are pinned and were counted independently with
rdflib. Each report graph is compared with the expected one by isomorphism after the filtering the
suite prescribes, messages included; every test is also validated incrementally, from an empty version
of the data to the full data and back, and must give the same results. These are an unmodified subset
of the W3C suite, run for software development: they are not a claim of conformance.

[pyshacl](https://github.com/RDFLib/pySHACL) 0.40.2, a pinned test dependency
(`requirements-test.txt`), is an independent oracle: on 60 random data graphs validated against a
shapes graph that uses every Core component, the 2,553 results agree as multisets of (focus node,
path, value, source shape, component, severity), and so does `conforms`. On 40 further graphs and a
shapes graph with 8 constraints and 3 components that are queries, the 926 results agree as sets
(pyshacl reports equal solutions once, and leaves out the value where an `ASK` query rejects a value of
a property shape). The syntax rules have a file of shapes graphs of their own, 15 well-formed and 168
not, at least one per rule (`tests/data/shapes_graphs.trig`): the compiler, the W3C's shapes graph for
shapes graphs and pyshacl must agree on each, except on the listed rules that the other two do not
check. The comparisons with pyshacl are skipped without it; `scripts/verify.py` installs it.

The Recommendation defines variables with values by inserting a table of the values into every group of
the query. Queries here run with one plan for all focus nodes instead, so 800 random queries, half of
them with triple terms, are evaluated both ways for 10 to 14 nodes each. For recursive shapes there is
no oracle to ask (pyshacl stops after a few rounds of a shape, whatever the nodes, and takes the rest
for valid): 150 random sets of shapes are compared with a model of the definition, which starts with all
nodes and strikes out what fails until nothing does.

Randomized version histories are checked against a fresh validation of every version: 24 histories of
30 branching versions in Rust, each version validated from its parent under both policies and
from the root of its history; 600 random queries and 210 sets of recursive shapes over 5 to 8 versions
each; and 294 versions in Python, 72 of them with queries and 150 with recursive shapes.
[Mutation controls](verification.md#mutation-controls) cover the dependency search (inverse steps,
nested shapes, queries), recursive shapes, parameters of components, target and class-hierarchy
changes, the conservative policy, sibling versions, the counters of a rebuild, unused shapes, qualified
value shapes, entailments that go or are no RDF, blank nodes that shapes and data share or do not, and
the regular-expression engine. Selections of
graphs are checked against snapshots that hold the same triples in their default graph, version by
version under both policies. Shapes that name blank nodes, taken from any version of random histories
with merges, are checked on every other version against a model that knows what each version contains.
Validators of entailments are checked at every version of random histories
of data and axioms, under both profiles and policies, against the snapshot that has the entailments
written down (with a query among the shapes), their histories against validators made anew on every
version, and in Python against pyshacl on the closure that owlrl
computes (`inference="rdfs"` and `"owlrl"`).
The regular-expression engine is also checked against a backtracking reference matcher on random
patterns and texts.

## Costs and limits

`validator` and `history` take `max_solutions=None`, the [SPARQL limit](sparql.md#queries)
on solutions produced by any step of each query, not on the sum over focus nodes or on the
number of validation results. `None` sets no limit. Exceeding it stops validation with
`LimitExceededError` naming the shape. `at`, `with_policy` and copies keep the limit; after
a failed update the original validator is still usable.
With a limit, updates recheck every focus node whose validation can run a query: even rows
that never join with the focus node can exceed the limit. Core-only shapes still use the usual
dependency search. In Rust use `Validator::build_on_with_limit` or
`Validator::from_reasoner_with_limit`, with `Option<u64>` as the last argument.

When a query mentions `$shapesGraph`, the compiled shapes retain the selected triples sorted
by subject. A pattern without a bound subject can scan all of them.

- A fresh validation costs the triples its shapes read from every focus node, plus linear-time
  matching for `sh:pattern`. An update costs the backward searches from the changed triples and
  the validation of the candidates: tiny for a change that few focus nodes depend on, and as
  large as the number of focus nodes that read the changed triples — a node that thousands of
  others refer to, or a class whose hierarchy changes.
- A query costs an evaluation for every focus node, or for every value node if it is an `ASK` query. In
  the [measurements](performance.md#shacl-validation-05) that is up to about twice the time of a
  constraint of SHACL Core that says the same, fresh and in an update. A change that matches a pattern
  without a [connection](#incremental-validation) to the focus nodes costs as much as a fresh validation.
- A pattern of a query that is found by its predicate alone, such as `?limits ex:latest ?max`, needs the
  [index of the snapshot](sparql.md#queries), which is a pass over its triples. So
  an update that runs the query costs that pass, however small the change is. Start from a term
  (`ex:limits ex:latest ?max`) or from a connected variable where you can. `work` counts neither this pass
  nor the one that writes the entailments of a [reasoner](#validating-what-an-ontology-entails) down for
  queries.
- Shapes keep what they were compiled from, because other shapes graphs may import them and `check` may
  need shapes that no target leads to: the triples of a document, or the version of a snapshot (shared, not
  copied), with which blank nodes may be [shared](#the-data-graph) too. So the content of this version and the
  history before it stay as long as the shapes live. After a cut with
  [`without_history()`](semantics.md#endless-histories-without_history) compile them from the new root to
  let go of it; that is also the version whose blank nodes the later ones share. If a constraint names a
  blank node, an update past a merge reads the IDs of all nodes, unless the target contains the version
  of the shapes.
- Recursive shapes cost an evaluation for every shape and node that the focus node leads to, and
  another one when an assumption about it turns out wrong. They use a queue, not the stack, so ways may
  be long.
- Shapes nested more than 256 levels deep are rejected (a cycle counts as one level), and so are paths
  nested more than 64 levels deep or of more than 10,000 steps (nodes that a path uses twice count
  twice). `sh:datatype` checks the lexical forms of the XSD datatypes the RDF module knows (see
  above).
- On 131,364 triples (20,000 people and 50 organizations against four shapes with classes,
  patterns, ranges, a sequence and an inverse path), a fresh validation took 176 ms; inserting or
  deleting one random triple took 0.03–0.05 ms and a batch of 100 about 1.7 ms, while removing
  the email of a person that 5,000 others know (5,003 candidates) took 50 ms and removing the
  subclass axiom rebuilt in 122 ms. [Performance](performance.md#shacl-validation-05) has the
  measurements.

## WebAssembly

The [WebAssembly protocol](wasm.md) has these operations:

| `op` | Fields | Result |
|---|---|---|
| `index` with `kind: "shacl"` | `snapshot` and `graph`, or `reasoner` (an index, whose entailments are validated); `shapes` (a snapshot) or `shapes_data` with `shapes_format` ("turtle"), `shapes_base`, `shapes_contexts`, `shapes_expand_context` and `shapes_rdf_direction`; `shapes_graph`, `shapes_imports`, `policy` ("conservative") | `{index, kind, version, mode, policy, conforms, results, severity_counts, focus_nodes, focus_node_counts, missing_imports, graph, profile, stats}` (`results` is the number of results, `severity_counts` and `focus_node_counts` are objects of numbers by severity and by shape, `profile` that of the reasoner or `null`) |
| `index_at` | `index`, and `snapshot` or, for a validator of entailments, `reasoner` | the summary of the moved index |
| `index_read` | `index`, `node` (optional) | `{conforms, results: [{focus_node, path, value, source_shape, constraint_component, severity, messages, source_constraint}]}`, sorted; the results of the focus node `node` only if given |
| `shacl_changes` | `index`, `other`: two versions of one validation | `{version, added: [results], removed: [results]}` |
| `shacl_timeline` | `index`, `snapshots` | an array of `shacl_changes` feeds |
| `shacl_history` | `snapshot` and `graph`, or `reasoner`; `since`, `policy`, `max_solutions` and the shapes as for `index` | `{columns, spans, stats, missing_imports}` for the results |
| `shacl_validate` | `data` (a snapshot) and `graph`, or `reasoner`; `shapes` or `shapes_data`, `shapes_format`, `shapes_base`, `shapes_contexts`, `shapes_expand_context`, `shapes_rdf_direction`, `shapes_graph`, `shapes_imports` | `{conforms, results, missing_imports}`: a one-shot validation |
| `shacl_check` | `index`, `node`, `shape` | an array of the results of [one node](#one-node) for one shape |
| `shacl_explain` | `index`, `result` (an object from `results`) | an array of the results that [explain](#why-a-value-does-not-conform-to-a-nested-shape) it |
| `shacl_report` | `index`, `details` (false) | the report graph as a new snapshot (serialize it with `rdf_serialize`), with `sh:detail` if `details` |

`index` with `kind: "shacl"`, `shacl_history` and `shacl_validate` take `max_solutions` (default `null`).
`graph` selects the data graph and `shapes_graph` the shapes graph: the node ID of a named graph,
`null` (the default) for the default graph, or an array of them for a union. `shapes_imports` is an
object with the [graphs that the shapes import](#shapes-graphs-that-import-others) by IRI, each the handle of
a snapshot, a document in Turtle, or an object with a document in any format: `data`, `format` ("turtle") and, for JSON-LD,
`contexts`, `expand_context` and `rdf_direction`. The base of a document is its IRI. `missing_imports` in the
answers lists the IRIs that the shapes import and that nobody has given, sorted. Errors in
`shapes_data` and in these documents are `RdfSyntaxError`s with UTF-16 positions; an ill-formed shapes graph is an
`InvalidValueError`.

## Rust

```rust
use chronograph_core::rdf::{Format, Graphs};
use chronograph_core::regex::Regex;
use chronograph_core::shacl::{self, Shapes, ShapesGraph, Validator};
use chronograph_core::UpdatePolicy;

let shapes = Shapes::parse(turtle, Format::Turtle, None)?;          // or from_snapshot, from_snapshot_graphs
let library = ShapesGraph::parse(more, Format::Turtle, Some("http://example.org/library"))?;
let graph = ShapesGraph::parse(turtle, Format::Turtle, None)?.with_imports([("http://example.org/library".into(), library)])?;
let joined = Shapes::compile(&graph)?;                               // missing_imports()
let v = Validator::build_with(&snapshot, &shapes, UpdatePolicy::Dynamic, None)?;
for r in v.results().iter() {
    println!("{} {:?} {}", r.focus_node(), r.path(), r.constraint_component());
    let why = v.explain(r)?;                                         // the results of the shapes inside
}
let of_one = v.check("http://example.org/ann", "http://example.org/PersonShape")?;
let counts = (v.focus_node_counts(), v.severity_counts());
let graphs = Graphs::union([Some("urn:onto"), Some("urn:data")])?;   // None: the default graph
let of_graphs = Validator::build_on(&dataset, &graphs, &shapes, UpdatePolicy::Dynamic)?;
let entailed = Validator::from_reasoner(&reasoner, &shapes, UpdatePolicy::Dynamic)?;   // an ontology::Reasoner
let next = entailed.at_reasoner(&reasoner.at(&later)?)?;              // or entailed.at(&later)?
let moved = v.at(&later)?;                                           // stats(), mode(), results_for()
let feed = v.changes(&moved)?;                                       // ValidationChanges { version_id, added, removed }
let feeds = v.timeline(std::slice::from_ref(&later))?;
let past = shacl::history(&later, v.graphs(), &shapes, v.policy(), None, None)?;
let past = shacl::history_of_reasoner(&reasoner, &shapes, v.policy(), None, None)?;   // of what it entails
let report = moved.report().to_snapshot("report")?;                   // or to_dataset()
let detailed = moved.report_with_details()?;                         // with sh:detail
let once = shacl::validate(&snapshot, &shapes)?;                     // a ValidationReport
let re = Regex::new(r"^\p{Lu}\w*$", "")?;                            // is_match, find, replace
```
