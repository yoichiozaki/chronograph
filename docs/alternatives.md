# Compared with other tools

Most of what Chronograph does can be done with other software. This page takes the jobs one by one: how others do
them, what is hard about that, what Chronograph does instead, and what you gain. It also says when another tool is
the better choice, and that is not rare.

The claims are checked. The examples run in the tests, also those that show what goes wrong elsewhere.
[A script](https://github.com/yoichiozaki/chronograph/blob/main/scripts/bench_alternatives.py) does every measured
job with each tool, compares the answers, and makes the tables ([how](#how-this-was-measured)).

<!-- ALTERNATIVES summary:START -->
| | Chronograph | The best of the others | |
| --- | ---: | ---: | --- |
| A what-if scenario: ten changes to a network, and which distances they change | 0.048 ms | NetworKit: 0.11 ms | **2.3 times** less |
| One change of a stream, and a distance after it | 5.6 µs | NetworKit: 4.6 µs | 1.2 times more |
| Memory for one more version | 15 KiB | pyrsistent: 13 KiB | 1.2 times more |
| What has changed between two versions | 0.0032 ms | SciPy: 1.5 ms | **450 times** less |
| Another version in a repository on disk | 1.4 ms | DoltLite: 0.51 ms | 2.8 times more |
| Code for NetworkX as it is: betweenness from 100 nodes | 117 ms | nx-parallel: 3,812 ms | **33 times** less |
| The answer of a SPARQL query after a change | 0.14 ms | Oxigraph: 1.9 ms | **14 times** less |
| The answer of a Cypher query after a change | 0.066 ms | Ladybug: 2.7 ms | **41 times** less |
| All inferences (OWL 2 RL) after a change | 0.53 ms | reasonable: 164 ms | **310 times** less |
| A SHACL report after a change | 0.019 ms | pySHACL: 283 ms | **15,000 times** less |
| Reading a Turtle file | 8.8 ms | Oxigraph: 14 ms | **1.6 times** less |
| All distances in a graph that does not change | 8.8 ms | NetworKit: 5.4 ms | 1.6 times more |
| PageRank of a graph that does not change | 14 ms | NetworKit: 3.5 ms | 3.9 times more |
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
| [speed up code for NetworkX](#code-written-for-networkx) | write it again for igraph or NetworKit, or a backend for some functions | numbers for nodes, other names and defaults, another one of two shortest paths | the code stays, and so do its results |
| [read and query RDF](#rdf-and-sparql) | Oxigraph, rdflib | nothing, until there is a second version | the same, with versions |
| [keep an answer up to date](#answers-that-stay-up-to-date) | ask again, or RDFox, Materialize, Feldera | the whole query each time, or another server | the index moves, and says which rows came and went |
| [keep inferences up to date](#inferences-when-something-is-taken-back) | owlrl, reasonable; RDFox, GraphDB | what was inferred stays when its reason goes | only what depends on the change |
| [keep data valid](#validation-after-every-change) | pySHACL; RDF4J, GraphDB | which nodes does a change concern? | only those that it concerns |
| [branch a knowledge graph](#branches-of-a-knowledge-graph) | Fluree | licence; reasoning in full after a removal | all of the above on every branch |
| [make one ontology of two](#two-ontologies-in-one) | LogMap or AgreementMakerLight, a merge, a reasoner | a chain of programs that starts again when a source changes | one library, and new releases are merged into the result |
| [get exact and repeatable results](#exact-and-repeatable-results) | round, set seeds, use one thread | floats, and orders that depend on history | exact integers, ties by ID |
| [solve linear programs exactly](#exact-linear-programs) | SoPlex or SCIP, built with GMP | tolerances; building it | in the wheel, with a certificate |
| [stop what takes too long](#a-computation-that-takes-too-long) | Ctrl+C; a process that is killed | a thread cannot be stopped, a process needs the graph first | a time limit, or a word from another thread |
| [compute in a browser](#in-a-browser) | several libraries, or Python in the browser | algorithms, queries and rules in different ones | one module |
| [compute on a graphics card](#on-a-graphics-card) | cuGraph, Gunrock | the cards of one or two vendors, and their tools | any card, and the results of the processor |

## What-if scenarios

*Close this road, open that one: what changes?* – for many plans, each on top of the same network.

**Elsewhere.** NetworkX, igraph, rustworkx and SciPy: copy the graph, change the copy, compute again. Or change the
graph, compute, and take the changes back. NetworKit has algorithms that follow changes, removals included
(`DynDijkstra` and others): both the graph and the algorithm have to be told each change, and its opposite afterwards.

**What is hard.**

- With a copy, a scenario costs what the whole graph costs, however small the change.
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
|  | a scenario, ms |
| --- | ---: |
| **Chronograph**: an index that moves to a branch | 0.048 |
| NetworKit: dynamic Dijkstra, edits and then their inverses | 0.11 |
| NetworKit: a copy and Dijkstra | 9.9 |
| SciPy: a changed matrix and Dijkstra | 6.2 |
| rustworkx: a copy and Dijkstra | 16 |
| igraph: a copy and Dijkstra | 37 |
| NetworkX: edits, Dijkstra, and the edits taken back | 123 |
<!-- ALTERNATIVES scenarios:END -->

[See it live](https://yoichiozaki.github.io/chronograph/demo/beside/): a program written by hand and Chronograph close
every road of a town, side by side in your browser. Use the arrow keys on the slider to inspect any open road,
even before the comparison starts. With reduced motion on, press **Go on** to start the comparison.

**Take the other tool** for a graph of a few thousand edges or a handful of scenarios (a copy is fast enough), and for
changes that concern most of the graph ([where indexes do not pay](performance.md)).

## A stream of changes

*Links appear, disappear and change all the time. What is the distance now?*

**Elsewhere.** NetworKit's dynamic algorithms; Materialize, Feldera or Differential Dataflow, which keep recursive
queries up to date, removals included; Memgraph's online algorithms, in its Enterprise edition.

**What is hard.**

- There is one state: the last one. "How was it at two o'clock?" or "what if this link had not failed?" needs
  something else beside it.
- Few algorithms can do it, and each has its own limits. NetworKit's `DynAPSP` and `DynBetweenness` take new edges and
  lower weights only.
- A streaming engine is a server or a program to compile, and the graph algorithm has to be written as a recursive
  query.

**Here.** Every change can be a version of its own ([recipe](recipes.md#keep-a-live-index-over-a-stream-of-changes)).
The index of the version before stays valid, so the past can be asked, compared and branched. Where an update would
cost more than a new computation, the index [computes anew and says so](semantics.md#work-budgets).

<!-- ALTERNATIVES stream:START -->
|  | a change, µs | one in twenty takes longer than, µs | versions kept |
| --- | ---: | ---: | ---: |
| **Chronograph**: every change is a version, and the index moves to it | 5.6 | 11 | all |
| NetworKit: dynamic Dijkstra | 4.6 | 11 | the last one |
| NetworKit: Dijkstra up to the node | 2,174 | 2,221 | the last one |
| rustworkx: Dijkstra up to the node | 4,126 | 4,281 | the last one |
<!-- ALTERNATIVES stream:END -->

For a service that needs only recent history, the [longer run](performance.md#mixed-updates-on-one-history)
compares the default and dynamic policies on the same changes, including p99, rebuilds and memory
with periodic cuts of history.

Which results can follow changes, removals included, without being computed anew:

| | Chronograph | NetworKit 11.3 |
| --- | --- | --- |
| distances from a node | yes | yes |
| connected components | yes | yes |
| strongly connected components, and who reaches whom | yes | – |
| triangles and clustering | yes | – |
| core numbers | yes | – |
| maximum flow and minimum cut | yes | – |
| minimum spanning forest | yes | – |
| dominator tree | yes | – |
| PageRank | yes, with a bound for its error | – |
| any function of a node and what is around it | yes | – |
| betweenness | – | approximately |
| the nodes with the greatest closeness or Katz centrality | – | yes |
| matchings | – | yes, approximate ones |

A streaming engine can follow whatever can be written as its query.

**Take the other tool** when only the present counts, or for centralities. [Constellation](constellation.md) shows what
the versions are good for.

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
|  | a version, ms | a diff, ms | a version, KiB |
| --- | ---: | ---: | ---: |
| **Chronograph**: a commit | 0.033 | 0.0032 | 15 |
| pyrsistent: nested persistent maps | 0.19 | 23 | 13 |
| SciPy: the arrays of a matrix | 0.95 | 1.5 | 1,503 |
| rustworkx: a copy | 1.9 | 108 | 3,128 |
| igraph: a copy | 25 | 94 | 5,106 |
| NetworKit: a copy | 4.9 | 110 | 6,573 |
| NetworkX: a copy | 222 | 180 | 37,646 |
<!-- ALTERNATIVES versions:END -->

The persistent maps here have only the edges that leave a node. A version of Chronograph also has those that arrive, and
the list of what has changed.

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
| The two branches | **Chronograph** | NetworkX: 30 lines for a three-way merge, from the version that was merged last | Git: a file of nodes and one of edges, a line for each | DoltLite: tables with foreign keys, `dolt_merge` |
| --- | --- | --- | --- | --- |
| each changes another edge, and the two are next to each other in a table | right | right | refused | right |
| each changes another attribute of the same node | right | right | refused | right |
| both give one edge another weight | reported | reported | reported | reported |
| one deletes a node, the other one links to it | reported | reported | **wrong** | reported |
| a branch is merged again, after we have taken back what it had changed | right | right | right | right |
| the two have merged each other at the same time, and then we take back what was ours | right | **wrong** | right | right |
<!-- ALTERNATIVES merges:END -->

- Git compares lines. Two edges that are next to each other in the file are one conflict for it, and an edge to a node that
  the other side has deleted is none: the result has a link to nothing.
- A merge of your own starts from the version that was merged last. After two branches have merged each other, there are two
  such versions, and with either of them a change that was taken back returns.
- DoltLite, with a foreign key for each end of an edge, gets all six right. It is a database: whatever computes on the
  graph is elsewhere, and starts again with the merged tables.
- A decision should last. When a branch moves to a newer base, Git drops its merges, or makes them again, and then
  [its manual](https://git-scm.com/docs/git-rebase#Documentation/git-rebase.txt---rebase-mergesrebase-cousinsno-rebase-cousins)
  says: "Any resolved merge conflicts or manual amendments in these merge commits will have to be resolved/re-applied
  manually."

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

What a merge has decided [stays decided](semantics.md#settling-conflicts), also when `rebase` or `publish` makes it
again on what others have done in the meantime:

```python
later = theirs.branch()
later.add_edge("c", "a", 1)
moved = cg.rebase(merged, later.commit("somebody goes on"))    # asks nothing
assert moved.weight("a", "b") == 9 and moved.has_edge("c", "a")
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

[`serve`](semantics.md#replication-over-http) shares the directory with other machines, by `https://` if a proxy is in
front of it, and can [refuse a push that breaks your rules](semantics.md#a-server-that-checks-what-is-pushed). A long history
goes [into few files](semantics.md#packs-for-long-histories), and what a disk has lost comes back
[from another copy](semantics.md#check-and-repair).

<!-- ALTERNATIVES shared:START -->
|  | a version, ms | loading one, ms | a version on disk, KiB |
| --- | ---: | ---: | ---: |
| **Chronograph**: `publish` to a repository | 1.4 | 76 | 0.20 |
| Git: a file with a line for each edge, and `git commit` | 284 | 110 | 764 |
| NetworkX: a pickle for each version | 85 | 82 | 2,916 |
| DoltLite: a table of edges, and `dolt_commit` | 0.51 | 132 | 86 |
<!-- ALTERNATIVES shared:END -->

A version that `publish` returns is there after a power failure: it waits for the disk about five times for each. DoltLite
waits twice, and Git, as it comes, not at all.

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

## Code written for NetworkX

*The program works. It is only too slow, or somebody asks how things were last week.*

**Elsewhere.** Write it again for igraph, rustworkx or NetworKit. Or leave it as it is, and let NetworkX hand its calls to
[a backend](https://networkx.org/documentation/stable/backends.html): nx-parallel runs loops in several processes,
nx-cugraph computes on cards of NVIDIA, nx-arangodb and nx-neptune in a database and in a service of AWS.

**What is hard.**

- In another library nodes are numbers, functions have other names, arguments and defaults, and of two shortest paths the
  other one comes out. Then a test fails although nothing is wrong:

```python
import networkx as nx
import rustworkx

roads = nx.Graph([("home", "bridge"), ("home", "tunnel"), ("bridge", "work"), ("tunnel", "work")])
assert nx.dijkstra_path(roads, "home", "work") == ["home", "bridge", "work"]

again = rustworkx.PyGraph()
number = {name: again.add_node(name) for name in roads}
again.add_edges_from([(number[u], number[v], 1) for u, v in roads.edges])
paths = rustworkx.dijkstra_shortest_paths(again, number["home"], number["work"])
assert [again[i] for i in paths[number["work"]]] == ["home", "tunnel", "work"]
```

- nx-parallel has 39 functions, which do the same for many nodes or pairs. A single search stays as slow as it is.
  nx-cugraph needs a card, and [was deprecated](https://docs.rapids.ai/api/cugraph/stable/nx_cugraph/supported-algorithms/)
  in December 2026.
- A graph of NetworkX has one state. Who asks for last week needs a copy from last week.

**Here.** With `backend="chronograph"`, or with two variables in the environment for a program that nobody touches, [247
functions](networkx.md) run natively. What they return is what NetworkX returns: the same nodes and types, the same one of
two shortest paths, the same order. And every version is a graph for them, one from last week or from a branch:

```python
import networkx as nx

import chronograph as cg

roads = nx.Graph([("home", "bridge"), ("home", "tunnel"), ("bridge", "work"), ("tunnel", "work")])
assert nx.dijkstra_path(roads, "home", "work", backend="chronograph") == ["home", "bridge", "work"]

monday = cg.from_networkx(roads)
work = monday.branch()
work.remove_edge("home", "bridge")
today = work.commit("the bridge is closed")
assert nx.dijkstra_path(today, "home", "work") == ["home", "tunnel", "work"]
assert nx.dijkstra_path(monday, "home", "work") == ["home", "bridge", "work"]
```

<!-- ALTERNATIVES networkx:START -->
|  | betweenness from 100 nodes, ms | PageRank, ms | all distances from a node, ms |
| --- | ---: | ---: | ---: |
| **Chronograph**: `backend="chronograph"`, the first call | 117 | 72 | 75 |
| Chronograph: the same call again, for the same graph | 77 | 4.5 | 8.1 |
| nx-parallel: `backend="parallel"`, a process for each processor | 3,812 | – | – |
| NetworkX by itself | 8,019 | 147 | 121 |
<!-- ALTERNATIVES networkx:END -->

The first call converts the graph. That takes about as long as NetworkX needs to go through it once
([more numbers](networkx.md#numbers)).

**Stay with NetworkX** for small graphs; the backend leaves them to it by itself, if NetworkX may choose. A program that
changes its graph before each call converts it each time. The [library](library.md) and its [indexes](#what-if-scenarios) do
without that. And NetworkX has several hundred functions more than any backend.

## RDF and SPARQL

*Read a file, ask a question, write a file.*

**Elsewhere.** rdflib knows everything and takes its time. Oxigraph is fast, and can also keep the data on disk.
Neither makes this hard.

<!-- ALTERNATIVES rdf:START -->
|  | reading Turtle, ms | groups, ms | triangles, ms | writing N-Triples, ms |
| --- | ---: | ---: | ---: | ---: |
| **Chronograph** | 8.8 | 2.1 | 0.62 | 5.7 |
| Oxigraph (pyoxigraph), in memory | 14 | 1.9 | 2.3 | 3.5 |
| rdflib | 314 | 261 | 55 | 32 |
<!-- ALTERNATIVES rdf:END -->

**Take the other tool** if that is all you do, if the data do not fit into memory, or if you need GeoSPARQL or
full-text search. (For `SERVICE`, Chronograph calls [a function of yours](sparql.md#other-endpoints-service), which
makes the request.) From the second version on, the next sections begin.
[`rdf.from_rdflib` and `rdf.to_rdflib`](rdf.md#rdflib-graphs) lead there and back.

## Answers that stay up to date

*A dashboard shows the result of a query. The data change. Which rows are new?*

**Elsewhere.** Ask again, and compare the results. RDFox has
[delta queries](https://docs.oxfordsemantic.tech/transactions.html#delta-queries), without `OPTIONAL`, `NOT EXISTS`,
groups and paths. For SQL there are Materialize and Feldera, for patterns in streams Quine and Drasi.

**What is hard.** Asking again costs the whole query each time, and tells the rows but not which of them are new. The
others are servers or libraries for another language, some of them under a commercial or restricted licence, and they
follow one state.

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
|  | the change, ms | the answer after it, ms |
| --- | ---: | ---: |
| **Chronograph**: a standing query | 0.060 | 0.14 |
| Chronograph: the query, asked again | 0.063 | 1.3 |
| Oxigraph (pyoxigraph): the query, asked again | 0.027 | 1.9 |
| rdflib: the query, asked again | 3.6 | 161 |
<!-- ALTERNATIVES answers:END -->

The same question to a property graph, in Cypher. The change is one statement, too:

<!-- ALTERNATIVES patterns:START -->
|  | the change, ms | the answer after it, ms |
| --- | ---: | ---: |
| **Chronograph**: a standing query | 0.096 | 0.066 |
| Chronograph: the query, asked again | 0.11 | 1.4 |
| Ladybug (successor of Kùzu): the query, asked again | 0.35 | 2.7 |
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
|  | the first time, ms | the change, ms | the answer after it, ms |
| --- | ---: | ---: | ---: |
| **Chronograph**: `reasoner.at` | 151 | 0.14 | 0.53 |
| reasonable: `update_graph` and `reason` | 170 | 3.8 | 164 |
| owlrl: the closure again | 5,205 | 3.9 | 5,250 |
<!-- ALTERNATIVES reasoning:END -->

Rules of your own follow the data in the same way, in [Datalog](datalog.md). Soufflé and Nemo evaluate a program as a
whole, and DDlog, which followed changes, [is archived](https://github.com/vmware-archive/differential-datalog).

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
[check of a shared branch](shacl.md#a-gate-for-a-shared-graph), or of
[everything that is pushed to a server](semantics.md#a-server-that-checks-what-is-pushed), it keeps wrong data out, also
when two changes are wrong only together:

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
|  | the first time, ms | the change, ms | the answer after it, ms |
| --- | ---: | ---: | ---: |
| **Chronograph**: `validator.at` | 4.3 | 0.052 | 0.019 |
| pySHACL: the validation again | 282 | 3.7 | 283 |
<!-- ALTERNATIVES validation:END -->

**Take the other tool** for a store that runs on RDF4J already, and pySHACL for its rules and its extensions in Python
and JavaScript.

## Branches of a knowledge graph

*Two curators work on an ontology for a week. Then it becomes one again.*

**Elsewhere.** [Fluree](https://github.com/fluree/db) comes closest: it runs in the process, has branches and merges, asks
in SPARQL and Cypher, and checks SHACL. Quit Store puts RDF into Git, and has not been worked on for two years.

**What is hard.** Fluree's licence is not an open-source one: it forbids offering Fluree as a service. After a removal it
reasons in full. It has shortest paths, but no library of graph algorithms.

**Here.** Branches, merges, reasoning, validation and standing queries work together: each index moves to each branch, and
to the merged version. The [Ontology Studio](ontology-studio.md) shows all of it.

<!-- ALTERNATIVES branches:START -->
|  | a branch, ms | its updates, ms | a query, ms | a merge, ms |
| --- | ---: | ---: | ---: | ---: |
| **Chronograph** | 0.0022 | 0.16 | 2.1 | 0.13 |
| Fluree, in memory | 0.068 | 15 | 9.4 | 14 |
<!-- ALTERNATIVES branches:END -->

**Take Fluree** for data that do not fit into memory, for full-text and vector search, for access rights, or for a server.

## Two ontologies in one

*A zoo and a veterinary clinic name the same animals in their own ways. Make one model of both, and keep it up to date.*

**Elsewhere.** [LogMap](https://github.com/ernestojimenezruiz/logmap-matcher) and
[AgreementMakerLight](https://github.com/AgreementMakerLight/AML-Project) find what means the same, and drop matches that
contradict the ontologies. Newer matchers ask language models (OntoAligner, DeepOnto). ROBOT or the OWL API put the files
together, and a reasoner checks the result.

**What is hard.**

- It is a chain of programs, most of them in Java, which read files and write files. Why a match was dropped is for you to
  find out.
- People correct the result. Then a source has a new release, the chain starts again, and the corrections have to be
  carried over.

**Here.** [One library](ontology.md) matches, repairs and merges, and says why it has dropped what. Every step is a version,
so people can work on branches of it, and a new release of a source is merged into the result:

```python
names = """
PREFIX zoo: <http://zoo.example/>
PREFIX vet: <http://vet.example/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
"""
zoo = rdf.parse(names + """
zoo:Bird a owl:Class ; rdfs:label "Bird" .
zoo:Mammal a owl:Class ; rdfs:label "Mammal" ; owl:disjointWith zoo:Bird .
zoo:Bat a owl:Class ; rdfs:label "Bat" ; rdfs:subClassOf zoo:Mammal .
""", "turtle")
vet = rdf.parse(names + """
vet:Bird a owl:Class ; rdfs:label "Bird" .
vet:Bat a owl:Class ; rdfs:label "Bats" ; rdfs:subClassOf vet:Bird .
""", "turtle")
both = ontology.integrate(zoo, vet, ontology.align(zoo, vet))
(dropped,) = both.repair.removed                       # the bats: a mammal here, a bird there
assert dropped.correspondence.source == "http://zoo.example/Bat"
reasons = [step.fact for step in dropped.conflicts[0].explanation if step.kind == "asserted"]
assert ("http://zoo.example/Mammal", "http://www.w3.org/2002/07/owl#disjointWith", "http://zoo.example/Bird") in reasons

release = zoo.branch()
sparql.update(release, names + "INSERT DATA { zoo:Penguin a owl:Class ; rdfs:subClassOf zoo:Bird }")
updated = cg.merge(both.snapshot, release.commit("zoo 2.0"), implied_nodes=True)
assert ontology.reasoner(updated).is_subclass("http://zoo.example/Penguin", "http://vet.example/Bird")
```

Most RDF stores suggest a graph for each source. Then both ontologies are
[graphs of one dataset](ontology.md#two-ontologies-in-one-dataset), and the model is a third one:

```python
sources = rdf.parse(f"""
<urn:zoo> {{ {rdf.serialize(zoo, "ntriples")} }}
<urn:vet> {{ {rdf.serialize(vet, "ntriples")} }}
""", "trig")

def model(dataset):
    graphs = {"left_graph": "urn:zoo", "right_graph": "urn:vet"}
    found = ontology.align(dataset, dataset, **graphs)
    return ontology.integrate(dataset, dataset, found, graph="urn:model", **graphs)

first = model(sources)
assert first.repair.removed[0].correspondence == dropped.correspondence
assert set(rdf.triples(first.snapshot, "urn:model")) == set(rdf.triples(both.snapshot))

release = first.snapshot.branch()                      # a new release: make the model anew
sparql.update(release, names + """
INSERT DATA { GRAPH <urn:zoo> { zoo:Penguin a owl:Class ; rdfs:subClassOf zoo:Bird } } ;
CLEAR GRAPH <urn:model>""")
second = model(release.commit("zoo 2.0"))
assert ontology.reasoner(second.snapshot, graph="urn:model").is_subclass(
    "http://zoo.example/Penguin", "http://vet.example/Bird")
```

**Take the other tool** when the matches themselves decide. LogMap finds more: F1 0.88 against our
[0.86](ontology.md#alignment) on the [anatomy track](https://oaei.ontologymatching.org/2025/results/anatomy/index.html) of
the yearly evaluation of such systems, and the best ones reach 0.95. It also handles hundreds of thousands of classes.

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

**Take the other tool** for large programs (HiGHS) and for more than some dozens of integer variables (SCIP, HiGHS):
those here are for [small programs](linear-programming.md#where-it-ends) whose answer has to be exact and proved.

## A computation that takes too long

*The client has gone, or its second is over. Stop, and answer the next one.*

**Elsewhere.** Ctrl+C stops igraph and NetworKit. rustworkx, SciPy and Oxigraph come back when they are done. For a time
limit, a computation gets a process of its own, which is killed. Database servers have limits for their queries.

**What is hard.**

- A thread cannot be stopped from outside, and Ctrl+C is meant for the whole program, not for one of its requests.
- A process of its own needs the graph first, and that can take longer than the computation.

**Here.** A block of code gets a [time limit](python-api.md#stopping-long-calls), in any thread, or a token with which
another thread stops it. Nothing is half done then, and the graph is as it was:

```python
from chronograph import algorithms, generators

network = generators.gnp_random_graph(3_000, 0.002, seed=7)
try:
    with cg.cancellation(timeout=0.01):                                    # seconds
        algorithms.betweenness_centrality(network)
    raise AssertionError("nobody is that fast")
except cg.ComputationTimeoutError:
    assert network.node_count == 3_000
```

Half a second after a long computation has begun, somebody presses Ctrl+C, or its time is up. How long does it go on?

<!-- ALTERNATIVES stop:START -->
|  | it ends after Ctrl+C, ms | it ends after its time limit, ms |
| --- | ---: | ---: |
| **Chronograph**: the betweenness of all nodes | 2.0 | 0.86 |
| igraph: the same | 1.4 | – |
| NetworKit: the same | 24 | – |
| NetworkX: the same | 0.13 | – |
| rustworkx: the same | 29,093 | – |
| SciPy: Dijkstra from a thousand nodes | 5,262 | – |
| **Chronograph**: a SPARQL query with millions of rows | 0.71 | 0.89 |
| Oxigraph (pyoxigraph): the same | 4,419 | – |
| rdflib: the same | 0.15 | – |
<!-- ALTERNATIVES stop:END -->

**Take the other tool** if Ctrl+C is all that you need. igraph notices it at once, Chronograph looks twenty times a second.

## In a browser

*No server: the page itself computes.*

**Elsewhere.** graphology and Cytoscape.js have graph algorithms, Oxigraph has SPARQL, DuckDB with DuckPGQ has patterns in
SQL, DoltLite has versions of tables, and Pyodide runs NetworkX and igraph.

**What is hard.** Algorithms, queries, rules and versions come from different libraries, with a copy of the graph for
each, and none of them carries an answer from one version to the next. Pyodide first loads a Python of several megabytes.

**Here.** [One WebAssembly module](wasm.md) without dependencies has everything on this page except repositories, and gives
the same answers as in Python. The [demos](https://yoichiozaki.github.io/chronograph/demo/beside/) run on it.

**Take the other tool** to draw graphs (sigma.js, Cytoscape.js); they go well with it.

## On a graphics card

*A million nodes. Let the graphics card do it.*

**Elsewhere.** NVIDIA's [cuGraph](https://docs.nvidia.com/cugraph/latest/) has about thirty algorithms, also for several
cards and machines. [Gunrock](https://github.com/gunrock/gunrock) runs on cards of NVIDIA and AMD.

**What is hard.**

- cuGraph needs a card of NVIDIA, and Linux or its subsystem in Windows. Gunrock is a C++ library, which you build with the
  tools of the vendor.
- A program for such a card cannot be tested where there is none, for example on most machines of a CI service.

**Here.** [Four kernels](gpu.md), for breadth-first levels, shortest paths, components and PageRank, run on every card that
has Vulkan, DirectX 12 or Metal, and with a software driver on the processor: so CI tests them with every change. Distances
and components are exact, and equal to those of the functions for the processor. With a million nodes and five million
edges, a small card from 2019 [finds all distances](gpu.md#performance) in 52 ms instead of 885. They are part of the Rust
library, not of the Python package.

**Take the other tool** for more than these four, or for more than one card: cuGraph.

## One graph that does not change

Here Chronograph has no advantage. Its graphs share parts with other versions, their nodes have names, and ties are
broken by name. Compact arrays do without all that: NetworKit, which also uses several threads, is faster at nearly
everything, igraph at some things by far, and rustworkx is about as fast as Chronograph:

<!-- ALTERNATIVES static:START -->
| ms | **Chronograph** | rustworkx | igraph | NetworKit |
| --- | ---: | ---: | ---: | ---: |
| breadth-first search, all levels | 3.5 | 3.1 | 2.3 | 1.9 |
| Dijkstra, all distances | 8.8 | 12 | 11 | 5.4 |
| strongly connected components | 4.1 | 5.4 | 0.85 | 1.9 |
| PageRank to 10⁻⁹ | 14 | 15 | 13 | 3.5 |
| connected components | 1.6 | 6.3 | 0.83 | 1.5 |
| core numbers | 5.1 | 27 | 3.5 | 1.1 |
| number of triangles | 8.5 | 16 | 4.7 | 5.1 |
| minimum spanning tree | 12 | 8.7 | 24 | 9.8 |
| bridges | 2.3 | 6.0 | 6.2 | 9.7 |
| maximum flow between two nodes | 35 | – | 16 | 19 |
<!-- ALTERNATIVES static:END -->

So use both: [`to_csr`](recipes.md#hand-a-version-to-scipy-igraph-rustworkx-or-networkit) hands a version to SciPy, igraph,
rustworkx or NetworKit.

## What we have not found elsewhere

For each part there is another tool, as the sections above show: incremental algorithms, incremental reasoning, branches,
merges. What we have not found, in more than eighty tools that we looked at ([most of them](#the-tools)), is a library in
which they work together: **the answers of algorithms, queries, rules and validation follow versions that are edited independently and merged
again, removals included** – in your process, and under a permissive licence. If you know one, please
[tell us](https://github.com/yoichiozaki/chronograph/issues).

## What others do better

- **Maturity.** Chronograph is young and [not released yet](release-checklist.md). NetworkX, igraph, SciPy, rdflib, Neo4j or
  Dolt have been in use for years.
- **Size.** Every version has to fit into the memory of one process. Oxigraph, Ladybug, Fluree and Dolt keep data on disk;
  Neo4j, GraphDB and others run on clusters.
- **Speed on one graph**, see [above](#one-graph-that-does-not-change), and NVIDIA's cuGraph
  [on several GPUs](#on-a-graphics-card).
- **Reach.** SQL (Dolt, DuckDB), full-text and vector search (Fluree, Ladybug), GeoSPARQL (GraphDB, Jena), statistical
  models of networks (graph-tool), OWL 2 DL (HermiT, Pellet), integer programs with hundreds or thousands of variables (SCIP, HiGHS), drawing.
- **Working together** on a hosted service, with reviews: GitHub, DoltHub.

## The tools

As we found them on 2026-12-29, in their documentation and source code. Those that this page measures have a version in the
[last section](#how-this-was-measured).

| For | Tools |
|---|---|
| Graph algorithms | NetworkX 3.7 (BSD) and nx-parallel 0.4 (BSD), igraph 1.0.0 (GPL), rustworkx 0.18.1 (Apache-2.0), NetworKit 11.3 (MIT), graph-tool 4.7 (LGPL), SciPy 1.18.1 (BSD), cuGraph 26.12 (Apache-2.0) |
| Following changes | Differential Dataflow 0.26 (MIT), Feldera (MIT and commercial), Materialize (BSL), RisingWave (Apache-2.0), Drasi 0.9 (Apache-2.0), Quine (MIT with Commons Clause) |
| Versions | Git, DVC 3.68 (Apache-2.0), lakeFS 1.89 (BSL), Dolt 2.9.1 (Apache-2.0), DoltLite 0.51.20 (Apache-2.0, beta), TerminusDB 12.0.9 (Apache-2.0), Fluree 5.0.3 (BSL), Datomic 1.0 (binaries under Apache-2.0), XTDB 2.2 (MPL), Raphtory 0.19.8 (GPL), pyrsistent (MIT) |
| Graph databases | Neo4j 2026.11 (GPL and commercial), Memgraph 3.14 (BSL and commercial), Ladybug 0.24 (MIT, the successor of Kùzu, which was archived in 2025), FalkorDB 6.4 (SSPL or AGPL), ArangoDB 4.0 (BSL), Grafeo 0.6 (Apache-2.0) |
| RDF | rdflib 7.6.0 (BSD), Oxigraph 0.5.14 (MIT or Apache-2.0), Jena 6.4 (Apache-2.0), RDF4J 6.1 (BSD), GraphDB 11.5, Stardog 12.3 and RDFox 7.7 (commercial), QLever 0.7 (Apache-2.0), Virtuoso 7.2 (GPL) |
| Rules and ontologies | owlrl 7.6.2 (W3C), reasonable 0.4.4 (BSD), owlready2 0.51 (LGPL), ELK 0.6 (Apache-2.0), Soufflé 2.5 (UPL), Nemo 0.10 (Apache-2.0), LogMap (Apache-2.0), AgreementMakerLight 3.2 (Apache-2.0) |
| SHACL | pySHACL 0.40.2 (Apache-2.0), TopBraid SHACL 1.5 (Apache-2.0), RDF4J, Jena |
| Linear programs | HiGHS 1.16 (MIT), SoPlex 8.1 and SCIP 10.1 (Apache-2.0), OR-Tools 9.15 (Apache-2.0), QSopt_ex and cddlib (GPL), SymPy 1.14 (BSD), Z3 5.5 (MIT) |
| Browsers | graphology 0.26 (MIT), Cytoscape.js 3.35 (MIT), sigma.js 4.1 (MIT), Oxigraph (MIT or Apache-2.0), DuckDB (MIT), Pyodide 314 (MPL) |

Something wrong or out of date? [An issue](https://github.com/yoichiozaki/chronograph/issues) helps.

## How this was measured

<!-- ALTERNATIVES environment:START -->
Measured on 2026-12-30 at commit `05dfe9c5`: Linux x86_64, AMD EPYC 7763 64-Core Processor, 4 logical processors, CPython 3.13.18; medians of 5 processes. Versions: chronograph-vg 0.5.0, doltlite 0.51.20, fluree 5.0.3, igraph 1.0.0, ladybug 0.24.0, networkit 11.3, networkx 3.7, numpy 2.5.5, nx-parallel 0.4, owlrl 7.6.2, pyoxigraph 0.5.14, pyrsistent 0.20.0, pyshacl 0.40.2, rdflib 7.6.0, reasonable 0.4.4, rustworkx 0.18.1, scipy 1.18.1, git 2.56.1.
<!-- ALTERNATIVES environment:END -->

- The network has 20,000 nodes and 120,000 edges with random weights, a scenario ten changes: new and closed roads, slower
  and faster ones. The company has 2,000 people, about 10,000 triples.
- Each tool does a job as somebody would write it who knows the tool: with arrays where it takes them, with its own dynamic
  algorithms, and with changes that are taken back where that is faster than a copy. [The code](https://github.com/yoichiozaki/chronograph/blob/main/scripts/bench_alternatives.py)
  is there to be checked, and improved.
- A job runs in a process of its own, alone on the machine. Building the graph is not part of the time. All answers are compared, and
  a difference stops the run.
- NetworKit uses several threads, nx-parallel several processes, and Chronograph several threads for the betweenness.
- The machine is one of GitHub's, which are shared with others. Compare the columns, not the digits.
- [CI](verification.md) runs a small size of everything with every change, so the answers still agree.

```bash
uv pip install -r requirements-alternatives.txt        # beside the wheel, in an environment of its own
python scripts/bench_alternatives.py --runs 5
gh workflow run bench.yml -f profile=alternatives      # or on a machine of GitHub, in a repository of your own
```
