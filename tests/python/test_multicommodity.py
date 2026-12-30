"""Exact multicommodity flows: one commodity against the maximum-flow functions, random
instances against the arc formulation solved by SciPy's HiGHS when it is installed (and always
by the exact LP), and every certificate re-checked here with an own Bellman-Ford on Fractions.
"""

from __future__ import annotations

import importlib.util
import os
import pickle
import random
import unittest
from collections.abc import Iterator
from fractions import Fraction
from typing import Any, Literal, cast

import chronograph as cg
from chronograph import algorithms as alg

HAVE_SCIPY = importlib.util.find_spec("scipy") is not None
REQUIRE_SCIPY = os.environ.get("CHRONOGRAPH_REQUIRE_SCIPY") == "1"

Commodity = tuple[str, str, int | None]


def random_graph(rng: random.Random, directed: bool, n: int, m: int, cap: int) -> cg.Snapshot:
    g = cg.Graph(directed=directed)
    names = [f"n{i}" for i in range(n)]
    g.add_nodes(names)
    for _ in range(m):
        u, v = rng.choice(names), rng.choice(names)
        if not g.has_edge(u, v):
            g.add_edge(u, v, rng.randint(0, cap))
            if rng.random() < 0.8:
                g.set_edge_attr(u, v, "cost", rng.choice([rng.randint(0, 4), rng.randint(0, 8) / 4]))
    return g.commit("random")


def random_commodities(rng: random.Random, n: int, k: int, demands: bool) -> list[Commodity]:
    out: list[Commodity] = []
    for _ in range(k):
        s, t = rng.sample(range(n), 2)
        out.append((f"n{s}", f"n{t}", rng.randint(0, 7) if demands or rng.random() < 0.6 else None))
    return out


def arcs(s: cg.Snapshot) -> tuple[list[tuple[str, str, int]], list[int], list[Fraction]]:
    """Arcs (tail, head, edge) of the edges with positive capacity, capacities and unit costs."""
    out: list[tuple[str, str, int]] = []
    caps: list[int] = []
    costs: list[Fraction] = []
    for u, v, w in s.edges():
        if u == v or w == 0:
            continue
        e = len(caps)
        caps.append(w)
        costs.append(Fraction(s.edge_attrs(u, v).get("cost", 0)))  # type: ignore[arg-type]
        out.append((u, v, e))
        if not s.directed:
            out.append((v, u, e))
    return out, caps, costs


def check_certificate(s: cg.Snapshot, commodities: list[Commodity], res: alg.MulticommodityFlowResult) -> None:
    arc_list, caps, costs = arcs(s)
    length = [Fraction(0)] * len(caps)
    for (u, v), value in res.lengths.items():
        assert value > 0
        e = next(e for a, b, e in arc_list if (a, b) == (u, v))
        length[e] = value
    with_costs = res.objective == "min_cost" and res.status == "optimal"
    weighted = Fraction(0)
    for (src, dst, demand), z in zip(commodities, res.potentials, strict=True):
        dist: dict[str, Fraction] = {src: Fraction(0)}
        for _ in range(s.node_count):
            for a, b, e in arc_list:
                if a in dist:
                    w = dist[a] + length[e] + (costs[e] if with_costs else 0)
                    if b not in dist or w < dist[b]:
                        dist[b] = w
        if dst in dist:
            if res.objective == "max_total":
                assert dist[dst] + z >= 1
            else:
                assert dist[dst] >= z
        if demand is not None:
            weighted += demand * z
    volume = sum((c * x for c, x in zip(caps, length, strict=True)), Fraction(0))
    bound = {"max_total": volume + weighted, "max_concurrent": volume, "min_cost": weighted - volume}[res.objective]
    assert bound == res.bound
    if res.objective == "max_concurrent":
        assert weighted >= 1
    if res.status == "optimal":
        assert res.value == bound
    else:
        assert bound > 0


def check_flows(s: cg.Snapshot, commodities: list[Commodity], res: alg.MulticommodityFlowResult) -> None:
    load: dict[tuple[str, str], Fraction] = {}
    for (src, dst, _), flows, routed in zip(commodities, res.flows, res.routed, strict=True):
        balance: dict[str, Fraction] = {}
        for (u, v), f in flows.items():
            assert f > 0 and s.has_edge(u, v)
            key = (u, v) if s.directed or u <= v else (v, u)
            load[key] = load.get(key, Fraction(0)) + f
            balance[u] = balance.get(u, Fraction(0)) + f
            balance[v] = balance.get(v, Fraction(0)) - f
        for node, b in balance.items():
            assert b == (routed if node == src else -routed if node == dst else 0)
    for (u, v), f in load.items():
        assert f <= s.weight(u, v)


def arc_program(s: cg.Snapshot, commodities: list[Commodity], objective: str) -> Fraction | None:
    """The arc formulation as an exact LP (a different formulation from the solver's paths)."""
    arc_list, caps, costs = arcs(s)
    nodes = s.nodes()
    c: list[Fraction] = []
    bounds: list[tuple[Fraction | None, Fraction | None]] = []
    rows: list[tuple[dict[int, Fraction], Literal["<=", "==", ">="], Fraction]] = []
    load: list[dict[int, Fraction]] = [{} for _ in caps]

    def var(cost: Fraction, upper: Fraction | None = None) -> int:
        c.append(cost)
        bounds.append((Fraction(0), upper))
        return len(c) - 1

    lam = var(Fraction(1)) if objective == "max_concurrent" else None
    for src, dst, demand in commodities:
        flow = [var(costs[e] if objective == "min_cost" else Fraction(0)) for _, _, e in arc_list]
        upper = Fraction(demand) if objective == "max_total" and demand is not None else None
        total = var(Fraction(1) if objective == "max_total" else Fraction(0), upper)
        for x, (_, _, e) in zip(flow, arc_list, strict=True):
            load[e][x] = Fraction(1)
        for node in nodes:
            row: dict[int, Fraction] = {}
            for x, (a, b, _) in zip(flow, arc_list, strict=True):
                if a == node:
                    row[x] = row.get(x, Fraction(0)) + 1
                if b == node:
                    row[x] = row.get(x, Fraction(0)) - 1
            if node == src:
                row[total] = Fraction(-1)
            elif node == dst:
                row[total] = Fraction(1)
            rows.append(({k: v for k, v in row.items() if v}, "==", Fraction(0)))
        d = Fraction(demand or 0)
        if objective == "max_concurrent":
            assert lam is not None
            rows.append(({total: Fraction(1), lam: -d}, ">=", Fraction(0)))
        elif objective == "min_cost":
            rows.append(({total: Fraction(1)}, "==", d))
    rows.extend((row, "<=", Fraction(cap)) for row, cap in zip(load, caps, strict=True))
    res = alg.linear_program(c, rows, bounds=bounds, maximize=objective != "min_cost")
    return res.objective if res.status == "optimal" else None


class MulticommodityFlows(unittest.TestCase):
    def test_one_commodity_equals_maximum_flow(self) -> None:
        rng = random.Random(4)
        for case in range(80):
            directed = case % 2 == 0
            n = rng.randint(2, 9)
            s = random_graph(rng, directed, n, rng.randint(0, 3 * n), 9)
            a, b = rng.sample(range(n), 2)
            res = alg.multicommodity_flow(s, [(f"n{a}", f"n{b}")])
            self.assertEqual(res.value, alg.maximum_flow_value(s, f"n{a}", f"n{b}"))
            self.assertEqual(res.value, cg.max_flow(s, f"n{a}", f"n{b}").value)
            check_certificate(s, [(f"n{a}", f"n{b}", None)], res)
            check_flows(s, [(f"n{a}", f"n{b}", None)], res)

    def test_random_instances_match_the_arc_formulation(self) -> None:
        rng = random.Random(5)
        for case in range(90):
            objective = ("max_total", "max_concurrent", "min_cost")[case % 3]
            n = rng.randint(3, 6)
            s = random_graph(rng, case % 2 == 0, n, rng.randint(n, 3 * n), 6)
            commodities = random_commodities(rng, n, rng.randint(1, 3), objective != "max_total")
            if objective == "max_concurrent" and not any(d for _, _, d in commodities):
                continue
            res = alg.multicommodity_flow(s, commodities, objective=objective)  # type: ignore[arg-type]
            expected = arc_program(s, commodities, objective)
            if expected is None:
                self.assertEqual(res.status, "infeasible")
            else:
                self.assertEqual((res.status, res.value), ("optimal", expected))
                check_flows(s, commodities, res)
            check_certificate(s, commodities, res)

    def test_a_generator_may_reuse_what_it_yields(self) -> None:
        """Every commodity is read before the next one is asked for."""

        def refilled(commodities: list[Commodity]) -> Iterator[Any]:
            item: list[Any] = []
            for commodity in commodities:
                item[:] = commodity
                yield item
            item.clear()

        rng = random.Random(7)
        for case in range(30):
            objective: Literal["max_total", "min_cost"] = "max_total" if case % 2 else "min_cost"
            n = rng.randint(3, 6)
            s = random_graph(rng, True, n, rng.randint(n, 3 * n), 6)
            commodities = random_commodities(rng, n, 3, True)
            expected = alg.multicommodity_flow(s, commodities, objective=objective)
            got = alg.multicommodity_flow(s, refilled(commodities), objective=objective)
            for name in ("status", "value", "routed", "flows", "lengths", "potentials", "bound"):
                self.assertEqual(getattr(got, name), getattr(expected, name), name)

    def test_random_instances_match_highs(self) -> None:
        if not HAVE_SCIPY:
            if REQUIRE_SCIPY:
                self.fail("scipy is required (CHRONOGRAPH_REQUIRE_SCIPY=1) but not installed")
            self.skipTest("scipy is not installed")
        from scipy.optimize import linprog

        rng = random.Random(6)
        compared = 0
        for case in range(60):
            objective = ("max_total", "max_concurrent", "min_cost")[case % 3]
            n = rng.randint(4, 9)
            s = random_graph(rng, case % 2 == 1, n, rng.randint(n, 3 * n), 9)
            commodities = random_commodities(rng, n, rng.randint(2, 4), objective != "max_total")
            if objective == "max_concurrent" and not any(d for _, _, d in commodities):
                continue
            res = alg.multicommodity_flow(s, commodities, objective=objective)  # type: ignore[arg-type]
            check_certificate(s, commodities, res)
            # The arc formulation for HiGHS, in floats.
            arc_list, caps, costs = arcs(s)
            nodes = s.nodes()
            k, na = len(commodities), len(arc_list)
            nv = k * (na + 1) + 1  # per commodity: arc flows and its total; then lambda
            c = [0.0] * nv
            a_eq: list[list[float]] = []
            b_eq: list[float] = []
            a_ub: list[list[float]] = []
            b_ub: list[float] = []
            bounds: list[tuple[float, float | None]] = [(0.0, None)] * nv
            for i, (src, dst, demand) in enumerate(commodities):
                base, total = i * (na + 1), i * (na + 1) + na
                for node in nodes:
                    row = [0.0] * nv
                    for j, (a, b, _) in enumerate(arc_list):
                        row[base + j] += (a == node) - (b == node)
                    row[total] = -1.0 if node == src else 1.0 if node == dst else 0.0
                    a_eq.append(row)
                    b_eq.append(0.0)
                if objective == "max_total":
                    c[total] = -1.0
                    if demand is not None:
                        bounds[total] = (0.0, float(demand))
                elif objective == "max_concurrent":
                    row = [0.0] * nv
                    row[nv - 1], row[total] = float(demand or 0), -1.0
                    a_ub.append(row)
                    b_ub.append(0.0)
                else:
                    bounds[total] = (float(demand or 0), float(demand or 0))
                    for j, (_, _, e) in enumerate(arc_list):
                        c[base + j] = float(costs[e])
            if objective == "max_concurrent":
                c[nv - 1] = -1.0
            for e, cap in enumerate(caps):
                row = [0.0] * nv
                for i in range(k):
                    for j, (_, _, f) in enumerate(arc_list):
                        if f == e:
                            row[i * (na + 1) + j] = 1.0
                a_ub.append(row)
                b_ub.append(float(cap))
            highs = linprog(
                c, A_ub=a_ub or None, b_ub=b_ub or None, A_eq=a_eq, b_eq=b_eq, bounds=bounds, method="highs"
            )
            if highs.status == 2:
                self.assertEqual(res.status, "infeasible")
            elif highs.status == 0:
                assert res.value is not None
                expected = highs.fun if objective == "min_cost" else -highs.fun
                self.assertAlmostEqual(float(res.value), expected, delta=1e-7 * (1 + abs(expected)))
            else:
                continue
            compared += 1
        self.assertGreater(compared, 50)

    def test_known_values_and_results(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c"])
        g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "c", 1)])
        s = g.commit("triangle")
        heavy: list[Commodity] = [("a", "b", 2), ("b", "c", 2), ("a", "c", 2)]
        res = alg.multicommodity_flow(s, heavy, objective="max_concurrent")
        self.assertEqual((res.objective, res.status, res.value), ("max_concurrent", "optimal", Fraction(1, 2)))
        self.assertEqual(res.bound, Fraction(1, 2))
        self.assertTrue(all(isinstance(v, Fraction) for v in [*res.routed, *res.potentials]))
        self.assertIn("max_concurrent", repr(res))
        self.assertEqual(
            set(res.stats),
            {
                *("rounds", "exact_rounds", "columns", "start_columns", "rows", "float_pivots", "exact_pivots"),
                *("refinements", "exact_solves"),
            },
        )
        self.assertEqual((res.stats["refinements"], res.stats["exact_solves"]), (0, 0))
        check_certificate(s, heavy, res)
        # Fractions and floats as demands; the min-cost result is exact.
        res = alg.multicommodity_flow(s, [("a", "c", Fraction(3, 2)), ("b", "c", 0.25)], objective="min_cost")
        self.assertEqual(res.value, Fraction(0))  # no edge has a cost attribute
        self.assertEqual(res.routed, [Fraction(3, 2), Fraction(1, 4)])

    def test_a_saved_result_is_checked_against_another_version(self) -> None:
        """Where it still holds, the arc formulation of the changed problem has the same optimum."""
        rng = random.Random(858)
        seen: dict[tuple[str, bool], int] = {}
        for case in range(120):
            objective = ("max_total", "max_concurrent", "min_cost")[case % 3]
            s = random_graph(rng, case % 2 == 0, 5, 12, 5)
            commodities = random_commodities(rng, 5, 2, objective != "max_total")
            if objective == "max_concurrent" and not any(d for *_, d in commodities):
                continue
            solved = alg.multicommodity_flow(s, commodities, objective=objective)  # type: ignore[arg-type]
            saved = pickle.loads(pickle.dumps(solved, case % (pickle.HIGHEST_PROTOCOL + 1)))
            self.assertIs(saved.verify(s, commodities), True)
            for _ in range(5):
                g = s.branch()
                u, v, w = rng.choice(s.edges())
                if rng.random() < 0.7:
                    g.set_weight(u, v, (w + rng.randint(1, 3)) % 6)
                else:
                    g.set_edge_attr(u, v, "cost", rng.randint(0, 4))
                later = g.commit("later")
                try:
                    proved = saved.verify(later, commodities)
                except cg.InvalidValueError as e:
                    proved = False
                    self.assertRegex(str(e), "multicommodity flow certificate rejected: ")
                if proved:
                    self.assertEqual(saved.value, arc_program(later, commodities, objective))
                key = (objective, proved)
                seen[key] = seen.get(key, 0) + 1
        self.assertEqual(len(seen), 6, seen)
        self.assertGreaterEqual(min(seen.values()), 20, seen)

    def test_last_weeks_plan_after_a_road_was_reopened(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c"])
        for u, v, room, toll in (("a", "b", 4, 1), ("b", "c", 4, 1), ("a", "c", 0, 1)):
            g.add_edge(u, v, room)
            g.set_edge_attr(u, v, "toll", toll)
        last_week = g.commit("last week")
        demands: list[Commodity] = [("a", "c", 3), ("c", "a", 1), ("b", "a", 0)]
        plan = alg.multicommodity_flow(last_week, demands, objective="min_cost", cost="toll")
        self.assertEqual(plan.value, 8)
        plan = pickle.loads(pickle.dumps(plan))
        self.assertTrue(plan.verify(last_week, demands))
        g.set_weight("a", "c", 2)
        with self.assertRaisesRegex(cg.InvalidValueError, "commodity 0: its potential violates the dual conditions"):
            plan.verify(g.commit("reopened"), demands)
        g.set_edge_attr("a", "c", "toll", 2)  # The attribute's name was saved, too.
        self.assertTrue(plan.verify(g.commit("with a toll"), demands))
        g.set_weight("a", "b", 3)
        with self.assertRaisesRegex(cg.InvalidValueError, r'edge \("a", "b"\) exceeds its capacity$'):
            plan.verify(g.commit("road works"), demands)
        g.remove_node("a")
        with self.assertRaises(cg.NodeNotFoundError):
            plan.verify(g.commit("gone"), demands)
        with self.assertRaisesRegex(cg.InvalidValueError, "the result does not match the problem"):
            plan.verify(last_week, demands[:1])
        with self.assertRaises(TypeError):
            plan.verify(last_week, "ab")

    def test_a_start_changes_the_way_and_not_the_answer(self) -> None:
        rng, used = random.Random(905), 0
        for case in range(60):
            directed = case % 2 == 0
            s = random_graph(rng, directed, 7, 14, 6)
            objective: Any = ("max_total", "max_concurrent", "min_cost")[case % 3]
            commodities = random_commodities(rng, 7, 3, True)
            earlier = alg.multicommodity_flow(s, commodities, objective=objective)
            self.assertEqual(earlier.stats["start_columns"], 0)
            branch = s.branch()
            u, v = rng.choice([(u, v) for u, v, _ in s.edges()])
            branch.remove_edge(u, v)
            closed = branch.commit("closed")
            asked = rng.sample(commodities, len(commodities))  # in another order
            for start in (earlier, pickle.loads(pickle.dumps(earlier))):
                with self.subTest(case=case, objective=objective):
                    plain = alg.multicommodity_flow(closed, asked, objective=objective)
                    res = alg.multicommodity_flow(closed, asked, objective=objective, start=start)
                    self.assertEqual((res.status, res.value, res.bound), (plain.status, plain.value, plain.bound))
                    self.assertTrue(res.verify(closed, asked))
                    check_certificate(closed, asked, res)
                    check_flows(closed, asked, res)
                    self.assertLessEqual(res.stats["start_columns"], res.stats["columns"])
                    used += res.stats["start_columns"] > 0
        self.assertGreater(used, 40)
        with self.assertRaises(TypeError):
            alg.multicommodity_flow(closed, asked, start=cast(Any, asked))

    def test_a_concurrent_flow_can_route_more_than_its_share(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c"])
        g.add_edge("a", "b", 3)
        res = alg.multicommodity_flow(g.commit(), [("a", "b", 1), ("a", "c", 1)], objective="max_concurrent")
        assert res.value is not None
        self.assertEqual((res.value, res.routed[1]), (0, 0))
        self.assertGreaterEqual(res.routed[0], res.value)

    def test_a_budget_of_pivots(self) -> None:
        rng = random.Random(5)
        s = random_graph(rng, True, 8, 40, 9)
        commodities = random_commodities(rng, 8, 4, False)
        free = alg.multicommodity_flow(s, commodities)
        used = free.stats["float_pivots"] + free.stats["exact_pivots"]
        self.assertGreater(free.stats["rounds"], 1)
        same = alg.multicommodity_flow(s, commodities, max_pivots=used)
        self.assertEqual((same.flows, same.stats), (free.flows, free.stats))
        with self.assertRaises(cg.ConvergenceError) as caught:
            alg.multicommodity_flow(s, commodities, max_pivots=used - 1)
        self.assertEqual(caught.exception.iterations, used - 1)
        with self.assertRaises(cg.LimitExceededError):
            alg.multicommodity_flow(s, commodities, max_pivots=-1)

    def test_demands_beyond_floats(self) -> None:
        s = cg.from_edges([("a", "b", 2), ("b", "c", 3), ("a", "c", 4)], directed=False)
        commodities: list[Commodity] = [("a", "c", 10**400), ("a", "b", 1)]
        for objective, value in (("max_total", 6), ("max_concurrent", Fraction(6, 10**400 + 1)), ("min_cost", None)):
            res = alg.multicommodity_flow(s, commodities, objective=objective)  # type: ignore[arg-type]
            self.assertEqual(res.value, value)
            check_certificate(s, commodities, res)
            if value is not None:
                check_flows(s, commodities, res)

    def test_a_repr_is_short_whatever_the_result(self) -> None:
        s = cg.from_edges([("A", "B", 1)])
        for demand, shown in ((4, "1/4"), (10**4400, "<a fraction of 1 by 14617 bits>")):
            res = alg.multicommodity_flow(s, [("A", "B", demand)], objective="max_concurrent")
            text = f"MulticommodityFlowResult(objective='max_concurrent', status='optimal', value={shown})"
            self.assertEqual(repr(res), text)
            self.assertTrue(res.value == Fraction(1, demand))

    def test_errors(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 3)
        s = g.commit("pair")
        with self.assertRaises(cg.NodeNotFoundError):
            alg.multicommodity_flow(s, [("a", "x")])
        with self.assertRaises(cg.InvalidValueError):
            alg.multicommodity_flow(s, [("a", "a")])
        with self.assertRaises(cg.InvalidValueError):
            alg.multicommodity_flow(s, [("a", "b", -1)])
        with self.assertRaises(cg.InvalidValueError):
            alg.multicommodity_flow(s, [("a", "b")], objective="max_concurrent")
        with self.assertRaises(cg.InvalidValueError):
            alg.multicommodity_flow(s, [("a", "b", 1)], objective="fastest")  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            alg.multicommodity_flow(s, "ab")  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            alg.multicommodity_flow(s, [("a",)])  # type: ignore[list-item]
        with self.assertRaises(TypeError):
            alg.multicommodity_flow(s, [("a", "b", "1")])  # type: ignore[list-item]
        with self.assertRaises(TypeError):
            alg.multicommodity_flow(g, [("a", "b")])  # type: ignore[arg-type]


if __name__ == "__main__":
    unittest.main()
