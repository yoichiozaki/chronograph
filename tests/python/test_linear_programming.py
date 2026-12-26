"""Exact linear programming: the rational arithmetic against Python's ``int`` and ``Fraction``,
the solver against brute-force vertex enumeration (own elimination on ``Fraction``) and, when it
is installed, SciPy's HiGHS (``scipy.optimize.linprog``), and every certificate re-checked here
from its definition.
"""

from __future__ import annotations

import importlib.util
import itertools
import math
import os
import random
import unittest
from collections.abc import Callable, Iterator, Sequence
from fractions import Fraction
from typing import Any, Literal, cast

import chronograph as cg
from chronograph import _native
from chronograph import algorithms as alg

HAVE_SCIPY = importlib.util.find_spec("scipy") is not None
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


class LinearPrograms(unittest.TestCase):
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
            set(res.stats), {"float_pivots", "exact_pivots", "bland_pivots", "factorizations", "basis_repairs"}
        )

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
        if not HAVE_SCIPY:
            if REQUIRE_SCIPY:
                self.fail("scipy is required (CHRONOGRAPH_REQUIRE_SCIPY=1) but not installed")
            self.skipTest("scipy is not installed")
        from scipy.optimize import linprog

        rng = random.Random(10)
        compared = 0
        for _ in range(150):
            n, m = rng.randint(2, 12), rng.randint(1, 12)
            c, rows, bounds, maximize = random_program(rng, n, m)
            res = alg.linear_program(c, rows, bounds=bounds, maximize=maximize)
            check_certificate(res, c, rows, bounds, maximize)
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
                # also primal infeasible (the exact Farkas certificate above settles that).
                continue
            self.assertEqual(res.status, status)
            if status == "optimal":
                assert res.objective is not None
                expected = (-1 if maximize else 1) * highs.fun
                self.assertAlmostEqual(float(res.objective), expected, delta=1e-7 * (1 + abs(expected)))
            compared += 1
        self.assertGreater(compared, 140)

    def test_larger_sparse_program_against_highs(self) -> None:
        # A transportation problem: 12 plants, 30 customers, integral data.
        if not HAVE_SCIPY:
            if REQUIRE_SCIPY:
                self.fail("scipy is required (CHRONOGRAPH_REQUIRE_SCIPY=1) but not installed")
            self.skipTest("scipy is not installed")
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
        dict or number again and again gives the program that independent rows give."""

        class Ratio:
            numerator = 0
            denominator = 1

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
                else:
                    triple[:] = [numbers([coef.get(j, Fraction(0)) for j in range(n)]), relation, rhs]
                yield triple
            triple.clear()
            if buffer is not None:
                buffer.clear()

        rng = random.Random(8)
        buffers: list[Any] = [[], {}, None]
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
            statuses.add(expected.status)
        self.assertEqual(statuses, {"optimal", "infeasible", "unbounded"})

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
        with self.assertRaises(TypeError):
            alg.linear_program([1], [({"a": 1}, "<=", 1)])  # type: ignore[dict-item]
        # Floats are taken exactly, a single pair bounds every variable.
        res = alg.linear_program([1, 1], [([1, 1], ">=", 0.1)], bounds=(0, None))
        self.assertEqual(res.objective, Fraction(0.1))
        empty = alg.linear_program([])
        self.assertEqual((empty.status, empty.objective, empty.x), ("optimal", Fraction(0), []))


if __name__ == "__main__":
    unittest.main()
