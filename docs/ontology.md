# Ontologies

`chronograph.ontology` (Rust `chronograph_core::ontology`, WebAssembly
[`ontology_*` operations](#webassembly)) works on ontologies held as [RDF](rdf.md) snapshots (read
natively from `.owl` / `.rdf` RDF/XML files, Turtle, TriG, N-Triples or N-Quads with
`rdf.parse`), so that every step of an integration is a commit:

- **Reasoning.** `ontology.reasoner(snapshot, profile)` computes the RDFS or OWL 2 RL/RDF
  entailments of a snapshot with built-in [Datalog](datalog.md) programs, decides subsumption and
  satisfiability of named classes, reports inconsistencies, explains every conclusion with the
  rules of the specifications, and follows new versions incrementally with `at(target)`.
- **Alignment.** `ontology.align(a, b)` matches the classes and properties of two ontologies with
  lexical and structural matchers. `evaluate` scores an alignment against a reference, and
  `generate_pair` makes seeded ontology pairs with reference alignments.
- **Repair.** `ontology.repair(a, b, alignment)` removes the correspondences that make classes
  unsatisfiable, with the smallest loss of confidence, and explains every removal.
- **Integration.** `ontology.integrate(a, b, alignment)` merges two ontologies into one snapshot
  whose correspondences keep their provenance as RDF 1.2 annotations, with a taxonomy view and a
  report.

Other tools do each of these. What is hard about it there, and which of them is better at what:
[inferences when something is taken back](alternatives.md#inferences-when-something-is-taken-back) and
[two ontologies in one](alternatives.md#two-ontologies-in-one).

## Tutorial: integrating two ontologies

A zoo and a veterinary clinic describe animals in their own vocabularies. The clinic calls
animals patients, writes "Avian" for birds, and files bats under birds. This tutorial aligns
the two ontologies, repairs the alignment, integrates them with provenance, lets two curators
work on branches, merges their work and exports the result. The examples run as tests.

### Two ontologies

```python
import chronograph as cg
from chronograph import ontology, rdf

ZOO = "http://zoo.example/"
VET = "http://vet.example/"
TYPE, SUB = rdf.RDF + "type", rdf.RDFS + "subClassOf"

zoo = rdf.parse("""
PREFIX : <http://zoo.example/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
:Animal a owl:Class ; rdfs:label "Animal" .
:Mammal a owl:Class ; rdfs:label "Mammal" ; rdfs:subClassOf :Animal .
:Bird a owl:Class ; rdfs:label "Bird" ; rdfs:subClassOf :Animal ; owl:disjointWith :Mammal .
:Bat a owl:Class ; rdfs:label "Bat" ; rdfs:subClassOf :Mammal .
:Penguin a owl:Class ; rdfs:label "Penguin" ; rdfs:subClassOf :Bird .
:Carnivore a owl:Class ; rdfs:label "Carnivore" ;
    owl:equivalentClass [ a owl:Restriction ; owl:onProperty :eats ; owl:someValuesFrom :Animal ] .
:eats a owl:ObjectProperty ; rdfs:label "eats" ; rdfs:domain :Animal .
:pingu a :Penguin ; :eats :fish1 .
:fish1 a :Animal .
""", "turtle", message="zoo 1.0")

vet = rdf.parse("""
PREFIX : <http://vet.example/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
:Patient a owl:Class ; rdfs:label "Animal" ; skos:altLabel "Patient" .
:Mammal a owl:Class ; rdfs:label "Mammal" ; rdfs:subClassOf :Patient .
:Bird a owl:Class ; rdfs:label "Avian" ; skos:altLabel "Bird" ; rdfs:subClassOf :Patient .
:FlyingAnimal a owl:Class ; rdfs:label "Flying animal" ; rdfs:subClassOf :Patient .
:Bat a owl:Class ; rdfs:label "Bats" ; rdfs:subClassOf :Bird, :FlyingAnimal .
:Parrot a owl:Class ; rdfs:label "Parrot" ; rdfs:subClassOf :Bird, :FlyingAnimal .
:feedsOn a owl:ObjectProperty ; rdfs:label "eats" .
""", "turtle", message="vet 1.0")

# The zoo's entailments under OWL 2 RL, each explained by the rules of the specification.
r = ontology.reasoner(zoo)
assert r.is_subclass(ZOO + "Penguin", ZOO + "Animal")
assert (ZOO + "pingu", TYPE, ZOO + "Carnivore") in r  # pingu eats an animal
steps = r.explain((ZOO + "pingu", TYPE, ZOO + "Carnivore"))
assert [s.rule for s in steps if s.kind == "inferred"] == ["cax-sco", "scm-eqc1", "cls-svf1"]
assert r.unsatisfiable_classes() == [] and r.inconsistencies() == []
```

The explanation starts with the triple itself, derived by `cax-sco` from two premises: the
restriction is a subclass of `:Carnivore` (`scm-eqc1`), and `:pingu` belongs to the restriction
(`cls-svf1`, because it eats something of type `:Animal`). The other steps are asserted triples.

### Aligning them

```python
found = ontology.align(zoo, vet)
assert [(c.source, c.target, c.matcher) for c in found] == [
    (ZOO + "Animal", VET + "Patient", "label"),  # equal labels
    (ZOO + "Bat", VET + "Bat", "lexical"),  # "Bat" and "Bats"
    (ZOO + "Bird", VET + "Bird", "synonym"),  # a label and a synonym
    (ZOO + "Mammal", VET + "Mammal", "label"),
    (ZOO + "eats", VET + "feedsOn", "label"),  # properties too
]
assert [round(c.confidence, 2) for c in found] == [1.0, 0.62, 0.9, 1.0, 1.0]
```

Equal labels score 1 and a label equal to a synonym 0.9. "Bat" and "Bats" differ, so their
score combines the similarity of the names with the agreement of their neighbours
([below](#alignment)). Each correspondence reads as an OWL axiom
(`c.triple()`: here `owl:equivalentClass` or `owl:equivalentProperty`).

### Repairing the alignment

Read as axioms, the correspondences say that the zoo's bats are the clinic's bats, which are
birds, while the zoo keeps birds and mammals disjoint. Both bat classes become unsatisfiable:

```python
fix = ontology.repair(zoo, vet, found)
assert fix.unsatisfiable == (VET + "Bat", ZOO + "Bat")
assert fix.method == "exact" and fix.optimal  # no repair loses less confidence
(removal,) = fix.removed
assert removal.correspondence == found[1]  # Bat = Bats, the least confident of its conflict
conflict = removal.conflicts[0]
assert conflict.correspondences == (found[1], found[2])  # Bat = Bats and Bird = Bird
assert (conflict.explanation[0].relation, conflict.explanation[0].rule) == ("unsat", "class:cax-dw")
assert fix.loss == 0.624476  # confidences add up exactly, in millionths
```

A **conflict** is a minimal set of correspondences that makes a class unsatisfiable, with the
derivation that shows it. A repair removes at least one correspondence from every conflict; the
exact repair removes the lightest such set.

### Integrating with provenance

```python
merged = ontology.integrate(zoo, vet, found)  # repairs first, as above
assert merged.report["removed"] == 1 and merged.report["unsatisfiable"] == []
assert merged.report["merged_groups"] == 3  # Animal = Patient, Bird = Bird, Mammal = Mammal
integrated = merged.snapshot
assert integrated.parent().version_id == zoo.version_id  # one commit on top of the zoo
# A correspondence is a triple whose edge attributes record where it comes from.
assert integrated.parallel_edge(ZOO + "Bird", VET + "Bird", rdf.OWL + "equivalentClass") == (
    1,
    {"confidence": 0.9, "matcher": "synonym", "provenance": "chronograph.ontology"},
)
# The taxonomy view: a node per group of equivalent classes, edges to the direct superclasses.
taxonomy = merged.taxonomy
assert taxonomy.node_attrs(VET + "Bird") == {"members": [VET + "Bird", ZOO + "Bird"], "ontologies": ["a", "b"]}
assert taxonomy.neighbors(ZOO + "Penguin") == [(VET + "Bird", 1)]
assert taxonomy.neighbors(VET + "Parrot") == [(VET + "Bird", 1), (VET + "FlyingAnimal", 1)]
```

### Curating on branches

The repair dropped the bats. Alice fixes the clinic's model on a branch, so the correspondence
can come back with her name on it, and then decides that birds fly. Bob, on another branch,
records that penguins do not:

```python
EQUIVALENT, DISJOINT = rdf.OWL + "equivalentClass", rdf.OWL + "disjointWith"

alice = integrated.branch()
alice.remove_parallel_edge(VET + "Bat", VET + "Bird", SUB)
alice.add_parallel_edge(VET + "Bat", VET + "Mammal", key=SUB)
alice.add_parallel_edge(
    ZOO + "Bat", VET + "Bat", key=EQUIVALENT, attrs={"confidence": 1.0, "matcher": "curator", "provenance": "alice"}
)
alice.commit("Bats are mammals")
alice.add_parallel_edge(VET + "Bird", VET + "FlyingAnimal", key=SUB)
birds_fly = alice.commit("Birds fly")

bob = integrated.branch()
bob.add_parallel_edge(ZOO + "Penguin", VET + "FlyingAnimal", key=DISJOINT)
no_flying_penguins = bob.commit("Penguins do not fly")

# The merge has no conflict as a change set, but the reasoner finds one in its meaning. (In RDF, nodes
# are implied by their edges: a term comes and goes with its triples.)
r = ontology.reasoner(integrated, policy="dynamic")
curated = cg.merge(birds_fly, no_flying_penguins, "merge curation", implied_nodes=True)
r2 = r.at(curated)
assert r2.mode == "incremental"
assert r2.unsatisfiable_classes() == [ZOO + "Penguin"]
(clash,) = r2.inconsistencies()
assert clash == ("cax-dw", (ZOO + "pingu", ZOO + "Penguin", VET + "FlyingAnimal"))
assert r.changes(r2).added.inconsistencies == (clash,)  # what the two curators' work brought
steps = r2.explain_inconsistency(clash)
assert (ZOO + "pingu", TYPE, VET + "FlyingAnimal") in [s.fact for s in steps]

# Reverting "Birds fly" restores coherence; the reasoner follows again.
fixed = cg.revert(curated, birds_fly.version_id, "Not every bird flies", implied_nodes=True)
r3 = r2.at(fixed)
assert r3.mode == "incremental" and r3.unsatisfiable_classes() == [] and r3.inconsistencies() == []
assert r3.is_subclass(VET + "Bat", ZOO + "Mammal")
assert r3.triples() == ontology.reasoner(fixed).triples()  # always equal to a fresh reasoner
```

### Exporting

```python
turtle = rdf.serialize(fixed, "turtle", prefixes={"zoo": ZOO, "vet": VET})
assert 'attr:matcher "curator" ;\n        attr:provenance "alice" |}' in turtle
assert rdf.parse(turtle, "turtle").content_digest() == fixed.content_digest()  # nothing lost

# materialize() writes the entailments too, marked as inferred.
closure = r3.materialize("closure")
assert closure.parent().version_id == fixed.version_id
assert sorted(rdf.triples(closure)) == r3.triples()
closed = rdf.serialize(closure, "turtle", prefixes={"zoo": ZOO, "vet": VET})
assert "vet:feedsOn zoo:fish1 {| attr:inferred true |}" in closed  # eats = feedsOn
```

Every step was a commit, and `cg.diff(zoo, fixed)` is everything the integration and the
curators changed:

```python
assert [message for _, message in fixed.history()] == [
    "zoo 1.0", "integrate", "Bats are mammals", "Birds fly", "merge curation", "Not every bird flies"
]
```

## Reasoning

`ontology.reasoner(snapshot, profile="owl-rl", *, graph=None, policy="conservative",
max_facts=10_000_000, max_work=1_000_000_000, rules=None)` returns an immutable, thread-safe
`Reasoner` over the default graph of a snapshot that holds RDF (a directed multigraph, as
[`rdf.parse`](rdf.md#the-mapping) makes it), or over the graphs that `graph`
[selects](#named-graphs). A parallel edge in them that is [no triple](rdf.md#the-mapping) raises
`InvalidValueError`. `profile` is `"rdfs"` or `"owl-rl"`; `policy`, `max_facts` and
`max_work` are those of [`cg.datalog`](datalog.md); `rules` adds
[rules of your own](#rules-of-your-own). The rule sets are Datalog programs over the triples of these
graphs, and the reasoner is a [Datalog](datalog.md) index:

| Member | Result |
|---|---|
| `triples()`, `inferred()` | every entailed RDF triple, or those that no graph it reads asserts, sorted |
| `contains(triple)`, `triple in r` | whether a triple `(subject, predicate, object)` of node IDs is entailed |
| `classes()` | the named classes: IRIs typed as classes or used in class axioms |
| `is_subclass(a, b)`, `subsumptions()` | entailed subsumptions between named classes (below) |
| `superclasses(c)`, `subclasses(c)` | all named superclasses or subclasses of `c`, sorted, including `c` itself; empty if `c` is not a named class |
| `equivalent_classes()` | groups of named classes that are subclasses of each other |
| `unsatisfiable_classes()`, `is_unsatisfiable(c)` | named classes that can have no instance; the list leaves out `owl:Nothing`, which is empty by definition |
| `inconsistencies()` | violations of the rules that conclude `false`, as `Inconsistency(rule, terms)` |
| `explain(triple)`, `explain_unsatisfiable(c)`, `explain_inconsistency(i)` | a derivation (below), or `None` |
| `materialize(message="", *, graph=...)` | a child snapshot with every inferred triple added (below) |
| `at(target)`, `with_policy(policy)` | the reasoner of a descendant version; another update policy |
| `changes(other)` | the entailments that appear and disappear from this version to `other`'s (below) |
| `profile`, `graph` | the rule set; what it reads: `None`, a node ID, or a tuple of them |
| `own_rules` | the text of `rules`, or `None` |
| `snapshot`, `version_id`, `mode`, `policy`, `stats`, `fact_count` | as for a Datalog index |

`ontology.rules(profile)` lists the rules of a profile with their coverage (the tables
[below](#rule-coverage)).

**Entailments.** The reasoner computes the closure of the snapshot's triples under the rules
of the profile. Inside the closure, triples may be generalized (a literal as subject, as OWL 2
RL/RDF allows); `triples()`, `contains()` and `explain()` report only RDF triples (IRI predicates, subjects that are IRIs or
blank nodes). Rules over lists read well-formed lists only (`rdf:first`/`rdf:rest` chains that
end at `rdf:nil`).

**Classes.** `is_subclass(a, b)` decides `a ⊑ b` for a named class `a` with a fresh instance:
the reasoner applies the instance rules that type an individual to one fresh instance of every
named class (the `class:` rules of the tables), and `a ⊑ b` holds when the fresh instance of `a`
becomes a member of `b`. A class is unsatisfiable when its fresh instance violates a rule that
concludes `false`: it is a subclass of two disjoint classes, of `owl:Nothing`, of a class and
its complement, or its values contradict a cardinality of 0 or disjoint properties.

A subclass of a restriction `P some D` has a value in `D`, although OWL 2 RL creates none. The
class-level rules follow the pair of the instance and this value along the subproperties,
equivalent properties and inverses of `P`: domains and ranges type both ends, wider restrictions
hold for the instance (`∃eats.Cat ⊑ ∃consumes.Animal`, `∃eats.⊤ ⊑ Animal` from a domain), and
where there can be no such value, the class is unsatisfiable. These conclusions are about named
classes only: they are no triples, and `triples()` stays the closure of OWL 2 RL.

All of this is sound (every subsumption and every unsatisfiable class it reports is entailed) but
not complete: it does not follow how a fresh instance would interact with other individuals
(`owl:sameAs`, the types of the values of `owl:hasValue` restrictions), and it does not hold a
required value against `owl:allValuesFrom` or a maximum cardinality. With the RDFS profile only
`rdfs:subClassOf` counts, and no class is ever unsatisfiable.

**Inconsistencies.** `inconsistencies()` lists the instances of the rules that conclude `false`:
members of `owl:Nothing` (`cls-nothing2`), members of disjoint classes (`cax-dw`, `cax-adc`),
`owl:sameAs` against `owl:differentFrom` (`eq-diff1`, `eq-diff2`, `eq-diff3`), and the others
marked with their terms in the [rule tables](#rule-coverage), such as `(x, c1, c2)` for `cax-dw`.
They are reported, not resolved: the closure stays the closure of the rules, as the
specification describes. The RDFS profile has none.

```python
pets = rdf.parse("""
PREFIX : <http://ex/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
:Cat owl:disjointWith :Dog . :rex a :Cat, :Dog .
""", "turtle")
r = ontology.reasoner(pets)
(i,) = r.inconsistencies()
assert i == ontology.Inconsistency("cax-dw", ("http://ex/rex", "http://ex/Cat", "http://ex/Dog"))
assert [s.kind for s in r.explain_inconsistency(i)] == ["inferred", "asserted", "asserted", "asserted"]
```

**Literals.** With the OWL 2 RL profile a literal stands for its data value: literals with the same
value are the same individual, and those with different values are different ones. The same value
is identity as [OWL 2 defines it][OWL 2 datatypes], not the equality of SPARQL and SHACL:

- `"1"^^xsd:integer`, `"+01"^^xsd:byte` and `"1.0"^^xsd:decimal` are one number. So a cardinality
  of 0 or 1 may have any lexical form and any datatype below `xsd:decimal`.
- The values of `xsd:decimal`, `xsd:float` and `xsd:double` are disjoint: `"1"^^xsd:double` is
  another value than `"1"^^xsd:integer`. The zeros `0.0` and `-0.0` of a floating-point type are
  two values, and so are times that name one instant in two time zones, or with and without one.
- A string with a language tag is the pair of both, never a string alone.

A literal belongs to every datatype whose value space has its value (`300` to `xsd:short` and not
to `xsd:unsignedByte`), whatever datatype it is written with. `inconsistencies()` reports as
`dt-not-type` each literal that must have a datatype to which its value does not belong, such as
that of an `rdfs:range`, and each literal whose lexical form its own datatype does not have:

```python
sizes = rdf.parse("""
PREFIX : <http://ex/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
:size a owl:FunctionalProperty ; rdfs:range xsd:unsignedByte .
:a :size 7, "07"^^xsd:int, 7.0 .    # one value
:b :size 8, 9 .                     # two
:c :size 300 .
:d :size "big"^^xsd:integer .
""", "turtle")
r = ontology.reasoner(sizes)
XSD = "http://www.w3.org/2001/XMLSchema#"
eight, nine, large, big = (f'"{x}"^^<{XSD}integer>' for x in ("8", "9", "300", "big"))
assert r.inconsistencies() == [
    ("dt-not-type", (large, XSD + "unsignedByte")),
    ("dt-not-type", (big, XSD + "integer")),
    ("eq-diff1", (eight, nine)),
    ("eq-diff1", (nine, eight)),
]
```

The reasoner knows the value spaces of the datatypes that [`chronograph.rdf`](rdf.md) supports: the
numeric types, `xsd:string`, `xsd:boolean`, `xsd:dateTime`, `xsd:dateTimeStamp` and `xsd:date`,
strings with a language tag, `rdf:PlainLiteral` and `rdfs:Literal`. A literal that is written with
the datatype `rdf:PlainLiteral` has its [language in the lexical
form](https://www.w3.org/TR/rdf-plain-literal/): `"hello@en"^^rdf:PlainLiteral` is `"hello"@en`,
`"hello@"^^rdf:PlainLiteral` is `"hello"`, and a form without `@` is ill-typed. The reasoner concludes
nothing about a literal of another datatype (`xsd:anyURI`, `xsd:token`, `rdf:XMLLiteral`, one of your
own), which stays an individual of its own. What the rules say about a literal as a subject is no
RDF, so `triples()` leaves it out, and the closure holds the types of literals only where a rule can
read them. The same goes for the pairs of literals that differ: they are in the closure when an axiom
uses `owl:differentFrom` like any other property, in a property chain or a restriction, as a
subproperty or an inverse, or gives it another name with `owl:sameAs`. There is a pair for every two
literals of the graph with different values, so the facts of such an ontology grow with the square of
their number, up to `max_facts`.
A [rule of your own](#rules-of-your-own) that reads such types or pairs gets them too, but only
those that the rest of its body leaves.
When a contradiction makes two different literals the same, everything follows about both;
the reasoner lists the pairs and not each datatype that one of them has only through the other.
The RDFS profile compares literals by their node IDs.

[OWL 2 datatypes]: https://www.w3.org/TR/owl2-syntax/#Datatype_Maps

**Explanations.** `explain` returns one derivation as a list of `ExplanationStep`s, the
conclusion first. Every step has a `relation`, a `fact`, the `rule` that derives it (`None` for
asserted triples), a `kind` (`"asserted"`, `"inferred"`, or `"axiom"` for the facts a rule set
states without premises, such as `owl:Thing a owl:Class`, and for the values of literals) and the
indexes of its `premises` in the list. A step that supports several others is listed once, after all of them, so a premise
always comes later than the steps that use it. Rules are named as in the specifications; the steps
of other relations show how list and class-level rules got there:

| Relation | Fact | Meaning |
|---|---|---|
| `triple` | `(s, p, o)` | an asserted or entailed triple |
| `lhead`, `lcell`, `lend`, `lmember`, `lpair` | lists | a list a construct uses, its cells, the cells that reach `rdf:nil`, its members, two members in order |
| `pairhead`, `lafter`, `chainhead`, `chain`, `inthead`, `inall`, `keymatch` | lists | how pairwise rules, property chains, intersections and keys walk their lists |
| `literal`, `illtyped` | `(x, v)`, `(x, d)` | the literal `x` has the data value of the literal `v` (its canonical form in the primitive datatype); the lexical form of `x` is none of its datatype `d` |
| `datatype`, `typed` | `(d,)` | a datatype whose value space is known; one for which the closure holds the types of literals |
| `denotes` | `(y, v)` | the node `y`, which is no literal, is the same as one with the data value `v` |
| `about`, `paired` | `(s, p, o)`, `(p,)` | a triple with `owl:differentFrom` as its subject or object; the property for which the closure holds the pairs of literals (`owl:differentFrom`) |
| `clash` | `(x, y)` | two literals with different data values that are the same |
| `class` | `(c,)` | a named class |
| `ptype`, `pval`, `pall` | `(c, d)`, `(c, p, y)`, `(c, l)` | the fresh instance of `c` is a member of `d`, has the value `y` for `p`, is a member of every class from list cell `l` on |
| `unsat` | `(c,)` | `c` is unsatisfiable |
| `psub`, `pinv` | `(p, q)` | what `p` relates, `q` relates too; what `p` relates, `q` relates the other way round (for the properties `p` of restrictions with a value) |
| `some` | `(r, p, d)` | `r` is the restriction `p some d` |
| `vtype`, `vnone` | `(p, d, e)`, `(p, d)` | the value that `p some d` requires is a member of `e`; there can be no such value |
| `rtype`, `rnone` | `(r, e)`, `(r,)` | the members of the restriction `r` are members of `e`; it can have no member |
| `inconsistent` | `(rule, terms...)` | an inconsistency, padded with `""` to five values |

A relation that [rules of your own](#rules-of-your-own) define has the name that they give it.

**Materialization.** `materialize(message)` commits, as a child of the reasoner's version, the
snapshot plus every inferred triple, in the graph the reasoner reads, as a parallel edge with the
attribute `inferred: True` (`INFERRED_ATTRIBUTE` in Rust), which RDF serialization writes as the
annotation `{| attr:inferred true |}`. Its diff from the reasoner's version is exactly
`inferred()`. `graph=` names another graph to write to (`None` for the default graph), whose
triples stay as they are. So do all other edges, and between two nodes the smallest weight of their
[parallel edges](semantics.md#multigraphs) counts as before.

**Validation.** `shacl.validator(reasoner, shapes)` validates everything that the reasoner entails
against [SHACL shapes](shacl.md#validating-what-an-ontology-entails) and follows its versions, without
materializing them.

**Versions.** `at(target)` moves the reasoner to a descendant version through
[incremental Datalog maintenance](datalog.md#incremental-maintenance): the `"conservative"`
policy maintains insertions and rebuilds after deletions (with the reason in `stats`), the
`"dynamic"` policy maintains both, and rebuilds when the entailments that go are expected to cost
more than a fresh reasoner ([when an update gives up](datalog.md#when-an-update-gives-up)). The result
always equals a fresh reasoner on the target;
[performance](performance.md#ontology-reasoning-alignment-and-repair-05) has measurements.

**Changes.** `changes(other)` says what a change of the ontology or the data means: an
`EntailmentChanges` with `version_id` (`other`'s), `added` and `removed`, each an
`Entailments(triples, unsatisfiable_classes, inconsistencies)` in the order of the members of these
names. `other` is a reasoner with the same profile and `rules` over the same graphs (`IndexMismatchError`
otherwise) anywhere in the lineage: a descendant, an ancestor or a sibling. It costs what the updates
between the two versions changed, as [for Datalog](datalog.md#what-changed-between-two-versions).
`added.triples` lists the triples that a commit asserts along with those that follow from them; to
list what is entailed only, leave out those of `cg.diff`.

```python
pet = rdf.parse("""
PREFIX : <http://ex/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
:Cat rdfs:subClassOf :Animal . :tom a :Cat .
""", "turtle")
before = ontology.reasoner(pet, "rdfs")
g = pet.branch()
g.add_node("http://ex/Pet")
g.add_parallel_edge("http://ex/Cat", "http://ex/Pet", key=SUB)
cats = g.commit("cats are pets")
now = before.changes(before.at(cats))
assert ("http://ex/tom", TYPE, "http://ex/Pet") in now.added.triples
assert now.removed == ontology.Entailments((), (), ())
```

**Since when was Tom a pet?** `timeline` gives the whole `EntailmentChanges` at each step.
`ontology.history` follows the matching triples, assertions included, along the
[parent history](standing-queries.md#what-a-query-has-returned-query_history). Omit a subject,
predicate or object (or pass `None`) to match any node ID. The options are those of `reasoner`
plus `since`, an optional starting version ID.

```python
assert before.timeline([cats])[0].added == now.added
past = ontology.history(cats, "rdfs", subject="http://ex/tom", predicate=TYPE, object="http://ex/Pet")
(pet_span,) = past.spans
assert pet_span.since == cats.version_id and pet_span.until is None
```

### Rules of your own

What a domain needs and no profile can say goes into `rules=`, the text of more
[Datalog](datalog.md#programs) clauses beside those of the profile. They take part in the same
fixpoint: what they derive counts for the profile's rules, for every member of the reasoner, for
`materialize` and for a [SHACL validator](shacl.md#validating-what-an-ontology-entails), and `at`
keeps it up to date.

```python
family = rdf.parse("""
PREFIX : <http://ex/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
:ann :parent :bob ; :age 17 . :bob :brother :carl ; :age 45 .
:uncle rdfs:range :Uncle .
""", "turtle")
rules = """
@prefix ex: <http://ex/>.
@rule "uncle"
t(X, ex:uncle, Z) :- t(X, ex:parent, Y), t(Y, ex:brother, Z).
childless(X) :- triple(X, ex:age, _), not triple(_, ex:parent, X).
t(X, rdf:type, ex:Childless) :- childless(X).
"""
r = ontology.reasoner(family, rules=rules)
assert ("http://ex/carl", TYPE, "http://ex/Uncle") in r        # by rdfs:range, from what the rule derives
steps = r.explain(("http://ex/carl", TYPE, "http://ex/Uncle"))
assert steps[0].rule == "prp-rng" and "uncle" in [s.rule for s in steps]
(step, *_) = r.explain(("http://ex/ann", TYPE, "http://ex/Childless"))
assert step.rule == "rule 3"                                   # the third clause
```

- `ontology.history` takes `rules=` too: since when `ex:carl` has been an uncle.
- `t(S, P, O)` holds the entailed triples, asserted ones included, and `triple(S, P, O)` the asserted
  ones of the graphs that the reasoner reads. Their values are node IDs, also for a literal
  (`"\"17\"^^<http://www.w3.org/2001/XMLSchema#integer>"`), so `<` compares them as strings. `t` holds
  generalized triples too: `not starts_with(X, "\"")` leaves literals out as subjects.
- A rule derives triples (`t`) and relations of its own. The other relations of the profiles (the
  table under Explanations) and of the snapshot (`node`, `edge`, ...) can be neither derived nor
  read. What is no RDF term, such as a number, is no part of a triple: such a fact `t(S, P, O)` does
  not hold, and a constant of this kind in `t` or `triple` is an error, also in a body: the literal
  `17` is the node ID above, not the number. A literal can be a constant at every place of a `t` in a body.
- With OWL 2 RL, `t(V, rdf:type, D)` holds the datatypes of the literals of the graph, and
  `t(V, owl:differentFrom, W)` those with different values. The closure has them where a rule can read
  them, and the other atoms of the body restrict that: a rule that compares the values of one subject
  asks for their pairs only. A rule for any predicate, such as `t(X, P, Y)`, asks for the types, but not for
  the pairs, of which there is one for every two different literals. It reads those that an axiom or
  another rule asks for. If it means them, it has to name `owl:differentFrom`, for example in a comparison
  `P = owl:differentFrom`, or another atom of its body has to say what `P` is.
- `@rule "name"` before a clause names it for `explain`. Without it the name is the number of the
  clause in the text, facts included: `"rule 3"`. A name of a rule of a profile is refused.
- The comparisons, functions and aggregates are those of [Datalog programs](datalog.md). Negation and
  aggregates may read `triple` and relations that do not depend on `t`. Every rule of a profile
  derives `t` from `t`, so a rule that derives `t` cannot negate or count what depends on `t`:
  `QuerySyntaxError`, "the program is not stratifiable". A relation that no rule for `t` reads can.
  With negation or an aggregate the `"conservative"` policy rebuilds at every change.
- Errors in the text are `QuerySyntaxError` with the position in it.
- `is_subclass` and `unsatisfiable_classes` ask what holds for a fresh instance (above), which only the
  profile's rules type. A rule that derives `rdfs:subClassOf` counts for them; one that types
  individuals does not make a class a subclass of another one. A rule that derives
  `X rdf:type owl:Nothing` reports `X` among the `inconsistencies()` under OWL 2 RL.

### Named graphs

A dataset (TriG, N-Quads) keeps the ontology and the data of every source in graphs of their own,
in one snapshot. `graph=` tells the reasoner what to read: the node ID of a named graph, `None` for
the default graph, or an iterable of them, whose union is reasoned over as one RDF graph (a triple
of several graphs counts once, and a blank node of several graphs is one node):

```python
kb = """
PREFIX : <http://ex/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
<urn:onto> { :Cat rdfs:subClassOf :Animal . }
<urn:data> { :tom a :Cat . }
"""
g = cg.Graph(directed=True, multigraph=True)
rdf.load_into(g, kb, "trig")
schema = ontology.reasoner(g.commit("first"), graph="urn:onto")
assert schema.is_subclass("http://ex/Cat", "http://ex/Animal")
assert ("http://ex/tom", TYPE, "http://ex/Cat") not in schema  # the data is another graph

both = ontology.reasoner(schema.snapshot, graph=["urn:onto", "urn:data"])
assert ("http://ex/tom", TYPE, "http://ex/Animal") in both
rdf.load_into(g, kb.replace(":tom a :Cat .", ":tom a :Cat . :kitty a :Cat ."), "trig")
both = both.at(g.commit("another cat"))
assert both.mode == "incremental" and ("http://ex/kitty", TYPE, "http://ex/Animal") in both
assert schema.at(both.snapshot).stats["changed_facts"] == 0  # the ontology did not change

closure = both.materialize("closure", graph="urn:inferred")
assert set(rdf.triples(closure, "urn:inferred")) == set(both.inferred())
```

Updates read only the changes to these graphs; a graph that the snapshot does not hold is empty
until a version adds triples to it. A triple leaves a union with the last graph that has it: when a
source withdraws what another one asserts as well, or a commit moves a triple from graph to graph,
nothing changes, and the `"conservative"` policy has nothing to rebuild. A reasoner over several graphs
cannot tell where inferred
triples belong, so `materialize` needs `graph=` there (`InvalidValueError` otherwise). A string
that cannot name a graph and a selection without any graph raise `InvalidValueError` too.

## Rule coverage

Every rule of RDFS entailment ([RDF 1.1 Semantics], §9.2) and of OWL 2 RL/RDF ([OWL 2 Profiles],
§4.3, tables 4–9), with its coverage. Rules that conclude `false` list, after the colon, the
terms of their inconsistencies.

[RDF 1.1 Semantics]: https://www.w3.org/TR/rdf11-mt/
[OWL 2 Profiles]: https://www.w3.org/TR/owl2-profiles/

### RDFS

| Rule | Coverage | What it does, or why it is excluded |
|---|---|---|
| `rdfD1` | excluded | datatype entailment: it would add a blank node for every literal |
| `rdfD2` | covered | every predicate is a property |
| `rdfs1` | excluded | datatype entailment: it types the IRIs of recognized datatypes |
| `rdfs2` | covered | domains |
| `rdfs3` | covered | ranges |
| `rdfs4a` | covered | subjects are resources |
| `rdfs4b` | covered | objects are resources |
| `rdfs5` | covered | rdfs:subPropertyOf is transitive |
| `rdfs6` | covered | rdfs:subPropertyOf is reflexive on properties |
| `rdfs7` | covered | subproperties |
| `rdfs8` | covered | classes are subclasses of rdfs:Resource |
| `rdfs9` | covered | subclass membership |
| `rdfs10` | covered | rdfs:subClassOf is reflexive on classes |
| `rdfs11` | covered | rdfs:subClassOf is transitive |
| `rdfs12` | covered | container membership properties |
| `rdfs13` | covered | datatypes are subclasses of rdfs:Literal |
| `axiomatic triples` | excluded | the RDF and RDFS axiomatic triples (infinitely many: rdf:_1, rdf:_2, ...) are not added, as in OWL 2 RL/RDF |

### OWL 2 RL, table 4: equality

| Rule | Coverage | What it does, or why it is excluded |
|---|---|---|
| `eq-ref` | covered | owl:sameAs is reflexive |
| `eq-sym` | covered | owl:sameAs is symmetric |
| `eq-trans` | covered | owl:sameAs is transitive |
| `eq-rep-s` | covered | replacement of subjects |
| `eq-rep-p` | covered | replacement of predicates |
| `eq-rep-o` | covered | replacement of objects |
| `eq-diff1` | covered | owl:sameAs and owl:differentFrom: (x, y) |
| `eq-diff2` | covered | owl:AllDifferent with owl:members: (x, zi, zj) |
| `eq-diff3` | covered | owl:AllDifferent with owl:distinctMembers: (x, zi, zj) |

### OWL 2 RL, table 5: properties

| Rule | Coverage | What it does, or why it is excluded |
|---|---|---|
| `prp-ap` | covered | the nine built-in annotation properties |
| `prp-dom` | covered | domains |
| `prp-rng` | covered | ranges |
| `prp-fp` | covered | functional properties |
| `prp-ifp` | covered | inverse-functional properties |
| `prp-irp` | covered | irreflexive properties: (x, p) |
| `prp-symp` | covered | symmetric properties |
| `prp-asyp` | covered | asymmetric properties: (x, p, y) |
| `prp-trp` | covered | transitive properties |
| `prp-spo1` | covered | subproperties |
| `prp-spo2` | covered | property chains |
| `prp-eqp1` | covered | equivalent properties |
| `prp-eqp2` | covered | equivalent properties |
| `prp-pdw` | covered | disjoint properties: (x, p1, p2, y) |
| `prp-adp` | covered | owl:AllDisjointProperties: (u, pi, pj, v) |
| `prp-inv1` | covered | inverse properties |
| `prp-inv2` | covered | inverse properties |
| `prp-key` | covered | keys |
| `prp-npa1` | covered | negative object property assertions: (x, i1, p, i2) |
| `prp-npa2` | covered | negative data property assertions: (x, i, p, lt) |

### OWL 2 RL, table 6: classes

| Rule | Coverage | What it does, or why it is excluded |
|---|---|---|
| `cls-thing` | covered | owl:Thing is a class |
| `cls-nothing1` | covered | owl:Nothing is a class |
| `cls-nothing2` | covered | members of owl:Nothing: (x) |
| `cls-int1` | covered | members of every conjunct are members of the intersection |
| `cls-int2` | covered | members of an intersection are members of its conjuncts |
| `cls-uni` | covered | members of a disjunct are members of the union |
| `cls-com` | covered | a member of a class and its complement: (x, c1, c2) |
| `cls-svf1` | covered | existential restrictions |
| `cls-svf2` | covered | existential restrictions on owl:Thing |
| `cls-avf` | covered | universal restrictions |
| `cls-hv1` | covered | value restrictions |
| `cls-hv2` | covered | value restrictions |
| `cls-maxc1` | covered | maximum cardinality 0: (u, x, p, y) |
| `cls-maxc2` | covered | maximum cardinality 1 |
| `cls-maxqc1` | covered | maximum qualified cardinality 0: (u, x, p, y) |
| `cls-maxqc2` | covered | maximum qualified cardinality 0 on owl:Thing: (u, x, p, y) |
| `cls-maxqc3` | covered | maximum qualified cardinality 1 |
| `cls-maxqc4` | covered | maximum qualified cardinality 1 on owl:Thing |
| `cls-oo` | covered | enumerations |

### OWL 2 RL, table 7: class axioms

| Rule | Coverage | What it does, or why it is excluded |
|---|---|---|
| `cax-sco` | covered | subclass membership |
| `cax-eqc1` | covered | equivalent classes |
| `cax-eqc2` | covered | equivalent classes |
| `cax-dw` | covered | a member of two disjoint classes: (x, c1, c2) |
| `cax-adc` | covered | owl:AllDisjointClasses: (z, ci, cj) |

### OWL 2 RL, table 8: datatypes

The rules use the value spaces of [`chronograph.rdf`](rdf.md) (see "Literals" above).

| Rule | Coverage | What it does, or why it is excluded |
|---|---|---|
| `dt-type1` | covered | the datatypes of OWL 2 RL, xsd:date, rdf:langString and rdf:dirLangString are datatypes |
| `dt-type2` | covered | a literal is a value of every datatype whose value space contains its data value (derived where a rule can read it) |
| `dt-eq` | covered | literals with the same data value are the same |
| `dt-diff` | covered | literals with different data values are different (between two literals, derived where an axiom uses owl:differentFrom or a rule of one's own names it; eq-diff1, prp-irp and prp-pdw compare the values) |
| `dt-not-type` | covered | a literal typed with a datatype whose value space does not contain its data value, or whose lexical form its own datatype does not have: (lt, dt) |

### OWL 2 RL, table 9: schema vocabulary

| Rule | Coverage | What it does, or why it is excluded |
|---|---|---|
| `scm-cls` | covered | every class lies between owl:Nothing and owl:Thing |
| `scm-sco` | covered | rdfs:subClassOf is transitive |
| `scm-eqc1` | covered | equivalent classes are mutual subclasses |
| `scm-eqc2` | covered | mutual subclasses are equivalent |
| `scm-op` | covered | object properties are their own subproperties |
| `scm-dp` | covered | data properties are their own subproperties |
| `scm-spo` | covered | rdfs:subPropertyOf is transitive |
| `scm-eqp1` | covered | equivalent properties are mutual subproperties |
| `scm-eqp2` | covered | mutual subproperties are equivalent |
| `scm-dom1` | covered | domains widen along subclasses |
| `scm-dom2` | covered | subproperties inherit domains |
| `scm-rng1` | covered | ranges widen along subclasses |
| `scm-rng2` | covered | subproperties inherit ranges |
| `scm-hv` | covered | value restrictions along subproperties |
| `scm-svf1` | covered | existential restrictions along subclasses |
| `scm-svf2` | covered | existential restrictions along subproperties |
| `scm-avf1` | covered | universal restrictions along subclasses |
| `scm-avf2` | covered | universal restrictions along subproperties |
| `scm-int` | covered | an intersection is a subclass of its conjuncts |
| `scm-uni` | covered | the disjuncts are subclasses of a union |

### Class-level rules

The rules behind `is_subclass` and `unsatisfiable_classes`: instance rules applied to the fresh
instance of every named class (`ptype`, `pval`, `pall` in explanations), and the rules that make
a class unsatisfiable (`unsat`). The RDFS profile has `class:classes` (IRIs typed `rdfs:Class`
or used with `rdfs:subClassOf`), `class:self` and `class:rdfs9`; the OWL 2 RL profile has the
others.

| Rule | Coverage | What it does |
|---|---|---|
| `class:classes` | covered | named classes: IRIs typed owl:Class or rdfs:Class, or used with rdfs:subClassOf, owl:equivalentClass or owl:disjointWith |
| `class:self` | covered | the fresh instance of C is a member of C |
| `class:rdfs9` | covered | rdfs9 for the fresh instance |
| `class:cax-sco` | covered | cax-sco for the fresh instance |
| `class:cax-eqc1` | covered | cax-eqc1 for the fresh instance |
| `class:cax-eqc2` | covered | cax-eqc2 for the fresh instance |
| `class:cls-int1` | covered | cls-int1 for the fresh instance |
| `class:cls-int2` | covered | cls-int2 for the fresh instance |
| `class:cls-uni` | covered | cls-uni for the fresh instance |
| `class:cls-hv1` | covered | cls-hv1 for the fresh instance |
| `class:prp-spo1` | covered | prp-spo1 for the fresh instance |
| `class:prp-eqp1` | covered | prp-eqp1 for the fresh instance |
| `class:prp-eqp2` | covered | prp-eqp2 for the fresh instance |
| `class:prp-dom` | covered | prp-dom for the fresh instance |
| `class:cls-hv2` | covered | cls-hv2 for the fresh instance |
| `class:cls-svf1` | covered | cls-svf1 for the fresh instance |
| `class:cls-svf2` | covered | cls-svf2 for the fresh instance |
| `class:cls-nothing2` | covered | unsatisfiable: a subclass of owl:Nothing |
| `class:cax-dw` | covered | unsatisfiable: a subclass of two disjoint classes |
| `class:cax-adc` | covered | unsatisfiable: a subclass of two members of owl:AllDisjointClasses |
| `class:cls-com` | covered | unsatisfiable: a subclass of a class and its complement |
| `class:cls-maxc1` | covered | unsatisfiable: a value for a property with maximum cardinality 0 |
| `class:cls-maxqc1` | covered | unsatisfiable: a value of a class with maximum qualified cardinality 0 |
| `class:cls-maxqc2` | covered | unsatisfiable: a value with maximum qualified cardinality 0 on owl:Thing |
| `class:prp-pdw` | covered | unsatisfiable: one value for two disjoint properties |

The rules for restrictions with a value follow these, so an explanation uses them only where the
others do not lead to the conclusion as early. They hold in the Direct Semantics of OWL 2: take any model, a member of
`P some D` and its value in `D`; the last column says why the rule is right about this pair.
Their arguments are nodes of the graph, so they create nothing and end. An equivalent property is
a subproperty in both directions (`scm-eqp1`).

| Rule | Coverage | What it does | Why it is sound |
|---|---|---|---|
| `class:properties` | covered | the properties of restrictions with a value | every property is a subproperty of itself |
| `class:scm-spo` | covered | scm-spo for them and for their inverses | a pair of `P` is one of `Q`, turned round or not, and so one of every property above `Q` |
| `class:prp-inv1` | covered | prp-inv1 for the pairs of these properties | a pair of `Q` turned round is one of its inverse; turned round twice it is the same pair |
| `class:prp-inv2` | covered | prp-inv2 for the pairs of these properties | the same, since `owl:inverseOf` holds in both directions |
| `class:prp-symp` | covered | prp-symp for the pairs of these properties | a symmetric property is its own inverse |
| `class:prp-inv` | covered | a value of the fresh instance along two inverses | a pair of `P` is one of `Q` |
| `class:prp-rng` | covered | prp-rng of an inverse for the fresh instance | the instance is a value of `Q`, so it is in the range of `Q` |
| `class:value` | covered | the value that P some D requires is a member of D | the meaning of `owl:someValuesFrom` |
| `class:value-cax-sco` | covered | cax-sco for the required value | a member of a class is one of its superclasses |
| `class:value-prp-rng` | covered | prp-rng for the required value | it is a value of every `Q` above `P` |
| `class:value-prp-dom` | covered | prp-dom of an inverse for the required value | it has the instance as its value for `Q` |
| `class:value-cls-svf2` | covered | cls-svf2 of an inverse for the required value | it has a value for `Q`, and everything is in `owl:Thing` |
| `class:value-some` | covered | a required value that is a member of P some D itself | what holds for every member of a restriction holds for this one |
| `class:some-prp-dom` | covered | prp-dom for the members of P some D | a member has a value for `P`, and so for every `Q` above it |
| `class:some-prp-rng` | covered | prp-rng of an inverse for the members of P some D | a member is a value of `Q` |
| `class:some-cls-svf1` | covered | cls-svf1 for the members of P some D | the same value is one for `Q`, and in the class `E` of the wider restriction |
| `class:some-cls-svf2` | covered | cls-svf2 for the members of P some D | the same value is one for `Q`, and everything is in `owl:Thing` |
| `class:some` | covered | a fresh instance that is a member of P some D | what holds for every member of a restriction holds for this one |
| `class:value-cls-nothing2` | covered | no value: a member of owl:Nothing | `owl:Nothing` is empty |
| `class:value-cax-dw` | covered | no value: a member of two disjoint classes | they have no common member |
| `class:value-cax-adc` | covered | no value: a member of two members of owl:AllDisjointClasses | they have no common member |
| `class:value-cls-com` | covered | no value: a member of a class and its complement | they have no common member |
| `class:value-unsat` | covered | no value: a member of an unsatisfiable class or restriction | it is empty in every model |
| `class:some-unsat` | covered | unsatisfiable: a subclass of P some D that can have no value | every member would need the value |

## Alignment

`ontology.align(a, b, *, left_graph=None, right_graph=None, threshold=0.6, structural=True,
properties=True, subsumptions=False)` returns `Correspondence(source, target, relation, confidence, kind, matcher)` tuples between the
classes (`kind="class"`) and properties (`"property"`) of a source ontology `a` and a target
ontology `b`, sorted by kind, source and target. `relation` is `"="`, or `"<"` / `">"` for
subsumptions, as in the Alignment API; `c.triple("owl")` is the axiom it states
(`owl:equivalentClass`, `owl:equivalentProperty`, `rdfs:subClassOf`, `rdfs:subPropertyOf`) and
`c.triple("skos")` the SKOS mapping property (`skos:exactMatch`, `skos:broadMatch`,
`skos:narrowMatch`; `ontology.SKOS` is the namespace). Another relation or kind is an
`InvalidValueError`, as it is in `evaluate`, `repair` and `integrate`. So is a source or a target that
is no absolute IRI, for `triple`, `repair` and `integrate`; whether an ontology mentions it does not
matter.

- **Entities.** A class is an IRI typed `owl:Class` or `rdfs:Class`, a term of an
  `rdfs:subClassOf`, `owl:equivalentClass` or `owl:disjointWith` triple, or the subject or a
  member of an `owl:unionOf` or `owl:intersectionOf` list, declared or not: the classes the
  [reasoner](#reasoning) finds in the asserted triples. A property is an IRI typed
  `owl:ObjectProperty`, `owl:DatatypeProperty` or `rdf:Property`, a term of an
  `rdfs:subPropertyOf` triple, or the subject of an `rdfs:domain` or `rdfs:range` triple. The
  terms of RDF, RDFS, OWL, XSD and SKOS are left out.
- **Names.** Labels (`rdfs:label`, `skos:prefLabel`, `skosxl:prefLabel`), synonyms
  (`skos:altLabel`, `skosxl:altLabel`, `skosxl:hiddenLabel`, `oboInOwl:hasExactSynonym`,
  `oboInOwl:hasRelatedSynonym`, `oboInOwl:hasSynonym`) or, for an entity without a label, the
  local name of its IRI. When the value of such a property is a node, as in SKOS-XL and in OBO's
  first OWL form, the name is the node's `rdfs:label` or `skosxl:literalForm`. Names are
  normalized: camel case and letter–digit boundaries split, lower case, everything that is not a
  letter or a digit a space.
- **Lexical matchers.** Two entities have an equal-name score and a similarity, each that of
  their best pair of names, and their lexical score is the larger one:
  - The *equal-name score* is 1 for two equal labels (matcher `"label"`), 0.9 for a label equal to
    a synonym or two equal synonyms (`"synonym"`), and 0 without equal names.
  - The *similarity* compares the tokens of two names, which are their words without stop words
    ("of", "the"), by a symmetric Monge–Elkan measure: every token contributes its best match in
    the other name, 1 for an equal token, the ISUB similarity of Stoilos, Stamou and Kollias
    (ISWC 2005) for one that is at least 0.75 similar (a typo) and else 0. The mean is weighted by
    `1/√df`, where `df` counts the classes (or properties) of both ontologies that have the token
    in a name, and the means of the two directions are averaged. Only when a name consists of stop
    words are the two whole names compared, by ISUB. Equal names have a similarity of 1.

  Candidates are the pairs of entities whose names share a token or enough character trigrams
  (Dice ≥ 0.4).
- **Structural matchers.** Anchors are mutually best pairs with a lexical score of at least 0.8;
  the neighbours (superclasses and subclasses) of anchored classes become candidates too.
  Similarity flooding (Melnik, Garcia-Molina and Rahm, ICDE 2002; inverse-product propagation,
  fixpoint formula C, at most 10 rounds) propagates lexical scores along subclass links, and
  neighbourhood agreement, after LogMap's locality principle, is the fraction of neighbours that
  anchors pair up. A pair's confidence is the larger of its equal-name score and
  `0.6 × similarity + 0.4 × (flooding + agreement) / 2`; without equal names, the matcher is
  `"structural"` when `(flooding + agreement) / 2` is larger than the similarity and `"lexical"`
  otherwise. For properties, both terms are the fraction of their domains and ranges that the
  class correspondences pair up. With `structural=False`, the confidence is the lexical score, so
  equal names score 1 with a synonym too.
- **Selection.** One-to-one and greedy by decreasing confidence, ties broken by the source and
  then the target IRI, keeping confidences of at least `threshold`. With `subsumptions=True`,
  classes left without an equivalent get `"<"` / `">"` correspondences (matcher
  `"containment"`) when the tokens of one name are a proper subset of the other's and both end
  with the same head word ("Flying animal" < "Animal"). Their confidence is `0.5 + 0.5 × J`, where
  `J` is the weight of the shared tokens divided by that of all tokens.

"Red Car" and "Blue Car" share one of their two tokens. As the only names, "car" occurs twice and
the others once, so their similarity is `(1/√2) / (1 + 1/√2) = √2 − 1` in either direction:

```python
import math

cars = [
    rdf.parse(f"""
    PREFIX owl: <http://www.w3.org/2002/07/owl#>
    PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
    <http://ex/{color}/car> a owl:Class ; rdfs:label "{color} Car" .""", "turtle")
    for color in ("Red", "Blue")
]
(match,) = ontology.align(*cars, threshold=0.4, structural=False)
assert match.matcher == "lexical" and math.isclose(match.confidence, math.sqrt(2) - 1)
```

`left_graph` and `right_graph` say which graphs of `a` and of `b` are the ontologies, as `graph` does
for the [reasoner](#named-graphs); [two ontologies in one dataset](#two-ontologies-in-one-dataset) has
an example.

The result depends only on the two ontologies' triples and the options: no hash order, threads
or clocks. `evaluate(found, reference)` compares two alignments by source, target, relation and
kind (`Evaluation(precision, recall, f1, true_positives, false_positives, false_negatives)`).

**Quality.** `generate_pair(seed, *, classes=60, properties=8, synonyms=0.3, label_noise=0.3,
structure_noise=0.1, drop=0.1, extra=0.1, disjointness=0.3)` makes a pair of ontologies and
their reference alignment, the same on every platform. Ontology `a` is a random taxonomy whose
pseudo-word labels repeat head words down the hierarchy ("Feta Kamido" under "Kamido"), with
synonyms, disjoint siblings and properties with domains and ranges. Ontology `b` is a perturbed
copy with shuffled opaque IRIs: classes dropped and added, labels perturbed (a synonym, a typo,
reordered or dropped words, another spelling style), some labels written as `skos:prefLabel`,
subclass links moved up a level.

```python
pair = ontology.generate_pair(7, label_noise=0.3)
scores = ontology.evaluate(ontology.align(pair.a, pair.b), pair.reference)
assert scores.precision > 0.9 and scores.recall > 0.8
```

The means over 20 held-out seeds (100–119; the matchers were tuned on seeds 0–4) of 60-class
pairs with the other options at their defaults, from the
[ontology benchmark](performance.md#ontology-reasoning-alignment-and-repair-05):

| Label noise | Matchers | Precision | Recall | F1 |
|---:|---|---:|---:|---:|
| 0.0 | lexical | 0.972 | 0.988 | 0.980 |
| 0.0 | lexical + structural | 1.000 | 1.000 | 1.000 |
| 0.2 | lexical | 0.945 | 0.917 | 0.930 |
| 0.2 | lexical + structural | 0.989 | 0.925 | 0.956 |
| 0.4 | lexical | 0.902 | 0.818 | 0.858 |
| 0.4 | lexical + structural | 0.978 | 0.812 | 0.887 |
| 0.6 | lexical | 0.847 | 0.740 | 0.789 |
| 0.6 | lexical + structural | 0.957 | 0.735 | 0.831 |

The structural matchers mostly buy precision: they veto lexical look-alikes whose neighbourhoods
disagree. Recall falls with label noise because a perturbed label can share no token and few
trigrams with the original; such pairs are found only when the structure around them is
anchored.

On ontologies that people wrote the task is harder. At the default options `align` reaches F1 0.857
(precision 0.971, recall 0.766) on the anatomy track of the Ontology Alignment Evaluation Initiative
and 0.657 (0.751, 0.584) on the 21 pairs of its conference track; systems of the 2023 campaign reach
0.76–0.94 on the former, the best of them with background knowledge that `align` does not use. See the
[measurements](performance.md#ontology-reasoning-alignment-and-repair-05).

## Repair

`ontology.repair(a, b, alignment, *, left_graph=None, right_graph=None, method="auto",
profile="owl-rl", exact_limit=40, max_nodes=1_000_000, max_updates=10_000, max_facts=10_000_000,
max_work=1_000_000_000)` reads every correspondence as its OWL axiom and reasons over the two
ontologies, merged as by [`integrate`](#integration), with the alignment's axioms (class-level rules
of the profile). The classes the alignment makes unsatisfiable, but the ontologies alone leave
satisfiable, are `unsatisfiable`; the classes the ontologies alone make unsatisfiable are
`preexisting`, and no repair changes them.

**Conflicts.** For every new unsatisfiable class, the asserted premises of its derivation
include some correspondences. They are minimized by dropping one at a time while the class stays
unsatisfiable, so a conflict is a minimal set of correspondences that makes the class
unsatisfiable (minimal as the reasoner decides). Every repair removes at least one
correspondence of every conflict. A correspondence whose axiom one of the ontologies already
asserts is never removed: removing it changes nothing. That goes for every graph that `left_graph` and
`right_graph` select. So correspondences that stand in a graph of their own are repaired when that
graph is not selected and they are given as the `alignment`.

**Methods.**

- `"greedy"`, in the style of ALCOMO and LogMap, adds the correspondences by decreasing
  confidence (ties in sorted order) and keeps each one that makes no new class unsatisfiable:
  a maximal coherent subset, after one reasoner update per correspondence and those that
  minimize the conflict of each one it removes.
- `"exact"` computes a minimum-weight hitting set of the conflicts found so far by branch and
  bound, with weights the confidences in millionths (exact integers), removes it and reasons
  again; new unsatisfiable classes give new conflicts, until none is left (implicit hitting
  sets). It raises `LimitExceededError` when the conflicts involve more than `exact_limit`
  correspondences, the search visits more than `max_nodes` nodes or it takes more than
  `max_updates` updates of the reasoner. Most of its time goes into those updates: one for each
  correspondence that is tried in minimizing a conflict, and one for each hitting set.
- `"auto"` is exact when it can be and greedy otherwise, with the `reason`.

**Limits.** `max_updates` counts what `updates` counts. An exact repair takes about four updates for
each unsatisfiable class: 478 for the 116 classes that eight wrong correspondences made
unsatisfiable in a pair of `ontology.generate_pair` with 60 classes. The limit does not bound the
greedy repair, so `"auto"` may take up to `max_updates` updates and then those of the greedy
repair. `max_facts` and
`max_work` are those of [`ontology.reasoner`](#reasoning), for each reasoning; past them every
method raises `LimitExceededError`.

**Guarantees.** After any repair, no class is unsatisfiable except the `preexisting` ones: both
methods end with a reasoner over the two ontologies and the kept correspondences that finds no
other unsatisfiable class.
An exact repair (`method == "exact"`, `optimal` true) is a minimum: no set of correspondences
whose removal leaves no new unsatisfiable class (as the reasoner decides) has a smaller total
confidence, because every such set hits every conflict and the hitting set is minimum over the
conflicts. Among equally light repairs it removes the fewest correspondences, then the first in
sorted order. A greedy repair is maximal (adding back any removed correspondence makes a class
unsatisfiable) but may lose more confidence: a confident wrong correspondence kept early can
push out several right ones. In the [benchmark](performance.md#ontology-reasoning-alignment-and-repair-05),
on 20 generated pairs with three wrong correspondences added to each alignment, the exact repair
removed 10 correspondences (confidence 8.375), all wrong by the reference, where the greedy one
removed 28 (25.683), 21 of them right.

Every `Removal` lists the conflicts it resolves; every `Conflict` names its class, its
correspondences and the derivation of the class's unsatisfiability. `Repair.loss` is the removed
confidence and `updates` the reasoner updates performed.

## Integration

`ontology.integrate(a, b, alignment, *, left_graph=None, right_graph=..., graph=..., repair=True,
method="auto", profile="owl-rl", exact_limit=40, max_nodes=1_000_000, max_updates=10_000,
max_facts=10_000_000, max_work=1_000_000_000, vocabulary="owl",
provenance="chronograph.ontology", message="integrate")` repairs the alignment (unless `repair=False`), then commits on a branch of
`a` the triples of `b` and of the kept correspondences. IRIs, and so namespaces, stay as they
are; a triple of both ontologies keeps the annotations of `a`. Blank nodes stay apart, as in an
RDF merge: `[ a :Person ]` in both ontologies is two persons. A blank node of `b` with the label
of one of `a` gets the next [copy number](rdf.md#the-mapping), so the labels of the result are
stable as well. Two versions of one lineage are one ontology that was edited, so they
[share blank nodes](rdf.md#the-mapping): those of the last version that both contain. The result:

- `snapshot`: the integrated ontology, a child of `a`, so `cg.diff(a, snapshot)` is what
  integration added. Each correspondence's triple has the edge attributes `confidence`,
  `matcher` and `provenance`, which [RDF serialization](rdf.md#the-mapping) writes as RDF 1.2
  annotations (`attr:confidence`, `attr:matcher`, `attr:provenance`). A correspondence whose
  triple an ontology already asserts is not written again (`already_asserted`).
  `vocabulary="skos"` writes SKOS mapping properties instead of OWL axioms; they carry no OWL
  semantics, so the taxonomy keeps the two ontologies apart. SKOS does not tell classes from
  properties either: when two IRIs denote both a class and a property, their two correspondences
  are one SKOS triple. It is written once if both have the same confidence and matcher; otherwise
  `integrate` raises `InvalidValueError` rather than drop the evidence of one, unless the repair
  removes the other.
- `taxonomy`: a simple directed graph with a node per group of equivalent named classes (its
  smallest IRI; attributes `members` and `ontologies`, `["a"]`, `["b"]` or `["a", "b"]`) and an
  edge to each direct superclass group: the transitive reduction of the entailed subsumptions
  between groups. The terms of RDF, RDFS, OWL and XSD, such as `owl:Thing` and `rdfs:Resource`, are
  left out, also when an ontology mentions them. `ontologies` names those that have a member of
  the group as a class, in the sense of [`align`](#alignment); a class that only the reasoner
  finds, for example through a subproperty of `rdfs:subClassOf`, comes from the ontologies whose
  triples mention it, and one that no ontology mentions from `a` if it is the source of a
  correspondence and from `b` if it is a target.
- `correspondences`, `repair` and `report`: the correspondences kept, the repair, and the
  counts `triples`, `classes` (those of the taxonomy), `groups`, `merged_groups`,
  `taxonomy_edges`, `correspondences`, `removed`, `written` (new triples of correspondences),
  `already_asserted`,
  `cross_subsumptions` (entailed subsumptions between classes of different ontologies that are
  not equivalences), `inconsistencies`, and the list `unsatisfiable`.

### Two ontologies in one dataset

Ontologies that are graphs of one dataset need no snapshots of their own. `a` and `b` can be the same
snapshot, and `left_graph` and `right_graph` select what is read of each: the node ID of a named graph,
`None` for the default graph, or several, whose union is one ontology. A graph that is not there is an
empty ontology. `integrate` writes to `graph`:

```python
sources = rdf.parse("""
PREFIX zoo: <http://zoo.example/>
PREFIX vet: <http://vet.example/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
<urn:zoo> {
  zoo:Bird a owl:Class ; owl:disjointWith zoo:Mammal .
  zoo:Bat a owl:Class ; rdfs:subClassOf zoo:Mammal .
}
<urn:vet> { vet:Bat a owl:Class ; rdfs:subClassOf vet:Bird . }
""", "trig")
graphs = {"left_graph": "urn:zoo", "right_graph": "urn:vet"}
found = ontology.align(sources, sources, **graphs)
fix = ontology.repair(sources, sources, found, **graphs)
assert [c.source for c in found] == ["http://zoo.example/Bat", "http://zoo.example/Bird"]
assert len(fix.removed) == 1  # a bat is no bird in the zoo

model = ontology.integrate(sources, sources, found, graph="urn:model", **graphs)
assert model.snapshot.parent_id == sources.version_id
assert rdf.triples(model.snapshot, "urn:zoo") == rdf.triples(sources, "urn:zoo")  # as it was
assert len(rdf.triples(model.snapshot, "urn:model")) == 6 + 1  # both ontologies, one correspondence
```

- **What is read.** Without `right_graph`, `integrate` takes the default graph of `b` as the ontology
  and copies the named graphs of `b` beside it, each under its name. With `right_graph`, also with
  `None`, no other graph of `b` is read.
- **Where the result goes.** `graph` gets the triples of both ontologies and of the correspondences.
  Without it, that is the graph that `left_graph` selects; if that selects several, `graph` is required
  (`InvalidValueError`), as for `materialize`. The other graphs of `a` stay as they are. If several
  graphs have a triple, it keeps the annotations that it has in `graph`, else those of `a`, else those
  of `b`, and within an ontology those of the default graph and then of the first name in sorted order.
- **What was in `graph` before** stays. The taxonomy, `unsatisfiable`, `inconsistencies` and
  `already_asserted` describe `graph` as a whole, with it; `ontologies` is `[]` for a group that nothing
  else mentions. The repair reads only the two ontologies. So a second run into the same graph
  keeps the correspondences of the first one, even those that it would remove now: clear the graph
  first to make it anew. `triples` counts all graphs of the snapshot.
- **Blank nodes.** In one dataset a blank node is the same node in every graph. So with one snapshot on
  both sides, `_:x` in both graphs is one node in the result, and what both ontologies say about it comes
  together. Of two snapshots, `[ a :Person ]` in both is two persons, and a label of `b` that `a` has in
  any of its graphs gets a new number. Documents that were loaded with
  [`append_into`](rdf.md#the-mapping) have no blank nodes in common, so the two ways agree for them, up to
  the labels.

## WebAssembly

The [WebAssembly protocol](wasm.md) has these operations. Snapshots come from
`rdf_parse` and `rdf_commit`; correspondences are objects
`{source, target, relation, confidence, kind, matcher}` (defaults `"="`, 1, `"class"`,
`"manual"`).

| `op` | Fields | Result |
|---|---|---|
| `index` with `kind: "reasoner"` | `snapshot`, `profile` ("owl-rl"), `graph` (what it reads: a node ID, `null` for the default graph, or an array of them), `policy` ("conservative"), `max_facts`, `max_work`, `rules` (the text of [rules of your own](#rules-of-your-own)) | `{index, kind, version, mode, policy, profile, rules, graph, facts, triples, inferred, classes, unsatisfiable, inconsistencies, stats}` (counts) |
| `index_at` | `index`, `snapshot` | the reasoner of a descendant version |
| `index_read` | `index`, `query`: `"triples"` (default), `"inferred"`, `"classes"`, `"subsumptions"`, `"equivalent_classes"`, `"unsatisfiable_classes"`, `"inconsistencies"`, `"contains"` (with `triple`), `"is_subclass"` (with `sub`, `sup`), `"superclasses"` or `"subclasses"` (with `class`) | `{triples}`, `{classes}`, `{subsumptions}`, `{groups}`, `{inconsistencies: [{rule, terms}]}`, `{contains}` or `{is_subclass}` |
| `index_explain` | `index`, and `triple`, `class` (unsatisfiable) or `inconsistency` (`{rule, terms}`) | `[{relation, fact, rule, kind, premises}]`, or `null` |
| `ontology_changes` | `index`, `other`: two versions of one reasoner | `{version, added, removed}`, both `{triples, unsatisfiable_classes, inconsistencies}` |
| `ontology_timeline` | `index`, `snapshots` | an array of `ontology_changes` feeds |
| `ontology_history` | `snapshot`, `subject`, `predicate`, `object`, `since` and the reasoner options | `{columns, spans, stats}` for the triples |
| `ontology_materialize` | `index`, `message` (""), `graph` (the graph the reasoner reads; `null` for the default graph) | the summary of the materialized snapshot |
| `ontology_rules` | `profile` ("owl-rl") | `[{name, table, covered, note}]` |
| `ontology_align` | `a`, `b`, `left_graph`, `right_graph` (what is read of each, like `graph` of `index`), `threshold` (0.6), `structural` (true), `properties` (true), `subsumptions` (false) | correspondences |
| `ontology_evaluate` | `found`, `reference` | `{precision, recall, f1, true_positives, false_positives, false_negatives}` |
| `ontology_repair` | `a`, `b`, `alignment`, `left_graph`, `right_graph`, `method` ("auto"), `profile`, `exact_limit` (40), `max_nodes`, `max_updates` (10000), `max_facts`, `max_work` | `{alignment, kept, removed: [{index, conflicts}], conflicts: [{class, correspondences, explanation}], method, optimal, loss, loss_millionths, unsatisfiable, preexisting, reason, updates}` (indexes into `alignment`) |
| `ontology_integrate` | `a`, `b`, `alignment`, `left_graph`, `right_graph` (`null` for the default graph alone; without the field the named graphs of `b` come along), `graph` (the graph that `left_graph` selects; `null` for the default graph), `repair` (true), `method`, `profile`, `exact_limit`, `max_nodes`, `max_updates`, `max_facts`, `max_work`, `vocabulary` ("owl"), `provenance`, `message` ("integrate") | the integrated snapshot's summary plus `taxonomy` (`{nodes: [{id, members, ontologies}], edges}`), `correspondences`, `repair` and `report` |
| `ontology_generate` | `seed` (0) and the options of `generate_pair` | `{a, b, reference}`: two Turtle documents and the reference alignment |

```js
const zoo = cg.call("rdf_parse", { data: zooTurtle, format: "turtle" });
const vet = cg.call("rdf_parse", { data: vetTurtle, format: "turtle" });
const found = cg.call("ontology_align", { a: zoo.snapshot, b: vet.snapshot });
const merged = cg.call("ontology_integrate", { a: zoo.snapshot, b: vet.snapshot, alignment: found });
const reasoner = cg.call("index", { snapshot: merged.snapshot, kind: "reasoner", policy: "dynamic" });
cg.call("index_read", { index: reasoner.index, query: "unsatisfiable_classes" });   // {classes: []}
```

The [Ontology Studio](ontology-studio.md) is a browser application built on these operations:
alignment, reasoning, repair, SHACL validation, curation on branches with merges, queries and
export, all on one versioned knowledge graph.

## Rust

```rust
use chronograph_core::datalog::DatalogOptions;
use chronograph_core::ontology::{
    align, align_on, integrate, repair, AlignOptions, IntegrateOptions, Profile, Reasoner, RepairOptions,
};
use chronograph_core::rdf::{self, Format, Graphs, ParseOptions};

let zoo = rdf::parse(zoo_turtle, Format::Turtle, &ParseOptions::default(), "zoo 1.0")?;
let vet = rdf::parse(vet_turtle, Format::Turtle, &ParseOptions::default(), "vet 1.0")?;
let r = Reasoner::build(&zoo, Profile::OwlRl)?;           // or build_with(.., DatalogOptions)
assert!(r.is_subclass("http://zoo.example/Penguin", "http://zoo.example/Animal"));
let found = align(&zoo, &vet, &AlignOptions::new())?;
let fixed = repair(&zoo, &vet, &found, &RepairOptions::new())?;
let merged = integrate(&zoo, &vet, &found, &IntegrateOptions::new())?;
let moved = r.at(&later)?;                                 // incremental, like Datalog::at
let change = r.changes(&moved)?;                           // EntailmentChanges { version_id, added, removed }
let feeds = r.timeline(std::slice::from_ref(&later))?;
let past = chronograph_core::ontology::history(&later, r.graphs(), r.profile(), r.own_rules(),
    DatalogOptions::new(), (None, Some("urn:knows"), None), None)?;

let graphs = Graphs::union([Some("urn:onto"), Some("urn:data")])?;   // None: the default graph
let of_graphs = Reasoner::build_on(&dataset, &graphs, Profile::OwlRl, DatalogOptions::new())?;
let closure = of_graphs.materialize_into(Some("urn:inferred"), "closure")?;

let (left, right) = (Graphs::named("urn:zoo")?, Graphs::named("urn:vet")?);
let found = align_on((&dataset, &left), (&dataset, &right), &AlignOptions::new())?;   // repair_on, too
let options = IntegrateOptions::new()
    .with_left_graphs(left)
    .with_right_graphs(right)
    .with_graph(Some("urn:model"));
let model = integrate(&dataset, &dataset, &found, &options)?;
let rules = r#"@rule "uncle" t(X, <urn:uncle>, Z) :- t(X, <urn:parent>, Y), t(Y, <urn:brother>, Z)."#;
let with_rules = Reasoner::build_with_rules(&dataset, &graphs, Profile::OwlRl, rules, DatalogOptions::new())?;
```

## Verification

- **owlrl as the oracle.** `tests/python/test_ontology.py` generates random ontologies (class
  and property hierarchies, every OWL 2 RL construct, individuals) and compares the reasoner
  with [owlrl] 7.6.2 on rdflib, a pinned test dependency: the RDFS entailments of 150 ontologies,
  the OWL 2 RL entailments and inconsistencies of 150 more, and the types owlrl derives for a
  fresh individual of each class against `is_subclass` (62 ontologies, equal; 15 more with
  `owl:hasValue`, where the reasoner must be sound). As owlrl creates no individuals, the fresh
  ones get the values that their restrictions require, and these values theirs. The comparisons leave out what owlrl does
  differently and check it separately: it adds `rdf:type rdfs:Resource` only for the triples of
  its first round, and skips the last list member in `prp-key`, `eq-diff2`, `eq-diff3` and
  `prp-adp`. The tests skip when owlrl is not installed.
- **Literals.** owlrl knows the datatype that a literal is written with and its supertypes, and
  finds ill-typed literals, which a test compares; it does not compare values. For 80 random
  ontologies with literals the tests give it the triples of table 8 from a model of the value
  spaces in Python's own numbers and times, and compare everything that the other rules derive
  from them. A Rust test runs the rules of table 8 to the letter, with a triple for every pair of
  literals, next to the reasoner.
- **Rules.** Every covered rule derives its conclusion on a minimal example and nothing without
  its premises; explanations are well-formed derivations whose steps name the rules.
- **Incremental equals fresh.** Random histories of insertions and deletions, under both
  policies and profiles, check that `at` gives every relation of the underlying Datalog index,
  the triples, the unsatisfiable classes and the inconsistencies of a fresh reasoner; so do the
  Python tests and the [benchmark](performance.md#ontology-reasoning-alignment-and-repair-05).
  `changes` between any two versions of these histories is the difference of what the two reasoners
  list, and in Python of the closures that owlrl computes for them.
- **Rules of your own.** Random rules (joins, recursion, negation, aggregates, new literals, axioms) over
  random ontologies are compared with a naive fixpoint: a reasoner without them, the rules in plain
  code, and again until nothing is new. Histories move them under both policies.
- **Repair.** Exact repairs are checked against an enumeration of every subset of small
  alignments: they leave no new unsatisfiable class and no lighter subset does.
- **Graphs.** Random histories over four graphs compare reasoners of six selections, moved under both
  policies, with reasoners of the same triples in one default graph. `align`, `repair` and `integrate` on
  random ontologies in the graphs of one dataset, and of two, are compared with the same functions on
  copies of these graphs in snapshots of their own.
- **Merges.** Random datasets with isomorphic blank nodes, triple terms and named graphs are merged
  and compared by RDFC-1.0 with one document that has the statements of both, and in Python with
  rdflib reading both documents into one graph.
- **Mutation controls.** [Verification](verification.md#mutation-controls) lists the deliberate
  bugs in the rule sets, the incremental path, the repair search, the alignment's tie-breaking and
  the integration's provenance and blank nodes that these tests must catch.

[owlrl]: https://github.com/RDFLib/OWL-RL

## Limitations

- OWL 2 RL is a rule profile: it is sound for OWL 2 but leaves out inferences that need
  reasoning by cases or existential individuals, and the class-level rules add a fresh instance
  per class without following its interactions with other individuals (above). Of the value that a
  restriction requires they know the types that follow from its class, the hierarchy of properties
  and inverses, but not those from `owl:allValuesFrom`, from an intersection that it is a member of
  by its conjuncts, from the existence of a value for an inverse in a class other than `owl:Thing`, or
  from its being the same as another value of a functional property or under a maximum cardinality.
- The datatype rules cover the datatypes that `chronograph.rdf` supports; nothing is concluded about
  the values of literals of others. The class-level rules do not follow the types of literals: a
  class whose instances need a value of two disjoint datatypes is not reported as unsatisfiable.
- `align`, `repair` and `integrate` read the classes, names and axioms of the graphs that are
  selected. If `right_graph` is not given, `integrate` copies the named graphs of `b` as well, but does
  not reason over them. A parallel edge
  that they read or copy and that is [no triple](rdf.md#the-mapping) raises `InvalidValueError`.
- Alignment compares names and the subclass structure; it does not use instances,
  definitions written as restrictions, or external background knowledge.
- The exact repair is limited to conflicts over `exact_limit` correspondences and to `max_updates`
  updates of the reasoner; past them `"auto"` gives the greedy repair.
