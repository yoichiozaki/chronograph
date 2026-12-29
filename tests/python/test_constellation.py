"""Tests of the Constellation example (``examples/constellation.py``) against the installed package:
the geometry against its definitions, the event stream against the closed form of the network, the
routes against a Dijkstra written here, and both against what the page computes in JavaScript
(``tests/site/constellation.mjs`` checks the same fixture, ``constellation_parity.json``: what
``--fingerprint 8`` prints, the four tables that are computed every 15 s in a minute, and the cities that
they cut off, and distances over ground)."""

from __future__ import annotations

import contextlib
import hashlib
import heapq
import importlib.util
import io
import itertools
import json
import math
import random
import re
import sys
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

import chronograph as cg

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "examples"))

import constellation as model  # noqa: E402

Links = dict[tuple[str, str], int]
#: The last version of a moment: when it was made, its links, and the version itself.
State = tuple[int, Links, cg.Snapshot]


def dijkstra(links: list[tuple[str, str, int]], source: str) -> dict[str, int]:
    around: dict[str, list[tuple[str, int]]] = {}
    for a, b, latency in links:
        around.setdefault(a, []).append((b, latency))
        around.setdefault(b, []).append((a, latency))
    best: dict[str, int] = {}
    queue = [(0, source)]
    while queue:
        latency, node = heapq.heappop(queue)
        if node not in best:
            best[node] = latency
            for other, more in around[node]:
                if other not in best:
                    heapq.heappush(queue, (latency + more, other))
    return best


class ConstellationExample(unittest.TestCase):
    divisible = True  # among processes: what it prepares takes no time (scripts/parallel_unittest.py)
    net: model.Constellation

    @classmethod
    def setUpClass(cls) -> None:
        cls.net = model.Constellation(model.load_cities())

    def fixture(self) -> dict[str, Any]:
        parity = ROOT / "tests" / "site" / "constellation_parity.json"
        content: dict[str, Any] = json.loads(parity.read_text(encoding="utf-8"))
        return content

    def test_the_page_computes_the_same_network(self) -> None:
        fixture = self.fixture()
        del fixture["old_table"]
        del fixture["ground_km"]
        self.assertEqual(model.fingerprint(self.net, fixture["steps"]), fixture)

    def test_ground_distances_match_the_page_and_the_city_selection(self) -> None:
        spec = importlib.util.spec_from_file_location("earth_data", ROOT / "scripts" / "earth_data.py")
        assert spec and spec.loader
        earth_data = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(earth_data)
        cities = {city.name: city for city in self.net.cities}
        # Reference arcs from the haversine formula, in km. Allow a metre near the ends of acos.
        for source, target, km in self.fixture()["ground_km"]:
            with self.subTest(source=source, target=target):
                a = cities[source]
                b = model.City("antipode", -a.latitude, a.longitude - 180) if target == "antipode" else cities[target]
                self.assertAlmostEqual(model.over_ground(a, b), km, delta=0.001)
                self.assertAlmostEqual(earth_data.distance(a, b), km, delta=0.001)

    def test_old_tables_are_worth_what_the_page_and_the_guide_say(self) -> None:
        tables: list[model.OldTable] = []

        class Kept(model.OldTable):
            def __init__(self, period: int) -> None:
                super().__init__(period)
                tables.append(self)

        out = io.StringIO()
        with mock.patch.object(model, "OldTable", Kept), contextlib.redirect_stdout(out):
            self.assertEqual(model.main(["--seconds", "60", "--source", "Tokyo"]), 0)
        expected = self.fixture()["old_table"]
        (table,) = [t for t in tables if t.period == expected["period"]]
        self.assertEqual(table.cuts, expected["cut"])
        self.assertEqual(table.asked, len(table.cuts) * (len(self.net.cities) - 1))
        printed = re.findall(r"^ +(\d+) s +([\d.]+) % +([\d.]+) %$", out.getvalue(), re.MULTILINE)
        guide = (ROOT / "docs" / "constellation.md").read_text(encoding="utf-8")
        self.assertEqual(printed, re.findall(r"^\| (\d+) s \| ([\d.]+)% \| ([\d.]+)% \|$", guide, re.MULTILINE))

    def test_a_version_keeps_its_table_when_the_next_one_is_due(self) -> None:
        # Version 25,587 was made 286 µs before the table of 15 s is due and is still there then. The next
        # version is the first that uses it, as on the page.
        stream = self.net.events()
        events = [event for _ in range(61) for event in next(stream)]
        others = [c for c in self.net.cities if c.name != "Tokyo"]
        now = model.launch(self.net)
        graph, routes = now.branch(), cg.sssp(now, "Tokyo", policy="dynamic")
        table = model.OldTable(15)
        table.look(now, routes, others)
        for event in events[:25_587]:
            now = model.apply(graph, event)
        table.look(now, routes.at(now), others)
        self.assertEqual((now.depth, now.timestamp, table.cuts), (25_587, 14_999_714, [0, 32]))
        now = model.apply(graph, events[25_587])
        assert now.timestamp is not None and now.timestamp > 15_000_000
        table.look(now, routes.at(now), others)
        self.assertEqual((now.depth, table.cuts), (25_588, [0, 32, 0]))

    def test_it_does_not_matter_when_somebody_looks(self) -> None:
        expected = self.fixture()["old_table"]
        source, nodes = expected["source"], [*self.net.satellites, *(c.name for c in self.net.cities)]
        cities = [c for c in self.net.cities if c.name != source]
        now = model.launch(self.net)
        versions, graph, stream = [now], now.branch(), self.net.events()
        for _ in expected["cut"][1:]:
            for event in next(stream):
                now = model.apply(graph, event)
            versions.append(now)
        every = range(len(versions))
        looks = {
            "when a table is due": every[::60],
            "at any other time": every[3::7],
            "once": every[-1:],
            "now and then, and back in time": random.Random(645).sample(every, 25),
        }
        for name, chosen in looks.items():
            table = model.OldTable(expected["period"])
            for i in chosen:
                table.look(versions[i], cg.sssp(versions[i], source), cities)
                text = "".join(f"{node} {table.next.get(node, '-')}\n" for node in nodes)
                # The last version before a table is due still has the one before.
                due = expected["tables"][max(0, i - 1) // 60]
                self.assertEqual(hashlib.sha256(text.encode()).hexdigest(), due, f"{name}: {i / 4} s")
            self.assertEqual(table.cuts, [expected["cut"][i] for i in chosen], name)

    def test_cities_see_the_satellites_above_25_degrees(self) -> None:
        positions = self.net.positions(1234.5)
        for city, place in list(zip(self.net.cities, self.net.ground, strict=True))[::17]:
            seen = []
            for i, p in enumerate(positions):
                to = [a - b for a, b in zip(p, place, strict=True)]
                sine = sum(a * b for a, b in zip(to, place, strict=True)) / (math.hypot(*to) * math.hypot(*place))
                if math.degrees(math.asin(sine)) >= 25:
                    seen.append(i)
            self.assertEqual(self.net.near(place, positions), seen, city.name)
            self.assertGreaterEqual(len(seen), 5)

    def test_events_lead_from_step_to_step_and_every_table_is_exact(self) -> None:
        first = self.net.links(400)
        graph = cg.Graph(directed=False)
        graph.add_nodes([*self.net.satellites, *(c.name for c in self.net.cities)])
        graph.add_edges(first)
        now = graph.commit("start", timestamp=400 * model.STEP)
        routes = cg.sssp(now, "Reykjavík", policy="dynamic")
        stream = self.net.events(400)
        times = [now.timestamp or 0]
        for step in range(401, 413):
            for event in next(stream):
                now = model.apply(graph, event)
                routes = routes.at(now)
                self.assertEqual(routes.mode, "incremental")
                times.append(event.time)
            links = self.net.links(step)
            self.assertEqual(now.edges(), sorted((min(a, b), max(a, b), w) for a, b, w in links))
            self.assertEqual(routes.distances(), dict(sorted(dijkstra(links, "Reykjavík").items())))
        self.assertEqual(times, sorted(times))
        self.assertEqual(now.depth, len(times) - 1)

    def test_an_old_table_is_followed_through_the_network_of_the_moment(self) -> None:
        # Two ways from A to B, over s and over t, and C behind B. The way in use, over s, gets longer,
        # then the other one becomes the shorter one, then the first one breaks.
        cities = [model.City("A", 0, 0), model.City("B", 0, 10), model.City("C", 0, 20)]
        graph = cg.from_edges(
            [("A", "s", 5), ("s", "B", 5), ("A", "t", 7), ("t", "B", 7), ("B", "C", 1)], directed=False
        )
        table = model.OldTable(60)
        table.look(graph, cg.sssp(graph, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer, table.asked), (0, 0, 2))
        work = graph.branch()
        work.set_weight("A", "s", 8)
        slower = work.commit(timestamp=1_000_000)
        work.set_weight("t", "B", 1)
        shorter = work.commit(timestamp=2_000_000)
        work.remove_edge("s", "B")
        gone = work.commit(timestamp=3_000_000)
        table.look(slower, cg.sssp(slower, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer), (0, 0))
        table.look(shorter, cg.sssp(shorter, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer), (0, 2))
        table.look(gone, cg.sssp(gone, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer), (2, 2))
        # The next table is due after 60 seconds. The version of then keeps the old one, the next has the new.
        table.look(gone, cg.sssp(gone, "A"), cities[1:])
        self.assertEqual((table.cuts, table.longer, table.asked), ([0, 0, 0, 2, 2], 2, 10))
        work.set_weight("A", "t", 6)
        nearer = work.commit(timestamp=60_000_001)
        table.look(nearer, cg.sssp(nearer, "A"), cities[1:])
        self.assertEqual((table.cuts[-1], table.longer), (0, 2))
        # A version that is made in the very microsecond in which a table is due has that one.
        work.set_weight("A", "t", 9)
        work.add_nodes(["u"])
        work.add_edges([("A", "u", 1), ("u", "B", 1)])
        prompt = work.commit(timestamp=120_000_000)
        table.look(prompt, cg.sssp(prompt, "A"), cities[1:])
        self.assertEqual((table.cuts[-1], table.longer), (0, 2))

    def test_a_table_that_was_due_between_two_looks_is_in_use(self) -> None:
        # The way over s breaks 0.1 s before the table of 1 s is due. The first change after that comes 0.1 s
        # before the next one is, and uses the table of 1 s, whether or not somebody looks before 2 s.
        city = [model.City("B", 0, 0)]
        first = cg.from_edges([("A", "s", 5), ("s", "B", 5), ("A", "t", 7), ("t", "B", 7)], directed=False)
        work = first.branch()
        work.remove_edge("s", "B")
        broken = work.commit(timestamp=900_000)
        work.set_weight("A", "t", 6)
        nearer = work.commit(timestamp=1_900_000)
        for between in (0, 1):
            table = model.OldTable(1)
            for now in [first] * 4 + [broken] * 4 + [nearer] * between + [nearer]:
                table.look(now, cg.sssp(now, "A"), city)
            self.assertEqual((table.next["B"], table.cuts), ("t", [0] * 4 + [1] * 4 + [0] * (between + 1)))

    def test_an_old_table_is_that_of_the_version_in_streams_with_long_pauses(self) -> None:
        """Random changes: some share a microsecond, some come when a table is due, and between some of them
        several tables are due. What a look finds is worked out apart, from the links alone."""
        rng = random.Random(645)
        nodes = [*"ABCDEstuv"]
        pairs = list(itertools.combinations(nodes, 2))
        cities = [model.City(name, 0, 0) for name in "BCDE"]

        def fresh(links: Links) -> cg.Paths:
            graph = cg.Graph(directed=False)
            graph.add_nodes(nodes)
            graph.add_edges([(a, b, latency) for (a, b), latency in links.items()])
            return cg.sssp(graph.commit(timestamp=0), "A")

        def look(table: model.OldTable, history: list[State], state: State) -> None:
            time, links, now = state
            due = time // 1_000_000 * 1_000_000
            tree = fresh(next(then for made, then, _ in reversed(history) if made <= due)).tree()
            cut = 0
            for city in cities:
                node = city.name
                while node in tree and (min(node, tree[node]), max(node, tree[node])) in links:
                    node = tree[node]
                cut += node != "A"
            table.look(now, cg.sssp(now, "A"), cities)
            self.assertEqual((table.next, table.cuts[-1]), (tree, cut), f"at {time}")

        waited = 0
        for run in range(40):
            links = {pair: rng.randrange(1, 60) for pair in pairs if rng.random() < 0.4}
            time, now, table = 0, fresh(links).snapshot, model.OldTable(1)
            graph, history = now.branch(), [(0, dict(links), now)]
            for _ in range(25):
                pause = rng.choice([250_000, 500_000, 1_000_000, 1_750_000, 4_100_000])
                waited += (time + pause) // 1_000_000 - time // 1_000_000 > 1
                time += pause
                for more in reversed(range(rng.randrange(1, 4))):
                    pair, latency = rng.choice(pairs), rng.randrange(1, 60)
                    if pair in links and rng.random() < 0.6:
                        del links[pair]
                        graph.remove_edge(*pair)
                    else:
                        (graph.set_weight if pair in links else graph.add_edge)(*pair, latency)
                        links[pair] = latency
                    now = graph.commit(timestamp=time)
                    if more and rng.random() < 0.3:  # between two changes of a moment: it must not matter later
                        table.look(now, cg.sssp(now, "A"), cities)
                history.append((time, dict(links), now))
                if rng.random() < 0.5:
                    look(table, history, history[-1])
                    if run % 2 and rng.random() < 0.3:
                        now = now.without_history()
                        graph = now.branch()
            # Back in time, where the history was not cut.
            for state in rng.choices(history, k=20) if run % 2 == 0 else []:
                look(table, history, state)
        self.assertGreater(waited, 100)

    def test_a_table_is_not_guessed_when_the_history_was_cut(self) -> None:
        city = [model.City("B", 0, 0)]
        graph = cg.from_edges([("A", "B", 5)], directed=False).branch()
        graph.set_weight("A", "B", 6)
        now = graph.commit(timestamp=1_500_000)
        table = model.OldTable(1)
        with self.assertRaisesRegex(ValueError, "history of this version starts after 1000000 µs"):
            table.look(now.without_history(), cg.sssp(now, "A"), city)
        self.assertEqual((table.cuts, table.asked), ([], 0))
        # Whoever has looked before goes on.
        for version in (now, now.without_history()):
            table.look(version, cg.sssp(version, "A"), city)
        self.assertEqual((table.next, table.cuts), ({"B": "A"}, [0, 0]))

    def test_the_storms_start_from_the_middle_of_a_run_of_any_length(self) -> None:
        """However many histories a run goes through (one per step here, instead of one per 10 s), the
        version of its middle is the one that a replay of the events up to then gives."""
        now, versions = model.launch(self.net), {}
        graph, stream = now.branch(), self.net.events()
        for step in range(1, 15):
            for event in next(stream):
                now = model.apply(graph, event)
            versions[step] = now
        kept = model.version_at(versions[3].timestamp or 0, versions[9], versions[1])
        self.assertEqual(kept.content_digest(), versions[3].content_digest())
        for seconds, stretch in ((4, 1), (5, 1), (5, 2), (7, 3), (6, 40)):
            cities = [c for c in self.net.cities if c.name != "Tokyo"]
            expected = [
                f"  {share} % {lost:6} {extra:8.1f} ms"
                for share, lost, extra in model.storms(versions[2 * seconds], self.net.satellites, "Tokyo", cities)
            ]
            out = io.StringIO()
            with (
                self.subTest(seconds=seconds, stretch=stretch),
                mock.patch.object(model, "STRETCH", stretch * model.STEP),
                contextlib.redirect_stdout(out),
            ):
                self.assertEqual(model.main(["--seconds", str(seconds)]), 0)
            text = out.getvalue().splitlines()
            self.assertIn(f"at {seconds / 2:g} s, ", text[-6])
            self.assertEqual(text[-5:], expected)

    def test_a_storm_counts_the_cities_that_were_cut_off_before(self) -> None:
        first = model.launch(self.net)
        work = first.branch()
        for satellite, _ in first.neighbors("Suva"):
            work.remove_edge("Suva", satellite)
        past = work.commit("Suva is cut off")
        cities = [c for c in self.net.cities if c.name != "Tokyo"]
        before = dijkstra(past.edges(), "Tokyo")
        self.assertNotIn("Suva", before)
        order = random.Random(1).sample(self.net.satellites, len(self.net.satellites))
        for share, lost, extra in model.storms(past, self.net.satellites, "Tokyo", cities):
            gone = set(order[: len(order) * share // 100])
            after = dijkstra([e for e in past.edges() if gone.isdisjoint(e[:2])], "Tokyo")
            longer = [after[c.name] - before[c.name] for c in cities if c.name in after]
            self.assertEqual(lost, len(cities) - len(longer), f"{share} %")
            self.assertAlmostEqual(extra, sum(longer) / len(longer) / 1000, msg=f"{share} %")

    def test_a_city_is_no_way_from_itself_and_half_the_globe_from_its_antipode(self) -> None:
        for city in self.net.cities:
            opposite = model.City("opposite", -city.latitude, city.longitude + 180)
            with self.subTest(city=city.name):
                # The arc cosine is flat there: one rounding error in the cosine is 0.1 m of way.
                self.assertAlmostEqual(model.over_ground(city, city), 0, delta=0.001)
                self.assertAlmostEqual(model.over_ground(city, opposite), model.EARTH_RADIUS * math.pi, delta=0.001)

    def test_the_command_line_reports_what_it_ran(self) -> None:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(model.main(["--seconds", "11", "--source", "Cairo"]), 0)
        text = out.getvalue()
        for part in ("4,528 nodes", " versions in 11 s of network time, 0 rebuilds", "from Cairo", "at 5.5 s, "):
            self.assertIn(part, text)
        lines = {line.split()[0]: line.split() for line in text.splitlines() if " % " in line}
        self.assertEqual(sorted(lines), ["1", "10", "30", "5", "50", "70", "90"])
        self.assertEqual(lines["10"][2], "0")
        self.assertGreater(int(lines["90"][2]), 50)
        for bad in (["--source", "Atlantis"], ["--seconds", "0"], ["--fingerprint", "0"], ["--fingerprint", "-2"]):
            with self.subTest(bad=bad), contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as e:
                model.main(bad)
            self.assertEqual(e.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
