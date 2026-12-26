"""Tests of the Constellation example (``examples/constellation.py``) against the installed package:
the geometry against its definitions, the event stream against the closed form of the network, the
routes against a Dijkstra written here, and both against what the page computes in JavaScript
(``tests/site/constellation.mjs`` checks the same fixture)."""

from __future__ import annotations

import contextlib
import heapq
import io
import json
import math
import sys
import unittest
from pathlib import Path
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

    def test_the_page_computes_the_same_network(self) -> None:
        fixture = json.loads((ROOT / "tests" / "site" / "constellation_parity.json").read_text(encoding="utf-8"))
        self.assertEqual(model.fingerprint(self.net, fixture["steps"]), fixture)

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
        slower = work.commit()
        work.set_weight("t", "B", 1)
        shorter = work.commit()
        work.remove_edge("s", "B")
        gone = work.commit()
        table.look(1, slower, cg.sssp(slower, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer), (0, 0))
        table.look(2, shorter, cg.sssp(shorter, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer), (0, 2))
        table.look(3, gone, cg.sssp(gone, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer), (2, 2))
        table.look(60, gone, cg.sssp(gone, "A"), cities[1:])
        self.assertEqual((table.cut, table.longer, table.asked), (2, 2, 10))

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
