"""Tests of the Constellation example (``examples/constellation.py``) against the installed package:
the geometry against its definitions, the event stream against the closed form of the network, the
routes against a Dijkstra written here, and both against what the page computes in JavaScript
(``tests/site/constellation.mjs`` checks the same fixture, ``constellation_parity.json``: what
``--fingerprint 8`` prints, and the cities that a table of 15 s cuts off in a minute)."""

from __future__ import annotations

import contextlib
import heapq
import io
import json
import math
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
        self.assertEqual(model.fingerprint(self.net, fixture["steps"]), fixture)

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
        table.look(0, now, routes, others)
        for event in events[:25_587]:
            now = model.apply(graph, event)
        table.look(15, now, routes.at(now), others)
        self.assertEqual((now.depth, now.timestamp, table.cuts), (25_587, 14_999_714, [0, 32]))
        now = model.apply(graph, events[25_587])
        assert now.timestamp is not None and now.timestamp > 15_000_000
        table.look(now.timestamp / 1e6, now, routes.at(now), others)
        self.assertEqual((now.depth, table.cuts), (25_588, [0, 32, 0]))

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
        table.look(0, graph, cg.sssp(graph, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer, table.asked), (0, 0, 2))
        work = graph.branch()
        work.set_weight("A", "s", 8)
        slower = work.commit(timestamp=1_000_000)
        work.set_weight("t", "B", 1)
        shorter = work.commit(timestamp=2_000_000)
        work.remove_edge("s", "B")
        gone = work.commit(timestamp=3_000_000)
        table.look(1, slower, cg.sssp(slower, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer), (0, 0))
        table.look(2, shorter, cg.sssp(shorter, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer), (0, 2))
        table.look(3, gone, cg.sssp(gone, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer), (2, 2))
        # The next table is due after 60 seconds. The version of then keeps the old one, the next has the new.
        table.look(60, gone, cg.sssp(gone, "A"), cities[1:])
        self.assertEqual((table.cuts, table.longer, table.asked), ([0, 0, 0, 2, 2], 2, 10))
        work.set_weight("A", "t", 6)
        nearer = work.commit(timestamp=60_000_001)
        table.look(60.25, nearer, cg.sssp(nearer, "A"), cities[1:])
        self.assertEqual((table.cuts[-1], table.longer), (0, 2))
        # A version that is made in the very microsecond in which a table is due has that one.
        work.set_weight("A", "t", 9)
        work.add_nodes(["u"])
        work.add_edges([("A", "u", 1), ("u", "B", 1)])
        prompt = work.commit(timestamp=120_000_000)
        table.look(120, prompt, cg.sssp(prompt, "A"), cities[1:])
        self.assertEqual((table.cuts[-1], table.longer), (0, 2))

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
