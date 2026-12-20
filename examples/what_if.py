import chronograph as cg

g = cg.Graph(directed=True)
for n in ("Tokyo", "Nagoya", "Osaka", "Fukuoka"):
    g.add_node(n)
g.add_edge("Tokyo", "Nagoya", 3)
g.add_edge("Nagoya", "Osaka", 2)
g.add_edge("Tokyo", "Osaka", 9)
g.add_edge("Osaka", "Fukuoka", 4)
base = g.commit("baseline")
paths = cg.sssp(base, "Tokyo")

express = base.branch()
express.add_edge("Tokyo", "Fukuoka", 6)
fast = paths.at(express.commit("new link"))

outage = base.branch()
outage.remove_edge("Nagoya", "Osaka")
slow = paths.at(outage.commit("closure"))

assert paths.distance_to("Fukuoka") == 9
assert fast.distance_to("Fukuoka") == 6
assert slow.distance_to("Fukuoka") == 13
assert fast.mode == "incremental"
assert slow.mode == "rebuild"
assert paths.diff(fast) == {"Fukuoka": (9, 6)}
assert paths.diff(slow) == {"Osaka": (5, 9), "Fukuoka": (9, 13)}
print(fast.stats, slow.stats)
