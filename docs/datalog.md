# Datalog

`cg.datalog(snapshot, program, *, policy="conservative", max_facts=10_000_000, max_work=1_000_000_000)`
(Rust `chronograph_core::datalog`) evaluates a **Datalog program** — facts and rules with
recursion, stratified negation and aggregates — over the relations of a snapshot, and returns an
immutable `Datalog` index that holds every relation the program defines. Like the other
[incremental indexes](semantics.md#advancing-an-index-attarget-and-update-policies),
`at(target)` moves it to a descendant version by maintaining the derived relations from the
commits' changes, and the result always equals a fresh evaluation on the target. `explain`
returns a derivation of any derived fact, down to the facts of the snapshot. How other rule engines
deal with a fact that is taken back:
[compared with other tools](alternatives.md#inferences-when-something-is-taken-back).

```python
import chronograph as cg

g = cg.Graph(directed=True)
g.add_nodes(["a", "b", "c", "d"])
g.add_edges([("a", "b", 1), ("b", "c", 2), ("c", "d", 3)])
g.set_node_attr("d", "label", "Exit")
v1 = g.commit("v1")

program = """
reach(X, Y) :- edge(X, Y).
reach(X, Z) :- reach(X, Y), edge(Y, Z).
exit(X) :- label(X, "Exit").
stuck(X) :- node(X), !exit(X), N = count : { reach(X, Y), exit(Y) }, N = 0.
"""
d = cg.datalog(v1, program, policy="dynamic")
assert d.relations() == {"exit": 1, "reach": 2, "stuck": 1}
assert d.count("reach") == 6 and d.relation("stuck") == []
assert d.contains("reach", ("a", "d"))
assert d.relation("reach", ("b", None)) == [("b", "c"), ("b", "d")]    # what b reaches
assert d.count("reach", (None, "d")) == 3

g.remove_edge("b", "c")
d2 = d.at(g.commit("v2"))
assert d2.mode == "incremental"
assert d2.relation("reach") == [("a", "b"), ("c", "d")]
assert d2.relation("stuck") == [("a",), ("b",)]
assert d.count("reach") == 6                    # the index of v1 is unchanged
```

## Programs

A program is a sequence of clauses, each ending with a period:

```text
@prefix ex: <http://example.org/> .           IRI prefixes (rdf, rdfs, owl and xsd are predeclared)
start("a").                                   a fact
reach(X) :- start(X).                         a rule: head :- body
reach(Y) :- reach(X), edge(X, Y), !blocked(Y).
deg(X, N) :- node(X), N = count : { edge(X, _) }.
far(X) :- deg(X, N), N >= 2, M = N * 2 + 1, M != 7.
// line comments and /* block comments */
```

- **Terms.** Variables start with an uppercase letter, or with `_` and a letter (`X`, `Node2`,
  `_tmp`). `_` alone is anonymous: a fresh variable at each occurrence, which inside a negated
  atom means "any value". Constants are strings (`"a"` or `'a'`, with the escapes `\n \t \r \\
  \" \' \uXXXX \UXXXXXXXX`), integers (128-bit, with an optional minus sign), floats (`1.5`,
  `-2e3`), `true` and `false`, IRIs in angle brackets (`<http://example.org/a>`) and prefixed
  names (`ex:a`, `rdf:type`). IRIs and prefixed names are strings: `ex:a`,
  `<http://example.org/a>` and `"http://example.org/a"` are the same constant.
- **Atoms** `r(t1, …, tn)` take variables, `_` and constants (`r` alone has no arguments).
  Relation names start with a lowercase letter, and a relation has one arity. Heads are atoms of
  relations the program defines (by facts or rules); the [snapshot relations](#snapshot-relations)
  cannot be heads, except that a program may define a relation `quad` of its own, which then hides
  the snapshot's. `not`, `true`, `false` and the names of the functions and tests below are reserved.
- **Body literals**, separated by commas:
  - atoms, and negated atoms `!r(…)` or `not r(…)`;
  - comparisons `=`, `!=`, `<`, `<=`, `>`, `>=` between expressions; `X = expression` assigns `X`
    when `X` is not bound yet;
  - the string tests `starts_with(S, P)`, `ends_with(S, P)` and `contains(S, P)`, which can be
    negated (`!contains(S, P)`);
  - aggregates `V = count : { body }`, `V = sum E : { body }`, `V = min E : { body }` and
    `V = max E : { body }`, whose body is a list of literals like a rule's and `E` any expression
    over its variables (`S = sum (W + 1) * 2 : { edge(X, _, W) }`).
- **Expressions**: variables, constants, `+ - * / %` on integers (`/` and `%` truncate toward
  zero), unary minus, parentheses, and the functions `strlen(S)` (in characters), `concat(S, …)`
  (one or more strings), `substr(S, start, length)` (in characters, from 0), `lower(S)`,
  `upper(S)`, `to_string(X)` and `to_int(X)` (of an integer or a decimal string).

## Snapshot relations

The program reads the snapshot through these relations (the EDB). Node IDs are strings, weights
integers, and attribute values any value an attribute holds: `int`, `float`, `bool`, `str`, and
lists and maps (as whole values, which equality compares exactly).

| Relation | Facts |
|---|---|
| `node(N)` | every node |
| `edge(U, V)`, `edge(U, V, W)` | every edge, with its weight; in a [multigraph](semantics.md#multigraphs) the projected edge and its weight |
| `pedge(U, V, K)`, `pedge(U, V, K, W)` | the parallel edges of a multigraph, by key, with their weight (none in a simple graph) |
| `triple(S, P, O)` | `pedge(S, O, P)`: a multigraph read as RDF triples |
| `quad(S, P, O, G)` | the same edges with the key split into the predicate `P` and the name `G` of the graph that holds the triple, `""` for the default graph (see [RDF](rdf.md#the-mapping)) |
| `attr(N, K, X)` | node `N` has attribute `K` with value `X` |
| `eattr(U, V, K, X)` | the edge has attribute `K` with value `X` (in a multigraph, the projected edge's attributes: parallel key ↦ record, see [multigraphs](semantics.md#multigraphs)) |
| `pattr(U, V, K, A, X)` | the parallel edge `K` has attribute `A` with value `X` |
| `label(N, L)` | the `label` attribute of `N` if it is a string, and every string of its `labels` list (the labels of the [query language](query.md)) |

- An undirected edge holds in both orientations (`edge(U, V)` and `edge(V, U)`), a self-loop
  once.
- A list-valued attribute is one fact whose value is the list; `label` is the only relation that
  reads list elements.
- **RDF.** An RDF graph is stored as a directed multigraph: every triple `(s, p, o)` is a
  parallel edge `s → o` keyed by the predicate IRI, and nodes are RDF terms (IRIs as plain
  strings, blank nodes as `_:b`, literals in N-Triples syntax). `triple(S, P, O)` reads the
  triples in subject–predicate–object order, and rules can derive triple-like relations of their
  own:

```python
kb = cg.Graph(directed=True, multigraph=True)
kb.add_nodes(["ex:Cat", "ex:Mammal", "ex:Animal", "ex:tom"])
rdfs = "http://www.w3.org/2000/01/rdf-schema#"
kb.add_parallel_edge("ex:Cat", "ex:Mammal", key=rdfs + "subClassOf")
kb.add_parallel_edge("ex:Mammal", "ex:Animal", key=rdfs + "subClassOf")
kb.add_parallel_edge("ex:tom", "ex:Cat", key="http://www.w3.org/1999/02/22-rdf-syntax-ns#type")
rules = """
t(S, P, O) :- triple(S, P, O).
t(C, rdfs:subClassOf, E) :- t(C, rdfs:subClassOf, D), t(D, rdfs:subClassOf, E).   // scm-sco
t(X, rdf:type, D) :- t(X, rdf:type, C), t(C, rdfs:subClassOf, D).                 // cax-sco
"""
owl = cg.datalog(kb.commit("kb"), rules)
types = [o for s, p, o in owl.relation("t") if s == "ex:tom" and p.endswith("#type")]
assert types == ["ex:Animal", "ex:Cat", "ex:Mammal"]
```

- **Named graphs.** The key of a triple in a [named graph](rdf.md#the-mapping) is the predicate, a
  space and the node ID of the graph's name. `triple` returns the key as it is, so a predicate
  written as a constant finds the default graph only. `quad(S, P, O, G)` splits it, so rules can
  select a graph, join within one, or keep counts and totals per graph. `G` is the name's node ID
  (the IRI, `_:b` for a blank node) or `""`, the name of no graph, for the default graph. The key that
  `pattr` takes is `concat(P, " ", G)` in a named graph and `P` in the default graph.

```python
from chronograph import rdf

sources = rdf.parse("""PREFIX : <urn:>
:x :says :a .   :g1 { :x :says :a , :b . :y :says :a }   :g2 { :y :says :c }""", "trig")
statements = cg.datalog(sources, """
size(G, N) :- quad(_, _, _, G), N = count : { quad(_, <urn:says>, _, G) }.
single(S, O, G) :- quad(S, <urn:says>, O, G), N = count : { quad(S, <urn:says>, O, _) }, N = 1.
""", policy="dynamic")
assert statements.relation("size") == [("", 1), ("urn:g1", 3), ("urn:g2", 1)]
assert statements.relation("single") == [
    ("urn:x", "urn:b", "urn:g1"), ("urn:y", "urn:a", "urn:g1"), ("urn:y", "urn:c", "urn:g2"),
]
```

## Semantics

- **Sets and fixpoints.** Relations are sets of facts, and the result is the least fixpoint of
  the rules, stratum by stratum: a relation may not depend on itself through a negated atom or an
  aggregate (stratified negation and aggregation), and negated atoms and aggregates read relations
  of lower strata only, whose facts are final.
- **Values.** Equality is exact and typed: `1 != 1.0` and `"1" != 1`. `<`, `<=`, `>` and `>=`
  compare numbers by value (an integer with a float too), strings by their UTF-8 bytes, and
  booleans (`false < true`); they are false for other pairs. Arithmetic is exact: an overflow, a
  division by zero, or an operand or function argument of the wrong type gives no value, and a
  literal with an expression without a value is false (so `X = 1 / 0` and `X != 1 / 0` both
  are). That includes the string tests, whose arguments must be strings: neither
  `contains(5, "x")` nor `!contains(5, "x")` holds. No wrapped or rounded result is ever derived.
- **Aggregates.** The variables of an aggregate's body that also occur outside every aggregate of
  the rule are its group variables; they must be bound before it. The aggregate ranges over the
  distinct assignments of the body's other variables (anonymous ones included): `count` counts
  them; `sum` adds the integer values of `E` (0 for a group without matches); `min` and `max`
  take the smallest and largest value in the order of values below (no value for a group without
  matches). A `sum` is exact in whatever order the values are added: only the total has to fit 128
  bits, not the sums on the way to it. The groups are computed on their own, for all their values at
  once, so the body has to say which values a group variable takes: it must stand in a positive atom
  inside the aggregate as well (or be assigned there). A comparison or a negated atom is not enough.
  `node(X), N = count : { node(Y), Y != X }` is refused; write
  `node(X), N = count : { node(X), node(Y), Y != X }`. A `sum` whose total does not fit or that meets a value that
  is not an integer, and a `min` or `max` that meets an expression without a value, have no value;
  a rule whose aggregate has no value derives nothing for that group.
- **Safety.** Every variable of a head, a negated atom, a test, a comparison or an aggregate's
  group must be bound by a positive atom, an assignment or an aggregate.
- **Errors.** Syntax errors, unsafe rules, arity mismatches and negation or aggregation through
  recursion raise `QuerySyntaxError` (Rust `Error::QuerySyntax`) with the position of the problem:
  a character index into the program in Python, a byte offset in Rust and a UTF-16 offset in
  [WebAssembly](wasm.md). Unknown relations, snapshot relations and facts
  or patterns of the wrong arity passed to `relation`, `count`, `contains` or `explain` raise `InvalidValueError`.
- **Order.** `relation(name)` returns the facts sorted by the order of values, column by column:
  booleans, then numbers (by value; an integer before an equal float; NaNs after every other number,
  those with a negative sign first), strings (by UTF-8 bytes), lists and maps. So `min` is a NaN only
  if a group has no smaller value, and `max` is one as soon as a group of numbers has one. Results never depend on hash order or threads.

- **Parts of a relation.** `relation(name, pattern)` returns only the facts that agree with the
  pattern, in the same order, and `count(name, pattern)` their number. A pattern has a value for
  each column, or `None` for any; values are equal as in `contains`, so `1` does not find `1.0`.
  The facts that start with the pattern's leading values are read directly, as in a join; the values
  after the first `None` filter them. So `("a", None)` costs what `a` has, and `(None, "a")` goes
  through the whole relation, though only what agrees becomes a Python object. If you often ask
  for the last column, let a rule turn the relation around.

## Evaluation

The program is split into strata in dependency order. A stratum is a relation defined only by
facts, one non-recursive relation, a set of mutually recursive relations, or one aggregate
literal, whose groups live in a hidden relation. Each rule is compiled to a join plan: every
atom is read through an index on the columns bound before it (each relation keeps a primary
index and the column orders its plans need), and filters (negated atoms, comparisons, tests,
aggregates) run as soon as their variables are bound.

The order of the atoms follows the sizes of the relations. A full evaluation plans the rules of a
stratum when everything they read from earlier strata is there, and counts, in one pass over each
relation, the facts that fit the constants of an atom and the different values of its variables. An atom
whose columns are all bound comes first, then the one with the fewest facts to expect for a binding, among
those that share a variable with what is bound; the others multiply what is there and wait. The order
in which you write the atoms decides only between equals. A relation of the stratum itself is not known yet;
it counts as large as the largest relation that the stratum reads. Values that are spread
unevenly can still mislead a plan. A rebuild plans again. An update keeps the plans until a relation that a rule reads
has 8 times the facts that it had when the rule was planned, or an eighth of them: the next update that needs the rule
counts the facts of this relation, plans the rules that read it anew and builds the column orders that are missing, all
of it part of its `work`. So an index that began on an empty graph does not keep the order that it guessed there. The rule sets of the
[reasoner](ontology.md) have fixed plans. The order changes the work, never the facts, their order or the explanations.

Recursive strata are evaluated semi-naively: every round joins only the facts derived by the
previous round with the others, and a fact's **rank** is the round that first derived it.

Values are interned and relations are persistent B+ trees of the interned tuples: a version of
the index shares every tree node its update did not touch with the version it came from, and
versions branched from one index never affect each other (`stats["copied_blocks"]` counts the
nodes an update copied or allocated).

## Incremental maintenance

`at(target)` computes the net changes of the snapshot relations the program reads between the
two versions (from the commits' deltas; relations the program does not read are ignored) and
pushes them through the strata in order, each stratum turning the changes of the relations it
reads into the changes of its own:

- **Non-recursive relations: counting.** Every fact stores its number of derivations (rule
  instances). A changed literal adds or removes the derivations through it, read with the
  literals before it in the new version and those after it in the old one, so a derivation whose
  literals changed together is counted once. A fact is deleted when its count reaches zero.
- **Recursive relations: delete and rederive, in rank order.** Every fact of a recursive stratum
  has a derivation whose premises in the stratum have lower ranks. The facts that lost a
  derivation through a lower literal are checked in increasing rank order: a fact is kept if it
  still has a derivation from facts of lower ranks (already checked, so kept for good) and the new
  lower relations, and deleted otherwise, which makes the facts derived through it candidates in
  turn. Facts that only derive each other cannot keep each other alive, since one of them has the
  smallest rank. Deleted facts that are still derivable from what remains are rederived, then
  the facts derivable from them and from the new lower facts are inserted semi-naively, with
  ranks above every rank in use. This is DRed (Gupta, Mumick and Subrahmanian, 1993) whose
  overdeletion stops at facts with another well-founded derivation, in the spirit of the
  forward/backward algorithm of Motik et al. (2019), without its backward search.
- **Negation and aggregates.** A negated atom or an aggregate reads a lower stratum that has
  already moved: it changes for the keys whose truth or value differs between the two versions.
  An aggregate recomputes, from its body in the new version, the groups whose matches changed
  (lost matches are found in the old version, gained ones in the new).

Policies:

- `"conservative"` (default) maintains insertions only: an update is incremental when the
  program has neither negation nor aggregates and no commit on the way deletes a fact of a
  snapshot relation the program reads (a removed node or edge, a changed weight, attribute or
  label); otherwise the index rebuilds with the reason, for example
  `edge ("b", "c") removed in version … (snapshot facts deleted)`. Only the facts count: a `label`
  attribute that goes while `labels` still lists the same label deletes no `label` fact, and
  removing an edge without attributes no `eattr` fact. (A [reasoner](ontology.md#named-graphs) over
  several graphs reads each triple of them once, so it is deleted when the last graph loses it. In a
  program of your own every parallel edge has facts of its own.)
- `"dynamic"` maintains every change incrementally.

Moving straight to `snapshot.without_history()` shares the facts and costs no work under
either policy. An empty commit, by contrast, is still a step and follows the policy above.

Under both policies an update rebuilds, with the reason, once what the new version loses is
expected to cost it more than a full evaluation ([when an update gives
up](#when-an-update-gives-up)), when its work exceeds `max_work`, or when it collects too
many possible new facts (see [costs and limits](#costs-and-limits)).

```python
c = cg.datalog(v1, program)                     # conservative, with negation and an aggregate
assert c.at(d2.snapshot).stats["reason"].startswith("the program uses negation or aggregation")
tc = cg.datalog(v1, "reach(X, Y) :- edge(X, Y).\nreach(X, Z) :- reach(X, Y), edge(Y, Z).")
moved = tc.at(d2.snapshot)
assert moved.mode == "rebuild" and moved.stats["reason"].startswith('edge ("b", "c") removed')
assert moved.relation("reach") == d2.relation("reach")
```

`stats` describes the operation that produced the index version (for a rebuild after an
abandoned update, both):

| Key | Meaning |
|---|---|
| `mode`, `reason` | `"build"`, `"incremental"` or `"rebuild"`; the rebuild reason or `None` |
| `version_steps` | commits between the previous version and the target (0 for a build) |
| `changed_facts` | snapshot facts of the relations the program reads that differ between the two versions, also when the index rebuilds (0 for a build) |
| `inserted_facts`, `deleted_facts` | derived facts added and removed, one per aggregate group included (every derived fact for a build) |
| `overdeleted_facts`, `rederived_facts` | recursive facts deleted because no derivation from lower ranks was left, and those of them that the new version has all the same, whichever round put them back |
| `derivations` | rule instances (matches of a rule body) enumerated |
| `iterations` | semi-naive rounds of the recursive strata |
| `work` | work units: tuples read by scans, probes of negated atoms and of aggregate groups, facts written |
| `copied_blocks` | tree nodes the update copied or allocated, without those of an index that only a new plan needs (0 for builds and rebuilds) |

### When an update gives up

What a version derives anew costs a full evaluation as much work as an update, so it is no reason to
stop. What a version loses costs only the update something: it goes through the
derivations that go, where a full evaluation goes through those that stay. An update therefore
estimates what its losses will still cost, and rebuilds when that is more than a full evaluation:

- **Before it starts**, by the number of snapshot facts that change. Applying one takes about 20
  units of work, and for a deleted one another 20 are expected for what was derived from it.
- **In a recursive relation**, by the facts *in doubt*, which have lost a derivation and are not
  checked yet. They are expected to cost what the checked ones did. Once a sixteenth of a full
  evaluation has been spent, those count as well that will still come into doubt: each fact checked so
  far has brought some others, on average, and as many are expected to follow each of the rest, and
  each of those in turn, but no more than are known by now, because waves of deletions die down.
  Before that, the checked facts say too little: they are the ones with the fewest derivations, and
  those after them may have many. Whatever is expected, the losses never take more than a full
  evaluation.
- **In a relation without recursion**, by the changed premises that are done. Their share of the work
  says what undoing all lost derivations will take, and a full evaluation saves about that much.

What an update reads in vain is bounded, too. It starts a rule with the changed fact, where a full
evaluation joins in an order of its own. In `pair(Y, Z) :- edge(X, Y, 1), edge(X, _, 2), edge(Z, _, 3)`
the last arc shares no variable with the others. If no node has arcs of weight 1 and 2, a full
evaluation reads the arcs of weight 1 once and is done, but an update reads all of them for every new
arc of weight 3. It rebuilds once it has read as much as a full evaluation without a result (for each
derivation that it finds, twice of what one takes in a full evaluation is granted). A relation for the
connected part keeps such updates small: `start(Y) :- edge(X, Y, 1), edge(X, _, 2)` and
`pair(Y, Z) :- start(Y), edge(Z, _, 3)`.

These bounds hold from one fact that is read to the next, not only between two changes. One new arc at a
hub, which a rule joins with every pair of its neighbors, ends an update at the same point as a thousand
arcs that are joined with a few facts each. The losses are estimated between two changes, or two facts in
doubt. If one of these takes the losses a sixteenth of a full evaluation further than they may go, the
update ends within it. Deriving again what was deleted too much may take another full evaluation.

The other side of the comparison is the last full evaluation in the index's history, scaled to the
number of facts that the version before the update has, less those that are expected to go. Updates
that only added facts, to a program without negation and aggregates, count as a continuation of it:
they made the derivations that a full evaluation makes for these facts. So an index that began empty
knows what its facts cost once it has some. In any case a full evaluation counts as at least a unit
for each fact, another four for one of a recursive relation, and 4,096 in all, however small the
version is. All of this is counted, not timed: the same versions always take the same way. A wrong
estimate costs time, never a result. [Performance](performance.md#when-an-update-gives-up-05) shows
what the estimates are worth for batches of up to 10,000 changes.

## What changed between two versions

`changes(other)` returns the facts that appear and disappear from one version to another as a
`DatalogChanges` with `version_id` (`other`'s), `added` and `removed`. Both have an entry for every
relation that the program defines, sorted like `relation(name)`:

```python
change = d.changes(d2)
assert change.version_id == d2.version_id
assert change.added == {"exit": [], "reach": [], "stuck": [("a",), ("b",)]}
assert change.removed["reach"] == [("a", "c"), ("a", "d"), ("b", "c"), ("b", "d")]
assert d2.changes(d).added == change.removed    # any two versions compare, in either direction
```

The record is immutable, and its own copy for `copy.copy` and `copy.deepcopy`: `added` and `removed`
are new dicts on every access. It does not pickle; the dicts do.

`other` is a version of the same program (`IndexMismatchError` otherwise; the policies and limits may
differ) anywhere in the lineage: a descendant, an ancestor or a sibling. The comparison walks the
trees that hold the facts of the two versions and skips the nodes that they share, so from a version
to one that `at` made from it, it costs the facts that changed and not the facts that there are. A
version that was rebuilt shares nothing, and its facts are read.

**Since when was there no way out?** `timeline` moves the index through the given descendants,
returning one `DatalogChanges` per step. `cg.datalog_history` follows just one relation's facts
through the [parent history](standing-queries.md#what-a-query-has-returned-query_history).
`pattern` narrows them as in `relation`: a value for each column, or `None` for any. It accepts the
policy and limits of `cg.datalog` (limits apply at each version), but its policy is `"dynamic"` unless
one is given. The columns are numbered from `"0"`; `since` is an optional starting version ID.

```python
assert d.timeline([d2.snapshot])[0].added["stuck"] == [("a",), ("b",)]
past = cg.datalog_history(d2.snapshot, program, "stuck", since=d.version_id)
assert [(s.row, s.since, s.until) for s in past.spans] == [
    (("a",), d2.version_id, None), (("b",), d2.version_id, None)
]
only_a = cg.datalog_history(d2.snapshot, program, "stuck", ("a",))
assert [s.row for s in only_a.spans] == [("a",)]
```

## Explanations

`explain(name, fact)` returns `None` if the fact does not hold, and otherwise one derivation of
it as a list of steps, the fact itself first. Every fact of the derivation appears in one step,
and a step lists the steps of its premises by index:

| Key | Meaning |
|---|---|
| `relation`, `fact` | the fact |
| `kind` | `"snapshot"` (a fact of a snapshot relation), `"fact"` (written in the program) or `"rule"` |
| `clause`, `text` | for facts and rules: the clause's number (from 0, in program order) and its text |
| `bindings` | for rules: the values of the rule's named variables in this instance |
| `premises` | for rules: the steps of the facts of the body's positive atoms, in order |

The other literals of the rule (negated atoms, comparisons, tests, aggregates) hold for the
bindings. A derivation is well-founded: in a recursive stratum it uses only premises of lower
ranks, and every path ends at snapshot facts or program facts. A step comes before the steps of all
its premises, one that several steps share after the last of them, so the indexes in `premises` are
always larger than the step's own, and the list read backwards derives every fact from facts it has
met. Among the instances that qualify, the first rule in program order and its smallest bindings (in
the order of values) are chosen. Explanations of the same fact may differ between an updated index
and a fresh evaluation, since ranks do; both are valid.

```python
steps = d.explain("reach", ("a", "c"))
assert steps is not None and [(s["relation"], s["fact"]) for s in steps] == [
    ("reach", ("a", "c")), ("reach", ("a", "b")), ("edge", ("b", "c")), ("edge", ("a", "b"))]
assert steps[0]["kind"] == "rule" and steps[0]["text"] == "reach(X, Z) :- reach(X, Y), edge(Y, Z)."
assert steps[0]["bindings"] == {"X": "a", "Y": "b", "Z": "c"} and steps[0]["premises"] == [1, 2]
assert d2.explain("reach", ("a", "c")) is None

shared = cg.datalog(v1, "r(1).  r(2) :- r(1).  r(3) :- r(1), r(2).").explain("r", (3,))
assert shared is not None
assert [(s["fact"], s["premises"]) for s in shared] == [((3,), [2, 1]), ((2,), [2]), ((1,), [])]
```

This explains one fact. Which atom of a rule is looked up first, and what that costs, is what
`datalog_explain` shows:

```python
plan = cg.datalog_explain(v1, program, run=True)
assert plan.work == cg.datalog(v1, program).stats["work"]
print(plan)
```

[Slow queries](slow-queries.md#the-rules-of-a-datalog-program) reads such a plan.

## Costs and limits

- A fresh evaluation costs the derivations its join plans enumerate, as in any semi-naive
  engine, and one pass over the relations that a join reads, for [their sizes](#evaluation), which `work`
  does not count; `max_facts` (derived facts, one per aggregate group included; 10,000,000 by default)
  and `max_work` (work units; 1,000,000,000 by default) bound it, and exceeding either raises
  `LimitExceededError` (Rust `Error::LimitExceeded`). Distinct facts count as they are
  collected, not just when a relation or a recursive round is complete. In an update,
  changes can cancel out. If the new keys collected for counts or aggregate groups would
  exceed the remaining fact limit, the index rebuilds to check the actual result. An update
  that would exceed `max_work` also rebuilds, and the rebuild may raise.
- `work` is exact: the same program, version and history cost the same number of units every time and on every
  machine, and `max_work` is compared with it. But it depends on the join plans, and a later version of the
  library may plan otherwise, so a program that comes close to `max_work` today may exceed it then, or
  stay far below. Leave room, and do not write numbers of units into tests.
- An update costs the derivations it gains or loses, the checks of the facts that lost one, and
  the rederivation and insertion of facts, plus `O(log n)` tree nodes copied per fact written.
  It is cheap when a change touches few derivations, such as inserting or deleting a few arcs of
  a large closure, and expensive when a change undoes most of the result: deleting arcs that
  hold up most of a transitive closure deletes and rechecks most facts. Such an update [gives
  up](#when-an-update-gives-up) after some of them and rebuilds.
- Counting stores one count per non-recursive fact, and ranks one integer per recursive fact.
- An index holds every value once, and only while a fact of its version or the program holds it: a
  replaced attribute value or a computed one goes with the last version that has it. An index that
  follows a stream without end (moved along at every
  [`without_history`](semantics.md#endless-histories-without_history)) stays as large as its facts.
  It takes at most 2³² − 1 different values.
- Parentheses, function calls and signs nest at most 128 levels deep, and a body (of a rule or an
  aggregate) holds at most 128 atoms, negated atoms and aggregates; a program beyond that is a
  syntax error with the position where it passes the limit. So is one with more than 65,535 variables
  in a rule or in the body of an aggregate, which are counted apart; every `_` counts as one, except
  in a negated atom. Everything else may have any length:
  the terms of a sum, the arguments of `concat`, the comparisons, tests and assignments of a body.
  Give a longer join a relation for a part of its atoms.
- [Performance](performance.md#incremental-datalog-05) has measurements.

## WebAssembly

The [WebAssembly protocol](wasm.md) has these operations:

| `op` | Fields | Result |
|---|---|---|
| `index` with `kind: "datalog"` | `snapshot`, `program`, `policy` ("conservative"), `max_facts`, `max_work` | `{index, kind, version, mode, policy, facts, relations: {name: count}, stats}` |
| `index_at`, `index_read` | `index_read`: `index`, `relation`, and `fact`, or `pattern` (`null` for any value) and `count` (false), all optional | `{facts: [...]}` (sorted; those that agree with `pattern`), `{count}` for their number, or `{contains}` for one fact |
| `datalog_changes` | `index`, `other`: two versions of one program | `{version, added: {name: [facts]}, removed: {name: [facts]}}` |
| `datalog_timeline` | `index`, `snapshots` | an array of `datalog_changes` feeds |
| `datalog_history` | `snapshot`, `program`, `relation`, `pattern`, `since`, `policy` ("dynamic"), `max_facts`, `max_work` | `{columns, spans, stats}` for the facts |
| `index_explain` | `index`, `relation`, `fact` | the steps above, or `null` |
| `datalog` | `snapshot`, `program`, `max_facts`, `max_work` | `{relations: {name: [facts]}}`: a one-shot evaluation |
| `datalog_explain` | `snapshot`, `program`, `run` (false), `max_facts`, `max_work` | `{rules, facts, work, rounds, text}`: [the plan](slow-queries.md#the-rules-of-a-datalog-program) of an evaluation |

Facts are arrays of values in the protocol's encoding: `$int` tags for integers outside
JavaScript's safe range (`BigInt` in the wrapper) and `$float` tags for integral floats (`Float64`),
also inside lists and maps, so that `1` and `1.0` stay two values and a fact that was read can be sent
back to `index_read` and `index_explain`. Program errors carry the position as a UTF-16 offset.

## Rust

```rust
use chronograph_core::datalog::{Datalog, DatalogOptions, Term};
use chronograph_core::UpdatePolicy;

let options = DatalogOptions::new().with_policy(UpdatePolicy::Dynamic).with_max_facts(1_000_000);
let d = Datalog::build_with(&snapshot, program, options)?;   // or chronograph_core::datalog(&snapshot, program)
let reach: Vec<Vec<Term>> = d.relation("reach")?;
let from_a = d.relation_matching("reach", &[Some(Term::from("a")), None])?;   // count_matching()
let moved = d.at(&later)?;                                    // stats(), mode(), explain(), contains(), count()
let change = d.changes(&moved)?;                              // DatalogChanges { version_id, added, removed }
let feeds = d.timeline(std::slice::from_ref(&later))?;
let past = chronograph_core::datalog_history_with(&later, program, "reach", None, options, None)?;
let plan = chronograph_core::datalog_explain(&snapshot, program, options, true)?;   // DatalogPlan, with Display
```
