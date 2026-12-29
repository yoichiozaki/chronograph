# Research survey and decisions

Before 0.3 we surveyed recent graph research (mostly 2019–2026, plus the classic results it
builds on) for features that fit Chronograph. This page records what was examined, what was
adopted and why the rest was deferred or rejected. Every reference below was checked against its
arXiv or publisher page; the selection was made against the library's contract, not against
novelty.

## Selection criteria

A result was adopted only if it allows all of the following:

1. **Exact answers.** An incremental result must equal a fresh build on the same version (the
   property campaign and the oracle tests check exactly that). Approximation algorithms, however
   good, would break that contract.
2. **Versioned and persistent.** Index state must live in persistent structures shared between
   versions, updates must cost in proportion to the change, and every update needs an honest
   fallback: a rebuild with a recorded reason when the incremental work would cost more.
3. **Deterministic.** Results depend only on content (and, for incremental internals, on the
   sequence of versions), never on hash order, threads or randomness.
4. **Practical constants on one machine,** in safe Rust without new dependencies, and testable
   against independent oracles (definitions on map models, Edmonds–Karp, NetworkX).

## Adopted in 0.3

| Feature | Research basis | How it is used here | Evidence |
|---|---|---|---|
| Incremental strongly connected components (`StrongComponents`) | Ordered two-way search for incremental cycle detection and strong components: Pearce–Kelly [1], Haeupler et al. [2]; asymptotically better methods surveyed [3–6]; certificates (in/out trees per component) for decremental maintenance after Bernstein, Probst and Wulff-Nilsen [7] | Tarjan's algorithm [21] for builds; topological label intervals on a persistent union-find; label pooling keeps the order valid; a back arc out of a source component or into a sink moves that end without a search; ordered searches cross components through persistent boundary lists; dynamic removals repair the build's out- and in-trees locally, with bounded bypass searches as the fallback and local Tarjan with sub-intervals for splits; budgets with rebuild reasons, a smaller one for arcs across a wide label interval | `tests/strong_components.rs`, invariant tests in `src/tests.rs`, property campaign, mutation controls 12–13 and 40–43, [benchmark](performance.md#analytics-indexes-03) |
| Order-based core maintenance (`CoreNumbers`) | k-order with OrderInsert / OrderRemoval of Zhang, Yu, Zhang and Qin [8]; "only level-`K` nodes change by one" and traversal removal of Sarıyüce et al. [9, 10] and Li, Yu and Mao [11]; smallest-last peeling [12] for the "small `deg⁺` first" order | Persistent k-order (per-level linked lists with gap labels, `deg⁺` per node); insertions jump through the order with a heap, removals move dropped nodes to the end of the lower level | k-order invariant test after every step of random histories, `tests/triangles_cores.rs`, property campaign, mutation control 15, benchmark |
| Incremental triangle counts and clustering (`Triangles`) | Degree-ordered forward algorithm [14, 15] for builds; per-edge common-neighbor updates, the exact baseline of the dynamic counting literature [16, 17] | Batches processed one edge at a time against the intermediate graph, so triangles formed by several new edges count once | `tests/triangles_cores.rs`, property campaign, mutation control 14, benchmark |
| Incremental maximum flow and minimal minimum cut (`MaxFlow`) | Dinic's algorithm [18]; reuse of the previous solution's search trees in dynamic graph cuts, Kohli and Torr [19]; incremental BFS flow (IBFS) surveyed [20] | Warm start from the previous flow; insertions that do not cross the old cut are proved locally (`reused_cut`); a zero flow, with nothing to continue from, is solved from zero after a short search; dynamic repairs of lowered capacities | flow invariant test in `src/tests.rs`, `tests/max_flow.rs` (Edmonds–Karp oracle), mutation controls 16–17 and 44, benchmark |
| Bridges, articulation points, dominator trees | Hopcroft–Tarjan low links [22]; Lengauer–Tarjan [23] | Static, iterative (no recursion), deterministic | `tests/resilience.rs` against the definitions |
| PageRank and label propagation (CDLP) | LDBC Graphalytics definitions [24], following Page et al. [25] and Raghavan et al. [26] | Batch computations with a fixed summation order: bit-identical results for identical content | `tests/analytics.rs`, `tests/python/test_research.py` (formula oracles, NetworkX) |
| Change-set algebra, content diffs, content digests, element histories | Changes as first-class algebraic objects with inverses and composition, as in DBSP [27]; content addressing as in versioned stores | `Diff.inverse`, `Diff.then`, `diff_by_content`, `content_digest` (SHA-256 of a canonical encoding), `node_history` / `edge_history` | `tests/change_sets.rs`, `tests/python/test_change_sets.py` (digest recomputed with `hashlib`), mutation controls 18–19 |

## Evaluated and deferred

These fit the contract but need more design than one release allows; they are candidates for
later versions.

| Idea | Why it is attractive | Why not yet |
|---|---|---|
| Full certificate-based decremental SCC (re-rooting and peeling, near-linear total time [7]) | The local tree repairs adopted for `StrongComponents` leave two adverse removal cases: a removal that splits a few nodes off a component holding most of the graph rebuilds, and a tree arc with no replacement closer to the root falls back to a bypass search | Peeling nodes off a component would detach them from a union-find root, which the persistent forest cannot do without rewriting the component; re-rooting a tree needs new levels for whole subtrees |
| Batch-dynamic minimum spanning forest with dynamic trees [28] | Polylogarithmic work per changed edge, also in batches | `SpanningForest` ([decision 61](decisions.md)) maintains the forest exactly with persistent parent links instead: the cycle rule climbs tree paths, the cut rule reads the smaller side of a cut, both budgeted with a rebuild fallback. Persistent dynamic trees (link-cut or Euler-tour trees) would bound long paths and large cut sides, but their amortized bounds do not survive branching |
| Distance labelings (pruned landmark labeling [30], batch-dynamic hub labels [31]) | Fast exact point-to-point queries | Preprocessing per version and label sizes that conflict with cheap branching |

## Adopted in 0.4

Earlier releases listed these as non-goals; they were scope decisions, not impossibilities, and
0.4 adds them as opt-in features without changing the existing contracts
([decision 42](decisions.md)).

| Idea | How |
|---|---|
| Durable, queryable version archives (temporal graph databases such as AeonG [37]) | [Repositories](semantics.md#repositories) store whole histories as verified, content-addressed objects with stable commit IDs, shared by processes and replicated with push, fetch, pull and clone, between directories or [machines over HTTP](semantics.md#replication-over-http); [time travel](semantics.md#timestamps-and-time-travel) rebuilds any ancestor exactly |
| Graph query languages (ISO GQL [46], SQL/PGQ [47]) | A read-only [openCypher subset](query.md) evaluated on any snapshot (so the same query on an older version is time travel) |
| Dynamic PageRank [41, 42, 43] | `PageRankIndex` maintains PageRank by signed residual push with a proven L1 error bound, deterministically; Monte-Carlo maintenance stays rejected (randomized results) |
| Chunked persistent adjacency (C-trees in Aspen [32], PaC-trees [33]; containers compared by BYO [34]; RadixGraph [35]; LiveGraph [36]), deferred in 0.3 | Measured first: copied node-trie leaves were most of what a retained branch adds, rebuilt buckets most of it at hubs. The node trie got leaves of 8 entries and adjacency lists longer than 64 entries became lists of shared, immutable blocks of 16 to 64 entries, so a retained branch stores about half the bytes and an edit at a hub copies one block and the block list ([decision 63](decisions.md)); blocks are neither compressed nor placed by hashing, and canonical encodings, digests and index results are unchanged |
| GPU back ends | [GPU kernels](gpu.md) through wgpu (Vulkan, DirectX 12, Metal) for breadth-first levels, shortest paths and components (exact) and PageRank (`f32`) |
| Browser and JavaScript use | A dependency-free [WebAssembly build](wasm.md) and the Playground on the documentation site |
| Dynamic dominators [29] (deferred in 0.3) | The `dominators` index keeps a dominator tree current: the paper's depth-based search for insertions, Lengauer–Tarjan on the newly reachable part for arcs into unreachable nodes, recomputation of the dominated subtrees for removals, and skew-binary jump pointers instead of a renumbered tree, so that updates copy only the moved subtrees ([decision 62](decisions.md)) |

## Adopted in 0.5

The 0.5 roadmap ([#258](https://github.com/yoichiozaki/chronograph/issues/258)) extended the
survey to knowledge-graph standards, incremental rule and query evaluation and exact
optimization. Every item below meets the selection criteria above. Each update equals a fresh
computation, is maintained in persistent structures with a recorded rebuild reason, and is
deterministic. No item adds a dependency to the core.

| Feature | Research basis | How it is used here | Evidence |
|---|---|---|---|
| RDF 1.2 and JSON-LD 1.1 interchange, and canonicalization ([RDF](rdf.md)) | RDF 1.2 [48]; RDFC-1.0 [49]; [JSON-LD 1.1](https://www.w3.org/TR/json-ld11-api/) | Every term is a node and every triple a parallel edge keyed by its predicate, so ontology releases diff, merge and branch like any graph. Blank-node labels come from RDFC-1.0 hashes, so re-imports change only what changed, and a work limit stops "poison" graphs ([decision 64](decisions.md)). The persistent structures of a new lineage are built in one pass over sorted input instead of edit by edit. RDF/XML and JSON-LD are read and written without another package, and nothing is ever fetched (decisions [119 and 120](decisions.md)) | 1,430 W3C syntax, evaluation and canonicalization tests, RDF/XML included, and 502 of JSON-LD; public ontologies read as Oxigraph and rdflib read them; rdflib isomorphism; round-trip property tests; mutation controls |
| Incremental Datalog ([Datalog](datalog.md)) | Counting and DRed [51]; the maintenance algorithms of Motik et al. [50] | Counting for non-recursive relations, reading jointly changed literals "new before, old after". Delete-and-rederive in derivation-rank order for recursive strata, so cyclic support cannot keep facts alive. Aggregate groups are recomputed only where inputs changed. State lives in persistent B+ trees shared by versions ([decision 65](decisions.md)). An update stops for a fresh evaluation when the losses that its own counters foresee would cost more than that ([decision 100](decisions.md)) | Random stratified programs on random histories against fresh evaluation and a naive fixpoint; explanations checked step by step; mutation controls |
| Cypher updates and the full read pipeline ([query language](query.md#changing-a-workspace)) | The revised update semantics of Green et al. [52]; GQL [46] | Atomic `SET` and `DELETE`, row-by-row `MERGE`, and one operator pipeline over a graph view shared by `query` and `execute` ([decision 66](decisions.md)). Lookups by label and property use persistent B+ trees that come about by themselves and follow the versions ([decision 98](decisions.md)) | openCypher TCK subset (1,165 of 1,337 scenarios pass; 172 are excluded with reasons, and the runner fails on any change); a reference interpreter on map models; lookups against trying every node; mutation controls |
| Standing queries ([standing queries](standing-queries.md)) | Delta Generic Join of Graphflow [53]; DBSP [27] | One delta query per pattern step and changed element, with earlier steps bound to unchanged elements so every match is found once. Results stay in persistent B+ trees in fresh-evaluation order ([decision 71](decisions.md)). `OPTIONAL MATCH`, `UNWIND`, `WITH`, `UNION` and variable-length trails are maintained too, as a chain of stages that is cut only where a query needs all of its rows ([decision 98](decisions.md)) | Random queries on random branching histories against fresh `query`, row for row; change feeds against multiset differences; mutation controls |
| Standing SPARQL queries ([SPARQL](sparql.md#standing-queries)) | Delta queries [53] and DBSP [27], on the algebra of Pérez et al. [65] | Every occurrence of a solution has a position, made of the choices that the cursor has made, so a maintained result has the order, the ties and the pages of a fresh one. Lost prefixes take their extensions with them, and new ones read the new data. `EXISTS` records what it has read, also where it has found nothing ([decision 121](decisions.md)) | random queries on random histories against fresh `query`, row for row; feeds against multiset differences; measured up to a million triples; mutation controls |
| RDFS and OWL 2 RL reasoning, alignment, repair ([ontologies](ontology.md)) | OWL 2 RL/RDF rules [57]; LogMap [58], similarity flooding [59] and ISUB [60] for matching; alignment coherence [61] and implicit hitting sets [62] for repair | Rule sets are Datalog programs (incremental and explainable by construction). Class-level reasoning uses a fresh instance per class, and literals are compared by the values that OWL 2 defines, so far as a reader can see it ([decision 99](decisions.md)). Exact repair finds minimum-weight hitting sets of the conflicts, and falls back to greedy repair with a reason past a bound ([decision 68](decisions.md)) | owlrl as oracle on 300 generated ontologies, with a model of the value spaces for the datatype rules; F1 on seeded ontology pairs and on public benchmarks; exhaustive repair checks on small alignments; mutation controls |
| SHACL Core and SHACL-SPARQL ([SHACL](shacl.md)) | SHACL [63]; the supported models of Corman et al. [73] for recursion | A backward dependency search over the target version selects the (shape, focus node) pairs to validate again. `sh:pattern` and SPARQL `REGEX` share a linear-time XPath regular-expression engine ([decision 69](decisions.md)). The triple patterns of a query become paths of the same search, so constraints written in SPARQL are updated as well. Recursive shapes have their greatest solution, unless a cycle goes through a negation ([decision 99](decisions.md)) | 98 of 98 W3C Core tests and 22 of 23 of SHACL-SPARQL (the other one needs an optional variable); pyshacl as oracle (2,553 results on 60 random graphs); incremental against fresh validation; mutation controls |
| SPARQL 1.1 queries and updates, with the triple terms of SPARQL 1.2 ([SPARQL](sparql.md)) | SPARQL 1.1 [64]; the working drafts of SPARQL 1.2 [66]; the semantics of Pérez et al. [65] | The SPARQL algebra is evaluated directly over the RDF mapping, the order of solutions depends only on the content, and updates are atomic ([decision 70](decisions.md)). Every operator is a cursor that gives its next solutions when it is asked, so `LIMIT`, `ASK` and `EXISTS` read only what they need ([decision 95](decisions.md)) | all 524 W3C tests of SPARQL 1.1 and 271 of the drafts of SPARQL 1.2 (one of them with the two values that SPARQL 1.1 defines); rdflib as oracle on 700 generated queries and 250 updates; the order of 2,000 results pinned; mutation controls |
| Exact linear programming and multicommodity flows ([linear programs](linear-programming.md)) | Exact LP in the manner of QSopt_ex [54] with iterative refinement [67]; steepest-edge [68] and devex [69] pricing, Forrest–Tomlin updates [70]; p-adic lifting [71]; Bland's rule [56]; column generation [55] started by multiplicative weights [72] | A floating-point simplex proposes a basis, which is solved again in rational arithmetic and certified (values, duals, Farkas multipliers or rays) before any answer is returned. Multicommodity flows use path-based column generation with exact pricing ([decision 67](decisions.md)). The rational values of a basis come from p-adic lifting, with a bound that makes them certain, and a basis is a hint for the next, changed program ([decision 96](decisions.md)) | SciPy's HiGHS, the exact simplex and vertex enumeration as oracles; Beale's cycling example; single-commodity results equal `max_flow`; mutation controls |
| Merges of branches that were merged before ([merges](semantics.md#changes-and-merges)) | Three-way merge; the recursive merge of Git, which merges several common ancestors first | A merge starts from the version that both sides contain, merged versions included. Where several are best (crossed merges), the commits decide which one has the latest change of an element, element by element and with constant work per round, and a real disagreement is a conflict ([decision 101](decisions.md)) | 8,000 random histories against the definition; counted work after 40 and 400 rounds; mutation controls |

A second survey, in December 2026, looked at tools instead of papers: some eighty libraries, databases, reasoners and
services, and what their users would miss here ([decision 114](decisions.md)). From it come rules for conflicts, checks
before a branch moves, histories of answers, standing SPARQL queries, RDF/XML and JSON-LD, arrays for other libraries and
graphs in Git, and the page [Compared with other tools](alternatives.md).

Considered and left out of 0.5:
- **OWL 2 DL reasoning (tableau).** It is exponential in the worst case and has no incremental maintenance with the exactness guarantee; the OWL 2 RL profile is what the Datalog engine maintains exactly.
- **Matchers based on learned language models.** Their output depends on a model rather than on the content alone, which breaks criterion 3; the lexical and structural matchers are deterministic, and their quality is measured.

## Rejected for this library

| Idea | Reason |
|---|---|
| SSSP beyond Dijkstra's sorting bound (Duan et al. [38]) and universally optimal Dijkstra (Haeupler et al. [39]) | Improve worst-case or instance-optimal heap costs; at our sizes a fresh Dijkstra is dominated by reads of persistent structures, and the incremental updates already avoid most work. Complexity and constants outweigh the gain. |
| Almost-linear-time maximum flow [40] and incremental min-cost flow [6] | Landmark theory with impractical constants; Dinic with warm starts and cut reuse is exact and fast here. |
| Approximate dynamic PageRank and personalized PageRank by Monte-Carlo walks [41, 42, 43] | Randomized, so an incremental result would differ from run to run; the deterministic residual-push index with a proven error bound was adopted instead (above). |
| Leiden and dynamic Louvain / Leiden community detection [44] | Heuristics whose output depends on processing order and randomization: there is no unique answer to maintain. CDLP is offered with the deterministic LDBC rule. |
| Approximate batch-dynamic k-cores [13] | Approximate; the exact order-based maintenance was adopted instead. |
| Homomorphic (additive) hashing for incremental digests (LtHash [45]) | Would update a digest in `O(changes)`, but a home-made additive construction is hard to audit; a standard hash over a canonical encoding, computed once per snapshot and cached, is simpler and verifiable with any SHA-256 implementation. |

## Survey notes

**Shortest paths.** Duan et al. [38] broke the `O(m + n log n)` sorting barrier for directed SSSP
with a deterministic `O(m log^{2/3} n)` algorithm, and Haeupler et al. [39] showed Dijkstra with a
suitable heap is universally optimal. Both concern a single solve. Chronograph's problem is
answering many related versions, where reusing the previous tree (0.2) dominates. Exact distance
labelings [30, 31] were considered for point-to-point queries and deferred.

**Incremental cycle detection and strong components.** The ordered two-way search of Pearce and
Kelly [1] and the analysis of Haeupler et al. [2] remain the practical choice; Bender et al. [3]
and Bernstein and Chechik [4] improved the total update time, Chen et al. [6] reached almost-linear
total time for incremental SCCs, and McCauley et al. [5] used predictions of the final order.
Chronograph adopts the ordered search with label intervals, which fits persistent storage
(relabeling touches only the components in the searched region), and adds budgets because single
updates can still be expensive. Boundary lists (the members of a component with arcs to or from
other components) let the searches cross large components without walking them, a cached part of
the condensation's adjacency; arcs across a wide label interval get a smaller budget, so that a
batch whose cycles run through most of the graph rebuilds after little work.

**Decremental strong components.** Bernstein, Probst and Wulff-Nilsen [7] maintain SCCs under
deletions in near-linear total time with certificates (in/out trees). Chronograph keeps the
certificate that its builds get for free — the depth-first tree of Tarjan's run as the out-tree and
the arcs behind the low links as the in-tree, with levels that decrease towards the root — and
repairs a removed tree arc by another arc to a node with a lower level, an `O(degree)` step; bounded
bypass searches plus local recomputation remain the fallback. The full algorithm's re-rooting and
peeling are deferred (above).

**Core decomposition.** Sarıyüce et al. [9, 10] and Li, Yu and Mao [11] established that an edge
update changes only nodes with the smaller endpoint's core number, by one, and gave traversal
algorithms whose candidate sets can cover the whole "subcore" in graphs where most nodes share a
core number. The order-based algorithm of Zhang et al. [8] bounds the search by the order core and
measured candidate sets a small multiple of the actual changes. The first 0.3 development version
used the traversal approach; its benchmark showed every insertion on the five workloads falling
back to a rebuild at about 12× the cost of a fresh build, which motivated switching to the
order-based algorithm (now 3.5–7.8× faster than a fresh build on the smoke profile; see the
benchmark for the standard profile). Liu et al. [13] give parallel batch-dynamic *approximate*
cores.

**Subgraph counting.** Exact triangle maintenance per edge is the baseline of the dynamic
counting literature; Dhulipala et al. [16] parallelize batch-dynamic k-clique counting and
Hanauer et al. [17] study fully dynamic triangle and 4-vertex counting in practice. Chronograph
counts triangles per node exactly, which also yields clustering coefficients and transitivity.

**Flows and cuts.** Chen et al. [40] solved maximum flow in almost-linear time; Kohli and Torr [19]
and the IBFS algorithm of Goldberg et al. [20] show that reusing search structure across related
instances is what pays in practice. Chronograph keeps the previous flow and, when an update only
adds capacity, proves maximality by searching from the new residual arcs that leave the old cut.

**Dominators and resilience.** Lengauer–Tarjan [23] remains the reference for dominator trees;
Georgiadis et al. [29] studied dynamic dominators experimentally, and their depth-based search
(insertions) and recomputation of the dominated subtree (deletions) are what the `dominators`
index runs, on a tree whose depths and jump pointers live in a persistent vector. Bridges and
articulation points use Hopcroft–Tarjan low links [22].

**Analytics standards.** LDBC Graphalytics [24] fixes precise definitions (BFS, PageRank, WCC,
CDLP, LCC, SSSP) used across graph systems. Chronograph follows its PageRank and CDLP definitions
and adds a deterministic summation order, so results can be compared across runs and platforms.

**Storage and versioning systems.** Purely functional trees (Aspen [32], PaC-trees [33]) and the
container comparison of BYO [34], together with newer dynamic stores (RadixGraph [35], LiveGraph
[36]) and temporal graph databases (AeonG [37]), confirm the persistent-tree design and point to
chunked adjacency as the main storage improvement left. DBSP [27] treats changes as algebraic
objects (Z-sets with negation and composition), which motivated the change-set algebra.

## References

1. D. J. Pearce, P. H. J. Kelly. A dynamic topological sort algorithm for directed acyclic graphs.
   ACM Journal of Experimental Algorithmics 11, 2007.
2. B. Haeupler, T. Kavitha, R. Mathew, S. Sen, R. E. Tarjan. Incremental cycle detection,
   topological ordering, and strong component maintenance. ACM Transactions on Algorithms 8(1),
   2012. arXiv:1105.2397.
3. M. A. Bender, J. T. Fineman, S. Gilbert, R. E. Tarjan. A new approach to incremental cycle
   detection and related problems. ACM Transactions on Algorithms 12(2), 2016. arXiv:1112.0784.
4. A. Bernstein, S. Chechik. Incremental topological sort and cycle detection in `Õ(m√n)` expected
   total time. SODA 2018.
5. S. McCauley, B. Moseley, A. Niaparast, S. Singh. Incremental topological ordering and cycle
   detection with predictions. ICML 2024.
6. L. Chen, R. Kyng, Y. P. Liu, S. Meierhans, M. Probst Gutenberg. Almost-linear time algorithms
   for incremental graphs: cycle detection, SCCs, s-t shortest path, and minimum-cost flow.
   STOC 2024. arXiv:2311.18295.
7. A. Bernstein, M. Probst, C. Wulff-Nilsen. Decremental strongly-connected components and
   single-source reachability in near-linear time. STOC 2019. arXiv:1901.03615.
8. Y. Zhang, J. X. Yu, Y. Zhang, L. Qin. A fast order-based approach for core maintenance.
   ICDE 2017. arXiv:1606.00200.
9. A. E. Sarıyüce, B. Gedik, G. Jacques-Silva, K.-L. Wu, Ü. V. Çatalyürek. Streaming algorithms
   for k-core decomposition. PVLDB 6(6), 2013.
10. A. E. Sarıyüce, B. Gedik, G. Jacques-Silva, K.-L. Wu, Ü. V. Çatalyürek. Incremental k-core
    decomposition: algorithms and evaluation. The VLDB Journal 25(3), 2016.
11. R.-H. Li, J. X. Yu, R. Mao. Efficient core maintenance in large dynamic graphs. IEEE TKDE
    26(10), 2014.
12. D. W. Matula, L. L. Beck. Smallest-last ordering and clustering and graph coloring
    algorithms. Journal of the ACM 30(3), 1983. (The bucket variant of Batagelj and Zaversnik,
    arXiv:cs/0310049, computes the same core numbers.)
13. Q. C. Liu, J. Shi, S. Yu, L. Dhulipala, J. Shun. Parallel batch-dynamic algorithms for k-core
    decomposition and related graph problems. SPAA 2022.
14. T. Schank, D. Wagner. Finding, counting and listing all triangles in large graphs, an
    experimental study. WEA 2005.
15. M. Latapy. Main-memory triangle computations for very large (sparse (power-law)) graphs.
    Theoretical Computer Science 407, 2008.
16. L. Dhulipala, Q. C. Liu, J. Shun, S. Yu. Parallel batch-dynamic k-clique counting. APOCS 2021.
    arXiv:2003.13585.
17. K. Hanauer, S. Heck, M. Henzinger, L. Sidl. Fully dynamic triangle and 4-vertex subgraph
    counting: from theory to practice and back again. arXiv:2610.29776, 2026.
18. E. A. Dinic. Algorithm for solution of a problem of maximum flow in networks with power
    estimation. Soviet Mathematics Doklady 11, 1970.
19. P. Kohli, P. H. S. Torr. Dynamic graph cuts for efficient inference in Markov random fields.
    IEEE TPAMI 29(12), 2007.
20. A. V. Goldberg, S. Hed, H. Kaplan, R. E. Tarjan, R. F. Werneck. Maximum flows by incremental
    breadth-first search. ESA 2011.
21. R. E. Tarjan. Depth-first search and linear graph algorithms. SIAM Journal on Computing 1(2),
    1972.
22. J. Hopcroft, R. Tarjan. Algorithm 447: efficient algorithms for graph manipulation.
    Communications of the ACM 16(6), 1973.
23. T. Lengauer, R. E. Tarjan. A fast algorithm for finding dominators in a flowgraph. ACM TOPLAS
    1(1), 1979.
24. A. Iosup et al. LDBC Graphalytics: a benchmark for large-scale graph analysis on parallel and
    distributed platforms. PVLDB 9(13), 2016.
25. L. Page, S. Brin, R. Motwani, T. Winograd. The PageRank citation ranking: bringing order to
    the web. Stanford technical report, 1999.
26. U. N. Raghavan, R. Albert, S. Kumara. Near linear time algorithm to detect community
    structures in large-scale networks. Physical Review E 76, 2007.
27. M. Budiu, F. McSherry, L. Ryzhyk, V. Tannen. DBSP: automatic incremental view maintenance for
    rich query languages. PVLDB 16(7), 2023. arXiv:2203.16684.
28. T. Tseng, L. Dhulipala, J. Shun. Parallel batch-dynamic minimum spanning forest and the
    efficiency of dynamic agglomerative graph clustering. SPAA 2022. arXiv:2205.04956.
29. L. Georgiadis, G. F. Italiano, L. Laura, F. Santaroni. An experimental study of dynamic
    dominators. arXiv:1604.02711, 2016.
30. T. Akiba, Y. Iwata, Y. Yoshida. Fast exact shortest-path distance queries on large networks
    by pruned landmark labeling. SIGMOD 2013.
31. M. Farhan, Q. Wang, H. Koehler. BatchHL: answering distance queries on batch-dynamic networks
    at scale. SIGMOD 2022.
32. L. Dhulipala, J. Shun, G. Blelloch. Low-latency graph streaming using compressed
    purely-functional trees. PLDI 2019. arXiv:1904.08380.
33. L. Dhulipala, G. E. Blelloch, Y. Gu, Y. Sun. PaC-trees: supporting parallel and compressed
    purely-functional collections. PLDI 2022. arXiv:2204.06077.
34. B. Wheatman, X. Dong, Z. Shen, L. Dhulipala, J. Łącki, P. Pandey, H. Xu. BYO: a unified
    framework for benchmarking large-scale graph containers. arXiv:2405.11671, 2024.
35. H. Xie, J. Liu, S. Luo, K. Wang. RadixGraph: a fast, space-optimized data structure for
    dynamic graph storage. arXiv:2601.01444, 2026.
36. X. Zhu, G. Feng, M. Serafini, X. Ma, J. Yu, L. Xie, A. Aboulnaga, W. Chen. LiveGraph: a
    transactional graph storage system with purely sequential adjacency list scans. PVLDB 13(7),
    2020. arXiv:1910.05773.
37. J. Hou, Z. Zhao, Z. Wang, W. Lu, G. Jin, D. Wen, X. Du. AeonG: an efficient built-in temporal
    support in graph databases. PVLDB 17, 2024. arXiv:2304.12212.
38. R. Duan, J. Mao, X. Mao, X. Shu, L. Yin. Breaking the sorting barrier for directed
    single-source shortest paths. STOC 2025. arXiv:2504.17033.
39. B. Haeupler, R. Hladík, V. Rozhoň, R. E. Tarjan, J. Tětek. Universal optimality of Dijkstra
    via beyond-worst-case heaps. FOCS 2024. arXiv:2311.11793.
40. L. Chen, R. Kyng, Y. P. Liu, R. Peng, M. Probst Gutenberg, S. Sachdeva. Maximum flow and
    minimum-cost flow in almost-linear time. FOCS 2022. arXiv:2203.00671.
41. H. Zhang, P. Lofgren, A. Goel. Approximate personalized PageRank on dynamic graphs. KDD 2016.
    arXiv:1603.07796.
42. R. Jayaram, J. Łącki, S. Mitrović, K. Onak, P. Sankowski. Dynamic PageRank: algorithms and
    lower bounds. ICALP 2024.
43. S. Sahu. DF* PageRank: improved incrementally expanding approaches for updating PageRank on
    dynamic graphs. arXiv:2401.15870, 2024.
44. V. A. Traag, L. Waltman, N. J. van Eck. From Louvain to Leiden: guaranteeing well-connected
    communities. Scientific Reports 9, 2019. arXiv:1810.08473.
45. K. Lewi, W. Kim, I. Maykov, S. Weis. Securing update propagation with homomorphic hashing.
    IACR Cryptology ePrint Archive 2019/227.
46. ISO/IEC 39075:2024, Information technology — Database languages — GQL.
47. ISO/IEC 9075-16:2023, Information technology — Database languages SQL — Part 16: Property
    Graph Queries (SQL/PGQ).
48. W3C RDF & SPARQL Working Group. RDF 1.2 Concepts and Abstract Data Model; RDF 1.2 N-Triples,
    N-Quads, Turtle and TriG. W3C, 2024–2026.
49. W3C. RDF Dataset Canonicalization (RDFC-1.0). W3C Recommendation, 21 May 2024.
50. B. Motik, Y. Nenov, R. Piro, I. Horrocks. Maintenance of Datalog materialisations revisited.
    Artificial Intelligence 269, 2019.
51. A. Gupta, I. S. Mumick, V. S. Subrahmanian. Maintaining views incrementally. SIGMOD 1993.
52. A. Green, P. Guagliardo, L. Libkin, T. Lindaaker, V. Marsault, S. Plantikow, M. Schuster,
    P. Selmer, H. Voigt. Updating graph databases with Cypher. PVLDB 12(12), 2019.
53. C. Kankanamge, S. Sahu, A. Mhedhbi, J. Chen, S. Salihoglu. Graphflow: an active graph
    database. SIGMOD 2017.
54. D. L. Applegate, W. Cook, S. Dash, D. G. Espinoza. Exact solutions to linear programming
    problems. Operations Research Letters 35(6), 2007.
55. L. R. Ford, D. R. Fulkerson. A suggested computation for maximal multi-commodity network
    flows. Management Science 5(1), 1958.
56. R. G. Bland. New finite pivoting rules for the simplex method. Mathematics of Operations
    Research 2(2), 1977.
57. W3C. OWL 2 Web Ontology Language Profiles (Second Edition). W3C Recommendation, 2012.
58. E. Jiménez-Ruiz, B. Cuenca Grau. LogMap: logic-based and scalable ontology matching. ISWC 2011.
59. S. Melnik, H. Garcia-Molina, E. Rahm. Similarity flooding: a versatile graph matching
    algorithm and its application to schema matching. ICDE 2002.
60. G. Stoilos, G. Stamou, S. Kollias. A string metric for ontology alignment. ISWC 2005.
61. C. Meilicke. Alignment incoherence in ontology matching. PhD thesis, University of Mannheim,
    2011.
62. E. Moreno-Centeno, R. M. Karp. The implicit hitting set approach to solve combinatorial
    optimization problems with an application to multigenome alignment. Operations Research
    61(2), 2013.
63. W3C. Shapes Constraint Language (SHACL). W3C Recommendation, 20 July 2017.
64. W3C. SPARQL 1.1 Query Language; SPARQL 1.1 Update. W3C Recommendations, 2013.
65. J. Pérez, M. Arenas, C. Gutierrez. Semantics and complexity of SPARQL. ACM Transactions on
    Database Systems 34(3), 2009.
66. W3C RDF & SPARQL Working Group. SPARQL 1.2 Query Language; SPARQL 1.2 Update. W3C Working Drafts,
    22 December 2026.
67. A. M. Gleixner, D. E. Steffy, K. Wolter. Iterative refinement for linear programming. INFORMS
    Journal on Computing 28(3), 2016.
68. J. J. Forrest, D. Goldfarb. Steepest-edge simplex algorithms for linear programming.
    Mathematical Programming 57, 1992.
69. P. M. J. Harris. Pivot selection methods of the Devex LP code. Mathematical Programming 5, 1973.
70. J. J. H. Forrest, J. A. Tomlin. Updated triangular factors of the basis to maintain sparsity in
    the product form simplex method. Mathematical Programming 2, 1972.
71. J. D. Dixon. Exact solution of linear equations using p-adic expansions. Numerische Mathematik
    40, 1982.
72. N. Garg, J. Könemann. Faster and simpler algorithms for multicommodity flow and other fractional
    packing problems. SIAM Journal on Computing 37(2), 2007.
73. J. Corman, J. L. Reutter, O. Savković. Semantics and validation of recursive SHACL. ISWC 2018.
