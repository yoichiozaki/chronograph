# RDF

Chronograph reads and writes RDF 1.2 natively: [N-Triples], [N-Quads], [Turtle], [TriG] and
[RDF/XML], including triple terms, reifiers, annotations and directional language tags. It also reads
and writes [JSON-LD 1.1](#json-ld-11) without a network connection. A document
becomes a snapshot, so ontologies and knowledge graphs can be versioned, diffed, merged and
analysed like any other graph, and written back without losing anything. Canonicalization follows
[RDFC-1.0] (W3C Recommendation, 2024).

The Python module is `chronograph.rdf`, the Rust module `chronograph_core::rdf`, and the
WebAssembly API has the [`rdf_*` operations](wasm.md#operations). [SHACL](shacl.md) validates the
RDF a snapshot holds against shapes and keeps the validation current from version to version.
rdflib and Oxigraph read and write such files as well: [compared with them](alternatives.md#rdf-and-sparql).

[N-Triples]: https://www.w3.org/TR/rdf12-n-triples/
[N-Quads]: https://www.w3.org/TR/rdf12-n-quads/
[Turtle]: https://www.w3.org/TR/rdf12-turtle/
[TriG]: https://www.w3.org/TR/rdf12-trig/
[RDF/XML]: https://www.w3.org/TR/rdf12-xml/
[RDFC-1.0]: https://www.w3.org/TR/rdf-canon/

```python
import chronograph as cg
from chronograph import rdf

EX = "http://example.org/"
release1 = """
PREFIX : <http://example.org/>
PREFIX attr: <https://yoichiozaki.github.io/chronograph/attr#>
:flu a :Disease ;
    :label "Influenza"@en ;
    :causedBy :influenzaVirus {| attr:source "ICD-11" ; attr:confidence 9.0E-1 |} ;
    :symptom [ :label "fever"@en ] .
"""
g = cg.Graph(directed=True, multigraph=True)
rdf.load_into(g, release1, "turtle")
v1 = g.commit("release 1")

# Every triple is a parallel edge keyed by its predicate; the annotation became its attributes.
assert len(rdf.triples(v1)) == 5
assert v1.parallel_edge(EX + "flu", EX + "influenzaVirus", EX + "causedBy") == (
    1,
    {"source": "ICD-11", "confidence": 0.9},
)
assert '"Influenza"@en' in v1  # literals are nodes too

# A new release is one commit whose diff is exactly the triple-level change.
release2 = release1.replace('"ICD-11"', '"ICD-11 2025"').replace(":Disease ;", ":Disease, :ViralDisease ;")
rdf.load_into(g, release2, "turtle")
v2 = g.commit("release 2")
change = cg.diff(v1, v2)
assert change.added_nodes == [EX + "ViralDisease"] and change.removed_nodes == []
assert [(u, v, key) for u, v, key, _, _ in change.edge_attr_changes] == [
    (EX + "flu", EX + "ViralDisease", rdf.RDF + "type"),  # the new triple
    (EX + "flu", EX + "influenzaVirus", EX + "causedBy"),  # its annotation changed
]

# Writing it back loses nothing.
turtle = rdf.serialize(v2, "turtle", prefixes={"": EX})
assert ':causedBy :influenzaVirus {| attr:confidence 9.0E-1 ;' in turtle
assert rdf.parse(turtle, "turtle").content_digest() == v2.content_digest()
```

## The mapping

A snapshot holds RDF as a **directed multigraph**. The mapping is lossless in both directions
with the RDF 1.2 formats:
`parse(serialize(s))` gives `s` back for every snapshot that `parse`, `load_into` or `append_into`
made (after a merge, an append can leave [gaps in the labels](#merging-versions) of blank nodes that it
does not concern), and a snapshot that RDF cannot represent is rejected with an error that says why.

**Nodes.** Every term that is the subject or the object of a triple is one node. Its node ID is
the term's *node ID*, and the three kinds of terms cannot collide:

| Term | Node ID | Example |
|---|---|---|
| IRI | the absolute IRI itself | `http://example.org/flu` |
| blank node | `_:` and its label | `_:b8f3…` |
| literal | its canonical N-Triples form | `"Influenza"@en`, `"42"^^<http://www.w3.org/2001/XMLSchema#integer>` |
| triple term | its canonical N-Triples form | `<<( <http://ex/s> <http://ex/p> "o" )>>` |

Canonical forms make node IDs unique: language tags are lower case (RDF 1.2 compares them
case-insensitively), `xsd:string` literals have no datatype, and strings use the escapes of
canonical N-Triples. `rdf.term(node_id)` (Rust `Term::from_node_id` or the zero-copy
`TermRef::parse`) decodes a node ID and rejects anything that is not the canonical form of a
term.

**Edges.** Every triple is one **parallel edge of weight 1** from its subject to its object,
keyed by the **predicate IRI**. RDF graphs are sets, so a key occurs at most once between two
nodes. Downstream features ([Datalog](datalog.md), OWL 2 RL, SHACL, [SPARQL](sparql.md)) rely on
this shape: every triple is an edge, every subject and object a node.

**Datasets.** A dataset (N-Quads, TriG, JSON-LD) is **one snapshot**. A triple of a named graph is keyed by
the predicate IRI, a space and the graph name's node ID, for example
`http://example.org/p http://example.org/g` (`rdf.edge_key(p, g)`). IRIs contain no spaces, so
keys split unambiguously, and a release of a dataset is still one commit with one diff.
`rdf.triples(s, graph)` (Rust `RdfView::graph`) reads one graph and `rdf.graphs(s)` lists the
named graphs, which is what SPARQL's `GRAPH` and `FROM NAMED` need; Datalog rules read every graph
through [`quad(S, P, O, G)`](datalog.md#snapshot-relations).
[SHACL](shacl.md#the-data-graph) and the [reasoner](ontology.md#named-graphs) take the graphs they
read as `graph=` (type `rdf.GraphSelection`, Rust `rdf::Graphs`): a node ID, `None` for the default
graph, or an iterable of them for the union. Graph names are only part of
keys, never nodes, unless they also occur in triples. A dataset is a set of quads, so an empty
named graph is not represented (as in N-Quads).

`rdf.serialize` and `rdf.canonicalize` keep the **whole dataset** when `graph` is omitted.
Turtle, N-Triples and RDF/XML still refuse named graphs in that case. Pass `graph=None` for
the default graph, `graph="urn:g"` for a named graph, `graph=[None, "urn:g"]` for both,
or `graph="union"` for all graphs together. A missing graph is empty. The result is one
default graph, with each triple once. Blank nodes shared across graphs stay shared.
Annotations unfold into reifiers in their original graph before selection: selecting two graphs
with the same annotated triple keeps both reifiers, but only one copy of the triple.
For example, `rdf.serialize(s, "turtle", graph="urn:g")` writes just that graph.
In Rust, `rdf::serialize_graph`, `rdf::write_graph`, `rdf::canonicalize_graph` and
`Dataset::canonicalize_graph` take `GraphSelection::Dataset`, `Selected(graphs)` or `Union`.

**Annotations and edge attributes.** RDF 1.2 annotations describe a triple through a reifier:
`:s :p :o {| :source "A" |}` is `:s :p :o` plus `_:r rdf:reifies <<( :s :p :o )>>` and
`_:r :source "A"`. Such a reifier is folded into the **attributes of the triple's edge** when all
of this holds:

- the reifier is a blank node that occurs only as the subject of its own triples, all in the graph
  of the triple it reifies;
- exactly one of its triples is `rdf:reifies` with a triple term, and that triple is asserted in
  that graph;
- every other triple of the reifier has a literal object, and no predicate occurs twice;
- it has at least one such triple, and it is the only reifier of the triple that qualifies.

Everything else stays ordinary triples (IRI reifiers, a reifier with two values for one property,
reifiers of triples that are not asserted, nested annotations except the innermost). An attribute
key is the property IRI, or the local name for properties in the namespace
`https://yoichiozaki.github.io/chronograph/attr#` (`rdf.ATTRIBUTE_NAMESPACE`; keys are
percent-encoded there, so `attr:with%20space` is the key `with space`). Attribute values are:

| Literal | Attribute value |
|---|---|
| `xsd:string` | `str` |
| `xsd:boolean` in canonical form (`true`, `false`) | `bool` |
| `xsd:integer` in canonical form within 64 bits (`42`, `-7`) | `int` |
| `xsd:double` in canonical form (`9.0E-1`, `INF`) | `float` |
| anything else | a value object `{"@value": lexical, "@type": datatype}` or `{"@value": lexical, "@language": tag}` (plus `"@direction"`) |

So every literal comes back exactly as it was: `"0.9e0"^^xsd:double` and `1.50` keep their
lexical forms as value objects. When a snapshot is written, edge attributes become annotations
again (with reifier labels `r` and 32 hexadecimal digits derived from the triple, so writing is
deterministic, and `x` and a number if another blank node has that label, wherever it occurs), and
the rules above apply in reverse: a key is an absolute IRI or a name for the
attribute namespace, and a value must be one of the forms in the table. Lists, other maps, NaN
payloads and values that are not in normal form are rejected, and so is the key `rdf:reifies`,
which links the reifier to the triple: to say something else with it, add a reifier with its
triples instead of the attribute.

**Rejected snapshots.** `serialize` and `canonicalize` reject (`GraphKindError` or
`InvalidValueError`, with the reason) snapshots that are not directed multigraphs, node
attributes, isolated nodes, weights other than 1, keys that are not predicate IRIs (or
`predicate graph` pairs), literal or triple-term subjects, node IDs that are not canonical terms,
attribute values without a literal form, the attribute key `rdf:reifies`, attributes on a triple
whose object already nests 64 levels of triple terms (the reifier would need one more), and named
graphs in N-Triples or Turtle.
Nothing is ever dropped silently.

**Snapshots that hold more.** A workspace can hold other data beside its triples, and only the writers
above mind all of it. Whatever only reads triples looks at the parallel edges that it asks for, by graph,
subject, predicate and object: the patterns and paths of [SPARQL](sparql.md) queries and updates, the paths
and targets of [SHACL](shacl.md) shapes, and, for whole graphs, a shapes graph, a
[reasoner](ontology.md#reasoning), `ontology.align`, `repair` and `integrate`, and
`rdf.triples(s, graph)`. `rdf.quads(s)` asks for every graph and
`rdf.graphs(s)` for the named ones. The same rule holds for all of them:

- An edge that fits and is no triple is an `InvalidValueError`: its key is not a predicate IRI, its subject
  is a literal, a triple term or no term, its object is no term, or the name of its graph is neither an IRI
  nor a blank node. It is not counted as a triple, and not left out without a word either.
- An edge that does not fit does not matter, and nor do weights, attributes of nodes and nodes without
  triples.
- No edge fits a predicate that is no IRI (a literal, say, that a parameter or an earlier pattern of a query
  gives a variable) or a graph name that no graph can have, even if the key of an edge is the same text.
- The attributes of an edge are the triples of a reifier for SPARQL. If RDF cannot represent them (a list,
  or attributes of an edge that is no triple), a pattern that fits one of these triples is an error.

```python
from chronograph import sparql

g = cg.Graph(directed=True, multigraph=True)
g.add_nodes([EX + "flu", EX + "virus", "note 7"])
g.add_parallel_edge(EX + "flu", EX + "virus", 5, key=EX + "causedBy")
g.add_parallel_edge("note 7", EX + "flu", key="mentions")  # an edge of another kind
mixed = g.commit("triples and more")
assert len(sparql.query(mixed, f"SELECT * {{ ?s <{EX}causedBy> ?o }}")) == 1
for read in (rdf.triples, lambda s: sparql.query(s, "SELECT (COUNT(*) AS ?n) { ?s ?p ?o }")):
    try:
        read(mixed)
        raise AssertionError("not reached")
    except cg.InvalidValueError as error:
        assert "'mentions'" in str(error) or '"mentions"' in str(error)
```

**Blank nodes.** Blank node labels are local to a document, so the parser replaces them with
**stable labels**: blank nodes that share a triple form a component, each component is
canonicalized with RDFC-1.0, and its nodes are labelled `b` followed by 32 hexadecimal digits of
the SHA-256 hash of the component's canonical N-Quads (64 if two components share 32), `x` and a
number for the second and later copies of an isomorphic component, and `_` and the canonical
number for components of several blank nodes. A label depends only on its component, so:

- **isomorphic documents give equal snapshots**: the same `content_digest()`, whatever their
  blank node labels and statement order;
- **re-importing a changed document keeps the labels of every unchanged component**, so
  release-to-release diffs stay small.

**Shared blank nodes.** A label describes a blank node, it does not identify it: `[ a :Person ]` in
two documents gets one label and is two persons. The versions of a lineage, on the other hand, are
one dataset that its commits edit, and a blank node keeps its label through every edit. So two
versions share the blank nodes of the last version that both contain (their common ancestor, or a
later version that has come to a side by a merge): one that this version has is the same one in both,
whether it occurs now in a triple, in a triple term or as the name of a graph, and whatever became of
the triples that it had. Any other label that both have names two blank nodes. A history that
[`without_history()`](semantics.md#endless-histories-without_history) has started contains the version
that was cut; what that one contained is not known any more. This rule decides wherever two snapshots
meet: in [`ontology.integrate`](ontology.md#integration) and `repair`, and for the constants of
[SHACL shapes](shacl.md#the-data-graph).

**Imports.** `load_into(graph, ...)` replaces the content of a workspace with a document,
changing only what differs: nodes, triples and annotations that stay the same are not touched,
so the next commit's diff is the triple-level change. It is all or nothing: after an error the
workspace is unchanged. In a diff, each triple is a parallel-edge record in `edge_attr_changes`
keyed by its edge key (see [multigraphs](semantics.md#multigraphs)), and `added_edges` /
`removed_edges` list node pairs that gained their first or lost their last triple.

**Appending.** `append_into(graph, ...)` adds a document to what the workspace holds, for feeds from
several sources. Concatenating documents would not do: their base IRIs, prefixes and blank node
labels are local, and `_:person` in two documents names two persons.

```python
feeds = cg.Graph(directed=True, multigraph=True)
for feed in ('_:person <http://ex/name> "Ann" .', '_:person <http://ex/name> "Ben" .'):
    rdf.append_into(feeds, feed, "turtle")
both = feeds.commit("two feeds")
assert {t.object for t in rdf.triples(both)} == {'"Ann"', '"Ben"'}
assert len({t.subject for t in rdf.triples(both)}) == 2  # two persons
```

The result is the [merge](https://www.w3.org/TR/rdf11-mt/#shared-blank-nodes-unions-and-merges) that
RDF 1.1 Semantics defines, brought under the mapping as a whole, so it equals `load_into` of one
document with the statements of both:

- blank nodes of the document are new ones, also those inside triple terms and those that name
  graphs. Appending a document twice therefore adds its blank nodes twice;
- a triple without blank nodes that is there already (in the same graph) stays one triple;
- an annotation becomes the attributes of its edge as [above](#the-mapping). When both sides
  annotate one triple, there are two reifiers, and both stay ordinary triples.

It is all or nothing, like `load_into`: after an error the workspace and its uncommitted changes are
as before. Like a SPARQL [update](sparql.md#updates), an append writes only what the document changes
and leaves alone what RDF does not see (weights, attributes of nodes, isolated nodes). Its cost
follows the document, the blank nodes connected to its own and the equal structures that have to take
other numbers; the first one with a blank node also makes an index of the workspace's blank nodes, which
the workspace keeps.

## Merging versions

A term is there as long as a triple has it, and a [graph](semantics.md#changes-and-merges) keeps a node
until somebody removes it. An import or an update minds both. Two branches cannot: each of them knows
its own triples only. So tell every function that brings changes together that
[nodes are implied by their edges](semantics.md#nodes-implied-by-their-edges). **For RDF, always pass
`implied_nodes=True`** to `merge`, `merge_changes`, `apply_diff`, `rebase`, `amend` and `revert`, and to
`publish` and `transaction` of a [repository](semantics.md#repositories):

```python
def update(version, text):
    work = version.branch()
    sparql.update(work, f"PREFIX : <{EX}> {text}")
    return work.commit(text)

cases = rdf.parse(
    f"PREFIX : <{EX}> :flu :seenIn :kobe . :mumps :seenIn :kyoto . :ann :born 1980 . :ben :born 1980 .", "turtle"
)
# One side deletes the last triple of a term, and the other one adds a triple with it.
gone = update(cases, "DELETE DATA { :flu :seenIn :kobe }")
more = update(cases, "INSERT DATA { :kobe :partOf :kansai }")
# Of the last two triples of a term, each side deletes another one.
ann, ben = (update(cases, f"DELETE DATA {{ :{who} :born 1980 }}") for who in ("ann", "ben"))

def triples(version):
    return set(rdf.triples(version))

for ours, theirs in ((gone, more), (more, gone), (ann, ben)):
    merged = cg.merge(ours, theirs, implied_nodes=True)
    base, a, b = triples(cases), triples(ours), triples(theirs)
    assert triples(merged) == (a & b) | (a - base) | (b - base)
    assert triples(rdf.parse(rdf.serialize(merged, "turtle"), "turtle")) == triples(merged)
```

The merge has the triples that both sides have, and those that one of them has added. The order of the
two does not matter. The same holds for the annotations of a triple. Each one comes and goes by itself,
wherever a version [keeps it](#the-mapping), and the merge keeps the ones that are left as loading them
would:

```python
def annotate(version, text):
    return update(version, f'INSERT DATA {{ :flu :seenIn :kobe {{| :note "{text}" |}} }}')

def notes(version):
    rows = sparql.query(version, f"SELECT ?n {{ ?r <{EX}note> ?n }} ORDER BY ?n").rows
    return [note for (note,) in rows]

one = annotate(cases, "seen by Ann")
two = annotate(one, "seen by Ben")
none = update(one, "DELETE { ?r ?p ?o } WHERE { :flu :seenIn :kobe ~ ?r . ?r ?p ?o }")
for ours, theirs in ((none, two), (two, none)):  # one side deletes the first annotation, and one adds another
    merged = cg.merge(ours, theirs, implied_nodes=True)
    assert notes(merged) == ['"seen by Ben"']
    assert merged.content_digest() == rdf.parse(rdf.serialize(merged, "turtle"), "turtle").content_digest()
assert notes(cg.revert(two, one.version_id, implied_nodes=True)) == ['"seen by Ben"']
```

A conflict is about one triple and what its edge holds, which is its only annotation if it has one. It is
a conflict if that is something else in each of the two sides and in the version that they started from:

- both sides have given the triple its first annotation, or changed the only one, in different ways;
- one side has deleted the triple, and the other one has changed its only annotation or added a second
  one.

But if all three have the triple, and a side still has an annotation from before, the two sides have
changed different ones, and both changes count. Branches that have merged each other start from what these
merges say about the triple, also if neither of the merged versions said that. Annotations that say the
same are only counted: if more than two branches add and delete such ones, how many are left can depend
on the order of the merges. The `kind` of a conflict is `"attribute"`, with the
subject and the object as `edge` and the triple's [edge key](#the-mapping) as `key`.

[`resolve`](semantics.md#settling-conflicts) settles these conflicts. The side that wins has said everything
about the triple, whether it is there and all of its annotations:

```python
other = annotate(cases, "seen by Ben")               # one and other: two first annotations
for resolve, note in (("ours", '"seen by Ann"'), ("theirs", '"seen by Ben"')):
    assert notes(cg.merge(one, other, implied_nodes=True, resolve=resolve)) == [note]
```

A reifier with an IRI, or one that says more than literals or that other triples mention, is a resource
like any other, and its triples merge one by one. Without the option, the engine compares nodes as well,
and annotations where they are kept:

```python
for ours, theirs, kind in ((gone, more, "missing_endpoint"), (more, gone, "node_in_use")):
    try:
        cg.merge(ours, theirs)
        raise AssertionError("not reached")
    except cg.MergeConflictError as error:
        assert [(c.kind, c.node) for c in error.conflicts] == [(kind, EX + "kobe")]

# Neither side has removed the year, so it stays without a triple, which no format can write.
left = cg.merge(ann, ben)
try:
    rdf.serialize(left, "turtle")
    raise AssertionError("not reached")
except cg.InvalidValueError as error:
    assert "1980" in str(error)
```

Documents that live in Git can be compared and merged in the same way, with Chronograph as the driver
([graphs in Git](git.md)).

Several writers can keep RDF in one ref of a repository. RDF needs a multigraph, so say that for a ref
that does not exist yet:

```python
import tempfile

with tempfile.TemporaryDirectory() as tmp:
    repo = cg.Repository.init(tmp)
    for case in (":flu :seenIn :kobe", ":mumps :seenIn :kobe"):
        with repo.transaction("cases", multigraph=True, implied_nodes=True) as work:
            sparql.update(work, f"PREFIX : <{EX}> INSERT DATA {{ {case} }}")
    assert len(rdf.triples(repo.checkout("cases"))) == 2
```

A merge knows a blank node by its label, and the label [describes the node](#the-mapping):

- An import or an update that changes what is said about a blank node gives it another label. So two
  branches that change it in different ways have two blank nodes in the merge, each with what its branch
  says. An annotation of a triple is said about the blank nodes in it, too, so it merges with them and
  not by itself.
- Blank nodes about which the same is said have the same label. So two branches that each add such a node
  have one in the merge, because a merge takes equal changes for one. Updates one after the other,
  `append_into` and [`ontology.integrate`](ontology.md#integration) keep the two apart.
- A merge does not rename blank nodes. If one branch has removed some of several equal ones and the other
  has added more, the numbers in their labels can have gaps, and loading the same triples gives other
  labels. An update or append that adds or removes such a blank node closes the gaps among those equal to
  it, and `rdf.parse(rdf.serialize(merged, "nt"), "nt")` closes all.

`implied_nodes` makes no difference to either. Give an IRI to what several branches edit, and to things
that are two although nothing tells them apart.

```python
from chronograph import ontology

def confirm(version, case, name=""):
    work = version.branch()
    sparql.update(work, f"PREFIX : <{EX}> INSERT DATA {{ [] a :Patient {name} . {case} :state :confirmed }}")
    return work.commit()

def patients(version):
    return len(sparql.query(version, f"SELECT ?who {{ ?who a <{EX}Patient> }}").rows)

start = rdf.parse("", "nt")
one, other = confirm(start, ":a"), confirm(start, ":b")
assert patients(cg.merge(one, other, implied_nodes=True)) == 1  # the same is said about both
assert patients(confirm(one, ":b")) == patients(ontology.integrate(one, other, []).snapshot) == 2
one, other = confirm(start, ":a", '; :name "Ann"'), confirm(start, ":b", '; :name "Ben"')
assert patients(cg.merge(one, other, implied_nodes=True)) == 2
```

## Formats

| Format | Names (case-insensitive) | Extension | Named graphs |
|---|---|---|---|
| N-Triples | `ntriples`, `nt`, `n-triples`, `application/n-triples` | `.nt` | no |
| N-Quads | `nquads`, `nq`, `n-quads`, `application/n-quads` | `.nq` | yes |
| Turtle | `turtle`, `ttl`, `text/turtle` | `.ttl` | no |
| TriG | `trig`, `application/trig` | `.trig` | yes |
| RDF/XML | `rdfxml`, `rdf/xml`, `rdf-xml`, `xml`, `application/rdf+xml` | `.rdf`, `.owl`, `.xml` | no |
| [JSON-LD 1.1](#json-ld-11) | `jsonld`, `json-ld`, `application/ld+json` | `.jsonld` | yes |

**Reading.** The first four parsers are streaming (`parse_dataset` / Rust `parse_quads` deliver quads
without building a snapshot and with the blank node labels of the document, so they can be traced
back to it; blank nodes without a label get `g0`, `g1`, ..., leaving out the numbers that the
document uses anywhere) and accept the full grammars of RDF 1.2 ([decision 119](decisions.md) for
RDF/XML):

- `@prefix` / `PREFIX`, `@base` / `BASE`, `VERSION` / `@version` (Turtle and TriG), `xmlns`,
  `xml:base` and `rdf:version` (RDF/XML), and relative IRIs resolved against the base (the `base`
  argument, then `BASE` or `xml:base`) per RFC 3986 §5.2; IRIs are checked against RFC 3987;
- every string form (`"..."`, `'...'`, `"""..."""`, `'''...'''`) and escape (`\t`, `\u0041`,
  `\U0001F600`, ...), numbers and booleans as shorthand, `a`, collections `( ... )` and blank node
  property lists `[ ... ]` (Turtle and TriG);
- in RDF/XML ([RDF 1.1 XML Syntax](https://www.w3.org/TR/rdf-syntax-grammar/), W3C Recommendation,
  and the [RDF 1.2 XML Syntax] Working Draft of 10 December 2026): a dependency-free XML 1.0
  (Fifth Edition) and Namespaces in XML 1.0 parser with the XML declaration, comments, processing
  instructions, CDATA sections, character and predefined entities, and general entities declared in
  an internal `<!DOCTYPE ... [ <!ENTITY ...> ]>` subset (used heavily by `.owl` ontologies), the
  default values and types of attributes that `<!ATTLIST ...>` declares there, with depth and
  expansion bounds that stop "billion laughs" and quadratic blowup in linear time; typed node elements, property attributes (including `rdf:type`), `rdf:about`, `rdf:ID` (checked for
  uniqueness per resolved base IRI), `rdf:nodeID`, `rdf:resource`, `rdf:datatype`, `rdf:li` and
  `rdf:_n`, `rdf:parseType` `Resource`, `Collection`, `Literal` (Exclusive XML Canonicalization)
  and `Triple` (when `rdf:version="1.2"` is in scope; otherwise the statement is left out, as the W3C
  test `rdf12-xml-tt-01` has it), statement reification via `rdf:ID` on
  property elements, `rdf:annotation` and `rdf:annotationNodeID`, `xml:lang`, and `its:dir` (when
  `rdf:version` is `"1.2"` or `"1.2-basic"`), plus rejection of withdrawn and misplaced `rdf:`
  syntax terms;
- language tags checked against BCP 47, with an optional base direction (`"x"@ar--rtl`, or
  `xml:lang="ar"` with `its:dir="rtl"`);
- triple terms `<<( s p o )>>`, reified triples `<< s p o ~ r >>`, reifiers `~ r` and
  annotations `{| ... |}` (Turtle and TriG), `rdf:parseType="Triple"`, `rdf:annotation` and
  `rdf:annotationNodeID` (RDF/XML), and triple terms in N-Triples and N-Quads.

[RDF 1.2 XML Syntax]: https://www.w3.org/TR/2026/WD-rdf12-xml-20261210/

Input is UTF-8 (`str`, bytes, or a path; a leading byte order mark is skipped), and RDF/XML bytes
or files may also be UTF-16 (`LE` or `BE`) with a byte order mark; bytes that their XML declaration
calls `us-ascii` must be ASCII. Errors are `RdfSyntaxError` (an `InvalidValueError`) with `line`,
`column` (in characters) and `offset` (in bytes of the input, a byte order mark included); malformed
input never crashes.

```python
owl_xml = """<?xml version="1.0"?>
<!DOCTYPE rdf:RDF [ <!ENTITY owl "http://www.w3.org/2002/07/owl#"> ]>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
         xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#"
         xmlns:owl="&owl;"
         xml:base="http://example.org/ont">
  <owl:Class rdf:ID="Flu" rdfs:label="Influenza"/>
</rdf:RDF>
"""
ont = rdf.parse(owl_xml, "rdfxml")
assert sorted(rdf.triples(ont)) == [
    rdf.Triple("http://example.org/ont#Flu", rdf.RDF + "type", rdf.OWL + "Class"),
    rdf.Triple("http://example.org/ont#Flu", rdf.RDFS + "label", '"Influenza"'),
]
xml_back = rdf.serialize(ont, "rdfxml")
assert "<owl:Class " in xml_back
assert rdf.parse(xml_back, "rdfxml").content_digest() == ont.content_digest()
```

**Writing.** N-Triples and N-Quads are written in canonical form: one statement per line, lines
sorted, so the output is byte-for-byte deterministic. Turtle, TriG and RDF/XML are written
deterministically for people: prefixes compacted (only the prefixes used are declared; `rdf`,
`rdfs`, `xsd`, `owl` and `attr` are known without being given), triples grouped by subject, inline
blank nodes where they occur once, collections (`( ... )` in Turtle/TriG, `rdf:parseType="Collection"`
for resource lists in RDF/XML), and RDF 1.2 markers (`VERSION "1.2"` or `rdf:version="1.2"` /
`its:version="2.0"`) only when RDF 1.2 features are used. Turtle and TriG also write `a` for
`rdf:type`, numeric and boolean shorthand when their lexical form is canonical, and `{| ... |}`
annotation blocks; RDF/XML uses an unannotated `rdf:type` class IRI as the typed node element name
where XML allows it, `rdf:annotationNodeID` for primary blank-node annotations and
`rdf:parseType="Triple"` for triple terms, and rejects upfront (before writing anything) named
graphs, predicate IRIs without a trailing XML `NCName` or equal to reserved RDF/XML syntax names,
and control characters (`U+0000`–`U+001F` other than tab, LF and CR, plus `U+FFFE`/`U+FFFF`) that
XML 1.0 forbids.

**Not supported**, each rejected with an error that names it: other syntaxes; generalized RDF in the RDF 1.2
formats (literals or blank nodes as predicates, literals as subjects); the pre-standard
RDF-star syntax `<< s p o >>` as a term in N-Triples and N-Quads (RDF 1.2 writes triple terms as
`<<( s p o )>>`); external DTD subsets, external entities or parameter entities in XML (nothing
external is ever loaded), XML 1.1, and XML encodings other than UTF-8 and UTF-16 with a byte order
mark; XML element nesting deeper than 256 levels; and nesting of triple terms, collections, blank
node property lists or annotations deeper than 64 levels together (`MAX_NESTING`), where the triple
term of an annotated or reified triple counts too.

## Dropped statements

Some valid documents say less in RDF than their authors might expect. For example, without
a context `{"name":"Ada"}` gives no triple. `rdf.parse`, `rdf.parse_dataset`, `rdf.load_into`,
`rdf.append_into` and `rdf.canonicalize` on documents take `dropped="ignore"` (the default),
`dropped="error"` (raise `RdfSyntaxError` at the first omission), or a callable such as
`dropped=warnings.append` for a list `warnings`. The callable gets a dictionary for each of
the first 100 omissions, with `reason`, `value`, `line`, `column`, `offset` and `count`
(the total, including those beyond 100). Positions are as for syntax errors, at the start
of the key or value (the opening quote for a string). The order is that of processing,
not necessarily the order in the file: [expansion](https://www.w3.org/TR/json-ld11-api/#expansion-algorithm)
precedes [conversion to RDF](https://www.w3.org/TR/json-ld11-api/#deserialize-json-ld-to-rdf-algorithm).

| Step | `reason` | What was left out |
|---|---|---|
| JSON-LD expansion | `unmapped_property` | A property whose name expands to null or to neither a keyword nor a name containing `:`. The report points to the key, not to the contents of the property. |
| JSON-LD expansion | `null_value` | A JSON `null`, including one in an array, a language map or an `@value` object. Null in an `@json` literal is data and stays. |
| JSON-LD expansion | `free_floating` | A scalar, value object, list or bare node reference with no property to attach it to, for example a top-level `{"@id":"urn:x"}`, or an object with just `@language`. |
| JSON-LD expansion or conversion to RDF | `invalid_iri` | An identifier or type that cannot be expanded, or a malformed IRI in a graph name, subject, predicate, type or object. |
| JSON-LD conversion to RDF | `relative_iri` | A resource still relative after expansion. Supply a `base` for the document. |
| JSON-LD conversion to RDF | `blank_predicate` | A blank node used as a predicate. RDF permits blank nodes as subjects, objects and graph names, not as predicates. |
| JSON-LD conversion to RDF | `invalid_language` | A literal with an ill-formed language tag. |
| RDF/XML | `unknown_parse_type` | `rdf:parseType="Triple"` where RDF 1.2 is not in scope. Other unrecognized spellings read as XML literals are not omissions. |

The count is of decisions to omit, not a guess at the number of triples a corrected document
would have. One rejected property or graph name can stand for many values. Statements about
embedded nodes or nested graphs that can still be expressed in RDF are kept. Comments,
`@context`, `@index`, the default handling of `@direction` and duplicate triples are not
dropped statements. Turtle, TriG, N-Triples and N-Quads report none.

In Rust, set `rdf::ParseOptions::dropped` or `rdf::jsonld::Options::dropped` to
`Some(rdf::Dropped::default())` to collect, `Some(rdf::Dropped::error())` to reject, or
`None` to ignore. The JSON-LD option, if set, takes precedence. Use a fresh collector for
each document; clones share it. `count()` gives the total and `entries()` the first 100
`rdf::DroppedStatement` records, with `reason` (`rdf::DropReason`, spellings above via `as_str()`),
`value` (the name or value concerned), `line`, `column` and `offset`.
For a dataset use the `parse_dataset` method of the options. To inspect the report before
editing a workspace, pass that dataset to `rdf::replace_dataset` or `rdf::append_dataset`.
For streaming reads use `ParseOptions::parse_quads`; a later error cannot undo calls to the sink.

In WebAssembly use `dropped: "ignore"`, `"error"` or `"collect"`; collection adds `dropped`
(the first 100 records) and `dropped_count` to the result, with positions as for JavaScript
syntax errors. `python -m chronograph` warns on standard error with the total and the first
omission and continues. If [a merge](git.md#json-ld) cannot combine the lines, it warns
once for both sides, giving the total and first omission for each affected side and saying
whose text it kept or that it wrote the graph anew.

## JSON-LD 1.1

Read a [JSON-LD 1.1](https://www.w3.org/TR/json-ld11/) document as a dataset, not as a tree
of JSON properties. A name like `author` means what its context says. Supply the document URL
as `base` for relative references and **bring the contexts**: `contexts` maps absolute URLs to
JSON documents with a top-level `@context`, as text or dictionaries. Nothing is fetched,
not even an `@import` or a context scoped to a property or type. A missing context is a
`RdfSyntaxError` that names its URL. A relative context reference in a remote document
uses that document's URL, not the base of the data.

```python
from chronograph import rdf

contexts = {
    "https://books.example/terms": {
        "@context": {
            "author": {"@id": "https://schema.org/author", "@type": "@id"},
            "title": "https://schema.org/name",
        }
    }
}
doc = '{"@context":"terms","@id":"b/7","title":"Leaves","author":"people/1"}'
book = rdf.parse(doc, "json-ld", base="https://books.example/", contexts=contexts)
assert rdf.Triple("https://books.example/b/7", "https://schema.org/author",
                  "https://books.example/people/1") in rdf.triples(book)
expanded = rdf.serialize(book, "jsonld")
assert rdf.canonicalize(expanded, "jsonld") == rdf.canonicalize(book)
```

`parse`, `parse_dataset`, `load_into`, `append_into` and `canonicalize` on documents take the
same options. `expand_context` gives an initial context, before any in the document: a URL
in `contexts`, a dictionary with or without the `@context` wrapper, a list or JSON text.
For example, `rdf.parse('{"count":3}', "jsonld", expand_context={"count":"urn:count"})`.
The position of a mistake in `expand_context` is the place in the document that needs it (the start,
or where a scoped context is applied), and the message has the line and the column in `expand_context`.
In Rust, `Format::JsonLd` uses the defaults. `rdf::jsonld::Options` supplies these options to
its `parse`, `parse_dataset`, `load_into`, `append_into`, `write` and `serialize` methods;
`contexts` holds JSON text, and the usual `ParseOptions` supplies `base` and `work_limit` for
snapshots and workspace imports. [Version a response from an API](recipes.md#version-a-json-ld-response).

**What is read.** The [JSON-LD API algorithms](https://www.w3.org/TR/json-ld11-api/) process
scoped and protected contexts, expand terms, lists, maps, `@reverse`, `@included`, `@nest` and
named `@graph` objects, then make the RDF dataset. As in those algorithms, a property without
an IRI mapping, a blank predicate, a resource left relative (also by an `@base` that is no
valid IRI) or an ill-formed language tag can
give **no triple**, not an error. [Ask for a report](#dropped-statements) to find them.
Give an `@vocab` or define the terms; JSON without a context
is not a generic graph import. Duplicate object keys are invalid, even if one is escaped.
Syntax errors have positions as above; processing errors include the JSON-LD error code.

- `parse_dataset` returns distinct sorted quads after expansion of the whole document, not a
  stream in source order. Blank nodes get stable labels on the way into a snapshot as usual.
- A boolean becomes `xsd:boolean`. An integral JSON number of magnitude below 10²¹ becomes an
  exact `xsd:integer`, even above 2⁵³. Other numbers and numbers coerced to `xsd:double`
  use canonical double notation, with all digits that tell the number from its neighbours (the
  algorithms round `0.30000000000000004` to `3.0E-1`, and so do other processors, whose canonical
  forms differ then). An explicit datatype overrides the inferred one.
  `@json` gives `rdf:JSON` with [JCS](https://www.rfc-editor.org/rfc/rfc8785) lexical form:
  keys ordered by UTF-16, compact escaping and binary64 numbers. Overflow to infinity is an error.
- JSON-LD 1.1 ignores `@direction` by default. To retain it, use the same `rdf_direction` on
  input and output: `"i18n-datatype"` (an IRI under `https://www.w3.org/ns/i18n#`) or
  `"compound-literal"` (a blank node with `rdf:value`, `rdf:direction` and optional `rdf:language`).
  If several blank nodes would give the same value of one property, the writer keeps all
  but one explicit so that reading the document does not merge them.
  These experimental encodings are **not** RDF 1.2 directional language tags. JSON-LD 1.1 has
  no syntax for those or for triple terms. Writing either, including an annotation that needs
  a triple term, raises `InvalidValueError`. Use TriG for these.

**What is written.** By default, a deterministic array of expanded nodes, with full IRIs, named graphs
under `@graph` and ordinary lists under `@list`. Shared cells, cycles and deeply nested lists
stay explicit. `prefixes` do not apply. There is no framing, HTML extraction, generalized RDF
or 1.0 processing mode.

To write compact JSON-LD, pass `context` in the same forms as `expand_context`: a dictionary
with or without the `@context` wrapper, a list, JSON text, or a URL in `contexts`. The writer
includes the context as `@context`. A URL stays a URL, so supply `contexts` again when reading.
For example, with `book` above:

```python
import json

compact = rdf.serialize(book, "jsonld", context="https://books.example/terms", contexts=contexts)
assert json.loads(compact)["author"] == "https://books.example/people/1"
assert rdf.canonicalize(compact, "jsonld", contexts=contexts) == rdf.canonicalize(book)
```

The writer chooses terms according to the values they describe and leaves values explicit
when the context cannot express them. Language maps hold only strings, not native numbers
or booleans. If a prefix shadows an IRI and `@protected` terms prevent resetting the context,
the writer raises `InvalidValueError` rather than returning a document with another meaning.
A single value is written without an array where
allowed. Set `compact_arrays=False` to keep arrays (`Some(false)` in Rust).
Compaction does not restore the layout of the original document.
In Rust, `jsonld::Options::context` selects compaction for `write` and `serialize`.
`rdf.jsonld_expand(document)` and `rdf.jsonld_compact(document, context)` (Rust
`Options::expand(text, base)` and `Options::compact(text, base)`) work directly on JSON-LD.
They return JSON text and preserve blank node labels and `@index` values without making triples.
Both accept `base`, `contexts` and `expand_context` as above. Compaction also accepts
`compact_arrays` and `compact_to_relative` (set the latter to `False`, `Some(false)` in Rust,
to keep identifiers absolute). The context, nesting and work limits apply as on input.
`jsonld_compact` returns what the algorithm of the standard gives. With a few contexts that says something
else than the document: a JSON literal that is no array becomes one with `compact_arrays=False`, an empty list
can go under a shorter `@reverse` term with the same IRI (and cannot be read there), and a container
`["@graph", "@index"]` drops the `@index` of the node inside. `rdf.serialize(..., context=...)` reads its
result again and writes such a node in full.

By default, numbers keep their lexical forms as typed
strings. A noncanonical `rdf:JSON` string keeps its explicit datatype so reading it back
does not change its spelling. So does a JSON value that would nest too deeply in the output.
An invalid one is an error. Two options:

- `use_native_types=True` writes booleans, integers and finite doubles as JSON values and
  `rdf:JSON` as `@json`. Integers that would overflow binary64 stay typed strings.
  Lexical forms and even datatypes can change, e.g. `1.0E0` becomes `1`.
- `use_rdf_type=True` writes `rdf:type` like other properties instead of as `@type`. Use it
  if the explicit type of a list cell matters: the standard `@list` conversion absorbs an
  optional `@type` of `rdf:List`.

**Limits.** At most 64 levels of JSON arrays and objects and 32 recursive steps of
expansion or compaction, context processing and term dependencies together. Cyclic term mappings and ordinary
recursive context inclusions are errors. A separate work limit (4,000,000 units plus 64 per
input byte, using the expanded document for dataset output) charges context processing,
term table copies, inverse context creation, IRI expansion and compaction, and quad
generation before small inputs can multiply their size without bound. Exceeding it raises
`LimitExceededError`. In Python, converting one context supplied as objects to JSON has its
own limit of 4,000,000 units (16 per value plus string and key lengths); pass text for a
larger context. `work_limit` controls only the blank node labelling below.
See [decision 120](decisions.md).

## Canonicalization

`rdf.canonicalize(source)` returns the [RDFC-1.0] canonical N-Quads of a snapshot or a document:
isomorphic datasets give equal text. `hash` selects SHA-256 (the default) or SHA-384. RDFC-1.0 is
defined for RDF 1.1 datasets, which it handles exactly; for RDF 1.2 triple terms, blank nodes
inside a triple term are related with their nested position (for example `os`, the subject of the
object) and the predicates on the way. RDFC-1.0 does not say which blank node comes first when its
hashes are equal, although that can change the text (for example with blank nodes as graph names).
Chronograph then takes the numbering with the smallest list of whole quads, never the order of the
input; for such a dataset another implementation may give another text.

Some datasets need a lot of work: RDFC-1.0 explores the permutations of blank nodes that it cannot
tell apart by their neighbourhoods, which grows factorially for cliques and quadratically for long
chains of identical blank nodes. Canonicalization therefore has a **work limit**, also used for
the stable labels of `parse`, `load_into` and `append_into` (which labels the blank nodes of the
workspace too). Work is counted in Hash N-Degree Quads calls, the
related blank nodes they hash, the permutations they examine and the identifiers they copy; the
default limit is 1,000,000 units plus 1,000 per blank node, about half a second of the most
expensive work. Past it, canonicalization stops with `LimitExceededError` (Rust
`Error::LimitExceeded`), whose message names the limit and the reason. Datasets whose blank
nodes differ in their own triples (almost all real data) need no such work. A 6-clique of blank
nodes fits the default limit and a 7-clique does not; a collection of 300 identical values fits
it and one of 1,000 does not. Pass `work_limit=` for trusted input that needs more.

## Terms and values

The Python helpers build and inspect node IDs (the Rust API has `Term`, `Literal`, `Triple`,
`TermRef` and the `xsd` module):

```python
flu = rdf.iri(EX + "flu")
label = rdf.literal("Influenza", language="EN")
assert label == '"Influenza"@en'
assert rdf.term(label).language == "en" and rdf.value(label) == "Influenza"
assert rdf.literal(10**20) == '"100000000000000000000"^^<http://www.w3.org/2001/XMLSchema#integer>'
assert rdf.value(rdf.literal(2.5)) == 2.5
assert rdf.triple_term(flu, EX + "label", label) == f'<<( <{EX}flu> <{EX}label> "Influenza"@en )>>'

# The XSD value space: exact integers and decimals, floats, dates and times.
assert rdf.compare(rdf.literal(1), rdf.literal(1.0)) == 0  # numbers compare across types
assert rdf.compare(rdf.literal("1"), rdf.literal(1)) is None  # a string and a number do not
assert rdf.is_well_formed('"300"^^<http://www.w3.org/2001/XMLSchema#byte>') is False
assert rdf.expand("xsd:integer") == rdf.XSD + "integer"
assert rdf.compact(EX + "flu", {"ex": EX}) == "ex:flu"
```

`rdf.value` returns `str`, `bool`, `int` (exact, any size), `decimal.Decimal` (exact), `float`
(the exact value of an `xsd:float` or `xsd:double`), `datetime.date` or `datetime.datetime`, and
raises `InvalidValueError` for ill-typed literals, other datatypes and values Python cannot hold
exactly. Integers cross in both directions whatever Python's limit for the digits of
`int`–`str` conversions (4,300 by default). In `rdf.literal` and SPARQL parameters, an instance of a
subclass of `int`, `float` or `Decimal` is the number it stores.

`rdf.compare` follows the XPath/SPARQL operator mapping: numbers are promoted and
compared by value, strings by code point, `false < true`, dates and times on the time line, where
a time without a time zone compares with one that has a time zone only when they are more than
14 hours apart; incomparable values give `None`. The year zero may be written `0000` or `-0000`.
A date or time whose year does not fit in 64 bits is well-formed, but its value is not known: `rdf.compare`
gives `None` for it. The Rust `xsd` module is the same value space
(`xsd::parse`, `is_well_formed`, `canonical_lexical`, `compare`, `equal`), shared by the features
that build on RDF.

## rdflib graphs

`rdf.from_rdflib(graph, *, message="", work_limit=None)` reads a `Graph` or a `Dataset` of
[rdflib](https://rdflib.readthedocs.io/), and `rdf.to_rdflib(snapshot, *, dataset=False)` makes one.
So rdflib can supply what it reads and Chronograph does not, such as N3, RDFa and its stores,
and its tools can work on any version. Nothing is written or parsed in between:

```python
import rdflib
import rdflib.compare

draft = rdflib.Graph()
draft.parse(format="json-ld", data="""{"@context": {"@vocab": "http://example.org/"},
    "@id": "http://example.org/flu", "label": "Influenza", "causedBy": {"label": "a virus"}}""")
first = rdf.from_rdflib(draft, message="draft")
assert first.content_digest() == rdf.parse(draft.serialize(format="nt"), "nt").content_digest()

# The next state of the graph as the next version, which holds only what has changed.
draft.add((rdflib.URIRef(EX + "flu"), rdflib.RDF.type, rdflib.URIRef(EX + "Disease")))
work = first.branch()
work.apply_diff(cg.diff_by_content(first, rdf.from_rdflib(draft)), implied_nodes=True)
second = work.commit("typed")
assert cg.diff(first, second).added_nodes == [EX + "Disease"]
assert rdflib.compare.isomorphic(rdf.to_rdflib(second), draft)
```

- A `Graph` becomes the default graph, whatever its identifier; a `Dataset` brings its named graphs.
  `to_rdflib` returns a `Graph`, and raises `InvalidValueError` rather than leave named graphs out:
  `dataset=True` returns a `Dataset` with them.
- Terms cross exactly, lexical forms included. But rdflib itself changes the form of numbers, dates
  and booleans when it makes a literal (`"007"^^xsd:integer` becomes `"7"^^xsd:integer`), unless it
  is told not to (`rdflib.NORMALIZE_LITERALS = False` before it parses); `to_rdflib` tells it so.
  As everywhere here, `"x"^^xsd:string` is the term `"x"` and language tags are in lower case.
- Blank nodes get the [stable labels](#the-mapping) that `parse` gives them, so the same graph gives the
  same snapshot however rdflib has named them. `to_rdflib` keeps the labels of the snapshot. Prefixes
  and named graphs without triples are not kept.
- rdflib takes more than RDF: relative IRIs, IRIs with spaces, literals as subjects, variables and
  formulas of N3. `from_rdflib` raises `InvalidValueError`, which shows the first such triple.
- It also takes less, being made for RDF 1.1. `to_rdflib` raises `InvalidValueError` for strings with a
  base direction and for triple terms, and so for annotated triples, which RDF 1.2 writes with
  them, as well as for an `xsd:token` with white space that rdflib would replace. A graph that is
  named `urn:x-rdflib:default` cannot cross either: rdflib gives this name to the default graph.

rdflib is optional; versions 6.0 to 7.6 were tried.

## Rust

```rust
use chronograph_core::rdf::{self, Format, ParseOptions, Prefixes, RdfView};

let s = rdf::parse(doc, Format::Turtle, &ParseOptions::default(), "release 1")?;
let view = RdfView::new(&s)?;
for q in view.quads_with_predicate("http://example.org/causedBy") {
    println!("{} -> {} {:?}", q.subject(), q.object(), q.annotations());
}
let nq = rdf::serialize(&s, Format::NQuads, &Prefixes::new())?;
let canonical = rdf::canonicalize(&s, &Default::default())?;
```

`Literal::from_ref(&view)?` checks that the datatype, language and direction of a `LiteralRef`
agree and lowercases the language tag. It does not change the lexical form.

`RdfView` gives triple access to a snapshot: all quads, the quads of a subject, an object, a
predicate (indexed on first use) or a graph, membership tests and annotations. `Dataset` holds
quads without a snapshot (`parse_dataset`, `merge`, `canonicalize`, `is_isomorphic`,
`to_nquads`), and `iri` has RFC 3987 checks, RFC 3986 resolution and `Prefixes` for CURIEs. See the
[Rust API](https://yoichiozaki.github.io/chronograph/rustdoc/chronograph_core/rdf/index.html).

## Conformance and verification

The W3C test suites of [rdf-tests](https://github.com/w3c/rdf-tests) (RDF 1.1 and RDF 1.2
N-Triples, N-Quads, Turtle, TriG and RDF/XML) and [rdf-canon](https://github.com/w3c/rdf-canon)
(RDFC-1.0) are vendored under `crates/chronograph-core/tests/data/w3c` with their licenses, and all
1,430 tests pass, none excluded: 109 positive and 113 negative N-Triples and N-Quads syntax tests,
82 canonical-form tests, 238 positive and 259 negative Turtle and TriG syntax tests, 42 negative
RDF/XML syntax tests, 501 evaluation tests (346 Turtle/TriG and 155 RDF/XML, compared by
isomorphism), and 86 RDFC-1.0 tests (64 evaluation, 21 identifier map and one poison dataset that
must hit the work limit). The numbers of tests of every kind are pinned and were counted
independently with rdflib. Every input that parses (930 of them) is also taken through a snapshot
and the RDF 1.2 writers and must come back unchanged. These are an unmodified subset of the W3C suites,
run for software development: they are not a claim of conformance.

The [W3C JSON-LD API tests](https://github.com/w3c/json-ld-api) are vendored separately
under `crates/chronograph-core/tests/data/w3c-jsonld` with their licence. `tests/jsonld_w3c.rs`
pins all counts and checks 736 cases, including the non-normative direction and JCS examples:

- `toRdf`: 340 evaluations by dataset isomorphism against the published N-Quads, 16 positive
  syntax cases and 93 errors with their exact codes. The manifest and every context are local.
- `fromRdf`: 51 evaluations by JSON-LD object comparison (order matters for `@list`, not for
  sets) using a separate JSON reader, and two invalid JSON literals.
- `compact`: 226 evaluations against the published JSON after expansion and compaction, and
  eight errors with their exact codes. The comparison ignores object key order but preserves
  array order, including lists and JSON literals hidden behind terms in the context.
  For each positive case the test also writes and reads a dataset with the supplied context
  and checks isomorphism. It uses the input dataset except for `#ta038`, where conflicting
  indexes on the same node prevent conversion to RDF, so it uses a separate triple.
- All 33 exclusions require JSON-LD 1.0. In `toRdf`, `specVersion` selects 1.0 for
  `#t0118`, `#te014`, `#te026`, `#te038`, `#te071`, `#te115`, `#te116`, `#ter02`, `#ter03`,
  `#ter24`, `#ter32`; `processingMode` requests 1.0 for `#tc029`, `#te075`, `#tep02`,
  `#ter21`, `#ter42`, `#tpi01`, `#tso01`, `#ttn01`. `#t0118` and `#te075` also require
  generalized RDF. In `fromRdf`, `#t0008` is specific to 1.0; `#tli03` tests its 1.1 semantics.
  In `compact`, `specVersion` selects 1.0 for `#t0038` and `#te001`; `processingMode`
  requests 1.0 for `#t0075`, `#t0106`, `#tep05`, `#tep07`, `#tep10`, `#tep11`, `#tep12`,
  `#tep13`, `#tep14`, `#tep15` and `#tp001`.

On generated JSON-LD documents `tests/python/test_jsonld.py` checks both directions by
rdflib graph isomorphism. rdflib 7.6.0 starts serialization at IRIs and unreferenced blank
nodes, so it can omit a disconnected cycle of blank nodes. For that direction only, the
generator adds links from an IRI to blank subjects before writing. Its JSON-LD writer also
uses native numbers even with `use_native_types=False`; the comparison uses canonical integers
and booleans, not padded numerals or doubles. Its reader can flatten an implicit `@graph`
container into the default graph. On the W3C VC 2.0 signed university degree example (11)
it reads the same 14 triples but puts the five proof triples in the default graph. It reads
the expanded output, which names the graph explicitly, as the same dataset.

The Python tests use [rdflib](https://rdflib.readthedocs.io/) as an independent oracle: graph
isomorphism with the expected results of every RDF 1.1 Turtle, TriG and RDF/XML evaluation test,
with rdflib's reading of the N-Triples syntax tests, and of randomized graphs written by either
library (including RDF/XML in both directions) or converted without text. Randomized datasets round-trip through snapshots in every RDF 1.2 format (a property test),
random and corrupted input never panics, and [mutation controls](verification.md#mutation-controls) cover
RDFC-1.0, stable labels, annotation folding, imports, escaping, language tags, IRI resolution and
time zones.

## Performance

On a generated dataset of 1,090,000 triples (200,000 entities with types, labels, values, links,
blank nodes and annotations), building the snapshot (stable labels, folding and the multigraph)
takes about as long as reading N-Triples or Turtle into quads: 2.4 s for both together on a loaded
machine. `Snapshot.from_bytes` loads the same snapshot in 0.5 s. See [the
measurements](performance.md#rdf-interchange-05).

**JSON-LD 1.1.** Median MB/s read / written in five processes on Linux x86-64,
Intel Xeon Platinum 8573C, CPython 3.13.18, installed release wheels
([lab run 52387566846](https://github.com/yoichiozaki/chronograph/actions/runs/52387566846),
`e8025c88`). Each row was checked by dataset isomorphism before timing. The readers had
the same text in memory with contexts already inserted; the writers had a snapshot,
quads or a graph. One warm-up and 1–40 calls per cell and process. The context accounts
for most bytes in the first two inputs. Throughput uses input bytes for reading and each writer's own
output size, not necessarily the same number of bytes.

| Document | Triples | Chronograph | PyOxigraph 0.5.14 | rdflib 7.6.0 |
|---|---:|---:|---:|---:|
| Four schema.org examples | 48 | 20.37 / 52.52 | 22.94 / 129.24 | 11.47 / 7.09 |
| W3C VC 2.0 university degree (example 4) | 8 | 38.63 / 51.15 | 16.69 / 141.41 | 9.91 / 7.19 |
| schema.org 30.1, current HTTPS vocabulary | 17,515 | 22.78 / 51.16 | 35.25 / 175.06 | 5.02 / 8.04 |
