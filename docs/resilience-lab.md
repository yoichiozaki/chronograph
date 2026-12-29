# Resilience Lab

A Monte Carlo disaster-resilience assessment and investment planner for a national supply
network, built on Chronograph's persistent versions and incremental indexes. Thousands of
simulated earthquakes, typhoons, snowstorms and floods are each applied as a *branch* of the
network, and every event's recovery is a chain of branches, one per repair; two years of network
changes are *commits* on a main line; candidate investments are *branches* that a planner combines
with three-way *merges*, and a branch-and-bound search checks the planner's portfolio. A
product-family view routes three families of goods through the same lanes as an exact
multicommodity flow and shows what the single-commodity model misses. The
[interactive page](https://yoichiozaki.github.io/chronograph/demo/resilience/) plays the disasters
and the repairs day by day on a map ([below](#watching-it)). Every number and every state it shows
is computed by the real library when the site is built.

> **Synthetic data.** The geography is Japan's (47 prefectures, real towns), but capacities,
> demand, hazard frequencies, damage probabilities, annual rates, repair times and project costs
> are invented to demonstrate the method. Nothing here describes a real logistics network or a
> real hazard assessment.

The code is in [`examples/resilience_lab`](../examples/resilience_lab/) (about 4,800 lines of
typed Python on the public API only); [`scripts/resilience_data.py`](../scripts/resilience_data.py)
runs it for the site.

## The questions

1. **Risk.** If a hazard strikes the network as it is today, how much demand can no longer be
   delivered, and for how long? Which lanes limit what is left, which customers are cut off, and
   what are the structural single points of failure?
2. **Annual loss.** With (illustrative) frequencies of each hazard in each region, how many
   pallet-days does a year of hazards cost on average, and how large is the loss that comes once
   in 10, 100 or 500 years?
3. **History.** The network changed every quarter for two years (a new depot, a retired ferry, a
   new plant, a closed depot, demand growth, road works). How did each change move the risk?
4. **Planning.** With ¥150 billion, which of 17 candidate projects should be built to lower the
   expected annual loss most? Some are mutually exclusive (a 4-lane or a 6-lane widening of the
   same road), and some only matter in rare events. How far is the planner's heuristic from the
   best portfolio?
5. **Product families.** If every plant makes one family of products and every customer needs
   all of them, how much more demand goes unserved than with one interchangeable commodity, and
   which lanes limit it then?

## Watching it

The page opens on a replay and plays it: a typhoon crosses the map, lanes break as it reaches
them, regions run short of goods and turn red, and the repairs of the following days bring the
goods back. Dots are the goods on their way, more and bigger ones for more pallets.

- **What can be played.** The worst typhoon, earthquake, flood and snowfall; three whole years
  (a typical one, one that only one year in ten exceeds, and one that only one in a hundred
  exceeds); any of the 2,000 events in the *Events* view; the two years of network changes in the
  *History* view, quarter by quarter, each on the map of its time; and the investment plan in the
  *Plan* view, project by project.
- **Today or with the plan.** The time axis draws the undelivered demand of both networks, and a
  table counts both. The switch below the axis shows either network on the map: with the plan, the
  regions that would go short today are green, with the pallets they get.
- **Control.** Play and pause, half to four times the speed, and a time axis to drag. With the
  keyboard, on the axis: ← and → step from change to change, Page Up and Page Down move by a tenth,
  Home and End go to the ends, and Space plays and pauses. A click on an entry of the list goes to
  its day. The 2,000 rows of the *Events* view are one stop for Tab, the selected event; ↑ and ↓,
  Page Up and Page Down, Home and End select another one, and its replay, its details and the address
  of the page go with it. A filter keeps the focus while the list below it changes, a link to another
  view leads to its heading, and the box of a lane gives the focus back when it is closed. A row of a
  table that a click can choose has a link or a button that does the same.
- **Less motion.** Nothing moves while the replay is paused. If the system asks for reduced
  motion, no replay starts by itself and the dots stand still.
- **Small screens.** On a phone the playback and the panel follow below the map, and a replay waits
  until the map is in view. The page never scrolls sideways; a wide table does, in a frame of its own
  that Tab reaches and the arrow keys scroll.

The page only plays back what the report contains. The choreography within a strike is its own:
the model applies an event as one commit, while the page breaks the lanes in the order in which
the event's footprint reaches them, and the speed of the dots means nothing. No time passes during a
strike, so the pallet-days lost so far stand still until it is over.

## The model

**Network** ([`geography.py`](../examples/resilience_lab/geography.py),
[`network.py`](../examples/resilience_lab/network.py)). Each prefecture has a regional hub at its
capital and one to six depots at real towns; 1,282 delivery points are scattered around them in
proportion to population, and each links to its two nearest facilities. Trunk lanes join
neighbouring prefectures: expressways, tunnels and bridges (the only fixed link of a strait) and
sea routes. Ten plants supply 115% of total demand (62,986 pallets per day). Trunk capacities grow
with the population of both ends and are scaled to the smallest power of 1.25 that serves all
demand, plus 25% headroom; a sea route carries half of an expressway. While it is intact, the network
serves all demand in every version, so whatever goes undelivered is the loss of an event; a run that
finds it otherwise ends with an error.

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

**Hazards** ([`hazards.py`](../examples/resilience_lab/hazards.py)). Four kinds of events:
earthquakes (six source regions plus scattered inland quakes; magnitudes from 6.0 to a
per-region maximum, exponentially distributed and truncated; the footprint grows with magnitude),
typhoons (a band from the south-west), heavy snow (in the snow belt) and floods (weighted by
population). An event is *realized once* against every site and lane that exists in any version:
each element inside the footprint fails, degrades (capacity and transit time multiplied by
factors) or survives according to a deterministic draw keyed by the event and the element. The
same event therefore hits the same lanes in every quarter or plan that contains them (common
random numbers), so differences between versions come from the versions, not from sampling noise.
The main sample of 2,000 events treats every event of the generator as equally likely.

**Strata and stratified samples** ([`sampling.py`](../examples/resilience_lab/sampling.py)).
Before it draws the continuous parameters of an event, the generator makes discrete choices: the
hazard kind, the source zone or the prefecture of an earthquake, the prefecture and anchor town
of snow and floods. With bands of magnitude (6–7, 7–8, 8 and up) and ranges of a typhoon's start
point and track length, these choices define 299 *strata* whose probabilities under the generator
are exact. `Hazards.draw` samples an event conditioned on a stratum. A stratified sample draws a
fixed number of events per stratum: here 400 in proportion to the strata's probabilities, plus as
many as needed for at least 4 in every stratum (1,351 events), so the rare places and the strong
earthquakes are always there. Each event is weighted by what its stratum stands for — its
probability divided by the stratum's sample size, or, per year, its annual rate — which makes
every weighted total an unbiased estimate; the standard error follows from the spread within the
strata. One event in a stratum shows no spread, so a sample with such a stratum has no standard
error: it is `null` in the report, and the page calls it unknown. A floor of 2 or more avoids that.
Without a floor, a sample can leave strata empty, the rarest ones, and its totals leave out what
these cost; the report says how many strata have events and which share of the generator's events
they stand for, and the page repeats it beside the figures.

**Annual frequencies** (illustrative). Every hazard kind has an annual rate per area: earthquakes
of magnitude 6.0 and more per source zone (from 0.2 a year at Noto to 2.5 off Tohoku) and, for the
scattered inland ones, per region; typhoons on the sampled tracks for all of Japan (3 a year);
heavy snow and floods per region (5.5 and 6.1 a year in all). Together 21 events of the
generator's sizes a year, most of which cost nothing. Within an area the events follow the
generator, except the magnitudes: the generator draws them with a flat Gutenberg–Richter slope
(b ≈ 0.48) to see strong earthquakes often, and the annual model weights every earthquake by the
ratio of the b = 1 density to the generator's, an importance weight with mean 1. These rates are
plausible orders of magnitude for a demonstration, not a hazard assessment; the table is on the
page and in `sampling.RATES`.

**Recovery** ([`recovery.py`](../examples/resilience_lab/recovery.py)). Every element an event
damages comes back on a repair day drawn once per event and element (log-uniform between bounds
that depend on the hazard and the damage: days for a typhoon's sea route, weeks to months for a
tunnel after an earthquake), rounded up to the next checkpoint: day 1, 3, 7, 14, 30, 60, 90 or
180. The network at each checkpoint is a branch of the previous checkpoint with the repairs since
(sites come back with their lanes, failed lanes and degraded lanes with their capacity and transit
time); the indexes follow the chain with `at()`, and the last checkpoint has the content of the
intact network. An event's *lost pallet-days* are the unserved demand of each checkpoint times the
days until the next one, until the last repair of anything the event damaged.

**Replays** ([`replay.py`](../examples/resilience_lab/replay.py)). A *year* is a compound Poisson
draw from the independent stratified sample: every event of the sample arrives at its annual
weight, so the mean loss of the simulated years estimates the EAL. 10,000 years are simulated by
adding up losses, and the three that the page shows are the ones at the 50th, 90th and 99th
percentile of today's loss, not picked by hand. Their events get their days from an illustrative
season (typhoons from May to November, snow from November to April, floods mostly from June to
September, earthquakes on any day); the season only says when an event comes, the rates how many
there are. The network is then followed day by day. On a given day it is the intact version
without whatever any event so far has broken and nobody has repaired, so the damage of different
events overlaps: an element hit twice comes back with its later repair, and a lane slowed twice
keeps the worse factors. A year can therefore lose less or more in its replay than its events lose one
by one; the page then names both amounts, and the rank with the sum that was ranked. Every day on which that changes is a commit on one chain with the day as
its timestamp. The change set is the `diff` between the two days, applied with `apply_diff`; the
flow and path indexes follow with `at()`, and the network of any day is `as_of(day)`. The same is
done for single events: 63 with their goods (the 40 worst of all and the 15 worst of each hazard, by
the demand that is unserved on the day), and for all others the report holds the *course* of the event,
the checkpoint at which every element comes back, from which the page replays them without goods. Such a
replay counts all demand that does not arrive, but its map has only the customers that are cut off, not the
regions that go short because the remaining lanes are full. The page says so in every view; in a run with
`--top-events 0 --replay-per-kind 0` that is every event with damage. One that damages neither today's
network nor the plan's leaves the goods as they were.

**Goods.** A maximum flow is not unique, and the incremental index vouches only for its value. To
have something to look at, every state of a replay is solved a second time from scratch: a
minimum-cost flow over the transit minutes ([`min_cost_flow`](library.md)) with an extra arc for
the demand that cannot be delivered, dearer than any route. The result is the maximum flow with the
fewest pallet-minutes, so when goods run short the quickest deliveries are served first and the
shortfall appears at the customers that take longest to reach. It is also a check by a different
algorithm: its undelivered demand must equal the index's in every state, or the run aborts.

**Measures** ([`engine.py`](../examples/resilience_lab/engine.py)). *Unserved demand* is total
demand minus the maximum flow on the day of the event; *cut off* is the demand of delivery points
with no path from any plant; *lead time* is the demand-weighted distance from the nearest plant;
*lost pallet-days* add the unserved demand up over the recovery. Per-event figures are over the
2,000 equally likely events (expected value, percentiles, worst case, share of events with any
loss). The *expected annual loss* (EAL) is the annual-weighted total of the lost pallet-days of a
stratified sample, with its standard error; the *exceedance curve* gives, for every loss, the rate
of events a year that lose at least as much, and a *return level* is the largest loss that events
reach at least once in so many years on average. Rates are sums of rounded weights and count with 12
digits: two typhoons that each come once in four years are one in two years. The report has every
step of the curve, so the chart on the page and the table of return levels below it tell the same
losses. The number of *fragments* after an event is derived from `Paths.diff`: every node a plant
still reaches is in the fragment of `SRC`, so the others are the components of the nodes the event
cut off, labelled in time proportional to the part cut off.

**Critical lanes** ([`cuts.py`](../examples/resilience_lab/cuts.py)). A maximum flow can have many
minimum cuts; they lie between the *minimal* one (the nodes the source reaches in the residual
graph, `MaxFlow.source_side()`) and the *maximal* one (all nodes except those that reach the sink
in the residual graph), both unique whatever maximum flow was found. The maximal cut is the
minimal cut of the reversed network, so a second `max_flow` index on a reversed copy of the
capacity layer, moved to each event's reversed state with `at()`, finds it. A lane lies in every
minimum cut exactly when it lies in both; these *binding* lanes are where one more pallet per day
of capacity delivers one more. The capacity shortfall of an event (unserved demand that still has a
route) is split evenly over its binding lanes; an event without one (production short, or
bottlenecks in series) keeps its shortfall unattributed.

**History and projects** ([`plans.py`](../examples/resilience_lab/plans.py)). Seven quarterly
commits on the main line (2025 Q2 to 2026 Q4) and 17 projects, each a branch of the latest
version: new lanes, widened lanes, local stock points (new production arcs) and plant expansions.
Two pairs are mutually exclusive because they change the same lanes differently. With other seeds and
a small `--density`, some quarters would leave customers short before anything has happened: a depot
closes, and the feeders of the next one are too thin for the points that move there. Such a quarter also
widens the lanes in the way, those of the minimum cut, by what is missing, in the same commit, and its
note says so. The default parameters need none of that. The report has the network of the last quarter,
which is today's, and the change sets of all quarters and of the projects in the plan. From these the page
finds the network whose goods it shows: that of a quarter, today's, or the one with the plan.

**Planner** ([`planning.py`](../examples/resilience_lab/planning.py),
[`lab.py`](../examples/resilience_lab/lab.py)). The planner minimises the EAL on a stratified
planning sample (1,351 events). A project is merged into a plan with `merge` (three-way, both
layers) and evaluated with *screening*: projects only add capacity, so where the plan serves all
demand they gain nothing, and elsewhere a project can only help if one of its arcs leaves the
source side of the plan's minimal minimum cut at that checkpoint — otherwise that cut keeps its
capacity, which bounds the flow, and the cut stays the same. Where it does, the project's state is
built as a branch of the plan's own state there (adding the project's arcs as the event and the
repairs so far leave them) and the plan's flow index moves to it with `at()`, which only sees
insertions. The result equals evaluating every event at every checkpoint; every tenth derived
state is rebuilt from scratch and compared, and plans with the same set of projects are
remembered. The *greedy* planner adds, round by round, the project with the largest EAL reduction
per billion yen (every remaining project competes in every round, also those without a gain on
their own; a project whose merge conflicts with the plan or that no longer fits the budget drops
out). The *lazy greedy* (CELF) re-evaluates a project only when its gain from an earlier round
could still lead; that shortcut is exact only if a project never gains more once others are built,
which complementary projects violate. A *branch-and-bound* search finds the best portfolio for a
quarter, half, three quarters and all of the budget: its bound adds, per project, the capacity its
arcs add across the plan's cuts, capped by what the union of all projects (the larger of each
alternative) saves, and fills the remaining budget fractionally — valid because a cut's capacity
bounds the flow whatever else is built. A search that ends has proved its portfolio the best one for
the planning sample. One that stops at its limit has the best portfolio that it saw, and the bound,
which is rounded up; without a search the greedy portfolio stands beside the bound alone. The page
calls a portfolio the best one only in the first case. The portfolio is assessed on a second, independent
stratified sample (annual figures) and on the 2,000 main events (per event), none of which the planner
used.

## Product families

The rest of the lab moves one commodity: any plant can serve any customer, so demand goes unserved
only where total capacity runs out. [`families.py`](../examples/resilience_lab/families.py) asks
what happens when products are not interchangeable. Each plant makes one of three product
families:

| Family | Plants | Share |
|---|---|---|
| food | Aichi, Ibaraki, Fukuoka | 37% |
| household goods | Saitama, Hyogo, Hiroshima | 34% |
| medical supplies | Osaka, Miyagi, Hokkaido, Niigata | 29% |

A family's share is its plants' share of production. Every delivery point needs each family in
proportion to these shares, split into whole pallets by the largest-remainder rule. Production
outside these plants (the Kumamoto plant of 2025 Q4, the projects' stock points) holds every
family in proportion. The families share every lane's capacity.

The demand that can still be delivered is then a maximum total multicommodity flow, with one
commodity per family and delivery point (3,846 of them). This is a linear program, which
[`multicommodity_flow`](linear-programming.md#multicommodity-flows) solves exactly by column
generation, with a certificate checked in rational arithmetic. Approximations would describe a
different network rather than constrain this one:

- routing the families one after the other lets the first take the capacity it wants;
- splitting every lane's capacity into fixed shares forbids the families to use each other's
  spare capacity.

The graph of a version is a branch of its capacity layer, with one source per family. The family
capacities of a production node add up to its capacity, and the family demands of a point to its
demand. Merging the families therefore gives exactly the single-commodity network: every
multicommodity flow is also a single-commodity flow, and the families can never deliver more. The
lab checks this for every event.

It solves the flow for the intact network and for every reference event (the worst events and
the worst of each kind, the same as in the event details), on the current network and on the
portfolio's. The certificate prices the lanes. A lane with a positive price is saturated in every
maximum flow of the families, and one more pallet per day of capacity on it can raise the total
by at most its price. A lane without a price would deliver nothing more. The page compares these
lanes with the lanes in every minimum cut of the single-commodity model.

## How it uses Chronograph

| Feature | Where in the lab |
|---|---|
| `Graph`, `commit`, `Snapshot.branch` | every version: the generated network, quarters, projects, plans, one branch per event evaluation, one per recovery checkpoint, one per derived project state and one per day of a replay (about 53,000 snapshots per run) |
| `max_flow(..., policy="dynamic")`, `MaxFlow.at` | capacity KPI of every event branch, repaired from the parent version's flow; along every recovery chain (repairs are insertions); from a plan's event state to a project's derived state |
| `MaxFlow.on_source_side`, `cut_edges`, `source_side` | screening of projects against a plan's cut; the minimal cut, and the maximal one from an index on the reversed capacity layer |
| `sssp(..., policy="dynamic")`, `Paths.at`, `Paths.diff` | lead times, cut-off customers and fragments; the KPIs are updated from the distances that changed, never by scanning every delivery point |
| `connectivity(..., policy="dynamic")` | fragments of the main line, the plans and the replayed events; a fresh index checks the derived count |
| `merge`, `MergeConflictError.conflicts` | portfolio construction and search; exclusive alternatives conflict with base, plan and project values |
| `diff`, `Snapshot.edge_history` | quarterly change sets and per-lane capacity histories |
| `Graph.apply_diff`, `commit(timestamp=…)`, `Snapshot.as_of` | replays: the change from one day to the next (repairs and new damage in one commit), and the network of any day |
| `algorithms.min_cost_flow` | the goods of every replayed state by the quickest routes, and a second opinion on the undelivered demand |
| `Snapshot.content_digest` | outcome cache (branches with identical content reuse an earlier result); the checks that a recovery chain and a derived state equal the states built from scratch |
| `bridges`, `articulation_points`, `core_numbers`, `dominator_tree` | structural single points of failure of the physical network |
| `algorithms.multicommodity_flow` | product families: exact maximum total multicommodity flows of the reference events, and the lanes their certificates price |
| index `mode` and `stats` | the engine panel: incremental updates, rebuilds and their recorded reasons |

Every tenth evaluation of the two full assessments is recomputed from scratch on the same
snapshots and compared (KPIs, the set of cut-off customers and the fragment count), including
evaluations whose outcome came from the digest cache; every tenth derived project state is
rebuilt from the merged version and its flow recomputed. Every tenth state of a replay is compared
with fresh indexes, and every state with `as_of` its day, with its routed goods and, for single
events, with the event's recovery. Any difference aborts the run.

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
assert after.cut_edges() == [("B", "y", 25)] # the cut closest to the plants
assert paths.diff(moved) == {"x": (80, 125), "y": (95, 110)}  # only what changed
assert after.value == cg.max_flow(hit_cap, "SRC", "SINK").value
```

The minimum cut of this event is not unique. The cut closest to the customers, found as the
minimal cut of the reversed network, runs through the lane y–x and the demand of y instead: no
arc lies in every minimum cut, so more capacity on B–y alone would deliver nothing. Recovery is a
chain: the repaired network is a branch of the damaged one, the index follows it with an
incremental update, and the repaired content equals the intact network's.

```python
rev = cg.Graph(directed=True)
rev.add_nodes(hit_cap.nodes())
rev.add_edges([(v, u, w) for u, v, w in hit_cap.edges()])
back = cg.max_flow(rev.commit("reversed"), "SINK", "SRC")
minimal = {(u, v) for u, v, _ in after.cut_edges()}
maximal = {(v, u) for u, v, _ in back.cut_edges()}
assert maximal == {("y", "x"), ("y", "SINK")} and not minimal & maximal

day3 = hit_cap.branch()                      # three days later the lane A–x is back
day3.add_edges([("A", "x", 25), ("x", "A", 25)])
repaired = day3.commit("day 3: A–x repaired")
again = after.at(repaired)                   # at() along the chain: an insertion
assert (again.value, again.mode) == (40, "incremental")
assert repaired.content_digest() == base_cap.content_digest()
lost = (flow.value - after.value) * 3        # 15 pallets/day for three days
assert lost == 45
```

## What the reference run shows

Figures from a local run with the default parameters (seed 7, 2,000 events, stratified samples
of 1,351 events; Chronograph 0.5.0, CPython 3.13, Windows x86-64). The live page shows the
figures of the site build, which can differ slightly: floating-point library functions differ
across platforms, and a draw that lands within a rounding error of a damage probability can go
the other way.

- **Risk today.** Expected unserved demand is 248 pallets per day per event (0.39% of demand); 38%
  of the events cause some loss; the 99th percentile is 4,531 and the worst event, an M7.1 inland
  earthquake under Tokyo, leaves 12,281 pallets per day (19.5%) undelivered on the day. With
  recovery, an event costs 3,457 lost pallet-days on average; the Tokyo earthquake costs 280,754
  (its shortfall barely changes in the first week, roughly halves on day 14 and ends on day 30).
  Okinawa has the
  most demand cut off (its two sea routes fail together in typhoons), and the Kagoshima–Naha
  route is the most frequent bottleneck: alone, it cannot carry Okinawa's demand.
- **Stable cuts.** In all 303 events with a capacity shortfall the minimum cut is unique (the
  cuts closest to the plants and to the customers coincide), so the criticality ranking is the
  same as with the cut closest to the plants, and now proved independent of that choice. In 3 of
  them no lane is binding (2.8 pallets/day per event stay unattributed).
- **Single points of failure.** `bridges` finds two trunk bridges (Fukuoka–Saga and Saga–Nagasaki)
  and `dominator_tree` shows that every supply path to Nagasaki crosses Saga and every path to Saga
  crosses Fukuoka.
- **Annual loss.** With the illustrative rates the network loses 24,915 ± 5,159 pallet-days a year
  on the independent sample (about 0.1% of a year's demand), in 5.9 loss events a year. Earthquakes
  in Kanto bring 43% of it (10,629), typhoons 3,636 and floods in Kanto 3,621; 84% of the loss
  accrues between days 1 and 30 of a recovery. The 10-year loss is 49,174 pallet-days and the
  100-year loss 249,494; the 200- and 500-year levels are no larger, because the sample holds no
  event between that one and its rarest (255,838 pallet-days, once in about 3,200 years).
- **Replays.** The 10,000 simulated years have 21 events each on average and lose 24,852
  pallet-days a year today and 10,992 with the plan, close to the expected annual loss they
  estimate (24,915 and 11,028). Most years are far better than the average: half of them lose at
  most 11,381 pallet-days, one in ten more than 59,774 and one in a hundred more than 258,510.
  The plan lowers these percentiles to 7,514, 24,249 and 62,109. In the three years shown it
  lowers the loss from 11,381 to 6,705 (typical), from 59,774 to 32,769 (bad) and from 258,510 to
  29,152 (disaster). The worst typhoon leaves 4,382 pallets a day undelivered on the day it
  strikes, 759 a day from day 3 and none from day 14; with the plan every delivery arrives
  throughout: the new ring road then carries 6,382 pallets a day from Saitama to Kanagawa instead
  of 4,374. The worst snowfall shows the limits: 1,822 pallets a day today and still 1,730 with
  the plan.
- **History.** Retiring the Osaka–Kitakyushu ferry (2025 Q3) raised expected unserved demand by
  almost 30% (268 → 347 on the first 400 events); the Kumamoto plant one quarter later more than
  undid it (→ 202), because Kyushu then needs less freight from Honshu. Okinawa's demand growth and
  the Tomei road works each added about 10%.
- **Rare events in planning.** On the 400 equally likely planning events of the earlier version of
  the lab, five projects showed no gain at all and a sixth almost none. On the stratified planning
  sample every one of the 17 projects shows its value, with an honest standard error: the Shikoku
  distribution centre saves 90 ± 80 pallet-days a year (in 4 of the 1,351 events), the Kisei
  expressway 171 ± 118, the Sanriku coastal expressway 35 ± 31, the Hakodate RoRo 24 ± 24 (one
  event), the Hokuriku widening 14 ± 10 and the Hokkaido plant 12 ± 12 — tens of pallet-days a
  year against 2,387 for the Ken-O-Do ring road. Screening evaluated each project in 2 to 126
  derived states; the other 1,300 to 1,500 event checkpoints with a loss were screened out.
- **Planning.** The greedy portfolio (¥142 billion: the reopened Osaka–Kitakyushu ferry, the small
  Okinawa stock point, the Ariake ferry, the Ken-O-Do ring road, the 4-lane Tomei widening and the
  San'in upgrade) lowers the EAL from 18,069 to 10,916 pallet-days a year on the planning sample
  and from 24,915 to 11,028 on the independent one (−56%); on the 2,000 main events it lowers
  expected unserved demand from 248 to 148 per event and lost pallet-days from 3,457 to 1,453. The
  large stock point and the 6-lane widening are rejected by merge conflicts.
- **The greedy gap.** The branch-and-bound search proves the greedy portfolio optimal for ¥38 and
  ¥75 billion; for ¥112 billion the best portfolio takes the 6-lane widening instead of the ring
  road and the 4-lane widening (greedy gap 2.8%), and for ¥150 billion it is the reopened
  ferry, the large Okinawa stock point, the Ariake ferry, the second Kagoshima–Naha vessel, the
  6-lane widening and the Shikoku distribution centre (¥148 billion, EAL 10,100): the greedy
  portfolio reaches 89.8% of the best reduction (gap 10.2%). The search evaluated 73 plans at the
  full budget. The lazy greedy chose the greedy portfolio, too. Both start from the 17 projects
  evaluated on their own; from there it evaluated 10 merged plans, and the greedy planner 62. (These are
  plans, not time: the planner remembers the figures of every set of projects, and the lazy greedy comes
  second.)
- **Product families.** The intact network serves every family in full, but in 37 of the 41
  reference events the families leave more demand unserved than one commodity: 6,277 pallets per
  day on average against 5,441, and up to 5,389 more (8.6% of demand) in the M6.7 earthquake near
  Saitama (13,842 against 8,453, two thirds of it household goods). With the portfolio the means
  are 3,361 and 2,754, and 12 events remain worse. The certificates move the bottlenecks. The
  links into Kyushu (Shimane–Yamaguchi, Hiroshima–Yamaguchi and the Ehime–Oita sea route) are
  priced in 29 to 32 of the events, but are in every single-commodity minimum cut in at most 3.
  The Kagoshima–Naha route, a single-commodity bottleneck in 32 of these events, has no price in
  any family certificate: more capacity there would deliver nothing more.

**Engine.** The run took 107 s and committed 53,066 snapshots. The single-commodity pipeline took
35 s of it: 7,200 event evaluations, 4,982 recovery chain steps, 4,474 derived project states
(177,516 checkpoints screened out) and 154 merges. Per evaluation, the median incremental update
took 0.85 ms. Every tenth evaluation of the two full assessments, 400 in all, was recomputed from
scratch and matched; 40 of them had reused an outcome from the digest cache, and on the other 360
the update took 0.95 ms incrementally against 3.21 ms from scratch (3.4×). Maximum flow dominates
(0.86 ms against 2.72 ms); shortest paths were 7.4× faster and the KPI update from `Paths.diff`
12.5× faster than a full scan. The derived fragment count took a median 1.3 µs per evaluation
(13,722 cut-off nodes labelled in all), where a fresh connectivity index took 30 µs; the
connectivity index itself only follows the main line, the plans and the events with details. Along
the recovery chains and onto derived project states the flow index updated incrementally 9,454
times and rebuilt twice; 449 derived states were rebuilt from scratch and matched.

The product families took 47 s: 84 exact multicommodity flows (2 per reference event and 2 for the
intact network), 0.56 s in the median and 0.97 s for the longest. With the solver as it is now they take
about half as long ([performance](performance.md#exact-linear-programs-and-multicommodity-flows-05)).
A median master problem holds 31,191.5 paths and 6,805 rows, and one pricing round is enough. The
floating-point basis was optimal in exact arithmetic in all 84 flows, so the exact simplex never
pivoted.

The replays took 25 s and 20,736 of the snapshots: 132 timelines (three years and 63 events, each
on both networks) with 848 states, onto which the flow and path indexes moved 1,675 times
incrementally and 9 times by a rebuild, and the courses of all 2,000 events. 162 states were
recomputed with fresh indexes and matched. Most of the time went into the goods: 654 different
networks at a median of 0.16 s each, 15 s on eight threads.

These timings are from one machine; they are illustrations, not benchmarks
([performance](performance.md) has the controlled measurements).

## Run it

Install the library from a locally built wheel ([README](../README.md#install-locally-five-minutes)),
then, from the repository root:

```bash
PYTHONPATH=examples .venv/bin/python -m resilience_lab --out report.json
PYTHONPATH=examples .venv/bin/python -m resilience_lab --events 300 --plan-floor 1 --out small.json
python scripts/resilience_data.py   # the site's copy, with provenance: build/site/demo/resilience/data.json
```

Options: `--seed` (an integer of any size), `--density` (delivery points: a positive finite scale, with 5
to 90 of them in every prefecture), `--events`, `--quarter-events`, `--plan-events` (events of each
stratified sample in proportion to the strata), `--plan-floor` (events per stratum at least; 0 lets
strata stay empty, and the report and the page state the share of the generator that the others cover; a
stratum with a single event leaves the standard errors unknown), `--budget` (billion yen; 0 builds
nothing), `--check-every` (recompute every k-th evaluation; 1 checks all of them), `--top-events` (the
worst events of all, reported in detail and replayed with their goods), `--exact-limit` (plans the
branch-and-bound search may evaluate per budget; 0 skips it, and a search that hits the limit reports an
upper bound of the greedy gap instead of a proof), `--replay-years` (simulated years from which the shown
ones are picked) and `--replay-per-kind` (events of each hazard replayed with their goods, besides those;
events without a loss are not among them). A value out of range is a usage error that names the option,
and nothing is run or written. `Params` refuses the same values with a `ValueError`, and what is no number
of the right kind, such as a seed of 0.5 or `True`: the *Engine* view of the page gives the command with all
of them, and that must make the report again. The report is a JSON document with the sections `meta`,
`geo`, `network`, `quarters`, `risk`, `events` (one compact row per event, plus index statistics and the
recovery of the worst events), `annual`, `plan`, `families` (the product families of the reference
events), `replay` (the states of the replayed years and events with their goods, and the course of every
event) and `engine`. Reports with the same parameters differ in their timings, and in their version IDs if
one process made them: the first number of an ID counts the graphs that the process has created.
`resilience_lab.lab.comparable(report)` leaves both out, so that two reports can be compared. The full run
takes just under two minutes, almost half of it for the product families and a quarter for the replays.

The page is plain JavaScript without dependencies ([`site/demo/resilience`](../site/demo/resilience/)):
`report.js` reads the report with every digit of its integers, `timeline.js` turns it into timelines,
states and captions, `claims.js` says in words what the report proves, whatever its parameters,
and `player.js` moves the time, the goods and the hazards. `app.js` reads the address and passes the
report and view state to `map.js` and the eight tabs, one module per tab. `playback.js` connects the
player to the map and the active tab. `components.js` provides shared charts and labels, and
`../frames.js` keeps wide tables in frames. To look at a report of your own, put it next to the page as
`data.json` and serve the site. It must come from the same commit as the page, or from one whose reports have
the same form (`meta.format`); the page says so if it has not. The tests:

```bash
node tests/site/resilience_lab.mjs                                             # the playback logic
node tests/site/resilience_lab.mjs build/site/demo/resilience/data.json        # every event and year of a report, too
node tests/site/resilience_lab_browser.mjs build/site                          # the built page in a local Chrome or Edge
python tests/site/lab_reports.py                                               # small reports in build/lab, for both
```

## Limitations

- **Product families only for the reference events.** The risk figures, the annual loss and the
  planner still move one commodity; the product families are evaluated exactly, but only for the
  intact network and the reference events, before and after the portfolio. Each customer needs
  the families in fixed proportions, no family substitutes for another, and contracted plant
  regions are not modelled. Exact multicommodity flows cost about 0.4 s each on this network,
  where an incremental single-commodity update costs about a millisecond, so planning with them
  would need far fewer events or an incremental multicommodity method.
- **Steady states between repairs.** Within a checkpoint span the flow is a steady state: no
  inventory, no backlog carried over, no congestion. Repairs complete on the checkpoint days and
  take synthetic durations that depend on neither the plan nor other events. In the risk figures,
  the annual loss and the planner, events do not overlap; in a replayed year their damage does, but
  repair crews are never short.
- **One flow of many.** The goods on the map are the quickest of all maximum flows, a convention of
  the display. Real carriers would neither know the optimum nor serve the nearest customers first.
- **Illustrative frequencies.** The annual rates are invented; events are independent. Within an
  area the events follow the generator, typhoons have one national rate, and the annual magnitude
  law only reweights the sampled magnitudes (truncated at each zone's maximum).
- **Sampling error.** Stratification with a floor (`--plan-floor`) guarantees that every stratum is
  represented, not that the rarest damage is: a project that helps in one sampled event has a standard
  error as large as its gain, and losses rarer than the sample's rarest event do not appear (the return
  levels stop growing). The exact search is optimal for the planning sample, not for the hazard model
  itself; the independent sample shows how the portfolio fares outside it.
- **Attribution.** Shortfalls are split evenly over the lanes in every minimum cut, a convention;
  lanes in some minimum cuts but not all get nothing (none in the reference run).
- **Connectivity rebuilds.** The fragment count no longer needs the connectivity index per event,
  but the index itself still rebuilds when a removal disconnects a component (by design); a
  decremental structure for large networks is library work
  ([#8](https://github.com/yoichiozaki/chronograph/issues/8)).
