# Exact linear programs and multicommodity flows

`chronograph.algorithms.linear_program` solves linear programs exactly: the answer is made of
rational numbers, not floats, and it comes with a certificate (dual values, Farkas multipliers
or an unbounded ray) that the solver checks in exact arithmetic before it returns.
`multicommodity_flow` builds maximum total, maximum concurrent and minimum-cost multicommodity
flows on it by column generation, with certificates of the same kind. Both live in the Rust core
(`chronograph_core::lp`, `chronograph_core::algorithms::multicommodity_flow`), on its own big
integers and rationals (no dependencies), and are available in Python, where results are
`fractions.Fraction`s, and in [WebAssembly](wasm.md), where rationals are `"p/q"` strings.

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
float_guidance=True, basis=None)` minimizes `objective · x` (or maximizes it with
`maximize=True`) subject to:

- **`constraints`**: `(coefficients, relation, rhs)` triples. The coefficients are a sequence
  with one entry per variable, or a mapping `{index: value}` for sparse rows. The relation is
  `"<="`, `"=="` or `">="`.
- **`bounds`**: one `(lower, upper)` pair for every variable, or a list with one pair per
  variable. `None` means no bound. The default is `(0, None)`, as in SciPy's `linprog`.

Numbers are `int`s of any size, finite `float`s (their exact binary value) or `Fraction`s.
Generators serve as well as lists: each row, pair and coefficient is converted before the next one
is asked for, so a generator may fill one list or dict again and again.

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
| `stats` | work counters: `float_pivots`, `exact_pivots`, `bland_pivots`, `factorizations`, `basis_repairs` | | |

Every number is a `Fraction`. The lists are new on every access, so changing one never changes the
result; keep one in a variable when a loop reads it.

The dual value of a constraint is the rate at which the optimal
objective changes with its right-hand side. A `<=` row has a dual of the objective's sign when
maximizing (nonnegative) and of the opposite sign when minimizing (nonpositive), and a `>=` row
the reverse. A reduced cost is the variable's cost minus the duals' combination of its column:
the rate at which the optimum changes with the variable's active bound, 0 for a variable
strictly between its bounds.

### Certificates

The solver checks the certificate against the program in rational arithmetic before it
returns, and `LpSolution::verify` repeats the check in Rust. A failed check would be a bug in
the solver: it is reported as an error, never returned as an answer.

| Status | Checked |
|---|---|
| optimal | `x` satisfies the bounds and the constraints; the duals have their signs; a constraint with a nonzero dual is tight (complementary slackness); the reduced costs equal the cost minus the duals' combination, positive only at a lower bound and negative only at an upper bound (when minimizing; the reverse when maximizing); the dual objective equals the objective |
| infeasible | the multipliers `y` have the signs of a minimization's duals; the largest value of `(Aᵀy) · x` over the bounds is below `b · y`, which every point satisfying the constraints would reach |
| unbounded | `x` is feasible; `x + t · ray` stays within the bounds and the constraints for every `t >= 0`; the objective improves along the ray |

```python
bad = alg.linear_program([1, 1], [([1, 1], "<=", 1), ([1, 1], ">=", 2)])
assert bad.status == "infeasible" and bad.objective is None and bad.x == []
assert bad.duals == [-1, 1]           # -(x + y) >= -1 and x + y >= 2 add up to 0 >= 1

free = alg.linear_program([-1, 0], [([1, -1], "<=", 1)])
assert free.status == "unbounded" and free.x == [1, 0] and free.ray == [1, 1]
```

### Method

The method follows Applegate, Cook, Dash and Espinoza, *Exact solutions to linear programming
problems* (2007), the idea behind QSopt_ex:

1. Every constraint gets a logical variable `s_i = a_i · x` that carries its relation as bounds,
   so the program becomes `A x - s = 0` with bounds on every variable.
2. A floating-point bounded-variable primal simplex finds a candidate basis. Its basis is a
   sparse LU factorization (singletons first, then Markowitz pivots among the sparsest columns
   with a threshold of 0.1), updated with an eta file and refactored after at most 96 updates
   (sooner when the updates are dense). It prices partially (all columns after a degenerate
   step) and uses Harris's ratio test. It only proposes a basis, so it may give up. After
   `20 (m + n) + 10,000` pivots for `m` constraints and `n` variables, or `200 (m + n)` if that is
   less, it hands over the basis it has. When a number leaves the range of a `float`, a
   coefficient above `1.8e308` or a product of smaller ones, its basis means nothing and is
   dropped.
3. The candidate basis is factored again in rational arithmetic, and the exact values and duals
   are computed from it. If they are primal and dual feasible, they are the answer: this is the
   usual case, and none of the measured programs needed an exact pivot.
4. Otherwise the exact simplex continues from that basis: a composite phase 1 (Wolfe's) and
   then phase 2, with Dantzig's rule and ties broken by the smallest index. After 25
   consecutive degenerate pivots it switches to Bland's rule until the objective moves again,
   so it terminates on every input (`bland_pivots` counts the exact pivots that this rule
   selected). Beale's classic example cycles under Dantzig's rule alone, and a
   [mutation control](verification.md#mutation-controls) checks that the switch is there. A
   singular basis is repaired by swapping in logical variables.
5. The certificate is built from the final basis and checked.

`float_guidance=False` skips step 2 and runs the exact simplex from the logical basis. The
status and the optimal value are the same; when the optimum is not unique, `x` and the duals
can be another optimal solution. Either way the result is deterministic: ties are broken by
index, and nothing depends on hashing or threads.

The arithmetic is `chronograph_core::BigInt`, a signed integer stored inline when it fits 64
bits and otherwise as 32-bit limbs (schoolbook multiplication, Knuth's algorithm D for
division, Euclid's algorithm finished by Stein's binary algorithm for the gcd), and
`chronograph_core::Rational`, a fraction in lowest terms with fast paths for 64- and 128-bit
values. Python integers cross the boundary as bytes, so they are not subject to Python's
4,300-digit conversion limit. That limit still applies to `str(result.objective)`; the `repr` of a
result gives the size of a number of more than 256 bits, not its digits.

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
| `LinearProgram(objective, constraints=None, *, bounds=None, maximize=False)` | the program, described as for `linear_program` |
| `set_cost(variable, cost)`, `set_bounds(variable, lower, upper)`, `set_rhs(constraint, rhs)` | change numbers of it |
| `add_variable(cost, lower=0, upper=None)`, `add_constraint(coefficients, relation, rhs)` | extend it and return the position of what is new |
| `solve(*, basis=None, float_guidance=True)` | a `LinearProgramResult` for the program as it is now |
| `cost(variable)`, `bounds(variable)`, `constraint(constraint)`, `variable_count`, `constraint_count`, `maximize` | read it |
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

## Multicommodity flows

`multicommodity_flow(snapshot, commodities, *, objective="max_total", cost="cost")` routes
several commodities through the same capacities: the edge weights. An undirected edge's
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
- `routed`: the flow per commodity;
- `flows`: per commodity, `{(u, v): flow}` on the edges it uses, in the direction it runs;
- `lengths`, `potentials`: the certificate, edge lengths (positive ones only, `u <= v` for
  undirected edges) and one potential per commodity;
- `bound`: what the certificate proves, equal to `value` when optimal;
- `stats`: `rounds`, `exact_rounds`, `columns` (paths generated), `rows` (of the final master
  problem), `float_pivots` and `exact_pivots`.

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

Write `dist(k)` for the shortest distance from the source to the sink of commodity `k` under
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
searches before it is returned (`MulticommodityFlow::verify` in Rust). An edge with a positive
length is saturated in every optimal flow (complementary slackness). One more unit of its
capacity raises a maximum by at most its length, and an edge without a length gains nothing.
The [Resilience Lab](resilience-lab.md#product-families) reads its bottlenecks this way.

### Method

Path-based column generation (Ford and Fulkerson, 1958) on the exact solver:

1. The restricted master problem starts with a fewest-edge path per commodity. It has a row per
   commodity with a constraint and a row per edge that some generated path uses.
2. Pricing runs one Dijkstra search per distinct source under the master problem's dual edge
   prices (plus the unit costs for `"min_cost"`), and adds every path whose reduced cost is
   negative.
3. Rounds use the floating-point simplex, warm-started from the previous basis, while it finds
   paths (and while its numbers fit a `float`: a demand above `1.8e308` makes every round exact).
   Then the master problem is solved exactly and priced again with its exact duals: shortest
   paths on integers scaled by the common denominator of the lengths when it fits 64 bits, on
   rationals otherwise. The process stops only when no path of any commodity has a negative
   reduced cost in exact arithmetic.
4. `"min_cost"` first minimizes the flow on artificial columns (phase 1): a positive minimum
   means that the demands cannot be routed, and its duals give the infeasibility certificate.

Self-loops and edges of capacity 0 carry nothing. Multigraphs are read through their projection
(one edge per connected pair, with the smallest parallel weight), like the rest of the
[library](library.md#conventions); `"min_cost"` raises `InvalidValueError` on a multigraph
because its costs are edge attributes.

## Errors

- `TypeError` for an argument of the wrong type, for example a constraint that is not a
  triple, or a `bool` or `str` given as a number.
- `InvalidValueError` for:
  - an invalid number: `NaN`, an infinity, a lower bound above its upper bound;
  - a constraint of the wrong length, an unknown variable or constraint, an unknown relation or
    objective;
  - a basis with more variables or constraints than the program, or with another letter;
  - a commodity whose source is its sink, a negative demand, or a missing demand where the
    objective needs one;
  - a concurrent problem without a positive demand;
  - an invalid `cost` attribute, or `"min_cost"` on a multigraph.
- `NodeNotFoundError` for an unknown commodity endpoint.

- `LimitExceededError` for the number of a variable or constraint that is negative or beyond 64
  bits.

Both functions and `LinearProgram.solve` release the GIL while they work. Threads may share a
`LinearProgram`: its calls are serialized, and a solve works on the program as it was when it was
called.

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
```

The Rust types are `lp::{LinearProgram, Goal, Relation, LpOptions, LpStatus, LpStats,
LpSolution, LpBasis, BasisState}` and `algorithms::{multicommodity_flow, Commodity, FlowObjective,
MulticommodityFlow, MulticommodityStats, RationalEdge}`, with `BigInt` and `Rational` at the
crate root. In WebAssembly, `linear_program` is an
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
cg.call("lp_update", { program, rhs: { 0: 5 } });     // costs, bounds, add_variables, add_constraints
const then = cg.call("lp_solve", { program, basis: today.basis });     // objective "13/1"
cg.release([], [], [program]);
```

## Cost

The floating-point simplex does almost all the work. The exact part factors the final basis
once more and solves with it in rational arithmetic, so its cost grows with the size of the
numbers involved; the exact simplex runs only when the floating-point basis is not optimal. A
multicommodity flow solves one master problem per round; the rounds and the size of the master
problem are in `stats`. On the Resilience Lab's network (3,846 commodities, about 12,800 paths
and 5,400 rows at the end) a solve takes about 0.6 s. Maximum concurrent flows with many long
paths are the hard case: 7 s for 40 commodities on a 20 × 20 grid, 200 s for 100 commodities on
a 30 × 30 grid ([performance](performance.md#exact-linear-programs-and-multicommodity-flows-05)).

The solver has no presolve, no interior-point method and no integer variables.

## Verification

- **Arithmetic.** `BigInt` and `Rational` against `u128` arithmetic in Rust, including the
  rare add-back step of long division (found by simulating algorithm D), and against Python's
  `int` and `Fraction` through a test hook.
- **Linear programs.** 400 random programs (Rust) and 120 more (Python) against an
  enumeration of every vertex; Beale's example; Klee–Minty cubes; assignment problems;
  infeasible and unbounded programs. 150 random programs keep their optimum in other units
  (variables and rows multiplied by powers of two up to `2**1200`), with and without guidance. A
  shortest path on a 25 × 25 grid, a program in which nearly every pivot is degenerate, against
  Bellman and Ford's method, without an exact pivot. In Python, 150 random programs and a
  360-variable transportation problem against SciPy's HiGHS (CPython 3.13, where SciPy is
  pinned; skipped elsewhere). Tampered certificates are rejected.
- **Scenarios.** Random programs through 600 rounds of changes in Rust and 160 in Python, each solved
  from the basis of the round before, against an enumeration of every vertex, and 200 larger ones
  against HiGHS. Bases of random letters, of dependent columns and of the wrong size give the right
  answer or are refused. One change to a transportation problem takes less than a quarter of the
  pivots of a solve from scratch, and none takes no pivot.
- **Multicommodity flows.** One commodity against `maximum_flow_value` (Dinic) and the
  incremental `max_flow` on random graphs (150 cases in Rust, 80 in Python). The path
  formulation against the arc formulation solved as a plain linear program (240 cases in Rust,
  90 in Python), against an enumeration of the vertices of the path formulation over all simple
  paths (tiny graphs: at least 200 compared), and against HiGHS (60 cases). The tests check
  every certificate again with their own Bellman–Ford searches on exact rationals.
- **Mutation controls.** Five deliberate bugs, each caught by a named test: no switch to
  Bland's rule, an exact simplex that trusts the floating-point basis, phase-2 duals reported
  as Farkas multipliers, pricing without the edge prices, and long division without its
  add-back step ([verification](verification.md#mutation-controls)).
