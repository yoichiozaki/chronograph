# Exact linear programs and multicommodity flows

`chronograph.algorithms.linear_program` solves linear programs exactly: the answer is made of
rational numbers, not floats, and it comes with a certificate (dual values, Farkas multipliers
or an unbounded ray) that the solver checks in exact arithmetic before it returns.
`multicommodity_flow` builds maximum total, maximum concurrent and minimum-cost multicommodity
flows on it by column generation, with certificates of the same kind. Both live in the Rust core
(`chronograph_core::lp`, `chronograph_core::algorithms::multicommodity_flow`), on its own big
integers and rationals (no dependencies), and are available in Python, where results are
`fractions.Fraction`s, and in [WebAssembly](wasm.md), where rationals are `"p/q"` strings.
What a solver with floats makes of a plan that is impossible by a billionth, and when to take one all
the same: [compared with other tools](alternatives.md#exact-linear-programs).

```python
from fractions import Fraction

import chronograph as cg
from chronograph import algorithms as alg

# maximize 3x + 2y subject to x + y <= 4, x + 3y <= 9, 0 <= x <= 3, y >= 0
lp = alg.linear_program(
    [3, 2], [([1, 1], "<=", 4), ([1, 3], "<=", 9)], bounds=[(0, 3), (0, None)], maximize=True
)
assert lp.status == "optimal" and lp.objective == 11 and lp.x == [3, 1]
assert lp.duals == [2, 0]             # one more unit of the first right-hand side is worth 2
assert lp.reduced_costs == [1, 0]     # x sits at its upper bound, where a unit is worth 1

# Exact where floats are not: 1/4 and 1/2 come out as fractions, and 0.1 is read at its exact
# binary value.
small = alg.linear_program([1, 1], [([3, 1], ">=", 1), ([1, 3], ">=", 1)])
assert small.objective == Fraction(1, 2) and small.x == [Fraction(1, 4), Fraction(1, 4)]
assert alg.linear_program([0.1], [([1], ">=", 3)]).objective == 3 * Fraction(0.1)
```

## Linear programs

`linear_program(objective, constraints=None, *, bounds=None, maximize=False,
float_guidance=True, basis=None, max_pivots=None, integers=None, max_nodes=None)` minimizes `objective · x` (or maximizes it with
`maximize=True`) subject to:

- **`constraints`**: `(coefficients, relation, rhs)` triples. The coefficients are a sequence
  with one entry per variable, or a mapping `{index: value}` for sparse rows, whose keys may be
  NumPy's integers (`np.flatnonzero` finds such positions). The relation is `"<="`, `"=="` or `">="`.
- **`bounds`**: one `(lower, upper)` pair for every variable, a list with one pair per variable, or a
  mapping `{index: (lower, upper)}` for some of them. `None` means no bound. The default, also for
  variables that a mapping leaves out, is `(0, None)`, as in SciPy's `linprog`.
- **`integers`**: the variables that have to be integers, by position or name ([integer programs](#integer-programs)).

Numbers are `int`s of any size (or what Python [takes for one](semantics.md#errors), such as NumPy's
integers), finite `float`s (their exact binary value) or `Fraction`s.
The objective needs one coefficient per variable in order. A mapping as the objective or as the
constraints gives [names](#names). Sets and text are not sequences of coefficients.
Generators serve as well as lists, and other mappings as well as a dict: each row, pair and
coefficient is converted before the next one is asked for, so they may fill one list, dict or number
again and again.

The result is a `LinearProgramResult`:

| Attribute | Optimal | Infeasible | Unbounded |
|---|---|---|---|
| `status` | `"optimal"` | `"infeasible"` | `"unbounded"` |
| `objective` | the optimal value | `None` | `None` |
| `x` | an optimal solution | `[]` | a feasible point |
| `duals` | one dual value (shadow price) per constraint | one Farkas multiplier per constraint | `[]` |
| `reduced_costs` | one per variable | `[]` | `[]` |
| `ray` | `[]` | `[]` | a direction of unbounded improvement |
| `basis` | the basis that the solve ended with, to start from after a [change](#scenarios) | the same | the same |
| `stats` | work counters: `float_pivots`, `exact_pivots`, `bland_pivots`, `factorizations`, `basis_repairs`, `refinements`, `exact_solves` ([what they count](#method)), `nodes` ([of a search](#integer-programs)) | | |
| `tree` | `None`, or for an [integer program](#the-tree) its proof, in place of the duals | the same | `None` |

Every number is a `Fraction`. The lists are new on every access, so changing one never changes the
result; keep one in a variable when a loop reads it. The `Fraction`s of a list are made on the first
access, which takes some time for a program with many variables.

The dual value of a constraint is a price for its right-hand side. A `<=` row has a dual of the
objective's sign when maximizing (nonnegative) and of the opposite sign when minimizing
(nonpositive), and a `>=` row the reverse. A reduced cost is the variable's cost minus the duals'
combination of its column: the price of the variable's active bound, 0 for a variable strictly
between its bounds.

After a small change of a right-hand side or an active bound, the optimum moves by the price times the
change, as long as the same basis stays optimal. In general the price is a bound: no change makes a
maximum grow by more than that, or a minimum fall by more. Where several restrictions meet in one
optimal point, one of them can have the whole price although changing it alone gains nothing, and the
rates up and down differ. So [change the program and solve it again](#scenarios) to know what a change
is worth:

```python
two_limits = alg.LinearProgram([1], [([1], "<=", 1)], bounds=(0, 1), maximize=True)
at_the_corner = two_limits.solve()
assert (at_the_corner.duals, at_the_corner.reduced_costs) == ([0], [1])
two_limits.set_bounds(0, 0, 2)           # the bound has the price 1, but the constraint holds as well
assert two_limits.solve(basis=at_the_corner.basis).objective == at_the_corner.objective == 1
```

### Names

Variables and constraints are positions, counted from 0. They can have names as well: the objective is
then a mapping `{name: cost}` and the constraints are a mapping `{name: (coefficients, relation, rhs)}`,
one of them or both. The order of the mapping gives the positions. Wherever a variable or a constraint
is asked for (the keys of coefficients and `bounds`, `set_cost`, `set_rhs`, `rhs_range` and the others),
its name serves as well as its position.

```python
plants = alg.linear_program(
    {"coal": 3, "gas": 5},
    {"power": ({"coal": 1, "gas": 1}, ">=", 10)},
    bounds={"coal": (0, 4)},
)
assert plants.x == [4, 6]                                  # by position, as without names
named = plants.by_name()
assert named["x"] == {"coal": 4, "gas": 6} and named["duals"] == {"power": 5}
assert named["reduced_costs"] == {"coal": -2, "gas": 0}
```

`by_name()` returns a new dict with `x`, `duals`, `reduced_costs` and `ray`, each from names to
`Fraction`s; what has no name is not in it. Names are part of what a saved result holds.

A name is a `str` and stands for one variable or one constraint: giving it twice is an
`InvalidValueError`, and so is an unknown one. A variable and a constraint may share a name. A name
cannot be changed. `"0"` is a name, `0` a position. One mapping may use both, but not for the same
variable.

### How far a price holds

`rhs_range(constraint)` and `cost_range(variable)` of an optimal result say how far that one number can
move, everything else unchanged, while the basis of the result stays optimal. Both return
`(lower, upper)`, exact `Fraction`s with the ends included, and `None` where there is no end. Within
the range of a right-hand side the duals stay as they are, so the optimum moves by exactly the price
times the change. Within the range of a cost, `x` stays optimal.

```python
assert lp.rhs_range(0) == (3, 5)         # from 3 to 5, a unit of the first right-hand side is worth 2
assert lp.rhs_range(1) == (6, None)      # the second one is not used up
assert lp.cost_range(0) == (2, None)     # x = 3, y = 1 is the best plan from a cost of 2 for x on
assert lp.cost_range(1) == (0, 3)
```

The range belongs to the basis that was found. Where more restrictions meet in the optimal point than
it takes to fix it (a degenerate basis), other bases have the same solution and other ranges: the range
can begin or end at the present value, or be that single point, although the price holds further. So
outside of the range nothing is said, and a change there needs [another solve](#scenarios):

```python
assert at_the_corner.rhs_range(0) == (1, None)   # below 1, this constraint sets the limit
```

The ranges are computed on request, not in every solve, and each call factorizes the basis again. They
are for the program as it was solved, which the result keeps, also when the `LinearProgram` changes
afterwards. A pickled result does not hold its program: give it as the second argument,
`rhs_range(0, program)`. A result that is not optimal has no ranges (`InvalidValueError`), and neither
has one whose basis is not optimal for the program given.

### Certificates

The solver checks the certificate against the program in rational arithmetic before it
returns. A failed check would be a bug in the solver: it is reported as an error, never returned
as an answer. `verify` repeats the check [at any time](#checking-an-answer-again).

| Status | Checked |
|---|---|
| optimal | `x` satisfies the bounds and the constraints; the duals have their signs; a constraint with a nonzero dual is tight (complementary slackness); the reduced costs equal the cost minus the duals' combination, positive only at a lower bound and negative only at an upper bound (when minimizing; the reverse when maximizing); the dual objective equals the objective |
| infeasible | the multipliers `y` have the signs of a minimization's duals; the largest value of `(Aᵀy) · x` over the bounds is below `b · y`, which every point satisfying the constraints would reach |
| unbounded | `x` is feasible; `x + t · ray` stays within the bounds and the constraints for every `t >= 0`; the objective improves along the ray |

An [integer program](#integer-programs) has a tree of such certificates instead: [what is checked](#the-tree).

```python
bad = alg.linear_program([1, 1], [([1, 1], "<=", 1), ([1, 1], ">=", 2)])
assert bad.status == "infeasible" and bad.objective is None and bad.x == []
assert bad.duals == [-1, 1]           # -(x + y) >= -1 and x + y >= 2 add up to 0 >= 1

free = alg.linear_program([-1, 0], [([1, -1], "<=", 1)])
assert free.status == "unbounded" and free.x == [1, 0] and free.ray == [1, 1]
```

### Checking an answer again

`result.verify(program)` checks the certificate against a `LinearProgram`, in exact arithmetic, from
the numbers of the result alone: no basis and nothing else of the solver takes part. It returns `True`,
or raises an `InvalidValueError` that names the first condition that fails. The program may have
changed since, and the result may have been saved: a `LinearProgramResult` can be pickled, with every
digit.

```python
import pickle

plan = alg.LinearProgram([3, 2], [([1, 1], "<=", 4), ([1, 3], "<=", 9)], bounds=[(0, 3), (0, None)], maximize=True)
saved = pickle.dumps(plan.solve())
old = pickle.loads(saved)
assert old.verify(plan) is True

plan.set_rhs(1, 8)                    # this constraint was not tight: the answer still holds
assert old.verify(plan)
plan.set_rhs(0, 5)                    # this one was
try:
    old.verify(plan)
except cg.InvalidValueError as error:
    assert "constraint 0 has a nonzero dual but is not tight" in str(error)
else:
    raise AssertionError
```

`True` is a proof. A rejection is none of the opposite: where several certificates or solutions are
optimal, `x` can still be optimal in the changed program, with other duals. Solve it again to know, from
the [basis](#scenarios) of the old result.

### Method

The method follows Applegate, Cook, Dash and Espinoza, *Exact solutions to linear programming
problems* (2007), the idea behind QSopt_ex, and Gleixner, Steffy and Wolter, *Iterative refinement
for linear programming* (2016), the one behind SoPlex:

1. Every constraint gets a logical variable `s_i = a_i · x` that carries its relation as bounds,
   so the program becomes `A x - s = 0` with bounds on every variable.
2. A floating-point simplex finds a basis. It first multiplies the rows, columns, costs and bounds
   by powers of two that bring the numbers near 1. While a basic variable violates a bound, the
   *dual* method repairs that: steepest-edge prices (Forrest and Goldfarb 1992), a ratio test that
   lets variables with two bounds go from one to the other, and costs that are changed a little at
   random, always in the same way, against ties. From the feasible basis that it ends with, or
   starts with, the *primal* method with devex prices (Harris 1973) minimizes the true costs. The
   basis is a sparse LU factorization (single entries first, then Markowitz pivots with a threshold
   of 0.1) that follows the pivots by Forrest–Tomlin updates and is made anew after 100 of them, and
   solves with few entries touch only what they reach (Gilbert and Peierls 1988).
3. The basis has one exact solution, and that decides: whether it proves that the program is
   optimal, infeasible or unbounded. The systems of the basis are solved by p-adic lifting (Dixon
   1982): a factorization modulo a prime of 62 bits gives the digits of the solution one after the
   other, and fractions with a common denominator are read off them once there are enough to be
   certain. No number of the factorization is longer than a word.
4. If the exact solution contradicts the floating-point one, by something that its tolerances hid,
   the program is moved there: bounds less the values, reduced costs in place of the costs, and both
   magnified until what is wrong is as large as 1. Another floating-point solve goes on from the
   same basis, up to 20 times.
5. Where that gets stuck, the exact simplex continues from the basis, the same methods in rational
   arithmetic with a rational factorization. After 25 consecutive degenerate pivots it switches to
   Bland's rule until the objective moves again, so it terminates on every input (`bland_pivots`
   counts the exact pivots that this rule selected). The dual of Beale's classic example cycles
   without the rule, and a [mutation control](verification.md#mutation-controls) checks that the
   switch is there.
6. The certificate is built from the final basis and checked.

The floating-point simplex only proposes, so it may give up. After `20 (m + n) + 10,000` pivots for
`m` constraints and `n` variables, or `200 (m + n)` if that is less, and as many again for step 4, it
hands over the basis it has. When a number leaves the range of a `float`, a coefficient above
`1.8e308` or a product of smaller ones, its basis means nothing and is dropped. A singular basis is
repaired by swapping in logical variables. `refinements` counts the further floating-point solves of
step 4, `exact_solves` the runs of the exact simplex (0 or 1 for a linear program), and `exact_pivots`
the pivots in it. So an answer with `exact_solves == 0` came from the floating-point basis alone, and
`exact_pivots == 0` does not say that.
The exact simplex can finish at initialization without a pivot, for example by putting a bounded
variable at its upper bound in a maximization with no constraints and a cost of `2**1024`.
There were exact pivots for none of the measured programs and for one of the 5,000 random ones
[compared with HiGHS](performance.md#exact-linear-programs-and-multicommodity-flows-05).

`float_guidance=False` skips steps 2 to 4 and runs the exact simplex from the given basis, or from
the one of the logical variables. The status and the optimal value are the same; when the optimum is
not unique, `x` and the duals can be another optimal solution. Either way the result is
deterministic: ties are broken by index, the random changes come from a fixed seed, and nothing
depends on hashing or threads.

The arithmetic is `chronograph_core::BigInt`, a signed integer stored inline when it fits 64
bits and otherwise as 32-bit limbs (schoolbook multiplication, Knuth's algorithm D for
division, Lehmer's algorithm finished by Stein's binary algorithm for the gcd), and
`chronograph_core::Rational`, a fraction in lowest terms with fast paths for 64- and 128-bit
values. Python integers cross the boundary as bytes, so they are not subject to Python's
4,300-digit conversion limit. That limit still applies to `str(result.objective)`; the `repr` of a
result gives the size of a number of more than 256 bits, not its digits.

### A budget of pivots

`max_pivots` limits the pivots of a call, floating-point and exact ones together (`float_pivots +
exact_pivots`). A call that needs more ends with a `ConvergenceError`, whose `iterations` is the limit,
and returns no unproved answer. By default there is no limit. With 0, any answer that needs no pivot
is possible: the first basis may already be optimal, an improving ray may have no blocking bound, or a
row may be impossible. The number of pivots is the same on every machine, unlike a time: to limit
that, see [stopping long calls](python-api.md#stopping-long-calls). For an [integer program](#limits) it limits
the pivots of the whole search.

```python
try:
    alg.linear_program([3, 2], [([1, 1], "<=", 4), ([1, 3], "<=", 9)], maximize=True, max_pivots=0)
except cg.ConvergenceError as error:
    assert error.iterations == 0
else:
    raise AssertionError
```

`LinearProgram.solve` has the same parameter. For `multicommodity_flow` it is one budget for all rounds
of the column generation.

## Scenarios

A study solves one program many times: with another capacity, another price, a lane closed. A
`LinearProgram` takes the arguments of `linear_program`, can be changed, and solves again from the
basis of an earlier result. After a small change that basis is a few pivots away from an optimal
one, or still optimal.

```python
# Two plants (40 and 50 units) serve three customers (20, 30 and 25) at these costs per unit.
lanes = alg.LinearProgram([4, 6, 9, 5, 3, 7])          # plant 0 to each customer, then plant 1
for plant, supply in enumerate([40, 50]):
    lanes.add_constraint({3 * plant + c: 1 for c in range(3)}, "<=", supply)
for customer, demand in enumerate([20, 30, 25]):
    lanes.add_constraint({customer: 1, 3 + customer: 1}, ">=", demand)
today = lanes.solve()
assert today.objective == 355 and today.duals[1] == -2  # a unit of plant 1 saves 2

# What if plant 1 lost some of its capacity?
costs = {}
for lost in (10, 15, 20):
    lanes.set_rhs(1, 50 - lost)
    costs[lost] = lanes.solve(basis=today.basis).objective
assert costs == {10: 375, 15: 385, 20: None}            # 70 units cannot serve 75
```

| Member | |
|---|---|
| `LinearProgram(objective, constraints=None, *, bounds=None, maximize=False, integers=None)` | the program, described as for `linear_program` |
| `set_cost(variable, cost)`, `set_bounds(variable, lower, upper)`, `set_rhs(constraint, rhs)` | change numbers of it, by position or [name](#names) |
| `set_integer(variable, integer)` | say whether a variable has to be an [integer](#integer-programs) |
| `add_variable(cost, lower=0, upper=None, *, name=None, integer=False)`, `add_constraint(coefficients, relation, rhs, *, name=None)` | extend it and return the position of what is new |
| `solve(*, basis=None, float_guidance=True, max_pivots=None, max_nodes=None)` | a `LinearProgramResult` for the program as it is now |
| `cost(variable)`, `bounds(variable)`, `is_integer(variable)`, `constraint(constraint)`, `variable_count`, `constraint_count`, `variable_names`, `constraint_names`, `maximize` | read it; `constraint` gives the coefficients by position |
| `copy()` | an independent program with the same contents, in constant time |

Variables and constraints are numbered from 0 in the order in which they were given. A change that
is refused changes nothing. The function takes a `basis` too, for programs that are built anew each
time.

**The answer does not depend on the basis.** The status and the optimal value are those of a solve
from scratch, and the certificate is checked in the same way, against the program at hand. Where
several solutions are optimal, `x` and the duals can be those of another one than without a basis;
they are a function of the program, the basis and `float_guidance`, and of nothing else. A basis
that does not fit costs time, never correctness:

- One with fewer variables or constraints than the program is taken for one from before they were
  added: the new variables start at a bound, the new constraints as basic.
- One with more belongs to another program and is an `InvalidValueError`.
- In one of the right size, what does not fit is repaired: too many or too few basic members,
  columns that depend on each other (counted in `basis_repairs`), a variable at a bound that it does
  not have.

**A basis is a value.** `LinearProgramBasis(variables, constraints)` holds one letter for every
variable and every constraint and no numbers. It is immutable, compares and hashes by its letters,
and can be pickled, so it can be stored with a scenario or sent to another process.

| Letter | Variable | Constraint |
|---|---|---|
| `B` | basic: its value follows from the others | basic: its left-hand side follows from the others |
| `L` | at its lower bound | `>=` and `==`: at the right-hand side |
| `U` | at its upper bound | `<=` and `==`: at the right-hand side |
| `F` | at zero, for a variable without bounds | |

```python
assert today.basis == alg.LinearProgramBasis("BLBLBB", "BULLL")
```

## Integer programs

Vehicles, pallets and roads that are open or closed come in whole numbers. `integers` lists the variables,
by position or [name](#names), that have to be integers. The others stay continuous. The answer is the
optimum among these points, exactly, or `"infeasible"` or `"unbounded"`:

```python
# maximize 5x + 4y subject to 6x + 5y <= 9
cargo = [([6, 5], "<=", 9)]
assert alg.linear_program([5, 4], cargo, maximize=True).objective == Fraction(15, 2)   # x = 3/2
whole = alg.linear_program([5, 4], cargo, integers=[0, 1], maximize=True)
assert (whole.objective, whole.x) == (5, [1, 0])
```

Which roads should be opened, at a fixed cost each, so that all demands can be routed? One integer
variable between 0 and 1 for each road, and a flow through the open ones for each demand:

```python
roads = cg.from_edges(
    [
        ("mill", "a", 6, {"cost": 40}), ("mill", "b", 9, {"cost": 60}), ("a", "b", 4, {"cost": 10}),
        ("a", "farm", 5, {"cost": 30}), ("b", "farm", 5, {"cost": 25}), ("b", "port", 6, {"cost": 35}),
        ("farm", "port", 4, {"cost": 15}),
    ],
    directed=False,
)
demands = {("mill", "farm"): 3, ("mill", "port"): 4}

network = alg.LinearProgram([])
is_open, sent = {}, {}
for u, v, capacity, attrs in roads.edges(data=True):
    is_open[u, v] = network.add_variable(attrs["cost"], upper=1, integer=True)
    both_ways = [(demand, arc) for demand in demands for arc in ((u, v), (v, u))]
    sent |= {key: network.add_variable(0) for key in both_ways}
    # Nothing goes through a closed road, and no more than its capacity through an open one.
    network.add_constraint({is_open[u, v]: -capacity} | {sent[key]: 1 for key in both_ways}, "<=", 0)
for (source, sink), amount in demands.items():
    for node in roads.nodes():
        balance = {}
        for other, _ in roads.neighbors(node):
            balance[sent[(source, sink), (node, other)]] = 1
            balance[sent[(source, sink), (other, node)]] = -1
        network.add_constraint(balance, "==", amount * ((node == source) - (node == sink)))

cheapest = network.solve()
opened = {road for road, variable in is_open.items() if cheapest.x[variable] == 1}
assert cheapest.objective == 120 and opened == {("b", "mill"), ("b", "farm"), ("b", "port")}
assert cheapest.verify(network)
```

Without the condition, the same program opens parts of roads, for 85. That is a bound, but not a plan.

The condition is part of a `LinearProgram`: `integers=` of the constructor, `add_variable(...,
integer=True)`, `set_integer(variable, integer)` and `is_integer(variable)`. The bounds of an integer
variable can be fractions; they count as the integers within.

**What is different in the result.** An optimum has no dual values and no ranges, because it belongs to no
basis: `duals` and `reduced_costs` are empty, and `rhs_range` and `cost_range` raise an
`InvalidValueError`. The proof is `tree` instead, below. `basis` is that of the program without the
condition, from which a later solve starts well. The counters of `stats` are sums, and `nodes` is the
number of linear programs that were solved (0 without integer variables).

### The search

It is branch and bound (Land and Doig 1960) on the exact solver. The program without the condition gives a
bound. Where a variable is a fraction in its optimum, one part of the search gets `x <= k` and the other
`x >= k + 1`, and each starts from the basis of the program that it comes from. Nothing depends on time or
threads, so the same program has the same answer and the same counts everywhere:

- The next part is the one with the best bound, among equal ones the newest, and there the one with
  `x >= k + 1` first.
- The variable is the one that is farthest from an integer, among equal ones the first.
- The only heuristic is rounding: each fraction goes to the side where fewer constraints stand in the way,
  or to the nearest integer. The point counts if it fulfils every constraint exactly.

There are no cutting planes and no presolve.

**Unbounded programs.** If the program without the condition is unbounded, the numbers of the program being
rational, the integer program is unbounded too, or it has no point at all. A second search, without the
objective, finds out: `"unbounded"` with a feasible point in `x` and a `ray` that keeps the integers, or
`"infeasible"` with a tree. A search over integer variables without bounds need not end: nothing divides
`2x - 2y == 1` into parts that are all empty. Give bounds if you know some, and otherwise a limit or a
[time](python-api.md#stopping-long-calls).

### Limits

`max_nodes` limits the linear programs of a search, and [`max_pivots`](#a-budget-of-pivots) the pivots of all
of them together. By default there is no limit. A call that needs more ends with a `ConvergenceError` that says
how far it came: `best_objective` and `best_x` for the best point so far, and `bound`, which no point can
beat. Each is `None` if there is none yet. `iterations` is the limit.

```python
try:
    alg.linear_program([5, 4], cargo, integers=[0, 1], maximize=True, max_nodes=1)
except cg.ConvergenceError as error:
    assert (error.best_objective, error.best_x) == (5, [1, 0])
    assert error.bound == Fraction(15, 2)
else:
    raise AssertionError
```

The optimum is between the two. Here it is a whole number, because the costs are, so it is at most 7.

### The tree

`tree` is the proof, a list of `dict`s that starts with the root. It is `None` without integer variables and
for an unbounded program. Each node stands for a part of the points, the root for all of them:

| `kind` | Keys | Says |
|---|---|---|
| `"branch"` | `variable`, `at`, `children` | the points with `x[variable] <= at` are those of the first child, those with `x[variable] >= at + 1` those of the second one; the children are positions in the list, behind their parent |
| `"bound"` | `bound`, `duals` | no point of this part is better than `bound`, by these dual values |
| `"infeasible"` | `duals` | this part is empty, by these [Farkas multipliers](#certificates) |

`duals` is `{constraint: multiplier}` without zeros.

```python
assert whole.tree[0] == {"kind": "branch", "variable": 0, "at": 1, "children": [1, 8]}
assert whole.tree[8] == {"kind": "infeasible", "duals": {0: Fraction(-1, 6)}}   # 6x + 5y <= 9 and x >= 2
assert {node["kind"] for node in whole.tree} == {"branch", "bound", "infeasible"}
assert all(node["bound"] <= whole.objective for node in whole.tree if node["kind"] == "bound")
```

`verify` checks it [without the solver](#checking-an-answer-again), as every call does before it returns: the answer
is feasible and has its integers; each node but the root is the child of one branch, so the leaves cover all
points; and in each leaf the multipliers prove, over the bounds that the branches above leave, that
the part is empty or its bound no better than the answer.

The tree has at most `max(1, stats["nodes"])` nodes. What lies below a node whose own bound is enough
is left out. Each node keeps only the nonzero multipliers, at most one per constraint, and no solution.
If rounding the bounds inward leaves no integer, the root alone proves infeasibility without solving
even one relaxation:

```python
half = Fraction(1, 2)
empty = alg.linear_program([0], bounds=(half, half), integers=[0], max_nodes=0)
assert empty.status == "infeasible" and empty.stats["nodes"] == 0
assert empty.tree == [{"kind": "infeasible", "duals": {}}]
```

### Where it ends

This is for dozens of integer variables, not for thousands. The number of nodes can double with every
variable, and what decides is the program, not only its size:

| Program | Integer variables | Nodes |
|---|---|---|
| three random capacities on a choice of items | 40 | 265 to 521 (five programs) |
| the same | 120 | 1,431 and 1,455 |
| roads to open from one source on a 4 × 4 grid | 24 | 3,653 |
| the same on a 5 × 5 grid | 40 | not done after 20,000 |
| `2x₁ + … + 2xₙ == n` with `n` odd, no solution | 9, 13, 17 | 503, 6,863, 97,239 |

Fixed costs are hard where the capacity of a road is much larger than what goes through it: a small part of
the road is then enough for the linear program, and its bound is weak. Give each road the smallest
capacity that is right. SCIP and HiGHS have presolve, cutting planes and heuristics, solve programs with
thousands of integer variables, and are the tools for these. They answer within tolerances (SCIP has an
exact mode as well). A plan of theirs can be checked here: fix the integer variables with
`set_bounds`, and `solve` says exactly whether the rest works.

## Multicommodity flows

`multicommodity_flow(snapshot, commodities, *, objective="max_total", cost="cost", max_pivots=None,
start=None)` routes several commodities through the same capacities: the edge weights. An undirected edge's
capacity is shared by both directions, and every edge's by all commodities. `commodities` lists
`(source, sink)` or `(source, sink, demand)` tuples (from a generator too, as above).

| `objective` | Optimizes | Demands |
|---|---|---|
| `"max_total"` | the largest total flow, each commodity at most its demand | optional (no bound without one) |
| `"max_concurrent"` | the largest `λ` such that `λ` times every demand can be routed at once | required; at least one positive |
| `"min_cost"` | every demand routed in full at the least total cost; unit costs from the edge attribute `cost` (an `int` or finite `float`, nonnegative; 0 where absent) | required; `status` is `"infeasible"` when they cannot all be routed |

The result is a `MulticommodityFlowResult`:

- `objective`, `status`, `value` (the total flow, `λ` or the total cost; `None` if
  infeasible);
- `routed`: the flow per commodity. With `"max_concurrent"` that is at least `value` times its demand
  and can be more, for example if another commodity has no path at all and `value` is 0;
- `flows`: per commodity, `{(u, v): flow}` on the edges it uses, in the direction it runs;
- `lengths`, `potentials`: the certificate, edge lengths (positive ones only, `u <= v` for
  undirected edges) and one potential per commodity;
- `bound`: what the certificate proves, equal to `value` when optimal;
- `stats`: `rounds`, `exact_rounds`, `columns` (paths generated or taken from `start`),
  `start_columns` (those of them from [`start`](#a-flow-from-an-earlier-result)), `rows` (of the final master
  problem), `float_pivots`, `exact_pivots`, `refinements` and `exact_solves`, the last four
  [as for a linear program](#method), added up over the rounds.

As for linear programs, the lists and dicts are new on every access.

```python
g = cg.Graph(directed=False)
g.add_nodes(["a", "b", "c", "d"])
g.add_edges([("a", "b", 2), ("b", "c", 3), ("c", "d", 2), ("a", "d", 1)])
ring = g.commit("ring")

# Five units of demand cross the edges b-c and a-d, of capacity 4 together.
both = alg.multicommodity_flow(ring, [("a", "c", 3), ("b", "d", 2)], objective="max_concurrent")
assert both.value == Fraction(4, 5) and both.routed == [Fraction(12, 5), Fraction(8, 5)]
assert both.lengths == {("a", "d"): Fraction(1, 5), ("b", "c"): Fraction(1, 5)}
assert both.bound == 1 * Fraction(1, 5) + 3 * Fraction(1, 5) == both.value

assert alg.multicommodity_flow(ring, [("a", "c"), ("b", "d")]).value == 4
# One commodity is a maximum flow.
assert alg.multicommodity_flow(ring, [("a", "c")]).value == alg.maximum_flow_value(ring, "a", "c")

for u, v, cost in [("a", "b", 1), ("b", "c", 1), ("c", "d", 1), ("a", "d", 4)]:
    g.update_edge_attrs(u, v, {"cost": cost})
priced = g.commit("costs")
cheap = alg.multicommodity_flow(priced, [("a", "c", 2), ("b", "d", 2)], objective="min_cost")
assert cheap.status == "optimal" and cheap.value == cheap.bound == 11
over = alg.multicommodity_flow(priced, [("a", "c", 3), ("b", "d", 3)], objective="min_cost")
assert over.status == "infeasible" and over.value is None and over.bound > 0
```

### Certificates

Use only edges of positive capacity for the certificate. Write `dist(k)` for the shortest
distance from the source to the sink of commodity `k` on those edges under
the lengths (plus the unit costs for `"min_cost"`), `c_e` for the capacities and `d_k` for the
demands. The certificate satisfies:

| Objective | Conditions | `bound` |
|---|---|---|
| max total | `dist(k) + potential_k >= 1` and `potential_k >= 0` (0 without a demand) | `Σ c_e length_e + Σ d_k potential_k` |
| max concurrent | `dist(k) >= potential_k >= 0` and `Σ d_k potential_k >= 1` | `Σ c_e length_e` |
| min cost | `dist(k) >= potential_k` | `Σ d_k potential_k - Σ c_e length_e` |
| min cost, infeasible | `dist(k) >= potential_k` without the costs | `Σ d_k potential_k - Σ c_e length_e > 0` |

By weak duality, the bound limits every feasible flow: from above when maximizing, from below
for costs. Every result is checked, flows and certificate, with the check's own shortest-path
searches before it is returned; [`verify`](#is-the-plan-still-optimal) repeats that. An edge with a positive
length is saturated in every optimal flow (complementary slackness). On an edge of positive
capacity, one more unit raises a maximum by at most its length (zero if not listed).
For an edge of capacity zero, solve again after reopening it: even an unlisted edge can be
the only route from source to sink.
The [Resilience Lab](resilience-lab.md#product-families) reads its bottlenecks this way.

### Is the plan still optimal?

`result.verify(snapshot, commodities)` checks a result against a snapshot and commodities, with loops of
its own in exact arithmetic and nothing of the solver. It returns `True`, or raises an `InvalidValueError`
that names the first condition that fails. The snapshot may be another version of the graph than the one
the result is from, and the result may have been saved (a `MulticommodityFlowResult` can be pickled).
Its objective, and for `"min_cost"` the name of the cost attribute, are part of the result.

```python
demands = [("a", "c", 2), ("b", "d", 2)]
last_week = pickle.loads(pickle.dumps(cheap))
assert last_week.verify(priced, demands) is True

def reopened(cost):
    road = priced.branch()
    road.add_edge("b", "d", 4)
    road.update_edge_attrs("b", "d", {"cost": cost})
    return road.commit(f"b-d is open again, at {cost}")

assert last_week.verify(reopened(6), demands)     # the road is no better than what is in use
try:
    last_week.verify(reopened(1), demands)
except cg.InvalidValueError as error:             # it is: the plan can be improved
    assert "commodity 0: its potential violates the dual conditions" in str(error)
else:
    raise AssertionError
```

The flows are checked first: capacities, conservation at every node, demands, and the value. If the error
is about a potential, a length or the bound, the flow is feasible in this version, but the certificate
does not prove that it is the best; another one still might, so solve again to know. An edge that the
certificate does not list, such as a new one, has the length 0. For an infeasible problem, `True` means
that the demands cannot be routed in this version either. A commodity whose source or sink is missing
from the snapshot is a `NodeNotFoundError`.

### A flow from an earlier result

A study that closes one road after the other solves nearly the same problem each time. `start` takes an
earlier `MulticommodityFlowResult`, whose paths are then the first ones, as far as the new version still
has them:

```python
road = ring.branch()
road.remove_edge("a", "d")
closed = road.commit("a-d is closed")
pairs = [("a", "c", 3), ("b", "d", 2)]
after = alg.multicommodity_flow(closed, pairs, objective="max_concurrent", start=both)
assert after.value == Fraction(3, 5) and after.verify(closed, pairs)
assert after.stats["start_columns"] == 2
assert alg.multicommodity_flow(closed, pairs, objective="max_concurrent").value == after.value
```

The search goes on from there as it does without a start, and the certificate is checked in the same
way. So the start can be the result for any graph, commodities and objective: `status` and `value` do
not depend on it, and one that does not fit costs time only. Where several flows are optimal, which of
them comes out may depend on it, and so may the certificate. A path serves every commodity that has its
source and its sink.

### Method

Path-based column generation (Ford and Fulkerson, 1958) on the exact solver:

1. The restricted master problem has a row per commodity with a constraint, a row per edge that some
   generated path uses, and a column per path. The first paths are the best ones that the commodities
   have without each other. Where these do not fit the capacities together, the multiplicative-weights
   method (Plotkin, Shmoys and Tardos 1995; Garg and Könemann 2007) finds more: in up to 15 passes (30
   for `"min_cost"`), every commodity sends its demand along the path that is cheapest at the moment,
   and every use of an edge raises its price by the share of the capacity that it takes. That solves
   the problem nearly, so the prices of the first master problem are nearly the final ones. With a
   [`start`](#a-flow-from-an-earlier-result), the paths that carry the earlier flow take the place of
   these passes, and a commodity without one gets its best path. The passes run all the same if no
   commodity has such a path, or for `"max_concurrent"` if more than an eighth of them have none.
2. Pricing runs one Dijkstra search per distinct source under the master problem's dual edge
   prices (plus the unit costs for `"min_cost"`). For each commodity with a negative reduced
   cost path, it adds one shortest such path, breaking ties by the fewest edges. Other improving
   paths may enter in later rounds.
3. Rounds use the floating-point simplex, which keeps its basis and its factorization from one to the
   next, while it finds paths. Then the last basis is proved, or corrected, as above, and priced again
   with its exact duals: shortest paths on integers scaled by the common denominator of the lengths.
   The process stops only when no path of any commodity has a negative reduced cost in exact
   arithmetic.
4. For `"min_cost"`, artificial columns take what the paths do not route. They cost ten times as much
   as the dearest path at first, which usually empties them within a few rounds. Otherwise their flow
   is minimized on its own (phase 1): a positive minimum means that the demands cannot be routed, and
   its duals give the infeasibility certificate.

Self-loops and edges of capacity 0 carry nothing. Multigraphs are read through their projection
(one edge per connected pair, with the smallest parallel weight), like the rest of the
[library](library.md#conventions); `"min_cost"` raises `InvalidValueError` on a multigraph
because its costs are edge attributes.

## Errors

- `LimitExceededError` for more than 2³¹ variables, more than 2³¹ constraints or more than 2³² − 1
  nonzero coefficients. The same holds for the master problem of a multicommodity flow, whose
  variables are the generated paths and `λ`, or one more per commodity for `"min_cost"`. Also for more
  than 2³² − 1 arcs in a flow network (each undirected edge of positive capacity counts twice;
  self-loops and zero capacities do not count).
- `TypeError` for an argument of the wrong type, for example a constraint that is not a
  triple, or a `bool` or `str` given as a number.
- `InvalidValueError` for:
  - an invalid number: `NaN`, an infinity, a lower bound above its upper bound;
  - a constraint of the wrong length, an unknown variable or constraint, by position or by name, an
    unknown relation or objective;
  - a name that is there already, and a variable that one mapping has by position and by name;
  - a range of a result that is not optimal, or of an integer program, or for a program for which its basis is not;
  - a basis with more variables or constraints than the program, or with another letter;
  - a commodity whose source is its sink, a negative demand, or a missing demand where the
    objective needs one;
  - a concurrent problem without a positive demand;
  - an invalid `cost` attribute, or `"min_cost"` on a multigraph.
- `NodeNotFoundError` for an unknown commodity endpoint.
- `LimitExceededError` for the number of a variable or constraint, as an argument of its own, that is
  negative or beyond 64 bits. In a mapping of coefficients, such a number is an unknown variable
  (`InvalidValueError`), and so it is in `integers`. `max_pivots` and `max_nodes` must be below 2³².
- `ConvergenceError` if the call needs more than [`max_pivots`](#a-budget-of-pivots) pivots or, for an
  integer program, more than [`max_nodes`](#limits) nodes.
- `InvalidValueError` from `verify` for a certificate that does not hold.

Both functions and `LinearProgram.solve` release the GIL while they work, and a program that takes too
long can be [stopped](python-api.md#stopping-long-calls). Threads may share a `LinearProgram`: its calls
are serialized, and a solve works on the program as it was when it was called.

## Rust and WebAssembly

```rust
use chronograph_core::{Graph, Rational};
use chronograph_core::algorithms::{Commodity, FlowObjective, multicommodity_flow};
use chronograph_core::lp::{LinearProgram, LpOptions, LpStatus, Relation};

let r = |v: i64| Rational::from(v);
let mut lp = LinearProgram::maximize();
let x = lp.add_variable(r(3), Some(r(0)), Some(r(3)))?;
let y = lp.add_variable(r(2), Some(r(0)), None)?;
lp.add_constraint([(x, r(1)), (y, r(1))], Relation::LessEqual, r(4))?;
let s = lp.solve()?;                       // solve_with(LpOptions) to change the options
assert_eq!(s.status(), LpStatus::Optimal);
assert_eq!(s.objective(), Some(&r(11)));
s.verify(&lp)?;                            // the certificate holds

lp.set_rhs(0, r(5))?;                      // set_cost and set_bounds likewise
let t = lp.solve_from(s.basis(), LpOptions::new())?;
assert_eq!(t.objective(), Some(&r(13)));

let mut g = Graph::undirected();
g.add_nodes(["a", "b", "c", "d"])?;
g.add_edges([("a", "b", 2), ("b", "c", 3), ("c", "d", 2), ("a", "d", 1)])?;
let ring = g.commit("ring");
let pair = [Commodity::new("a", "c", Some(r(3))), Commodity::new("b", "d", Some(r(2)))];
let both = multicommodity_flow(&ring, &pair, FlowObjective::MaxConcurrent)?;
assert_eq!(both.value(), Some(&"4/5".parse()?));
both.verify(&ring, &pair)?;                // here or in another version
```

The Rust types are `lp::{LinearProgram, Goal, Relation, LpOptions, LpStatus, LpStats,
LpSolution, LpNode, LpUnfinished, LpParts, LpBasis, BasisState}` and `algorithms::{multicommodity_flow,
multicommodity_flow_with, multicommodity_flow_from, Commodity, FlowObjective, FlowOptions, MulticommodityFlow, FlowParts,
MulticommodityStats, RationalEdge}`, with `BigInt` and `Rational` at the crate root. `max_pivots` is
`LpOptions::with_max_pivots` and `FlowOptions::with_max_pivots`, `max_nodes` is `LpOptions::with_max_nodes`. `set_integer`
makes a variable an integer, `LpSolution::tree` has the proof, and `Error::IntegerProgramUnfinished` what a
limit leaves. `into_parts` and `from_parts` of
both results are for saving them; `verify` tells whether what was loaded holds. Names come from
`add_named_variable` and `add_named_constraint`; `variable_named` and `constraint_named` find the
position, which everything else takes. `LpSolution::rhs_range` and `cost_range` get the program and
the position, and `multicommodity_flow_from` gets the earlier flow. In WebAssembly, `linear_program` is an
[operation](wasm.md#operations) and `multicommodity_flow` a
[library function](wasm.md#algorithms-and-generators). Their rationals are
[`"p/q"` strings](wasm.md#protocol). `lp_create` keeps a program in the session, `lp_update` changes
it and `lp_solve` solves it, from a basis if the request has one:

```js
const { program } = cg.call("lp_create", {
  objective: [3, 2],
  constraints: [[[1, 1], "<=", 4], [{ 0: 1, 1: 3 }, "<=", 9]],
  bounds: [[0, 3], [0, null]],
  maximize: true,
});
const today = cg.call("lp_solve", { program });       // objective "11/1", basis {variables: "UB", ...}
cg.call("lp_update", { program, rhs: { 0: 5 } });     // costs, bounds, integers, add_variables, add_constraints
const then = cg.call("lp_solve", { program, basis: today.basis });     // objective "13/1"
cg.release([], [], [program]);
```

[Names](#names) are the keys of objects there, too, and the request says which
[ranges](#how-far-a-price-holds) the answer has:

```js
const plan = cg.call("linear_program", {
  objective: { coal: 3, gas: 5 },
  constraints: { power: [{ coal: 1, gas: 1 }, ">=", 10] },
  bounds: { coal: [0, 4] },
  rhs_ranges: ["power"],
  cost_ranges: ["gas"],
});
plan.by_name.x;       // { coal: "4/1", gas: "6/1" }
plan.rhs_ranges;      // [["4/1", null]]
plan.cost_ranges;     // [["3/1", null]]
```

## Cost

The floating-point simplex takes about as many pivots as HiGHS, and an exact solution about as long as
a floating-point one from HiGHS: 15 ms for a random program with 1,000 variables and 500 constraints,
whose values are fractions with denominators of 51 digits, and 0.2 s for a transportation problem with
120,000 variables. The exact part solves two systems with the final basis and checks the certificate, so
its cost grows with the size of the numbers involved. The basis of an earlier solve saves the pivots, not
that part: after one change, a solve from it takes between a third and two thirds of the time.

A multicommodity flow solves one master problem per round; the rounds and the size of the master
problem are in `stats`. The largest concurrent flow of 100 commodities on a 30 × 30 grid takes 0.2 s,
and that of 300 commodities on a 50 × 50 grid some seconds
([performance](performance.md#exact-linear-programs-and-multicommodity-flows-05)).

The solver has no presolve and no interior-point method. For integer variables see [where it ends](#where-it-ends).

## Verification

- **Arithmetic.** `BigInt` and `Rational` against `u128` arithmetic in Rust, including the
  rare add-back step of long division (found by simulating algorithm D), the gcd against Euclid's
  algorithm with one division per step, and all of it against Python's `int` and `Fraction` through a
  test hook.
- **Exact solutions of a basis.** The lifted solutions of 900 random bases against a factorization in
  rational numbers, with coefficients of up to 100 bits; and every claim about 600 more bases, true or
  false, against the exact simplex: only true ones are proved.
- **Linear programs.** 400 random programs (Rust) and 120 more (Python) against an
  enumeration of every vertex; Beale's example and its dual; Klee–Minty cubes; assignment problems;
  infeasible and unbounded programs. 150 random programs keep their optimum in other units
  (variables and rows multiplied by powers of two up to `2**1200`), with and without guidance. A
  shortest path on a 25 × 25 grid, a program in which nearly every pivot is degenerate, against
  Bellman and Ford's method, without an exact pivot. 80 programs of up to 40 variables and
  constraints, and transportation problems whose units differ by `2**60` or whose costs differ by
  less than a float shows, against the exact simplex, which their guided solves do not need. In
  Python, 230 random programs and a 360-variable transportation problem against SciPy's HiGHS
  (CPython 3.13, where SciPy is pinned; skipped elsewhere). A certificate is accepted for another
  program only where the answer is the same, by enumeration: 3,200 programs that differ in one or two
  places from the one that it was made for. `scripts/bench_linear_programs.py` compares any number of
  random programs with HiGHS, and checks the certificate in Python where the two disagree.
- **Scenarios.** Random programs through 600 rounds of changes in Rust and 160 in Python, each solved
  from the basis of the round before, against an enumeration of every vertex, and 200 larger ones
  against HiGHS. Bases of random letters, of dependent columns and of the wrong size give the right
  answer or are refused. One change to a transportation problem takes less than a quarter of the
  pivots of a solve from scratch, and no change takes none.
- **Integer programs.** Random programs with bounded integers, equalities and free continuous variables beside
  them against every choice of the integers, in Rust and 400 in Python, and every tree checked again there from
  its definition; 60 programs of 6 to 12 variables against HiGHS (`milp`). Knapsacks and fixed charges with known
  answers, infeasible and unbounded programs, trees with one number changed, which are refused, and
  budgets of exactly the nodes and pivots of a search and of one less.
- **Ranges.** On random programs, every right-hand side and every cost is moved to both ends of its range
  and just beyond, and the program solved there from scratch, in exact arithmetic: within the range, the
  optimum is what the price or the plan says; beyond an end, the basis is no longer optimal.
- **Flows with a start.** Against those without one, on versions with closed roads and with starts that
  belong to other problems: the same value, and a certificate that `verify` accepts.
- **Multicommodity flows.** One commodity against `maximum_flow_value` (Dinic) and the
  incremental `max_flow` on random graphs (150 cases in Rust, 80 in Python). The path
  formulation against the arc formulation solved as a plain linear program (240 cases in Rust,
  90 in Python), against an enumeration of the vertices of the path formulation over all simple
  paths (tiny graphs: at least 200 compared), and against HiGHS (60 cases). A 12 × 12 grid with 30
  commodities, in three units and with costs that no float holds exactly, with a limit on the rounds
  and pivots. Demands that fit the capacities, or do not, by one part in 10¹⁹. The tests check every
  certificate again with their own Bellman–Ford searches on exact rationals, and it is accepted for
  another problem, with a different capacity, cost or demand, only where the answer is the same.
- **Checks from outside.** Answers whose numbers were changed one at a time are rejected with the name
  of the condition, and saved ones are accepted. Whether a flow stays proved after changes of the graph is
  compared with a solve of the new version: what is accepted has its optimal value. Infeasible problems,
  demands of zero and undirected edges used in both directions are among them.
- **Limits.** The conversions of sizes are tested at their boundaries on numbers, without allocating
  anything of that size. A budget of exactly the pivots of a solve changes nothing, and one less ends it.
- **Mutation controls.** Six deliberate bugs, each caught by a named test: no switch to
  Bland's rule, a floating-point basis that counts as optimal whatever its exact reduced costs are, a
  lifted solution that is taken before it is certain, the duals of the last basis reported as Farkas
  multipliers, pricing without the edge prices, and long division without its add-back step
  ([verification](verification.md#mutation-controls)).
