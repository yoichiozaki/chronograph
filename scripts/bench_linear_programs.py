#!/usr/bin/env python3
"""Times exact linear programs and multicommodity flows, and compares the programs with HiGHS.

    python scripts/bench_linear_programs.py [--quick | --large] [--parts programs,flows,single,scenarios,agreement]
        [--agreement 5000] [--repeat 3] [--out build/linear-programs.json]

Needs the installed library, and SciPy for its solver HiGHS (``linprog(method="highs")``). It also runs
with an older version of the library, where a part that needs something newer is left out, so that two
versions can be compared on the same data. Every generator starts from a fixed seed.

- **Programs**: transportation problems (supplies of 20 to 60, of which the demands need 90%, unit costs
  1 to 40) and random programs (12 coefficients of -9 to 9 per row, right-hand sides of 1 to 50, upper
  bounds of 1 to 10).
- **Flows**: the three objectives on square grids with capacities of 5 to 30 and unit costs of 1 to 9,
  between random nodes with demands of 1 to 6; with ``--large`` up to 2,500 nodes and 300 commodities.
- **Single**: one commodity from corner to corner of such a grid, against ``maximum_flow_value``.
- **Scenarios**: one program and many variants of it that differ in one number or in all right-hand
  sides, each solved from scratch and from the basis of the original. Medians.
- **Agreement**: random programs of several kinds, whose status and optimum HiGHS has to confirm.

How far two optima differ is ``|exact - HiGHS| / max(1, |exact|)``: relative to a large optimum, absolute for a
small one. It is computed in rational numbers from the exact optimum and the very float that HiGHS gives. Only what is
written is rounded, and always up: the bounds in the output to two digits, ``difference`` in the JSON to the next float.
"""

from __future__ import annotations

import argparse
import decimal
import json
import math
import platform
import random
import statistics
import sys
import time
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass
from fractions import Fraction
from functools import partial
from pathlib import Path
from typing import Any

import chronograph as cg
from chronograph import algorithms as alg

Number = int | Fraction
Bound = tuple[Number | None, Number | None]
Row = tuple[dict[int, Number], str, Number]


@dataclass
class Program:
    """A linear program with rational numbers, which HiGHS gets rounded."""

    name: str
    costs: list[Number]
    rows: list[Row]
    bounds: list[Bound]
    maximize: bool = False

    def exact(self, **options: Any) -> alg.LinearProgramResult:
        rows: Any = self.rows
        return alg.linear_program(self.costs, rows, bounds=self.bounds, maximize=self.maximize, **options)

    def highs(self) -> Callable[[], Any]:
        """The solve by HiGHS, with its input ready."""
        from scipy.optimize import linprog
        from scipy.sparse import csr_array

        sign = -1 if self.maximize else 1
        parts: dict[bool, tuple[list[float], list[int], list[int], list[float]]] = {
            equal: ([], [], [0], []) for equal in (False, True)
        }
        for coefficients, relation, rhs in self.rows:
            data, index, start, right = parts[relation == "=="]
            flip = -1 if relation == ">=" else 1
            data.extend(flip * float(a) for a in coefficients.values())
            index.extend(coefficients)
            start.append(len(index))
            right.append(flip * float(rhs))

        def matrix(equal: bool) -> tuple[Any, Any]:
            data, index, start, right = parts[equal]
            if not right:
                return None, None
            return csr_array((data, index, start), shape=(len(right), len(self.costs))), right

        (a_ub, b_ub), (a_eq, b_eq) = matrix(False), matrix(True)
        costs = [sign * float(c) for c in self.costs]
        bounds = [tuple(None if b is None else float(b) for b in pair) for pair in self.bounds]
        return lambda: linprog(costs, A_ub=a_ub, b_ub=b_ub, A_eq=a_eq, b_eq=b_eq, bounds=bounds, method="highs")

    def compare(self, result: alg.LinearProgramResult, highs: Any) -> Fraction | None:
        """The difference of the optima divided by ``max(1, |optimum|)``, exactly, 0 without one; ``None`` if HiGHS
        has no answer or another one than the certificate of the result proves; :class:`AssertionError` if it proves
        nothing."""
        status = {0: "optimal", 2: "infeasible", 3: "unbounded"}.get(highs.status)
        if status == result.status:
            if result.objective is None:
                return Fraction(0)
            if math.isfinite(highs.fun):
                theirs = Fraction(highs.fun) * (-1 if self.maximize else 1)
                difference = abs(result.objective - theirs) / max(Fraction(1), abs(result.objective))
                if difference < 1e-6:
                    return difference
        assert self.proved_by(result), f"{self.name}: {result.status} without a proof, HiGHS says {status}"
        return None

    def proved_by(self, result: alg.LinearProgramResult) -> bool:
        """Checks the certificate in Python, from the definitions."""
        sign = -1 if self.maximize else 1

        def least(costs: Iterable[tuple[int, Number]]) -> Number | None:
            """The least value of a linear function within the bounds, if there is one."""
            total: Number = 0
            for j, c in costs:
                if c:
                    b = self.bounds[j][0 if c > 0 else 1]
                    if b is None:
                        return None
                    total += c * b
            return total

        def satisfied(x: Sequence[Number], moving: bool = False) -> bool:
            """Whether a point satisfies everything, or a direction leads away from no condition."""
            for value, (low, high) in zip(x, self.bounds, strict=True):
                if (low is not None and value < (0 if moving else low)) or (
                    high is not None and value > (0 if moving else high)
                ):
                    return False
            for row, relation, rhs in self.rows:
                value = sum((a * x[j] for j, a in row.items()), Fraction(0)) - (0 if moving else rhs)
                if (relation != ">=" and value > 0) or (relation != "<=" and value < 0):
                    return False
            return True

        if result.status == "unbounded":
            slope = sum(c * d for c, d in zip(self.costs, result.ray, strict=True))
            return satisfied(result.x) and satisfied(result.ray, moving=True) and sign * slope < 0
        # Multipliers of the rows: with them, every point that satisfies the rows has at least this value.
        y = [sign * v if result.status == "optimal" else v for v in result.duals]
        if any((v > 0 and r == "<=") or (v < 0 and r == ">=") for v, (_, r, _) in zip(y, self.rows, strict=True)):
            return False
        from_rows = sum((v * rhs for v, (_, _, rhs) in zip(y, self.rows, strict=True)), Fraction(0))
        combined: list[Number] = [0] * len(self.costs)
        for v, (row, _, _) in zip(y, self.rows, strict=True):
            for j, a in row.items():
                combined[j] += v * a
        if result.status == "infeasible":
            # The largest value within the bounds of what the rows force to be at least `from_rows`.
            largest = least((j, -g) for j, g in enumerate(combined))
            return largest is not None and -largest < from_rows
        rest = least((j, sign * c - g) for j, (c, g) in enumerate(zip(self.costs, combined, strict=True)))
        value = sum((c * x for c, x in zip(self.costs, result.x, strict=True)), Fraction(0))
        return (
            satisfied(result.x) and value == result.objective and rest is not None and from_rows + rest == sign * value
        )


def transportation(plants: int, customers: int, seed: int = 1) -> Program:
    rng = random.Random(seed)
    supply = [rng.randint(20, 60) for _ in range(plants)]
    demand = [0] * customers
    for _ in range(sum(supply) * 9 // 10):
        demand[rng.randrange(customers)] += 1
    costs: list[Number] = [rng.randint(1, 40) for _ in range(plants * customers)]
    rows: list[Row] = [({i * customers + j: 1 for j in range(customers)}, "<=", s) for i, s in enumerate(supply)]
    rows += [({i * customers + j: 1 for i in range(plants)}, ">=", d) for j, d in enumerate(demand)]
    return Program(f"transportation {plants} x {customers}", costs, rows, [(0, None)] * len(costs))


def random_program(variables: int, constraints: int, seed: int = 1) -> Program:
    rng = random.Random(seed)
    rows: list[Row] = []
    for _ in range(constraints):
        row: dict[int, Number] = {rng.randrange(variables): rng.randint(-9, 9) for _ in range(12)}
        rows.append(({j: a for j, a in row.items() if a}, "<=", rng.randint(1, 50)))
    return Program(
        f"random {variables:,} x {constraints}",
        [rng.randint(1, 20) for _ in range(variables)],
        rows,
        [(0, rng.randint(1, 10)) for _ in range(variables)],
        maximize=True,
    )


def mixed_program(rng: random.Random, size: int) -> Program:
    """A program with variables and constraints of every kind, mostly through a common point."""
    n, m = rng.randint(2, size), rng.randint(1, size)
    kind = rng.choice(["integers", "tenths", "scales", "network"])

    def number(low: int, high: int) -> Number:
        x = rng.randint(low, high)
        if kind == "tenths":
            return Fraction(x, 10)
        return x * Fraction(10) ** rng.randint(-3, 3) if kind == "scales" else x

    bounds: list[Bound] = []
    point: list[Number] = []
    for _ in range(n):
        low = number(-5, 5)
        high = low + number(0, 9)
        bounds.append(rng.choice([(None, None), (low, None), (None, high), (low, high), (low, high), (0, None)]))
        lo, hi = bounds[-1]
        point.append(rng.choice([x for x in (lo, hi) if x is not None] or [number(-3, 3)]))
    rows: list[Row] = []
    for _ in range(m):
        row: dict[int, Number] = {rng.randrange(n): number(-4, 4) for _ in range(rng.randint(1, 6))}
        if kind == "network":
            row = {j: rng.choice([-1, 1]) for j in row}
        row = {j: a for j, a in row.items() if a}
        relation = rng.choice(["<=", ">=", "=="])
        slack: Number = 0 if relation == "==" else rng.choice([0, 0, number(0, 9)])
        if rng.random() < 0.5 / size:
            slack = -30  # usually infeasible
        at = sum((a * point[j] for j, a in row.items()), Fraction(0))
        rows.append((row, relation, at + (-slack if relation == ">=" else slack)))
    return Program(kind, [number(-9, 9) for _ in range(n)], rows, bounds, rng.random() < 0.5)


def grid(side: int, count: int, seed: int = 1) -> tuple[cg.Snapshot, list[tuple[str, str, int]]]:
    rng = random.Random(seed)
    nodes = [f"n{i // side:03}_{i % side:03}" for i in range(side * side)]
    g = cg.Graph(directed=False)
    g.add_nodes(nodes)
    for i in range(side * side):
        for j in ([i + 1] if i % side + 1 < side else []) + ([i + side] if i + side < side * side else []):
            g.add_edge(nodes[i], nodes[j], rng.randint(5, 30), attrs={"cost": rng.randint(1, 9)})
    pairs = [rng.sample(nodes, 2) for _ in range(count)]
    return g.commit("grid"), [(s, t, rng.randint(1, 6)) for s, t in pairs]


def best(repeat: int, solve: Callable[[], Any]) -> tuple[float, Any]:
    """The least time of several calls in milliseconds, and the last result. A call of more than five
    seconds is not repeated."""
    least, result = math.inf, None
    for _ in range(repeat):
        start = time.perf_counter()
        result = solve()
        least = min(least, time.perf_counter() - start)
        if least > 5:
            break
    return 1e3 * least, result


def table(columns: list[str], rows: list[list[str]]) -> None:
    print("| " + " | ".join(columns) + " |")
    print("|---" + "|---:" * (len(columns) - 1) + "|")
    for row in rows:
        print("| " + " | ".join(row) + " |")
    print(flush=True)


def above(number: Fraction) -> float:
    """The least float that is not less than a number."""
    nearest = float(number)
    return nearest if nearest >= number else math.nextafter(nearest, math.inf)


def bound(difference: Fraction) -> str:
    """What a difference of optima is at most, with two digits: never less than the number itself."""
    up = decimal.Context(prec=2, rounding=decimal.ROUND_CEILING)
    digits = f"{up.divide(*map(decimal.Decimal, difference.as_integer_ratio())):.1e}" if difference else "0"
    return f"{digits} times max(1, |optimum|)"


def show(ms: float) -> str:
    return f"{ms / 1e3:.2f} s" if ms >= 1e3 else f"{ms:.0f} ms" if ms >= 100 else f"{ms:.1f} ms"


def programs(quick: bool, repeat: int) -> list[dict[str, Any]]:
    shapes = [(12, 30), (30, 100), (60, 200), (100, 300), (200, 600)]
    sizes = [(50, 30), (200, 100), (500, 250), (1000, 500), (2000, 1000)]
    cases = [transportation(*s) for s in shapes[: 2 if quick else None]]
    cases += [random_program(*s) for s in sizes[: 2 if quick else None]]
    records, differences = [], []
    for p in cases:
        ms, result = best(repeat, p.exact)
        highs_ms, highs = best(repeat, p.highs())
        difference = p.compare(result, highs)
        assert difference is not None, p.name
        differences.append(difference)
        nonzeros = sum(len(row) for row, _, _ in p.rows)
        records.append(
            {
                "program": p.name,
                "variables": len(p.costs),
                "rows": len(p.rows),
                "nonzeros": nonzeros,
                "ms": ms,
                "highs_ms": highs_ms,
                "highs_iterations": int(highs.nit),
                "difference": above(difference),
                "stats": result.stats,
            }
        )
    table(
        ["Program", "Variables", "Rows", "Nonzeros", "Exact", "Pivots", "Exact pivots", "HiGHS", "Its iterations"],
        [
            [
                r["program"],
                f"{r['variables']:,}",
                f"{r['rows']:,}",
                f"{r['nonzeros']:,}",
                show(r["ms"]),
                f"{r['stats']['float_pivots']:,}",
                f"{r['stats']['exact_pivots']:,}",
                show(r["highs_ms"]),
                f"{r['highs_iterations']:,}",
            ]
            for r in records
        ],
    )
    print(f"HiGHS has the same optima, up to {bound(max(differences))}.\n")
    return records


def flows(quick: bool, large: bool, repeat: int) -> list[dict[str, Any]]:
    records = []
    for side, count in [(10, 10), (20, 40), (30, 100), (40, 200), (50, 300)][: 2 if quick else 5 if large else 3]:
        snapshot, commodities = grid(side, count)
        objectives: list[Any] = ["max_total", "max_concurrent", "min_cost"]
        for objective in objectives:
            solve = partial(alg.multicommodity_flow, snapshot, commodities, objective=objective)
            ms, result = best(repeat, solve)
            records.append(
                {
                    "grid": side,
                    "commodities": count,
                    "objective": objective,
                    "ms": ms,
                    "value": str(result.value),
                    "stats": result.stats,
                }
            )
    table(
        ["Grid", "Commodities", "Objective", "Time", "Rounds", "Paths", "Rows", "Pivots", "Exact pivots"],
        [
            [
                f"{r['grid']} x {r['grid']}",
                str(r["commodities"]),
                r["objective"],
                show(r["ms"]),
                *(f"{r['stats'][k]:,}" for k in ("rounds", "columns", "rows", "float_pivots", "exact_pivots")),
            ]
            for r in records
        ],
    )
    return records


def single(quick: bool, repeat: int) -> list[dict[str, Any]]:
    records = []
    for side in (20, 50, 100)[: 1 if quick else None]:
        snapshot, _ = grid(side, 0)
        source, sink = "n000_000", f"n{side - 1:03}_{side - 1:03}"
        dinic_ms, value = best(repeat, partial(alg.maximum_flow_value, snapshot, source, sink))
        ms, result = best(repeat, partial(alg.multicommodity_flow, snapshot, [(source, sink)]))
        assert result.value == value
        records.append({"grid": side, "ms": ms, "dinic_ms": dinic_ms, "stats": result.stats})
    table(
        ["Grid", "`maximum_flow_value`", "`multicommodity_flow`", "Rounds"],
        [
            [f"{r['grid']} x {r['grid']}", f"{r['dinic_ms']:.2f} ms", show(r["ms"]), str(r["stats"]["rounds"])]
            for r in records
        ],
    )
    return records


def scenarios(quick: bool) -> list[dict[str, Any]]:
    if not hasattr(alg, "LinearProgram"):
        print("Scenarios: this version has no LinearProgram.\n")
        return []

    def pivots(result: alg.LinearProgramResult) -> int:
        return result.stats["float_pivots"] + result.stats["exact_pivots"]

    records: list[dict[str, Any]] = []
    count = 10 if quick else 50
    cases = [transportation(30, 100), random_program(200, 100)]
    if not quick:
        cases += [transportation(60, 200), random_program(1000, 500)]
    for p in cases:
        rows: Any = p.rows
        base = alg.LinearProgram(p.costs, rows, bounds=p.bounds, maximize=p.maximize)
        first = base.solve()
        used = [j for j, x in enumerate(first.x) if x > 0]
        tight = [i for i, y in enumerate(first.duals) if y]
        for change in ("one cost", "one bound", "one right-hand side", "all right-hand sides"):
            rng = random.Random(change)
            times: dict[str, list[float]] = {"function": [], "scratch": [], "basis": []}
            work: dict[str, list[int]] = {"scratch": [], "basis": []}
            for _ in range(count):
                lp = base.copy()
                q = Program(p.name, list(p.costs), list(p.rows), list(p.bounds), p.maximize)
                if change == "one cost":
                    j = rng.choice(used)
                    q.costs[j] += rng.choice([-5, 5])
                    lp.set_cost(j, q.costs[j])
                elif change == "one bound":
                    j = rng.choice(used)
                    q.bounds[j] = (0, first.x[j] / 2)
                    lp.set_bounds(j, *q.bounds[j])
                else:
                    for i in [rng.choice(tight)] if change.startswith("one") else range(len(p.rows)):
                        row, relation, rhs = q.rows[i]
                        # Easier to satisfy, so that every scenario is feasible.
                        more = rng.randint(1, 5) * (1 if relation == "<=" else -1)
                        q.rows[i] = (row, relation, max(rhs + more, 0))
                        lp.set_rhs(i, q.rows[i][2])
                spent, result = best(1, q.exact)
                times["function"].append(spent)
                for name, start in (("scratch", None), ("basis", first.basis)):
                    spent, again = best(1, partial(lp.solve, basis=start))
                    assert again.objective == result.objective
                    times[name].append(spent)
                    work[name].append(pivots(again))
            records.append(
                {
                    "program": p.name,
                    "change": change,
                    "scenarios": count,
                    "ms": {k: statistics.median(v) for k, v in times.items()},
                    "pivots": {k: statistics.median(v) for k, v in work.items()},
                }
            )
    table(
        ["Program", "Change", "`linear_program`", "`solve()`", "`solve(basis=...)`", "Pivots", "With the basis"],
        [
            [
                r["program"],
                r["change"],
                *(show(r["ms"][k]) for k in ("function", "scratch", "basis")),
                *(f"{r['pivots'][k]:,.0f}" for k in ("scratch", "basis")),
            ]
            for r in records
        ],
    )
    return records


def agreement(count: int) -> dict[str, Any]:
    record: dict[str, Any] = {"programs": count, "refuted": 0, "difference": 0.0, "exact_pivots": 0, "corrected": 0}
    seen: dict[str, int] = {}
    largest = Fraction(0)
    for seed in range(count):
        rng = random.Random(seed)
        p = mixed_program(rng, rng.choice([8, 30, 120]))
        p.name = f"program {seed} ({p.name})"
        result = p.exact()
        difference = p.compare(result, p.highs()())
        seen[result.status] = seen.get(result.status, 0) + 1
        if difference is None:
            record["refuted"] += 1
        else:
            largest = max(largest, difference)
        record["exact_pivots"] += result.stats["exact_pivots"]
        record["corrected"] += result.stats["exact_pivots"] > 0
    record["statuses"] = seen
    record["difference"] = above(largest)
    print(
        f"{count:,} random programs ({', '.join(f'{n:,} {s}' for s, n in sorted(seen.items()))}): HiGHS confirms the "
        f"status and the optimum of all but {record['refuted']}, where the certificate proves another answer than "
        f"its own or it has none; the optima that it confirms differ by at most {bound(largest)}. "
        f"{record['corrected']} needed the exact simplex, with {record['exact_pivots']:,} pivots in all.\n"
    )
    return record


PARTS = ("programs", "flows", "single", "scenarios", "agreement")


def chosen_parts(text: str) -> list[str]:
    """The parts in a list with commas. A misspelled one would be a run that measures less than it was asked for."""
    names = text.split(",")
    if not set(names) <= set(PARTS) or len(set(names)) < len(names):
        raise argparse.ArgumentTypeError(f"must list distinct parts among {','.join(PARTS)}, not {text!r}")
    return names


def positive(text: str) -> int:
    number = int(text)
    if number < 1:
        raise argparse.ArgumentTypeError(f"must be at least 1, not {number}")
    return number


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").split("\n")[0])
    size = parser.add_mutually_exclusive_group()
    size.add_argument("--quick", action="store_true", help="only the small instances")
    size.add_argument("--large", action="store_true", help="also flows that take up to a minute")
    parser.add_argument("--parts", type=chosen_parts, default=list(PARTS), metavar="PART,...", help=", ".join(PARTS))
    parser.add_argument("--agreement", type=positive, default=5000, metavar="N", help="programs to compare with HiGHS")
    parser.add_argument("--repeat", type=positive, default=3, help="solves of which the fastest counts")
    parser.add_argument("--out", type=Path, help="write the raw numbers as JSON, once everything is measured")
    args = parser.parse_args(argv)
    record: dict[str, Any] = {
        "version": cg.__version__,
        "python": platform.python_version(),
        "machine": f"{platform.system()} {platform.release()}, {platform.processor()}",
    }
    print(f"chronograph {record['version']}, Python {record['python']}, {record['machine']}\n")
    measure: dict[str, Callable[[], Any]] = {
        "programs": lambda: programs(args.quick, args.repeat),
        "flows": lambda: flows(args.quick, args.large, args.repeat),
        "single": lambda: single(args.quick, args.repeat),
        "scenarios": lambda: scenarios(args.quick),
        "agreement": lambda: agreement(args.agreement),
    }
    found = {part: measure[part]() for part in PARTS if part in args.parts}
    # A part is empty if this version of the library lacks what it needs.
    record |= {part: result for part, result in found.items() if result}
    if not any(found.values()):
        print("error: nothing was measured", file=sys.stderr)
        return 1
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(record, indent=1, ensure_ascii=False), encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
