"""Temporal paths and time windows in the installed package, against brute-force journeys."""

from __future__ import annotations

import itertools
import random
import unittest
from typing import Any

import chronograph as cg
from chronograph import algorithms as alg

Contact = tuple[str, str, float, float]


def contact_graph(seed: int, *, floats: bool) -> tuple[cg.Snapshot, list[Contact]]:
    rng = random.Random(seed)
    directed = seed % 2 == 0
    g = cg.Graph(directed=directed)
    ids = ["a", "b", "c", "d"]
    g.add_nodes(ids)
    contacts: list[Contact] = []
    step = 0.5 if floats else 1
    for _ in range(6):
        u, v = rng.choice(ids), rng.choice(ids)
        if g.has_edge(u, v):
            continue
        times = [rng.randrange(6) * step for _ in range(rng.randrange(1, 3))]
        lens = [rng.randrange(3) * step for _ in times]
        g.add_edge(u, v, 1, {"time": times, "duration": lens})
        for t, length in zip(times, lens, strict=True):
            contacts.append((u, v, t, length))
            if not directed and u != v:
                contacts.append((v, u, t, length))
    return g.commit("contacts"), contacts


def journeys(contacts: list[Contact], x: str, start: float, end: float) -> list[list[int]]:
    out: list[list[int]] = []

    def extend(at: str, ready: float, path: list[int]) -> None:
        out.append(list(path))
        for i, (u, v, t, length) in enumerate(contacts):
            if u == at and t >= ready and t + length <= end and i not in path:
                path.append(i)
                extend(v, t + length, path)
                path.pop()

    extend(x, start, [])
    return out


class TemporalPaths(unittest.TestCase):
    def test_empty_times_still_validate_scalar_duration(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a"])
        g.add_edge("a", "a", 1, {"time": [], "duration": 0})
        s = g.commit()
        self.assertEqual(alg.earliest_arrival_times(s, "a", 0), {"a": 0})
        self.assertEqual(alg.time_window(s, 0, 1).edges(), [])
        for duration in (-1, "bad"):
            g.set_edge_attr("a", "a", "duration", duration)
            s = g.commit()
            with self.assertRaises(cg.InvalidValueError):
                alg.earliest_arrival_times(s, "a", 0)
            with self.assertRaises(cg.InvalidValueError):
                alg.time_window(s, 0, 1)

    def test_against_brute_force(self) -> None:
        for seed in range(120):
            floats = seed % 3 == 0
            snap, contacts = contact_graph(seed, floats=floats)
            start = 1.5 if floats else 1
            with self.subTest(seed=seed):
                for x in ["a", "b", "c", "d"]:
                    arrival: dict[str, float] = {x: start}
                    fastest: dict[str, float] = {x: 0}
                    hops: dict[str, int] = {x: 0}
                    for j in journeys(contacts, x, start, float("inf")):
                        if j:
                            u, v, t, length = contacts[j[-1]]
                            arrival[v] = min(arrival.get(v, t + length), t + length)
                            hops[v] = min(hops.get(v, len(j)), len(j))
                    for j in journeys(contacts, x, float("-inf"), float("inf")):
                        if j and contacts[j[-1]][1] != x:
                            v = contacts[j[-1]][1]
                            d = contacts[j[-1]][2] + contacts[j[-1]][3] - contacts[j[0]][2]
                            fastest[v] = min(fastest.get(v, d), d)
                    got = alg.earliest_arrival_times(snap, x, start)
                    self.assertEqual(got, arrival)
                    if contacts:
                        self.assertTrue(all(isinstance(t, float if floats else int) for t in got.values()))
                    self.assertEqual(alg.fastest_temporal_durations(snap, x), fastest)
                    self.assertEqual(alg.shortest_temporal_distances(snap, x, start=start, hops=True), hops)
                    for y, when in arrival.items():
                        path = alg.earliest_arrival_path(snap, x, y, start)
                        assert path is not None
                        self.assertEqual(path[0][0] if path else x, x)
                        self.assertEqual(path[-1][1] if path else x, y)
                        if path:
                            u, v, t = path[-1]
                            length = min(c[3] for c in contacts if (c[0], c[1], c[2]) == (u, v, t))
                            self.assertEqual(t + length, when)

    def test_legs_name_the_contact_of_each_step(self) -> None:
        nodes = ["a", "b", "c", "d"]
        chose_later = 0
        for seed in range(120):
            rng = random.Random(seed)
            directed, multigraph, floats = seed % 2 == 0, seed % 4 < 2, seed % 3 == 0
            step = 0.5 if floats else 1
            g = cg.Graph(directed=directed, multigraph=multigraph)
            g.add_nodes(nodes)
            rows: dict[tuple[str, str, str | None], list[tuple[float, float]]] = {}
            for _ in range(7):
                u, v = rng.choice(nodes), rng.choice(nodes)
                if not directed:
                    u, v = min(u, v), max(u, v)
                if not multigraph and (u, v, None) in rows:
                    continue
                # Few times and long durations, so that contacts often leave at one time.
                times = [rng.randrange(4) * step for _ in range(rng.randrange(1, 4))]
                lens = [rng.randrange(4) * step for _ in times]
                shape = rng.randrange(4)
                attrs: dict[str, cg.AttrInput] = {"time": times, "duration": lens}
                if shape == 0:
                    lens = [0 * step] * len(times)
                    del attrs["duration"]
                elif shape == 1:
                    lens = [lens[0]] * len(times)
                    attrs["duration"] = lens[0]
                elif shape == 2:
                    times, lens = times[:1], lens[:1]
                    attrs = {"time": times[0], "duration": lens[0]}
                key = g.add_parallel_edge(u, v, 1, attrs) if multigraph else None
                if not multigraph:
                    g.add_edge(u, v, 1, attrs)
                rows[(u, v, key)] = list(zip(times, lens, strict=True))
            s = g.commit("contacts")
            contacts: list[Contact] = []
            for (u, v, _), pairs in rows.items():
                for t, length in pairs:
                    contacts.append((u, v, t, length))
                    if not directed and u != v:
                        contacts.append((v, u, t, length))
            for x, y in itertools.product(nodes, nodes):
                with self.subTest(seed=seed, x=x, y=y):
                    ends = [
                        contacts[j[-1]][2] + contacts[j[-1]][3]
                        for j in journeys(contacts, x, step, 5 * step)
                        if j and contacts[j[-1]][1] == y
                    ]
                    legs = alg.earliest_arrival_legs(s, x, y, step, end=5 * step)
                    short = alg.earliest_arrival_path(s, x, y, step, end=5 * step)
                    if x == y:
                        self.assertEqual((legs, short), ([], []))
                        continue
                    if legs is None or short is None:
                        self.assertEqual((legs, short, ends), (None, None, []))
                        continue
                    self.assertEqual([(u, v, t) for u, v, _, _, t, _ in legs], short)
                    self.assertEqual(legs[-1][5], min(ends))
                    at, ready = x, float(step)
                    for u, v, key, position, departure, arrival in legs:
                        self.assertEqual(u, at)
                        self.assertGreaterEqual(departure, ready)
                        ends_of = (u, v) if directed else (min(u, v), max(u, v))
                        t, length = rows[(*ends_of, key)][position]
                        self.assertEqual((departure, arrival), (t, t + length))
                        same = [
                            (k or "", i)
                            for (a, b, k), pairs in rows.items()
                            if (a, b) == ends_of
                            for i, pair in enumerate(pairs)
                            if pair == (t, length)
                        ]
                        self.assertEqual((key or "", position), min(same))
                        chose_later += position > 0
                        at, ready = v, arrival
                    self.assertEqual(at, y)
        self.assertGreater(chose_later, 50)

    def test_window_and_errors(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c"])
        g.add_edge("a", "b", 1, {"time": [1, 5, 9], "duration": [0, 1, 2], "line": "x"})
        g.add_edge("b", "c", 1, {"time": 4})
        g.add_edge("a", "c", 7)
        s = g.commit("contacts")
        w = alg.time_window(s, 2, 9)
        self.assertEqual(
            w.edges(data=True), [("a", "b", 1, {"duration": [1], "line": "x", "time": [5]}), ("b", "c", 1, {"time": 4})]
        )
        self.assertNotEqual(w.version_id.split(":")[0], s.version_id.split(":")[0])
        self.assertEqual(alg.latest_departure_times(s, "c", 6), {"a": 1, "b": 4, "c": 6})
        self.assertEqual(alg.earliest_arrival_times(s, "a", 0.5), {"a": 0.5, "b": 1.0, "c": 4.0})
        self.assertIsNone(alg.earliest_arrival_path(s, "c", "a", 5))
        self.assertEqual(alg.earliest_arrival_path(s, "a", "a", 0), [])
        self.assertIsNone(alg.earliest_arrival_legs(s, "c", "a", 5))
        with self.assertRaises(cg.NodeNotFoundError):
            alg.earliest_arrival_legs(s, "a", "zz", 0)
        with self.assertRaises(TypeError):
            alg.earliest_arrival_legs(s, "a", "b", "now")  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            alg.earliest_arrival_times(s, "a", "now")  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            alg.earliest_arrival_times(s, "a", True)
        with self.assertRaises(cg.LimitExceededError):
            alg.earliest_arrival_times(s, "a", 2**63)
        with self.assertRaises(cg.InvalidValueError):
            alg.time_window(s, float("nan"), 1)
        bad = s.branch()
        bad.set_edge_attr("a", "b", "duration", [1])
        with self.assertRaises(cg.InvalidValueError):
            alg.fastest_temporal_durations(bad.commit("mismatch"), "a")
        with self.assertRaises(cg.NodeNotFoundError):
            alg.shortest_temporal_distances(s, "zz")

    def test_adjacent_windows_split_the_contacts_without_loss(self) -> None:
        # Python compares ints and floats by value: 2**53 and 2.0**53 are one instant, and
        # 2**53 + 1, which no float holds, is another. Rounding the bounds to floats once put
        # one of two contacts at the same time into each of two adjacent windows.
        big = 2**53
        moments: list[float] = [big - 1, big, float(big), big + 1, big + 2, float(big + 2), -big - 1, 0.5, 2**63 - 1]
        rng = random.Random(282)
        for multigraph in (False, True):
            g = cg.Graph(directed=False, multigraph=multigraph)
            g.add_nodes("abcde")
            for u, v in ("ab", "bc", "cd", "de", "ae", "ab" if multigraph else "ac"):
                times = [rng.choice(moments) for _ in range(rng.randint(1, 4))]
                lengths = [rng.randrange(9) for _ in times]
                attrs: dict[str, cg.AttrInput] = {"time": times, "duration": lengths, "line": u + v}
                if multigraph:
                    g.add_parallel_edge(u, v, 3, attrs)
                else:
                    g.add_edge(u, v, 3, attrs)
            s = g.commit("contacts")

            def contacts(x: cg.Snapshot) -> list[tuple[str, str, float, str, int]]:
                rows: list[Any] = [*x.parallel_edges(data=True)] if x.multigraph else [*x.edges(data=True)]
                return sorted(
                    (row[0], row[1], t, type(t).__name__, d)
                    for row in rows
                    for t, d in zip(row[-1]["time"], row[-1]["duration"], strict=True)
                )

            for low in moments:
                for high in moments:
                    want = [c for c in contacts(s) if low <= c[2] < high]
                    self.assertEqual(contacts(alg.time_window(s, low, high)), want, (low, high))

    def test_a_window_keeps_nodes_weights_and_attributes(self) -> None:
        g = cg.Graph(directed=True)
        g.add_node("hub", {"kind": "center"})
        g.add_nodes([f"leaf{i:04}" for i in range(2000)])
        for i in range(2000):
            g.add_edge("hub", f"leaf{i:04}", i, {"time": i % 10, "n": i})
        w = alg.time_window(g.commit("star"), 3, 5)
        want = [("hub", f"leaf{i:04}", i, {"n": i, "time": i % 10}) for i in range(2000) if i % 10 in (3, 4)]
        self.assertEqual(w.edges(data=True), want)
        self.assertEqual((w.node_count, w.node_attrs("hub")), (2001, {"kind": "center"}))


if __name__ == "__main__":
    unittest.main()
