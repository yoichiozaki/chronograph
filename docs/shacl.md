# SHACL

`chronograph.shacl` (Rust `chronograph_core::shacl`) validates the RDF a snapshot holds against
a [SHACL](https://www.w3.org/TR/shacl/) shapes graph (Shapes Constraint Language, W3C
Recommendation, 20 July 2017) and keeps the validation current as the data changes: a data-quality
gate for versioned knowledge graphs. `shacl.validator(data, shapes, *, policy="conservative",
graph=None)` returns an immutable `Validator` index. Like the other
[incremental indexes](semantics.md#advancing-an-index-attarget-and-update-policies), its
`at(target)` moves it to a descendant version: only the focus nodes whose results the commits'
changes can affect are validated again, found by following the shapes' paths backwards from the
changed triples, and the results always equal a fresh validation of the target.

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

`shacl.Shapes(source, format=None, *, base=None, graph=None)` compiles a shapes graph: a document
(text, UTF-8 bytes or a path, read like [`rdf.parse`](rdf.md); Turtle unless `format` or a path's
extension says otherwise) or a snapshot that holds RDF. The shapes graph is the default graph of
either, or [what `graph` selects](#the-data-graph). `validator` also takes a snapshot whose
default graph is the shapes graph directly. Compiled shapes are immutable and shared by every
validator built from them, and they do not follow versions: compile again after a commit that
changes the shapes. `owl:imports` is not followed.

SHACL Core is implemented in full:

- **Targets.** `sh:targetNode`, `sh:targetClass` (the SHACL instances of the class: nodes with an
  `rdf:type` that is the class or one of its subclasses through `rdfs:subClassOf*` in the data
  graph), `sh:targetSubjectsOf`, `sh:targetObjectsOf`, and implicit class targets (a shape that is
  a SHACL instance of `rdfs:Class` in the shapes graph targets the instances of itself).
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

**Recursive shapes** — a shape that refers to itself through `sh:node`, `sh:property`, `sh:not`,
`sh:and`, `sh:or`, `sh:xone` or `sh:qualifiedValueShape` — are rejected the same way, targeted or
not, because SHACL leaves their meaning undefined. A deactivated shape ends such a cycle: every
node conforms to it, whatever it refers to. SHACL-SPARQL (`sh:sparql`, SPARQL-based components) and SHACL
Advanced Features are not implemented: their triples are ignored.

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
  results are not reported (no `sh:detail`), only the one of the component that used them.
- **Triple terms** (RDF 1.2) are values like any other, but no `sh:nodeKind` matches them.
- A shape's `sh:message` values are copied as they are (SHACL Core has no message templates).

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

Commits that change other graphs do not touch the validation. A graph that the snapshot does not
hold is empty, and `at` follows what later versions put into it; a string that cannot name a graph
(a literal, an IRI with a space) and a selection without any graph raise `InvalidValueError`.
Annotations that the mapping folds into edge attributes are not triples of the data graph.
Validators read the snapshot's persistent adjacency directly, so no version needs an index of its
own. Validating a snapshot that is not a directed multigraph raises `GraphKindError`, and a parallel
edge that the shapes read and that is [no triple](rdf.md#the-mapping) raises `InvalidValueError`: one with
the predicate of a path or of a target at a node that leads to a result, or any edge from a node with a
closed shape. `at` fails on the versions on which a new validation fails.

Results are `ValidationResult` named tuples whose terms are node IDs (an IRI, `_:label`, or a
literal in canonical N-Triples, see [terms](rdf.md#terms-and-values)):

| Field | Meaning |
|---|---|
| `focus_node` | `sh:focusNode` |
| `path` | `sh:resultPath`: the predicate IRI of a predicate path, any other path in SPARQL property path syntax with full IRIs (`^<http://ex/p>`, `(<http://ex/p>/<http://ex/q>)*`), the predicate of a triple that `sh:closed` does not allow, or `None` |
| `value` | `sh:value`: the value node that caused the result, or `None` (cardinality and other results about all the values) |
| `source_shape` | `sh:sourceShape` |
| `constraint_component` | `sh:sourceConstraintComponent`, such as `sh:MinCountConstraintComponent` (full IRIs) |
| `severity` | `sh:resultSeverity`: `shacl.VIOLATION`, `shacl.WARNING`, `shacl.INFO` or any IRI the shape gives |
| `messages` | `sh:resultMessage`: the shape's `sh:message` literals |

`results` are sorted by focus node, source shape, component, path, value, severity and messages,
and `results_for(node)` returns those of one focus node. `conforms` is true when there is no
result of any severity. `report()` returns the report graph (`sh:ValidationReport` with
`sh:conforms` and one `sh:ValidationResult` per result, paths written as SHACL paths) as the
root snapshot of a new lineage, to serialize with `rdf.serialize`.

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
```

- **The results** are those of validating the snapshot that
  [`materialize`](ontology.md#reasoning) makes, for every version. That snapshot is not made: it would
  be a child of its version, on a branch that no later version descends from, so that a validator could
  not follow. The validator reads the triples from the relation in which the reasoner holds them.
- **Updates** start from the entailed triples that changed, and look for the focus nodes that they can
  affect as [below](#incremental-validation). `at` takes a snapshot and moves the validator's
  `reasoner`, or it takes a reasoner that has moved already, so that several validators, or a validator
  and your own code, share one: `v.at(reasoner.at(target))`.
- **Two policies.** The reasoner maintains or rebuilds its entailments under its own policy. That of the
  validator says what it does with their changes: `"conservative"` rebuilds when a triple that the
  shapes read is not entailed any more. A change of the class hierarchy needs no rebuild here, because
  the types that nodes gain or lose by it are among the changed triples.
- **Closed shapes** (`sh:closed`) see every entailment: under OWL 2 RL that includes
  `x owl:sameAs x` for every node, which `sh:ignoredProperties` can allow.
- The reasoner has the graphs that it was made for, so `validator` takes no `graph` with it, and
  `Validator.graph` returns them. `Validator.reasoner` is `None` for a validation of a snapshot.
  `at` and `changes` need the same profile and graphs (`IndexMismatchError` otherwise).

## Incremental validation

The validation of a focus node against a shape reads the triples along the shape's paths, the
paths of the shapes it refers to, the `rdf:type` triples (and the class hierarchy) of the values
`sh:class` checks, and every triple of the focus node when the shape is closed. Compiling the
shapes builds one automaton over all of them: its transitions are the forward and inverse steps of
the paths (with the links from a value to the shapes that check it), and every state records what
the validation reads at a node in that state (`rdf:type`, every outgoing triple, or those of a
predicate).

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
- the update's work exceeds half the work of the last full validation in the validator's
  history, and at least 4,096 units ([work budgets](semantics.md#work-budgets));
- under the `"conservative"` policy (the default), a commit on the way removes a triple whose
  predicate the shapes read (any triple if a shape is closed) from a graph of the data graph.
  `"dynamic"` maintains insertions and removals alike.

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
| `work` | work units: adjacency entries (or facts of the reasoner) the validation and the searches examined, plus search steps |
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
shapes, and so are those of two documents that say the same with the same node IDs. The cost follows
the results that `at` replaced between the two versions, not the number of all results.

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

The SHACL Core tests of the W3C [data-shapes test suite](https://w3c.github.io/data-shapes/data-shapes-test-suite/)
are vendored under `crates/chronograph-core/tests/data/shacl` with their license
(`LICENSE.md`; `scripts/vendor_w3c_shacl.py` fetches them) and **all 98 pass, none excluded**:
`core/complex` 2, `core/misc` 5, `core/node` 32, `core/path` 13, `core/property` 38,
`core/targets` 7 and `core/validation-reports` 1. The numbers are pinned and were counted
independently with rdflib. Each report graph is compared with the expected one by isomorphism
after the filtering the suite prescribes, messages included; every test is also validated
incrementally, from an empty version of the data to the full data and back, and must give the
same results. These are an unmodified subset of the W3C suite, run for software development: they
are not a claim of conformance.

[pyshacl](https://github.com/RDFLib/pySHACL) 0.40.2, a pinned test dependency
(`requirements-test.txt`), is an independent oracle: on 60 random data graphs validated against a
shapes graph that uses every Core component, the 2,553 results agree as multisets of (focus node,
path, value, source shape, component, severity), and so does `conforms`. The syntax rules have a
file of shapes graphs of their own, 9 well-formed and 105 not, at least one per rule
(`tests/data/shapes_graphs.trig`): the compiler, the W3C's shapes graph for shapes graphs and
pyshacl must agree on each, except on the listed rules that the other two do not check. The
comparisons with pyshacl are skipped without it; `scripts/verify.py` installs it. Randomized version histories — 24 histories of
30 branching versions in Rust, each version validated from its parent under both policies and
from the root of its history, and 72 versions in Python — are checked against a fresh validation
of every version, and fourteen [mutation controls](verification.md#mutation-controls) cover the
dependency search (inverse steps, nested shapes), target and class-hierarchy changes, the
conservative policy, sibling versions, the counters of a rebuild, unused shapes, qualified value
shapes, entailments that go or are no RDF, and the regular-expression engine. Selections of graphs are checked against snapshots that
hold the same triples in their default graph, version by version under both policies. Validators of
entailments are checked at every version of random histories of data and axioms, under both profiles and
policies, against the snapshot that has the entailments written down, and in Python against pyshacl on
the closure that owlrl computes (`inference="rdfs"` and `"owlrl"`).
The regular-expression engine is also checked against a backtracking reference matcher on random
patterns and texts.

## Costs and limits

- A fresh validation costs the triples its shapes read from every focus node, plus linear-time
  matching for `sh:pattern`. An update costs the backward searches from the changed triples and
  the validation of the candidates: tiny for a change that few focus nodes depend on, and as
  large as the number of focus nodes that read the changed triples — a node that thousands of
  others refer to, or a class whose hierarchy changes.
- Recursive shapes are rejected, and so are shapes nested more than 256 levels deep and paths
  nested more than 64 levels deep or of more than 10,000 steps (nodes that a path uses twice count
  twice); SHACL-SPARQL is not implemented, and `sh:datatype` checks the lexical forms of the XSD
  datatypes the RDF module knows (see above).
- On 131,364 triples (20,000 people and 50 organizations against four shapes with classes,
  patterns, ranges, a sequence and an inverse path), a fresh validation took 176 ms; inserting or
  deleting one random triple took 0.03–0.05 ms and a batch of 100 about 1.7 ms, while removing
  the email of a person that 5,000 others know (5,003 candidates) took 50 ms and removing the
  subclass axiom rebuilt in 122 ms. [Performance](performance.md#shacl-validation-05) has the
  measurements.

## WebAssembly

The [WebAssembly protocol](wasm.md) has an index kind and three operations:

| `op` | Fields | Result |
|---|---|---|
| `index` with `kind: "shacl"` | `snapshot` and `graph`, or `reasoner` (an index, whose entailments are validated); `shapes` (a snapshot) or `shapes_data` with `shapes_format` ("turtle") and `shapes_base`; `shapes_graph`, `policy` ("conservative") | `{index, kind, version, mode, policy, conforms, results, focus_nodes, graph, profile, stats}` (`results` is the number of results, `profile` that of the reasoner or `null`) |
| `index_at` | `index`, and `snapshot` or, for a validator of entailments, `reasoner` | the summary of the moved index |
| `index_read` | `index`, `node` (optional) | `{conforms, results: [{focus_node, path, value, source_shape, constraint_component, severity, messages}]}`, sorted; the results of the focus node `node` only if given |
| `shacl_changes` | `index`, `other`: two versions of one validation | `{version, added: [results], removed: [results]}` |
| `shacl_validate` | `data` (a snapshot) and `graph`, or `reasoner`; `shapes` or `shapes_data`, `shapes_format`, `shapes_base`, `shapes_graph` | `{conforms, results}`: a one-shot validation |
| `shacl_report` | `index` | the report graph as a new snapshot (serialize it with `rdf_serialize`) |

`graph` selects the data graph and `shapes_graph` the shapes graph: the node ID of a named graph,
`null` (the default) for the default graph, or an array of them for a union. Errors in
`shapes_data` are `RdfSyntaxError`s with UTF-16 positions; an ill-formed shapes graph is an
`InvalidValueError`.

## Rust

```rust
use chronograph_core::rdf::{Format, Graphs};
use chronograph_core::regex::Regex;
use chronograph_core::shacl::{self, Shapes, Validator};
use chronograph_core::UpdatePolicy;

let shapes = Shapes::parse(turtle, Format::Turtle, None)?;          // or from_snapshot, from_snapshot_graphs
let v = Validator::build_with(&snapshot, &shapes, UpdatePolicy::Dynamic, None)?;
for r in v.results().iter() {
    println!("{} {:?} {}", r.focus_node(), r.path(), r.constraint_component());
}
let graphs = Graphs::union([Some("urn:onto"), Some("urn:data")])?;   // None: the default graph
let of_graphs = Validator::build_on(&dataset, &graphs, &shapes, UpdatePolicy::Dynamic)?;
let entailed = Validator::from_reasoner(&reasoner, &shapes, UpdatePolicy::Dynamic)?;   // an ontology::Reasoner
let next = entailed.at_reasoner(&reasoner.at(&later)?)?;              // or entailed.at(&later)?
let moved = v.at(&later)?;                                           // stats(), mode(), results_for()
let feed = v.changes(&moved)?;                                       // ValidationChanges { version_id, added, removed }
let report = moved.report().to_snapshot("report")?;                   // or to_dataset()
let once = shacl::validate(&snapshot, &shapes)?;                     // a ValidationReport
let re = Regex::new(r"^\p{Lu}\w*$", "")?;                            // is_match, find, replace
```
