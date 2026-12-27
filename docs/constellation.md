# Constellation: a network that never holds still

[![The page: a globe with satellites and the fastest routes from Tokyo, a counter at 50,700 versions per second, and a timeline of the last five minutes](../site/demo/constellation/preview.jpg)](https://yoichiozaki.github.io/chronograph/demo/constellation/)

[Constellation](https://yoichiozaki.github.io/chronograph/demo/constellation/) runs a satellite
network live in the browser: 4,408 satellites over 120 cities, 11,234 links at the start. A
satellite rises or sets over a city, or the latency of a link crosses to its next value, about
1,700 times per second of the network's time. **Every one of these events is a commit**, and the
fastest routes from the chosen city to every other node are exact in every version. The page runs
the network at 30 times real time by default, some 50,000 versions per second.

Nothing is precomputed and nothing is sent anywhere. The page loads the
[WebAssembly build](wasm.md) of the engine and does all of this in one worker:

- **Follow**: a shortest-path index moves to every version, in a few microseconds. Computing the
  routes of one version from scratch takes eighty to a hundred times as long; a switch makes the
  engine do that instead, and the network slows down in front of you.
- **Look back**: the last five minutes stay open, about half a million versions, and each of them can
  be opened. Dragging the timeline goes to a moment; from there, the buttons below it and the keys
  `,` and `.` go from one version to the next, a cell stands for each of its neighbors, and a number
  opens the version it names. The page says what made that version. All of this takes a few
  milliseconds, routes included, and the network can be played from there again.
- **What if**: a solar storm takes out one satellite after the other, or you take out the ones you
  click. That happens on a branch, from now or from any version you went back to. The network as it
  is goes on beside it, on the same orbital events.
- **Check**: once a second, every route table is compared with one computed from scratch.

[`examples/constellation.py`](../examples/constellation.py) is the same network in Python. The two
programs share no code, and their event streams are identical, byte by byte
([tests](#tests)).

## Why every change matters

Simulators of such networks compute routes at fixed intervals:
[Hypatia](https://bdebopam.github.io/papers/imc2020-hypatia.pdf), for example, every 100 ms by
default. Its authors note that in between "the paths being used may deviate from the shortest" and
that steps of one second miss a substantial number of path changes between some cities. In the
real network, a scheduler reassigns satellites to user terminals
[every 15 seconds](https://arxiv.org/abs/2307.00402).

What does a route table lose if it is computed at intervals and used until the next one? The page's
third mode shows it, and the Python example measures it, by the same rule (below). Over one minute of
network time, from Tokyo to the other 119 cities, sampled four times per second:

| Table refreshed every | Cities cut off, on average | Cities on a longer way than necessary |
|---|---|---|
| change | 0 | 0 |
| 1 s | 1.3% | 1.8% |
| 5 s | 4.2% | 6.0% |
| 15 s | 13.6% | 12.0% |
| 60 s | 44.4% | 11.9% |

A city is cut off when a link on its route has disappeared since the table was computed. A sample at the
moment at which a table is due still finds the one before.

This is what staleness costs when the changes are not known in advance. The orbits are: an operator
can compute tomorrow's tables today and switch to them in time. Failures, weather and load are not,
and they are the reason to follow a graph change by change.

In its third mode the page computes a table from scratch at every multiple of 15 seconds of the network's
time. The table comes into use with the next change, 0.6 ms later on average, and is replaced by the next
one in the same way. So a version that lasts from before such a moment until after it keeps the table
that it had: a table belongs to versions, not to the clock. What it is worth follows from its routes and
the changes since: which links of them are gone, and how long the others take now. That is a matter of
the version alone. So the counter, the routes, the globe and the timeline say the same about a version,
whether one watched it, goes back to its moment, asks for its number, or chooses the mode only then, and
a branch goes on with the table that is in use where it begins. In the Python example, too, a sample finds
the same however many others there are: the time of the version says which table it has, and
[`as_of`](semantics.md#timestamps-and-time-travel) finds the version for which that was computed. The exact
table follows underneath all the while; back in the first mode, nothing is missing.

The page draws the way to a city that is cut off in red. That is what the table still has, but no route: it
has no hops to count, and none to cut.

## How many satellites can fail

The storm takes out satellites in random order until 90% are gone. The latency of a route rises
in steps, slowly at first, and then the network falls apart. The Python example goes back to second
30 and branches once per share:

| Satellites gone | Cities cut off from Tokyo | The others are further away, on average, by |
|---|---|---|
| 10% | 0 | 0.5 ms |
| 30% | 0 | 1.3 ms |
| 50% | 0 | 8.5 ms |
| 70% | 2 | 21.8 ms |
| 90% | 118 | |

That is a [percolation threshold](https://en.wikipedia.org/wiki/Percolation_threshold): a mesh
with four neighbors per node keeps working for a long time and then breaks within a small range.

## The model

| Part | Real | Simplified |
|---|---|---|
| Orbits | The five shells of the first-generation constellation as [authorized by the FCC in April 2021](https://docs.fcc.gov/public/attachments/FCC-21-48A1.pdf): altitudes of 540 to 570 km, inclinations of 53 to 97.6 degrees, 4,408 satellites. | Circular orbits around a spherical Earth, all slots filled. The offset between neighboring planes is not public; it was chosen for even coverage. This is not the constellation as it flies today. |
| Laser links | The Earth turns, distances and light are to scale. | Four per satellite: to both neighbors in its plane and to the same slot of both neighboring planes, a common assumption ("+grid"). The planes of the polar shells are too far apart for the latter. |
| Links to the ground | A satellite must stand at least 25 degrees above the horizon. A link lasts less than five minutes. | Every city reaches all satellites above that angle, without limits on beams or capacity. |
| Latency | The distance at the speed of light, one way, rounded to 20 µs (6 km). | No processing and no queues. Cities may relay. |
| Glass fibre, for comparison | Light is 1.47 times slower in glass. | A straight line over the ground, which no cable follows. |
| Cities | Coordinates from Natural Earth: the largest places at least 340 km apart, and ten islands. | |

That routes through space can beat any cable over long distances was shown for this constellation
by Handley, ["Delay is Not an Option: Low Latency Routing in
Space"](https://doi.org/10.1145/3286062.3286075) (HotNets 2018).

The network is a pure function of time. [`orbits.js`](../site/demo/constellation/orbits.js) computes
all positions every 250 ms of network time and the moment at which each link changes in between.
An event is one of three edits: `add_edge`, `set_weight` or `remove_edge`, with its time in
microseconds as the commit's timestamp. A lost satellite is a `remove_node`.

## How it runs

One worker holds the engine; the page only draws. For each batch of events, the worker makes one
request ([`advance`](wasm.md#operations)), which commits every event in turn, moves the route table
through all the new versions and reports each change of the latencies that the timeline shows:

```js
const reply = cg.call("advance", {
  parent: head,
  commits: events.map((e) => ({ edits: [edit(e)], timestamp: e.time })),   // one version each
  indexes: [routes],
  watch: ["London", "New York"],
  digest: false,
});
reply.versions;             // how many versions were made
reply.indexes[0].watched;   // [[commit, "London", latency], ...]: the curve, exact at every version
```

In Python the same is a loop. This is the core of the example on a ring of eight satellites:

```python
import chronograph as cg

ring = [f"s{i}" for i in range(8)]
sky = cg.Graph(directed=False)
sky.add_nodes([*ring, "Tokyo", "London"])
sky.add_edges([(a, b, 6_600) for a, b in zip(ring, ring[1:] + ring[:1])])
sky.add_edges([("Tokyo", "s0", 2_400), ("London", "s3", 2_000), ("London", "s4", 3_100)])
now = sky.commit("start", timestamp=0)
routes = cg.sssp(now, "Tokyo", policy="dynamic")

events = [(180_000, "s0", 2_420), (410_000, "s0", None), (410_000, "s1", 3_400), (730_000, "s1", 3_380)]
curve = [(0, routes.distance_to("London"))]
for time, satellite, latency in events:
    if latency is None:
        sky.remove_edge("Tokyo", satellite)                   # it sets
    elif now.has_edge("Tokyo", satellite):
        sky.set_weight("Tokyo", satellite, latency)           # it comes closer or goes away
    else:
        sky.add_edge("Tokyo", satellite, latency)             # it rises
    now = sky.commit(timestamp=time)
    routes = routes.at(now)                                   # exact in every version
    curve.append((time, routes.distance_to("London")))
assert curve[1:] == [(180_000, 24_220), (410_000, None), (410_000, 18_600), (730_000, 18_580)]

before = now.as_of(409_999)                                   # any earlier moment
assert before is not None and before.has_edge("Tokyo", "s0")
storm = before.branch()                                       # and what if, from there
storm.remove_node("s2")
assert cg.sssp(storm.commit(), "Tokyo").distance_to("London") == 2_420 + 4 * 6_600 + 3_100
```

- **One owner of the state.** Only the network in the worker knows what is on display: the line, the
  version, the city that the routes start from, the target, the mode. The page sends numbered commands
  and does not wait for them. The worker carries them out in their order and judges them by the state
  that it finds, because the page may have shown an older one when somebody clicked: a target is a
  city, not a place in the list, and a step goes on from where the step before it led. Every frame
  tells the whole state and the number of the last command in it, and the controls follow a frame that
  knows of all commands. What is chosen while the engine loads waits for it.
- **Bounded memory.** A snapshot keeps the changes of all commits before it. Every seven and a half
  seconds of network time the worker starts a new history from the same content
  ([`without_history`](semantics.md#endless-histories-without_history)) and keeps the last version of
  the finished stretch. From those, every version in between can be opened. What is older than the
  table that was in use five minutes ago is freed, and memory stops growing.
- **Rewinding** is [`as_of`](semantics.md#timestamps-and-time-travel) on the stretch that contains
  the moment, and a new index for the version it returns. When the clock stands still, the newest version
  gets one, too: of two equally fast routes, the index that followed the changes may have kept the other,
  and a version should look the same whenever one comes back to it.
- **Single versions.** The model computes times to the microsecond, and changes share one now and then:
  the 102,568 versions of the first minute have 99,687 different times. A moment stands for the last
  version of its microsecond. So the versions are numbered, from the launch, version 0, on, and the
  worker writes down in 11 bytes what made each of them: when, which link, and its latency since then.
  To open version *n*, it asks for the moment of that version and goes back from there with
  [`parent`](wasm.md#operations), one change at a time, until it is at *n*. What the page says about the
  version is its [`diff`](wasm.md#operations) from its parent. A version that somebody has chosen stays on
  display until another one is chosen, also when the branch beside it goes, and on the other line if that
  one has it as well. A branch starts from a version, too: if
  others follow in its microsecond, the branch makes their changes next. It begins when that version was
  made, not at the moment that the clock shows, so it is the same however one got there, and its own
  versions are numbered on from there. How many can be opened, and which numbers, is said of the line on
  display, and the launch counts for as long as it is kept; a number that this line does not have, or has
  no longer, opens nothing, and the page says which ones there are.
- **Branches.** A what-if forks the version on display. Both lines then take the same events, except
  those of lost satellites, and `paths_changes` compares their tables: five times per second while the
  network runs, and for the very versions on display when it stands still. It is a comparison of the exact
  tables from one city, so it is made again after every command, and in the third mode there is none. New
  failures begin a new branch, which replaces the one before. A satellite that has failed already cannot fail
  again: taking it out changes nothing, and what is still to fail on the branch does.
- **When the machine cannot keep up**, the clock slows down; no event is ever skipped.
- **Without a graphics card** the processor draws the globe, on the cores that the engine needs. The
  page then draws fewer pixels and spends 30% of the time on it at most. Browsers do not always say
  that there is no graphics card, so pictures that take too long count as well.

## Measurements

Windows 11, Intel Core i7-12700K, one thread, 2026-12-25; the memory on 2026-12-26. This processor has
performance cores and efficiency cores, and which of the two a background program gets decides about a
factor of two. The figures are for performance cores.

| | per version, exact routes included | versions per second | routes of one version from scratch |
|---|---|---|---|
| Rust, one commit and one `at` per event | 3.1 µs (1.2 edit, 0.3 commit, 1.6 index) | 259,000 | 346 µs |
| Python, [`examples/constellation.py --seconds 60`](../examples/constellation.py) | 5.3 µs | 189,000 | 386 µs |
| WebAssembly in Node.js, [`scripts/bench_constellation.mjs`](../scripts/bench_constellation.mjs) | 5.0 µs | 181,000 | 526 µs |
| The page in Chrome 159, as fast as it goes (four runs) | 5.4 to 6.6 µs | 130,000 to 147,000 | 580 to 617 µs |
| The page in Chrome 159 at 30 times real time (four runs) | 6.4 to 7.4 µs | 51,000 to 51,500 | 568 to 585 µs |

- The rates of the Rust and Python rows are for commits and index alone, over the 102,568 events of the
  first minute. That of the Node.js row also pays for the orbits, and that of the page for the table
  sent to the globe ten times per second and for the checks. The page shows its own figures while
  it runs.
- On four efficiency cores and without a graphics card, the page still keeps up with 30 times real
  time: 48,000 to 49,500 versions per second in three runs. So does GitHub's CI machine (49,100),
  and so do Firefox 162 and WebKit 27.2, the engine of Safari (50,700 each, in Playwright's builds).
- An event changes the table's entries of 4 nodes on average (of 4,528), and none of the 102,568
  events needed a rebuild.
- Two tables that follow the same events take 6.9 µs per version, eight take 18.
- A version costs about 220 bytes. Five minutes of history, 515,000 versions, make 125 MB in all, and
  what the worker writes down about them another 6 MB. It stays at that: after four hours of network
  time, 24.5 million versions, the engine held 128 MB, as after half an hour.
- Opening a version of the past takes 2.3 ms (median of 60 moments; the slowest took 8), and
  2.9 ms with its routes.

More figures and the method: [performance](performance.md#a-version-per-event-05).

## Tests

- [`tests/site/constellation.mjs`](../tests/site/constellation.mjs) (CI and Pages) drives the
  network on the WebAssembly engine without a browser. It compares the visible satellites with the
  definition of 25 degrees; the events with the closed form of the network; every link of many
  versions (new, old, on branches and on branches of branches) with a replay of the events; every
  version of the first second, and those that share a microsecond, with the event of their number;
  the routes with a separate Dijkstra; the recorded latencies with that Dijkstra, version by
  version; a table that is refreshed now and then, watched and looked up later, with one from
  scratch for the links of its refresh whose ways are followed through the links of the moment, also
  in a small network of satellites that stand still, where a version outlasts several refreshes; the
  versions around every refresh, and the branches from them, by each way that leads there, which
  must all show the same; a version that was chosen with itself, after the lines beside it have
  changed; the memory after 400,000 versions with its bound; and the measured time of a table from
  scratch with that of a simulated machine. It runs the worker, too, and sends it hundreds of random
  commands without waiting for its frames: they must agree with a model of what the commands mean.
  What a frame says about the cities that a failure moves away must be what a Dijkstra on the links
  with and without the satellite gives, from every city that the routes start from.
- [`tests/python/test_constellation.py`](../tests/python/test_constellation.py) does the same for the
  Python example. Both check
  [`constellation_parity.json`](../tests/site/constellation_parity.json): the SHA-256 of the first
  3,407 events, the content digests of the graphs before and after them, those of the four tables that
  are computed every 15 seconds in the minute above, and how many cities these cut off at each of its 241
  samples. The Python test also takes some of the samples only, when a table is due, at other times or
  back in time, and random streams with long pauses, whose tables it works out from the links alone. The
  percentages in the table above are those that the example prints.
- [`tests/site/constellation_browser.mjs`](../tests/site/constellation_browser.mjs) (before every
  deployment) runs the page in a headless browser: that it starts by itself and commits thousands of
  versions per second, the three modes, rewinding, in the third mode too, single versions with the
  field, the buttons, the keys and the cells, how many there are on each line and what a number
  without a version leads to, that a chosen version stays, what the failures mean from another city,
  the card of a city in another version, the storm, the keyboard, small screens, reduced motion,
  what is chosen while the engine loads, quick clicks and keys with a slow worker, a machine without
  a graphics card, a browser without WebGL, and that it asks no other server for anything.

Coastlines and cities come from [Natural Earth](https://www.naturalearthdata.com) (public domain)
through [`scripts/earth_data.py`](../scripts/earth_data.py), which pins the source files by digest.
