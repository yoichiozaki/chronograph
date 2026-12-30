# Recipes

Task-oriented examples. Every `python` block on this page runs, in order, in the test suite
(`tests/python/test_docs.py`), so the snippets stay correct. They share this setup:

```python
import chronograph as cg

def road_network() -> cg.Snapshot:
    """A small undirected road network with travel times in minutes."""
    return cg.from_edges(
        [
            ("depot", "north", 4), ("depot", "south", 6), ("north", "harbor", 5),
            ("south", "harbor", 2), ("north", "airport", 9), ("harbor", "airport", 3),
            ("south", "mall", 4), ("mall", "airport", 8),
        ],
        directed=False,
        message="baseline network",
    )

base = road_network()
```

## Rank what-if scenarios against one baseline

Branch once per scenario (`O(1)` each), advance one baseline index into every branch and rank the
scenarios by how much they change the travel times. `distances()` lists only the reachable
destinations, so a sum over it would count a closure that cuts destinations off as a saving:
compare travel times only between scenarios that reach the same destinations as the baseline, and
report the scenarios that lose or gain destinations separately instead of ranking them. Insertions
and cost decreases update incrementally under either policy; the dynamic policy also repairs
closures and slowdowns.

```python
candidates = {
    "new bridge depot-harbor": [("add_edge", "depot", "harbor", 3)],
    "faster north road": [("set_weight", "depot", "north", 2)],
    "harbor closure": [("remove_edge", "north", "harbor"), ("remove_edge", "south", "harbor")],
    "airport and mall closed": [
        ("remove_edge", "north", "airport"), ("remove_edge", "harbor", "airport"),
        ("remove_edge", "mall", "airport"), ("remove_edge", "south", "mall"),
    ],
    "ferry to a new island": [("add_node", "island"), ("add_edge", "harbor", "island", 7)],
}
baseline = cg.sssp(base, "depot", policy="dynamic")
before = baseline.distances()                              # reachable destinations only
ranked, reach_changed = [], {}
for name, edits in candidates.items():
    work = base.branch()
    for op, *args in edits:
        getattr(work, op)(*args)
    scenario = baseline.at(work.commit(name))
    assert scenario.mode == "incremental"
    after = scenario.distances()
    lost, gained = sorted(before.keys() - after.keys()), sorted(after.keys() - before.keys())
    if lost or gained:                                     # other destinations: not a time change
        reach_changed[name] = (lost, gained)
    else:
        ranked.append((sum(after.values()) - sum(before.values()), name))

ranked.sort()                                              # biggest total saving first
assert [name for _, name in ranked] == ["new bridge depot-harbor", "faster north road", "harbor closure"]
assert reach_changed == {
    "airport and mall closed": (["airport", "mall"], []),
    "ferry to a new island": ([], ["island"]),
}
for delta, name in ranked:
    print(f"{name:26} total travel time change {delta:+4d} min")
for name, (lost, gained) in reach_changed.items():
    print(f"{name:26} no longer reaches {lost}, newly reaches {gained}")
```

`baseline.diff(scenario)` lists exactly which destinations got closer or farther, with `None` for
one that is not reachable in one of the two versions; nodes that only one version has are not in
it, which is why the example compares the reachable sets.

## Keep a live index over a stream of changes

Commit each batch of changes and move the index forward. With `policy="dynamic"` closures and
slowdowns are repaired incrementally; `stats` shows the work done and, for the rare rebuild, why.

```python
live = cg.sssp(base, "depot", policy="dynamic")
feed = [
    [("set_weight", "south", "harbor", 7)],                  # congestion
    [("remove_edge", "north", "airport")],                   # closure
    [("add_edge", "depot", "mall", 3)],                      # new road
    [("set_weight", "south", "harbor", 2)],                  # congestion cleared
]
work = base.branch()
for i, batch in enumerate(feed):
    for op, *args in batch:
        getattr(work, op)(*args)
    live = live.at(work.commit(f"update {i}"))
    fresh = cg.sssp(live.snapshot, "depot")
    assert live.distances() == fresh.distances()              # always exact
    print(i, live.mode, live.stats["scanned_edges"], live.stats["reason"])
```

## Follow a stream that never ends

Give every event its own version, with exact answers in each, and still run for months: a snapshot
keeps the changes of all commits before it, so start a new history every so often
(`without_history`, `O(1)`) and keep the last versions of as many finished stretches as you want to
be able to look back.

```python
from collections import deque

STRETCH, KEEP = 1_000, 3                                  # events per history, finished histories kept

city = cg.Graph(directed=False)
city.add_nodes(["depot", "bridge", "tunnel", "shop"])
city.add_edges([("depot", "bridge", 300), ("bridge", "shop", 200), ("depot", "tunnel", 250), ("tunnel", "shop", 270)])
now = city.commit("start", timestamp=0)
route = cg.sssp(now, "depot", policy="dynamic")
finished: deque[cg.Snapshot] = deque(maxlen=KEEP)

for second in range(1, 10_001):                           # one speed measurement per second
    road = ("depot", "bridge") if second % 2 else ("tunnel", "shop")
    city.set_weight(*road, 240 + second * 37 % 120)
    now = city.commit(timestamp=second)
    route = route.at(now)                                 # exact after every single event
    if second % STRETCH == 0:
        finished.append(now)                              # drops the oldest stretch
        now = now.without_history()
        route = route.at(now)                             # moves along for free
        city = now.branch()


def at(second: int) -> cg.Snapshot:
    """The graph as it was, if it is still kept."""
    for last in [now, *reversed(finished)]:
        if (found := last.as_of(second)) is not None:
            return found
    raise LookupError(second)


assert at(7_500).timestamp == 7_500
assert at(9_999).weight("depot", "bridge") == 240 + 9_999 * 37 % 120
assert route.distances() == cg.sssp(now, "depot").distances()
try:
    at(6_000)                                             # the last three stretches begin at 7,000
except LookupError:
    pass
else:
    raise AssertionError("only three stretches are kept")
```

[Constellation](constellation.md) runs like this in a browser, with tens of thousands of events per
second.

If you publish every event to a repository instead, each is a file there: run `repo.pack()` from time to
time, for example with `repo.gc()` ([packs for long histories](semantics.md#packs-for-long-histories)).

## Distances to a destination (reverse index)

For "how far is every node from the airport" in a directed graph, index the reversed direction
instead of running one search per origin.

```python
one_way = cg.from_edges([("a", "b", 2), ("b", "airport", 5), ("a", "airport", 9), ("c", "a", 1)])
to_airport = cg.sssp(one_way, "airport", direction="reverse")
assert to_airport.distances() == {"a": 7, "airport": 0, "b": 5, "c": 8}
assert to_airport.path_to("c") == ["c", "a", "b", "airport"]        # in travel order
assert to_airport.tree()["a"] == "b"                                 # next hop towards the airport
```

## Watch connectivity during maintenance

```python
grid = cg.from_edges(
    [(f"r{r}c{c}", f"r{r}c{c + 1}", 1) for r in range(3) for c in range(2)]
    + [(f"r{r}c{c}", f"r{r + 1}c{c}", 1) for r in range(2) for c in range(3)],
    directed=False,
)
watch = cg.connectivity(grid, policy="dynamic")
maintenance = grid.branch()
maintenance.remove_edge("r0c0", "r0c1")                    # redundant link: stays connected
step = watch.at(maintenance.commit("close one link"))
assert (step.mode, step.component_count, step.stats["verified_removals"]) == ("incremental", 1, 1)
maintenance.remove_edges([("r0c0", "r1c0")])               # now r0c0 is cut off
step = step.at(maintenance.commit("close another"))
assert (step.mode, step.component_count) == ("rebuild", 2)
assert ["r0c0"] in step.components()
```

## Combine independent projects with a merge

Two teams branch from the same baseline. `merge` applies what the other side has changed since;
changes to the same road that disagree are reported, not overwritten.

```python
team_a = base.branch()
team_a.add_node("stadium")
team_a.add_edge("mall", "stadium", 2)
plan_a = team_a.commit("stadium access")
team_b = base.branch()
team_b.set_weight("depot", "south", 4)
plan_b = team_b.commit("widen depot-south")
combined = cg.merge(plan_a, plan_b, "both projects")
assert combined.parent_id == plan_a.version_id
assert combined.weight("depot", "south") == 4 and combined.has_edge("mall", "stadium")

team_c = base.branch()
team_c.set_weight("depot", "south", 9)
plan_c = team_c.commit("narrow depot-south")
try:
    cg.merge(combined, plan_c)
    raise AssertionError("expected a conflict")
except cg.MergeConflictError as exc:
    (conflict,) = exc.conflicts
    assert (conflict.edge, conflict.base, conflict.ours, conflict.theirs) == (("depot", "south"), 6, 4, 9)
```

A rule settles conflicts: one side wins, or a function decides about each. What it leaves is still
reported, so a rule can say what is known and leave the rest to a person
([what `resolve` does](semantics.md#settling-conflicts)):

```python
first = cg.merge(combined, plan_c, "as it was planned first", resolve="ours")
assert first.weight("depot", "south") == 4

def longer(conflict):                                      # the longer of two estimates is the safe one
    return conflict.settle(max(conflict.ours, conflict.theirs)) if conflict.kind == "edge" else None

safe = cg.merge(combined, plan_c, "the longer time", resolve=longer)
assert safe.weight("depot", "south") == 9 and safe.has_edge("mall", "stadium")
```

Team B goes on, and its branch is merged again. A merge starts from what was merged before, so it
brings only what is new. `merge_changes` shows that before anything is committed:

```python
team_b.set_weight("harbor", "airport", 2)
plan_b2 = team_b.commit("faster airport access")
review = cg.merge_changes(combined, plan_b2)
assert review.weight_changes == [("airport", "harbor", 3, 2)] and len(review) == 1
updated = cg.merge(combined, plan_b2, "team B, second part")
assert cg.diff(combined, updated) == review
```

## Guard a shared branch with a check

Two changes can each be fine and break a rule together. `check=` of `publish` and `transaction` sees every
version before it becomes the tip, also one that was put together from the changes of two writers, and
refuses it with an exception or with `False`. The index of the version that everybody starts from moves to
the version in question, so the check costs what the change costs:

```python
import tempfile

plan = cg.from_edges([("design", "build"), ("build", "test"), ("design", "docs")])    # what comes before what

with tempfile.TemporaryDirectory() as tmp:
    repo = cg.Repository.init(tmp)
    start = repo.publish("plan", plan, base=None)
    order = cg.strong_components(start, policy="dynamic")

    def acyclic(version):
        return order.at(version).is_acyclic()

    one, other = start.branch(), start.branch()            # two writers who do not know of each other
    one.add_edge("test", "docs")
    other.add_edge("docs", "build")
    repo.publish("plan", one.commit("document what is tested"), base=start.commit_id, check=acyclic)
    try:
        repo.publish("plan", other.commit("build what is documented"), base=start.commit_id, check=acyclic)
        raise AssertionError("expected a refusal")
    except cg.InvalidValueError as exc:
        print(exc)                                         # together: build, test, docs, build
    tip = repo.checkout("plan")
    assert tip.has_edge("test", "docs") and not tip.has_edge("docs", "build")
```

With a [validator](shacl.md#a-gate-for-a-shared-graph) as the check, a knowledge graph stays valid.

## A server that refuses what breaks the rules

The check above runs where the change is made. A server can check what others push to it, before a ref
moves: here a catalog takes only products with a price. The one who pushes gets the reason:

```python
import tempfile
from chronograph import rdf, shacl

shapes = shacl.Shapes("""
    PREFIX sh: <http://www.w3.org/ns/shacl#>
    PREFIX ex: <http://example.org/>
    ex:Priced a sh:NodeShape ; sh:targetClass ex:Product ;
        sh:property [ sh:path ex:price ; sh:minCount 1 ; sh:message "a product needs a price" ] .
""")

def conforms(push):
    report = shacl.validator(push.pushed, shapes)
    if not report.conforms:
        first = report.results[0]
        raise ValueError(f"{first.focus_node}: {rdf.term(first.messages[0]).value}")

with tempfile.TemporaryDirectory() as tmp:
    catalog = cg.Repository.init(f"{tmp}/catalog")
    with catalog.serve(check=conforms) as server:
        remote = cg.RemoteRepository(server.url)
        mine = cg.Repository.init(f"{tmp}/mine")
        with mine.transaction("main", directed=True, multigraph=True, implied_nodes=True) as work:
            rdf.append_into(work, "PREFIX ex: <http://example.org/> ex:lamp a ex:Product .", "turtle")
        try:
            mine.push(remote, "main")
            raise AssertionError("expected a refusal")
        except cg.PushRejectedError as exc:
            assert exc.name == "main"
            assert exc.reason == "http://example.org/lamp: a product needs a price"
        assert catalog.get_ref("main") is None             # nothing has moved

        with mine.transaction("main", implied_nodes=True) as work:
            rdf.append_into(work, "PREFIX ex: <http://example.org/> ex:lamp ex:price 20 .", "turtle")
        mine.push(remote, "main")
        assert catalog.get_ref("main") == mine.get_ref("main")
```

From a shell, `python -m chronograph serve catalog --shapes shapes.ttl` does the same with the shapes in a file.
[The page about semantics](semantics.md#a-server-that-checks-what-is-pushed) says what counts as a refusal and
how long a client waits.

## Several teams, one server

With a token for each user, the check knows who pushes. Here everybody pushes to refs that begin with their own
name, and only the build pushes releases:

```python
import secrets

tokens = {user: secrets.token_urlsafe() for user in ("ann", "ben", "build")}

def own_refs(push: cg.Push) -> None:
    owner = "build" if push.name.startswith("releases/") else push.name.split("/")[0]
    if push.user != owner:
        raise ValueError(f"{push.name} belongs to {owner}, not to {push.user}")

with tempfile.TemporaryDirectory() as tmp:
    shared = cg.Repository.init(f"{tmp}/shared")
    with shared.serve(tokens=tokens, check=own_refs) as server:
        remotes = {user: cg.RemoteRepository(server.url, token=token) for user, token in tokens.items()}
        for user in ("ann", "ben"):
            work = cg.Repository.init(f"{tmp}/{user}")
            work.publish(f"{user}/roads", base, base=None)
            work.push(remotes[user], f"{user}/roads")
        try:
            work.publish("releases/1", base, base=None)
            work.push(remotes["ben"], "releases/1")
            raise AssertionError("expected a refusal")
        except cg.PushRejectedError as exc:
            assert exc.reason == "releases/1 belongs to build, not to ben"
    assert sorted(shared.refs()) == ["ann/roads", "ben/roads"]
```

Everybody with a token can read all refs. To lock one user out, start the server again without that token.

## Ask when something was the case

`query_history` runs a query on every version of a history and says of each row when it came and when it
went. It keeps the result up to date from version to version instead of asking again:

```python
staff = cg.Graph(directed=True)
staff.add_nodes(["Ann", "Ben", "Cleo"])
staff.add_edge("Ann", "Ben", attrs={"type": "REPORTS_TO"})
staff.commit("founded", timestamp=2023)
staff.remove_edge("Ann", "Ben")
staff.add_edge("Ann", "Cleo", attrs={"type": "REPORTS_TO"})
staff.commit("reorganised", timestamp=2024)
staff.remove_edge("Ann", "Cleo")
staff.add_edge("Ann", "Ben", attrs={"type": "REPORTS_TO"})
now = staff.commit("back again", timestamp=2026)

history = cg.query_history(now, "MATCH (e)-[:REPORTS_TO]->(boss) WHERE id(e) = $who RETURN id(boss)", {"who": "Ann"})
spans = [(*span.row, span.since_time, span.until_time) for span in history.spans]
assert spans == [("Ben", 2023, 2024), ("Cleo", 2024, 2026), ("Ben", 2026, None)]
```

## Cherry-pick and revert

```python
fix = base.branch()
fix.set_weight("harbor", "airport", 2)
fixed = fix.commit("faster airport access")
release = plan_a.branch()
release.apply_diff(cg.diff(base, fixed))                   # cherry-pick onto another branch
shipped = release.commit("cherry-pick airport fix")
assert shipped.weight("harbor", "airport") == 2

undo = shipped.branch()
undo.apply_diff(cg.diff(fixed, base))                      # revert just that change
assert undo.commit("revert").weight("harbor", "airport") == 3
```

## Audit what changed and where it came from

```python
for version_id, message in shipped.history():
    print(version_id, message)
change = cg.diff(base, shipped)
print("added:", change.added_nodes, change.added_edges)
print("reweighted:", change.weight_changes)
assert base.is_ancestor_of(shipped) and not fixed.is_ancestor_of(shipped)
assert cg.common_ancestor(shipped, fixed) == base.version_id
```

## Save, load and deduplicate versions

Loading starts a new lineage (version IDs are process-local). To deduplicate graphs by content,
key them by `content_digest()`: it covers the direction, the nodes, the weighted edges and the
attributes, but not the commit message, the timestamp or the lineage. The saved bytes
(`to_bytes()`, `cg.save`) are canonical too, but they also encode the message and the timestamp,
so the same graph committed with another message or timestamp has different bytes: hash the bytes
to identify a saved file's whole payload, and use `commit_id` to identify a version together with
its history.

```python
import tempfile
from pathlib import Path

with tempfile.TemporaryDirectory() as tmp:
    path = Path(tmp) / "network.chrono"
    cg.save(shipped, path)                                 # atomic replace
    reloaded = cg.load(path)
assert reloaded.edges() == shipped.edges()

renamed = shipped.branch().commit("same roads, new message")
stamped = shipped.branch().commit(shipped.message, timestamp=1_700_000_000)
by_content: dict[str, cg.Snapshot] = {}
for version in (shipped, reloaded, renamed, stamped):
    by_content.setdefault(version.content_digest(), version)  # one entry per graph content
    assert cg.diff_by_content(shipped, version).is_empty
assert list(by_content.values()) == [shipped]
for version in (renamed, stamped):
    assert version.to_bytes() != shipped.to_bytes()        # other metadata, other bytes
    assert version.commit_id != shipped.commit_id          # another history
assert reloaded.to_bytes() == shipped.to_bytes()           # same content and metadata
```

Snapshots also pickle (same encoding), so they can be sent to worker processes; workers get a new
lineage with the same content.

## Evaluate scenarios in parallel threads

Index builds and updates run with the interpreter detached, so a thread pool speeds up scenario
sweeps (also with the GIL; on free-threaded CPython everything runs in parallel). Share snapshots
and indexes; give each thread its own branch.

```python
from concurrent.futures import ThreadPoolExecutor

def evaluate(new_weight: int) -> tuple[int, int]:
    work = base.branch()
    work.set_weight("depot", "north", new_weight)
    paths = baseline.at(work.commit(f"depot-north = {new_weight}"))
    return new_weight, paths.distance_to("airport")

with ThreadPoolExecutor(max_workers=4) as pool:
    sweep = dict(pool.map(evaluate, range(1, 13)))
assert sweep[1] == 9 and sweep[12] == 11                   # min(w + 8, 11) via north or south
```

## Detect cycles in a dependency graph

```python
deps = cg.from_edges([("app", "lib"), ("lib", "core"), ("app", "tests")])
assert cg.topological_sort(deps) == ["app", "lib", "core", "tests"]
broken = deps.branch()
broken.add_edge("core", "app")
try:
    cg.topological_sort(broken.commit("accidental cycle"))
    raise AssertionError("expected a cycle")
except cg.NotAcyclicError as exc:
    assert exc.cycle[0] == exc.cycle[-1]
    print("cycle:", " -> ".join(exc.cycle))
```

## Design a cheapest backbone

```python
backbone = cg.minimum_spanning_forest(base)
assert sum(w for _, _, w in backbone) == 18
assert len(backbone) == base.node_count - 1                # connected: a spanning tree
```

## Find single points of failure

Bridges and articulation points name the links and places whose loss splits the network; the
dominator tree says which places every route from a start must pass; core numbers find the
densely connected backbone.

```python
spur = base.branch()
spur.add_node("island")
spur.add_edge("harbor", "island", 7)
ferry = spur.commit("ferry to the island")
assert cg.bridges(base) == [] and cg.articulation_points(base) == []
assert cg.bridges(ferry) == [("harbor", "island")] and cg.articulation_points(ferry) == ["harbor"]
routes = cg.dominator_tree(ferry, "depot")
assert routes["island"] == "harbor" and all(d == "depot" for n, d in routes.items() if n != "island")

cores = cg.core_numbers(base)
assert cores.degeneracy == 2 and cores.k_core_size(2) == base.node_count
assert cores.at(ferry).core_number("island") == 1
```

## Watch for dependency cycles as branches evolve

A strong-components index answers "is it still acyclic?" and "what depends on what?" for every
branch, updating incrementally as references are added and, with the dynamic policy, removed.

```python
modules = cg.from_edges([
    ("app", "api"), ("api", "db"), ("api", "auth"), ("auth", "db"),
    ("app", "ui"), ("ui", "theme"), ("app", "cli"), ("cli", "config"),
])
scc = cg.strong_components(modules, policy="dynamic")
assert scc.is_acyclic() and scc.reaches("app", "db") and not scc.reaches("db", "app")
change = modules.branch()
change.add_edge("db", "api")                                # a back reference
tangled = scc.at(change.commit("db calls api"))
assert tangled.mode == "incremental" and not tangled.is_acyclic()
assert [c for c in tangled.components() if len(c) > 1] == [["api", "auth", "db"]]
undo = tangled.snapshot.branch()
undo.remove_edge("db", "api")
clean = tangled.at(undo.commit("revert"))
assert (clean.mode, clean.is_acyclic()) == ("incremental", True)
```

## Find the bottleneck and rank capacity upgrades

Edge weights become capacities. The minimal minimum cut names the bottleneck links; advancing the
flow index into one branch per upgrade ranks them. Upgrades away from the cut are proved useless by
a local search (`stats["reused_cut"]`), and with the dynamic policy closures are repaired.

```python
supply = cg.from_edges([
    ("plant", "hub_a", 10), ("plant", "hub_b", 5), ("hub_a", "city", 4),
    ("hub_b", "city", 8), ("hub_a", "hub_b", 6),
])
flow = cg.max_flow(supply, "plant", "city", policy="dynamic")
assert flow.value == 12
assert flow.cut_edges() == [("hub_a", "city", 4), ("hub_b", "city", 8)]

upgrades = {
    "wider hub_a-city": ("hub_a", "city", 6),
    "wider hub_b-city": ("hub_b", "city", 10),
    "wider plant-hub_b": ("plant", "hub_b", 9),
}
gains = {}
for name, (u, v, capacity) in upgrades.items():
    work = supply.branch()
    work.set_weight(u, v, capacity)
    after = flow.at(work.commit(name))
    gains[name] = (after.value - flow.value, after.stats["reused_cut"])
assert gains == {
    "wider hub_a-city": (2, False),
    "wider hub_b-city": (2, False),
    "wider plant-hub_b": (0, True),                         # not on the cut: no search from the plant
}
closure = supply.branch()
closure.remove_edge("hub_a", "hub_b")
repaired = flow.at(closure.commit("link closed"))
assert (repaired.mode, repaired.value) == ("incremental", 9)
```

## Watch an RDF graph for newly missing values

A [standing SPARQL query](sparql.md#standing-queries) can report just the resources that
lost their last value, without sending all the rows back to Python.

```python
from chronograph import rdf, sparql

catalog = rdf.parse('<urn:item> a <urn:Product> ; <urn:price> 12 .', "turtle")
missing = sparql.standing_query(
    catalog,
    "SELECT ?item { ?item a <urn:Product> FILTER NOT EXISTS { ?item <urn:price> ?price } }",
    policy="dynamic",
)
edit = catalog.branch()
sparql.update(edit, "DELETE WHERE { <urn:item> <urn:price> ?price }")
later = missing.at(edit.commit("withdraw price"))
assert missing.changes(later).added.column("item") == ["urn:item"]
```

## Compare graphs from different sources

Content digests and content diffs work across lineages, for example between a graph loaded from
disk and one rebuilt from another system.

```python
exported = cg.Snapshot.from_bytes(base.to_bytes())         # a separate lineage
assert exported.content_digest() == base.content_digest()
retimed = exported.branch()
retimed.set_weight("depot", "north", 5)
changed = retimed.commit("retimed")
assert changed.content_digest() != base.content_digest()
assert cg.diff_by_content(base, changed).weight_changes == [("depot", "north", 4, 5)]
```

## Version a data frame

Tables from a warehouse or a feed usually arrive whole. `from_arrow` makes a graph of a data frame of
Polars or pandas, a PyArrow table or a DuckDB query, and `diff_by_content` finds what is different
from the version before, although the two graphs come from different places. Applied to a branch,
that is the next version: a small commit, to which every index moves.

```python
import polars as pl

monday = pl.DataFrame({"source": ["a", "b", "c"], "target": ["b", "c", "d"], "weight": [2, 3, 4]})
tuesday = pl.DataFrame({"source": ["a", "b", "a"], "target": ["b", "c", "d"], "weight": [2, 5, 6]})

day1 = cg.from_arrow(monday, message="Monday", timestamp=1)
distances = cg.sssp(day1, "a")
work = day1.branch()
work.apply_diff(cg.diff_by_content(day1, cg.from_arrow(tuesday)))
day2 = work.commit("Tuesday", timestamp=2)
change = cg.diff(day1, day2)
assert change.weight_changes == [("b", "c", 3, 5)]
assert change.added_edges == [("a", "d", 6)] and change.removed_edges == [("c", "d", 4)]
assert distances.at(day2).distance_to("d") == 6

# Results as a column of the table of nodes.
ranks = cg.pagerank(day2).scores
nodes = pl.DataFrame(cg.to_arrow(day2).nodes).with_columns(rank=pl.col("id").replace_strict(ranks))
assert nodes.sort("rank", descending=True)["id"][0] == "c"
```

The same works for the graphs of rdflib ([RDF](rdf.md#rdflib-graphs)). See
[the mapping of types](semantics.md#arrow-tables) for what a column can hold.

## Hand a version to SciPy, igraph, rustworkx or NetworKit

`to_csr` gives a version to everything that computes on arrays: the nodes become numbers in the order of
their IDs, and `csr.nodes` leads back. Every version gives its arrays, whatever has been edited since, and
the numbers of the nodes do not depend on the order in which anything was added.

```python
from scipy.sparse import csgraph

csr = cg.to_csr(base)                                      # undirected: each edge is in two rows
minutes = csgraph.dijkstra(csr.to_scipy(), indices=csr.index("depot"))
assert dict(zip(csr.nodes, minutes)) == cg.sssp(base, "depot").distances()
```

Graph libraries take the ends of the edges. For an undirected graph, give them each edge once:

```python
import igraph

pairs = [(u, v, w) for u, v, w in zip(csr.rows, csr.indices, csr.weights) if csr.directed or u <= v]
g = igraph.Graph(len(csr.nodes), [(u, v) for u, v, _ in pairs], directed=csr.directed)
g.vs["name"], g.es["weight"] = csr.nodes, [w for _, _, w in pairs]
assert g.distances("depot", "airport", weights="weight") == [[cg.sssp(base, "depot").distance_to("airport")]]
```

```python
import rustworkx

pairs = [(u, v, w) for u, v, w in zip(csr.rows, csr.indices, csr.weights) if csr.directed or u <= v]
g = rustworkx.PyDiGraph() if csr.directed else rustworkx.PyGraph()
g.add_nodes_from(csr.nodes)                                # the numbers are the same in a new graph
g.extend_from_weighted_edge_list(pairs)
assert rustworkx.number_connected_components(g) == len(cg.connectivity(base).components())
```

NetworKit reads arrays of coordinates, so NumPy can choose the edges:

```python
import networkit
import numpy as np

rows, ends, weights = (np.asarray(part) for part in (csr.rows, csr.indices, csr.weights))
once = slice(None) if csr.directed else rows <= ends
coordinates = weights[once].astype(float), (rows[once], ends[once])
g = networkit.GraphFromCoo(coordinates, n=len(csr.nodes), weighted=True, directed=csr.directed)
assert g.numberOfEdges() == base.edge_count
```

The other way, [`from_arrow`](python-api.md#tables-and-data-frames) makes a version from columns of source,
target and weight.

## Version a JSON-LD response

An API returns the whole catalogue each day. Keep the context document with the responses:
the same bytes can mean different triples if the context changes. Here the two responses are
already in memory, and neither import makes an HTTP request.

```python
import chronograph as cg
from chronograph import rdf

api = "https://catalog.example/items/"
contexts = {api + "terms": {"@context": {"price": "https://schema.org/price"}}}
before = b'{"@context":"terms","@id":"17","price":300}'
after = b'{"@context":"terms","@id":"17","price":280}'

first = rdf.parse(before, "jsonld", base=api, contexts=contexts, message="Monday")
catalogue = first.branch()
rdf.load_into(catalogue, after, "jsonld", base=api, contexts=contexts)
second = catalogue.commit("Tuesday")
change = cg.diff(first, second)
assert change.removed_nodes == [rdf.literal(300)]
assert change.added_nodes == [rdf.literal(280)]
assert rdf.triples(second) == [rdf.Triple(api + "17", "https://schema.org/price", rdf.literal(280))]
```

Use `load_into` for replacements, `append_into` for an additional source. A missing context
or a malformed response leaves the workspace untouched. The version records the RDF data,
not the spelling of a key or the order of JSON members. To send an expanded document that
needs no context, use `rdf.serialize(second, "jsonld")` ([options](rdf.md#json-ld-11)).

## Work with NetworkX

Convert in either direction; use Chronograph for versioning and incremental indexes and NetworkX
for algorithms Chronograph does not provide.

```python
import networkx as nx

city = nx.grid_2d_graph(4, 4)
for u, v in city.edges:
    city.edges[u, v]["weight"] = 1 + (u[0] * 3 + v[1]) % 4
snap = cg.from_networkx(city, node_id=lambda n: f"{n[0]}-{n[1]}", message="from networkx")
paths = cg.sssp(snap, "0-0")
expected = nx.single_source_dijkstra_path_length(city, (0, 0))
assert all(paths.distance_to(f"{r}-{c}") == d for (r, c), d in expected.items())
back = cg.to_networkx(snap)
assert nx.is_connected(back) and back.number_of_edges() == city.number_of_edges()
```

Or leave out the conversion: the functions of NetworkX run on Chronograph for your own graphs, and
they take every version as it is ([NetworkX backend](networkx.md)).

```python
assert nx.diameter(city, backend="chronograph") == nx.diameter(city) == 6

works = snap.branch()
works.remove_edge("0-0", "0-1")
closed = works.commit("street closed")
lengths = [nx.dijkstra_path_length(version, "0-0", "0-1") for version in (snap, closed)]
assert lengths[0] < lengths[1]
```
