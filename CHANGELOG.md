# Changelog

All notable changes. The project follows [Semantic Versioning](https://semver.org/) as described
in [docs/stability.md](docs/stability.md).

## 0.5.0 — 2026-12-31

**The first version on [PyPI](https://pypi.org/project/chronograph-vg/) and [crates.io](https://crates.io/crates/chronograph-core):**
`pip install chronograph-vg`, `cargo add chronograph-core`. The wheels are for CPython 3.11 to 3.15 and its free-threaded
builds 3.14t and 3.15t, on Linux (glibc 2.28 or musl 1.2), macOS 11 and Windows, each on x86-64 and ARM64.

Chronograph keeps versions of a graph, and what you have computed from them. A branch is made at once, versions can be compared and
merged, and shortest paths, flows, rules, ontology reasoning, SHACL reports and standing queries in Cypher and SPARQL
follow from one version to the next instead of starting again. With it come more than 300 algorithms, exact linear and integer programs,
repositories that machines share, a backend for NetworkX and a build for browsers. The [guide](docs/python-api.md) and the
[demos](https://yoichiozaki.github.io/chronograph/demo/constellation/) show it at work, and [a comparison](docs/alternatives.md) says when
another tool is the better choice.

It is alpha software: a minor version can still change the API ([stability](docs/stability.md)). The versions below were
never published, so what follows compares 0.5 with earlier states of the repository. It is about versioned knowledge graphs, live
queries and exact optimization ([roadmap](https://github.com/yoichiozaki/chronograph/issues/258)).

### Breaking

What a program for 0.4 may have to change. Every name of its Python API is still there, with the same arguments and
defaults, but for the two of the first point; the stubs of both versions were compared.

- **One name for one thing** (#995). The stats of strong components have `relabeled_components`, spelled like the other keys, and `limit` of
  `all_topological_sorts` is a keyword, as limits are everywhere. In WebAssembly, `as_of` takes a `timestamp`, `explain` is
  `index_explain`, since `query_explain` explains queries, summaries have `row_count` and the like where `rows` is a list elsewhere, and
  `merge` has an empty message by default. (What is new in 0.5 was made to agree as well: `max_work` where RDF had `work_limit`, `snapshot` where
  `shacl.validator` had `data`, `output` where `sparql_query` in WebAssembly had `graph`; `rebase` takes `times` there, too.)
- **Programs that share a repository are updated together.** 0.4 cannot read a merge that 0.5 has stored, whose commit ID covers both
  histories and is another one than before, and it cannot open a repository with a [pack](docs/semantics.md#packs-for-long-histories).
  `publish` raises `LineageError` for a snapshot that shares no commit with the ref, also if the ref is where `base` says;
  `update_ref` replaces a history on purpose.
- **Merging a branch again** starts from what was merged before. What one side has undone since then does not come back, and
  a change that only one side has made since is no conflict any more.
- **Arguments that got through by mistake** are errors. In Python: a mapping, a set or a text where an order counts, an edge written as
  `"ab"`, two keys that mean the same, `message`, `weight` or `attributes` of another type, and an object that is no snapshot, graph
  or document. In queries: text that is nested more than 128 levels deep, and a number, a text, a list or a map that is
  written as an operand of `AND`, `OR`, `XOR` or `NOT`, before anything runs.
- **Other exceptions for the same mistake:** `LimitExceededError` and not `InvalidValueError` for `balanced_tree`, `binomial_tree` and
  `hypercube_graph` that a version cannot hold, and for results that the memory cannot hold, which ended the process;
  `LineageError` with another text for a `revert` of what is not in the history. `TimeOrderError`, `NotFoundError` and other new ones
  are subclasses of what was raised before.
- **Other results:** `powerlaw_cluster_graph` and `random_regular_graph` give other graphs for a seed, since they were wrong.
  `minimum_node_cut`, `louvain_communities` and `hopcroft_karp_matching` can choose another one of several equally good answers.
  The value of an average or of a coefficient can differ in its last digits, where it was rounded on the way.
- **Rust:** `algorithms::non_edges` and `algorithms::simple_cycles` return a `Result`. `maximum_branching`, `maximum_spanning_arborescence` and
  `minimum_spanning_arborescence` take a `root`. `Error::Io` has the field `raw_os_error`, `CommitInfo` is `#[non_exhaustive]`, a commit
  that is earlier than its parent is `Error::TimeOrder` and no longer `Error::InvalidArgument`, and a `revert` of what is not in
  the history `Error::NotInHistory` and no longer `Error::NotDescendant`.

### Added

- **RDF 1.2 interchange** ([RDF](docs/rdf.md); [decisions 64, 80](docs/decisions.md)): parsers for
  N-Triples, N-Quads, Turtle and TriG with triple terms, reifiers, annotations and directional
  language tags (errors with line, column and byte offset); canonical N-Triples / N-Quads and
  readable Turtle / TriG writers; RDFC-1.0 canonicalization with a work limit. A document maps
  losslessly to a directed multigraph snapshot: every term a node, every triple a parallel edge
  keyed by its predicate (graph-qualified in named graphs), literal annotations as edge
  attributes, stable blank node labels from RDFC-1.0 hashes, and imports of new releases as
  minimal change sets. `append_into` adds a document to a workspace, all or nothing: the RDF merge,
  which keeps the blank nodes of independent documents apart (also Rust `Dataset::merge`).
  Rust: `chronograph_core::rdf` (`parse`, `load_into`, `append_into`, `serialize`,
  `canonicalize`, `Dataset`, `Term`, `Literal`, `Triple`, `TermRef`, `RdfView`, `Prefixes`, the
  `xsd` value space and `iri` utilities), `Error::RdfSyntax`; canonicalization past its work limit returns `Error::LimitExceeded`.
  Python: `chronograph.rdf` and `RdfSyntaxError`. WebAssembly: `rdf_parse`, `rdf_commit`,
  `rdf_append`, `rdf_serialize` and `rdf_canonicalize`. The W3C RDF and RDFC-1.0 test suites are vendored with
  their licenses (1,233 tests, all passing), rdflib is the Python tests' oracle, and
  `chronograph-bench rdf` measures throughput on 1,090,000 generated triples.
- **RDF/XML interchange** ([RDF](docs/rdf.md); [decision 119](docs/decisions.md), #722): native
  reading and writing of RDF/XML (`rdfxml`, `rdf/xml`, `rdf-xml`, `xml`, `application/rdf+xml`;
  extensions `.rdf`, `.owl`, `.xml`) in `chronograph-core`, Python and WebAssembly, without
  external crates. Includes a non-recursive XML 1.0 + Namespaces 1.0 parser (UTF-8 and UTF-16 with
  a byte order mark, internal DTD `<!ENTITY>` declarations with depth and linear expansion bounds
  against billion-laughs and quadratic-blowup inputs, Exclusive XML Canonicalization for
  `rdf:parseType="Literal"`, and `RdfSyntaxError` positions), the full RDF 1.1 XML Syntax grammar
  plus RDF 1.2 (`rdf:version`, `its:dir`, `rdf:parseType="Triple"`, `rdf:annotation` and
  `rdf:annotationNodeID`), and a deterministic readable writer (typed node elements, inline
  single-use blank nodes, `rdf:parseType="Collection"` for resource lists, upfront rejection of
  named graphs and unrepresentable predicates or characters). All 197 W3C RDF 1.1 and RDF 1.2 XML
  tests are vendored with their license and pass (1,430 W3C RDF tests in all, 930 round-tripped
  through snapshots and writers), verified against `rdflib` and `pyoxigraph` on randomized graphs
  and public ontologies.
- **JSON-LD 1.1** ([RDF](docs/rdf.md#json-ld-11); [decision 120](docs/decisions.md); #723) in Rust, Python and WebAssembly:
  datasets with offline contexts, indexed and scoped terms, lists, named graphs and canonical JSON literals are read, and
  JSON-LD is written, expanded or with a context: `rdf.serialize(..., "jsonld", context=...)` shortens names and values by it
  (#863). Contexts come from the caller by their URL; nothing is ever fetched. The W3C `toRdf`, `fromRdf` and `compact` suites
  are vendored: all 736 cases of JSON-LD 1.1 pass, and the 33 exclusions require JSON-LD 1.0.
- **SPARQL 1.1** ([SPARQL](docs/sparql.md); [decision 70](docs/decisions.md)): queries over
  snapshots that hold RDF and updates of workspaces, read directly from the RDF mapping.
  `SELECT`, `ASK`, `CONSTRUCT` and `DESCRIBE`; `OPTIONAL`, `UNION`, `MINUS`, `FILTER`, `BIND`,
  `VALUES`, subqueries and `EXISTS`; property paths with every operator; `GROUP BY`, `HAVING`
  and every aggregate; `ORDER BY`, `DISTINCT`, `REDUCED`, `LIMIT` and `OFFSET`; `FROM`,
  `FROM NAMED` and `GRAPH`; the built-in functions with exact numerics, and `REGEX` and
  `REPLACE` on the XPath regular expressions of `chronograph_core::regex`. Without `ORDER BY`
  the order of solutions depends only on the query and the content; `NOW()`, `RAND()` and the
  UUID functions come from options. Annotations are queried as their reifier triples. SPARQL
  Update (`INSERT DATA`, `DELETE DATA`, `DELETE WHERE`, `DELETE` / `INSERT ... WHERE` with
  `WITH` and `USING`, `CLEAR`, `DROP`, `CREATE`, `ADD`, `MOVE` and `COPY`) applies a request to
  a `Graph` atomically and keeps the RDF mapping (stable blank node labels, folded
  annotations). Results are typed rows of node IDs, the SPARQL 1.1 Query Results JSON Format,
  triples or a snapshot. Rust: `chronograph_core::sparql` (`query`, `update`, `Query`,
  `Update`, `QueryOptions`, `UpdateOptions`, `QueryResult`, `Solutions`, `UpdateStats`).
  Python: `chronograph.sparql` (`query`, `update`, `to_json`, `Solutions`, `Triples`,
  `UpdateResult`). WebAssembly: `sparql_query` and `sparql_update`. The W3C tests of SPARQL 1.0 and the
  query and update tests of SPARQL 1.1 are vendored with their licenses (all 484 and all 524 pass, #750),
  rdflib's SPARQL engine is the oracle of generated queries and updates, and
  `chronograph-bench sparql` measures basic graph patterns, property paths and updates on
  1,090,000 generated triples.
- **Standing SPARQL queries** ([docs](docs/sparql.md#standing-queries); [decision 121](docs/decisions.md); #724):
  `sparql.standing_query` keeps a `SELECT` or `ASK` current across descendants. `result` has the same order and ties as
  `sparql.query`; `changes` and `timeline` report the rows that enter and leave it. The dynamic policy also maintains
  removals, and `stats` gives the work and the reason of any rebuild. In Rust, Python and WebAssembly (`standing_sparql`).
- **Merging versions of RDF** ([docs](docs/rdf.md#merging-versions); [decision 112](docs/decisions.md)):
  `implied_nodes=True` tells `Graph.apply_diff`, `merge`, `merge_changes`, `rebase`, `amend`, `revert`,
  `Repository.publish` and `Repository.transaction` that nodes are implied by their edges, as the terms of
  RDF are by their triples. Then what the two sides have done with triples and their annotations decides,
  each annotation comes and goes by itself wherever a version keeps it (#687), a conflict is always about
  one triple, and `rdf.serialize` can write every result. Without it, a branch
  that used a term whose last triple another branch had deleted was a conflict, and a term of which each
  branch had deleted another one of the last two triples was left without any. Always pass it for RDF.
  `Repository.transaction` starts a multigraph, which RDF needs, for a ref that does not exist yet if it
  is told to (`multigraph=True`).
  Rust: `Nodes::Implied` for `Graph::apply_diff_with`, `merge_with`, `merge_changes_with`, `rebase_with`,
  `amend_with`, `revert_with` and `Repository::publish_with`. WebAssembly: the field `implied_nodes` of
  `apply_diff`, `merge`, `merge_changes`, `rebase`, `amend` and `revert`. The Ontology Studio uses it in
  place of a workaround of its own (#611).
- **Triple terms and annotations in SPARQL** ([docs](docs/sparql.md#triple-terms-and-annotations);
  [decision 95](docs/decisions.md)): what SPARQL 1.2 adds for RDF 1.2, after its working draft of
  22 December 2026. Patterns, templates and update data can have triple terms `<<( s p o )>>`, reified
  triples `<< s p o ~ r >>` and annotations `s p o ~ r {| p o |}` with variables in every part, so a query
  can join on the subject or object of an annotated triple. New functions: `TRIPLE`, `SUBJECT`,
  `PREDICATE`, `OBJECT`, `isTRIPLE`, `LANGDIR`, `STRLANGDIR`, `hasLANG` and `hasLANGDIR`. Triple terms are
  equal if their parts are, and `ORDER BY` sorts them by their parts. Queries of SPARQL 1.1 keep their
  answers. The 271 W3C tests of SPARQL 1.2 are vendored and pass, one of them with the values of SPARQL
  1.1 (#450).
- **Incremental Datalog** ([docs/datalog.md](docs/datalog.md); [decision 65](docs/decisions.md)):
  `cg.datalog(snapshot, program, *, policy="conservative", max_facts=…, max_work=…)` evaluates
  rules with recursion, stratified negation, aggregates (`count`, `sum`, `min`, `max`),
  comparisons, exact checked integer arithmetic and string functions over the snapshot relations
  `node`, `edge`, `pedge`, `triple`, `quad`, `attr`, `eattr`, `pattr` and `label` (`quad(S, P, O, G)`
  reads the triples of every named graph with its name, for results per graph), and returns a
  `Datalog` index (`relation`, `count`, `contains`, `relations`, `explain`, `at`, `with_policy`,
  `mode`, `stats`, `version_id`, `snapshot`). `at(target)` equals a fresh evaluation: counting
  for non-recursive relations, delete-and-rederive in rank order for recursive ones, recomputed
  groups for aggregates, with persistent state shared between versions. An update rebuilds, with the
  reason, when what the version loses is expected to cost more than a fresh evaluation
  ([decision 100](docs/decisions.md), #269).
  `explain` returns a well-founded derivation down to snapshot facts. Rust
  `chronograph_core::datalog` (`Datalog`, `DatalogOptions`, `DatalogStats`, `Step`, `StepKind`,
  `Term`) and `Error::LimitExceeded`; WebAssembly `index` kind `datalog`, `index_explain` and
  `datalog` operations.
- **Ontology toolkit** ([ontologies](docs/ontology.md); [decision 68](docs/decisions.md)):
  `chronograph.ontology` reasons over RDF snapshots with RDFS and the OWL 2 RL/RDF rules
  (tables 4–9), shipped as built-in Datalog programs. Literals stand for their data values: `1`,
  `"01"^^xsd:int` and `1.0` are the same, cardinalities may have any lexical form, and literals that
  their datatype or a range excludes are inconsistencies
  ([decision 99](docs/decisions.md)).
  `reasoner(snapshot, profile, *, graph=…, policy=…)` returns a `Reasoner` over the default graph,
  a named graph or a union of graphs, with the entailed triples,
  `is_subclass`, `subsumptions`, `equivalent_classes`, `unsatisfiable_classes` (a fresh
  instance per class), `inconsistencies`, derivations that name the specifications' rules
  (`explain`, `explain_unsatisfiable`, `explain_inconsistency`), `materialize` (inferred
  triples marked `inferred: true`) and an incremental `at(target)` that equals a fresh
  reasoner. `align` matches classes and properties with lexical (labels, synonyms, token
  similarity, ISUB) and structural (similarity flooding, neighbourhood agreement) matchers and
  a deterministic one-to-one selection; `evaluate` and the seeded `generate_pair` measure it
  (F1 0.887 at label noise 0.4 on held-out seeds). `repair` removes the correspondences that
  make classes unsatisfiable, greedily (ALCOMO, LogMap) or with the smallest confidence loss
  (implicit hitting sets in exact millionths), and explains every removal. `integrate` merges
  two ontologies on a branch, with each correspondence's confidence, matcher and provenance as
  edge attributes (RDF 1.2 annotations on export), a taxonomy view and a report. Rust:
  `chronograph_core::ontology`; WebAssembly: the `reasoner` index kind and the `ontology_*`
  operations. owlrl 7.6.2, pinned in `requirements-test.txt`, is the Python tests' oracle;
  the `ontology_bench` example measures reasoning updates, alignment quality and repairs.
- **SHACL validation kept current across versions** ([SHACL](docs/shacl.md);
  [decisions 69 and 99](docs/decisions.md)): `chronograph.shacl` validates the RDF a snapshot holds
  against a SHACL shapes graph (W3C Recommendation, 2017). Of SHACL Core that is every target kind
  (subclasses and implicit class targets included), node and property shapes with every path form,
  every constraint component, severities, messages and `sh:deactivated`. Of SHACL-SPARQL it is
  constraints that are queries (`sh:sparql`) and constraint components of one's own with `SELECT` and
  `ASK` validators, on the library's SPARQL engine, with values in the messages. Shapes may refer to
  themselves where no negation is on the way back.
  `shacl.validator(data, shapes, *, policy="conservative", graph=None)` returns a `Validator`
  (`conforms`, `results`, `results_for`, `report()`, `at`, `with_policy`, `mode`, `stats`).
  `graph` selects the data graph, and that of `shacl.Shapes` the shapes graph: the default graph, a
  named graph or a union, so ontology, shapes and data can share one versioned dataset.
  `at(target)` equals a fresh validation and validates again only the (shape, focus node) pairs
  whose targets or reads the commits' changes touch, found by a backward search along the
  shapes' paths and the patterns of their queries; class-hierarchy changes that matter, data on which
  a query can fail and searches over their work budget rebuild with a reason, and results live in a
  persistent tree shared between versions. `sh:pattern`
  uses the new std-only `chronograph_core::regex`: XML Schema / XPath regular expressions (flags
  `s`, `m`, `i`, `x`, `q`, Unicode 18.0 categories and blocks, `fn:replace`) matched in linear
  time. Rust: `chronograph_core::shacl` (`Shapes`, `Validator`, `ValidationResult`,
  `ValidationReport`, `ShaclStats`, `Path`, `validate`) and `chronograph_core::regex` (`Regex`,
  `Match`); WebAssembly: the `shacl` index kind and the `shacl_validate` and `shacl_report`
  operations. The SHACL tests of the W3C test suite are vendored with their license: all 98 of SHACL
  Core pass, and 22 of the 23 of SHACL-SPARQL (the other one needs the optional `$shapesGraph`).
  pyshacl, pinned in `requirements-test.txt`, is the Python tests' oracle; the
  `shacl_updates` example measures fresh against incremental validation on 131,364 triples. The
  Unicode tables come with the Unicode License v3 notice in THIRD-PARTY-NOTICES.txt.
- **Exact linear programming with certificates** ([linear programs](docs/linear-programming.md);
  [decision 67](docs/decisions.md)): `chronograph.algorithms.linear_program(objective,
  constraints, *, bounds, maximize, float_guidance)` returns a `LinearProgramResult` of
  `Fraction`s, which is optimal (values, duals, reduced costs), infeasible (Farkas multipliers)
  or unbounded (a point and a ray). The certificate is checked in rational arithmetic before
  the result is returned. A floating-point simplex finds a basis, whose exact solution proves the
  answer or leads to another basis, so that an exact answer takes about as long as a floating-point
  one from HiGHS ([decision 96](docs/decisions.md), #269). Where that gets stuck, the exact simplex
  continues, with Bland's rule after degenerate runs. Rust: `chronograph_core::lp`
  (`LinearProgram`, `Goal`, `Relation`, `LpOptions`, `LpStatus`, `LpStats`, `LpSolution` with
  `verify`) on the new std-only `BigInt` and `Rational`.
- **Multicommodity flows**: `chronograph.algorithms.multicommodity_flow(snapshot, commodities,
  *, objective, cost)` finds the maximum total, maximum concurrent or minimum-cost flow of
  several commodities through the shared edge capacities, exactly, by column generation with
  exact pricing. It returns a `MulticommodityFlowResult` with flows per commodity and a
  certificate (edge lengths and potentials). One commodity gives exactly
  `maximum_flow_value`. The largest concurrent flow of 100 commodities on a 30 × 30 grid takes
  0.2 s. Rust: `algorithms::{multicommodity_flow, Commodity, FlowObjective,
  MulticommodityFlow, MulticommodityStats, RationalEdge}`.
- WebAssembly: the `linear_program` operation and the `multicommodity_flow` library function,
  with rationals as `"p/q"` strings ([WebAssembly](docs/wasm.md#protocol)).
- Resilience Lab: **product families** as commodities
  ([#257](https://github.com/yoichiozaki/chronograph/issues/257);
  [Resilience Lab](docs/resilience-lab.md#product-families)). Three families made by different
  plants share the lanes. For the intact network and every reference event, before and after the
  portfolio, the lab solves the exact multicommodity flow next to the single-commodity flow. The
  page's new Families tab compares the two, shows which family falls short, and lists the lanes
  that the certificates price.
- **Statements that change a workspace, and the full read pipeline of the query language**
  ([query language](docs/query.md#changing-a-workspace); [decision 66](docs/decisions.md)).
  `cg.execute(graph, text, params=None)` runs `CREATE`, `MERGE` (with `ON CREATE SET` and
  `ON MATCH SET`), `SET` (properties, `=` and `+=` maps, labels), `REMOVE`, `DELETE`,
  `DETACH DELETE` and `FOREACH` on a `Graph` workspace with the revised semantics of Green et al.
  (PVLDB 2019): `SET` is atomic and conflicting values are errors, `MERGE` works row by row in
  the deterministic row order, deleting a node that keeps relationships needs `DETACH`. A
  statement is atomic (an error leaves the workspace unchanged) and deterministic (generated
  node IDs, row order, changes). Labels are the `label` / `labels` attributes, types the `type`
  attribute, and the `weight` property sets the `u64` edge weight; a multigraph gets keyed
  parallel edges. Returns an `ExecuteResult`, a `QueryResult` with `UpdateCounters`. Rust:
  `execute`, `ExecuteResult`, `UpdateCounters`; WebAssembly: the `execute` operation (a child
  snapshot with the statement applied, its rows and counters) and `execute(...)` in the
  JavaScript wrapper.
- **Lookups by property and label in Cypher** ([query language](docs/query.md#results-and-errors);
  [decision 98](docs/decisions.md)): `query` and `execute` find the start of a pattern by its ID, a
  label, the value of a property, an `IN` list, a range or a prefix, and search a pattern from its
  other end where that is cheaper, instead of trying every node. The indexes behind this come about
  by themselves: the first lookup builds one, and it then follows writes, commits and branches as a
  persistent tree. Rows, their order and errors are unchanged. On 20,000 nodes a lookup takes 5 to
  30 µs instead of 2 to 35 ms, and merging 1,000 rows 2.5 ms instead of 1.9 s
  ([measurements](docs/performance.md#lookups-by-property-and-label)). `IN` puts a list into a set
  once instead of going through it for every row, and rows share a list from an earlier clause
  instead of each having a copy (#269, #688).
- `cg.query` (and `execute`) read with `WITH` (projection, aggregation, `WHERE`, `ORDER BY`,
  `SKIP`, `LIMIT`), `UNWIND`, `OPTIONAL MATCH`, `UNION` and `UNION ALL`, `CASE`, list
  comprehensions, slices, the quantifiers `all` / `any` / `none` / `single`, label tests
  `n:Label`, pattern predicates and `EXISTS { MATCH ... }` subqueries. `query` stays read-only:
  the writing clauses are a `QuerySyntaxError` that points to `execute`.
- Conformance evidence: a vendored subset of the openCypher TCK (Apache-2.0,
  `crates/chronograph-core/tests/data/tck`, run by `cargo test -p chronograph-core --test tck`) passes
  1,255 of its 1,355 scenarios and lists the 100 others with reasons; a scenario that expects an error
  passes only with that error, in the phase the TCK names. A reference interpreter on map models checks
  random statements.
- **Standing queries** ([standing queries](docs/standing-queries.md);
  [decision 71](docs/decisions.md)): `cg.standing_query(snapshot, text, params=None, *,
  policy="conservative")` evaluates a query once and returns a `StandingQuery` (`result`,
  `columns`, `at`, `changes`, `timeline`, `with_policy`, `maintained`, `mode`, `stats`,
  `version_id`, `snapshot`, `text`, `params`) whose `at(target)` evaluates only the matches that
  involve changed elements — delta queries seeded at every changed node and edge and every step of
  the patterns, in the style of Delta Generic Join — and whose `result` always equals `cg.query`
  on the version, row for row and in order, errors included. Every clause that reads is maintained
  (#269; [decision 98](docs/decisions.md)): `MATCH` and `OPTIONAL MATCH` with relationships of fixed
  and variable length, `WHERE`, `UNWIND`, `WITH` and `RETURN` with `DISTINCT`, aggregates (`count`
  and integer `sum` through counts, the others recomputed for the groups whose matches changed),
  `ORDER BY`, `SKIP` and `LIMIT`, `UNION` and `UNION ALL`, across node, edge, weight, attribute, label
  and degree changes, and so are pattern predicates, `EXISTS { ... }`, `COUNT { ... }` and pattern
  comprehensions, also within each other. Subqueries with `OPTIONAL MATCH`, `WITH` or `UNWIND` inside and shortest
  paths are evaluated from scratch, with the reason. `changes(other)` and
  `timeline(versions)` return `QueryChanges` change feeds (added and removed rows, a multiset
  difference) between any two versions. Results live in persistent B+ trees shared between
  versions; updates follow the conservative and dynamic policies and a work budget like the other
  indexes. Rust: `chronograph_core::query::standing` (`StandingQuery`, `StandingOptions`,
  `StandingStats`, `QueryChanges`, `standing_query`, re-exported at the crate root); WebAssembly:
  the `index` kind `standing_query` and the `standing_changes` and `standing_timeline`
  operations.
- **Ontology Studio** ([docs](docs/ontology-studio.md); [decision 72](docs/decisions.md); #267):
  a second showcase application, next to the Resilience Lab, that integrates two ontologies end
  to end in the browser on the WebAssembly build
  ([interactive page](https://yoichiozaki.github.io/chronograph/demo/ontology/)): sources,
  alignment (accepting or rejecting a candidate is a commit), reasoning with derivations, repair,
  SHACL validation kept current incrementally, two curators' branches with a three-way merge, its
  conflict view and the semantic conflict the reasoner finds after it, queries in SPARQL (also
  updates), Cypher (also watched as a standing query) and Datalog, exports in Turtle, TriG,
  N-Triples and N-Quads with provenance annotations, and the commit history with the figures of
  every version. An OWL 2 RL reasoner, a SHACL validator and a standing query of the alignment
  follow every version with `index_at`. The page (`site/demo/ontology`) has no dependencies and
  loads only the Playground's engine and its own data; `scripts/ontology_studio_data.py` generates
  that data (two disease and anatomy ontologies with a reference alignment and deliberate
  modelling errors, case reports with injected errors, SHACL shapes, the curators' scenario) from
  a seed with the standard library only, and the site build refuses data that differs from its
  output. Tests: the generator, the data with the installed package (seeds 1–3 too), the
  application logic under Node.js with the real module (in `tests/wasm/smoke.mjs`), the site
  build, and a headless browser check (`tests/site/ontology_studio_browser.mjs`, by hand);
  `scripts/bench_ontology_studio.mjs` measures the pipeline
  ([performance](docs/performance.md#ontology-studio-05)).
- **`revert` undoes commits that a merge brought in**
  ([corrections](docs/semantics.md#corrections-rebase-amend-and-revert); [decision
  73](docs/decisions.md); #268). A merge commit records the version it merged (its single parent and
  its ancestry are unchanged), and `revert(snapshot, version_id)` accepts every commit that
  `snapshot` contains: itself, an ancestor, or a commit in the history of a version merged into it
  or into one of its ancestors, recursively. It applies the inverse of the commit's own changes,
  `diff(commit, parent)`, with the three-way rule, as for an ancestor; finding the commit visits
  each contained version newer than it once. `rebase` and `amend` keep the records of merge
  commits. The Ontology Studio's undo is now plain `revert` and offers exactly the commits it
  accepts. A property test on random histories with merges checks `revert` against
  `apply_diff(diff(commit, parent))`; `chronograph-bench revert` measures the cost
  ([performance](docs/performance.md#revert-of-merged-commits-05)).
- **The Resilience Lab plays its simulation along a time axis**
  ([docs](docs/resilience-lab.md#watching-it); [decision 74](docs/decisions.md);
  [#270](https://github.com/yoichiozaki/chronograph/issues/270)). The page opens on a replay of
  the worst typhoon: goods move over the map as dots, lanes break as the event reaches them,
  regions run short, and the repairs bring the goods back. The worst event of each hazard and
  three simulated years (picked at the 50th, 90th and 99th percentile of 10,000) can be watched on
  today's network and on the one with the investment plan, with play, pause, speed, a time axis to
  drag, full keyboard control and respect for reduced motion. The Events, History and Plan views
  play too. Every state is computed when the site is built: a commit per day with the day as its
  timestamp (`as_of(day)`), overlapping damage applied with `apply_diff`, indexes that follow with
  `at()`, and the goods as a minimum-cost flow that must leave the demand undelivered that the
  flow index reports. New command-line options `--replay-years` and `--replay-per-kind`; tests of
  the model, of the playback logic under Node.js and of the page in a headless browser.
- **Constellation: a network that changes thousands of times a second, live in the browser**
  ([docs](docs/constellation.md); [decision 76](docs/decisions.md);
  [#271](https://github.com/yoichiozaki/chronograph/issues/271)). 4,408 satellites fly over 120
  cities, and every link that appears, disappears or changes its latency is a commit: some 50,000
  versions per second at 30 times real time, each with exact routes that an incremental
  shortest-path index carries along. The last five minutes stay open to rewind (about half a
  million versions, each opened in milliseconds), and a solar storm or single failures happen on
  a branch, from now or from the past. A switch computes every table from scratch instead, or
  only every 15 seconds, and shows what that costs: speed in one case, cities that are cut off
  in the other. Every table is compared with a fresh one once a second.
  `examples/constellation.py` is the same network in Python, with an identical event stream.
- **New histories for streams that never end**
  ([semantics](docs/semantics.md#endless-histories-without_history);
  [recipe](docs/recipes.md#follow-a-stream-that-never-ends)): `Snapshot.without_history()` (Rust,
  Python, WebAssembly) returns the same content as the root of a history of its own, in constant
  time. The commits before it are freed when nothing refers to them any more. Every index of the
  version moves to the new one and on from there with `at`, and `diff` works across the cut.
- **Streams of commits in WebAssembly** ([docs](docs/wasm.md#streams-of-commits)): `advance` commits
  a list of changes in one request, a version each, moves indexes through all of them and reports
  every change of the distances it is asked to watch; `paths_changes` lists the distances that
  differ between two shortest-path indexes. A commit that a route table follows takes 4.5 µs this
  way, against 17.8 µs with requests of their own
  ([performance](docs/performance.md#a-version-per-event-05)).
- **An icon** ([`site/assets/icon.svg`](site/assets/icon.svg); [decision 77](docs/decisions.md)):
  a stopwatch that is a graph. It stands in the README, on every page of the documentation site
  and the Rust API, in browser tabs and on home screens, and on the card that shared links show.
- **Documentation site**: a header of one line instead of thirty links, the pages by subject and the
  sections of the current one beside the text, a search that works offline, and an **API reference** of
  the Python package: every public name with its signature, types, defaults, description and, for the
  algorithms, method and cost. Pages fit phones; links to sections land below the header.
- **Pull requests build the site** and check its pages in a browser, as every deployment does.
- **`chronograph.typing`** ([Python API](docs/python-api.md#typing)): public names for annotations, the
  literal types of arguments and results (`Policy`, `Direction`, `Mode`, `TspMethod`, ...) and a
  `TypedDict` for the `stats` of every index and exact solver. They were in the stubs of the private
  `chronograph._native`, for type checkers only.
- **SPARQL results as XML, CSV and TSV** ([docs](docs/sparql.md#results-formats)): `to_xml`, `to_csv`
  and `to_tsv` beside `to_json` in Rust and Python, `format` of `sparql_query` in WebAssembly. All
  524 vendored W3C tests pass now, those of the CSV format included.
- **What changed between two versions of an index**
  ([semantics](docs/semantics.md#differences-between-two-versions-of-an-index); [decision
  93](docs/decisions.md)): `diff(other)`, which `Paths` had, on `Components`, `StrongComponents`,
  `Triangles`, `CoreNumbers`, `MaxFlow`, `SpanningForest`, `Dominators` and `LocalIndex` (Python and
  Rust; `components_changes` in WebAssembly). It lists the nodes, or the forest's edges, that two
  versions of an index answer differently for, siblings included, and reads only the parts that they
  do not share. The components have names for this: `representative(u)`, the smallest ID in the
  node's component (#460).
- **Change feeds of rules, shapes and ontologies**: `changes(other)`, which standing queries had, on
  `Datalog` ([docs](docs/datalog.md#what-changed-between-two-versions)), `shacl.Validator`
  ([docs](docs/shacl.md#new-and-resolved-violations)) and `ontology.Reasoner`
  ([docs](docs/ontology.md#reasoning)), in Python, Rust and WebAssembly (`datalog_changes`,
  `shacl_changes`, `ontology_changes`): the facts, the validation results, and the entailed triples,
  unsatisfiable classes and inconsistencies that appear and disappear between two versions, for the
  cost of what changed (#449).
- **SHACL validation of what an ontology entails**
  ([docs](docs/shacl.md#validating-what-an-ontology-entails)): `shacl.validator` takes an
  `ontology.Reasoner` as well as a snapshot (Rust `Validator::from_reasoner`; `reasoner` instead of
  `snapshot` in WebAssembly), so that `sh:targetClass`, `sh:class` and every path see the types and
  triples that follow from `owl:equivalentClass`, `rdfs:domain`, `owl:inverseOf` and the other
  constructs of its profile. The results equal a validation of the materialized snapshot, which is not
  made, and `at` revalidates the focus nodes that the changed entailments concern (#452).
- **Batches of parallel edges** ([semantics](docs/semantics.md#multigraphs)):
  `Graph.add_parallel_edges(edges)` (Rust `Graph::add_parallel_edges`) adds `(u, v, key, weight,
  attrs)` items to a multigraph atomically and returns their keys in input order, with the
  edges, keys and errors of adding one after the other. It writes each pair of nodes once; `k`
  calls of `add_parallel_edge` for one pair copy its parallel edges `k` times. `from_edges(...,
  multigraph=True)`, `from_networkx` of a multigraph, `CREATE` in Cypher and runs of
  `add_parallel_edge` edits in WebAssembly use it (#302, #390).
- **Data frames, Arrow tables and rdflib graphs** ([tables](docs/python-api.md#tables-and-data-frames),
  [rdflib](docs/rdf.md#rdflib-graphs); [decision 94](docs/decisions.md)): `cg.from_arrow(edges,
  nodes=None, ...)` builds a snapshot from data frames of Polars and pandas, PyArrow tables and readers
  and DuckDB relations. Booleans, integers, floats, strings, dictionary-encoded columns, lists, structs
  and maps become attributes, multigraphs take their keys from a column, and errors name the row and
  the column. `cg.to_arrow(snapshot)` returns the edges and the nodes as PyArrow tables, which give the
  same content back. No cell becomes a Python object ([measurements](docs/performance.md#tables-and-rdflib-graphs-05)).
  `rdf.from_rdflib(graph)` and `rdf.to_rdflib(snapshot, *, dataset=False)` convert rdflib's `Graph` and
  `Dataset` without a detour by text. PyArrow (18 or newer) and rdflib stay optional (#444).
- **Alignment on public data**: `scripts/alignment_eval.py` scores `ontology.align` on the anatomy and
  conference tracks of the Ontology Alignment Evaluation Initiative
  ([results](docs/performance.md#ontology-reasoning-alignment-and-repair-05)): F1 0.857 and 0.657 at the
  default options.
- **Read-only tokens and a health endpoint** ([replication over
  HTTP](docs/semantics.md#replication-over-http);
  [#446](https://github.com/yoichiozaki/chronograph/issues/446)):
  `Repository.serve(read_token=...)` (`--read-token-env` on the command line; Rust
  `RepositoryServer::start_with` with `ServerOptions`) gives replicas and other readers a token
  that cannot write, and `GET /healthz` tells load balancers, without a token, whether the server
  is ready.
- **Garbage collection of repositories** ([garbage
  collection](docs/semantics.md#garbage-collection); [decision 85](docs/decisions.md);
  [#443](https://github.com/yoichiozaki/chronograph/issues/443)): `Repository.gc` and
  `python -m chronograph gc PATH` delete the commits that no ref reaches, such as those of deleted
  refs, while other threads and processes go on reading and writing. They keep what is younger than
  a minimum age (an hour by default), report the commits and bytes freed, and have a dry run.
  `compact_ref(name, *, keep_last=0)` shortens the history of a ref to a root and its last commits,
  which get new commit IDs, so that a collection can delete the older ones. Rust: `Repository::gc`
  with `GcOptions` and `GcReport`, and `Repository::compact_ref`.
- **Long calls can be stopped** ([how](docs/python-api.md#stopping-long-calls);
  [guarantees](docs/semantics.md#cancellation); [decision 92](docs/decisions.md);
  [#411](https://github.com/yoichiozaki/chronograph/issues/411)): Ctrl+C ends a native call in the main
  thread after a fraction of a second, whatever it computes. `with cg.cancellation(timeout=...)`, or a
  `CancellationToken` that another thread cancels, stops the calls in a block with a
  `ComputationTimeoutError` (also a `TimeoutError`) or a `ComputationCancelledError`. There is no partial
  result, and nothing has changed: a statement that was stopped is undone, and a repository is whole.
  Rust: `chronograph_core::cancel` (`CancelToken`, `run`, `run_while`, `shield`, `poll`) and
  `Error::Cancelled`.
- **A comparison with other tools** ([Compared with other tools](docs/alternatives.md); [decision 114](docs/decisions.md);
  #716, #726): nineteen jobs, each with how others do it, what is hard about that, what this library does instead and what
  is gained, and when to take the other tool. `scripts/bench_alternatives.py` does most of them with NetworkX, igraph,
  rustworkx, NetworKit, SciPy, pyrsistent, Git, DoltLite, Ladybug, rdflib, Oxigraph, owlrl, reasonable, pySHACL and Fluree,
  and compares the answers; CI runs it at a small size. A new demo,
  [Side by side](https://yoichiozaki.github.io/chronograph/demo/beside/), asks "what if this road were closed?" for every road
  of a town, twice at the same time in the browser: by hand and with the library.
- **Rules for conflicts** ([semantics](docs/semantics.md#settling-conflicts); [decision 115](docs/decisions.md); #717):
  `resolve="ours"`, `resolve="theirs"` or a function that decides about each conflict, for `merge`, `merge_changes`,
  `Graph.apply_diff`, `rebase`, `amend`, `revert`, `Repository.publish` and `Repository.transaction`. A `Conflict` knows its
  `kind` and makes a decision with another value (`conflict.settle(value)`). What a function leaves open is still reported.
  `rebase`, `amend` and `publish` make a merge again with what it has decided.
  Rust: `MergeOptions` with `Resolution` for all functions `*_with`. WebAssembly: the field `resolve`.
- **Checks before a shared branch moves** ([semantics](docs/semantics.md#repositories);
  [recipe](docs/recipes.md#guard-a-shared-branch-with-a-check); [decision 116](docs/decisions.md); #718): `check=` of
  `Repository.publish` and `Repository.transaction` sees every version before it becomes the tip, also one that was put
  together from the changes of two writers, and refuses it with an exception or `False`. With a reasoner, a validator or
  another index that moves to the version, the check costs what the change costs. Rust: `Repository::publish_checked`.
- **What a query has returned, and when** ([docs](docs/standing-queries.md#what-a-query-has-returned-query_history);
  [decision 116](docs/decisions.md); #719): `cg.query_history(snapshot, text, params=None, *, since=None)` and
  `sparql.query_history` give every row that a query has had along a history, with the versions and times in which it came
  and went (`QueryHistory`, `RowSpan`). One standing query moves through the versions, so the cost follows the changes.
  Rust: `chronograph_core::query_history` and `sparql::query_history`. WebAssembly: `query_history`, `sparql_query_history`.
- **NetworkX runs on Chronograph** ([NetworkX backend](docs/networkx.md); [decision 117](docs/decisions.md);
  [#720](https://github.com/yoichiozaki/chronograph/issues/720)): the package registers itself as the backend
  `chronograph` of NetworkX 3.6 and 3.7. With `backend="chronograph"` or the setting `backend_priority` of NetworkX,
  247 functions of NetworkX (242 of 3.6) run natively in code that stays as it is, and give what NetworkX gives: the
  same types, nodes, order, values and errors. What the backend cannot do in the same way it leaves to NetworkX, and
  says why. A `Snapshot` is a graph for these functions without a conversion, so `nx.pagerank(version)`,
  `nx.dijkstra_path(version.as_of(t), "a", "b")` and all the others answer for any version; for the functions that
  the backend lacks, NetworkX converts a version once if `nx.config.fallback_to_nx` allows it.
  `Snapshot.is_directed()` and `Snapshot.is_multigraph()` are new for that. `import networkx` loads nothing of
  Chronograph but a list of names. Rust: `chronograph_core::algorithms::ordered`, searches that go through
  neighbors in the order of given lists and choose among equal results as NetworkX does. NetworkX's own tests run
  with the backend in CI (9,127 pass), and `scripts/bench_networkx.py` measures it.
- **Arrays for other libraries** ([recipe](docs/recipes.md#hand-a-version-to-scipy-igraph-rustworkx-or-networkit);
  [decision 118](docs/decisions.md); #721): `cg.to_csr(snapshot, *, weight=None, reverse=False)` returns a version as
  `CsrArrays` in compressed sparse rows, plain read-only memory that NumPy reads in place, with `to_scipy()`. Rust:
  `algorithms::arc_values` beside `compressed_adjacency`.
- **Graphs in Git** ([docs](docs/git.md); [decision 122](docs/decisions.md); #725): `python -m chronograph text`, `diff` and
  `merge` compare and merge RDF documents and snapshot files by what they say, and three lines of configuration make Git use
  them. Two branches that add something at one place are merged, a new order is no change, `--shapes` makes a violation that
  only the merge has a conflict, and the text that people have written stays as far as it says the merge.
- **Verification in 0.5**: 361 new mutation controls (413 in all), each caught by a named test, and
  a check in the quick profile that every one of them still applies to the sources; a time limit for every
  step, which ends all its processes and keeps its output;
  the W3C RDF, RDFC-1.0, SHACL and SPARQL test suites and an openCypher TCK subset vendored with
  their notices; rdflib, owlrl, pyshacl and SciPy (HiGHS) as pinned test-only oracles. CI has the results of a push
  after about 12 minutes instead of 92, with the same tests ([decision 113](docs/decisions.md)).
- **Release candidates** ([checklist](docs/release-checklist.md#release-candidate); [decision 138](docs/decisions.md); #999):
  a workflow that somebody starts by hand builds everything that a release would upload: the packed crate, one sdist, and from it
  the wheels for Linux (glibc 2.28 and musl 1.2), macOS 11 and Windows, each on x86-64 and ARM. It installs every
  wheel on other systems than the one that built it, old ones where there are any, runs the acceptance tests there, and puts all files
  with their checksums into one artifact. It publishes nothing. [Another workflow](docs/release-checklist.md#publishing) uploads what
  a candidate has checked, after the owner's approval ([decision 139](docs/decisions.md)).
- **Three hours of updates** ([measurements](docs/performance.md#mixed-updates-on-one-history); #1010): `scripts/bench_stream.py` sends the
  same six million changes to shortest paths under both policies and compares the answers with each other and with NetworkX. The slowest
  one percent of the updates takes 24 µs with `dynamic` and 3.7 ms with the default, and the memory does not grow.
- WebAssembly: `content`, `query` and `execute` take `"typed": true`, with which integral floats come
  back as floats (`Float64`), so that `1.0` and `1` can be told apart and sent back unchanged.
- WebAssembly: `query` and `execute` say in `kinds` which columns hold nodes or relationships, which are
  strings and lists like others in the rows (#686).
- The Playground edits multigraphs (#420): it lists the parallel edges of a pair with their keys,
  weights and attributes, adds, changes and removes them one by one, and counts them apart from the
  connected pairs that the algorithms see. A timetable with several services per route is a new
  sample.

### Changed

- **Building from source takes less than half the time** ([decision 113](docs/decisions.md)): the extension module is
  compiled in four parts, in 148 seconds instead of 320 on a Linux runner of GitHub and in 181 instead of 408 on
  Windows. The benchmarks of the library take 1.1% longer (geometric mean of 22 cases), maximum flows 2 to 7%. Rust
  programs that use the crate have a profile of their own, so nothing changes for them.
- Imports with attributes are faster: `set_node_attributes` and `set_edge_attributes` (Rust
  `set_node_attrs`, `set_edge_attrs`) look up an edge once for all its attributes in a batch
  ([measurements](docs/performance.md#tables-and-rdflib-graphs-05)).
- An update of a `MaxFlow` index shares every block of the cut's source side in which nothing changes
  with the previous version; it copied the whole side whenever the flow changed.
- `node_connectivity` and `minimum_node_cut` take at most `2n + δ²/4` flows for a directed graph, where `δ` is the
  least sum of a node's degrees; it was one for every pair of nodes without an edge. Of several smallest cuts,
  `minimum_node_cut` can return another one than before.
- `node_connectivity`, `edge_connectivity` and `gomory_hu_tree` of a whole graph make the network for their flows once and not
  for every pair of nodes. On graphs with 300 nodes the last two take 0.71 and 0.84 of the time. `minimum_spanning_forest` takes 0.91.
- Rust: `StandingQuery::changes` returns the new `Error::IndexMismatch` for another query, formerly
  `Error::InvalidArgument`.
- **A repository keeps both sides of a merge** ([semantics](docs/semantics.md#repositories);
  [format](docs/format.md#repositories); [decision 97](docs/decisions.md);
  [#461](https://github.com/yoichiozaki/chronograph/issues/461), #269). The commit of a merge names
  the version it merged, whose history is stored, copied and kept with it. So `revert` undoes what a
  merge brought in after a reload, in every clone and over HTTP. `log` lists the merged commits,
  with the new `CommitInfo.merged`, and `is_ancestor` finds them. A ref can move to every commit
  that holds its own through a merge: `push` accepts `merge(local, remote_tip)`, too, and `publish`
  replays nothing that the tip has merged. **The commit ID of a merge covers both histories, so it
  is another one than in 0.4**, and 0.4 cannot read such merges: update every program that shares a
  repository. All other commits keep their IDs, and merges that 0.4 stored load as the ordinary
  commits they were. Rust: `CommitInfo` is `#[non_exhaustive]`.
- **A merge starts from what was merged before** ([semantics](docs/semantics.md#changes-and-merges);
  [decision 101](docs/decisions.md); [#462](https://github.com/yoichiozaki/chronograph/issues/462)).
  Merging a branch again started from the common ancestor in the tree of parents: what `ours` had
  undone since came back, and a change that one side alone had made since was a conflict. Now the
  base is the version that both sides contain, merged versions included. Where branches have merged
  each other there are several, and every node, weight and attribute has a base of its own. Versions
  without a merge in between merge as before. New are `merge_changes(ours, theirs)`, which shows what
  a merge changes before it is made, and `merge_bases(a, b)` (Python, Rust and WebAssembly).
  `common_ancestor` and `diff_since_common_ancestor` follow the parents, as they did. `rebase` leaves
  out the commits that the new base has got through a merge, and `rebase`, `amend` and `publish`
  make merges again instead of replaying their changes. What the merged version knows of the commits
  before the merge is known to it in their copies, too (#747).
- **`Repository.publish` never replaces a history** ([semantics](docs/semantics.md#repositories), #758): if the
  snapshot shares no commit with the tip, it raises `LineageError` also when the tip is `base`, as it did after a
  lost race and as `update` does. So a snapshot of `without_history`, or one of another graph, cannot take the place of
  what was published by accident. `update_ref` does that on purpose.
- **SPARQL stops when it has its answer** (#269): solutions are computed as they are asked for, so `LIMIT`,
  `ASK` and `EXISTS` read what they need and not everything that matches ([Stopping
  early](docs/sparql.md#stopping-early); [decision 95](docs/decisions.md)). `LIMIT 10` of a chain of
  three triple patterns with 200,000 solutions took 0.03 ms instead of 1.1 s
  ([performance](docs/performance.md#sparql-05)). The order of solutions is what it was, so a `LIMIT` gives
  the same ones. `max_solutions` bounds what a step produces, so a query that stops in time does not reach
  it. A `SERVICE` without `SILENT` is an error whatever the data is; in an `EXISTS` that was never
  evaluated it went unnoticed.
- A version keeps less: the metadata of a commit that changes one weight takes 221 bytes instead of
  270 (64-bit Rust, only the newest snapshot held).
- **Snapshots are built in one pass** ([performance](docs/performance.md#rdf-interchange-05);
  [decision 100](docs/decisions.md)): `rdf.parse`, `rdf.load_into` for an empty workspace and
  `Snapshot.from_bytes` write the tries and buckets of a new version once, from sorted content, instead of
  editing an empty one, and equal attribute maps share their memory. On 1,090,000 triples `parse` takes a
  third of the time (2.4 s instead of 7.4 s), `from_bytes` a thirteenth (0.5 s instead of 6.7 s),
  and the snapshot 153 MB instead of 711 MB. `add_parallel_edges` (2.2 times as fast) and a new release
  over an old one (2.8 times) gain as well. Digests, files, change sets and sharing are the same (#269).
- The query engine is a planner and a pipeline of operators over a graph view (see the module
  documentation of `chronograph_core::query`). Read semantics are unchanged; the measured
  queries that read the graph took 0.50–1.04 times as long as before, and the fixed cost per
  query grew by about 0.5 µs ([performance](docs/performance.md#query-engine-05)).
- `revert` of a commit that the snapshot does not contain raises `LineageError` with a message
  that names the condition ("version 1:2 is neither an ancestor of version 1:3 nor merged into
  its history"; Rust `Error::NotInHistory`, formerly `Error::NotDescendant` with the versions
  the other way round).
- **Scenarios of a linear program** ([scenarios](docs/linear-programming.md#scenarios)): an
  `algorithms.LinearProgram` can be changed (`set_cost`, `set_bounds`, `set_rhs`, `add_variable`,
  `add_constraint`) and solved again from the `basis` of an earlier result, which takes a few pivots
  after a small change; `linear_program` takes a `basis` too. The answer is checked against the
  program at hand like any other, so a basis from another program costs time, not correctness. A
  `LinearProgramBasis` holds one letter per variable and constraint and can be pickled. Rust:
  `LinearProgram::{set_cost, set_bounds, set_rhs, solve_from}`, `LpSolution::basis`, `LpBasis` and
  `BasisState`. WebAssembly: `lp_create`, `lp_update` and `lp_solve` (#459).
- The Python test suite compares the exact solvers with SciPy's HiGHS, pinned in
  `requirements-test.txt` for CPython 3.13 only. `scripts/verify.py` requires SciPy where it
  requires NumPy (`CHRONOGRAPH_REQUIRE_SCIPY=1`); elsewhere those comparisons are skipped.

### Fixed

- **Appending RDF** (`rdf.append_into`, `rdf_append` in WebAssembly) costs what the document holds: a
  person with a name in 0.1 ms on a workspace of a million triples instead of 1.5 s, because the whole
  workspace was read each time. It leaves alone what RDF does not see (weights, attributes of nodes,
  isolated nodes), like SPARQL updates; such a workspace was refused.
- **IDs of ontology work**: `ontology.repair` keeps no ID of the second ontology in the lineage of
  the first, which it only reads, and an `ontology.integrate` that exceeds the limits of reasoning
  takes its IDs back, like every other failed operation (#294, #370). With a limit of one step, a
  failed integration left 56 IDs where there had been 5.
- **Arguments that had no effect**: `rdf.canonicalize` and `shacl.Shapes` refuse `format` and `base`
  with a snapshot, and `rdf.triples` refuses a `graph` that cannot name one instead of finding no
  triple in it.
- **WebAssembly**: the protocol lacked three of the histories: `node_attr_history`,
  `edge_attr_history` and `parallel_edge_history`.
- The site shows a bar in the code of a table (`a|b`) without the backslash of the Markdown source.
- **Datalog** ([docs/datalog.md](docs/datalog.md)): a `sum` is exact in whatever order the values
  are added. An intermediate total outside 128 bits used to lose the sum, on an updated index or on
  a fresh one, depending on the order in which each had met the values (#328). A negated string
  test (`!contains(S, P)`) no longer holds when an argument has no value or is not a string (#329).
  An aggregated expression may start with a parenthesis (`S = sum (W + 1) * 2 : { … }`, #435).
  Parentheses, function calls and signs nested more than 128 levels deep, and bodies of more than
  128 atoms, are syntax errors instead of overflowing the stack, and chains such as `1 + 1 + …` may
  have any length (#434). The conservative policy no longer rebuilds for changes that delete no fact
  the program reads: a `label` that the `labels` attribute still provides, or an edge without
  attributes under a program that reads `eattr` (#337). `explain` lists every step before all of its
  premises, also a premise that several steps share, for reasoners too (#336). An index drops the
  values that no fact of its version holds, so one that follows a stream no longer grows with every
  value it has seen (#359).
- **Rebuilds say how much changed**: `changed_facts` (Datalog and reasoners), `changed_nodes` and
  `changed_edges` (standing queries) and `changed_triples` (SHACL) also count when an update
  rebuilds without trying. They were 0 for the very removal that `reason` named (#355).
- **WebAssembly**: Datalog facts and bindings and the rows of standing queries and their feeds keep
  the type of integral floats (`Float64` in the wrapper, as in change sets). A fact such as `r(1.0)`
  came back as `1`, which `index_read` and `explain` then denied, and a change from `1` to `1.0`
  looked like the same row removed and added (#342).
- **Packages that stand on their own**: the crate `chronograph-core` contains everything that its tests
  read (`cargo test` failed in the packed crate for want of the openCypher scenarios), a readme and both
  license files, and its tests run from the packed archive before a release. The Python package has a
  description of its own for PyPI, with links that work there (79 links and pictures of the README were
  relative), a summary of what 0.5 does, and links to the changelog and the issues; its notices of
  third-party code list the openCypher scenarios of the source distribution.
- **Evidence of verification runs**: the fingerprint of the sources no longer leaves out every file
  below a directory when the checkout lies in a directory named `target`, `.venv` or like a cache, and
  is the same on Windows as on Linux and macOS. It covers the demos with their data, the workflows and
  every documentation page now. The check of the built wheels and source distribution compares their
  metadata and compatibility tags with what the project declares, header by header. Refreshing a
  vendored W3C test suite replaces it as a whole or not at all.
- **Benchmarks no longer report what they did not measure**: `scripts/bench_library.py` refuses an
  `--only` that names no case, and runs in which a process misses a case or a repetition. A run ends with
  the SHA-256 sums of its raw data, and the reports (`bench_report.py`, and `--report` of the others) refuse
  files that have changed since, and times, sizes and counts that are impossible or contradict each other.
  `chronograph-bench storage --edits 1` applies one edit in the `mixed` cohort, not two, and the
  command refuses settings that measure nothing (`--scenarios 0`) or something else than was asked for
  (another method, cohorts of the other kind, flags that it ignores). The benchmarks of the demos refuse
  counts and durations of zero, and replace a report only with a complete one; that of Constellation
  compares the tables that it timed, those of the versions of the past included, with an independent
  computation, where it had compared others computed in their place, and that of the Ontology Studio
  compares every triple and every validation result, where it had compared their numbers.
- **Documentation**: `SECURITY.md` described 0.4; it covers the parsers and the WebAssembly module of 0.5
  now. The FAQ says which indexes follow the versions (minimum spanning forests do) and where each can
  move, and recommends `without_history()` for a history that never ends. The error tables have
  `NotInHistory` and `StandingQuery.changes`, and the README names the Unicode data in the wheels. The
  quick profile compares the version that the documentation names as the current one with the project's.
  The verification guide lists which interpreter needs which oracle, and what may skip there.
- **Exact linear programs**: the floating-point guidance panicked where a number leaves the range of a
  float (`x * 10**310 <= 10**310`, or products of smaller numbers). It now gives up and the exact
  simplex starts on its own. On programs with many degenerate pivots it cycled up to its limit: a
  shortest path on a 25 × 25 grid took 6 to 118 s and takes 0.05 to 0.4 s. `bland_pivots` counts the
  pivots that Bland's rule selected, not the ones that led to it.
- **Random graphs**: `powerlaw_cluster_graph` gives every new node its `m` edges, to nodes drawn by
  degree (it counted nodes again that it had already joined). `random_regular_graph` finds a graph for
  every feasible degree (it failed for 38 on 40 nodes) and gives all of them the same probability
  (it preferred some). Both give other graphs for a seed than before
  ([decision 87](docs/decisions.md)).
- **Statistics**: assortativity coefficients come from exact differences, so weighted degrees above
  `2**53` and values with a large common offset stay distinct (they gave `NaN` or 0). `modularity` is
  finite for every finite resolution and weight; with a resolution other than a power of two,
  `louvain_communities` can break a tie differently for a seed. Normalized `katz_centrality` no longer
  depends on the size of `beta`, and weighted `hits` without a positive weight gives uniform scores,
  not zeros.
- **Quadratic time** where the work is linear: the first match of `is_isomorphic` (stars, paths and
  other graphs that need no backtracking: 3 ms instead of 0.5 s for a star with 8,000 leaves),
  `all_topological_sorts` with a `limit`, `power` with a small `k`, and `complete_multipartite_graph`
  and `turan_graph` with few edges.
- **Sizes**: graph products, `line_graph` and `complement` raise `LimitExceededError` for a result that
  a version or the memory cannot hold, instead of filling the memory, and `transitive_closure` and
  `bipartite_projected_graph` raise it when their result outgrows the memory, instead of ending the
  process. The generators admit `2**32 - 2` nodes, as many as a version holds, and no longer one
  more. `balanced_tree`, `binomial_tree` and `hypercube_graph` raise the same error for more, not
  `InvalidValueError`, and the last two are no longer limited to `2**20` nodes (#534).
  Functions with a dense matrix (layouts, spectra, communicability, resistances, tours and others),
  `non_edges`, and scores and distances of all pairs raise it, too, if there is no memory for that.
  They ended the process, for example `spring_layout` of 150,000 nodes (#680). `non_edges` returns a
  `Result` in Rust.
- **Layouts** return finite coordinates up to the largest finite `scale` and raise `InvalidValueError`
  for a `scale`, `center`, `rotate` or `aspect_ratio` that is not finite (they returned `NaN`).
- **Regular expressions** (`REGEX` and `REPLACE`, `sh:pattern`, `chronograph_core::regex`) are safe
  with patterns from untrusted sources. Groups or class subtractions nested thousands of levels deep
  overflowed the stack and ended the process; more than 128 levels are a syntax error now, and
  nothing in the engine recurses. Repeating an empty group (`(?:(?:){1000}){1000}`) took time for
  every repetition. `REPLACE` requested 37 GB for a pattern of 48 KB with 12,000 groups, for every
  match; it now keeps the positions of the groups that the replacement uses, 16 MiB at most, and does
  not read the rest of the text again after each match (`a.*b|a` did). `(\w{1000}){99}` took 700 MB for
  copies of one character class. Errors in a pattern with the `x` flag name the right character: the
  position did not count the white space before it.
- **RDF round trips.** Every document that Turtle and TriG serialization writes can be read again: a
  blank node whose brackets would take a triple term beyond the limit of 64 levels gets its label.
  The level that an annotation adds counts, when reading and when writing. `rdf.parse_dataset` keeps
  every blank node label of a document: `[]` could take the label `_:g0` before the document used it,
  and the node that the document called `_:g0` got another one. An edge attribute with the key
  `rdf:reifies` is refused with the reason: it was written, but read back as separate triples, also by
  an unrelated SPARQL update. Generated blank nodes (the reifiers of annotations, `BNODE()`, SPARQL
  templates and SHACL reports) never take the label of a blank node that occurs only inside a triple
  term or as the name of a graph, which made two nodes one.
- **Bulk work on RDF.** Ground SPARQL insertions, paths with `?`, `DESCRIBE`, `MINUS` and the union of
  two ontologies (`ontology.integrate` and `ontology.repair`) compared every item with all those
  before it. Their time now grows in proportion: 32,000 inserted triples take 0.27 s instead of 5.8 s,
  and a path with `?` from a node with 32,000 neighbors 23 ms instead of 185 ms.
- **SHACL refuses a shapes graph that breaks a syntax rule of the Recommendation**
  ([SHACL](docs/shacl.md)), with the shape and the reason, instead of validating something else:
  shapes of the wrong kind (`sh:minCount` without a path, a `sh:NodeShape` with one), second values
  of parameters that have only one, values of the wrong type (`sh:class "Person"`,
  `sh:message 1`), property paths with a list of one member or several operators. Shapes that no
  target leads to and deactivated shapes are checked like the others, for recursion as well.
- **`inserted_results` and `removed_results` count the results that changed** also when a SHACL
  validator rebuilds: a rebuild reported every old result as removed and every new one as
  inserted.
- **A SHACL validator refuses a `graph` that cannot name a graph** (a literal, an IRI with a
  space) instead of finding nothing to validate.
- `Reasoner.is_unsatisfiable` is true for `owl:Nothing` in the OWL 2 RL profile, as
  `explain_unsatisfiable` proves; only the list `unsatisfiable_classes` leaves it out.
- `ontology.align` reads names that are nodes: the synonyms of OBO's first OWL form
  (`oboInOwl:hasRelatedSynonym` to a node with an `rdfs:label`) and SKOS-XL labels
  (`skosxl:prefLabel`, `altLabel` and `hiddenLabel` to a node with a `skosxl:literalForm`).
- **`integrate` and `repair` keep the blank nodes of the two ontologies apart**, as an RDF merge
  does. Blank nodes with the same label were taken for one node: `[ a :Person ]` in both ontologies
  became one person, and unrelated nodes named `_:x` could make the result inconsistent.
- **`integrate(vocabulary="skos")` no longer drops the confidence and the matcher of a
  correspondence** when a class and a property correspondence of the same IRIs are one SKOS triple:
  it refuses them if their evidence differs, and `written` counts the triples written.
- **Classes that only an `owl:unionOf` or `owl:intersectionOf` axiom names** are aligned, and the
  taxonomy of `integrate` tells which ontology they come from: `ontologies` was empty for them, and
  `merged_groups` and `cross_subsumptions` missed them.
- The [description of `ontology.align`](docs/ontology.md#alignment) states how names are scored; it
  averaged two measures that the matcher never averages.
- **Python: results belong to the caller**
  ([semantics](docs/semantics.md#graphs-workspaces-and-snapshots);
  [decision 88](docs/decisions.md)). Changing a list or dict in `StandingQuery.result`, in an exact
  optimization result or in `MergeConflictError.conflicts` no longer changes what the object returns
  afterwards (#349).
- **Python: objects that wrap native ones.** `copy.deepcopy` works for an `ontology.Reasoner` and for
  the results of `linear_program` and `multicommodity_flow`, and like `copy.copy` returns the same
  object, as for the other immutable objects. `x in reasoner` is `False` for anything but a triple
  of node IDs, calling `Reasoner` or `Validator` directly and pickling them are `TypeError`s that
  name the public class, and `ontology.SKOS` is exported (#350).
- **Python: pickles that nobody can read.** `pickle.dumps` of an index, a `CommitInfo`, a server or a
  transaction succeeded with the protocols 0 and 1, and only loading the pickle failed. It is a
  `TypeError` with every protocol now (#504). `copy.copy` and `copy.deepcopy` take a `CommitInfo`,
  which is immutable and its own copy (#524).
- **Python: the values of a pickled conflict** keep the sign and the payload of a NaN with protocol 0,
  too, as those of a `Diff` do. So do all exceptions, `Conflict` and the results of queries (#587).
- **Python: numbers out of range.** Every numeric argument that its native type cannot hold is a
  `LimitExceededError` that names the argument, in the library, the generators, `datalog`, RDF,
  SPARQL, the ontology toolkit and `Repository.transaction` as in `commit`; most were a plain
  `OverflowError`. `True` and `False` are no numbers: `TypeError` (#384).
- **Python: an instance of a subclass of `int`** is the number it stores. Weights and the values of an
  A* heuristic were read through methods that a subclass can override. `max_iterations` of `pagerank`
  and `label_propagation` takes NumPy's integers, as the other parameters do (#502).
- **Python: NumPy's integers** are bounds of the temporal functions and estimates of an A* heuristic,
  too (#588).
- **Python: exceptions of your own mappings.** What `items()` of a mapping of node labels or weights
  raises comes through, where the functions of the algorithm library said that the argument is no
  mapping. A `center` with another number of items than two is a `TypeError`, as documented (#523).
- **Python: results and alignments.** `Correspondence.triple` turned an unknown relation such as
  `"=="` into an inverted subclass axiom; it is an `InvalidValueError` now, like an unknown kind or
  vocabulary and a confidence that is no finite number. `column()`, `value()` and `score()` of
  results raise `NotFoundError`, `InvalidValueError` and `NodeNotFoundError` instead of the plain
  built-ins they are subclasses of, and `sparql.to_json(3)` is a `TypeError` (#439).
- **Python: annotations resolve at run time.** `typing.get_type_hints` works for every public
  function, method and property; it failed for eight of them, among them `sparql.query`,
  `rdf.canonicalize` and `from_networkx` (#362).
- **Python: only a snapshot is a snapshot.** `save(3, path)` replaced the file with one byte,
  because an `int` has `to_bytes` too; it is a `TypeError` now, and so is `save` or `to_networkx` of
  a workspace, `from_networkx` of what is no graph and `rdf.parse` of what is no document (#398).
- **Python: options of another type.** `from_networkx(g, weight=123)` gave every edge the weight 1,
  `attributes="false"` copied the attributes, and `to_networkx(s, weight=123)` made edge attributes that
  no graph takes back. A `weight` that is no `str` or `None`, `attributes` that are no `bool` and a
  `node_id` that cannot be called are a `TypeError` now, also for an empty graph (#510).
- **Python: a wrong `message`** of `from_edges` and `from_networkx` is a `TypeError` before anything is
  read. It was one after the last edge, when the generator was used up (#508).
- **Python: RDF and SPARQL arguments.** `params` of `sparql.query` and `prefixes` of
  `rdf.serialize`, `rdf.expand`, `rdf.compact` and `Triples.serialize` count by their entries, not
  by the truth value of the mapping, and something that is not a mapping is a `TypeError` (#375).
- **Python: integers of any size in RDF.** `rdf.literal`, `rdf.value` and SPARQL parameters convert
  integers of more digits than Python's `int`–`str` conversions allow (4,300 by default) (#314).
- **Python: exact optimization.** `linear_program` and `multicommodity_flow` convert every
  constraint, bound and commodity before they ask for the next one. A generator that filled one
  list or dict again and again gave the answer to another program (#387). The `repr` of a result
  gives the size of a number of more than 256 bits instead of its digits; it raised `ValueError`
  for one of more than 4,300 digits, in a notebook after every such solution (#425).
- **Python: mappings that make their values when they are asked for them.** Each value of attributes, query
  parameters, sparse rows of a linear program and the arguments of algorithms is converted before the next
  one is asked for. A mapping that made all of them in one object gave every key the last value, and so
  a linear program another optimum (#639). Sequences of your own in the attributes of `from_edges` had
  that defect, too (#677), and for a list that contains itself twice the import never ended. A `dict` whose
  class overrides `items()` is what that gives, wherever a mapping is taken (#695).
- **Python: annotations of numbers** say what the functions take. Nearly everywhere a type checker refused
  NumPy's numbers and whatever else stands for an `int` or a `float`. A size, a limit, a seed, a timestamp,
  a position or a bound in time is `SupportsIndex` now, and a number to calculate with is
  `chronograph.typing.FloatInput`. Weights stay `int`, and the types of results are the same (#638).
- **Python: names of classes of their own.** `PageRankResult.score` and `column` of all results looked a name
  up as its class compares, not by its characters. `rdflib`'s IRIs and variables were not found, and a
  class that ignores case got the value of another node or column. `rdf.edge_key` with a graph wrote
  `Vocabulary.KNOWS` for a constant of a class of `str` and `Enum`, and of two parameters, prefixes or
  attributes whose names are equal for their class one was dropped where the mapping is no `dict` (#647).
- **Python: attributes that contain themselves** in NumPy's arrays of objects without a dimension are an
  `InvalidValueError` in `from_networkx`, like all others. They were a `RecursionError` or a `TypeError` (#678).
- **Python: times of NumPy** in `from_networkx(..., attributes=True)` are a `TypeError`, like those of Python.
  Some had become a bare integer, such as the nanoseconds since 1970 of a `datetime64[ns]` (#694).
- `examples/constellation.py` runs for any number of `--seconds`. From 130 on it ended with
  `StopIteration`, because it no longer had the version it goes back to at the end (#385).
- The tests of the command-line server pass in UTF-8 mode on a Windows with another code page: they
  give their child processes the encoding they read (#423).
- **Algorithm library: rounding no longer decides** ([decision 86](docs/decisions.md)). Weights
  and costs of very different sizes gave wrong answers where an algorithm compared or
  subtracted rounded numbers:
  - `linear_sum_assignment` compares total costs exactly; it scaled large costs down, which could
    round the small ones that decide to 0 (#281).
  - `time_window` compares ints and floats by value, as Python does; a contact at `2.0**53` was in the
    window that starts at `2**53 + 1`, apart from one at `2**53` (#282).
  - `number_of_spanning_trees` is the exact count, rounded once, for every root and size; the
    estimate for large weights was off by a factor of up to 2,048 on a tree of four nodes (#284).
  - `kemeny_constant` stays finite and accurate for walks that seldom leave a node or a group of
    nodes; it became infinite (#285).
  - Integer costs in edge attributes are exact beyond `2**53`, also beside fractional ones, in
    negative cycles, shortest paths, spanning forests and the choice of a parallel edge (#287).
  - `laplacian_spectrum`, `algebraic_connectivity`, `fiedler_vector`, `spectral_ordering` and
    `spectral_layout` keep light edges next to heavy ones: every eigenvalue has a small relative
    error, and the zeros are exact. A unit edge between two heavy pairs could give a connectivity
    of 2,048 instead of 1 (#288).
  - `average_shortest_path_length` no longer fails for large sums of distances, and `wiener_index`
    only if the index itself does not fit 128 bits. In WebAssembly, `clustering`, `transitivity` and
    other measures that divide by a product of two counts are right beyond 65,536 nodes or
    neighbors (#313).
  - `subgraph_centrality` and `estrada_index` raise `LimitExceededError` where they returned NaN
    or infinity, and are finite for every graph whose values are floats (#453).
- **The same bits on every platform** (#415): the algorithms compute exponentials, logarithms, cube
  roots, sines and cosines themselves, so their floating-point results, and the orders and random
  choices that depend on them, no longer differ between Windows, Linux, macOS and WebAssembly. In
  `spectral_ordering` nodes with equal coordinates follow their IDs, and the Fiedler vector of a
  repeated eigenvalue is unique.
- `fiedler_vector` with `weighted=True` raises `NotConnectedError` if only edges of weight 0
  connect the graph, and `spectral_ordering` then orders the parts one by one (#455).
- `time_window` no longer takes quadratic time around a node with many attributed edges (#286).
- A search of `k_shortest_paths` reads zero-weight edges once, not once per node of the path
  (#289).
- `approximate_personalized_pagerank` and `pagerank_nibble` raise `LimitExceededError` for an
  `alpha` and `epsilon` that need more than `2**32` pushes, and take no more pushes for the smallest
  `epsilon` than they need; they never returned (#454).
- Documentation: what the bound of A* assumes, and why an estimate that is only admissible can take
  exponential time (#283).
- Documentation: the bounds of the algorithms on binary heaps, and `Error::NotInHistory` in the
  table of errors (#458).
- **Ontology Studio.** The parameters of a query reach the engine with every digit, as the literals
  in its text do; integers beyond 2^53 were rounded (#400). A commit is recorded whole or not at
  all, and what is recorded is shown: when a watched query failed on new data, the page reported an
  error and kept the old version on display although the branch had moved. The watch now ends there
  and says why, and the commit stands (#402). Datalog answers that make way for others and exports
  that fail release their indexes and graphs (#401). The figures beside an export count the
  annotations in the graph that is written; for N-Triples and N-Quads they were zero (#403). Literals
  keep their language, direction and datatype on display and numbers all their digits, where
  `"test"@en` and `"test"@ja` looked the same and 0.0001 like zero; *Exact values* shows an answer in
  full (#414). A control that is used keeps the focus when its view is drawn anew, or hands it to
  what takes its place, so every task can be done from the keyboard (#418). On a phone every view fits
  the screen: the pickers are no wider than their line, explanations wrap, and wide tables scroll in
  frames of their own instead of taking the page along (#383).
- **Resilience Lab.** The 2,000 rows of the Events view are one stop for Tab instead of 2,000, and the
  arrow keys start from the row that has the focus (#399). Filters, links between views and the box
  of a lane no longer drop the focus (#418), and rows of tables that only a click could choose have a
  link or a button. A negative `--budget` and a `--density` that is not a
  positive finite number are usage errors, and `Params` refuses them too; they made reports of plans
  that nobody could build, or tracebacks (#393). `Params` also refuses what is no number of the right
  kind, such as a seed of 0.5 or `True`, whose report the command line could not make again (#657).
  `lab.comparable` gives what two reports with the same parameters have in common: all but the timings
  and, which the guide had not said, the lineage numbers in the version IDs (#658).
  The *History* view draws every quarter on the network of its time. It marked the changes on the map of
  today: a ferry was missing in the two quarters in which it still carried 489 pallets a day, and a
  depot and a plant stood there before they opened (#667).
  The *Plan* view calls a portfolio the best one only
  where the search has proved it; after a search that stopped, or without one (`--exact-limit 0`), it
  gives a bound (#490). It says for which share of the hazards a sample stands that leaves strata out
  (`--plan-floor 0`), where it promised all of them (#509). Its tables scroll in frames of their own on a
  phone, where they widened the page or stuck out of their boxes, and the labels of the time axis no
  longer run into each other there (#383).
- **Resilience Lab: every figure says what it counts, whatever the parameters** ([decision
  108](docs/decisions.md)). With some seeds and a small `--density`, customers went short on the undamaged
  network, and every event seemed to cost what was missing anyway; the quarter that would cause it widens
  the lanes in the way (#571). A report without losses has sentences in the places of charts and tables;
  the curve of the *Plan* view had coordinates that were no numbers (#593), and its axis is a share of
  the events, not of the demand (#607). The greedy planner and the lazy one are compared by what each
  evaluated after the projects on their own, which only one of the two numbers had left out (#603), and
  the diagram of the portfolio counts the merges that the greedy planner tried, not those of the whole
  run (#604). A loss that comes exactly once in a return period is the loss of that period: rounding had
  put its rate below the threshold, and one report gave 875 pallet-days for two years instead of 3,072
  (#670). The chart of the *Annual* view draws every step of its curve; it had half of them, and its
  100-year losses were 14% below those of the table under it (#669). Samples with a single event in a
  stratum have no standard error, in the report (`null`) and on the page, where it was ±0 (#606). The
  *Engine* view gives the whole command that makes the report again, with every digit of the seed, which
  was rounded beyond 2^53 (#605); `--top-events` is a new option.
- **Constellation.** Every version that the page counts as open can be opened. Several changes can fall
  into one microsecond, and a moment stands only for the last of them: of the 102,568 versions of the
  first minute, 2,881 could not be reached. Versions now have numbers, to type or to step through with
  buttons, keys and a cell for each neighbor; the page says what made the version on display, and a
  branch starts from exactly that one (#416). In the mode that refreshes the route table every 15
  seconds, the past shows the table that was in use then, on every part of the page; the routes were
  exact there while the counter still told of the present: 31 cities cut off at a moment without any.
  The tables are due at multiples of 15 seconds, so choosing the mode later tells the same story (#413).
- **WebAssembly: a rejected request leaves no trace** (#395). One that failed, even at an unknown
  field, kept the node IDs that it was the first to use and its version numbers, so later requests
  could take another path (an incremental update instead of a rebuild) and got other version IDs.
- **WebAssembly**: a `set_parallel_edge` edit without `attrs` removed the attributes of the edge. The
  weight or the attributes that it does not name now stay, as in Python.
- **WebAssembly: values cross exactly or not at all.**
  Exact linear programs and flows take `$float` tags, the form in which the JavaScript wrapper sends
  `-0` and `float(x)` (#440).
  The wrapper refuses what it cannot send, like a `Set` or a `Date`, which arrived as `{}`, and
  `standing_changes` between two different queries is an `IndexMismatchError`, as in Python (#445).
  Options must be a plain object or a `Map` with string keys: `create(false)` made a directed graph
  (#373).
  A NaN keeps its sign and payload through the wrapper, as a `Float64` with `bits` (#372).
  A number where attributes, parameters or another object belong is an error in each of its forms:
  `attrs: 3n` was stored as an attribute named `$int`, while `attrs: 3` was refused (#511).
- **Playground.**
  Results show every value as it is, where infinities, `-0.0` and `1.0` had become `null`, `0` and
  `1` (#404).
  IDs and keys reach the engine as they were entered, spaces, line breaks and the empty key included;
  a text that starts with a quote is read as a JSON string (#378, #382).
  A file that takes long to read no longer replaces a graph that was opened or edited in the meantime,
  nor one whose forms are in use, whether or not what they hold is accepted (#421, #564, #629).
  A mistake in a new live index no longer ends the current one (#379).
  The tools are tabs with names and arrow keys (#381).
  Versions, nodes, edges and their history can be reached from the keyboard and, through lists, on
  touch screens, whose width the page now fits (#380).
  Opposite edges and loops are drawn apart, each with its weight beside it (#422).
  `multicommodity_flow` gets complete arguments, and the edges that each commodity uses are marked
  with its amounts (#389).
  A cycle is drawn with the edge that closes it, which is all there is of a loop (#517).
  New nodes appear in the middle of what the user sees, one beside the other. The first one was
  outside of the canvas on a phone, a very low canvas shrank the graph to a point, and a look at a
  graph that an algorithm had built moved the nodes of the former one. A node that is dragged, or a
  view that is zoomed, while a layout moves the nodes stays as the user left it (#565). A node that is
  staged again after it was discarded is a new one, where it had come back out of sight (#671).
  `dominator_tree` marks the arcs from each dominator, where it marked those that lead back; pairs that
  a result names without an edge, such as distant dominators and likely links, are dotted lines (#566).
  "Use selection" takes the selected nodes as they are: the ends of a loop as well, and also for
  arguments that can be left out, such as the two sides of a cut (#567).
  "Clear marks" clears those of the live index too, until it has followed the next commit (#568).
  A query or algorithm that fails no longer stands beside the answer, the time and the marks of the
  one before, and an answer says which question it is about once the fields ask for another. Another
  graph starts without the errors, arguments and names that belonged to the last one (#569).
  Arguments that the page proposes can be run as they stand after another version or graph is viewed:
  the nodes in them are those of the graph on display, and the one that `is_isomorphic` compares with
  stays as long as they name it, where a second run had found it released (#631).
  Only what gives nodes a number is drawn and ranked as such: a census of triads was, too, if the graph
  had nodes with the names of all kinds of triads (#632). `hits` has a table of the authorities.
  A query marks the nodes and edges that it returns, those in lists included, and no longer a node whose
  ID only equals a text in the rows (#686).
  The guaranteed error bound of a PageRank index is rounded up; it could be shown too small (#690).
  A graph that is shown as a whole stays so when the window changes its size or another version is
  viewed, and a table of the largest values no longer begins with NaN.
  Zooming out goes as far as the whole graph needs; below a scale of 0.1 it had zoomed in (#685).
- **Interactive demo.** Versions and shortest paths can be chosen from the keyboard, in the graph or
  from a list, and the page says which version and path it shows (#388).
- The error for single-edge edits of a multigraph had a line break and spaces in the middle.
- Operations of several steps that fail leave no IDs in the lineage. A SPARQL Update request whose
  later operation failed kept every ID of the earlier ones, and a rejected `amend` those of its
  correction, which cost memory and handles for the life of the lineage and changed the work of
  later index updates ([semantics](docs/semantics.md#memory-retention); #294, #370). The same holds for a document
  whose load into an empty workspace is cancelled (#759).
- `edge_history` of a node that a transaction on another branch has just added answers `[]`, also while that
  transaction fails and takes the node back; a thread that asked in that moment got an internal error (#759).
- Rust: `set_node_attrs` and `set_edge_attrs` ask every item once for its strings, also for the error about a
  duplicate, which could name another one if an `AsRef` changed its answer (#759).
- Dynamic `connectivity` and `strong_components` updates search for another way around a removed
  edge from its cheaper end. For an edge between a hub and a leaf they could read the whole list of
  the hub, and then rebuild, where two entries are enough (#295).
- What other branches of a lineage did, dropped ones included, no longer changes how an index is
  updated. All incremental indexes could process changes in another order, do other work or rebuild
  instead, because their work budgets grew with the IDs that any branch had added and ties went by
  the order of those additions. Both follow the version now: its nodes and edges, and the order of
  the IDs, which also decides which of several changes the reason for a rebuild names (#532).
- `MaxFlow` says when it solved from zero. An update from a flow of 0 that also removed a node or
  an edge or lowered a capacity did the work of a fresh build and reported `incremental`, and so did
  one whose removals cut the whole flow. Both report a rebuild with a reason now. Removals and
  decreases that neither cut the flow nor close an arc within the source side keep the previous cut
  (`reused_cut`) without a search of the whole side (#279).
- `scanned_edges` of `MaxFlow` counts the entries examined, no more. An adjacency list that did not
  fit in the work budget was counted without being read, and a rerouting search counted a whole
  list also when it stopped at the first entry, which could spend the budget early. The first
  applied to `Dominators` too, whose updates could also examine more than their budget (#280).
- `remove_nodes`, `remove_edges` and `set_weights` rewrite every adjacency list and attribute bucket
  once per batch, like the other batches. Removing `n` neighbors of a hub copied the attributes of
  its remaining edges `n` times (#277).
- `diff` across a `without_history` cut, and `local_index` and `pagerank_index` moved over one, no
  longer walk the whole history before it. The step from a version to its cut costs the same
  however long that history is (#273), and the cut shares the message of the version instead of
  copying it (#274).
- Rust: `LocalIndex::build` and `at` reject values that nest deeper than an attribute may (32
  levels, `InvalidArgument`), as Python's `local_index` does (#292).
- `Snapshot::storage_footprint` (Rust) counts the histories that merge commits keep alive, each
  version once. A branch that had merged a long side history reported the history bytes of an empty
  commit (#303).
- Work on a small version no longer grows with what other branches of its lineage hold. A batch of
  edges ranks only the IDs up to the version's own largest handle, by extending the cached table;
  the library's view of a version that uses few of them sorts and indexes its own nodes only
  ([semantics](docs/semantics.md#algorithm-library-cache); #278, #410).
- The [extension guide](docs/extension.md#example-crate) promised that the example's degree
  histogram costs only the change. It says now that a commit which changes a degree copies one
  entry per distinct degree, with an example, and how to split a state that grows with the graph
  (#291).
- **Query language** ([decision 83](docs/decisions.md)):
  - Text nested more than 128 levels deep is a `QuerySyntaxError` at the level that is too many;
    a few thousand parentheses, lists or `NOT`s used to end the process with a stack overflow, in
    `query`, `execute` and `standing_query`. So did long chains of operators, clauses and
    relationships, which now have no limit, and lists nested by thousands of clauses, which are
    an `InvalidValueError` beyond 128 levels. Nested comparisons and maps in parentheses no
    longer take twice as long with every level.
  - `DELETE` takes lists of nodes and relationships, as documented: collected ones, the trail of a
    variable-length relationship, or lists written there. An expression that can never give an
    element is an error before the statement runs.
  - What an iteration of `FOREACH` deletes is `null` in the iterations and rows after it. A later
    `SET` brought a deleted node back without its attributes, and a variable of a deleted
    relationship named the one created after it between the same nodes.
  - `MERGE (a)-[:T {weight: 3}]->(b)` matches an edge of weight 3. It looked for an attribute
    called `weight`, so that running it again, or for two equal rows, created the pattern a second
    time or failed with `EdgeExistsError`. A property `type` in `CREATE` and `MERGE` is refused
    before the statement runs, not only when it creates something.
  - Replacing the properties of one element with different maps in one `SET` (`SET n = v` on
    several rows) is a conflict whatever the element has. If it had none of the properties, the
    maps were merged into a record that no row asked for.
  - `SET r = s` and `SET r += s` between relationships, or of one to itself, never change the edge
    weight. If the edge had an ordinary attribute called `weight`, its value became the weight,
    and `SET r = {...}` without a weight failed.
  - `toInteger` truncates the decimal digits of a string. Strings with a decimal point, an
    exponent or more than 64 bits went through a float: `toInteger('9007199254740993.0')` was one
    less, `'9223372036854775807.0'` gave `null` and `'-9223372036854775809'` a number.
  - `avg` is the float nearest to the exact mean. Three values of the size of the largest float
    overflowed to an infinity, and rounding could change the last digits.
  - An aggregate in `ORDER BY` reads the rows before the projection, in `query` as in standing
    queries: `RETURN m AS n, count(*) ORDER BY sum(n.v)` read the column `n` in `query` and the
    variable `n` in a standing query, so that pages differed. A name that only a column has is an
    unknown variable there.
  - `EXISTS { ... }` and pattern predicates inside a list comprehension or a quantifier read its
    variable: `[x IN ns WHERE EXISTS { MATCH (x)-->() }]` tested whether any node of the graph has
    a successor instead of `x`. A bare pattern is allowed in the `WHERE` of both, too.
  - An aggregate where there are no groups (in the property map of a pattern, `UNWIND`, `SKIP`,
    `LIMIT` or a clause that changes the graph) and an aggregate inside another one are errors
    before the statement runs; they used to be accepted as long as no row reached them.
  - A bare pattern outside `WHERE` is a `QuerySyntaxError` at the pattern, found before anything
    else in the statement is checked, and `CREATE` of a relationship whose variable is bound says
    so even if the type is missing too.
- **Repositories and replication.** Deleting a ref that does not exist is a no-op also when its
  name is a prefix of nested refs, instead of a file-system error (#290). A `publish` that loses a
  race replays only the commits that the writer added to its base, compared by commit ID: it no
  longer brings back what others removed from that base (#275), and it no longer creates a ref
  again that was deleted meanwhile, but raises `RefConflictError` (#296). Ref names that differ
  only in letter case no longer overwrite or delete each other on Windows and macOS: names are
  compared exactly, and on every platform a ref cannot be created beside such a name (#447).
  `gc(dry_run=True)` counts the temporary files of writers that were interrupted a moment ago, which a
  collection deletes, and both find the one of an interrupted `Repository.init` (#758). Refs
  in a directory that a repository only links to are listed, and on Windows, deleting one of them
  no longer removes the link, which hid the others (#443). Cloning into a repository that exists
  checks every ref before it moves the first one, so a ref that diverged no longer leaves the
  others half updated (#293). Histories that lead round in circles, listed by a hostile server or
  made of corrupted object headers, raise `SnapshotFormatError` instead of keeping `fetch`,
  `clone_from`, `is_ancestor`, `push` or a server busy forever, and one transfer copies at most 2²⁴
  commits (#427). `RemoteRepository` rejects URLs whose host holds control characters, spaces, a
  query or a fragment, which it used to put into the `Host` header (#448). Its `timeout` holds for
  a request as a whole, except for one second per KiB moved, so a server that keeps sending interim
  responses or single bytes can no longer hold it; chunked answers are decoded, and conflicting
  lengths and oversized answers are errors. A server gives up on clients that stall by the same
  rule (#426). `python -m chronograph serve` no longer serves without a token when the variable
  that `--token-env` names is not set or a token is empty: it exits with status 2, as it does
  without a token on an address that other machines can reach, unless `--allow-no-token` is given;
  the documentation says that pickles of a `RemoteRepository` contain its token (#442). A `push` of
  a ref that cannot exist beside one of the server's (`a/b` beside `a`) says so, as with a local
  repository, where it reported `HTTP 500`. Creating a nested ref no longer fails with a file-system
  error when another writer deletes the last other ref in one of its directories at that moment.
  Writers that create `a` and `a/b` at the same moment no longer get such an error either: one of
  them creates its ref, and the other one is told that it exists. What a crash leaves in the way of a
  new ref is called a lock file or a temporary file, with its name, and no longer a nested ref, and
  a server names the lock file, too (#542).
  On Windows, a program that reads a lock file at the wrong moment (a virus scanner, say) no longer
  makes it stay behind, which kept out every writer until somebody deleted it. Nor does an operation
  fail there with "Access is denied" because another writer was interrupted for more than a second
  while it deleted a file or directory, as happens on a busy machine (#612).
- **SPARQL texts cannot overflow the stack** ([docs](docs/sparql.md#queries)): queries and updates
  that nest more than 128 levels are a `QuerySyntaxError` with the position instead of the end of
  the process, and long chains (`1 + 1 + ...`, thousands of `OPTIONAL` blocks) cost no stack.
- **SPARQL answers follow the Recommendation** in these cases, which two reviews found:
  - `BNODE("x")` gives every solution its own blank node, also in aggregates, `GROUP BY` and
    filters, and the same one in all expressions for one solution.
  - `GROUP BY (?x + 1 AS ?k)` binds `?k` for the aggregates and the later keys (`SUM(?k)` was
    unbound and `COUNT(?k)` zero).
  - Names are checked: `AS ?x` is a `QuerySyntaxError` where `?x` is in scope in the pattern of a
    grouped query, already projected, or assigned twice by `GROUP BY`, and so is a variable that
    is not grouped in `HAVING`. Such queries gave empty results or two columns of one name.
    `ORDER BY` samples a variable that is not grouped instead of ignoring it.
  - `DESCRIBE *` describes the values of parameters, of a trailing `VALUES` and of
    `GROUP BY (... AS ?k)` too: it stands for the same variables as `SELECT *`.
  - `EXISTS` and `NOT EXISTS` give the values of the solution at hand to the variables of
    subqueries too. A `SELECT` in the pattern ignored them, so the filter passed as soon as the
    subquery had any solution.
  - `<a> p* ?x` and `<a> p? ?x` match `<a>` itself also when `VALUES`, a parameter or another
    pattern binds `?x`; the solution was lost if the graph does not have `<a>`. A sequence inside
    `(p?/q?)+` does not match a term outside the graph to itself.
  - A negated property set gives a pair of nodes once, however many predicates link it:
    `?x !:p ?y` had one solution per triple, which inflated counts.
  - Several `FROM` or `USING` graphs are merged as RDF defines it: a blank node that two of them
    have becomes a different node for each. Patterns joined the graphs through it, and updates
    inserted what followed from that.
  - A dataset has each graph once and in name order: `USING NAMED :g USING NAMED :g` doubled the
    solutions of an update, and with them the blank nodes it inserts. `FROM NAMED :none` does not
    make a graph without triples exist.
  - The order of solutions without `ORDER BY`, and what `LIMIT`, `SAMPLE` and `GROUP_CONCAT` take
    from it, is the same for the first query on a snapshot and for later ones. The estimates that
    order a join came from an index only if an earlier query had built it.
  - `CONSTRUCT` and `DESCRIBE` keep triples whose object is a triple term nested 64 levels deep,
    the deepest that RDF documents may have.
  - `AVG` over a group in which the variable is never bound is 0, as over an empty one; it was
    unbound.
  - `xsd:float("1.00000005960464478")` is the same number as the literal of that text; the cast
    went through `xsd:double` and rounded twice.
  - `ROUND` of an `xsd:double` or `xsd:float` is the nearest whole number: it added a half first,
    which changed odd integers above 2⁵² and rounded 0.49999999999999994 up, and it keeps the
    sign of negative zero.
  - `NaN` is not equal to itself (`?x = ?x`, `!=`, `IN`, `NOT IN`); `sameTerm` still holds.
  - `COUNT(DISTINCT *)` counts distinct solutions; blank nodes of the pattern and the middle nodes
    of `p/q` paths, which are not variables, do not tell solutions apart.
  - `langMatches("", "")` is false: no range matches the empty tag, and the empty range no tag.
  - A dot is needed between two triples; `?s ?p ?o ?x ?y ?z` was read as two. A character beyond ASCII
    where no name can start (`→`) is a `QuerySyntaxError`; it raised a `PanicException`.
- **SPARQL updates** ([docs](docs/sparql.md#updates)) had these defects:
  - An update that inserted or deleted a blank node or an annotation wrote the whole workspace anew
    from its triples: every weight became 1, and attributes of nodes, nodes without triples and edges
    that are no triples were lost. An update now writes what it changes and leaves everything else
    alone, and costs accordingly: 2,000 new blank nodes in 1,090,000 triples took 5.6 s and take
    0.2 s.
  - An update that added or deleted one of several triples between two nodes left the weight of their
    edge as it was, although that is the smallest of its parallel edges, and `Snapshot.from_bytes`
    refused the bytes of such a version. Replacing the last triple of a node with attributes removed
    the attributes.
  - `UpdateResult` counted a quad that an operation deletes and inserts again if the update
    involved blank nodes or annotations. It has the net effect of each operation in every case.
  - `UUID()`, `STRUUID()` and `RAND()` began the sequence of the seed again in every operation, so
    identifiers minted by several operations of one request were the same.
  - `IRI("x")` was resolved against the last `BASE` of the request; it uses the one in effect for
    its own operation, like `<x>`.
- **Cypher** ([docs](docs/query.md)): after `DISTINCT` or an aggregation, `ORDER BY` and `WHERE` could read the wrong
  column if one has the name of a variable that another item returns. `EXISTS { }` may use the names of variables that
  are gone after that (#752).
- **Change sets of a multigraph** can be composed by their parallel edges: `Diff.then(..., multigraph=True)`, in Rust
  `GraphDiff::then_multigraph`. Without that, a change set with projected edges and one of parallel edges alone could
  leave an edge that no longer exists. Long compositions can be cancelled (#760).
- **Tours, swaps and generators**: `two_opt` also moves the first node, and threshold accepting compares exact costs.
  `connected_double_edge_swap` says that a graph is not connected also if it has fewer than two edges. Reference graphs
  without attempts and grids without nodes return at once. `planted_partition_graph` always checks both probabilities, and
  `circulant_graph` takes negative offsets in Python and WebAssembly, as NetworkX does (#777).
- **Numerical results**: `fiedler_vector` and `spectral_ordering` begin with the first coordinate that is not zero within
  the rounding errors, not within a fixed threshold. `katz_centrality` no longer overflows on the way to a finite result,
  `numeric_assortativity_coefficient` subtracts integers exactly, `neighborhood_function` never falls, and
  `number_of_spanning_trees` refuses every count above the largest float. Extreme scales and rotations of layouts keep the
  nodes apart (#778).
- **Flows, matchings and temporal paths**: two capacities of one undirected edge are an error however its ends are written.
  `maximum_flow` visits neighbors in the order of their IDs, and every phase of the bipartite matching takes shortest paths,
  so another one of several best results can come out. The smallest node is always on top in an automatic bipartition.
  Durations are checked also where there are no times (#780).
- **PageRank index**: the order of the work depends on the IDs only, the counters are as documented after a rebuild, too, and
  a step that changes no node and no edge keeps every bit (#762).
- **Depth-first searches** (`dfs`, strongly connected components, bridges, articulation points, dominators) keep their place
  in each list of neighbors instead of looking it up for every neighbor (#764).
- **GPU**: on graphs of 4,294,901,761 nodes and more, spare workgroups ran on the first nodes again (#776).
- **SPARQL texts**: an escape (`\u`) in an IRI that is cut off before a character beyond ASCII is a `QuerySyntaxError`; it
  raised a `PanicException`. `\u+041` is refused, and a name that begins with `e` may follow a number and its dot directly
  (`1.ex:a`). The documentation says that escapes stand only in IRIs and strings, as in SPARQL 1.2 (#751).
- **Shortest paths with real costs**: Dijkstra compares an integer `cutoff` as it is, not as the nearest float. Sums of whole
  costs of any size are exact and rounded once. The first invalid cost is that of the smallest edge in ID order. Distances
  and paths between all pairs raise `LimitExceededError` before the first row for which there is no memory. In Rust, the
  `cutoff` of the four functions is `impl Into<Cutoff>`, which an `Option<f64>` is, too (#779).
- **Communities, cliques and colorings**: label propagation adds up weights exactly, also beyond `2**53`. Of equal labels
  (`1` and `True`), the classifiers return the one of the smallest node. `k_truss` raises `InvalidValueError` for `k < 2`,
  and `quotient_graph` names the empty block. `treewidth_exact` no longer takes quadratic time for many components, and may
  return other bags if there are several. Coloring by independent sets takes `O(n²)` on a complete graph, and
  `could_be_isomorphic` and `k_clique_communities` do not keep every maximal clique (#781).
- **RDF**: a space beyond ASCII where no space may stand is an `RdfSyntaxError`; it raised a `PanicException`. The canonical
  form no longer depends on the labels of blank nodes where RDFC-1.0 leaves a choice, so digests of such data, which are rare,
  can differ from those of earlier versions ([why](docs/decisions.md), #753).
- **Cypher, numbers and patterns**: the smallest integer modulo `-1` is 0, `round(0.49999999999999994)` is 0, and a decimal
  number beyond the range of a float is an error. `*2..1` matches nothing, `<-->` is either direction, a doubled backtick
  stands for one, and a list may begin with a comparison by `IN`. A number, a text, a list or a map that is written as an
  operand of `AND`, `OR`, `XOR` or `NOT` is an error before the statement runs. `ORDER BY` accepts an `EXISTS { }` that
  `RETURN DISTINCT` returns (#787).
- **Indexes keep within their work budgets**: those of triangles and of strong components rebuild before an update costs more,
  the one of dominators no longer rebuilds for a change that it skips, and weak connectivity searches in the order of the
  IDs, so the direction of an arc does not decide whether it rebuilds. Shortest paths share the blocks that a change has
  restored. The counters are as documented (#763, #768).
- **Static algorithms take the time that their documentation says**: components, traversals, condensation, planarity, triadic
  census, link prediction, sweep cuts, tours and lowest common ancestors no longer sort or scan the graph once more for each
  part. `preferential_attachment` is right with degrees above 65,535 in WebAssembly, too (#783).
- **Algorithms and their arguments**: products and line graphs raise `InvalidValueError` if the `separator` gives two nodes the
  same ID. Unknown nodes in `relabel_nodes`, in the values of the assortativity coefficients and in the labels of the
  Weisfeiler–Lehman hashes raise `NodeNotFoundError`. A call that has been cancelled asks an iterator for no further item, and
  the hash of an empty graph takes no time, however many iterations it has (#782).
- **Algorithms and their mappings**: two keys that mean the same node, edge or layer (a text and an object of a class that
  inherits from `str`, say) are an `InvalidValueError`; their values were added up, or the last one won. Matchings may be any
  mapping. `numeric_assortativity_coefficient` takes plain integers of any size, and a `LabelPropagationResult` has
  `label(node)` (#828).
- **Edge lists**: an item of `from_edges` that is a text, a `set` or a mapping is a `TypeError`; `"ab"` was the edge from `a`
  to `b`. The first wrong item is the one that the error is about. `default_weight` is checked also if no edge uses it, in
  `from_networkx` as well (#757).
- **SHACL and Datalog**: `sh:flags` is checked also without `sh:pattern`, and shapes may be RDF/XML in UTF-16. The reason of a
  conservative rebuild names the smallest of the removed labels, whatever their order (#756).
- **WebAssembly**: JSON-LD contexts may have terms such as `$int`, and `3n` and `Infinity` are refused where `3` is.
  `linear_program` and `multicommodity_flow` refuse integers written as `"+5"`, `"01"` or `"-0"` (#774).
- **Site and examples**: the Ontology Studio runs or commits any text of SPARQL, whichever example was chosen before. In
  `examples/constellation.py` a city has a distance to itself and to its antipode, and storms count the cities that were cut
  off before. The playground does not animate if reduced motion is asked for (#775). On the page *Side by side*, a slider goes
  through the roads by keyboard, and nothing moves before somebody asks for it if reduced motion is wanted (#834).
- **Weights take what Python takes for an int**: `numpy.int64(3)` is a weight in every edit, batch, import and `Diff`, as it was for
  sizes and seeds already. `True` and `3.0` are none (#854).
- **More of Cypher**: the functions `substring`, `left`, `right`, `replace`, `split`, `ltrim`, `rtrim`, `toBoolean`, `log10`, the
  trigonometric functions, `pi` and `e`, the aggregates `stDev`, `stDevP`, `percentileDisc` and `percentileCont`, the operator
  `^`, the numbers `.5`, `0x1F` and `0o17`, and `r:TYPE` as a test. The vendored part of the openCypher TCK is twice as large as
  before (#839).
- **Paths and pattern comprehensions in Cypher**: `p = (a)-[*]->(b)` with `nodes`, `relationships` and `length`, `shortestPath`,
  `allShortestPaths`, and `[(a)-->(b) WHERE ... | ...]`. A path is returned as `{"nodes": [...], "relationships": [[u, v], ...]}`.
  Standing queries evaluate shortest paths from scratch (#861).
- **SPARQL asks other endpoints, through you**: `sparql.query(..., service=function)` and `sparql.update(..., service=, load=)` call your
  function for `SERVICE` and `LOAD`. Chronograph still opens no connection. A service gets the values that are bound already, a
  hundred solutions at a time. `sparql.read_results` reads what an endpoint sends, in JSON, XML or TSV (#842).
- **A limit for the rows of a query**: `max_rows=` of `query`, `execute`, `standing_query` and `query_history` ends a query with
  `LimitExceededError` once a step gives more rows, at the same point on every machine (#840). A standing query is maintained as
  long as every step is within the limit (#870).
- **Exact answers can be checked again**: `verify` of a `LinearProgramResult` or a `MulticommodityFlowResult` proves the answer in
  exact arithmetic and without the solver, also for a changed program or another version of the graph. Both results can be
  pickled. `max_pivots` ends a computation that takes more pivots with a `ConvergenceError`, and `stats` counts `refinements` and
  `exact_solves`. A linear program has at most 2³² − 1 coefficients that are not zero. In Rust, `LpStats` and
  `MulticommodityStats` have two more fields (#858).
- **The first answers, and no more**: `all_simple_paths`, `all_shortest_paths` and `find_cliques` take `limit=` and stop after so
  many, in the order of the IDs. `louvain_communities` and `leiden_communities` take `max_moves=`. Distances and paths between all
  pairs take `sources=` for a block of rows; in Rust there is an iterator over the rows. The search for cliques needs no deep
  stack any more (#859).
- **Journeys, rooted trees and cuts in detail**: `earliest_arrival_legs` tells which parallel edge and which of its times a journey
  takes and when it arrives. `minimum_spanning_arborescence`, `maximum_spanning_arborescence` and `maximum_branching` take
  `root=`. `maximum_flow_minimum_cut` gives the flow and the cut from one computation. `kamada_kawai_layout` puts nodes at
  distance zero in one place. A table in the guide shows where a function and the index of the same measure differ. In Rust, the
  three functions for trees have the new argument (#860).
- **Arguments of Python**: a mapping, a set or a text where an order counts is a `TypeError` (the keys of a dict were taken for the
  coefficients of an objective). Two keys with the same characters are an `InvalidValueError` in attributes, parameters of
  queries and prefixes. `RepositoryError.errno` has the code of the operating system, and the first wrong item of an import is
  the one that is reported, also if the iterator fails later. `sparql.select`, `ask` and `construct` return one type each. All
  indexes, diffs and handles of repositories take weak references. In Rust, `Error::Io` has the field `raw_os_error` (#889).
- **Readers of RDF say what they leave out**: JSON-LD and RDF/XML give no triple for some of what a document says, for example for a
  name without a context. `rdf.parse`, `parse_dataset`, `load_into`, `append_into` and `canonicalize` take `dropped=`: a function
  that gets each omission with its reason and position, or `"error"`. The command line warns. In WebAssembly `"dropped": "collect"`
  (#843).
- **WebAssembly has the indexes of the structure**: strong components, triangles, core numbers, maximum flows, minimum spanning
  forests and dominator trees follow the versions (`index`, `index_at`, `index_read`), and `run` has `min_cost_flow` (#831).
- **SPARQL updates take parameters**: `sparql.update(graph, text, params)` binds them in every operation, also in `INSERT DATA`
  and `DELETE DATA` and as names of graphs, so nobody has to quote values. In Rust `UpdateOptions::bindings` (#841). `YEAR`,
  `MONTH`, `DAY`, `TZ` and `TIMEZONE` answer for an `xsd:date`, too, and dates and times can be cast into each other; the
  standard has an error there (#841).
- **Ctrl+C and changes**: a call looks for Ctrl+C once more directly before it changes a graph or moves a ref. Before, `KeyboardInterrupt`
  could come out of `rdf.load_into`, `sparql.update`, `Graph.apply_diff`, `execute` or a transaction whose change had been made, and
  running it again made the change twice. A `Transaction` can be read while its version is published, a `check` may answer with
  NumPy's `True`, what an object raises while it gives its bytes comes out as it is, and the methods of an index that read all of
  the graph let other threads run and can be stopped (#888).
- **Datalog, second check**: `max_facts` stops an evaluation as soon as there are too many facts, and not when all are collected. A
  history that was cut by `without_history` costs an index nothing. The work of an aggregate counts everything that it reads and
  writes. A dictionary gives back what it no longer needs, and a node with many labels takes no quadratic time (#897).
- **SHACL, second check**: `Validator.results_for(node)` returns the results about `node`, also those of nested property shapes, and no
  longer those of its neighbors. `at` fails where a new validation fails because of an edge that is no triple. The search for the
  affected nodes keeps to its budget. A deactivated shape causes no work. Shapes with `sh:entailment` are refused unless they are
  validated against a reasoner and need RDFS, and a class targets its instances only if it is declared as a shape, as the
  Recommendation says ([why](docs/decisions.md), #898).
- **Ontologies, second check**: `ontology.align` can be stopped while it compares long names, and compares them in quadratic instead
  of cubic time. Another name for a datatype (`owl:sameAs`) no longer hides what follows from its literals. `explain` returns `None`
  for what the reasoner does not hold to be a triple. `Reasoner.subclasses` is new, and `superclasses` reads only its own rows (#899).
- **Graphs in Git, second check**: a merge keeps the comments of both sides, since it tries a merge of the lines first, and it
  merges the statements in the braces of a TriG graph one by one, too. Line ends and the byte order mark stay. If the whole file
  has to be written anew, the command says so. Every name of a format works with `--format`, and an unknown one stops the merge. A
  `.chrono` file that is no snapshot no longer ends `git log -p`. An unexpected error ends `merge` with 129 and not with 1, which
  means one conflict. Write `--path=%P` in the configuration of Git: with `--path %P`, a file whose name begins with `-` stops
  the merge (#887).
- **WebAssembly, second check**: decisions about conflicts are checked like every other part of a request. An unknown field, a wrong
  `kind` or a number in the place of an object is a `RequestError`; such a decision was ignored. `is_isomorphic` gives a
  `HandleError` for `other`, as every operation does. The JavaScript wrapper has `rdfParse`, `rdfSerialize`, `sparqlQuery`,
  `sparqlUpdate`, `sparqlQueryHistory`, `shaclValidate`, `datalog` and `linearProgram` (#908).
- **Stops**: with 200,000 elements, an index, a linear program, an import or an export looks at least every 25 milliseconds whether it is
  cancelled, as far as we have measured. A maximum flow took 204 (#857).
- **The flow itself**: `MaxFlow.flow()` gives the amount on every edge that carries something. `commit_id in remote` asks a
  `RemoteRepository` whether it has a commit. `set_weight` and `set_weights` do not write weights that stay as they are, so a version
  shares more with its parent. In Rust, `CommitChanges::timestamp` and `time` tell an index of your own when a commit was made (#855).
- **Small versions of a long history**: indexes and searches on a small version take time and memory for its own nodes and edges, no
  longer for every name that the history has had. In a branch of ten nodes after an import of 100,000, `triangles` took
  749 microseconds and takes 1.8 (#856).
- **Ontologies that are graphs of one dataset**: `ontology.align`, `repair` and `integrate` take `left_graph` and `right_graph`: the default
  graph, a named graph, or several that are read as one, also of one snapshot. `integrate` takes `graph`, the graph that gets the
  result ([guide](docs/ontology.md#two-ontologies-in-one-dataset), #851).
- **Limits for shapes, and two more variables**: `max_solutions=` of `shacl.validator` and `shacl.history` bounds what each step of a
  SPARQL constraint may give, also when the validator follows a version; the error names the shape. Constraints may use
  `$currentShape` and `GRAPH $shapesGraph`, so all 23 tests of the W3C for SHACL-SPARQL pass (#852).
- **JSON-LD whose context is somewhere else**: `shacl.Shapes` takes `contexts`, `expand_context` and `rdf_direction`, and `text`, `diff` and
  `merge` on the command line take `--contexts URL=FILE` and `--expand-context FILE`. `merge --shapes` checks snapshot files that hold
  RDF, too, and is an error for others; before, it ignored the option (#849).
- **Since when does this follow, and which release broke that shape?** `timeline(versions)` of `Datalog`, `ontology.Reasoner` and
  `shacl.Validator` gives what came and went with each version. `cg.datalog_history`, `ontology.history` and `shacl.history` say from
  which version to which each fact, triple or result was there, as `query_history` does for queries (#850).
- **Repositories in unusual directories**: a handle notices that its repository has gone (moved, or on a volume that is no longer
  mounted) and raises `RepositoryError`; before, `update` began a new history in the empty place and reported success. Files that
  are read-only and rights that are missing give their own error, soon. Lock files of processes that have crashed are taken over
  on Windows and Linux if it is certain that nobody holds them, and a writer that has lost its lock changes nothing. A `publish`
  that is refused leaves no names behind, an upload of a commit that is there renews its age, and `desktop.ini` and `Thumbs.db` are no
  refs. On Windows, `save` and `load` wait for each other ([semantics](docs/semantics.md#repositories), #864).
- **Commands for repositories**: `python -m chronograph` has `init`, `refs`, `log`, `show`, `diff REPO A B`, `branch`, `compact`,
  `import`, `export`, `clone`, `push`, `fetch` and `pull`, with `--json` for one object per line. They do what the methods of
  `Repository` and `RemoteRepository` do ([list and an example](docs/python-api.md#repository-commands), #890).
- **Linear programs with names, and how far a price holds**: `linear_program` takes mappings for the objective, the bounds and the
  coefficients, whose keys are the names of the variables and constraints; `add_variable` and `add_constraint` have `name=`, and
  `by_name()` gives the result with them. `rhs_range` and `cost_range` say, as exact fractions, how far a right-hand side or a cost
  can move before the basis changes. A `str` among the coefficients is an unknown name now (`InvalidValueError`), no longer a
  `TypeError`. `multicommodity_flow(..., start=earlier)` starts from the paths of an earlier result: thirty closures of a street in a
  grid took 295 milliseconds instead of 808, one after the other (#905).
- **How a query is answered**: `cg.explain` and `sparql.explain` show in which order the parts of a query are searched, how each finds its
  candidates and how many there are, with `run=True` also how many each step looked at and gave, and whether a standing query of the
  text is maintained. The plan comes from the code that runs the query. [Slow queries](docs/slow-queries.md) reads three plans and
  makes the queries fast. In Rust `query::explain` and `sparql::explain`, in WebAssembly `query_explain` and `sparql_explain` (#862).
- **Rules of your own for the reasoner**: `ontology.reasoner` and `ontology.history` take `rules=`, Datalog clauses that join the fixpoint of the
  profile. What they derive counts for every question, for `explain`, `materialize` and a SHACL validator on the reasoner, and
  `at` keeps it up to date ([guide](docs/ontology.md#rules-of-your-own)). `Datalog.relation` and `count` take a pattern and read only
  the facts that agree with it: `d.relation("reach", ("a", None))`. `ontology.repair` and `integrate` take `max_updates`, `max_facts` and
  `max_work`; an exact repair that needs more than 10,000 updates of the reasoner ends as a greedy one with its reason. In Rust,
  `relation` and `rule` of an `ExplanationStep` are `Cow<'static, str>` (#904).
- **Exact integer programs**: variables of `linear_program` and `LinearProgram` can be integers (`integers=`, `add_variable(..., integer=True)`,
  `set_integer`). The answer is the exact optimum, `infeasible` or `unbounded`. `result.tree` proves an optimum or that there is none,
  and `verify` checks it without the solver. `max_nodes` and `max_pivots` limit the search, and the `ConvergenceError` then has the best
  point so far and a bound that no point can beat. This is for dozens of integer variables, not for thousands
  ([guide](docs/linear-programming.md#integer-programs), #906).
- **SHACL answers more**: `Validator.focus_node_counts` says how many nodes each shape has looked at, zero included, so a misspelled
  target shows. `severity_counts` counts the results. `check(node, shape)` validates one node against any shape, `explain(result)`
  gives the results of the shapes inside that made a value fail, and `report(details=True)` has them as `sh:detail`.
  `shacl.Shapes` takes `imports=`, the graphs that `owl:imports` can name; nothing is fetched, and `missing_imports` has the others. On
  the command line, `merge --shapes` takes `--shapes-import IRI=FILE` and names those that are missing.
  Reports say `sh:shapesGraphWellFormed true`. Compiled shapes keep the snapshot or the triples that they come from
  ([guide](docs/shacl.md), #903).
- **Deeply nested SPARQL** is prepared much sooner, because the variables in scope are computed once: forty `OPTIONAL` in each other
  with 4,000 variables took 2.6 seconds and take 18 milliseconds (#883).
- **Tidied up, with the same behaviour:** repositories (`repo/`), the graph and its indexes, the walks through structure, Cypher,
  Datalog, RDF, SPARQL and the Python bindings say things once that they said several times, and long modules are several ones
  (#880 to #883, #885, #891).
- **More classes that can have no member**: if every member of a class needs a value (`owl:someValuesFrom`, `owl:hasValue`), the reasoner follows
  it along subproperties, equivalent and symmetric properties and inverses, and holds the domains, ranges and disjoint classes
  that it meets against each other. So it finds more unsatisfiable classes and more subclasses, for `repair` too. `triples()` stays the
  closure of OWL 2 RL ([rules, and why each is sound](docs/ontology.md#class-level-rules), #853).
- **Check and repair repositories**: `Repository.verify` reads every commit that a ref reaches and says what is missing or damaged and which
  refs that concerns. `repair(source)` puts it back from another repository, a server or a snapshot. Both are commands, too. `store` and
  the transfers stop at the first commit that is stored, so they say nothing about a file that the disk has lost further back
  ([guide](docs/semantics.md#check-and-repair), #895).
- **Times of several writers**: `publish`, `transaction` and `rebase` take `times="move"`, which gives a replayed commit that is earlier than its
  new parent the time of that parent. By default this is an error as before, now a `TimeOrderError` (an `InvalidValueError`) with the
  `version_id`, the `timestamp` and the `parent_time`; in Rust `Error::TimeOrder` instead of `Error::InvalidArgument` (#895).
- **Linear and integer programs, checked again**: `verify` refuses a ray that leaves the integers, for example after `set_integer`, and
  names a reduced cost of a maximum with its own sign. A program from Python is built without a text for each coefficient, which
  had made large ones slower (#936).
- **Cypher, fourth check**: percentiles take the exact rank and interpolate exactly, and `stDev` and `stDevP` round once, at the root. A
  condition of a `MATCH` that can raise an error waits for those before it, so `r:Paid AND 1 / a.price > 0` divides only where a
  relationship is paid. `+0x1` is no operand of `AND`, as `-0x1` was none. `explain` names a lookup only if its operand is known by then,
  and also the 65th (#938).
- **SPARQL, fourth check**: a `SERVICE` inside `EXISTS` gets its pattern with the outer values in it, as the standard says of `EXISTS`; with
  `MINUS` or a filter inside, the answer could be the opposite. A blank node of a parameter that the graph does not have is never
  taken for one that the same request creates. What is wrong with the pattern of a `SERVICE` is a syntax error, also with `SILENT`.
  `LOAD SILENT` takes badly encoded bytes for an empty document, and `SILENT` no longer hides that a computation was
  cancelled inside the function. `read_results` keeps a no-break space at the end of an IRI and refuses a malformed head. `explain` says
  how a join was done, what a condition of an `OPTIONAL` has accepted, and which values were sent (#939).
- **Rules of your own, checked again**: they see which datatypes a literal has and, if they name `owl:differentFrom`, which literals are
  different, whatever else is in the ontology. A constant that is no RDF term is an error in every `t` and `triple`; in a body it
  made a negation succeed without a word. An explanation lists an assertion once. `max_facts` counts facts as they are collected
  ([guide](docs/ontology.md#rules-of-your-own), #940).
- **Commands, Git and arguments, fourth check**: a Git merge of `.chrono` files that hold RDF is that of the same triples in Turtle: no conflicts
  about nodes, and no node without triples. `diff` and `merge` keep their exit status when nobody reads the output any more, a damaged
  repository is 1 and not 2, and paths that are no valid Unicode work. The setup of `git diff` has `--` before the file name. A comment
  ends only where the line ends. Ctrl+C in a `push` counts until the request that moves the ref. A set or a mapping is a
  `TypeError` for versions, paths, degrees and block sizes, whose order counts, and a mapping for the edges of `from_edges`, whose
  values were dropped. The NetworkX backend knows `method="unweighted"` (#950).
- **The Ontology Studio's clinic was wrong about injuries**: with the new rules about classes, the reasoner found eight classes of its own
  that could have no member. A location was said to be that of a disease, and injuries, which are no diseases, have one, too.
  The generator no longer says so. Of the deliberate errors, that about the appendix now also takes *Appendicitis* along.
- **SHACL, fourth check**: imports of imports are no longer dropped because an earlier graph says something about them, and a shapes graph
  is not read a second time when one of its imports names its IRI. In `report(details=True)` no result explains itself, whatever the
  names of the nodes, and `explain` says nothing about a value that is gone. `shacl.history` takes a reasoner, so it says
  since when a result holds for what follows from the data ([guide](docs/shacl.md#validating-what-an-ontology-entails), #947).
- **JSON-LD and single graphs**: `rdf.serialize` and `rdf.canonicalize` take `graph=`, the default graph, a named one, several, or `"union"`, and write
  one graph. `rdf.jsonld_expand` and `rdf.jsonld_compact` work on JSON-LD without RDF in between. Numbers and booleans no longer land
  in maps of languages, and a context whose `@protected` terms leave no way to write an IRI is an `InvalidValueError` that says so (#945).
- **WebAssembly and the pages, fourth check**: a Playground whose engine was stopped comes back with moved indexes, linear programs,
  streams and reports as they were; a random test compares it with one that never stops. `shacl_explain`, and `start` of
  `multicommodity_flow`, refuse what they do not know, counts in plans are exact above 2^53, and half characters in `exchange` are an
  error. `shapes_imports` takes documents in every format, and the answers have `missing_imports` (#946).
- **Commands for repositories, second part**: `import` makes no commit if nothing has changed (`--allow-empty` does) and takes `--message` and
  `--timestamp`; `export` takes a commit, `compact` has `--keep-last`, `log` has `--after`, and `clone`, `push`, `fetch`, `pull` and `repair`
  have `--timeout`. `Repository.log(after=)` goes on behind a commit. A `clone` that cannot reach its source leaves no empty repository,
  one that fails later says that it can go on, and three messages say what has happened. A merge of JSON-LD says once whose text it has kept
  of what has no meaning in RDF (#954).
- **Cypher takes the short way more often**: a relationship between two nodes that are both bound is looked up, so importing
  relationships of one node with `MERGE (a)-[:R]->(b)` no longer takes quadratic time (15 seconds for 8,000 in a browser). A shortest path is put
  together only for an end that fits. `n.x = 1 OR n.x = 2` is one lookup, a range that does not pay no longer hides a label that
  does, thousands of clauses with names are planned in linear time, and the first page of a new version does not sort its nodes. New are
  `COUNT { pattern }`, `"$name"` as the key of a parameter, and `explain` for statements that change a graph (#960).
- **Standing queries follow what matters only**: a change that no pattern can bind costs nothing, a second pattern that leads to a node of the
  first is entered from the change, and named paths are maintained. Queries that are evaluated from scratch, in Cypher and in
  SPARQL, keep their result while nothing changes that they read. A standing query whose matches never end is evaluated like a query
  after a million units of work. Errors of a `timeline` or a history name the version, and `stats["work"]` no longer depends
  on what else was asked. The histories of Datalog, reasoners and shapes have `policy="dynamic"` by default, and `datalog_history` takes a
  pattern; in Rust that is a new argument of `datalog_history_with` (#959).
- **Plans that know sizes**: the index of predicates, with which SPARQL begins, follows the versions of a lineage, so the first query on a new
  version of 60,000 triples takes 0.02 instead of 8 milliseconds. A standing query keeps its order of joins until it is twice as bad as the
  best one. Datalog looks up the smallest relation first, and `datalog_explain` shows how each rule is evaluated
  ([guide](docs/slow-queries.md#the-rules-of-a-datalog-program), #961).
- **JSON-LD** is read faster, with fewer copies of contexts, keywords and strings.
- **Relationships found by their type**: `MATCH (a)-[:RARE]->(b)` begins with the relationships of that type if they are fewer than what any
  other start would try: 1 candidate instead of 5,001 for one among 5,000 ([guide](docs/slow-queries.md#a-type-that-few-relationships-have), #970).
  At a node with many relationships, those of a type are found without a look at the others, in either direction. A type in the `WHERE`
  finds them like one in the pattern (`type(r) = 'OWNS'`, `type(r) IN $types`, `r:OWNS`), and any other property of a relationship is looked up as
  well: `[r {id: 7}]`, `r.id IN $ids`, `r.since > 2020`. `cg.explain` says what was found that way (#981).
- **Long trails take no more than their length**: the matches of a query, a path with a name and the list of `-[r*]->` share the beginnings of their
  trails, in `query` and in standing queries. A standing query on a chain of 12,000 relationships takes 13 instead of 300 MB. What later updates find goes
  on from the trails that are there, and `size(r)`, `r[-1]` or `tail(r)` write no list out (#970, #982).
- **Standing Cypher queries watch for what is missing**: `WHERE NOT (a)-[:PAID_BY]->()`, `EXISTS { ... }`, `COUNT { ... } > 3` and pattern
  comprehensions follow the changes, where every version was evaluated from scratch. An update asks a subquery again only for the
  nodes that a change leads to ([guide](docs/standing-queries.md#what-is-maintained), #977). An answer that is the same for all rows is found once for
  each version, and a subquery ends as soon as the standing query has done all the work that it may. Subqueries within subqueries are followed, too:
  `EXISTS { MATCH (p)-[:KNOWS]->(q) WHERE NOT (q)-[:KNOWS]->(p) }`; so are those that end with `DISTINCT`, aggregates or a page. What only
  the rest of the query reads makes no subquery look for changes. `explain` has `rebuilds`: the steps of subqueries after whose changes a
  maintained query has to evaluate everything (#989).
- **Subqueries of Cypher**: `COUNT { ... } >= 3` stops at the third match, and like `EXISTS` raises no error of a match that it does not need.
  It does so for every number that is the same for all rows (`> $k + 1`), and with a `RETURN DISTINCT` at the end; `1 < COUNT { ... } <= 3` asks once. A
  subquery that takes nothing from outside is asked once for a whole query, and in a statement that writes once until the next clause that does (#990).
  A standing query keeps such an answer as it is on its version, also within another one that has stayed the same, and asks again for one that was an error (#993).
  `EXISTS { ... }` and `COUNT { ... }` take several queries with `UNION`. A subquery is searched from the variable that it takes from outside, also if a
  condition compares with that (`COUNT { (q)-[:KNOWS]->(p) WHERE q.age > p.age }`). A pattern predicate or a subquery that can raise no error keeps
  no condition beside it from being looked up or followed, and what is cheaper to check is checked first. A pattern that leads to a null ends at once. A Datalog index
  plans a rule again when what the rule reads has 8 times the facts of before, or an eighth, so an index that began on an empty graph does not
  keep its guesses. The JavaScript wrapper has `sparqlExplain`, `sparqlReadResults`, `datalogExplain`, `datalogHistory` and `ontologyHistory` (#978).
- **`max_rows` counts the same every time**: a search that begins behind a relationship of variable length left out trails that count. So the same query on the same version
  could fail or not, depending on the lookups that earlier ones had left ([what counts](docs/query.md#results-and-errors)).
- **Who pushes**: `Repository.serve(tokens={"ann": ..., "build": ...})` gives each user a token of their own, and the check of a server gets one
  argument, a `Push` with `name`, `held`, `pushed` and `user`, so it can say who may push where. In Rust, `ServerOptions::with_user`
  ([recipe](docs/recipes.md#several-teams-one-server), #968). From a shell: `serve REPO --user-token-env ann=ANN_TOKEN`, once for each user (#986).
- **One connection for many requests**: a `RemoteRepository` keeps its connection for the next request, over `http://` and `https://`, so
  a push, a fetch or a clone does not wait for a new one, with its TLS handshake, again and again. It keeps up to four for threads that share it, and a
  full server ends those that have said nothing since they came. Clients and servers of version 0.4 go on as before.
  A client says who it is (`User-Agent: chronograph/VERSION`), names the address of a redirection, which it does not follow, and
  refuses a compressed answer by the name of its encoding (#969).
- **Ctrl+C is never swallowed**: Python runs the handlers of signals while it finds out whether an argument is a mapping or a sequence and
  while it makes the text of an object. If a signal arrived just then, what the handler raised was printed and the call went on. The same
  holds for limits of distances in `chronograph.networkx`, for `SILENT` in SPARQL and for a connection that is being made (#986).
- **A push that did not go through says so**: if the connection for it broke before anything was sent, the next attempt could be refused because the
  ref was ahead, and the push reported success (#986).
- **The end of a process** waits for the checks of a server that are running. Before Python 3.14, a process that ended during one, or while a
  daemon thread was in an `https://` request, could abort (#968).
- **`serve --shapes` follows the change**: a push takes the time of what it changes, not that of the whole graph. `--shapes-import`, `--contexts`,
  `--format` and `--base` are there as for `merge`, a missing import is an error before the server listens, and each refusal is a line on the
  standard error. `clone`, `push`, `fetch`, `pull` and `repair` have `--cert` and `--key` for a server that asks who the client is; `verify --commit`,
  `gc --keep` and `log --after` take a ref, too; Ctrl+C ends a command without a traceback; and options for a URL are errors for a path.
  `merge --shapes` refuses snapshot files with weights or attributes of nodes, which are no RDF (#967).
- **`https://` for repositories**: `RemoteRepository` and the commands take `https://` URLs, so a server behind a proxy with TLS can be
  reached without a tunnel. In Python the connection is one of the `ssl` module, which checks the certificate and the name before
  anything is sent (`context=`, and `--ca-file FILE` for an authority of your own). In Rust, `RemoteRepository::with_connector` takes the
  connections of a `Connector`, with the TLS library of the application on top of a `TcpConnector`. The guide has configurations for nginx and Caddy
  ([guide](docs/semantics.md#a-proxy-with-tls-in-front-of-a-server), #957).
- **A server that checks what is pushed**: `Repository.serve(check=...)` asks a function before a ref moves, and `serve REPO --shapes FILE`
  takes only graphs that conform to SHACL shapes. Whoever pushes something else gets a `PushRejectedError` with the reason. In Rust it is
  `ServerOptions::with_check` ([guide](docs/semantics.md#a-server-that-checks-what-is-pushed), #957).
- **Repositories keep long histories in packs**: `Repository.pack` and `python -m chronograph pack` move commits from a file each into
  few files, and 64 or more commits that are stored or copied at once go there by themselves. 10,000 commits take 1.8 instead of
  41 MB, storing them at once 0.13 instead of 10 seconds, and `gc` 0.08 instead of 0.21
  ([measured](docs/performance.md#long-histories-in-packs)). Commit IDs, refs and all answers stay as they are, and others can
  read and write meanwhile. Versions before 0.5 cannot open a repository with a pack. `gc` writes a pack anew when a quarter of it is
  garbage (`GcReport.left_in_packs` says what stays for now), `verify` names damaged packs and `repair` replaces them
  (`VerifyReport.files`, `RepairReport.files`; [guide](docs/semantics.md#packs-for-long-histories), #896). A look for a commit is an error if
  a pack that may hold it cannot be read (Rust: `Repository::try_contains`, #965).
- **Repositories after a loss, on a full disk and under several accounts**: `repair` lists what is lost in pages and stores 64 commits
  or more as a pack, and no longer asks for one commit after the other. `gc` first deletes what needs no space and then writes packs anew
  one by one, so on a full disk it frees what it can before it fails. Who may store commits but not write into `packs` stores many of them as
  files, and gets no error. `verify` goes on past refs that are damaged themselves (`VerifyReport.damaged_refs`), and
  `verify(unreachable=True)` also reads the commits that no ref reaches, of which `gc` needs the young ones. `pack` goes on past files
  that it cannot delete (`PackReport.left`), and `GcReport.loose` says how many commits have a file of their own. `gc`, `repair` and `pack`
  take `progress=`, and the commands say in a terminal how far they are. A commit that was stored while a clock was ahead stays young only
  until it comes into a pack. `forget` drops what the handle knows of packs, too
  ([guide](docs/semantics.md#check-and-repair), #966).
- **Damage in one place costs nothing that is intact in another**: a wrong bit in the last bytes of a pack does not hide its commits, a repository that is open
  finds the intact copy of a commit in a pack that somebody has written since, and a directory in the place of a file is named by the error at once, and is no error
  if a pack has the commit (#985).
- **A history that is needed again while a collection deletes it** comes back at once, as one pack. The collection and the writers stored it commit
  by commit, each with a sync and several lists of all packs. For 71 commits that took a minute on a busy Windows machine, and whoever waited
  for the lock of the collection or of the ref gave up with a `RepositoryLockedError` (#1015).
- **Locks of killed processes, on Linux**: a process that was killed in the moment in which it took a lock left one without a holder, which
  nobody could take over. The holder is in the file now before the lock is there. The help of a command into a pipe that closes ends with
  status 0, and `verify --commit REF --unreachable` is an error of usage also if there is no such ref (#994).
- **Algorithms, fourth check**: when memory runs out, `simple_cycles`, `all_topological_sorts`, matrices, products, line graphs,
  complements and generators raise `LimitExceededError` instead of ending the process; in Rust, `simple_cycles` returns a `Result`.
  `weisfeiler_lehman_subgraph_hashes`, `biconnected_components` and the first question about a whole version, which puts its nodes in
  order, stop soon after their time is up. `find_cliques` with a limit that is not reached is no longer exponentially slower than without
  one. When `max_moves` ends Louvain or Leiden, the `ConvergenceError` has the communities so far as `best_communities` (#953).
- **A server ends each connection itself**: on Windows, a child process that was started during a request inherited its connection, and a client
  that reads to the end waited until that process ended.
- **Louvain and Leiden always come to an end**: with some small graphs, two moves that were equally good undid each other for ever, also with
  the default arguments. Louvain now compares gains as NetworkX 3.7 does, and where rounding is left, a level goes on only while its
  quality grows.
- **Two builds side by side**: `scripts/bench_versions.py` runs a hundred operations with two builds in turn and says which became slower or
  faster, and a workflow does it on GitHub for any two commits ([how](docs/performance.md#reproduce)).
- **Playground**: the engine runs in a worker. What takes longer than a moment has a name and a button to stop it, and the history is as
  before then. The six formats of RDF can be opened and saved (#832). Every index of the library and standing queries can follow a
  branch, the conflicts of a merge can be settled one by one, by a side or a value of your own, and half characters are refused where
  they are typed (#909).
- **Ontology Studio**: the engine runs in a worker, so a long computation can be stopped, and the history is restored. SPARQL
  queries can be watched like those in Cypher, *Over time* shows since when and until when each row of an answer was there, and
  documents in all six formats can be imported and exported (#833). SPARQL takes numbers and booleans as parameters, too. A watch can
  be stopped whatever language the editor has, and be replaced with one click. An import says what it has left out, and results
  with the severity `sh:Info` are no longer shown as violations (#907).
- **Servers and remote repositories, second check**: `python -m chronograph serve` completes its requests on SIGTERM, Ctrl+Break and
  when the console is closed, too, and not only on Ctrl+C. A client begins with the address that has answered before, so
  `http://localhost` is no longer slow on Windows. A push whose answer was lost succeeds if its commit has arrived, also when
  others have pushed since. A server that confirms another commit than the one sent is not believed. `Repository.log` takes
  `limit=` and lists the newest commits first then, without reading the rest (#865).
- **The core, second check**: `pagerank_index` reaches strict tolerances that it refused, the error about a deep attribute of a parallel
  edge names the limit of 30 levels, and `conflict.settle` takes integers up to `2**64 - 1` as the weight of a parallel edge. In Rust,
  `BigInt` and `Rational` follow width, sign and padding of a format for every size (#866).
- **Static algorithms, second check**: without `top_nodes`, the smallest node of each component is on top in
  `hopcroft_karp_matching` and `bipartite_vertex_cover`, as in `bipartite_sets`. `circulant_graph` takes any integer as an offset.
  `minimum_node_cut(s, a, a)` says that the nodes must differ. `adamic_adar_index` raises `InvalidValueError` for a pair `(u, u)`
  if `u` has a neighbor of degree 1, and gave `inf`. Empty sums are `0.0` and not `-0.0`. `simrank_similarity` needs memory for the
  nodes with edges only. `center` and `periphery` need fewer searches. `find_cliques`, `all_simple_paths` and
  `all_shortest_paths` raise `LimitExceededError` when there is no memory for the next answer (#827).
- **SPARQL, second check**: `DELETE WHERE` keeps the condition of an empty `GRAPH` block. A long string ends at the first three
  quotes. A named graph exists if it has a triple, not if some edge has its name. The arguments of an unknown function are
  checked for variables that are not grouped, and the variables of a `SERVICE SILENT` stay in scope. `EXISTS` makes no triple
  term that nests too deep (#808). `xsd:string` of a date or time gives the canonical text of its value, `SUBSTR` adds whole
  positions exactly, and only letters, digits and hyphens may follow `\p{Is` (#809).
- **`GROUP_CONCAT` takes strings only**, as `CONCAT` does: with a number or an IRI among the values it gives none. Write
  `GROUP_CONCAT(STR(?x))` ([why](docs/decisions.md), #809).
- **Dates**: `-0000` is the year zero, and every year of 64 bits is read. A larger one is a limit, not a wrong literal
  (`LimitExceededError` where its value is asked for) (#809).
- **Cypher, names**: after `DISTINCT` or an aggregation, comprehensions and quantifiers may contain a returned expression, and
  a local variable no longer hides that a value is not grouped. Unknown names in `SKIP` and `LIMIT` are errors. In
  `CREATE (a {x: 1, x: null})` the last value counts. `SET r += {}` in a multigraph is a `GraphKindError` like any other `SET`
  of such a relationship. The error of a `DELETE` or `SET a:Label` with several wrong rows is that of the first row (#823).
- **Standing Cypher queries** and `query_history` raise the errors that a fresh query raises for the properties of a pattern, also
  where a pattern returns to a node, and when the graph gets the last edge that a trail needs. A change of an attribute counts
  only for the kind of element that the query reads it from. The work of a query that is evaluated from scratch is counted,
  too (#814).
- **RDF, blank nodes**: a new blank node of an update or of `append_into` was lost if the graph had a node, not one of RDF,
  with an ID such as `_:new 1`. After a merge that left gaps in the numbers of equal blank nodes, an update or append closes
  those that concern its own blank nodes (#810).
- **RDF in Rust**: `Literal::from_ref` checks the parts of a `LiteralRef` and returns a `Result`. `CONSTRUCT` and `DESCRIBE`
  give `sparql::Assertion`s, whose objects may nest one level deeper than a term may. An `RdfView` no longer sorts all nodes for
  the first lookup by predicate. The work of a canonical form counts only what is hashed (#811).
- **New in 0.5 and corrected before its release**: which literals differ where `owl:differentFrom` has another name (#754);
  conflicts of greedy repairs are minimal, and a taxonomy has no terms of RDF, RDFS, OWL and XSD (#755); linear programs and
  flow networks beyond the limits of their positions are errors (#761); a merged snapshot file keeps the timestamp of the
  current one (#757). In JSON-LD, a relative base may have a colon in its path, compound literals keep their index, `null` and
  arrays in a `@set` are what they are outside, values between the nodes of `@included` are ignored, native integers beyond
  the range of a double stay strings (#812), and a mistake in `expand_context` is reported at the place that needs it (#774).
  RDF/XML reads the default attributes that an `<!ATTLIST>` in the document declares, keeps the text after an entity whose name
  is not ASCII, and gives blank nodes labels that no attribute has, however it is written; its XML literals are never nested too
  deep to be read again, and the errors of a document in UTF-16 have the offsets of its bytes (#813). In Datalog, relations of
  half a million facts and more no longer overflow in WebAssembly, `inserted_facts` and `deleted_facts` count the facts of
  aggregates, too, the smallest integer has a remainder by `-1`, a NaN comes after every other number whatever its sign, and a
  variable needs a letter after its underscore (#807). Standing SPARQL queries follow `FROM NAMED`, and two of them with other
  limits can be compared (#824).

## 0.4.0 — unreleased

The former non-goals, implemented where feasible ([decision 42](docs/decisions.md)); the README
lists the remaining limits and their reasons.

### Added

- **Node and edge attributes** ([semantics](docs/semantics.md#attributes);
  [decisions 43–45](docs/decisions.md)): typed property bags (`bool`, 64-bit `int`, `float`,
  `str`, lists, maps) versioned with the graph and shared between versions. Python:
  `add_node(id, attrs)`, `add_edge(u, v, weight, attrs)`, `set_node_attr` / `del_node_attr` /
  `update_node_attrs` / `set_node_attributes` and the edge equivalents; snapshot reads
  `node_attrs`, `node_attr`, `edge_attrs`, `edge_attr`, `nodes(data=True)`, `edges(data=True)`,
  `has_attributes`, `node_attr_history`, `edge_attr_history`; type aliases `cg.AttrValue` and
  `cg.AttrInput`. Rust: `Value`, `Attrs`, `Graph::set_node_attr(s)` and friends,
  `Snapshot::node_attrs` and friends, `AttributedEdge`, `AttrTarget`.
- Diffs carry `node_attr_changes` and `edge_attr_changes` (complete: attributes of added and
  removed elements are listed), so `inverse`, `then`, `apply_diff`, `merge` and `diff_by_content`
  cover attributes; merges combine attributes key by key. New conflict kinds `attribute`,
  `missing_attribute_target` and `attributes_in_use`, with `Conflict.key` and `Conflict.keys`.
- `AttributeNotFoundError` (`NotFoundError`, `KeyError`) and `DuplicateAttributeError`
  (`InvalidValueError`, `ValueError`); Rust `Error::AttributeNotFound` and
  `Error::DuplicateAttribute`.
- Snapshot format version 2 ([format](docs/format.md)) stores attributes and commit timestamps;
  content without either is still written as version 1 with an unchanged content digest.
- `from_edges` accepts `(u, v, weight, attrs)`; `from_networkx(..., attributes=True)` copies
  NetworkX attributes (NumPy values converted); `to_networkx` exports attributes and accepts
  `weight=None`.
- **Fractional and negative costs** ([library](docs/library.md#fractional-and-negative-costs)):
  16 functions read real-valued costs from an edge attribute (`weight="weight"`; edges without it
  cost their integer weight) — `dijkstra_path`, `dijkstra_path_length`, `single_source_dijkstra`,
  `single_source_dijkstra_path_length`, `multi_source_dijkstra_path_length`,
  `all_pairs_dijkstra_path_length`, `bellman_ford_path`, `bellman_ford_path_length`,
  `single_source_bellman_ford`, `single_source_bellman_ford_path_length`,
  `all_pairs_bellman_ford_path_length`, `negative_edge_cycle`, `find_negative_cycle`, `johnson`,
  `minimum_spanning_edges` and `maximum_spanning_edges` — checked against brute force and
  NetworkX. `NegativeCycleError` (`InvalidValueError`, `.cycle`; Rust `Error::NegativeCycle`).
- **Commit timestamps and time travel** ([semantics](docs/semantics.md#timestamps-and-time-travel);
  [decisions 46–47](docs/decisions.md)): `commit(message, *, timestamp=t)` and
  `merge(..., timestamp=t)` (Rust `Graph::commit_at`, `merge_at`) record a caller-supplied time
  that may not decrease along history; `Snapshot.timestamp`, `timeline()`, and `parent()`,
  `ancestor(version_id)` and `as_of(t)`, which rebuild earlier versions exactly from the deltas
  as those very versions. `VersionId` parses its display form (`FromStr`). Format version 2
  stores the timestamp.
- **Historical corrections** ([semantics](docs/semantics.md#corrections-rebase-amend-and-revert);
  [decision 48](docs/decisions.md)): `rebase(snapshot, onto)`, `amend(snapshot, version_id,
  changes, message)` and `revert(snapshot, version_id, message)` append new commits and keep the
  original history; `ReplayConflictError` (`MergeConflictError`, `.version_id`; Rust
  `Error::ReplayConflict`) names a commit that does not apply.
- **Temporal paths and time windows** ([library](docs/library.md#temporal-paths-and-time-windows)):
  edges carry contacts in a `time` attribute (a number or a list) with optional durations;
  `earliest_arrival_times`, `earliest_arrival_path`, `latest_departure_times`,
  `fastest_temporal_durations` and `shortest_temporal_distances` (total duration or hops) use the
  one-pass algorithms of Wu et al. (PVLDB 2014), exact for integer times; `time_window` restricts
  a graph to the contacts in `[start, end)`. Checked against enumeration of every journey.
- **Durable repositories shared by processes** ([semantics](docs/semantics.md#repositories);
  [format](docs/format.md#repositories); [decisions 49–52](docs/decisions.md)):
  `Snapshot.commit_id` (Rust `Snapshot::commit_id`, `CommitId`) is a content-addressed SHA-256
  of a version and its whole history, equal in every process. `Repository.init(path)` /
  `Repository(path)` store histories as verified, immutable objects with named refs:
  `store`, `load`, `log`, `is_ancestor`, `refs`, `get_ref`, `checkout`, compare-and-swap
  `update_ref`, `publish` (replays on a moved tip, so concurrent writers never lose updates),
  serializable `update(name, edit)`, the `transaction(name)` context manager, and replication
  with `push`, `fetch`, `pull` and `clone_to` (fast-forward only). Tested with concurrent
  threads and processes, corruption and stale locks. New errors `RepositoryError` (`OSError`),
  `RepositoryLockedError` (`TimeoutError`), `CommitNotFoundError`, `RefNotFoundError`,
  `RefConflictError` and `NotFastForwardError` (Rust `Error::Io`, `Locked`, `CommitNotFound`,
  `RefNotFound`, `RefConflict`, `NotFastForward` and `ErrorKind::Io`). Rust also gains
  `Graph::head` (the clean workspace's version).
- **Multigraphs** ([semantics](docs/semantics.md#multigraphs); [decision 53](docs/decisions.md)):
  `Graph(multigraph=True)` (Rust `Graph::new_multi`) holds any number of keyed parallel edges per
  pair with their own weights and attributes — `add_parallel_edge`, `set_parallel_edge`,
  `remove_parallel_edge`, `parallel_edges`, `parallel_edge`, `parallel_edge_count`,
  `parallel_edge_history` (Rust `ParallelEdge`, `ParallelState`). Indexes and the library run on
  the projection (one edge per pair, smallest weight); real-valued costs take the cheapest
  parallel edge and temporal paths use every parallel edge's contacts. Diffs, merges (key by
  key), `rebase`, `amend`, `revert`, histories, serialization (format flag bit 3), digests and
  repositories cover parallel edges. NetworkX `MultiGraph`/`MultiDiGraph` convert both ways and
  `from_edges(..., multigraph=True)` builds one. New errors `ParallelEdgeExistsError` and
  `ParallelEdgeNotFoundError` (Rust `ParallelEdgeExists`, `ParallelEdgeNotFound`,
  `RequiresSimpleGraph`, `RequiresMultigraph`). Tested against a model, a three-way model of
  300 random merges and NetworkX.
- **Graph query language** ([docs/query.md](docs/query.md); [decision 54](docs/decisions.md)):
  `cg.query(snapshot, text, params=None)` (Rust `query`, `QueryResult`) runs read-only queries in
  a subset of openCypher — `MATCH` patterns with labels, types, properties, directions and
  variable-length trails, `WHERE` with three-valued logic, `RETURN` with `DISTINCT`, aliases,
  grouping and the aggregates `count`, `sum`, `avg`, `min`, `max`, `collect`, `ORDER BY`, `SKIP`,
  `LIMIT`, `$parameters` and 35 functions. Labels and types map to the `label`/`labels` node
  attributes and the `type` edge attribute. `QuerySyntaxError` (`.position`; Rust
  `Error::QuerySyntax`). Checked against brute force on random graphs and NetworkX.
- **Incremental library measures** ([semantics](docs/semantics.md#incremental-pagerank-and-local-measures);
  [decision 55](docs/decisions.md)): `pagerank_index(snapshot, *, damping, tolerance)` (Rust
  `PageRankIndex`) keeps PageRank current along versions by signed residual push with an exact
  residual, folding teleport and dangling shifts in by an `O(1)` rescaling, so its L1 error stays
  within `tolerance`; `local_index(snapshot, function, *, radius)` (Rust `LocalIndex`) keeps any
  node-local function current by recomputing it only within `radius` hops of a change. Both move
  to any version of the lineage and share their per-node storage between versions. Checked along
  random branching histories against recomputation and NetworkX; the
  `pagerank_updates` example reports update work against builds.
- **WebAssembly and the browser Playground** ([docs/wasm.md](docs/wasm.md);
  [decision 56](docs/decisions.md)): the `chronograph-wasm` crate compiles the core to
  `wasm32-unknown-unknown` with no dependencies and no imports, behind one JSON request/response
  protocol (Rust `Session::handle`; exports `cg_input`, `cg_call`, `cg_output`): create, commit,
  merge, rebase, amend, revert, diff, history and time travel, queries, 162 library algorithms,
  38 generators, incremental indexes moved with `index_at`, and the snapshot format in base64.
  Values stay exact across JavaScript (`$int`, `$float` and `$map` tags; `BigInt` in the
  wrapper), requests are validated strictly (unknown fields are errors), edit lists commit all or
  nothing, and handles are never reused. `site/playground/chronograph.js` is a dependency-free
  ES-module wrapper, and the **Playground** on the documentation site is a browser application
  built on it: stage edits and commit, branch and merge on a commit graph, scrub through
  history, diff overlays, queries, the WebAssembly build's algorithms with visualizations, a live
  incremental index log, node and edge histories, and `.cgs` download and upload. Tested natively
  (protocol tests in `cargo test`) and on the real module under Node.js (`tests/wasm/smoke.mjs`)
  in a new CI job; the Pages workflow builds the module.
- **GPU kernels** ([docs/gpu.md](docs/gpu.md); [decision 57](docs/decisions.md)): the
  `chronograph-gpu` crate (a separate Cargo workspace) runs WGSL compute shaders through wgpu on
  Vulkan, DirectX 12 and Metal devices and on software Vulkan: `Gpu::upload(&snapshot)` copies
  the adjacency once, and `GpuGraph::bfs_levels`, `shortest_path_lengths` (exact; 32-bit bound
  checked), `connected_components` (exact) and `pagerank` (`f32` scores with exact 64-bit
  fixed-point sums) return the CPU functions' values and order. Tested against the CPU library on
  random graphs (Vulkan and DirectX 12 on an NVIDIA GTX 1650; Mesa lavapipe in a new CI job); the
  `gpu_bench` example, which checks every run against the CPU, measured 2.6–17× speedups on a
  1,000,000-node, 5,000,000-arc graph and 0.98–2.3× on a 20,000-node graph.
- Rust: `algorithms::compressed_adjacency(&snapshot)` (`CompressedAdjacency`) exposes the
  cached CSR arrays the library runs on (IDs, offsets, targets, weights, incoming rows).
- **Replication between machines over HTTP** ([semantics](docs/semantics.md#replication-over-http),
  [protocol](docs/format.md#replication-protocol); [decision 58](docs/decisions.md)):
  `Repository.serve(host, port, *, token)` (Rust `RepositoryServer::start`) serves a repository
  from background threads, and `RemoteRepository(url, *, token, timeout)` is accepted by
  `push`, `fetch`, `pull` and the new `Repository.clone_from(remote, path)` in place of a local
  repository (Rust: the sealed `Remote` trait). Transfers verify every object against its ID and
  against the listed history, list histories in pages and copy objects in batches (pushing 1,000
  commits over the loopback costs about as much as between two directories, 1.3 s; a request per
  commit was 3.9 times slower); the server checks a bearer token before reading any body and
  bounds connections, headers, lists and uploads, and clients retry a busy server or a broken
  connection (every request is idempotent). Concurrent pushes to one ref (threads,
  processes and remote clients together) never lose a commit. Uses only the standard library.
  `python -m chronograph serve PATH` runs a server from the shell (token from
  `CHRONOGRAPH_TOKEN`).
- **Incremental minimum spanning forest** (`SpanningForest`, `spanning_forest`; Rust and Python;
  [semantics](docs/semantics.md#analytics-indexes); [decision 61](docs/decisions.md); #9): keeps
  `minimum_spanning_forest` (same edges, weights, tie order and format) current across versions on
  persistent parent links. Inserted and cheaper edges replace the heaviest edge of their tree path
  (alternating climbs that cost the path length); with `policy="dynamic"`, removed and more
  expensive forest edges are replaced by the lightest edge crossing the cut, found by reading the
  smaller side. `edges()`, `edge_count`, `total_weight`, `in_forest(u, v)`; stats add `tree_steps`,
  `inserted_edges`, `removed_edges`, `swapped_edges` and `reconnected_edges`; updates beyond
  `max(4096, bound + 2m)` units of work rebuild with a reason. No polylogarithmic bound: on the
  standard benchmark graphs updates were 12.8–498× faster than fresh builds, except on the
  path-shaped forest of `chain` (insertions 1.45×, deletions 0.63× as most of them rebuild).
- **Incremental dominator trees** (`Dominators`, `dominators(snapshot, root, *, policy)`; Rust and
  Python; [decision 62](docs/decisions.md); #10): a persistent dominator-tree index that follows
  versions with `at()`. Insertions are incremental under both policies (the depth-based search of
  Georgiadis et al.; Lengauer–Tarjan on newly reachable parts); with `policy="dynamic"` removals
  recompute only the dominated subtrees they touch. Results always equal `dominator_tree`; `idom`,
  `dominates` (`O(log depth)`), `is_reachable`, `tree`, `reachable_count`, and `stats` with work
  counters and rebuild reasons. Unchanged tree entries are shared between versions. On the
  standard benchmark graphs insertions were 366–705× faster than fresh builds and on a
  control-flow workload 15.2× (deletions 4.42×); removals under the shallow trees of random graphs
  rebuild (0.99–1.03×), and insertions that make whole components reachable exceed the work budget
  (0.80×).
- Rust diagnostics: `Snapshot::storage_footprint` (`StorageFootprint`) counts the heap bytes of a
  version's graph storage that another version does not share, by kind of allocation;
  `chronograph-bench storage` reports them per retained branch ([decision 63](docs/decisions.md)).
- Benchmarks: `chronograph-bench indexes --index msf|dom` and the control-flow workload `cfg`;
  `scripts/bench_indexes.py` reports per-cohort rebuild counts and a deterministic work ratio
  (C/B: adjacency entries examined, parent links too for the spanning forest).
- **Resilience Lab** ([docs](docs/resilience-lab.md); #12): stratified rare-event samples (299
  strata of the event generator with exact probabilities and conditional draws), so that all 17
  projects show their value; illustrative annual rates per hazard kind and area with expected
  annual loss, standard errors, an exceedance curve and return levels on an independent sample;
  recovery over time along chains of branches followed with `at()` (lost pallet-days); planning
  on expected annual loss with exact screening, a lazy greedy and a branch-and-bound search that
  reports the greedy gap (10.2% at ¥150B in the reference run); critical lanes are those in every
  minimum cut; fragments derived from `Paths.diff`; an Annual tab on the page. Multicommodity
  flows need a linear program and are tracked in #257.
- Sixteen more mutation controls (35 in total) for the new features, three of them in the
  WebAssembly protocol, four more (39) for replication over HTTP, and thirteen more (52) for the
  spanning forest, the dominator trees, the update paths of #5 and #8 and the storage layout.

### Changed

- `SNAPSHOT_FORMAT_VERSION` is 2 (the newest version read and written; version 1 is still read
  and written for attribute-free content).
- Rust: `GraphDiff` has two more public fields, so struct literals need `..GraphDiff::default()`;
  `Conflict` and `Error` gained variants (both are `#[non_exhaustive]`); `ErrorKind` gained `Io`
  and is now `#[non_exhaustive]`.
- Python: `Diff(...)` accepts `node_attr_changes` and `edge_attr_changes`, its pickled form has
  seven lists, and `repr` lists the two new counts. `Conflict.base`, `ours` and `theirs` are typed
  `AttrValue | None` (they hold weights for edge conflicts as before).
- Rust: `Repository::push`, `fetch` and `pull` take any `R: Remote + ?Sized` (calls with a
  `&Repository` compile unchanged). `Repository::is_ancestor` reads object headers only.
- A push whose fast-forward races with another writer re-checks against the new tip and reports
  `NotFastForward` (it could fail with `RefConflict` before); pushing a ref that already points
  at the commit writes nothing.
- Rust: `Value` implements `Drop` (values of any depth are dropped without recursion), so moving
  fields out of a `Value` by pattern no longer compiles: match by reference and clone the `Arc`
  (#159). A version holds at most 2³² − 2 live nodes, the most a snapshot can store (#184).
  Snapshots and change sets with null parallel-edge attributes, which only an earlier bug could
  produce, are rejected (#17).
- WebAssembly protocol: argument names follow the Python API everywhere
  (`single_source_shortest_path_length` takes `node`, `havel_hakimi_graph` takes
  `degree_sequence`) (#44); `transitive_closure` is not reflexive by default, as in Python (#40);
  `create` rejects unknown options (#41); `release` checks every handle before releasing any
  (#43); every operation that returns a snapshot accepts `"digest": false` to skip the content
  digest (#53).
- Queries follow openCypher more closely: `IN`, `STARTS WITH`, `ENDS WITH`, `CONTAINS` and
  `IS NULL` bind tighter than comparisons (#47); duplicate `RETURN` column names are an error
  (#59); inequalities with NaN are false and list inequalities propagate null (#116, #117);
  `count(DISTINCT *)` is a syntax error, and unknown functions, misplaced `*` or `DISTINCT` and
  wrong argument counts are rejected before anything is matched (#163); a `\u` escape needs
  exactly four hexadecimal digits (#164). Without `ORDER BY`, `DISTINCT` or
  aggregation, a `LIMIT`ed query stops once its page is complete and evaluates `RETURN` only for
  the rows it returns, so an error in a row beyond the page is no longer raised (#187).
- Rust: `PageRankStats` reports the rebuild `reason` and is no longer `Copy` (#38);
  `RepositoryServer::drain` (Python `RepositoryServer.drain()`) waits for the requests in
  progress (#134).
- Python: `to_networkx` of a multigraph adds parallel edges as `(u, v, key, data)` records, so
  attributes named like `add_edge` arguments survive (#19); timestamps, `k` and `radius` out of
  range raise `LimitExceededError` (#173); the stubs mark classes that cannot be constructed
  directly (#62).
- Library: `min_cost_flow` rejects different capacities for the two directions of an undirected
  edge (#227); `normalized_cut_size` rejects a zero volume (#79); Tutte and chromatic polynomial
  coefficients that do not fit 128 bits raise `LimitExceededError` instead of wrapping (#140,
  #225). Asynchronous label propagation raises `ConvergenceError` instead of returning an
  unconverged partition (#190); non-finite resolutions and thresholds (#229), spiral resolutions
  without finite positions (#194) and unusable spring-layout `k` values (#250) are rejected;
  `bipartite_vertex_cover` and `bipartite_density` validate their matching and sides (#219, #217);
  weighted Kemeny constants require an irreducible walk (#235); generators check their sizes and
  domains (#178, #240) and `quotient_graph` weights that do not fit 64 bits raise
  `LimitExceededError` (#141); `pagerank` and `label_propagation` raise `InvalidValueError` for an
  iteration limit out of range and `TypeError` for non-numeric parameters, like `pagerank_index`.
- **Less memory per retained version** ([decision 63](docs/decisions.md); #11): node-trie leaves
  hold 8 entries instead of 32, and adjacency lists of more than 64 neighbours are lists of
  immutable blocks of 16–64 entries, so an edit copies the touched blocks and the block list
  instead of the whole list. Measured before and after on the same day: the graph storage a
  retained branch of 30 or 100 edits adds is 46–50% smaller (59–72% where edits touch hubs), and a
  retained sibling of the standard benchmark's shortest-path index 3.5–41% smaller; the base
  version holds 0.7–1.2% more live bytes, ingestion takes a median 3.7% longer and fresh builds
  2–5% longer, and updates that visit many nodes are slower (core numbers 6–53%, shortest-path
  local edits from 13% faster to 9% slower). Canonical bytes, content digests, commit IDs and all
  algorithm and index results are unchanged.
- **Shortest-path indexes** ([decision 59](docs/decisions.md); #5): an update switches to its dense
  working array after `max(256, bound / 16)` label writes, repeated writes included (previously
  4,096 distinct labels), and then continues in the same Dijkstra loop as a fresh build. Distances,
  paths and work counters are unchanged; `stats["densified"]` is set for more updates, and for
  densified updates `copied_blocks` counts only the label-trie nodes of the result. An edit that
  improves nearly every distance now breaks even with a fresh build (`chain` global 0.80 → 1.01×,
  `chain` decrease 0.91 → 1.08×, `grid` global 0.87 → 0.99×).
- **`StrongComponents`** ([decision 60](docs/decisions.md); #8): multi-node components keep a
  certificate (the out-tree and in-tree of the Tarjan run that found them) and boundary lists. A
  removed tree arc is replaced in `O(degree)` by an arc to or from a node closer to the root
  (`stats["tree_repairs"]`, new); bypass searches run only when no such arc exists. Ordered
  searches cross components through their boundary lists; arcs across a quarter of the
  topological order are processed first with a budget of a sixty-fourth of the graph; a back arc
  out of a source component or into a sink moves that end without a search. The certificates take
  24 bytes per member of a multi-node component. Results are unchanged; ring deletions 0.63 →
  4.33× and insertions on `components` 0.75 → 77.9× a fresh build, `chain` insertions 0.65 → 0.95×
  (every update still rebuilds, sooner).
- **`MaxFlow`** (#8): a previous flow of 0 gets a short search from the new arcs; once the sink is
  reachable or that budget is spent, the update solves from zero and reports a rebuild with that
  reason instead of an incremental update (0.92 → 0.99× on the zero-flow cohort).

### Fixed

A review of the whole repository by six independent reviewers filed 243 issues (label `review`).
Each fix below has its own commit (`Fixes #N`) and, except for documentation, a regression test
that fails without it.

- **Core engine.** Attribute depth is checked before descending and deep values are dropped
  iteratively (#159); batch IDs are converted before the symbol table is locked (#160); node
  batches report the first invalid ID in input order (#15); merges report every independent
  conflict of a node or edge (#16); null parallel-edge attributes are rejected (#17); rebuilt
  ancestors restore their own storage bounds (#68); failed attributed additions no longer consume
  IDs (#69); duplicate positions in edge batches keep their full width (#197);
  `CommitChanges::attrs` is sorted by public IDs as documented (#161). Removed quadratic or
  wasteful work: edge-attribute buckets are rebuilt once per batch, removal and decode (#83), undo
  rebuilds each touched bucket once (#84), empty versions build tries densely only for dense
  batches (#85), composite edits stage in a fresh pending set (#86), multigraph counts and keyed
  lookups no longer list edges (#130), writes of an unchanged value keep maps shared (#183),
  emptied trie pages are freed (#185), ancestry and one-sided history walks allocate only what
  they use (#195), the visitors are allocation-free (#158), and new trie roots are counted
  (#131). Documentation: inversion and composition under three-way replay (#70), the version-2
  rule for multigraphs and the decoding order (#108), the scope of `ChronographError` and the
  complete error table (#109), the stability page for 0.4 (#107), commit and history costs (#196);
  tests: the directed diff history (#71) and a format-version-2 corruption sweep (#133).
- **WebAssembly.** Integers outside JavaScript's safe range travel as exact `$int` tags (#28),
  integral floats stay floats when a diff is replayed (#29), `$map` escapes are unwrapped in every
  dictionary position (#30), and unsigned radius and cutoff arguments accept values above
  `i128::MAX` (#42); commits without edits reuse their parent's digest (#53).
- **Playground and site.** Timestamps, weights and distances stay exact (`BigInt`) in forms,
  overlays and tables (#112, #113, #124); results are drawn only on the version that produced
  them (#115); edge keys cannot collide whatever the node IDs contain (#151); attribute edits
  target the selected element even when IDs contain arrows (#153); branching from an operator
  result (#114), reopening released results (#125) and comparing unrelated branches (#168) work;
  the Resilience Lab's hazard filters update the selection, map and URL together (#152); the site
  build refuses missing or stale inputs (#245) and ships the license and third-party notices of
  the published JavaScript and WebAssembly (#248); the Playground introduction describes the
  WebAssembly build's algorithms (#255).
- **GPU.** PageRank sums incoming contributions in 64-bit fixed point, so high-indegree vertices
  are as accurate as the others (#88); `gpu_bench` rejects impossible sizes (#89) and fails when a
  timed run disagrees with the CPU (#90); without an adapter the GPU tests report themselves as
  ignored instead of passed (#87).
- **Incremental indexes.** PageRankIndex: the uniform component is derived from the mass identity
  and the error certificate covers it and the rounding error, so deleting a self-loop no longer
  certifies a wrong score (#26); self-loops are pushed in closed form with guards for damping
  near 1 (#37); work is ordered by ID, so scores do not depend on update history (#27); rebuilds
  report their reason and the attempted work (#38, #137); `touched_nodes` counts each node once
  (#39). LocalIndex stops when the frontier is empty, whatever the radius (#25). Shortest-path
  witnesses no longer depend on interning order (#72). Work accounting and bounds: triangle builds
  intersect forward lists only (#73), the strong-components rebuild rule compares with live nodes
  (#74), reconnection searches and removed-node checks charge everything they scan (#75, #181),
  budgets count only examined entries (#180), blocking-flow searches count their scans (#138),
  copied blocks include new nodes (#136), flow repairs cancel all affected pairs before balancing
  (#95), cut sides and core levels are persistent and shared between versions (#96, #204). The
  property campaign also advances every index after successful merges (#203). Documentation: no
  claim that a warm start beats a fresh solve (#94), the exact fallback rules (#179), triangle
  query costs (#202) and the performance findings, scoped to the stored measurements (#182).
- **Algorithm library (part A).** Exact or overflow-checked arithmetic where results were silently
  wrong: Bellman–Ford, Johnson and Dijkstra on real costs (#21, #22, #24), temporal arrivals
  (#36), betweenness path counts (#48), Katz normalization (#49), assortativity (#51), personalized
  PageRank (#67), node2vec biases (#65), sweep cuts (#66), minimum-cost flow (#91), spanning-tree
  counts (#128), chromatic and Tutte polynomials (#140, #225). Ties and correctness: Voronoi cells
  and k shortest paths break ties by ID (#13, #14), Kruskal treats `-0.0` as `0.0` (#35), Brandes
  counts zero-weight paths (#50), cut sizes count each edge once (#77), maximal independent sets
  exclude self-loops (#104), reported cycles use real arcs (#110), directed 2-opt starts at three
  nodes (#127), the assignment solver terminates (#139). Panics and hangs: walk buffers are checked
  (#64), approximate personalized PageRank rejects `1 − α == 1` and bounds its pushes (#63), Python
  dictionaries are snapshotted before conversion (#78). Validation: eccentricity of one node (#23),
  empty graphs (#93, #251), Steiner methods (#249), capacities (#227), zero volumes (#79),
  Christofides distances (#218), size guards before allocation (#126). Removed quadratic work in
  temporal settling (#34), assortativity (#52), d-separation (#111), simple paths (#226), lowest
  common ancestors (#252) and Mehlhorn's Steiner trees (#253).
- **Algorithm library (part B).** Numerical robustness: resistance distances by subtraction-free
  elimination (#147), Laplacian diagonals summed from the off-diagonal entries (#148),
  cancellation-free matrix exponentials for communicability (#149), exact Kernighan–Lin gains
  (#191). Correctness: operators that map nodes one to one keep real costs and temporal contacts
  (#150), quotient-graph weights are checked (#141), rewiring counts every draw and rejects
  degenerate small-world inputs (#174), swaps never merge two self-loops (#176), tiny probabilities
  are skipped geometrically and exactly (#175), geometric graphs use grid cells at least as wide as
  the radius (#177), Leiden communities are connected (#237), the all-zero modularity rule comes
  before `best_n=1` (#239), spring layouts use each arc's own weight (#193) and validate `k`
  (#250), shell layouts resolve their membership first (#238), spirals reject resolutions without
  finite positions (#194), bipartite helpers validate sides and matchings (#217, #219), weighted
  Kemeny constants require irreducible walks (#235), label propagation reports non-convergence
  (#190), non-finite resolutions are rejected (#229), generators check sizes and domains (#178,
  #240). Removed quadratic work in common-neighbor centrality (#92), onion layers (#105), trusses
  (#106), bounded simple cycles (#142), planarity (#192) and isomorphism (#236). Python: mapping
  arguments accept any mapping (#76), iterable generator arguments are consumed once (#215),
  `simrank_similarity` has a target-only overload (#216), the analytics wrappers validate their
  iteration limits and parameter types; tests: directed Euler circuits are checked in order
  (#228); documentation: costs (#241), weight conventions, the PageRank index and dominators
  (#242).
- **Repositories, replication and queries.** Repositories sync directories on POSIX and report
  failures (#80), keep one lineage per history (#81), resolve relative paths once (#82), write
  nothing for an untouched transaction (#97), use the lock timeout while cloning (#101), remove
  empty ref directories (#102), never delete another writer's temporary file (#103), report a
  decreasing stored timestamp as corrupt data (#155) and release the interpreter while checking
  membership (#156). Replication retries replies cut off inside a line (#129) and reports
  malformed replies as I/O errors (#132); the command-line server drains requests on Ctrl+C
  (#134). Queries: exact comparisons at the 64-bit limits (#45), empty `range()` for a step away
  from the end (#46), 64-bit `SKIP`, `LIMIT` and hop bounds on every target (#57), neighbors in
  ID order for undirected patterns (#58), aggregates that read only grouping keys (#60), exact
  integer `sum` and `avg` (#118), missing parameters reported even when nothing matches (#119),
  implicit column names without comments (#162), linear variable-length trails (#186) and one
  search for all `MATCH` clauses (#187). Documentation: SECURITY.md for 0.4 (#135), which loads
  read the disk (#154), protocol error kinds and limits (#157), query integers and conversions
  (#188), replication batches (#189).
- **Python bindings and packaging.** `from_edges` keeps false-valued attribute mappings (#31),
  reports duplicates the same way across chunks (#146), streams its input and copies attributes
  (#198); interop compares `str`-subclass IDs by value (#201), stops at the nesting limit (#32),
  rejects non-string keys after skipping `None` values (#33), converts NumPy scalars inside object
  arrays and with `weight=None` (#121, #206) and exports multigraph attributes named like
  `add_edge` arguments (#19). Diff pickles keep NaN payloads (#200) and diff operations run without
  the interpreter (#143). LocalIndex copies itself (#18), is traversed by the garbage collector
  (#20), checks its function (#120) and the nesting of its results (#122). Errors keep the
  documented hierarchy for huge negative weights (#54), batch order (#56), invalid UTF-8
  membership checks (#205), out-of-range sizes and timestamps (#173) and edge-attribute keys
  (#207); `from_bytes` accepts any bytes-like object (#55). Stubs and typing: `parallel_edges`
  overloads (#61), non-constructible classes (#62), `from_networkx` node-ID callbacks (#199),
  `get_type_hints(Conflict)` (#208). Tests and packaging: the interpreter-release probe cannot hang
  (#144), the NumPy path is tested on one interpreter (#145), evidence fingerprints include the
  shipped metadata (#171). Resilience Lab: the reported sample counts (#98), lanes crossing a
  typhoon band (#99), replayed outages (#100), zero counts (#123) and the held-out results and
  recomputation in its documentation (#169). Documentation: keyword names, content equality and
  diff costs (#170), the fresh-build equality promise (#172), serialized `Graph` calls (#209).
- **Benchmarks, verification and CI.** Reports refuse missing verification, mismatched plans,
  failed repetitions, zero measured repetitions, NaN scores, infeasible results and failed child
  processes (#210, #214, #223, #231, #234, #243, #244); the memory pilot estimates the requested
  sibling count (#211), graphs have the declared edge counts (#212), scenarios the declared edits
  (#213), retained bytes exclude harness records (#220), the process peak covers every cohort
  (#221), materialization does the same work for every method (#222), Python results are freed at
  their drop phase (#224). `scripts/verify.py` reports steps without executed tests or expected
  counts as INCOMPLETE (#230), inventories and audits all three workspaces (#232) and accepts only
  known permissive licenses (#233); CI builds the free-threaded 3.14 and Linux arm64 wheels it
  promised (#167). Documentation: the FAQ for 0.4 (#165), content-based deduplication and
  reachability-aware what-if ranking in the recipes (#246, #247), the WebAssembly smoke test
  (#254); the extension example keeps one shared histogram (#166).
- **Found while merging the review fixes.** The dist profile requests GIL-enabled 3.14+
  interpreters explicitly (`3.15+gil`) and checks each venv's build: uv had answered the CPython
  3.15 legs with the free-threaded 3.15t it installed for the abi3t build, so GIL-enabled 3.15
  went untested on Linux and Windows. Built wheels and the sdist are installed with `--no-cache`
  and the installed files are compared with the artifact byte for byte: uv had installed its
  cached copy of an earlier wheel with the same file name, so local runs could test stale files
  (CI jobs run without a uv cache). The suite's GIL-release check may skip on free-threaded
  builds only; the GPU step accepts the test harness's own no-adapter report (all kernel tests
  ignored, with the reason); the thread test repeats an operation until the other thread runs or
  5 s pass, with a control that GIL-holding Python code never lets it in; the subnormal check of
  the betweenness counts no longer depends on `powi` (0.0 on Linux and macOS); public docs no
  longer link private helpers (`rustdoc -D warnings`).

## 0.3.0 — unreleased

Features selected from a survey of recent graph research; see [docs/research.md](docs/research.md)
for the sources and for what was deferred or rejected.

### Licensing and names

- **Licensed under MIT OR Apache-2.0** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE);
  [decision 36](docs/decisions.md)). Every Cargo manifest declares it; the wheels and the sdist
  carry PEP 639 metadata (`License-Expression`) and the license files, plus
  [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) for the Rust code compiled into the extension
  (generated from Cargo.lock by `scripts/third_party_notices.py`; the quick profile fails when it is
  stale).
- **Registry names decided** ([decision 37](docs/decisions.md)): `chronograph-vg` on PyPI (import
  name `chronograph`) and `chronograph-core` on crates.io. Nothing is published yet.

### Added

- **Algorithm library** ([docs/library.md](docs/library.md); [decisions 38–41](docs/decisions.md)):
  `chronograph.algorithms` (Rust `chronograph_core::algorithms`) adds more than 300 static
  algorithms in the spirit of NetworkX on any snapshot — traversal, shortest paths (A*, Yen,
  Floyd–Warshall, Voronoi cells), distance measures, components, centralities, clustering, link
  prediction, assortativity, DAGs and d-separation, cycles and Euler paths, spanning trees and
  arborescences, Steiner trees, matchings (blossom), bipartite graphs and assignment, cliques,
  coloring, covers, k-cores and trusses, densest subgraphs, flows, cuts and connectivity,
  communities (Louvain, Leiden, greedy modularity, label propagation, k-clique, Girvan–Newman,
  Kernighan–Lin), isomorphism and Weisfeiler–Lehman hashing, spectral measures and resistance
  distances, triadic census and structural holes, node classification, personalized PageRank,
  DeepWalk and node2vec walks, approximate personalized PageRank and PageRank-Nibble, chordal
  graphs and tree decompositions, traveling salesman tours, Hamiltonian paths, tournaments,
  feedback arc sets, Tutte and chromatic polynomials, HyperANF, planarity with embeddings and
  Kuratowski subgraphs, layouts, graph operators and products, degree-preserving rewiring and
  small-world coefficients. Results are deterministic (ID order, ties by ID, explicit seeds) and
  are checked against NetworkX's pure-Python implementations, brute force and exact linear
  algebra. `chronograph.generators` adds 40 classic, named and seeded random graphs.
- **`CHRONOGRAPH_NUM_THREADS`** caps the worker threads of the library's closeness, harmonic and
  betweenness centralities (results do not depend on the thread count).
- **`NotConnectedError`** (`InvalidValueError`, `ValueError`) for measures that need a connected
  graph and **`ConvergenceError`** (`ChronographError`, `RuntimeError`, `.iterations`) for
  iterations that miss their tolerance.
- **`shortest_path(..., weighted=False)`** counts hops.
- **Strongly connected components index** (`StrongComponents`, Python `strong_components`):
  persistent, maintained across versions with the ordered searches of Pearce–Kelly / Haeupler et
  al. (topological label intervals, label pooling) for insertions and bounded bypass searches plus
  local Tarjan for removals (dynamic policy). Queries: `strongly_connected`, `component_size`,
  `reaches` (exact reachability), `is_acyclic`, `components`, `component_count`.
- **Triangle index** (`Triangles`, `triangles`): per-node triangle counts, `clustering`,
  `average_clustering`, `transitivity`; exact per-edge updates.
- **Core-number index** (`CoreNumbers`, `core_numbers`): k-core decomposition maintained with the
  order-based algorithm of Zhang et al. (ICDE 2017) over a persistent k-order; `core_number`,
  `degeneracy`, `k_core`, `k_core_size`.
- **Maximum-flow index** (`MaxFlow`, `max_flow`): flow value and the canonical (minimal) minimum
  cut, warm-started from the previous flow, with cut reuse for insertions and flow repair for
  lowered capacities (dynamic policy); `SinkMissingError` (Rust `Error::SinkMissing`).
- **Static algorithms:** `bridges`, `articulation_points`, `dominator_tree` (Lengauer–Tarjan);
  `pagerank` and `label_propagation` with the LDBC Graphalytics definitions and bit-identical
  results for identical content.
- **Change-set algebra and content identity:** `Diff.inverse()`, `Diff.then(other, *, directed)`
  (checked composition), `diff_by_content` (any two snapshots of one graph kind, across lineages),
  `Snapshot.content_digest()` (SHA-256 of a documented canonical encoding,
  [format](docs/format.md#content-digest)), `Snapshot.node_history` / `edge_history`.
- Rust errors `InvalidArgument`, `IncompatibleDiffs`, `DirectednessMismatch`, `SinkMissing`.
- Benchmark command `chronograph-bench indexes` and `scripts/bench_indexes.py`: fresh build against
  incremental `at()` for the four new indexes, every incremental result verified.
- Measured on the standard profile (50,000 vertices, about 300,000 edges, 30-edit branches;
  runs `indexes-standard-20261221` and `indexes-standard-flow-20261221b` in
  [docs/performance.md](docs/performance.md#analytics-indexes-03)): advancing an index was 177–957×
  faster than a fresh build for triangles, 17.6–88.8× for core numbers, 5,362–38,578× for
  maximum-flow insertions on four workloads, 482–713× for strong-component insertions on three
  workloads and 2.4–850× for their deletions on four; four adverse cells measure 0.64–0.89×.
- `scripts/bench_library.py`: 22 algorithm-library functions against NetworkX on the same graphs,
  results verified before timing, default and single-thread runs. Run `library-standard-20261221`
  ([docs/performance.md](docs/performance.md#algorithm-library-against-networkx-03)): 3.1–152×
  faster than NetworkX 3.7 on graphs of 200–20,000 nodes.
- Verification: oracles for every new feature (definitions on map models, Edmonds–Karp,
  NetworkX), invariant tests of the SCC labels, the k-order and flow feasibility after every step
  of random histories, the property campaign extended to the new indexes, 19 mutation controls
  (11 in 0.2).
- **Resilience Lab** ([docs/resilience-lab.md](docs/resilience-lab.md),
  [`examples/resilience_lab`](examples/resilience_lab/)): an end-to-end application on the public
  API. A synthetic national supply network (1,282 delivery points, two layers in lockstep) is
  assessed against 2,000 simulated hazards, each applied as a branch and evaluated by moving
  maximum-flow, shortest-path and connectivity indexes with `at()`; quarterly history as commits,
  investment planning with three-way merges (exclusive alternatives conflict), structural single
  points of failure, a content-digest outcome cache, and spot checks against recomputation. An
  interactive page on the documentation site replays any event (`scripts/resilience_data.py`
  generates its data in the Pages build).

## 0.2.0 — unreleased

### Added

- **Update policies.** `UpdatePolicy::Dynamic` (Python `policy="dynamic"`) repairs node and edge
  removals and weight increases incrementally for shortest paths (affected-region invalidation
  and re-seeding, rebuild with a reason when more than half of the reachable labels are affected)
  and for connectivity (bounded bidirectional reconnection search). The default stays
  `Conservative` (the 0.1 behaviour); `with_policy` switches an index in `O(1)`.
- **Reverse shortest paths** (`Direction::Reverse`, `direction="reverse"`): distances to a target.
- **Weak connectivity** of directed graphs (`weak=True`); `components()`, `component_size()`.
- Index exports: `distances()`, `tree()`, `reachable_count`; new stats `invalidated_labels`,
  `densified`, `removed_nodes`, `verified_removals`.
- **Merges and change sets:** `merge(ours, theirs)`, `Graph.apply_diff(diff)` (cherry-pick,
  revert) with three-way conflict detection (`MergeConflictError.conflicts`, Rust
  `Error::MergeConflict(Vec<Conflict>)`), `diff_since_common_ancestor`, a `Diff` constructor.
- **Lineage queries:** `Snapshot.history()`, `is_ancestor_of`, `common_ancestor`.
- **Structure algorithms:** `strongly_connected_components`, `topological_sort` (lexicographically
  smallest; `NotAcyclicError.cycle`), `minimum_spanning_forest` (unique by tie order).
- **Persistence:** canonical, versioned, checksummed snapshot encoding (`to_bytes`, `from_bytes`,
  [format v1](docs/format.md)), atomic `save` / `load`, pickling of snapshots and diffs,
  `copy` / `deepcopy` of immutable objects.
- **Batch edits:** `remove_nodes`, `remove_edges`, `set_weights` (atomic, first error in input
  order); `Snapshot.in_degree`.
- **Python:** exception hierarchy (`ChronographError` plus specific subclasses that keep the 0.1
  built-in bases), `from_edges`, `from_networkx`, `to_networkx`, `len()` / `in` / iteration on
  graphs and snapshots, precise stubs checked with `mypy.stubtest`.
- **Platforms:** CPython 3.14 and 3.15, free-threaded CPython 3.14t and 3.15t (the extension runs
  without the GIL), Linux arm64; wheel families `cp311-abi3`, `cp314-cp314t`, `cp315-abi3.abi3t`.
- Documentation: Python API reference, recipes, format specification, stability policy; every
  documentation example runs in the test suite.
- Verification and tooling: the property campaign covers dynamic updates, reverse indexes, weak
  connectivity, serialization and merges; 11 mutation controls (5 in 0.1); `mypy.stubtest` of the
  extension module; documentation examples and links are tested. Benchmarks take `--policy`
  (`scripts/bench.py`, `scripts/bench_python.py`), Python reports print a matched NetworkX
  comparison, and `bench_report.py --compare` adds before/after one-time costs.

### Changed

- `Graph` methods are serialized by an internal lock: concurrent calls from several threads no
  longer raise `RuntimeError: Already borrowed`.
- Faster bulk ingestion (single-lock ID resolution, radix-sort duplicate detection, counting-sort
  bucket planning): ingesting the standard benchmark graphs (50,000 nodes, 300,000 arcs) is
  1.8–2.0× faster than in 0.1 (directed `ring`: 93.7 → 46.9 ms; runs `standard-20261220-opt` →
  `standard-20261221` in [docs/performance.md](docs/performance.md)); through Python 142–145 →
  98 ms; at 1,000,000 nodes and 10,000,000 arcs 6.0 → 2.8–3.0 s.
- Large index updates continue on a dense working array and re-share unchanged label blocks: on
  the cohorts where one edit improves almost every distance, the incremental update went from
  1.6–2.3× to 1.1–1.2× slower than a fresh build (B/C 0.43–0.63 → 0.81–0.91).
- Error messages: `RequiresUndirected` no longer mentions connectivity only; `NodeNotFoundError`
  and `EdgeNotFoundError` print `node 'x' not found` instead of the bare key.

### Breaking

- Rust: `SsspStats` and `ConnectivityStats` are `#[non_exhaustive]` (they gained fields);
  `Error` gained variants (it already was `#[non_exhaustive]`).
- Python: exceptions are now subclasses of the 0.1 built-in classes (code catching `KeyError`,
  `ValueError` or `OverflowError` is unaffected); `repr()` of `Paths` and `Components` shows the
  policy and direction.

## 0.1.0 — unreleased

First implementation (not published to any package index).

- Persistent versioned graphs: directed/undirected simple graphs, isolated nodes, self-loops,
  exact `u64` weights, mutable workspaces, immutable snapshots, `O(1)` branching, normalized commit
  deltas, iterative drop of long histories.
- Structural diffs between any two versions of a lineage via path-delta composition.
- BFS, iterative DFS, Dijkstra with a deterministic tie policy, single-pair shortest paths.
- Persistent single-source shortest paths with incremental advancement for insertion/decrease-only
  histories and recorded rebuilds otherwise; distance diffs; work counters.
- Persistent union-find connectivity for undirected graphs with incremental unions.
- Public Rust extension surface (`IncrementalAlgorithm`, `Index`, `DeltaPath`) and an external
  example crate.
- Python bindings (PyO3 0.30, abi3 for CPython 3.11–3.13) with typing stubs, atomic batch imports
  and GIL release for long native work.
- Verification driver (`scripts/verify.py`), property campaign, stress subprocesses, mutation
  controls, benchmark harness and report generator, CI workflows, documentation site.
