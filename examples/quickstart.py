"""Five-minute tour: build a graph, branch twice, diff, and advance indexes."""

import chronograph as cg

g = cg.Graph(directed=False)
g.add_nodes(["depot", "north", "south", "harbor"])
g.add_edges([("depot", "north", 4), ("depot", "south", 6), ("north", "harbor", 5), ("south", "harbor", 2)])
base = g.commit("baseline network")
print(base)

paths = cg.sssp(base, "depot")
print("baseline depot->harbor:", paths.distance_to("harbor"), paths.path_to("harbor"))

# Scenario A: a new bridge (insertions only -> incremental update).
bridge = base.branch()
bridge.add_node("bridge")
bridge.add_edges([("depot", "bridge", 1), ("bridge", "harbor", 1)])
a = bridge.commit("new bridge")

# Scenario B: road works make depot-north slower (weight increase -> rebuild).
works = base.branch()
works.set_weight("depot", "north", 9)
b = works.commit("road works")

pa, pb = paths.at(a), paths.at(b)
print("bridge:", pa.mode, pa.distance_to("harbor"), pa.path_to("harbor"))
print("works: ", pb.mode, pb.distance_to("harbor"), "reason:", pb.stats["reason"])
print("distance changes baseline->bridge:", paths.diff(pa))
print("distance changes baseline->works: ", paths.diff(pb))

d = cg.diff(a, b)
print("structural diff bridge->works:")
print("  added nodes:   ", d.added_nodes)
print("  removed nodes: ", d.removed_nodes)
print("  added edges:   ", d.added_edges)
print("  removed edges: ", d.removed_edges)
print("  weight changes:", d.weight_changes)

comps = cg.connectivity(base)
print("components:", comps.component_count, "| depot~harbor:", comps.connected("depot", "harbor"))
print("the baseline is untouched:", base.edges())

# The dynamic policy repairs removals and cost increases incrementally as well.
live = cg.sssp(base, "depot", policy="dynamic")
pb_live = live.at(b)
print("works (dynamic policy):", pb_live.mode, pb_live.distance_to("harbor"), pb_live.stats["invalidated_labels"])

# Distances *to* a node: a reverse index (on undirected graphs the same as forward).
to_harbor = cg.sssp(base, "harbor", direction="reverse")
print("distances to the harbor:", to_harbor.distances())

# Snapshots serialize canonically and pickle; a decoded snapshot starts a new lineage.
restored = cg.Snapshot.from_bytes(a.to_bytes())
print("restored:", restored.message, restored.node_count, "nodes,", restored.edge_count, "edges")
print("history of scenario A:", [message for _, message in a.history()])
