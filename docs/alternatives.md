# Compared with other tools

Most of what Chronograph does can be done with other software. This page takes the jobs one by one: how others do
them, what is hard about that, what Chronograph does instead, and what you gain. It also says when another tool is
the better choice, and that is not rare.

Nothing here is only claimed. The examples run in the tests, also those that show what goes wrong elsewhere.
[A script](https://github.com/yoichiozaki/chronograph/blob/main/scripts/bench_alternatives.py) does every measured
job with each tool, compares the answers, and makes the tables ([how](#how-this-was-measured)).

<!-- ALTERNATIVES summary:START -->
<!-- ALTERNATIVES summary:END -->

The pattern: **what follows a change is much cheaper, and computing something once is not.** On one graph that does
not change, there are [faster libraries](#one-graph-that-does-not-change).

| You want to … | Elsewhere | What is hard about it | Here |
|---|---|---|---|
| [compare what-if scenarios](#what-if-scenarios) | copy the graph and compute again, or a dynamic algorithm | each scenario costs a whole graph; a dynamic algorithm has only one state | a branch costs nothing, and indexes move to it |
| [follow a stream of changes](#a-stream-of-changes) | a dynamic algorithm, a streaming engine | the past is gone | every change is a version that stays |
| [keep and compare versions](#versions-and-what-has-changed) | copies, a log of changes | memory; numbers of nodes that mean something else later | versions share what they have in common |
| [merge the work of several](#merges) | Git on text files, a three-way merge of your own, Dolt | false conflicts, links to nothing, wrong answers when branches are merged again | a merge that knows nodes, edges and attributes |
| [share versions](#versions-that-several-programs-share) | files, a database server | whole graphs for each version, writers who overwrite each other | a directory: small versions, and changes are replayed |
| [ask since when something is so](#since-when) | a temporal database, a table of changes | they keep the history of facts, not that of answers | the history of any query |
| [read and query RDF](#rdf-and-sparql) | Oxigraph, rdflib | nothing, until there is a second version | the same, with versions |
| [keep an answer up to date](#answers-that-stay-up-to-date) | ask again, or RDFox, Materialize, Feldera | the whole query each time, or another server | the index moves, and says which rows came and went |
| [keep inferences up to date](#inferences-when-something-is-taken-back) | owlrl, reasonable; RDFox, GraphDB | what was inferred stays when its reason goes | only what depends on the change |
| [keep data valid](#validation-after-every-change) | pySHACL; RDF4J, GraphDB | which nodes does a change concern? | only those that it concerns |
| [branch a knowledge graph](#branches-of-a-knowledge-graph) | Fluree | licence; reasoning in full after a removal | all of the above on every branch |
| [get exact and repeatable results](#exact-and-repeatable-results) | round, set seeds, use one thread | floats, and orders that depend on history | exact integers, ties by ID |
| [solve linear programs exactly](#exact-linear-programs) | SoPlex or SCIP, built with GMP | tolerances; building it | in the wheel, with a certificate |
| [compute in a browser](#in-a-browser) | several libraries, or Python in the browser | algorithms, queries and rules in different ones | one module |

## What-if scenarios

*Close this road, open that one: what changes?* – for many plans, each on top of the same network.

**Elsewhere.** NetworkX, igraph, rustworkx and SciPy: copy the graph, change the copy, compute again. Or change the
graph, compute, and take the changes back. NetworKit has algorithms that follow changes, removals included
(`DynDijkstra` and others): both the graph and the algorithm have to be told each change, and its opposite afterwards.

**What is hard.**

- However small the change, a scenario costs what the whole graph costs.
- A result belongs to a state that is gone with the next scenario. Two plans at a time need two graphs.
- A dynamic algorithm has the new distances, but does not say which ones are new. All of them have to be compared.
- The tempting shortcut, to continue a search from the changed edges, is right for new edges and wrong for removed ones:
  nodes keep distances that the removed edge had made possible.
- A copy is less of a copy than it looks:

```python
import networkx

today = networkx.DiGraph()
today.add_node("depot", tags=["open"])
plan = today.copy()
plan.nodes["depot"]["tags"].append("to be closed")
assert today.nodes["depot"]["tags"] == ["open", "to be closed"]            # today has changed as well
```

**Here.** A branch shares everything with its version. An [index](semantics.md#advancing-an-index-attarget-and-update-policies) moves to it and
repairs what the changes concern. The old index stays as it was, so any two plans can be compared:

```python
import chronograph as cg

g = cg.Graph(directed=True)
g.add_nodes(["depot", "north", "south", "harbor"])
g.add_edges([("depot", "north", 4), ("north", "harbor", 5), ("depot", "south", 8), ("south", "harbor", 3)])
today = g.commit("today")
routes = cg.sssp(today, "depot", policy="dynamic")

closure, bridge = today.branch(), today.branch()
closure.remove_edge("north", "harbor")
bridge.add_edge("depot", "harbor", 2)
closed, bridged = routes.at(closure.commit("closure")), routes.at(bridge.commit("bridge"))
assert routes.diff(closed) == {"harbor": (9, 11)}
assert closed.diff(bridged) == {"harbor": (11, 2)}                         # two plans, side by side
assert closed.mode == "incremental" and routes.distance_to("harbor") == 9
```

<!-- ALTERNATIVES scenarios:START -->
<!-- ALTERNATIVES scenarios:END -->

[See it live](https://yoichiozaki.github.io/chronograph/demo/beside/): a program written by hand and Chronograph close
every road of a town, side by side in your browser.

**Take the other tool** for a graph of a few thousand edges or a handful of scenarios (a copy is fast enough), and for
changes that concern most of the graph ([where indexes do not pay](performance.md)).

## A stream of changes

*Links appear, disappear and change all the time. What is the distance now?*

**Elsewhere.** NetworKit's dynamic algorithms; Materialize, Feldera or Differential Dataflow, which keep recursive
queries up to date, removals included; Memgraph's online algorithms, in its Enterprise edition.

**What is hard.**

- There is one state: the last one. "How was it at two o'clock?" or "what if this link had not failed?" needs
  something else beside it.
- Each algorithm has its own limits. NetworKit's `DynAPSP` and `DynBetweenness` take new edges and lower weights only.
- A streaming engine is a server or a program to compile, and the graph algorithm has to be written as a recursive
  query.

**Here.** Every change can be a version of its own ([recipe](recipes.md#keep-a-live-index-over-a-stream-of-changes)).
The index of the version before stays valid, so the past can be asked, compared and branched. Where an update would
cost more than a new computation, the index [computes anew and says so](semantics.md#work-budgets).

<!-- ALTERNATIVES stream:START -->
<!-- ALTERNATIVES stream:END -->

**Take the other tool** when only the present counts: NetworKit is faster then. [Constellation](constellation.md)
shows what the versions are good for.

## Versions, and what has changed

*Keep the network of every day, and tell what differs between two days.*

**Elsewhere.** A copy for each version; a log of the changes, which is replayed; or persistent maps such as those of
pyrsistent, which share what is equal, as Chronograph does.

**What is hard.**

- A copy for each version takes the memory of a graph for each version, and a comparison has to look at everything.
- Libraries number their nodes, and the numbers do not last. igraph renumbers when a node goes, rustworkx uses a number
  again:

```python
import igraph

monday = igraph.Graph([(0, 1), (1, 2)], directed=True)
monday.vs["name"] = ["a", "b", "c"]
tuesday = monday.copy()
tuesday.delete_vertices("a")
assert tuesday.get_edgelist() == [(0, 1)] and monday.get_edgelist() == [(0, 1), (1, 2)]
assert tuesday.vs[0]["name"] == "b"                # so the edge (0, 1) of Tuesday is not that of Monday
```

```python
import rustworkx

monday = rustworkx.PyDiGraph()
a, b = monday.add_nodes_from(["a", "b"])
tuesday = monday.copy()
tuesday.remove_node(a)
assert tuesday.add_node("c") == a                  # by number, "a" has turned into "c"
```

- On persistent maps, the comparison, every algorithm and the storage are yours to write, and an algorithm in Python over
  such maps is slow.

**Here.** Nodes have names, versions share storage, and `diff` looks only at what is not shared:

```python
monday = cg.from_edges([("a", "b", 1), ("b", "c", 1)], directed=True)
work = monday.branch()
work.remove_node("a")
work.add_node("d", {"new": True})
tuesday = work.commit("Tuesday")
changes = cg.diff(monday, tuesday)
assert (changes.removed_nodes, changes.added_nodes, changes.removed_edges) == (["a"], ["d"], [("a", "b", 1)])
assert changes.inverse() == cg.diff(tuesday, monday)
```

<!-- ALTERNATIVES versions:START -->
<!-- ALTERNATIVES versions:END -->

**Take the other tool** for two or three versions of a graph that fits several times, and take persistent maps when the
data are not a graph.

## Merges

*Two people have changed the same graph. Put it together, and tell what does not fit.*

**Elsewhere.** The graph as a text file in Git; a three-way merge of your own; tables of nodes and edges in Dolt or
DoltLite; Fluree for RDF; TerminusDB for documents, where you
[name the common version yourself](https://terminusdb.com/docs/merge-howto/).

**What is hard.** These six cases, each a small graph with nodes, attributes and weights. *Right* is the graph that both
sides mean, *reported* a conflict that is one, *refused* a conflict that is none:

<!-- ALTERNATIVES merges:START -->
<!-- ALTERNATIVES merges:END -->

- Git compares lines. Two edges that are next to each other in the file are one conflict for it, and an edge to a node that
  the other side has deleted is none: the result has a link to nothing.
- A merge of your own starts from the version that was merged last. After two branches have merged each other, there are two
  such versions, and with either of them a change that was taken back returns.
- DoltLite, with a foreign key for each end of an edge, gets all six right. It is a database: whatever computes on the
  graph is elsewhere, and starts again with the merged tables.

**Here.** Nodes, edges and each attribute are merged by themselves, from what both sides have in common, however often
they were merged before. Conflicts come as a list, with the values of both sides, and nothing has changed then:

```python
base = cg.from_edges([("a", "b", 1), ("b", "c", 1)], directed=True)
ours, theirs = base.branch(), base.branch()
ours.set_weight("a", "b", 5)
ours.set_node_attr("c", "size", 4)
theirs.set_weight("a", "b", 9)
theirs.set_node_attr("c", "rank", 8)
ours, theirs = ours.commit("ours"), theirs.commit("theirs")
try:
    cg.merge(ours, theirs)
    raise AssertionError("both have changed the weight of a → b")
except cg.MergeConflictError as error:
    (conflict,) = error.conflicts
    assert (conflict.edge, conflict.base, conflict.ours, conflict.theirs) == (("a", "b"), 1, 5, 9)

merged = cg.merge(ours, theirs, resolve=lambda conflict: conflict.settle(max(conflict.ours, conflict.theirs)))
assert merged.weight("a", "b") == 9 and merged.node_attrs("c") == {"size": 4, "rank": 8}
```

A [check](recipes.md#guard-a-shared-branch-with-a-check) can refuse a merged version that is wrong as a whole, for example one with a cycle, and
indexes, reasoners and validators move to the merged version like to any other.

**Take the other tool** for tables and SQL (Dolt), and for reviews on a hosted service (Git). Git and Chronograph go
together: `python -m chronograph` is a [merge driver for RDF files](git.md).

## Versions that several programs share

*Several processes or machines read and write one graph.*

**Elsewhere.** A file for each version, in a directory, DVC or Git; DoltLite in the process; or a database server.

**What is hard.**

- A file contains the whole graph, however small the change.
- A pickle is not the same for the same graph, so it cannot be compared or stored once, and loading one from somebody
  else runs their code:

```python
import pickle

import networkx

one = networkx.DiGraph([("a", "b"), ("c", "d")])
two = networkx.DiGraph([("c", "d"), ("a", "b")])
assert networkx.utils.graphs_equal(one, two) and pickle.dumps(one) != pickle.dumps(two)
```

- When two writers start from the same version, the second one overwrites the first, or has to notice, merge and try again.

**Here.** A [repository](semantics.md#repositories) is a directory. A version has the same ID wherever it was made,
only what is new is written, and `publish` replays a change on what others have published in the meantime:

```python
import tempfile

one = cg.from_edges([("a", "b"), ("c", "d")], directed=True)
two = cg.from_edges([("c", "d"), ("a", "b")], directed=True)
assert one.content_digest() == two.content_digest()

with tempfile.TemporaryDirectory() as directory:
    repo = cg.Repository.init(directory)
    start = repo.publish("main", one, base=None)
    ann, ben = start.branch(), start.branch()                       # they do not know of each other
    ann.add_edge("b", "c", 7)
    ben.remove_edge("c", "d")
    repo.publish("main", ann.commit("Ann"), base=start.commit_id)
    tip = repo.publish("main", ben.commit("Ben"), base=start.commit_id)
    assert tip.edges() == [("a", "b", 1), ("b", "c", 7)]            # both changes
```

<!-- ALTERNATIVES shared:START -->
<!-- ALTERNATIVES shared:END -->

**Take the other tool** when the data are larger than memory, for many writers per second, or for access rights: that is
what database servers are for.

## Since when?

*When did this team get larger than ten, and how long did that last?*

**Elsewhere.** Temporal databases keep the history of facts: XTDB, Datomic, Dolt's history tables; Raphtory computes in
windows of time. Or a table of changes that triggers fill.

**What is hard.** The question is about an answer, not about a fact. A count or a path changes with facts that are far
apart. So one asks the question for every point in time at which anything changed, and puts the answers together.

**Here.** `query_history` follows the versions, keeps the answer up to date, and says when each row came and went:

```python
staff = cg.Graph(directed=True)
staff.add_nodes(["Ann", "Ben", "Cleo", "Dan"])
staff.add_edge("Ben", "Ann", attrs={"type": "REPORTS_TO"})
staff.commit("founded", timestamp=2023)
staff.add_edge("Cleo", "Ann", attrs={"type": "REPORTS_TO"})
staff.commit("Cleo comes", timestamp=2024)
staff.remove_edge("Ben", "Ann")
now = staff.commit("Ben leaves the team", timestamp=2026)

large = "MATCH (person)-[:REPORTS_TO]->(boss) WITH boss, count(*) AS size WHERE size >= 2 RETURN id(boss)"
(span,) = cg.query_history(now, large).spans
assert (span.row, span.since_time, span.until_time) == (("Ann",), 2024, 2026)
```

SPARQL queries [have it, too](sparql.md#what-a-query-has-returned-query_history).

**Take the other tool** when a fact has two times, that at which it held and that at which it was recorded (XTDB), and for
statistics over sliding windows (Raphtory).

## RDF and SPARQL

*Read a file, ask a question, write a file.*

**Elsewhere.** rdflib knows everything and takes its time. Oxigraph is fast, and can also keep the data on disk.
Neither makes this hard.

<!-- ALTERNATIVES rdf:START -->
<!-- ALTERNATIVES rdf:END -->

**Take the other tool** if that is all you do, if the data do not fit into memory, or if you need `SERVICE`, GeoSPARQL or
full-text search. From the second version on, the next sections begin.
[`rdf.from_rdflib` and `rdf.to_rdflib`](rdf.md#rdflib-graphs) lead there and back.

## Answers that stay up to date

*A dashboard shows the result of a query. The data change. Which rows are new?*

**Elsewhere.** Ask again, and compare the results. RDFox has
[delta queries](https://docs.oxfordsemantic.tech/transactions.html#delta-queries), without `OPTIONAL`, `NOT EXISTS`,
groups and paths. For SQL there are Materialize and Feldera, for patterns in streams Quine and Drasi.

**What is hard.** Asking again costs the whole query each time, and tells the rows but not which of them are new. The
others are servers, under a commercial or a restricted licence or for another language, and they follow one state.

**Here.** A [standing query](standing-queries.md) in Cypher or [SPARQL](sparql.md#standing-queries) moves to any later
version, and to several branches:

```python
from chronograph import rdf, sparql

shop = rdf.parse("""
PREFIX : <http://example.org/>
:lamp :price 40 ; :stock 3 .
:desk :price 200 .
""", "turtle")
query = "PREFIX : <http://example.org/> SELECT ?item { ?item :price ?price FILTER NOT EXISTS { ?item :stock ?n } }"
missing = sparql.standing_query(shop, query, policy="dynamic")
work = shop.branch()
sparql.update(work, "PREFIX : <http://example.org/> DELETE DATA { :lamp :stock 3 } ; INSERT DATA { :desk :stock 1 }")
change = missing.changes(missing.at(work.commit("sold out, and a delivery")))
assert change.added.rows == (("http://example.org/lamp",),)
assert change.removed.rows == (("http://example.org/desk",),)
```

*The ten largest teams with members over forty*, after each of a number of changes:

<!-- ALTERNATIVES answers:START -->
<!-- ALTERNATIVES answers:END -->

The same question to a property graph, in Cypher:

<!-- ALTERNATIVES patterns:START -->
<!-- ALTERNATIVES patterns:END -->

**Take the other tool** if the query is asked now and then, or concerns few data: then asking again is as fast. Take a
streaming engine for sources such as Kafka.

## Inferences when something is taken back

*Every manager is an employee; Ann is not a manager any more.*

**Elsewhere.** owlrl writes what it infers into the graph. reasonable adds what new triples entail, and
[starts again](https://pypi.org/project/reasonable/) after a removal. Fluree also
[computes in full](https://github.com/fluree/db/blob/main/docs/query/materialized-reasoning.md) after a retraction.
RDFox and GraphDB maintain their inferences under removals; they are commercial products beside your program.

**What is hard.** An inferred triple looks like any other. When its reason goes, it stays:

```python
import owlrl
import rdflib

EX = rdflib.Namespace("http://example.org/")
company = rdflib.Graph()
company.parse(data="""
@prefix : <http://example.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:Manager rdfs:subClassOf :Employee .
:ann a :Manager .
""", format="turtle")
owlrl.DeductiveClosure(owlrl.RDFS_Semantics).expand(company)
company.remove((EX.ann, rdflib.RDF.type, EX.Manager))
assert (EX.ann, rdflib.RDF.type, EX.Employee) in company                   # nobody knows why any more
```

To be right, keep the inferences apart and compute them again after every removal.

**Here.** The [reasoner](ontology.md) moves to the next version, takes back what has lost its last reason, and can name
the reasons of the rest. The data stay as they were asserted:

```python
from chronograph import ontology, rdf

company = rdf.parse("""
PREFIX : <http://example.org/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
:Manager rdfs:subClassOf :Employee .
:ann a :Manager .
""", "turtle")
ex = "http://example.org/"
employee = (ex + "ann", "http://www.w3.org/1999/02/22-rdf-syntax-ns#type", ex + "Employee")
reasoner = ontology.reasoner(company, policy="dynamic")
assert employee in reasoner and len(reasoner.explain(employee)) == 3       # the fact, and its two reasons

work = company.branch()
sparql.update(work, "PREFIX : <http://example.org/> DELETE DATA { :ann a :Manager }")
assert employee not in reasoner.at(work.commit())
assert employee in reasoner                                                # the version before still knows it
```

<!-- ALTERNATIVES reasoning:START -->
<!-- ALTERNATIVES reasoning:END -->

**Take the other tool** for more than the rules of OWL 2 RL (HermiT or Pellet through owlready2, ELK for large EL
ontologies), and for billions of triples (RDFox, GraphDB).

## Validation after every change

*Nobody has two bosses, and everybody is of age.*

**Elsewhere.** pySHACL checks a graph. RDF4J, and GraphDB with it, checks
[what a transaction concerns](https://rdf4j.org/documentation/programming/shacl/), on the Java platform and for a large
part of SHACL.

**What is hard.** Which nodes does a change concern? A shape can reach far: "nobody has two bosses" is about Ben when a
triple about Ann changes. pySHACL can be told the nodes to check, but not find them.

**Here.** The [validator](shacl.md) knows what each result has read, and looks again only there. As a
[check of a shared branch](shacl.md#a-gate-for-a-shared-graph), it keeps wrong data out, also when two changes are wrong
only together:

```python
from chronograph import shacl

shapes = """
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix : <http://example.org/> .
:Person sh:targetSubjectsOf :age ; a sh:NodeShape ;
    sh:property [ sh:path [ sh:inversePath :manages ] ; sh:maxCount 1 ] .
"""
staff = rdf.parse("PREFIX : <http://example.org/> :ann :manages :ben . :ben :age 30 . :cleo :age 40 .", "turtle")
validator = shacl.validator(staff, shacl.Shapes(shapes), policy="dynamic")
work = staff.branch()
sparql.update(work, "PREFIX : <http://example.org/> INSERT DATA { :cleo :manages :ben }")
after = validator.at(work.commit())
assert validator.conforms and not after.conforms
assert [result.focus_node for result in after.results] == ["http://example.org/ben"]
```

<!-- ALTERNATIVES validation:START -->
<!-- ALTERNATIVES validation:END -->

**Take the other tool** for a store that runs on RDF4J already, and pySHACL for its rules and its extensions in Python
and JavaScript.

## Branches of a knowledge graph

*Two curators work on an ontology for a week. Then it becomes one again.*

**Elsewhere.** [Fluree](https://github.com/fluree/db) comes closest: it runs in the process, has branches and merges, asks
in SPARQL and Cypher, and checks SHACL. Quit Store puts RDF into Git, and has not been worked on for two years.

**What is hard.** Fluree's licence is not an open-source one: it forbids to offer Fluree as a service. After a removal it
reasons in full. It has shortest paths, but no library of graph algorithms.

**Here.** Branches, merges, reasoning, validation and standing queries work together: each index moves to each branch, and
to the merged version. [Aligned ontologies](ontology.md) are repaired where they contradict each other, with an
explanation. The [Ontology Studio](ontology-studio.md) shows all of it.

<!-- ALTERNATIVES branches:START -->
<!-- ALTERNATIVES branches:END -->

**Take Fluree** for data that do not fit into memory, for full-text and vector search, for access rights, or for a server.

## Exact and repeatable results

*The same question gets the same answer, tomorrow and on another machine.*

**Elsewhere.** SciPy, igraph, rustworkx and NetworKit compute with floats. NetworkX computes with whatever numbers it
gets, so with exact ones if they are integers.

**What is hard.**

- A float has 53 bits. Amounts in the smallest unit of a currency, or times in nanoseconds, need more:

```python
import rustworkx

g = rustworkx.PyDiGraph()
a, b = g.add_nodes_from("ab")
g.add_edge(a, b, 2**53 + 1)
assert rustworkx.dijkstra_shortest_path_lengths(g, a, float)[b] == 2**53   # one is missing
```

- Which of two equal paths or partitions comes out often depends on the order in which edges were added, on the number of
  threads, or on a random seed that nobody has set.

**Here.** Weights are integers up to 2⁶⁴ − 1, and their sums are exact. Ties go to the smaller ID, whatever the graph has
been through, and randomness needs a seed. Results that must be approximate, such as PageRank, have a proven bound:

```python
g = cg.from_edges([("a", "b", 2**53 + 1)], directed=True)
assert cg.sssp(g, "a").distance_to("b") == 2**53 + 1
```

**Take the other tool** when a small error does not matter and speed does.

## Exact linear programs

*Is this plan possible, or only nearly?*

**Elsewhere.** HiGHS (in SciPy), GLOP and others are fast, and right up to a tolerance. SoPlex and SCIP can be exact, SCIP
with integers as well, if they are built with GMP; the wheels of PySCIPOpt [are built
without](https://github.com/scipopt/scipoptsuite-deploy/blob/main/.github/workflows/scripts/linux.bash). SymPy solves
small programs exactly.

**What is hard.** Within the tolerance, the impossible is possible:

```python
from scipy.optimize import linprog

found = linprog([1], A_ub=[[1], [-1]], b_ub=[1 - 1e-9, -1])                # x ≤ 1 − 10⁻⁹ and x ≥ 1
assert found.status == 0                                                   # "optimal"
```

**Here.** [`linear_program`](linear-programming.md) answers with fractions, and with a certificate that it has checked: here,
the factors with which the two constraints add up to a contradiction.

```python
from chronograph import algorithms

found = algorithms.linear_program([1], [([1], "<=", 1 - 1e-9), ([1], ">=", 1)])
assert found.status == "infeasible" and found.duals == [-1, 1]
```

**Take the other tool** for large programs (HiGHS) and for integer variables (SCIP, HiGHS).

## In a browser

*No server: the page itself computes.*

**Elsewhere.** graphology and Cytoscape.js have graph algorithms, Oxigraph has SPARQL, DuckDB with DuckPGQ has patterns in
SQL, and Pyodide runs NetworkX and igraph.

**What is hard.** Algorithms, queries, rules and validation come from different libraries, with a copy of the graph for
each. None has versions. Pyodide first loads a Python of several megabytes.

**Here.** [One WebAssembly module](wasm.md) without dependencies has everything of this page but repositories, and gives the
same answers as in Python. The [demos](https://yoichiozaki.github.io/chronograph/demo/beside/) run on it.

**Take the other tool** to draw graphs (sigma.js, Cytoscape.js); they go well with it.

## One graph that does not change

Here Chronograph has no advantage. Its graphs share parts with other versions, their nodes have names, and ties are
broken by name. Compact arrays do without all that: NetworKit, which also uses several threads, is faster at everything
that it has, igraph at some things by far, and rustworkx is about as fast as Chronograph:

<!-- ALTERNATIVES static:START -->
<!-- ALTERNATIVES static:END -->

So use both: [`to_csr`](recipes.md#hand-a-version-to-scipy-igraph-rustworkx-or-networkit) hands a version to SciPy, igraph,
rustworkx or NetworKit.

## What we have not found elsewhere

For each part there is another tool, as the sections above show: incremental algorithms, incremental reasoning, branches,
merges. What we have not found, in [some eighty tools](#the-tools) that we looked at, is a library in which they work together:
**the answers of algorithms, queries, rules and validation follow versions that are edited independently and merged
again, removals included** – in your process, and under a permissive licence. If you know one, please
[tell us](https://github.com/yoichiozaki/chronograph/issues).

## What others do better

- **Maturity.** Chronograph is young and [not released yet](release-checklist.md). NetworkX, igraph, SciPy, rdflib, Neo4j or
  Dolt have been in use for years.
- **Size.** Every version has to fit into the memory of one process. Oxigraph, Ladybug, Fluree and Dolt keep data on disk;
  Neo4j, GraphDB and others run on clusters.
- **Speed on one graph**, see [above](#one-graph-that-does-not-change), and NVIDIA's cuGraph on several GPUs. Chronograph has
  [four algorithms for GPUs](gpu.md), of any vendor.
- **Reach.** SQL (Dolt, DuckDB), full-text and vector search (Fluree, Ladybug), GeoSPARQL (GraphDB, Jena), statistical
  models of networks (graph-tool), OWL 2 DL (HermiT, Pellet), integer programs (SCIP, HiGHS), drawing.
- **Working together** on a hosted service, with reviews: GitHub, DoltHub.

## The tools

As we found them on 2026-12-29, in their documentation and source code. Those that this page measures have a version in the
[last section](#how-this-was-measured).

| For | Tools |
|---|---|
| Graph algorithms | NetworkX 3.7 (BSD), igraph 1.0.0 (GPL), rustworkx 0.18.1 (Apache-2.0), NetworKit 11.3 (MIT), graph-tool 4.7 (LGPL), SciPy 1.18.1 (BSD), cuGraph 26.12 (Apache-2.0) |
| Following changes | Differential Dataflow 0.26 (MIT), Feldera (MIT and commercial), Materialize (BSL), RisingWave (Apache-2.0), Drasi 0.9 (Apache-2.0), Quine (MIT with Commons Clause) |
| Versions | Git, DVC 3.68 (Apache-2.0), lakeFS 1.89 (BSL), Dolt 2.9.1 (Apache-2.0), DoltLite 0.51.20 (Apache-2.0, beta), TerminusDB 12.0.9 (Apache-2.0), Fluree 5.0.3 (BSL), Datomic 1.0 (free binaries), XTDB 2.2 (MPL), Raphtory 0.19.8 (GPL), pyrsistent (MIT) |
| Graph databases | Neo4j 2026.11 (GPL and commercial), Memgraph 3.14 (BSL and commercial), Ladybug 0.24 (MIT, the successor of Kùzu, which was archived in 2025), FalkorDB 6.4 (SSPL or AGPL), ArangoDB 4.0 (BSL), Grafeo 0.6 (Apache-2.0) |
| RDF | rdflib 7.6.0 (BSD), Oxigraph 0.5.14 (MIT or Apache-2.0), Jena 6.4 (Apache-2.0), RDF4J 6.1 (BSD), GraphDB 11.5, Stardog 12.3 and RDFox 7.7 (commercial), QLever 0.7 (Apache-2.0), Virtuoso 7.2 (GPL) |
| Rules and ontologies | owlrl 7.6.2 (W3C), reasonable 0.4.4 (BSD), owlready2 0.51 (LGPL), ELK 0.6 (Apache-2.0), Soufflé 2.5 (UPL), Nemo 0.10 (Apache-2.0), LogMap (Apache-2.0), AgreementMakerLight 3.2 (Apache-2.0) |
| SHACL | pySHACL 0.40.2 (Apache-2.0), TopBraid SHACL 1.5 (Apache-2.0), RDF4J, Jena |
| Linear programs | HiGHS 1.16 (MIT), SoPlex 8.1 and SCIP 10.1 (Apache-2.0), OR-Tools 9.15 (Apache-2.0), QSopt_ex (LGPL), cddlib (GPL), SymPy 1.14 (BSD), Z3 5.5 (MIT) |
| Browsers | graphology 0.26 (MIT), Cytoscape.js 3.35 (MIT), sigma.js 4.1 (MIT), Oxigraph (MIT or Apache-2.0), DuckDB (MIT), Pyodide 314 (MPL) |

Something wrong or out of date? [An issue](https://github.com/yoichiozaki/chronograph/issues) helps.

## How this was measured

<!-- ALTERNATIVES environment:START -->
<!-- ALTERNATIVES environment:END -->

- The network has 20,000 nodes and 120,000 edges with random weights, a scenario ten changes: new and closed roads, slower
  and faster ones. The company has 2,000 people, about 10,000 triples.
- Each tool does a job as somebody would write it who knows the tool: with arrays where it takes them, with its own dynamic
  algorithms, and with changes that are taken back where that is faster than a copy. [The code](https://github.com/yoichiozaki/chronograph/blob/main/scripts/bench_alternatives.py)
  is there to be checked, and improved.
- A job runs in a process of its own, alone on the machine. Building the graph is not part of the time. All answers are compared, and
  a difference stops the run.
- Only NetworKit uses several threads.
- The machine is one of GitHub's, which are shared with others. Compare the columns, not the digits.
- [CI](verification.md) runs a small size of everything with every change, so the answers still agree.

```bash
uv pip install -r requirements-alternatives.txt        # beside the wheel, in an environment of its own
python scripts/bench_alternatives.py --runs 5
```
