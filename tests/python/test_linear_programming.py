"""Exact linear programming: the rational arithmetic against Python's ``int`` and ``Fraction``,
the solver against brute-force vertex enumeration (own elimination on ``Fraction``) and, when it
is installed, SciPy's HiGHS (``scipy.optimize.linprog``), and every certificate re-checked here
from its definition; programs that change, solved from an earlier basis, against the same oracles;
integer programs against all their points and HiGHS (``milp``).
"""

from __future__ import annotations

import copy
import importlib
import importlib.util
import itertools
import math
import os
import pickle
import random
import threading
import unittest
from collections.abc import Callable, Iterator, Mapping, Sequence
from fractions import Fraction
from typing import Any, Literal, SupportsIndex, cast

import chronograph as cg
from chronograph import _native
from chronograph import algorithms as alg

HAVE_SCIPY = importlib.util.find_spec("scipy") is not None
np: Any = importlib.import_module("numpy") if importlib.util.find_spec("numpy") is not None else None
REQUIRE_SCIPY = os.environ.get("CHRONOGRAPH_REQUIRE_SCIPY") == "1"

Relation = Literal["<=", "==", ">="]
Row = tuple[dict[int, Fraction], Relation, Fraction]
Bound = tuple[Fraction | None, Fraction | None]


def exact(op: str, a: object, b: object = None) -> Any:
    return _native._exact_arithmetic(op, a, b)


def random_int(rng: random.Random) -> int:
    bits = rng.choice([1, 8, 31, 63, 64, 65, 127, 128, 129, 300, 1000])
    value = rng.getrandbits(bits)
    return -value if rng.random() < 0.5 else value


class ExactArithmetic(unittest.TestCase):
    """The core's big integers and rationals against Python's (a small oracle hook)."""

    def test_rational_operations_match_fractions(self) -> None:
        rng = random.Random(1)
        for _ in range(600):
            a = Fraction(random_int(rng), random_int(rng) or 1)
            b = Fraction(random_int(rng), random_int(rng) or 1)
            self.assertEqual(exact("add", a, b), a + b)
            self.assertEqual(exact("sub", a, b), a - b)
            self.assertEqual(exact("mul", a, b), a * b)
            if b:
                self.assertEqual(exact("div", a, b), a / b)
            self.assertEqual(exact("cmp", a, b), (a > b) - (a < b))
            self.assertEqual(exact("str", a), str(a))
            self.assertEqual(exact("parse", str(a)), a)
            try:
                expected = float(a)
            except OverflowError:
                expected = math.inf if a > 0 else -math.inf
            self.assertEqual(exact("float", a), expected)
            for x in (a.numerator, -abs(b.numerator), 3):
                self.assertIsInstance(exact("add", x, 0), Fraction)
        with self.assertRaises(cg.InvalidValueError):
            exact("div", 1, 0)
        with self.assertRaises(cg.InvalidValueError):
            exact("parse", "1/0")
        with self.assertRaises(TypeError):
            exact("add", True, 1)

    def test_integer_division_and_gcd_match_python(self) -> None:
        rng = random.Random(2)
        for _ in range(800):
            a, b = random_int(rng), random_int(rng) or 7
            q, r = exact("divmod", a, b)
            # Truncated division, like Rust's / and %.
            tq = abs(a) // abs(b) * (1 if (a < 0) == (b < 0) else -1)
            self.assertEqual((q, r), (tq, a - tq * b))
            self.assertEqual(exact("gcd", a, b), math.gcd(a, b))

    def test_floats_convert_exactly_and_round_to_nearest_even(self) -> None:
        rng = random.Random(3)
        for _ in range(500):
            x = rng.uniform(-1e6, 1e6) * 2.0 ** rng.randint(-1060, 1000)
            self.assertEqual(exact("add", x, 0), Fraction(x))
            # Halfway cases between neighbouring doubles and their neighbours.
            f = Fraction(x)
            if x == 0 or math.isinf(x):
                continue
            half = (Fraction(math.nextafter(x, math.inf)) - f) / 2
            for probe in (f + half, f + half + Fraction(1, 10**400), f + half - Fraction(1, 10**400)):
                self.assertEqual(exact("float", probe), float(probe))
        with self.assertRaises(cg.InvalidValueError):
            exact("add", math.nan, 0)

    def test_huge_integers_cross_without_digit_limits(self) -> None:
        # Beyond the 4300-digit limit of int <-> str conversions: values travel as bytes.
        big = 3**20000 + 1
        self.assertEqual(exact("add", big, 1), big + 1)
        self.assertEqual(exact("mul", Fraction(big, 7), -7), -big)
        self.assertEqual(exact("divmod", big, 3**9999)[1], big % 3**9999)


def solve_vertices(
    c: Sequence[Fraction], rows: list[Row], bounds: list[Bound], maximize: bool
) -> tuple[str, Fraction | None]:
    """Brute force on a region with vertices: the best objective over its vertices, and whether
    the program is bounded (judged against the same region boxed far beyond every vertex)."""
    n = len(c)

    def best(box: Fraction | None) -> Fraction | None:
        facets: list[tuple[list[Fraction], Fraction]] = []
        for coef, _, rhs in rows:
            facets.append(([coef.get(j, Fraction(0)) for j in range(n)], rhs))
        for j, (lo, hi) in enumerate(bounds):
            unit = [Fraction(int(i == j)) for i in range(n)]
            facets += [(unit, v) for v in (lo, hi) if v is not None]
            if box is not None:
                facets += [(unit, box), (unit, -box)]

        def feasible(x: list[Fraction]) -> bool:
            for j, (lo, hi) in enumerate(bounds):
                if (lo is not None and x[j] < lo) or (hi is not None and x[j] > hi):
                    return False
                if box is not None and abs(x[j]) > box:
                    return False
            for coef, rel, rhs in rows:
                v = sum((a * x[j] for j, a in coef.items()), Fraction(0))
                if (rel == "<=" and v > rhs) or (rel == ">=" and v < rhs) or (rel == "==" and v != rhs):
                    return False
            return True

        found: Fraction | None = None
        for pick in itertools.combinations(facets, n):
            x = gauss([list(p[0]) for p in pick], [p[1] for p in pick])
            if x is not None and feasible(x):
                v = sum((cj * xj for cj, xj in zip(c, x, strict=True)), Fraction(0))
                if found is None or (v > found if maximize else v < found):
                    found = v
        return found

    plain = best(None)
    if plain is None:
        return "infeasible", None
    return ("optimal", plain) if best(Fraction(10**9)) == plain else ("unbounded", None)


def gauss(a: list[list[Fraction]], b: list[Fraction]) -> list[Fraction] | None:
    n = len(b)
    for col in range(n):
        p = next((i for i in range(col, n) if a[i][col] != 0), None)
        if p is None:
            return None
        a[col], a[p], b[col], b[p] = a[p], a[col], b[p], b[col]
        for i in range(n):
            if i != col and a[i][col] != 0:
                f = a[i][col] / a[col][col]
                a[i] = [x - f * y for x, y in zip(a[i], a[col], strict=True)]
                b[i] -= f * b[col]
    return [b[i] / a[i][i] for i in range(n)]


def check_certificate(
    res: alg.LinearProgramResult, c: Sequence[Fraction], rows: list[Row], bounds: list[Bound], maximize: bool
) -> None:
    """Re-checks a result from the definitions, independently of the native checker."""
    n = len(c)
    sign = -1 if maximize else 1

    def activity(coef: dict[int, Fraction], x: Sequence[Fraction]) -> Fraction:
        return sum((a * x[j] for j, a in coef.items()), Fraction(0))

    def feasible(x: Sequence[Fraction]) -> bool:
        within = all((lo is None or x[j] >= lo) and (hi is None or x[j] <= hi) for j, (lo, hi) in enumerate(bounds))
        return within and all(
            {"<=": activity(coef, x) <= rhs, ">=": activity(coef, x) >= rhs, "==": activity(coef, x) == rhs}[rel]
            for coef, rel, rhs in rows
        )

    if res.status == "optimal":
        x, y = res.x, [sign * v for v in res.duals]
        assert feasible(x)
        objective = sum((cj * xj for cj, xj in zip(c, x, strict=True)), Fraction(0))
        assert res.objective == objective
        dual = Fraction(0)
        for (coef, rel, rhs), yi in zip(rows, y, strict=True):
            assert (rel != "<=" or yi <= 0) and (rel != ">=" or yi >= 0)
            assert yi == 0 or activity(coef, x) == rhs  # complementary slackness
            dual += yi * rhs
        for j in range(n):
            d = sign * c[j] - sum((yi * coef.get(j, 0) for (coef, _, _), yi in zip(rows, y, strict=True)), Fraction(0))
            assert d == sign * res.reduced_costs[j]
            lo, hi = bounds[j]
            if d > 0:
                assert lo is not None and x[j] == lo
                dual += d * lo
            elif d < 0:
                assert hi is not None and x[j] == hi
                dual += d * hi
        assert dual == sign * objective
    elif res.status == "infeasible":
        y = res.duals
        top = Fraction(0)
        for j in range(n):
            g = sum((yi * coef.get(j, 0) for (coef, _, _), yi in zip(rows, y, strict=True)), Fraction(0))
            if g == 0:
                continue
            bound = bounds[j][1] if g > 0 else bounds[j][0]
            assert bound is not None
            top += g * bound
        for (_, rel, _), yi in zip(rows, y, strict=True):
            assert (rel != "<=" or yi <= 0) and (rel != ">=" or yi >= 0)
        assert top < sum((yi * rhs for (_, _, rhs), yi in zip(rows, y, strict=True)), Fraction(0))
    else:
        x, ray = res.x, res.ray
        assert feasible(x)
        for t in (1, 10**6):
            assert feasible([a + t * d for a, d in zip(x, ray, strict=True)])
        slope = sum((cj * d for cj, d in zip(c, ray, strict=True)), Fraction(0))
        assert slope > 0 if maximize else slope < 0


def random_program(rng: random.Random, n: int, m: int) -> tuple[list[Fraction], list[Row], list[Bound], bool]:
    c = [Fraction(rng.randint(-5, 5), rng.randint(1, 3)) for _ in range(n)]
    bounds: list[Bound] = []
    for _ in range(n):
        kind = rng.randrange(4)
        if kind == 0:
            bounds.append((Fraction(rng.randint(-3, 0)), None))
        elif kind == 1:
            bounds.append((None, Fraction(rng.randint(0, 3))))
        elif kind == 2:
            lo = rng.randint(-3, 2)
            bounds.append((Fraction(lo), Fraction(lo + rng.randint(0, 3))))
        else:
            bounds.append((Fraction(0), None))
    rows: list[Row] = []
    relations: list[Relation] = ["<=", "<=", ">=", "=="]
    for _ in range(m):
        coef = {j: Fraction(rng.randint(-4, 4)) for j in range(n) if rng.random() < 0.75}
        rows.append(({j: a for j, a in coef.items() if a}, rng.choice(relations), Fraction(rng.randint(-6, 8))))
    return c, rows, bounds, rng.random() < 0.5


class HighsTestCase(unittest.TestCase):
    def require_scipy(self) -> None:
        if not HAVE_SCIPY:
            if REQUIRE_SCIPY:
                self.fail("scipy is required (CHRONOGRAPH_REQUIRE_SCIPY=1) but not installed")
            self.skipTest("scipy is not installed")

    def compare_with_highs(
        self, res: alg.LinearProgramResult, c: Sequence[Fraction], rows: list[Row], bounds: list[Bound], maximize: bool
    ) -> bool:
        """Compares status and optimum with HiGHS; whether it had an answer."""
        from scipy.optimize import linprog

        n = len(c)
        a_ub, b_ub, a_eq, b_eq = [], [], [], []
        for coef, rel, rhs in rows:
            dense = [float(coef.get(j, 0)) for j in range(n)]
            if rel == "==":
                a_eq.append(dense)
                b_eq.append(float(rhs))
            elif rel == "<=":
                a_ub.append(dense)
                b_ub.append(float(rhs))
            else:
                a_ub.append([-v for v in dense])
                b_ub.append(-float(rhs))
        highs = linprog(
            [(-1 if maximize else 1) * float(v) for v in c],
            A_ub=a_ub or None,
            b_ub=b_ub or None,
            A_eq=a_eq or None,
            b_eq=b_eq or None,
            bounds=[(None if lo is None else float(lo), None if hi is None else float(hi)) for lo, hi in bounds],
            method="highs",
        )
        status = {0: "optimal", 2: "infeasible", 3: "unbounded"}.get(highs.status)
        if status is None or (status, res.status) == ("unbounded", "infeasible"):
            # HiGHS did not decide, or its presolve found a dual ray of a program that is
            # also primal infeasible (the exact Farkas certificate settles that).
            return False
        self.assertEqual(res.status, status)
        if status == "optimal":
            assert res.objective is not None
            expected = (-1 if maximize else 1) * highs.fun
            self.assertAlmostEqual(float(res.objective), expected, delta=1e-7 * (1 + abs(expected)))
        return True


class LinearPrograms(HighsTestCase):
    def test_example_with_duals(self) -> None:
        res = alg.linear_program(
            [3, 2], [([1, 1], "<=", 4), ({0: 1, 1: 3}, "<=", 9)], bounds=[(0, 3), (0, None)], maximize=True
        )
        self.assertEqual((res.status, res.objective, res.x), ("optimal", Fraction(11), [Fraction(3), Fraction(1)]))
        self.assertEqual(res.duals, [Fraction(2), Fraction(0)])
        self.assertEqual(res.reduced_costs, [Fraction(1), Fraction(0)])
        self.assertTrue(all(isinstance(v, Fraction) for v in [*res.x, *res.duals]))
        self.assertIn("optimal", repr(res))
        self.assertEqual(
            set(res.stats),
            {
                *("float_pivots", "exact_pivots", "bland_pivots", "factorizations", "basis_repairs"),
                *("refinements", "exact_solves", "nodes"),
            },
        )
        self.assertEqual((res.stats["refinements"], res.stats["exact_solves"]), (0, 0))

    def test_beale_terminates_and_certificates_hold(self) -> None:
        c = [Fraction(-3, 4), Fraction(150), Fraction(-1, 50), Fraction(6)]
        rows: list[Row] = [
            ({0: Fraction(1, 4), 1: Fraction(-60), 2: Fraction(-1, 25), 3: Fraction(9)}, "<=", Fraction(0)),
            ({0: Fraction(1, 2), 1: Fraction(-90), 2: Fraction(-1, 50), 3: Fraction(3)}, "<=", Fraction(0)),
            ({2: Fraction(1)}, "<=", Fraction(1)),
        ]
        for guidance in (False, True):
            res = alg.linear_program(c, rows, float_guidance=guidance)
            self.assertEqual(res.objective, Fraction(-1, 20))
            check_certificate(res, c, rows, [(Fraction(0), None)] * 4, False)

    def test_random_programs_match_vertex_enumeration(self) -> None:
        rng = random.Random(9)
        seen: dict[str, int] = {}
        for _ in range(120):
            n, m = rng.randint(1, 3), rng.randint(0, 3)
            c, rows, bounds, maximize = random_program(rng, n, m)
            status, value = solve_vertices(c, rows, bounds, maximize)
            res = alg.linear_program(c, rows, bounds=bounds, maximize=maximize)
            self.assertEqual(res.status, status)
            if status == "optimal":
                self.assertEqual(res.objective, value)
            check_certificate(res, c, rows, bounds, maximize)
            seen[status] = seen.get(status, 0) + 1
        self.assertEqual(set(seen), {"optimal", "infeasible", "unbounded"})

    def test_numbers_beyond_floats(self) -> None:
        # The floating-point guidance once panicked where a row and its right-hand side are both
        # infinite as floats, and where the solve computes such numbers from finite ones.
        zero, one = Fraction(0), Fraction(1)
        cases: list[tuple[list[Fraction], list[Row], list[Bound], bool, Fraction]] = [
            ([-one], [({0: Fraction(x)}, "<=", Fraction(x))], [(zero, None)], False, -one)
            for x in (10**300, 10**310, 10**600)
        ]
        huge = Fraction(10**400)
        cases.append(([one, one], [({0: huge, 1: huge}, "<=", 10 * huge)], [(zero, None)] * 2, True, Fraction(10)))
        # x = 1e308 lets y reach (1e-8 * 1e308 + 0.9e300) / 1e305.
        a, b, rhs, top = (Fraction(v) for v in (1e-8, 1e305, 0.9e300, 1e308))
        cases.append(
            ([zero, -one], [({0: a, 1: -b}, "==", -rhs)], [(-top, top), (zero, None)], False, -(a * top + rhs) / b)
        )
        for c, rows, bounds, maximize, objective in cases:
            for guidance in (False, True):
                res = alg.linear_program(c, rows, bounds=bounds, maximize=maximize, float_guidance=guidance)
                self.assertEqual((res.status, res.objective), ("optimal", objective))
                check_certificate(res, c, rows, bounds, maximize)

    def test_random_programs_match_highs(self) -> None:
        self.require_scipy()
        rng = random.Random(10)
        compared = 0
        for _ in range(150):
            n, m = rng.randint(2, 12), rng.randint(1, 12)
            c, rows, bounds, maximize = random_program(rng, n, m)
            res = alg.linear_program(c, rows, bounds=bounds, maximize=maximize)
            check_certificate(res, c, rows, bounds, maximize)
            compared += self.compare_with_highs(res, c, rows, bounds, maximize)
        self.assertGreater(compared, 140)

    def test_larger_programs_match_highs(self) -> None:
        """Sparse programs, mostly through a common point: the floating-point simplex finds the basis of
        every one, and the exact simplex has nothing to correct."""
        self.require_scipy()
        rng = random.Random(269)
        seen: dict[str, int] = {}
        compared = 0
        for _ in range(80):
            n, m = rng.randint(20, 80), rng.randint(20, 60)
            c, _, bounds, maximize = random_program(rng, n, 0)
            point = [rng.choice([b for b in pair if b is not None]) for pair in bounds]
            rows: list[Row] = []
            relations: list[Relation] = ["<=", ">=", "=="]
            for _ in range(m):
                coef = {rng.randrange(n): Fraction(rng.randint(1, 9) * rng.choice([-1, 1]), 3) for _ in range(5)}
                at = sum((a * point[j] for j, a in coef.items()), Fraction(0))
                slack = Fraction(rng.randint(0, 4) - (40 if rng.random() < 0.006 else 0))
                relation = rng.choice(relations)
                rows.append((coef, relation, at + {"<=": slack, ">=": -slack, "==": Fraction(0)}[relation]))
            res = alg.linear_program(c, rows, bounds=bounds, maximize=maximize)
            self.assertEqual(res.stats["exact_pivots"], 0)
            check_certificate(res, c, rows, bounds, maximize)
            compared += self.compare_with_highs(res, c, rows, bounds, maximize)
            seen[res.status] = seen.get(res.status, 0) + 1
        self.assertGreater(min(seen.values()), 3, seen)
        self.assertEqual((len(seen), compared), (3, 80))

    def test_larger_sparse_program_against_highs(self) -> None:
        # A transportation problem: 12 plants, 30 customers, integral data.
        self.require_scipy()
        from scipy.optimize import linprog

        rng = random.Random(11)
        supply = [rng.randint(20, 60) for _ in range(12)]
        demand = [rng.randint(5, 20) for _ in range(30)]
        cost = [[rng.randint(1, 40) for _ in demand] for _ in supply]
        idx = {(i, j): i * len(demand) + j for i in range(len(supply)) for j in range(len(demand))}
        c = [cost[i][j] for (i, j) in idx]
        rows: list[tuple[dict[int, int], Relation, int]] = [
            ({idx[i, j]: 1 for j in range(len(demand))}, "<=", s) for i, s in enumerate(supply)
        ]
        rows.extend(({idx[i, j]: 1 for i in range(len(supply))}, ">=", d) for j, d in enumerate(demand))
        res = alg.linear_program(c, rows)
        self.assertEqual(res.status, "optimal")
        assert res.objective is not None
        self.assertEqual(res.objective.denominator, 1)  # transportation polytopes are integral
        a_ub = [[float(coef.get(k, 0)) * (1 if rel == "<=" else -1) for k in range(len(c))] for coef, rel, _ in rows]
        b_ub = [float(rhs) * (1 if rel == "<=" else -1) for _, rel, rhs in rows]
        highs = linprog(c, A_ub=a_ub, b_ub=b_ub, method="highs")
        self.assertAlmostEqual(float(res.objective), highs.fun, places=6)

    def test_generators_may_reuse_what_they_yield(self) -> None:
        """Every item is read before the next one is asked for: a generator that fills one list,
        dict or number again and again gives the program that independent rows give, and so does a
        mapping that makes its coefficients like that."""

        class Ratio:
            numerator = 0
            denominator = 1

        class Sparse(Mapping[int, Any]):
            def __init__(self) -> None:
                self.row: dict[int, Fraction] = {}
                self.ratio = Ratio()

            def __len__(self) -> int:
                return len(self.row)

            def __iter__(self) -> Iterator[int]:
                return iter(self.row)

            def __getitem__(self, j: int) -> Ratio:
                self.ratio.numerator, self.ratio.denominator = self.row[j].numerator, self.row[j].denominator
                return self.ratio

        def numbers(values: Sequence[Fraction]) -> Iterator[Any]:
            ratio = Ratio()
            for v in values:
                ratio.numerator, ratio.denominator = v.numerator, v.denominator
                yield ratio
            ratio.denominator = 0

        def pairs(bounds: list[Bound]) -> Iterator[Any]:
            pair: list[Any] = []
            for bound in bounds:
                pair[:] = bound
                yield pair
            pair.clear()

        def triples(rows: list[Row], n: int, buffer: Any) -> Iterator[Any]:
            triple: list[Any] = []
            for coef, relation, rhs in rows:
                if isinstance(buffer, dict):
                    buffer.clear()
                    buffer.update(coef)
                    triple[:] = [buffer, relation, rhs]
                elif isinstance(buffer, list):
                    buffer[:] = [coef.get(j, 0) for j in range(n)]
                    triple[:] = [buffer, relation, rhs]
                elif isinstance(buffer, Sparse):
                    buffer.row = coef
                    triple[:] = [buffer, relation, rhs]
                else:
                    triple[:] = [numbers([coef.get(j, Fraction(0)) for j in range(n)]), relation, rhs]
                yield triple
            triple.clear()
            if isinstance(buffer, (list, dict)):
                buffer.clear()

        rng = random.Random(8)
        buffers: list[Any] = [[], {}, Sparse(), None]
        statuses = set()
        for case in range(90):
            c, rows, bounds, maximize = random_program(rng, rng.randint(1, 4), rng.randint(1, 5))
            expected = alg.linear_program(c, rows, bounds=bounds, maximize=maximize)
            for buffer in buffers:
                got = alg.linear_program(
                    numbers(c), triples(rows, len(c), buffer), bounds=cast(Any, pairs(bounds)), maximize=maximize
                )
                with self.subTest(case=case, buffer=type(buffer).__name__):
                    check_certificate(got, c, rows, bounds, maximize)
                    for name in ("status", "objective", "x", "duals", "reduced_costs", "ray"):
                        self.assertEqual(getattr(got, name), getattr(expected, name), name)
                    whole = alg.LinearProgram(numbers(c), triples(rows, len(c), buffer), maximize=maximize)
                    grown = alg.LinearProgram(numbers(c), maximize=maximize)
                    for row in triples(rows, len(c), buffer):
                        grown.add_constraint(*row)
                    for lp in (whole, grown):
                        self.assertEqual([lp.constraint(i) for i in range(lp.constraint_count)], rows)
            statuses.add(expected.status)
        self.assertEqual(statuses, {"optimal", "infeasible", "unbounded"})

    def test_whole_numbers_of_other_types(self) -> None:
        # NumPy has integers of its own, and a Fraction that is made from them keeps them.
        class Whole:
            def __init__(self, value: int) -> None:
                self.value = value

            def __index__(self) -> int:
                return self.value

        class Ratio:
            numerator, denominator = Whole(3), Whole(2)

        costs: list[SupportsIndex | Fraction] = [Whole(2), cast(Fraction, Ratio())]
        res = alg.linear_program(costs, [((Whole(1), 1), ">=", Whole(5))], bounds=(0, Whole(4)))
        self.assertEqual((res.x, res.objective), ([1, 4], 8))

    def test_a_repr_is_short_whatever_the_result(self) -> None:
        """The value while that is short, otherwise its size: Python writes no int of more than
        4,300 digits."""
        for value, shown in (
            (Fraction(-7, 3), "-7/3"),
            (Fraction(0), "0"),
            (Fraction(2**256 - 1), str(2**256 - 1)),
            (Fraction(2**256), "<an integer of 257 bits>"),
            (Fraction(-(10**4400)), "<an integer of 14617 bits>"),
            (Fraction(1, 3**500), "<a fraction of 1 by 793 bits>"),
            (Fraction(10**5000 + 1, 7), "<a fraction of 16610 by 3 bits>"),
        ):
            res = alg.linear_program([value], bounds=(1, 1))
            with self.subTest(shown=shown):
                self.assertEqual(repr(res), f"LinearProgramResult(status='optimal', objective={shown})")
                self.assertTrue(res.objective == value)
        nothing = alg.linear_program([1], [([1], "<=", -1)])
        self.assertEqual(repr(nothing), "LinearProgramResult(status='infeasible', objective=None)")

    def test_an_error_while_iterating_propagates(self) -> None:
        def failing(*items: Any) -> Iterator[Any]:
            yield from items
            raise LookupError("mid-iteration")

        calls: list[Callable[[], object]] = [
            lambda: alg.linear_program(failing(1)),
            lambda: alg.linear_program([1], failing(([1], "<=", 1))),
            lambda: alg.linear_program([1], [(cast(Any, failing(1)), "<=", 1)]),
            lambda: alg.linear_program([1], bounds=cast(Any, failing((0, 1)))),
        ]
        for i, call in enumerate(calls):
            with self.subTest(call=i), self.assertRaisesRegex(LookupError, "mid-iteration"):
                call()

    def test_inputs_are_validated(self) -> None:
        with self.assertRaises(cg.InvalidValueError):
            alg.linear_program([1], [([1], "<", 1)])  # type: ignore[list-item]
        with self.assertRaises(cg.InvalidValueError):
            alg.linear_program([1, 2], [([1], "<=", 1)])  # one coefficient for two variables
        for index, shown in ((3, "3"), (-1, "-1"), (2**64, "index beyond 64 bits"), (10**5000, "index beyond 64 bits")):
            with self.assertRaisesRegex(cg.InvalidValueError, f"constraint 0: unknown variable {shown}"):
                alg.linear_program([1], [({index: 1}, "<=", 1)])
        with self.assertRaises(cg.InvalidValueError):
            alg.linear_program([1], bounds=[(2, 1)])
        with self.assertRaises(cg.InvalidValueError):
            alg.linear_program([math.nan])
        with self.assertRaises(cg.InvalidValueError):
            alg.linear_program([1], bounds=[(0, 1), (0, 1)])
        with self.assertRaises(TypeError):
            alg.linear_program([True])
        with self.assertRaises(TypeError):
            alg.linear_program("12")  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            alg.linear_program([1], [([1], 1, 1)])  # type: ignore[list-item]
        with self.assertRaises(TypeError):
            alg.linear_program([1], [([1], "<=")])  # type: ignore[list-item]
        with self.assertRaisesRegex(cg.InvalidValueError, "^constraint 0: unknown variable 'a'$"):
            alg.linear_program([1], [({"a": 1}, "<=", 1)])
        # Floats are taken exactly, a single pair bounds every variable.
        res = alg.linear_program([1, 1], [([1, 1], ">=", 0.1)], bounds=(0, None))
        self.assertEqual(res.objective, Fraction(0.1))
        empty = alg.linear_program([])
        self.assertEqual((empty.status, empty.objective, empty.x), ("optimal", Fraction(0), []))


def pivots(res: alg.LinearProgramResult) -> int:
    return res.stats["float_pivots"] + res.stats["exact_pivots"]


def change(rng: random.Random, lp: alg.LinearProgram, c: list[Fraction], rows: list[Row], bounds: list[Bound]) -> None:
    """One cost, pair of bounds or right-hand side of ``lp`` becomes another one, and so does its description."""
    kind = rng.choice(["cost", "bounds", "rhs"] if rows else ["cost", "bounds"])
    j = rng.randrange(len(c))
    if kind == "cost":
        c[j] += Fraction(rng.randint(-6, 6), 2)
        lp.set_cost(j, c[j])
    elif kind == "bounds":
        low = Fraction(rng.randint(-3, 2))
        bounds[j] = rng.choice([(low, None), (None, low), (low, low + rng.randint(0, 3))])
        lp.set_bounds(j, *bounds[j])
    else:
        i = rng.randrange(len(rows))
        coef, relation, rhs = rows[i]
        rows[i] = (coef, relation, rhs + rng.randint(-4, 4))
        lp.set_rhs(i, rows[i][2])


class Scenarios(HighsTestCase):
    """Programs that change, solved again from the basis of an earlier result."""

    def test_a_program_is_changed_and_solved_again(self) -> None:
        lp = alg.LinearProgram([3, 2], [([1, 1], "<=", 4), ({0: 1, 1: 3}, "<=", 9)], bounds=(0, None), maximize=True)
        lp.set_bounds(0, 0, 3)
        first = lp.solve()
        self.assertEqual((first.objective, first.x, first.duals), (11, [3, 1], [2, 0]))
        self.assertEqual(first.basis, alg.LinearProgramBasis("UB", "UB"))
        lp.set_rhs(0, Fraction(9, 2))
        warm = lp.solve(basis=first.basis)
        self.assertEqual((warm.objective, warm.x, pivots(warm)), (12, [3, Fraction(3, 2)], 0))
        # The same from the function, which knows no program from before.
        row = [([1, 1], "<=", 4.5), ([1, 3], "<=", 9)]
        again = alg.linear_program([3, 2], cast(Any, row), bounds=[(0, 3), (0, None)], maximize=True, basis=first.basis)
        self.assertEqual((again.x, again.duals, pivots(again)), (warm.x, warm.duals, 0))
        self.assertEqual((lp.maximize, lp.variable_count, lp.constraint_count), (True, 2, 2))
        self.assertEqual((lp.cost(1), lp.bounds(0), lp.bounds(1)), (2, (0, 3), (0, None)))
        self.assertEqual(lp.constraint(1), ({0: 1, 1: 3}, "<=", 9))
        self.assertEqual(repr(lp), "LinearProgram(maximize=True, variables=2, constraints=2)")

    def test_scenarios_match_vertex_enumeration(self) -> None:
        rng = random.Random(459)
        seen = {"optimal": 0, "infeasible": 0, "unbounded": 0}
        for case in range(40):
            c, rows, bounds, maximize = random_program(rng, rng.randint(1, 3), rng.randint(0, 3))
            lp = alg.LinearProgram(c, rows, bounds=bounds, maximize=maximize)
            guidance = case % 2 == 0
            last = lp.solve(float_guidance=guidance)
            for _ in range(4):
                for _ in range(rng.randint(1, 3)):
                    change(rng, lp, c, rows, bounds)
                last = lp.solve(basis=last.basis, float_guidance=guidance)
                status, value = solve_vertices(c, rows, bounds, maximize)
                self.assertEqual((last.status, last.objective), (status, value))
                check_certificate(last, c, rows, bounds, maximize)
                seen[status] += 1
        self.assertGreater(min(seen.values()), 15)

    def test_a_saved_result_is_checked_against_another_program(self) -> None:
        """Where its certificate still holds, the changed program has the same status and optimum."""
        rng = random.Random(858)
        seen: dict[tuple[str, bool], int] = {}
        for case in range(150):
            c, rows, bounds, maximize = random_program(rng, rng.randint(1, 3), rng.randint(1, 3))
            lp = alg.LinearProgram(c, rows, bounds=bounds, maximize=maximize)
            solved = lp.solve(float_guidance=case % 2 == 0)
            saved = pickle.loads(pickle.dumps(solved, case % (pickle.HIGHEST_PROTOCOL + 1)))
            self.assertIs(saved.verify(lp), True)
            check_certificate(saved, c, rows, bounds, maximize)
            for _ in range(4):
                change(rng, lp, c, rows, bounds)
                try:
                    proved = saved.verify(lp)
                except cg.InvalidValueError as e:
                    proved = False
                    self.assertRegex(str(e), "linear program certificate rejected: ")
                if proved:
                    status, value = solve_vertices(c, rows, bounds, maximize)
                    self.assertEqual((saved.status, saved.objective), (status, value))
                key = (saved.status, proved)
                seen[key] = seen.get(key, 0) + 1
        self.assertEqual(len(seen), 6, seen)
        self.assertGreaterEqual(min(seen.values()), 10, seen)

    def test_a_rejection_reports_the_original_reduced_cost_sign(self) -> None:
        cases = ((False, 1, "lower"), (False, -1, "upper"), (True, 1, "upper"), (True, -1, "lower"))
        for maximize, cost, bound in cases:
            with self.subTest(maximize=maximize, cost=cost):
                lp = alg.LinearProgram([cost], bounds=(0, 1), maximize=maximize)
                result = lp.solve()
                self.assertEqual(result.reduced_costs, [cost])
                if bound == "lower":
                    lp.set_bounds(0, -1, 1)
                else:
                    lp.set_bounds(0, 0, 2)
                sign = "positive" if cost > 0 else "negative"
                message = f"variable 0: {sign} reduced cost but not at its {bound} bound$"
                with self.assertRaisesRegex(cg.InvalidValueError, message):
                    result.verify(lp)

    def test_a_rejection_names_the_condition(self) -> None:
        lp = alg.LinearProgram([2], [([1], "<=", 3)], maximize=True)
        res = lp.solve()
        lp.set_rhs(0, 2)
        with self.assertRaisesRegex(cg.InvalidValueError, r"rejected: constraint 0: 3 <= 2 fails$"):
            res.verify(lp)
        lp.set_rhs(0, 4)
        with self.assertRaisesRegex(cg.InvalidValueError, "constraint 0 has a nonzero dual but is not tight$"):
            res.verify(lp)
        lp.add_variable(1)
        with self.assertRaisesRegex(cg.InvalidValueError, r"rejected: wrong number of values$"):
            res.verify(lp)
        with self.assertRaises(TypeError):
            res.verify([2])  # type: ignore[arg-type]

    def test_numbers_of_any_size_are_saved(self) -> None:
        huge = 10**5000
        for number in (huge, Fraction(-1, huge), Fraction(huge + 1, huge - 1)):
            lp = alg.LinearProgram([1], bounds=(number, None))
            for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
                saved = pickle.loads(pickle.dumps(lp.solve(), protocol))
                self.assertTrue(saved.objective == number and saved.verify(lp))
        restore, saved = lp.solve().__reduce__()
        for objective in (b"\0", saved[1][:-1], saved[1] * 2, saved[1][:-1] + b"\0" * 9):
            with self.assertRaisesRegex(cg.InvalidValueError, "this is not a saved result$"):
                restore(saved[0], objective, *saved[2:])

    def test_zero_pivots_can_prove_unboundedness_or_infeasibility(self) -> None:
        for lp, status in (
            (alg.LinearProgram([-1]), "unbounded"),
            (alg.LinearProgram([0], [([0], ">=", 1)]), "infeasible"),
        ):
            result = lp.solve(max_pivots=0)
            self.assertEqual(result.status, status)
            self.assertEqual((result.stats["float_pivots"], result.stats["exact_pivots"]), (0, 0))

    def test_a_budget_of_pivots(self) -> None:
        rng = random.Random(8580)
        rows: list[Any] = [([rng.randint(1, 9) for _ in range(12)], "<=", rng.randint(50, 90)) for _ in range(12)]
        lp = alg.LinearProgram([rng.randint(1, 9) for _ in range(12)], rows, maximize=True)
        for guidance in (False, True):
            free = lp.solve(float_guidance=guidance)
            used = pivots(free)
            self.assertGreater(used, 1)
            same = lp.solve(float_guidance=guidance, max_pivots=used)
            self.assertEqual((same.x, same.duals, same.stats), (free.x, free.duals, free.stats))
            self.assertEqual(lp.solve(basis=free.basis, float_guidance=guidance, max_pivots=0).x, free.x)
            for most in (used - 1, 0):
                with self.assertRaises(cg.ConvergenceError) as caught:
                    lp.solve(float_guidance=guidance, max_pivots=most)
                self.assertEqual(caught.exception.iterations, most)
        with self.assertRaises(cg.ConvergenceError):
            alg.linear_program([1], [([1], "<=", 4)], maximize=True, max_pivots=0)
        for wrong in (-1, 2**32):
            with self.assertRaises(cg.LimitExceededError):
                lp.solve(max_pivots=wrong)
        with self.assertRaises(TypeError):
            lp.solve(max_pivots=1.5)  # type: ignore[arg-type]

    def test_scenarios_match_highs(self) -> None:
        self.require_scipy()
        rng = random.Random(4590)
        compared = 0
        for _ in range(40):
            c, rows, bounds, maximize = random_program(rng, rng.randint(5, 25), rng.randint(3, 20))
            lp = alg.LinearProgram(c, rows, bounds=bounds, maximize=maximize)
            last = lp.solve()
            for _ in range(5):
                for _ in range(rng.randint(1, 4)):
                    change(rng, lp, c, rows, bounds)
                last = lp.solve(basis=last.basis)
                check_certificate(last, c, rows, bounds, maximize)
                compared += self.compare_with_highs(last, c, rows, bounds, maximize)
        self.assertGreater(compared, 150)

    def test_a_basis_saves_pivots(self) -> None:
        """A transportation problem: after one change, a few pivots instead of all of them."""
        rng = random.Random(1)
        plants, customers = 8, 20
        lanes = [(i, j) for i in range(plants) for j in range(customers)]
        lp = alg.LinearProgram([rng.randint(1, 40) for _ in lanes])
        for i in range(plants):
            lp.add_constraint({k: 1 for k, lane in enumerate(lanes) if lane[0] == i}, "<=", 60)
        for j in range(customers):
            lp.add_constraint({k: 1 for k, lane in enumerate(lanes) if lane[1] == j}, ">=", rng.randint(5, 20))
        base = lp.solve()
        self.assertEqual(pivots(lp.solve(basis=base.basis)), 0)
        used = next(k for k, x in enumerate(base.x) if x > 0)
        changes: list[Callable[[alg.LinearProgram], None]] = [
            lambda p: p.set_cost(used, 100),
            lambda p: p.set_bounds(used, 0, base.x[used] / 2),
            lambda p: p.set_rhs(plants, p.constraint(plants)[2] + 1),
        ]
        for i, apply in enumerate(changes):
            scenario = lp.copy()
            apply(scenario)
            warm, fresh = scenario.solve(basis=base.basis), scenario.solve()
            with self.subTest(change=i):
                self.assertNotEqual(warm.objective, base.objective)
                self.assertEqual(warm.objective, fresh.objective)
                self.assertLess(4 * pivots(warm), pivots(fresh))
        self.assertEqual(lp.solve(basis=base.basis).x, base.x)  # the program they are copies of

    def test_it_grows_and_the_basis_still_serves(self) -> None:
        lp = alg.LinearProgram([], maximize=True)
        x = lp.add_variable(5)
        y = lp.add_variable(4, upper=Fraction(5, 2))
        lp.add_constraint([6, 4], "<=", 24)
        base = lp.solve()
        self.assertEqual((x, y, lp.bounds(x), lp.bounds(y)), (0, 1, (0, None), (0, Fraction(5, 2))))
        self.assertEqual(base.objective, Fraction(65, 3))
        self.assertEqual(lp.add_constraint({x: 1, y: 2}, "<=", 6), 1)
        z = lp.add_variable(-1, None, None)
        self.assertEqual(lp.add_constraint([0, 1, -1], "<=", 1), 2)
        self.assertEqual((z, lp.bounds(z)), (2, (None, None)))
        warm = lp.solve(basis=base.basis)
        self.assertEqual((warm.objective, warm.x), (21, [4, 0, -1]))
        self.assertEqual(warm.objective, lp.solve(float_guidance=False).objective)
        with self.assertRaisesRegex(cg.InvalidValueError, "the basis has 3 variables, the program only 0"):
            alg.linear_program([], basis=warm.basis)

    def test_a_basis_is_a_value(self) -> None:
        basis = alg.linear_program([1, 1], [([3, 1], ">=", 1), ([1, 3], ">=", 1)]).basis
        self.assertEqual((basis.variables, basis.constraints), ("BB", "LL"))
        same = alg.LinearProgramBasis(basis.variables, basis.constraints)
        self.assertEqual((same, hash(same), repr(same)), (basis, hash(basis), "LinearProgramBasis('BB', 'LL')"))
        self.assertEqual(eval(repr(basis), {"LinearProgramBasis": alg.LinearProgramBasis}), basis)
        self.assertNotEqual(basis, alg.LinearProgramBasis("BB", "LB"))
        self.assertNotEqual(basis, ("BB", "LL"))
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            self.assertEqual(pickle.loads(pickle.dumps(basis, protocol)), basis)
        self.assertIs(copy.deepcopy(basis), basis)
        long = alg.LinearProgramBasis("B" * 50, "L" * 5000)
        self.assertEqual(repr(long), "<LinearProgramBasis of 50 variables and 5000 constraints>")
        with self.assertRaisesRegex(cg.InvalidValueError, "the state of constraint 1 must be B, L, U or F, not 'x'"):
            alg.LinearProgramBasis("B", "Lx")
        with self.assertRaises(TypeError):
            alg.linear_program([1], basis=cast(Any, ("L", "")))

    def test_any_basis_gives_the_right_answer(self) -> None:
        rng = random.Random(2)
        for _ in range(60):
            c, rows, bounds, maximize = random_program(rng, rng.randint(1, 6), rng.randint(0, 6))
            expected = alg.linear_program(c, rows, bounds=bounds, maximize=maximize)
            letters = rng.choice(["B", "L", "U", "F", "BLUF"])
            states = ["".join(rng.choice(letters) for _ in part) for part in (c, rows)]
            basis = alg.LinearProgramBasis(*states)
            for guidance in (True, False):
                got = alg.linear_program(
                    c, rows, bounds=bounds, maximize=maximize, basis=basis, float_guidance=guidance
                )
                self.assertEqual((got.status, got.objective), (expected.status, expected.objective))
                check_certificate(got, c, rows, bounds, maximize)

    def test_a_position_is_read_alike_wherever_it_is_given(self) -> None:
        class Position:
            """What stands for an int, as the positions do that NumPy finds."""

            def __init__(self, at: int | Exception) -> None:
                self.at = at

            def __index__(self) -> int:
                if isinstance(self.at, Exception):
                    raise self.at
                return self.at

        def uses(lp: alg.LinearProgram, at: Any) -> list[Callable[[], object]]:
            """What a program does with a position, in an order in which one call shows what the last one did."""
            return [
                lambda: lp.set_cost(at, 7),
                lambda: lp.cost(at),
                lambda: lp.set_bounds(at, 1, 5),
                lambda: lp.bounds(at),
                lambda: lp.add_constraint({at: 2}, ">=", 4),
                lambda: lp.set_rhs(at, 3),
                lambda: lp.constraint(at),
                lambda: lp.constraint(2),
                lambda: alg.linear_program([1, 2, 3], [({at: 1}, ">=", 1)]).x,
            ]

        def program() -> alg.LinearProgram:
            return alg.LinearProgram([1, 2, 3], [([1, 1, 1], ">=", 3), ([1, 0, 1], "<=", 9)])

        for at in (0, 1):
            expected = [use() for use in uses(program(), at)]
            for kind in (Position, *([np.int64, np.uint8] if np is not None else [])):
                with self.subTest(at=at, kind=kind.__name__):
                    self.assertEqual([use() for use in uses(program(), kind(at))], expected)
        for own in (LookupError("own"), OverflowError("own"), TypeError("own")):
            for i, use in enumerate(uses(program(), Position(own))):
                if i == 7:  # which has its own position
                    continue
                with self.subTest(use=i, own=own), self.assertRaises(type(own)) as caught:
                    use()
                self.assertIs(caught.exception, own)
        # Two keys of a mapping can stand for one variable.
        lp = program()
        with self.assertRaisesRegex(cg.InvalidValueError, "constraint 2: variable 1 appears more than once$"):
            lp.add_constraint(cast(Any, {1: 2, Position(1): 3}), "<=", 4)
        for wrong in (True, 1.0, b"1", None):
            message = f"^constraint 2: a variable must be an int or a str, not {type(wrong).__name__}$"
            with self.subTest(wrong=wrong), self.assertRaisesRegex(TypeError, message):
                lp.add_constraint(cast(Any, {wrong: 1}), "<=", 4)
        self.assertEqual(lp.constraint_count, 2)

    def test_a_row_is_as_long_as_the_program_when_it_is_added(self) -> None:
        # Its numbers come from Python code, during which the program can grow, by another thread as well.
        lp = alg.LinearProgram([1])

        class Row(list[int]):
            def __iter__(self) -> Iterator[int]:
                lp.add_variable(1)
                return super().__iter__()

        with self.assertRaisesRegex(cg.InvalidValueError, "constraint 0: 1 coefficients for 2 variables"):
            lp.add_constraint(Row([3]), "<=", 6)
        self.assertEqual((lp.variable_count, lp.constraint_count), (2, 0))
        self.assertEqual(lp.add_constraint(Row([1, 2, 3]), "<=", 5), 0)
        self.assertEqual(lp.constraint(0), ({0: 1, 1: 2, 2: 3}, "<=", 5))

    def test_a_rejected_change_changes_nothing(self) -> None:
        lp = alg.LinearProgram([1, 2], [([1, 1], ">=", 3)])
        rejected: list[tuple[type[Exception], str, Callable[[], object]]] = [
            (cg.InvalidValueError, r"unknown variable 2 \(there are 2\)", lambda: lp.set_cost(2, 1)),
            (cg.InvalidValueError, r"unknown variable 2 \(there are 2\)", lambda: lp.set_bounds(2, 0, 1)),
            (cg.InvalidValueError, "lower bound 2 exceeds upper bound 1", lambda: lp.set_bounds(0, 2, 1)),
            (cg.InvalidValueError, r"unknown constraint 1 \(there are 1\)", lambda: lp.set_rhs(1, 1)),
            (cg.InvalidValueError, "lower bound 1 exceeds upper bound 0", lambda: lp.add_variable(1, 1, 0)),
            (
                cg.InvalidValueError,
                "constraint 1: 1 coefficients for 2 variables",
                lambda: lp.add_constraint([1], "<=", 1),
            ),
            (cg.InvalidValueError, "constraint 1: unknown variable 2", lambda: lp.add_constraint({2: 1}, "<=", 1)),
            (cg.InvalidValueError, "the relation must be", lambda: lp.add_constraint({0: 1}, cast(Any, "<"), 1)),
            (cg.InvalidValueError, "rhs must be finite", lambda: lp.set_rhs(0, math.inf)),
            (
                TypeError,
                "cost must be an int, a float or a fractions.Fraction, not str",
                lambda: lp.set_cost(0, cast(Any, "1")),
            ),
            (TypeError, "lower must be a number, not bool", lambda: lp.set_bounds(0, True, None)),
            (cg.InvalidValueError, r"unknown variable 5 \(there are 2\)", lambda: lp.cost(5)),
            (cg.InvalidValueError, r"unknown variable 5 \(there are 2\)", lambda: lp.bounds(5)),
            (cg.InvalidValueError, r"unknown constraint 1 \(there are 1\)", lambda: lp.constraint(1)),
            (cg.LimitExceededError, "variable must be in 0", lambda: lp.set_cost(-1, 1)),
        ]
        for error, message, call in rejected:
            with self.subTest(message), self.assertRaisesRegex(error, message):
                call()
        self.assertEqual((lp.variable_count, lp.constraint_count), (2, 1))
        self.assertEqual([lp.cost(0), lp.bounds(0), *lp.constraint(0)], [1, (0, None), {0: 1, 1: 1}, ">=", 3])

    def test_copies_are_independent(self) -> None:
        lp = alg.LinearProgram([1, 2], [([1, 1], ">=", 3)])
        for make in (alg.LinearProgram.copy, copy.copy, copy.deepcopy):
            scenario = make(lp)
            scenario.set_cost(0, 5)
            scenario.set_rhs(0, 4)
            scenario.add_variable(1)
            self.assertEqual((scenario.solve().objective, scenario.variable_count), (8, 3))
            self.assertEqual((lp.solve().objective, lp.variable_count), (3, 2))
        # What is read belongs to the caller.
        lp.constraint(0)[0].clear()
        self.assertEqual(lp.constraint(0)[0], {0: 1, 1: 1})

    def test_threads_change_and_solve_one_program(self) -> None:
        """A solve is one of the program as it was when it was called."""
        lp = alg.LinearProgram(
            [1] * 30, [({i: 1, (i * 7 + 3) % 30: 2, (i * 11 + 5) % 30: 3}, ">=", 6) for i in range(30)]
        )
        expected = {}
        for cost in range(1, 6):
            lp.set_cost(0, cost)
            expected[cost] = lp.solve().objective
        found: list[bool] = []

        def work(seed: int) -> None:
            rng = random.Random(seed)
            basis = None
            for _ in range(20):
                lp.set_cost(0, rng.randint(1, 5))
                result = lp.solve(basis=basis)
                basis = result.basis
                found.append(result.objective in expected.values())

        threads = [threading.Thread(target=work, args=(seed,)) for seed in range(4)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        self.assertEqual(found, [True] * 80)


def moved(lp: alg.LinearProgram, change: Callable[[alg.LinearProgram], object]) -> alg.LinearProgramResult:
    """The solution of `lp` after `change`, from scratch."""
    other = lp.copy()
    change(other)
    return other.solve()


class Ranges(unittest.TestCase):
    def test_the_example_of_the_guide(self) -> None:
        lp = alg.LinearProgram(
            [3, 2], [([1, 1], "<=", 4), ([1, 3], "<=", 9)], bounds=[(0, 3), (0, None)], maximize=True
        )
        res = lp.solve()
        self.assertEqual([res.rhs_range(i) for i in range(2)], [(3, 5), (6, None)])
        self.assertEqual([res.cost_range(j) for j in range(2)], [(2, None), (0, 3)])
        self.assertIs(type(res.rhs_range(0)[0]), Fraction)

    def test_ranges_against_solves_with_the_changed_number(self) -> None:
        """Up to an end the optimum follows the dual or the value. Beyond it the old basis is not optimal."""
        rng, ends = random.Random(905), 0
        for _ in range(150):
            c, rows, bounds, maximize = random_program(rng, rng.randint(1, 4), rng.randint(1, 4))
            lp = alg.LinearProgram(c, rows, bounds=bounds, maximize=maximize)
            res = lp.solve()
            if res.status != "optimal":
                with self.assertRaisesRegex(cg.InvalidValueError, f"only an optimal solution .*{res.status}"):
                    res.rhs_range(0)
                continue
            assert res.objective is not None
            better = 1 if maximize else -1
            numbers: list[tuple[str, int, Fraction, Fraction]] = [
                *(("rhs", i, row[2], res.duals[i]) for i, row in enumerate(rows)),
                *(("cost", j, c[j], res.x[j]) for j in range(len(c))),
            ]
            for kind, at, now, rate in numbers:
                ask = res.rhs_range if kind == "rhs" else res.cost_range
                lower, upper = ask(at)
                self.assertTrue((lower is None or lower <= now) and (upper is None or now <= upper))
                for end, out in ((lower, -1), (upper, 1)):
                    for value in (end, end + Fraction(out, 10**9)) if end is not None else (now + 1000 * out,):
                        other = lp.copy()
                        (other.set_rhs if kind == "rhs" else other.set_cost)(at, value)
                        found = other.solve()
                        line = res.objective + rate * (value - now)
                        if end is None or value == end:
                            self.assertEqual(found.objective, line)
                            continue
                        ends += 1
                        with self.assertRaisesRegex(cg.InvalidValueError, "the basis of the solution is not optimal"):
                            ask(at, other)
                        # The dual is a bound for other right-hand sides, and x is feasible at other costs.
                        if found.objective is not None:
                            self.assertGreaterEqual((line - found.objective) * better * (1 if kind == "rhs" else -1), 0)
        self.assertGreater(ends, 200)

    def test_a_saved_result_needs_its_program(self) -> None:
        lp = alg.LinearProgram(
            {"x": 3, "y": 2}, {"limit": ({"x": 1, "y": 1}, "<=", 4)}, bounds={"x": (0, 3)}, maximize=True
        )
        res = lp.solve()
        saved = pickle.loads(pickle.dumps(res))
        self.assertEqual(saved.by_name(), res.by_name())
        for ranges in (saved.rhs_range, saved.cost_range):
            with self.assertRaisesRegex(cg.InvalidValueError, "does not hold its program"):
                ranges(0)
        self.assertEqual(saved.rhs_range("limit", lp), res.rhs_range("limit"))
        self.assertEqual(saved.cost_range("y", program=lp), res.cost_range(1))
        # The result keeps the program that was solved, whatever happens to it.
        lp.set_rhs("limit", 2)
        self.assertEqual(res.rhs_range("limit"), (3, None))
        with self.assertRaisesRegex(cg.InvalidValueError, "not optimal for this program: solve it again"):
            res.rhs_range("limit", lp)
        # A pickle of 0.5 has no names.
        restore, arguments = cast(tuple[Any, tuple[Any, ...]], res.__reduce__())
        self.assertEqual(restore(*arguments[:-2]).by_name()["x"], {})


class Names(unittest.TestCase):
    def test_a_program_with_names_is_that_with_positions(self) -> None:
        rng = random.Random(6)
        for case in range(120):
            c, rows, bounds, maximize = random_program(rng, rng.randint(1, 4), rng.randint(1, 4))
            plain = alg.LinearProgram(c, rows, bounds=bounds, maximize=maximize)
            var = [f"v{j}" for j in range(len(c))]
            con = [f"c{i}" for i in range(len(rows))]
            sparse = [{var[j]: a for j, a in plain.constraint(i)[0].items()} for i in range(len(rows))]
            given = {con[i]: (sparse[i], rel, rhs) for i, (_, rel, rhs) in enumerate(rows)}
            named = alg.LinearProgram(
                dict(zip(var, c, strict=True)), given, bounds=dict(zip(var, bounds, strict=True)), maximize=maximize
            )
            step = alg.LinearProgram([], maximize=maximize)
            for name, cost, (lower, upper) in zip(var, c, bounds, strict=True):
                step.add_variable(cost, lower, upper, name=name)
            for name, (coefs, rel, rhs) in given.items():
                step.add_constraint(coefs, rel, rhs, name)
            res = plain.solve()
            for lp in (named, step):
                with self.subTest(case=case):
                    self.assertEqual((lp.variable_names, lp.constraint_names), (var, con))
                    self.assertEqual([lp.constraint(n) for n in con], [plain.constraint(i) for i in range(len(rows))])
                    other = lp.solve()
                    self.assertEqual((other.status, other.objective, other.x), (res.status, res.objective, res.x))
                    values = other.by_name()
                    self.assertEqual(values["x"], dict(zip(var, res.x, strict=False)))
                    self.assertEqual(values["duals"], dict(zip(con, res.duals, strict=False)))
                    self.assertEqual(values["reduced_costs"], dict(zip(var, res.reduced_costs, strict=False)))
                    self.assertEqual(values["ray"], dict(zip(var, res.ray, strict=False)))

    def test_names_and_positions_in_one_program(self) -> None:
        both: dict[SupportsIndex | str, int] = {"coal": 1, 1: 1}
        lp = alg.LinearProgram({"coal": 3, "gas": 5}, {"power": (both, ">=", 10)}, bounds={0: (0, 4)})
        self.assertEqual((lp.bounds("coal"), lp.bounds("gas")), ((0, 4), (0, None)))
        self.assertEqual(lp.add_variable(4), 2)  # without a name
        self.assertEqual(lp.add_constraint(dict[SupportsIndex | str, int]({"gas": 1, 2: 1}), "<=", 20), 1)
        self.assertEqual((lp.variable_names, lp.constraint_names), (["coal", "gas", None], ["power", None]))
        lp.set_cost("gas", 1)
        lp.set_bounds("coal", 1, None)
        lp.set_rhs("power", 12)
        self.assertEqual((lp.cost(1), lp.bounds(0), lp.constraint(0)[2]), (1, (1, None), 12))
        res = lp.solve()
        self.assertEqual((res.x, res.by_name()["x"]), ([1, 11, 0], {"coal": 1, "gas": 11}))
        self.assertEqual(res.by_name()["duals"], {"power": res.duals[0]})
        self.assertEqual(res.cost_range("gas"), res.cost_range(1))
        # A variable and a constraint can have the same name, and a name can look like a position.
        lp.add_constraint([1, 0, 0], "<=", 7, name="coal")
        lp.add_variable(1, name="0")
        self.assertEqual((lp.constraint("coal")[2], lp.cost("0"), lp.cost(0)), (7, 1, 3))
        self.assertEqual(lp.copy().variable_names, lp.variable_names)

    def test_what_is_refused_changes_nothing(self) -> None:
        lp = alg.LinearProgram({"x": 1, "y": 2}, {"c": ({"x": 1}, ">=", 1)})
        rejected: list[tuple[type[Exception], str, Callable[[], object]]] = [
            (cg.InvalidValueError, 'the name "x" is that of variable 0 already', lambda: lp.add_variable(1, name="x")),
            (
                cg.InvalidValueError,
                'the name "c" is that of constraint 0 already',
                lambda: lp.add_constraint({"x": 1}, "<=", 1, name="c"),
            ),
            (cg.InvalidValueError, "^unknown variable 'z'$", lambda: lp.set_cost("z", 1)),
            (cg.InvalidValueError, "^unknown constraint 'x'$", lambda: lp.set_rhs("x", 1)),
            (
                cg.InvalidValueError,
                "^constraint 1: unknown variable 'c'$",
                lambda: lp.add_constraint({"c": 1}, "<=", 1),
            ),
            (
                cg.InvalidValueError,
                "constraint 1: variable 0 appears more than once",
                lambda: lp.add_constraint(cast(Any, {"x": 1, 0: 1}), "<=", 1),
            ),
            (TypeError, "^name must be a str, not int$", lambda: lp.add_variable(1, name=cast(Any, 1))),
            (TypeError, "^variable must be an int or a str, not float$", lambda: lp.cost(cast(Any, 1.0))),
            (TypeError, "^constraint must be an int or a str, not bool$", lambda: lp.constraint(True)),
            (
                cg.InvalidValueError,
                "^bounds: unknown variable 'b'$",
                lambda: alg.linear_program({"a": 1}, bounds={"b": (0, 1)}),
            ),
            (cg.InvalidValueError, "^bounds: unknown variable 1 ", lambda: alg.linear_program([1], bounds={1: (0, 1)})),
            (
                cg.InvalidValueError,
                "^bounds: variable 0 appears more than once$",
                lambda: alg.linear_program({"a": 1}, bounds=cast(Any, {"a": (0, 1), 0: (0, 1)})),
            ),
            (
                TypeError,
                r"^bounds\['a'\] must be a \(lower, upper\) pair",
                lambda: alg.linear_program({"a": 1}, bounds=cast(Any, {"a": 1})),
            ),
            (TypeError, "^a name in objective must be a str, not int$", lambda: alg.linear_program(cast(Any, {0: 1}))),
            (TypeError, r"^objective\['a'\] must be", lambda: alg.linear_program(cast(Any, {"a": "1"}))),
        ]
        for error, message, call in rejected:
            with self.subTest(message), self.assertRaisesRegex(error, message):
                call()
        self.assertEqual((lp.variable_names, lp.constraint_names), (["x", "y"], ["c"]))


def check_tree(
    res: alg.LinearProgramResult, c: Sequence[Fraction], rows: list[Row], bounds: list[Bound], maximize: bool
) -> int:
    """Re-checks the tree of an integer program from the definitions, independently of the native
    checker; the number of its leaves. (That the values are integers is the caller's.)"""
    tree = res.tree
    assert tree is not None
    sign = -1 if maximize else 1
    leaves, seen, stack = 0, 0, [(0, bounds)]
    while stack:
        i, box = stack.pop()
        node, seen = tree[i], seen + 1
        if node["kind"] == "branch":
            j, at = node["variable"], node["at"]
            (lo, hi), (low, high) = box[j], node["children"]
            assert i < low < high
            below, above = list(box), list(box)
            below[j] = (lo, Fraction(at) if hi is None else min(hi, Fraction(at)))
            above[j] = (Fraction(at + 1) if lo is None else max(lo, Fraction(at + 1)), hi)
            stack += [(low, below), (high, above)]
            continue
        leaves += 1
        if any(lo is not None and hi is not None and lo > hi for lo, hi in box):
            continue
        # What the multipliers prove: a bound of the costs, and for an empty part one of zero that is positive.
        optimal = node["kind"] == "bound"
        value = Fraction(0)
        gradient = [sign * cj if optimal else Fraction(0) for cj in c]
        for k, y in node["duals"].items():
            coef, rel, rhs = rows[k]
            y = sign * y if optimal else y
            assert y and (rel != "<=" or y < 0) and (rel != ">=" or y > 0)
            value += y * rhs
            for j, a in coef.items():
                gradient[j] -= y * a
        for g, (lo, hi) in zip(gradient, box, strict=True):
            if g:
                end = lo if g > 0 else hi
                assert end is not None
                value += g * end
        if node["kind"] == "bound":
            assert value == sign * node["bound"]
            assert res.objective is not None and value >= sign * res.objective
        else:
            assert value > 0
    assert seen == len(tree)
    return leaves


class IntegerPrograms(HighsTestCase):
    def test_a_ray_must_keep_new_integer_variables_integral(self) -> None:
        lp = alg.LinearProgram([-1, 0], [([2, -1], "==", 0)])
        old = lp.solve()
        self.assertTrue(old.verify(lp))
        lp.set_integer(0, True)
        fresh = lp.solve()
        for result in (old, pickle.loads(pickle.dumps(old))):
            self.assertEqual(result.ray, [Fraction(1, 2), 1])
            with self.assertRaisesRegex(cg.InvalidValueError, "ray.*variable 0.*not an integer"):
                result.verify(lp)
        for result in (fresh, pickle.loads(pickle.dumps(fresh))):
            self.assertEqual(result.ray, [1, 2])
            self.assertTrue(result.verify(lp))

    def random_program(self, rng: random.Random) -> tuple[list[Fraction], list[Row], list[Bound], bool, int]:
        """A program whose first variables, as many as the last number says, are integers with bounds."""
        n = rng.randint(2, 4)
        c, rows, bounds, maximize = random_program(rng, n, rng.randint(1, 3))
        integers = rng.randint(1, n)
        for j in range(integers):
            low = Fraction(rng.randint(-9, 3), 3)
            bounds[j] = (low, low + rng.randint(1, 4))
        return c, rows, bounds, maximize, integers

    def best(
        self, c: list[Fraction], rows: list[Row], bounds: list[Bound], maximize: bool, integers: int
    ) -> tuple[str, Fraction | None]:
        """The best of the programs that each choice of the integers leaves."""
        values = []
        ranges = [
            range(math.ceil(cast(Fraction, lo)), math.floor(cast(Fraction, hi)) + 1) for lo, hi in bounds[:integers]
        ]
        for point in itertools.product(*ranges):
            fixed: list[Bound] = [(Fraction(x), Fraction(x)) for x in point]
            rest = alg.linear_program(c, rows, bounds=fixed + bounds[integers:], maximize=maximize)
            if rest.status == "unbounded":
                return "unbounded", None
            values += [rest.objective] if rest.objective is not None else []
        if not values:
            return "infeasible", None
        return "optimal", (max if maximize else min)(values)

    def test_random_programs_match_all_their_points_and_the_tree_proves_it(self) -> None:
        rng = random.Random(9064)
        found: dict[str, int] = {}
        branched = 0
        for case in range(400):
            c, rows, bounds, maximize, integers = self.random_program(rng)
            with self.subTest(case=case):
                lp = alg.LinearProgram(c, rows, bounds=bounds, integers=range(integers), maximize=maximize)
                res = lp.solve()
                self.assertEqual((res.status, res.objective), self.best(c, rows, bounds, maximize, integers))
                self.assertTrue(res.verify(lp))
                self.assertTrue(all(x.denominator == 1 for x in res.x[:integers]))
                found[res.status] = found.get(res.status, 0) + 1
                if res.status == "unbounded":
                    self.assertIsNone(res.tree)
                    continue
                rounded: list[Bound] = [
                    (Fraction(math.ceil(cast(Fraction, lo))), Fraction(math.floor(cast(Fraction, hi))))
                    for lo, hi in bounds[:integers]
                ]
                branched += check_tree(res, c, rows, rounded + bounds[integers:], maximize) > 1
                saved = pickle.loads(pickle.dumps(res))
                self.assertEqual((saved.tree, saved.stats), (res.tree, res.stats))
                self.assertTrue(saved.verify(lp))
        self.assertTrue(all(found[status] > 5 for status in ("optimal", "infeasible", "unbounded")), found)
        self.assertGreater(branched, 30)

    def test_random_programs_match_highs(self) -> None:
        self.require_scipy()
        from scipy.optimize import Bounds, LinearConstraint, milp

        rng = random.Random(9065)
        compared = 0
        for case in range(60):
            n, m = rng.randint(6, 12), rng.randint(2, 5)
            c = [rng.randint(1, 30) for _ in range(n)]
            rows = [[rng.randint(0, 20) for _ in range(n)] for _ in range(m)]
            rhs = [sum(row) * rng.randint(1, 3) // 2 for row in rows]
            integers = rng.sample(range(n), n - 2)
            lp = alg.LinearProgram(
                c,
                [(row, "<=", b) for row, b in zip(rows, rhs, strict=True)],
                bounds=(0, 3),
                integers=integers,
                maximize=True,
            )
            res = lp.solve()
            self.assertTrue(res.verify(lp))
            highs = milp(
                [-v for v in c],
                integrality=[int(j in integers) for j in range(n)],
                bounds=Bounds(0, 3),
                constraints=LinearConstraint(rows, -math.inf, rhs),
                options={"mip_rel_gap": 0},
            )
            with self.subTest(case=case):
                self.assertEqual(highs.status, 0)
                assert res.objective is not None
                self.assertAlmostEqual(float(res.objective), -highs.fun, delta=1e-6 * (1 + abs(highs.fun)))
                compared += 1
        self.assertEqual(compared, 60)

    def test_the_condition_is_part_of_the_program(self) -> None:
        cost, rows = {"x": 5, "y": 4}, {"room": ({"x": 6, "y": 5}, "<=", 9)}
        lp = alg.LinearProgram(cost, cast(Any, rows), integers=["x", 1], maximize=True)
        self.assertEqual((lp.is_integer("x"), lp.is_integer(1)), (True, True))
        res = lp.solve()
        self.assertEqual((res.objective, res.by_name()["x"]), (5, {"x": 1, "y": 0}))
        self.assertEqual((res.duals, res.reduced_costs, res.ray), ([], [], []))
        self.assertEqual((res.tree, res.stats["nodes"]), (lp.solve().tree, lp.solve().stats["nodes"]))
        self.assertIsNot(res.tree, res.tree)
        for ranges in (res.rhs_range, res.cost_range):
            with self.assertRaisesRegex(cg.InvalidValueError, "an integer program has no ranges"):
                ranges(0)
        other = lp.copy()
        for name in ("x", "y"):
            other.set_integer(name, False)
        relaxed = other.solve()
        self.assertEqual((relaxed.objective, relaxed.tree, relaxed.stats["nodes"]), (Fraction(15, 2), None, 0))
        with self.assertRaises(cg.InvalidValueError):
            relaxed.verify(lp)
        with self.assertRaises(cg.InvalidValueError):
            res.verify(other)
        self.assertTrue(lp.is_integer("x"))
        z = lp.add_variable(3, upper=1, name="z", integer=True)
        self.assertEqual((lp.is_integer(z), lp.solve(basis=res.basis).objective), (True, 8))
        self.assertFalse(lp.is_integer(lp.add_variable(1)))
        for integers, message in ((["z"], "^integers: unknown variable 'z'$"), ([2], "^integers: unknown variable 2 ")):
            with self.assertRaisesRegex(cg.InvalidValueError, message):
                alg.linear_program(cost, integers=integers)
        with self.assertRaisesRegex(TypeError, "^integers: a variable must be an int or a str, not bool$"):
            alg.linear_program([1], integers=[True])
        with self.assertRaisesRegex(TypeError, "^integers must be a sequence, not dict$"):
            alg.linear_program([1], integers=cast(Any, {0: False}))

    def test_a_limit_leaves_the_best_answer_and_the_bound(self) -> None:
        rng = random.Random(9066)
        weights = [rng.randint(20, 60) for _ in range(14)]
        lp = alg.LinearProgram(
            [w + rng.randint(0, 9) for w in weights],
            [(weights, "<=", sum(weights) // 2)],
            bounds=(0, 1),
            integers=range(14),
            maximize=True,
        )
        res = lp.solve()
        assert res.objective is not None
        nodes, used = res.stats["nodes"], pivots(res)
        self.assertGreater(nodes, 3)
        self.assertEqual(lp.solve(max_nodes=nodes, max_pivots=used).tree, res.tree)
        limits: dict[str, int] = {"max_nodes": nodes - 1, "max_pivots": used - 1}
        for name, limit in limits.items():
            with self.assertRaises(cg.ConvergenceError) as caught:
                lp.solve(**cast(Any, {name: limit}))
            error = pickle.loads(pickle.dumps(caught.exception))
            self.assertEqual(error.args, caught.exception.args)
            self.assertEqual(error.iterations, limit)
            self.assertLessEqual(error.best_objective, res.objective)
            self.assertGreaterEqual(error.bound, res.objective)
            self.assertEqual(
                sum((lp.cost(j) * x for j, x in enumerate(error.best_x)), Fraction(0)), error.best_objective
            )
        with self.assertRaises(cg.ConvergenceError) as caught:
            lp.solve(max_nodes=0)
        self.assertEqual((caught.exception.best_x, caught.exception.bound), (None, None))
        with self.assertRaises(cg.ConvergenceError) as caught:
            alg.linear_program([1], [([1], "<=", 4)], maximize=True, max_pivots=0)
        self.assertEqual((caught.exception.best_objective, caught.exception.bound), (None, None))

    def test_a_search_can_be_stopped(self) -> None:
        # 2x - 2y = 1 has no integers, and without bounds no end of the search.
        lp = alg.LinearProgram([1, 1], [([2, -2], "==", 1)], integers=[0, 1])
        with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.2):
            lp.solve()

    def test_a_changed_pickle_is_refused(self) -> None:
        lp = alg.LinearProgram([5, 4], [([6, 5], "<=", 9)], integers=[0, 1], maximize=True)
        restore, saved = cast(tuple[Any, tuple[Any, ...]], lp.solve().__reduce__())
        self.assertTrue(restore(*saved).verify(lp))
        kind, places, numbers = saved[-1][0]
        self.assertEqual(kind, "branch")
        changed: list[tuple[str, Any, bytes]] = [
            ("leaf", places, numbers),
            (kind, places[:2], numbers),
            (kind, places, b""),
            ("bound", places, numbers),
            ("bound", [], b""),
            ("infeasible", places, numbers),
        ]
        for node in changed:
            with self.subTest(node=node[0]), self.assertRaisesRegex(cg.InvalidValueError, "this is not a saved result"):
                restore(*saved[:-1], [node, *saved[-1][1:]])
        with self.assertRaisesRegex(cg.InvalidValueError, "there is no node 0"):
            restore(*saved[:-1], []).verify(lp)


if __name__ == "__main__":
    unittest.main()
