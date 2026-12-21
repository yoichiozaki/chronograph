# Resilience Lab

A Monte Carlo disaster-resilience assessment and investment planner for a national supply
network, built on Chronograph's persistent versions and incremental indexes. Thousands of
simulated earthquakes, typhoons, snowstorms and floods are each applied as a *branch* of the
network; two years of network changes are *commits* on a main line; candidate investments are
*branches* that a planner combines with three-way *merges*. Every number on the
[interactive page](https://yoichiozaki.github.io/chronograph/demo/resilience/) is computed by the
real library when the site is built.

> **Synthetic data.** The geography is Japan's (47 prefectures, real towns), but capacities,
> demand, hazard frequencies, damage probabilities and project costs are invented to demonstrate
> the method. Nothing here describes a real logistics network or a real hazard assessment.

The code is in [`examples/resilience_lab`](../examples/resilience_lab/) (about 1,800 lines of
typed Python on the public API only); [`scripts/resilience_data.py`](../scripts/resilience_data.py)
runs it for the site.

## The questions

1. **Risk.** If a hazard strikes the network as it is today, how much demand can no longer be
   delivered? Which lanes limit what is left, which customers are cut off, and what are the
   structural single points of failure?
2. **History.** The network changed every quarter for two years (a new depot, a retired ferry, a
   new plant, a closed depot, demand growth, road works). How did each change move the risk?
3. **Planning.** With ¥150 billion, which of 17 candidate projects should be built? Some are
   mutually exclusive (a 4-lane or a 6-lane widening of the same road).

## The model

**Network** ([`geography.py`](../examples/resilience_lab/geography.py),
[`network.py`](../examples/resilience_lab/network.py)). Each prefecture has a regional hub at its
capital and one to six depots at real towns; 1,282 delivery points are scattered around them in
proportion to population, and each links to its two nearest facilities. Trunk lanes join
neighbouring prefectures: expressways, tunnels and bridges (the only fixed link of a strait) and
sea routes. Ten plants supply 115% of total demand (62,986 pallets per day). Trunk capacities grow
with the population of both ends and are scaled to the smallest power of 1.25 that serves all
demand, plus 25% headroom; a sea route carries half of an expressway.

**Two layers in lockstep.** Chronograph stores one weight per edge, so every version of the
network is a pair of snapshots committed together:

| Layer | Graph | Weight | Index | Answers |
|---|---|---|---|---|
| capacity | directed | pallets/day | `max_flow(SRC → SINK)` | demand that can still be delivered; the minimum cut |
| time | undirected | minutes | `sssp(SRC)`, `connectivity` | lead time from the nearest plant; customers cut off; fragments |

`SRC` has an arc to every plant (its production in the capacity layer, zero minutes in the time
layer) and every delivery point has an arc to `SINK` with its demand. Every lane is a pair of
opposite arcs, except the sea routes into Okinawa, which only receive: a single-commodity flow
would otherwise route mainland freight *through* the island.

**Hazards** ([`hazards.py`](../examples/resilience_lab/hazards.py)). Four kinds of equally likely
events: earthquakes (six source regions plus scattered inland quakes; magnitudes from 6.0 to a
per-region maximum, exponentially distributed and truncated; the footprint grows with magnitude),
typhoons (a band from the south-west), heavy snow (in the snow belt) and floods (weighted by
population). An event is *realized once* against every site and lane that exists in any version:
each element inside the footprint fails, degrades (capacity and transit time multiplied by
factors) or survives according to a deterministic draw keyed by the event and the element. The
same event therefore hits the same lanes in every quarter or plan that contains them (common
random numbers), so differences between versions come from the versions, not from sampling noise.

**Measures** ([`engine.py`](../examples/resilience_lab/engine.py)). *Unserved demand* is total
demand minus the maximum flow; *cut off* is the demand of delivery points with no path from any
plant; *lead time* is the demand-weighted distance from the nearest plant. Risk figures are over
equally likely events (expected value, percentiles, worst case, share of events with any loss),
not annual frequencies.

**History and projects** ([`plans.py`](../examples/resilience_lab/plans.py)). Seven quarterly
commits on the main line (2025 Q2 to 2026 Q4) and 17 projects, each a branch of the latest
version: new lanes, widened lanes, local stock points (new production arcs) and plant expansions.
Two pairs are mutually exclusive because they change the same lanes differently.

**Planner** ([`lab.py`](../examples/resilience_lab/lab.py)). Every project is first evaluated on
its own on the first 400 events. A greedy portfolio then grows round by round: each remaining
project (in the first round all 17, also those without a gain on their own, since a combination
can need them) is merged into the plan with `merge` (three-way, both layers), the merged version
is evaluated, and the project with the largest reduction of expected unserved demand per billion
yen is kept. A project whose merge conflicts with the plan, or that no longer fits the budget,
drops out; the rounds end when no remaining project lowers the expected unserved demand. The final
portfolio is then assessed on all 2,000 events, 1,600 of which the planner never saw.

## How it uses Chronograph

| Feature | Where in the lab |
|---|---|
| `Graph`, `commit`, `Snapshot.branch` | every version: the generated network, quarters, projects, plans and one branch per event evaluation (about 90,000 snapshots per run) |
| `max_flow(..., policy="dynamic")`, `MaxFlow.at` | capacity KPI of every event branch, repaired from the parent version's flow; `cut_edges` attributes shortfalls to lanes |
| `sssp(..., policy="dynamic")`, `Paths.at`, `Paths.diff` | lead times and cut-off customers; the KPIs are updated from the distances that changed, never by scanning every delivery point |
| `connectivity(..., policy="dynamic")` | number of fragments after an event |
| `merge`, `MergeConflictError.conflicts` | portfolio construction; exclusive alternatives conflict with base, plan and project values |
| `diff`, `Snapshot.edge_history` | quarterly change sets and per-lane capacity histories |
| `Snapshot.content_digest` | outcome cache: branches with identical content (events that hit nothing) reuse an earlier result |
| `bridges`, `articulation_points`, `core_numbers`, `dominator_tree` | structural single points of failure of the physical network |
| index `mode` and `stats` | the engine panel: incremental updates, rebuilds and their recorded reasons |

Every tenth evaluation of the two full assessments is recomputed from scratch on the same
snapshots and compared (KPIs and the set of cut-off customers), including evaluations whose
outcome came from the digest cache; any difference aborts the run.

## The core loop in miniature

One event on a five-node network: the event is a branch of both layers, the indexes move to it
with `at()`, and `Paths.diff` reports only the distances that changed.

```python
import chronograph as cg

# (u, v, capacity in pallets/day, transit minutes): a plant, two depots, two customers
lanes = [("plant", "A", 30, 60), ("plant", "B", 20, 90), ("A", "B", 10, 30),
         ("A", "x", 25, 20), ("B", "y", 25, 20), ("x", "y", 5, 15)]
demand = {"x": 20, "y": 20}

cap = cg.Graph(directed=True)    # capacity layer: both arcs of every lane, SRC and SINK arcs
time = cg.Graph(directed=False)  # time layer: transit minutes
cap.add_nodes(["SRC", "SINK", "plant", "A", "B", "x", "y"])
time.add_nodes(["plant", "A", "B", "x", "y"])
for u, v, c, m in lanes:
    cap.add_edges([(u, v, c), (v, u, c)])
    time.add_edge(u, v, m)
cap.add_edges([("SRC", "plant", 100), *((p, "SINK", d) for p, d in demand.items())])
base_cap, base_time = cap.commit("intact"), time.commit("intact")

flow = cg.max_flow(base_cap, "SRC", "SINK", policy="dynamic")
paths = cg.sssp(base_time, "plant", policy="dynamic")
assert flow.value == 40                      # all demand served

# An event is a branch of both layers: here, the lane A–x fails.
event_cap, event_time = base_cap.branch(), base_time.branch()
event_cap.remove_edges([("A", "x"), ("x", "A")])
event_time.remove_edge("A", "x")
hit_cap, hit_time = event_cap.commit("A–x fails"), event_time.commit("A–x fails")

after = flow.at(hit_cap)                     # repaired, not recomputed
moved = paths.at(hit_time)
assert after.value == 25                     # 15 pallets/day unserved
assert after.cut_edges() == [("B", "y", 25)] # the lane that now limits delivery
assert paths.diff(moved) == {"x": (80, 125), "y": (95, 110)}  # only what changed
assert after.value == cg.max_flow(hit_cap, "SRC", "SINK").value
```

## What the reference run shows

Figures from a local run with the default parameters (seed 7, 2,000 events; Chronograph 0.4.0,
CPython 3.13, Windows x86-64). The live page shows the figures of the site build, which can
differ slightly: floating-point library functions differ across platforms, and a draw that lands
within a rounding error of a damage probability can go the other way.

- **Risk today.** Expected unserved demand is 248 pallets per day per event (0.39% of demand); 38%
  of the events cause some loss; the 99th percentile is 4,531 and the worst event, an M7.1 inland
  earthquake under Tokyo, leaves 12,281 pallets per day (19.5%) undelivered. Okinawa has the most
  demand cut off (its two sea routes fail together in typhoons), and the Kagoshima–Naha route is
  the most frequent bottleneck: alone, it cannot carry Okinawa's demand.
- **Single points of failure.** `bridges` finds two trunk bridges (Fukuoka–Saga and Saga–Nagasaki)
  and `dominator_tree` shows that every supply path to Nagasaki crosses Saga and every path to Saga
  crosses Fukuoka.
- **History.** Retiring the Osaka–Kitakyushu ferry (2025 Q3) raised expected unserved demand by
  almost 30% (268 → 347 on the first 400 events); the Kumamoto plant one quarter later more than
  undid it (→ 202), because Kyushu then needs less freight from Honshu. Okinawa's demand growth and
  the Tomei road works each added about 10%.
- **Planning.** The portfolio (¥142 billion: a small Okinawa stock point, the Ken-O-Do ring road,
  the Ariake ferry, the 4-lane Tomei widening, the reopened Osaka–Kitakyushu ferry and the San'in
  upgrade) lowers expected unserved demand from 248 to 148 per event over all 2,000 events. On the
  400 planning events it falls from 245 to 137; on the 1,600 events the planner never saw, from
  249 to 151, so the gain holds out of sample. The large stock point and the 6-lane widening are
  rejected by merge conflicts. The second Kagoshima–Naha vessel, fourth best per yen on its own,
  adds nothing once the small stock point exists: the two are substitutes.
- **Five projects show no gain at all** on the planning events, and a sixth almost none, neither
  on their own nor in any round of the portfolio: their lanes never limit the flow when the sampled
  hazards strike (Hokkaido's sea routes already back up the Seikan tunnel, for example). A planner
  would weigh them on other criteria or with rarer events.

**Engine.** About 44,000 event evaluations, 89,723 snapshots and 83 merges in 82 s for the whole
pipeline. Per evaluation, the median incremental update took 0.93 ms. Every tenth evaluation of
the two full assessments, 400 in all, was recomputed from scratch and matched; 40 of them had
reused an outcome from the digest cache, and on the other 360 the update took 1.25 ms
incrementally against 3.89 ms from scratch (3.1×). Maximum flow dominates (1.15 ms against
3.21 ms); shortest paths were 5.4× faster and the KPI update from `Paths.diff` 8.1× faster than a
full scan. The connectivity index rebuilt in 32% of the updates, mostly because a removal
disconnected a component, which its dynamic policy handles by rebuilding
([semantics](semantics.md#connectivity-indexes)); a rebuild of this small graph costs about 29 µs.
These timings are from one machine and one run; they are illustrations, not benchmarks
([performance](performance.md) has the controlled measurements).

## Run it

Install the library from a locally built wheel ([README](../README.md#install-locally-five-minutes)),
then, from the repository root:

```bash
PYTHONPATH=examples .venv/bin/python -m resilience_lab --out report.json
PYTHONPATH=examples .venv/bin/python -m resilience_lab --events 300 --plan-events 100 --out small.json
python scripts/resilience_data.py   # the site's copy, with provenance: build/site/demo/resilience/data.json
```

Options: `--seed`, `--density` (delivery points), `--events`, `--quarter-events`,
`--plan-events`, `--budget` (billion yen) and `--check-every` (recompute every k-th evaluation of
the full assessments; 1 checks all of them). The report is a JSON document with the sections
`meta`, `geo`, `network`, `quarters`, `risk`, `events` (one compact row per event, enough to replay
it, plus index statistics for the worst events), `plan` and `engine`; it is deterministic for given
parameters except for the timings.

## Limitations

- A single commodity: any plant can serve any customer, and flows are steady-state (no inventory,
  no recovery over time, no congestion).
- Events are independent and equally likely; there are no annual frequencies, so the figures are
  expectations per event, not per year.
- The greedy portfolio is a heuristic: projects interact, and the best portfolio for the budget
  can differ.
- A minimum cut is not unique; the lab uses the cut closest to the plants and splits a shortfall
  evenly over its lanes.
- 400 planning events cannot show the value of protection against rare events.
