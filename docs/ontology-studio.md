# Ontology Studio

A browser application that integrates two ontologies end to end on Chronograph's WebAssembly
build: it loads the sources, aligns them, reasons over the result, finds and repairs incoherence,
validates instance data with SHACL, lets two curators work on branches, merges their work with
its conflicts, queries with SPARQL, Cypher and Datalog, and exports with provenance. Every step
is a commit of one versioned knowledge graph, and three incremental indexes — an OWL 2 RL
reasoner, a SHACL validator and a standing query that lists the alignment — follow every version
with `at()`. Everything runs in the tab: there is no server, and every number on the
[interactive page](https://yoichiozaki.github.io/chronograph/demo/ontology/) is computed by the
engine when you open it.

> **Synthetic data.** The two ontologies, the case reports and the shapes come from a seeded
> generator in this repository (`scripts/ontology_studio_data.py`); the medical terms are common
> words arranged for the demonstration. It is not a medical classification, and no third-party
> ontology data is used.

## The workflow

| View | What it shows | Engine operations |
|---|---|---|
| Sources | the clinic's classification and the registry's, their figures and class trees; the case reports and the shapes | `rdf_parse`, `rdf_commit`, `content`, `query` |
| Alignment | the aligner's candidates with their confidence and evidence (the matcher), scored against the reference; the correspondences a version holds, between classes or properties, with what their annotations say (the main things in columns, everything on demand); accepting or rejecting one is a commit on the selected branch | `ontology_align`, `ontology_evaluate`, `standing_query`, `sparql_query`, `sparql_update` |
| Reasoning | the unsatisfiable classes and inconsistencies of the viewed version with their derivations; how the reasoner reached the version (build, incremental update or rebuild, with its counters and time); a comparison with a fresh reasoner | `index` (`reasoner`), `index_at`, `index_read`, `explain`, `ontology_rules` |
| Repair | the correspondences to remove so that no class is unsatisfiable, with what their annotations say, the conflicts and their derivations; applying it is a commit | `ontology_repair`, `commit`, `sparql_query`, `sparql_update` |
| Validation | the SHACL report of the viewed version, kept current by `index_at`, with the update's counters; the report graph as Turtle | `index` (`shacl`), `index_at`, `index_read`, `shacl_report`, `rdf_serialize` |
| Curators | Alice's and Bob's branches with their scenario, a three-way merge and its conflict view, the semantic conflict the reasoner finds after the merge, and undo | `sparql_update`, `merge`, `merge_bases`, `sparql_query`, `diff`, `apply_diff`, `revert` |
| Query | SPARQL queries and updates, Cypher, a watch on a branch or answers over time for either language, Datalog with explanations | `sparql_query`, `sparql_update`, `query`, `index` (`standing_query`, `standing_sparql`, `datalog`), `standing_changes`, `query_history`, `sparql_query_history`, `explain` |
| Export | write the viewed version or add a document to a branch: Turtle, TriG, N-Triples, N-Quads, RDF/XML or JSON-LD. An export includes the correspondences' provenance as RDF 1.2 annotations and, optionally, the entailments marked `attr:inferred` | `rdf_append`, `rdf_serialize`, `ontology_materialize`, `query`, `sparql_query` |
| History | every commit of every branch with its figures (a triple and the annotation that is kept with it count as one) and how each index reached it, a chart, and the triple-level difference between two versions, its first 1,000 changes until somebody asks for all | `diff` and the indexes above |

The views read the version chosen in the bar at the top; actions commit on the head of the
selected branch and then show the new version. What somebody decides on is what they saw. So nothing is
written, and the page says where to look, if a branch has moved on since its conflict was found, if a
repair was computed for another version, or if a correspondence is accepted or rejected in an older version
and the head says anything else about it. Annotations that have no column in the table count as well,
because a rejection takes them along. A row says how many statements it does not show, and lists them on
demand. Version IDs (`1:25`) count every snapshot of the lineage, including the scratch versions a repair
creates, so they are not consecutive.

## The data

`scripts/ontology_studio_data.py` writes the bundle into `site/demo/ontology/data`, where it is
committed and served with the page: `clinic.ttl`, `registry.ttl`, `cases.ttl`, `shapes.ttl` and
`bundle.json`, the manifest with the reference alignment, the deliberate errors, the injected
case errors and the curators' scenario. It uses the standard library only and its own
pseudo-random generator (SplitMix64), so a seed gives the same bytes on every platform and Python
version; `--check` compares the committed bundle with the generator's output, and the site build
refuses a bundle that differs from it.

- **Two ontologies of one inventory.** About 330 concepts of anatomy, diseases, injuries and
  pathogens, written for this demo, are the common ground. The *clinic*
  (`http://clinic.example/onto#`) names its classes after their labels
  (`clinic:MyocardialInfarction`), uses `rdfs:label` and `skos:altLabel`, and keeps some
  categories disjoint: anatomical entities, diseases, injuries and organisms, and the four kinds
  of infection. The *registry* (`http://registry.example/rd/`) uses opaque codes (`rd:R10941`),
  British spelling, inverted labels ("Pancreatitis, acute"), synonyms as preferred labels,
  `skos:prefLabel` or `rdfs:label`, `oboInOwl` synonyms, a coarser hierarchy in places, and a few
  classes the other lacks. The seed decides which labels are perturbed (typos, inversions,
  swapped synonyms), which classes lose their label, and some structure noise. Diseases carry
  `owl:someValuesFrom` restrictions for their location and their agent.
- **The reference alignment** pairs the classes and properties that come from the same concept.
- **Three deliberate modelling errors.** The registry files tuberculosis under viral infections
  and the vermiform appendix under digestive system diseases; and the clinic's *Shock*
  (circulatory) shares its name with the registry's *Electric shock* (synonym "Shock"), an
  injury. Each makes the integrated ontology incoherent through the clinic's disjointness axioms.
- **Case reports.** 160 cases, half coded with the clinic's classes and half with the registry's,
  each with an ID, a patient, an onset date, a diagnosis and usually a site. Sixteen carry an
  injected error (a missing onset, a malformed ID, an invalid date, a birth year before 1900, an
  uncoded sex, two diagnoses, an anatomical structure or an unknown code as diagnosis, a missing
  patient, a disease as site), and one registry case is coded with the registry's appendix: an
  error that the registry's own misclassification hides.
- **Shapes.** A case has one ID of the form `C-0000`, one patient, one onset date, one diagnosis
  and at most one site; a patient has a birth year between 1900 and 2026 and a coded sex. A
  diagnosis must lead to the clinic's *Disease* or *Injury*, and a site to its *Anatomical
  entity*, along the path `(rdfs:subClassOf | owl:equivalentClass | ^owl:equivalentClass)*`, so a
  registry code conforms only once the alignment connects it. (A validator of the reasoner's
  [entailments](shacl.md#validating-what-an-ontology-entails) would need `rdfs:subClassOf` alone; the
  Studio shows the validation of the triples as they are.) A warning asks for a label on every class.
- **The curators' scenario.** Alice and Bob both fix the tuberculosis error and accept
  *Tuberculosis = TB* again, with different provenance; Alice also states that every pneumonia is
  an infectious disease, and Bob fixes the appendix, accepts it again and states that chemical
  pneumonitis is not infectious.

## What the engine finds on the bundled data

Observed with the bundled data (seed 7) in Node.js and in headless Chrome. The checks in
`tests/wasm/ontology_studio.mjs` and `tests/python/test_ontology_studio.py` assert every
qualitative claim below against the manifest (the claims about the errors and the repair for
seeds 1–3 too), never against numbers copied from a run.

- **Sources.** The clinic has 323 classes in 1,761 triples, the registry 316 classes in 1,579
  triples, 7 of them without a label. The reference alignment has 313 pairs (2 of them between
  properties).
- **Alignment.** The aligner proposes 297 candidates (239 by equal labels, 35 by synonyms, 23 by
  lexical similarity): precision 0.997, recall 0.946, F1 0.970. The one false positive is the
  homonym *Shock = Electric shock* (0.9, a synonym). The 17 pairs it misses are the unlabeled
  registry codes, typos ("Renal glomeurlus", "Artery, pumlonary"), British spellings of words it
  cannot pair ("Leukaemia") and synonyms the other side lacks ("Cranium", "Gluten enteropathy").
- **Integration and reasoning.** Integrating the registry through every candidate, without
  repair, gives a version of 5,198 triples. (An export writes 6,386: the annotation that a version keeps
  with each of the 297 correspondences is four triples in RDF.) The reasoner finds exactly eight
  unsatisfiable classes: the two sides of each error, and *Appendicitis* on both sides, because every
  appendicitis is located in an appendix, of which there can be none. It explains each: for *Tuberculosis*, the
  registry's `rd:R11914 rdfs:subClassOf rd:R12194` (TB under viral infection), the correspondence
  *Tuberculosis = TB* and the disjointness of viral and bacterial infections. Its inconsistencies are the
  invalid dates of the case reports (30 February), which are no values of `xsd:date`.
- **Repair.** The exact repair removes three correspondences of confidence 0.9 (a loss of 2.7,
  optimal, after 27 reasoner updates): the false positive, and two correct correspondences that
  the registry's errors make incoherent. Committing it leaves the ontology coherent, and the
  validator, updated incrementally (3 changed triples, 10 affected focus nodes), reports one new
  violation: case C-0028's site is the registry's appendix, which, without its correspondence,
  leads to a disease instead of an organ.
- **Validation.** With the clinic alone, the 160 case reports give 159 results: the registry's
  codes are unknown to the clinic. After the integration the validator reports exactly the 16
  injected case errors as violations, and the 7 unlabeled registry classes as warnings.
- **Curators.** Each step on each branch leaves the ontology coherent, and the reasoner follows
  every commit incrementally. Merging Alice's branch into main is clean; merging Bob's gives one
  conflict, because both accepted *Tuberculosis = TB* with different annotations, while their
  identical fixes of the registry merge cleanly. After the conflict is resolved the merge
  succeeds, and the reasoner finds what no change set shows: Alice's "every pneumonia is an
  infectious disease" and Bob's "chemical pneumonitis is not infectious" make *Chemical
  pneumonitis* unsatisfiable on both sides. Undoing Alice's axiom restores coherence. Bob's
  appendix fix also makes case C-0028 conform again and reveals the error the registry hid:
  case C-0127 is coded with the appendix, now an organ.
- **Three engines agree.** The diagnoses that lead to no disease or injury are the same for SHACL
  (its `sh:node` results), Datalog (the `unexplained` relation of the Query view's example) and
  SPARQL (a property path inside `FILTER NOT EXISTS`). All three take a diagnosis that is *Disease* or
  *Injury* itself for one that leads there, in no step, also when a curator has rejected the correspondences
  of these two.

## How it works

The application is a few files next to its data:

- [`studio.js`](../site/demo/ontology/studio.js) holds the logic and no DOM code, so that
  `tests/wasm/ontology_studio.mjs` runs it under Node.js against the real module. It talks to the
  engine through the Playground's wrapper ([`chronograph.js`](wasm.md#building-and-loading)) and
  loads the same `chronograph.wasm`; every number it returns comes from an engine response or
  from timing an engine call.
- [`worker.js`](../site/demo/ontology/worker.js) runs that logic in a module worker. It sends the
  page the figures of each new version so that looking up a name or filtering a table needs no engine.
- [`app.js`](../site/demo/ontology/app.js) renders the views and wires the controls;
  [`index.html`](../site/demo/ontology/index.html) and `app.css` give the page its structure and
  the site's look. The frames of wide tables come from [`frames.js`](../site/demo/frames.js), which
  the Resilience Lab uses too.

**One lineage, three indexes.** The clinic's ontology is the root of the curated lineage, the case
reports are its first commit (`rdf_commit` replaces the content with a document and records only
the difference), and `ontology_integrate` with `repair: false` commits the registry and every
candidate on top. The reasoner (OWL 2 RL, dynamic policy), the SHACL validator (dynamic policy)
and a standing Cypher query that lists the correspondences with their annotations are built once,
on the root. Every later version is a child of an earlier one, so `index_at` moves all three from
the parent: an incremental update, or a rebuild whose reason is recorded when the update would
take longer than a new index. In the bundled scenario that happens once: the integration of the
whole registry reaches so much of the data that the searches of the validator and of the alignment's
query exceed their work budgets. The reasoner follows it, and all three follow the case reports and
every later commit: the repair, curation, merges, resolutions, undo, RDF imports and SPARQL updates. The standing
query's change feed (`standing_changes`) gives each commit's added and removed correspondences. It compares
rows, so a correspondence whose edge has another confidence, matcher, provenance or number of statements
than before is among both.
A version enters the history, and becomes the head of its branch, when all three have followed it;
if one of them fails, the version is released with everything made for it, and nothing has changed.

**Correspondences.** A correspondence is an axiom, `owl:equivalentClass` or `owl:equivalentProperty`. A
pair of IRIs can have both, and then it is two correspondences: each has a row, a place in the score and
a button of its own. The table has the aligner's candidates, what the version holds and the rest of the
reference. What the aligner *missed* follows from the reference and its last run alone, so these pairs are
as many as its score says, whether the version holds them or not.

What the annotations of an axiom say can be any RDF term, any number of times: a matcher `"manual"@en`, an
IRI for its provenance, two curators. The edge of the axiom holds one annotation made of literals, which the
standing query returns. Everything else is triples of a reifier, and the studio reads them beside it, so a
value is shown wherever the version keeps it. The score compares the entities and the kind, and no
annotation. The repair weighs an axiom by the highest number from 0 to 1 among its confidences, takes one
without such a number for certain, and says how many these are. What a literal is worth is a question to the
engine, in SPARQL, which knows the texts and the values of every datatype and compares decimals exactly:
`0.75` and `"7.5E-1"^^xsd:float` are numbers, and `"0.01"^^xsd:integer` is none.

**What a row leaves out.** The columns show the confidence that counts (all of them if none does), every
matcher and every provenance. A comment, a second reviewer or a lower confidence has no column, and a
rejection takes them away as well. So a row says how many statements about its axiom it does not show, such
as *5 more statements*. Opened, it lists everything that the version says about the axiom, each annotation by
itself: what goes with it, and what others say, which stays. Where the version does not hold the axiom, the
columns are those of the aligner, and the number counts all that is said about it nevertheless. The repair
says the same of each correspondence that it would remove. The number costs the table nothing: the standing
query counts what an edge says, and what is in triples is read for the table anyway. What is said is asked
for when somebody opens a row.

**Decisions.** Accepting, rejecting, applying a repair and the steps of the scenario are SPARQL updates, so
the version that they make is what a reader would make of its text: a term comes with its first triple and
goes with its last one, and an edge holds an annotation only if it can and there is no other. Rejecting a
correspondence removes the axiom with its own annotations, wherever the version keeps them: those of blank
nodes that are about this triple alone. What a reifier says that has a name, is about other triples too, or
is mentioned elsewhere, stays, for that does not depend on whether the triple holds. Accepting puts the
curator's word in the place of the former confidence, matcher and provenance. If one of the axiom's own
annotations had them, the word stands there, and what else that annotation says stays beside it. If none had
them, or several, the word is an annotation of its own.

**Repair on the current version.** `ontology_repair` takes two ontologies and an alignment. The
studio passes the viewed version without its correspondences (a scratch commit that removes their
axioms, never recorded and released at once), an empty ontology, and the correspondences the
standing query lists, so that the repair sees the curators' fixes. Classes that the ontologies
make unsatisfiable without any correspondence are `preexisting`, and no removal changes them.

**Merges and undo.** `merge` is the engine's three-way merge, which is told that
[nodes are implied by their edges](rdf.md#merging-versions); a conflict leaves both branches
unchanged and returns the conflicts. A side of a conflict is a triple with its own annotations (as for a
decision, wherever a version keeps them), or its absence. What others say about the triple merges by itself,
whichever side is kept. The page shows both for the base and for each side, one below the other, also where
the triple is absent: somebody can have withdrawn it and said why.

To resolve the conflicts, the side that gives way commits what the other side has, and the merge runs
again. All of these versions are made before the first of them becomes the head of a branch. If one cannot
be made, nothing has changed, and the same conflicts can be resolved later. They are conflicts between the
two versions that were merged. When a branch moves on before they are resolved, the new version can say
more about the same triple, which such a commit would remove although nobody has seen it. So `resolve`
takes the conflicts with their versions and refuses them once a head is another one, and the page asks to
merge again: that shows what the new version says, and a choice stays with a conflict that is the same.
Every conflict is about a triple, so there are always two sides to choose from. That one side has given up
a term which the other one uses is none.

A merge without a conflict can still make classes unsatisfiable. The page compares the reasoner of the
merge with those of the two versions that were merged. Of a class that neither of them had wrong, it can
say that axioms from both meet in it: more triples only ever entail more, and every triple of the merge
comes from one of the two versions, so each derivation needs some that the one lacks and some that the
other lacks. A class that one of them had wrong was so before, the page says where, and no undoing of the
merge would help. Which case it is depends on the order in which somebody works: before the repair, both
sides have unsatisfiable classes of their own. The curators' steps go through in any such order, too. A
step does what is left to do on its branch, which can have started after the other curator's fix was
merged.

Undo is `revert`, which undoes a commit of the branch's history or one that came in through a merge (a
merge commit records the version it merged): a new commit that applies the inverse of the commit's own
change with the three-way rule. The Undo box offers exactly those commits, found by following the
recorded parents and merged versions from the branch's head, and suggests the last one. An undo is a commit
like the others, and undoing it brings the change back. So are the case reports and the integration of the
registry. Only the clinic's ontology cannot be undone, because nothing was there before it.

Merges and undos pass `implied_nodes`, so a term comes and goes with its triples. Two patients were born
in the same year, for example, and two curators each remove one of the statements. Neither has removed the
last one, but the merge has no statement left with that year, and the year goes with them. For the engine
a node is otherwise there until somebody removes it, and neither that version nor a later one could be
exported. Undoing such a merge brings back its triples and their terms.

**Pluggable queries.** The Query view lists its languages in `QUERY_BACKENDS`: each has examples
and a `run(cg, snapshot, text, params)` that returns `{columns, rows}`. Cypher uses `query` with
`typed`, which tells floats from integers; Datalog builds a `datalog` index and keeps it for `explain`
while its answer is on display; SPARQL is enabled when the engine has the `sparql_query` operation, reads
its JSON results back into node IDs, and commits `sparql_update` requests on the selected branch (the
update examples repair the malformed case IDs and the uncoded sexes, and the validator re-checks only the
cases they touch). A new language is one more entry. The parameters of a query or an update are a JSON object that is
read as exactly as the literals in its text: integers keep every digit, also beyond JavaScript's 2^53,
`1.0` is a float, and a repeated name is an error. In SPARQL a parameter is an RDF term. `1` becomes
an `xsd:integer`, `true` an `xsd:boolean` and `1.0` an `xsd:double`, as in Python (in the text of a SPARQL
query `1.0` is an `xsd:decimal`, and `1.0E0` a double). A string is a node ID, so `"urn:x"` is a resource and
`"\"text\""` a literal. `null`, lists and objects are refused.

The examples about the alignment are about axioms from the clinic to the registry. In Cypher, an annotation is
in one of two places, the edge of its triple or triples of a reifier. The first example is the standing query
that follows the versions; it reads the edges, and its title and text say so. *Correspondences a curator
wrote* reads both places. SPARQL sees them alike, and its example counts an axiom once for everybody who is
named for it, in however many annotations.

The table of an answer shows resources by their labels and literals as RDF tells them apart: the text
in quotes with its language and direction (`"Leber"@de`) or its datatype (`"2.50"^^xsd:decimal`), as in
the reports, derivations and differences of the other views. Numbers keep all their digits, and a float
its decimal point: `1.0` is not the integer `1`, also in a list or a map. Every string of a SPARQL answer
is an RDF term, and a variable that a solution leaves unbound is empty, whatever its name; a string of
Cypher or Datalog is read as a literal only if the version has that node, because `'"quoted" text'` is a
text like any other, also with an escape that N-Triples does not have. *Exact values* shows the same rows
in full: canonical N-Triples terms (`UNDEF` for an unbound variable) for SPARQL, JSON for the others.

**Names.** The page calls a resource by its `skos:prefLabel`, its `rdfs:label` or the ID of a case, in
English if there are several, and by its compact IRI if there is none. A name belongs to a version, like
everything that a commit can change. So an answer has the names of the version that it was asked on, a
derivation or a repair those of its version, and a difference those of the old version for what is gone and
of the new one for the rest; only the class trees of the *Sources* view stay with the documents. Few
commits touch a name. A version takes the map of the last version before it that has one, therefore, and
reads again only the resources whose labels differ between the two.

**Watch on a branch** starts one more standing query at its head, in [Cypher](standing-queries.md)
or [SPARQL](sparql.md#standing-queries) (`SELECT` or `ASK`). Each later commit there moves the
index with the dynamic policy. The feed shows the rows added and removed, the mode and the
engine's reason for a rebuild. `ASK` gains the row `true` when it becomes true and loses it
when it becomes false. Changing the editor does not change the watch. *Stop watching* is beside the
feed, whatever language the editor has. A new watch takes the place of the one before, unless its query
fails: then the old one goes on. A watch
can fail on new data, for example by a division by zero. A reader does not hold up the writers:
the commit stands and is shown, the watch ends at the last version it could follow, and the page
says where and why. Nothing else ends it: how its rows are shown is not a matter of the watch.

**Over time** asks the same kinds of queries with the text and parameters in the editor, along
the line of parents up to the viewed version. A merge brings in rows at the merge itself.
Each occurrence has [its own span](standing-queries.md#what-a-query-has-returned-query_history).
The first button opens the first version with it, the second the first version without it.
If it is still present the table says so. Run the query there to compare. The table shows exact
values, up to 500 spans per page.

**Import RDF** in *Export* adds the pasted document to the head of the selected branch in one
commit, not to an older version on display. It keeps the existing triples and gives the document
fresh blank nodes. The [engine's format limits](rdf.md) apply: for example RDF/XML does not
write named graphs, and the browser does not fetch remote JSON-LD contexts. JSON-LD 1.1 cannot
write RDF 1.2 triple terms (including the alignment's annotations) or directional language tags.
Try exporting the original clinic version without entailments as JSON-LD. Use TriG for annotations.
A JSON-LD or RDF/XML document can say things that RDF cannot express, such as a JSON-LD property
without an IRI. The import leaves them out, and the page says how many there were and lists the first
100 with [the reason](rdf.md#dropped-statements), line and column, for as long as that version is on display.

**The figures of an export.** An annotation is a statement about a triple: RDF 1.2 makes it through a
reifier, a resource that `rdf:reifies` the triple in the same graph. A version keeps most annotations as
attributes of the triple's edge, and as triples those that an edge cannot hold (a second value, a reifier
with a name). So there are two numbers of triples, and each has its name. The *triples kept* by a version
are its edges: the history, the reasoner and the differences between versions count a triple once,
whatever its edge says about it. The *triples written* are those of the text, a line of N-Triples for
each, and `SELECT (COUNT(*) AS ?n) { ?s ?p ?o }` finds as many in a version without named graphs, because
SPARQL sees all annotations as reifiers. The other figures are counted with SPARQL as well: the
statements with `attr:provenance`, and the triples that `attr:inferred true` is said of, each once. Both
need a reifier of a triple. `rdf:reifies` can lead to an IRI or a literal, and any resource can have the
two properties; those are ordinary triples and change neither figure. The file that *Download* saves has
the media type of its format, `text/turtle`, `application/trig`, `application/n-triples`,
`application/n-quads`, `application/rdf+xml` or `application/ld+json`.

**Reading an export back** gives the same triples and annotations in every format. A content digest also tells
where a version keeps them, in edges or in triples and under which labels, as [the mapping](rdf.md#the-mapping)
has it. What documents, updates, the decisions above, merges and undos make is kept as a reader keeps it, so
the digest is that of the version. There are two exceptions. Blank nodes about which exactly the same is said
are numbered, and a merge that keeps only the second of two leaves it its number, where a reader has one node
without a number. And a text with entailments says more than the version: what is inferred about a blank node,
for example, is a part of its description, from which a reader derives its label.

**Handles.** JavaScript does not collect what the engine holds. Versions and their three indexes
live as long as the page. Everything else is released when it is done with, after an error too: the
index of a Datalog answer that makes way for another one, a watched query, the scratch version of a
repair, the closure that an export writes.

**Stop computation** ends the worker. The page ignores any late reply and gives a fresh worker
the original sources and the actions it has confirmed, including imports and watches. It runs
the pipeline (load, align, integrate) and replays those actions in order. Earlier commits in a
sequence of curator steps stand. A query answer on display is cleared. Restoring a long history
can take time. If the worker fails to start, use *Retry restoring history* without reloading:
nothing is sent to a server or saved across a reload.

## Measurements

Median times on the bundled data, measured with `node scripts/bench_ontology_studio.mjs` (7
repetitions after a warm-up, a fresh module instance each, Node.js 26.15.1) and in the page itself
(`window.studio.timings`, three runs of the headless check in Chrome 159), on Windows 11 x86-64
(i7-12700K), 2026-12-27; [performance](performance.md#ontology-studio-05) has the full table and the method.

| Step | Node.js | Chrome |
|---|---:|---:|
| load: parse both ontologies, the shapes and the case reports | 17 ms | 43 ms |
| align | 31 ms | 47 ms |
| integrate (without repair) | 167 ms | 191 ms |
| reason over the integrated version (`index_at`) | 116 ms | 124 ms |
| the page, from navigation to ready (fetches included) | — | 1,124 ms |
| a curation commit: reasoner / validator / alignment query update | 0.41 / 0.04 / 0.10 ms | — |

A fresh reasoner on the integrated version takes 132 ms, against 0.41 ms for the incremental update of a
curation commit; a fresh validation takes 6.0 ms, against 0.04 ms for the update. Moving the reasoner onto
the integration itself, 1,881 changed facts, takes 0.88 of the time of a fresh build.

## Accessibility

The views are an ARIA tab list: the arrow keys, Home and End move between them, and each panel is
a labelled tab panel. Every control is a native button, link, select or input with a label;
explanations open with buttons that report their state (`aria-expanded`); the class trees, and what a row
leaves out, are `details` elements; the button that accepts or rejects a correspondence is described by the
number of statements that its row leaves out; tables have headers. Status messages go to a polite live
region and errors to an alert. The page keeps the site's colours in light and dark mode, and focus is
visible on every control. An action draws its view anew, and the focus stays with the control that was
used, or goes to what takes its place: the next row of a list, the next step of a curator, or else the heading of
the view. Every control has an ID for that. What somebody has entered or chosen stays as well, also when
they come back from another view: a query and its parameters until another example or language is chosen,
even if one of them is empty, and the lists that an action reads later, such as the branches of a merge
or the commit to undo. The fields above a long list only fill the list, so the caret and an unfinished
input method stay too. On a phone every view fits the screen: the pickers are no wider than their line,
explanations wrap, and a wide table scrolls sideways in a frame of its own instead of taking the page
along. Such a frame is a stop for Tab, named after its table, where the arrow keys scroll it, unless the
table has controls that Tab reaches anyway. The headless check walks the tabs with the keyboard, uses the
controls of every view and looks where the focus is, looks for anything wider than a screen of 320, 360
and 390 pixels, and audits every view for unnamed buttons, unlabelled fields, duplicate IDs and unnamed
images.

## Tests

| Test | What it checks |
|---|---|
| `tests/scripts/test_ontology_studio_data.py` | the generator: the same seed gives the same bytes; the committed bundle is its output; SplitMix64's reference values; the manifest's hashes, reference pairs, errata, injected case errors and scenario against the generated documents (quick profile) |
| `tests/python/test_ontology_studio.py` | the bundle read by the installed package: the errata make exactly their classes unsatisfiable, the exact repair removes exactly their correspondences, the validator finds exactly the injected errors once the alignment connects the registry, the curators' scenario (one conflict, one semantic conflict, coherent after the undo, incremental equal to fresh), SPARQL equal to SHACL; seeds 1–3 keep the story (dist profile) |
| `tests/wasm/ontology_studio.mjs` | the application logic under Node.js with the real module: the pipeline, the candidates' scores as a set comparison, derivations, validation before and after the integration, what the aligner missed at several thresholds, repair, accepting and rejecting, a class and a property axiom on one pair, annotations of any kind and number, whether an edge holds them or triples do, confidences by the rules of their datatypes, what a curator's word replaces, what goes with an axiom, and how many statements a row leaves out and what it lists (a model on the lines of the text, for 15 states of the annotations), for which the table asks the engine nothing more, thousands of annotations rejected in about the time of writing them, terms that go with their last triple and come with the first one, also in merges and undos (random histories against sets of triples), merges, resolutions (every pair of different states of a triple on two branches, in the default graph and a named one, and one with every engine call failing in turn), what a merge made unsatisfiable and what was so before, against fresh reasoners on its two versions, conflicts, repairs and decisions that are refused with nothing written once a branch has moved on or anything has been said about a correspondence since, the semantic conflict, undo of a merged commit with `revert` (equal to its inverse change applied by hand; a commit the branch does not contain is neither offered nor accepted) and of an undo, with every index equal to a fresh one, SHACL, Datalog and SPARQL agreeing, also on diagnoses that are a root or a chapter themselves, the examples about curators against the text, SPARQL variables of any name, bound or not, SPARQL updates, query parameters as exact as literals, answers that keep the type of a number, literals with one text that stay apart, texts that only begin like literals, in answers and in a watched query, the escapes of a literal as the engine writes them, a watched query and its end by an error, names that belong to a version, against its content, a failure of every engine call after a commit and in the middle of answers, comparisons and exports (nothing may stay behind), lossless exports and what a merge does to their digest, and their figures against the lines of the text and the documents read back, with reifiers of triples, IRIs and literals in every graph (run by `tests/wasm/smoke.mjs` and so by the CI job `wasm`) |
| `tests/site/test_build_site.py` | the site build ships the page, its data and the engine it loads, with no external resource, and refuses a stale bundle |
| `tests/site/ontology_studio_browser.mjs` | the built site in a headless Chromium-family browser: the pipeline, keyboard navigation of the tabs, the repair, the curators' scenario with its conflicts, also after a branch has moved on or without the repair, and what a version says about a triple that it lacks, correspondences with annotations of any kind, two of them on one pair, what a row leaves out, opened with the keyboard before the rejection, on the width of a phone and in the repair, the pairs that the aligner missed, SPARQL, the names of a resource before and after a commit renames it, the export with its figures and the type of its files, the history with a difference that is cut and then shown as a whole, and an undo that is undone, through the page's own controls, what the page shows when an action fails or a part of it cannot be drawn, the focus after every control, and what was entered or chosen before, and every view on the width of a phone; no request leaves the local server, none fails, no script error; accessible names (before every deployment, or by hand with a browser installed) |

## Run it

```bash
cargo build --locked --profile wasm --target wasm32-unknown-unknown -p chronograph-wasm
node tests/wasm/smoke.mjs                         # the module, the Playground and the studio's logic
python scripts/ontology_studio_data.py --check    # the bundled data is the generator's output
python scripts/demo_data.py build/site/demo/data.json                 # with the installed library
python scripts/resilience_data.py build/site/demo/resilience/data.json
python scripts/build_site.py --out build/site     # needs markdown (requirements-dev.txt)
python -m http.server --bind 127.0.0.1 --directory build/site 8000
node tests/site/ontology_studio_browser.mjs build/site   # the headless check, with a local Chrome or Edge
node scripts/bench_ontology_studio.mjs            # the timings above
```

Then open <http://127.0.0.1:8000/demo/ontology/>. Browsers do not load WebAssembly modules from
`file:` URLs, so the page needs an HTTP server, but no network: every file it loads is part of the
built site. `python scripts/ontology_studio_data.py --seed 3 --out build/studio-3` generates the
data with another seed (the page reads the `data/` directory next to it).

## The core loop in miniature

The same steps with the Python API on two small ontologies: an alignment, an integration that the
reasoner finds incoherent, the repair, and a validation that needs the alignment.

```python
import chronograph as cg
from chronograph import ontology, rdf, shacl, sparql

CLINIC_NS, REGISTRY_NS = "http://clinic.example/onto#", "http://registry.example/rd/"
HEAD = """PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
PREFIX clinic: <http://clinic.example/onto#>
PREFIX rd: <http://registry.example/rd/>
PREFIX case: <http://cases.example/ns#>
"""
CLINIC_TTL = HEAD + """
clinic:Disease a owl:Class ; rdfs:label "Disease" .
clinic:Infection a owl:Class ; rdfs:label "Infectious disease" ; rdfs:subClassOf clinic:Disease .
clinic:Viral a owl:Class ; rdfs:label "Viral infection" ; rdfs:subClassOf clinic:Infection .
clinic:Bacterial a owl:Class ; rdfs:label "Bacterial infection" ; rdfs:subClassOf clinic:Infection ;
    owl:disjointWith clinic:Viral .
clinic:Tuberculosis a owl:Class ; rdfs:label "Tuberculosis" ; skos:altLabel "TB" ;
    rdfs:subClassOf clinic:Bacterial .
clinic:Influenza a owl:Class ; rdfs:label "Influenza" ; rdfs:subClassOf clinic:Viral .
"""
REGISTRY_TTL = HEAD + """
rd:R1 a owl:Class ; skos:prefLabel "Disorder" ; skos:altLabel "Disease" .
rd:R2 a owl:Class ; skos:prefLabel "Infectious disease" ; rdfs:subClassOf rd:R1 .
rd:R3 a owl:Class ; skos:prefLabel "Viral infection" ; rdfs:subClassOf rd:R2 .
rd:R4 a owl:Class ; skos:prefLabel "Bacterial infection" ; rdfs:subClassOf rd:R2 .
rd:R5 a owl:Class ; skos:prefLabel "TB" ; skos:altLabel "Tuberculosis" ; rdfs:subClassOf rd:R3 .
rd:R6 a owl:Class ; skos:prefLabel "Influenza" ; rdfs:subClassOf rd:R3 .
"""
CASES_TTL = HEAD + """
<http://cases.example/case/1> a case:Case ; case:diagnosis clinic:Influenza .
<http://cases.example/case/2> a case:Case ; case:diagnosis rd:R5 .
"""
SHAPES_TTL = """PREFIX sh: <http://www.w3.org/ns/shacl#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX case: <http://cases.example/ns#>
[] a sh:NodeShape ; sh:targetClass case:Case ;
   sh:property [ sh:path case:diagnosis ; sh:minCount 1 ;
     sh:node [ sh:property [ sh:hasValue <http://clinic.example/onto#Disease> ;
       sh:path [ sh:zeroOrMorePath [ sh:alternativePath (
         rdfs:subClassOf owl:equivalentClass [ sh:inversePath owl:equivalentClass ] ) ] ] ] ] ] .
"""

clinic = rdf.parse(CLINIC_TTL, "turtle", message="clinic")
registry = rdf.parse(REGISTRY_TTL, "turtle", message="registry")
found = ontology.align(clinic, registry)
by_source = {c.source.removeprefix(CLINIC_NS): c for c in found}
assert by_source["Tuberculosis"].target == REGISTRY_NS + "R5"  # "Tuberculosis" is a registry synonym
assert by_source["Disease"].matcher == "synonym" and len(found) == 6

# The case reports are a commit on the clinic; the registry and the candidates are the next one.
workspace = clinic.branch()
rdf.load_into(workspace, CLINIC_TTL + CASES_TTL, "turtle")
with_cases = workspace.commit("case reports")
integration = ontology.integrate(with_cases, registry, found, repair=False, provenance="aligner")
reasoner = ontology.reasoner(with_cases, policy="dynamic").at(integration.snapshot)
assert reasoner.unsatisfiable_classes() == [CLINIC_NS + "Tuberculosis", REGISTRY_NS + "R5"]

# The repair removes the least confident correspondence of the conflict.
fix = ontology.repair(clinic, registry, found)
assert [r.correspondence.target for r in fix.removed] == [REGISTRY_NS + "R5"]

# The registry's code conforms once the alignment connects it to the clinic's Disease.
case_shapes = shacl.Shapes(SHAPES_TTL)
validator = shacl.validator(with_cases, case_shapes, policy="dynamic")
assert [r.focus_node for r in validator.results] == ["http://cases.example/case/2"]
assert validator.at(integration.snapshot).conforms
```

A curator fixes the registry on a branch and accepts the correspondence again, with her name on
it. The reasoner and the validator follow the commit incrementally, SPARQL reads the annotations
as reifier triples, and the export keeps them:

```python
EQUIVALENT = rdf.OWL + "equivalentClass"
alice = integration.snapshot.branch()
alice.remove_parallel_edge(REGISTRY_NS + "R5", REGISTRY_NS + "R3", rdf.RDFS + "subClassOf")
alice.add_parallel_edge(REGISTRY_NS + "R5", REGISTRY_NS + "R4", key=rdf.RDFS + "subClassOf")
alice.set_parallel_edge(
    CLINIC_NS + "Tuberculosis",
    REGISTRY_NS + "R5",
    EQUIVALENT,
    attrs={"confidence": 1.0, "matcher": "curator", "provenance": "alice"},
)
curated = alice.commit("TB is a bacterial infection")
after_fix = reasoner.at(curated)
assert (after_fix.mode, after_fix.unsatisfiable_classes()) == ("incremental", [])
assert validator.at(integration.snapshot).at(curated).mode == "incremental"

by_curator = sparql.query(curated, """
    PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
    PREFIX attr: <https://yoichiozaki.github.io/chronograph/attr#>
    SELECT ?who (COUNT(*) AS ?n) { ?r rdf:reifies ?t ; attr:provenance ?who } GROUP BY ?who ORDER BY ?who""")
assert [(rdf.value(who), rdf.value(n)) for who, n in by_curator.rows] == [("alice", 1), ("aligner", 5)]
exported = rdf.serialize(curated, "turtle", prefixes={"clinic": CLINIC_NS, "rd": REGISTRY_NS})
assert 'attr:provenance "alice"' in exported
assert rdf.parse(exported, "turtle").content_digest() == curated.content_digest()
```

## Limitations

- **Synthetic, small data.** The bundle has a few hundred classes and cases so that the page opens
  in about a second; the engine's
  [ontology measurements](performance.md#ontology-reasoning-alignment-and-repair-05) cover larger
  inputs. The generator's inventory is fixed: seeds vary labels, structure, codes and cases, not
  the concepts or the errors.
- **The repair reads correspondences as equivalences** from a clinic entity to a registry entity,
  as the aligner writes them; a correspondence written the other way round, or as a subsumption,
  is an ordinary axiom to it.
- **Conflict resolution** chooses a side for a triple as a whole, with its own annotations: what both sides
  have said cannot be combined in the page.
- **Session only.** Versions live in the tab: reloading the page starts again from the bundle.
  The engine's [repositories](semantics.md#repositories) are not available in WebAssembly.
