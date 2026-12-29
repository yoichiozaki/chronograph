//! The exact linear-programming solver against independent oracles: vertex enumeration with
//! its own rational Gaussian elimination on random small programs, textbook instances
//! (Beale's cycling example, Klee–Minty cubes, degenerate assignment polytopes), and the
//! certificates of infeasible and unbounded programs checked from their definitions. Warm starts are
//! compared with solves from scratch and with the same enumeration.

use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::Duration;

use chronograph_core::lp::{
    BasisState, Goal, LinearProgram, LpBasis, LpNode, LpOptions, LpParts, LpSolution, LpStatus,
    Relation,
};
use chronograph_core::{BigInt, Error, Rational};

fn r(n: i64) -> Rational {
    Rational::from(n)
}

fn q(s: &str) -> Rational {
    s.parse().unwrap()
}

/// Beale's example (1955), on which Dantzig's rule with the textbook tie-breaking cycles.
fn beale() -> LinearProgram {
    let mut lp = LinearProgram::minimize();
    let x4 = lp.add_variable(q("-3/4"), Some(r(0)), None).unwrap();
    let x5 = lp.add_variable(r(150), Some(r(0)), None).unwrap();
    let x6 = lp.add_variable(q("-1/50"), Some(r(0)), None).unwrap();
    let x7 = lp.add_variable(r(6), Some(r(0)), None).unwrap();
    lp.add_constraint(
        [(x4, q("1/4")), (x5, r(-60)), (x6, q("-1/25")), (x7, r(9))],
        Relation::LessEqual,
        r(0),
    )
    .unwrap();
    lp.add_constraint(
        [(x4, q("1/2")), (x5, r(-90)), (x6, q("-1/50")), (x7, r(3))],
        Relation::LessEqual,
        r(0),
    )
    .unwrap();
    lp.add_constraint([(x6, r(1))], Relation::LessEqual, r(1))
        .unwrap();
    lp
}

/// The dual program of Beale's example, on which the dual method cycles in the same way.
fn beale_dual() -> LinearProgram {
    let mut lp = LinearProgram::minimize();
    let y = [0, 0, 1].map(|b| lp.add_variable(r(b), Some(r(0)), None).unwrap());
    for (row, c) in [
        (["1/4", "1/2", "0"], "3/4"),
        (["-60", "-90", "0"], "-150"),
        (["-1/25", "-1/50", "1"], "1/50"),
        (["9", "3", "0"], "-6"),
    ] {
        let row = y.iter().zip(row).map(|(&y, a)| (y, q(a)));
        lp.add_constraint(row, Relation::GreaterEqual, q(c))
            .unwrap();
    }
    lp
}

#[test]
fn beale_example_terminates() {
    let primal = [q("1/25"), r(0), r(1), r(0)];
    let dual = [r(0), q("3/2"), q("1/20")];
    for (lp, best, values) in [
        (beale(), q("-1/20"), primal.as_slice()),
        (beale_dual(), q("1/20"), &dual),
    ] {
        for guidance in [false, true] {
            let (tx, rx) = mpsc::channel();
            let lp = lp.clone();
            std::thread::spawn(move || {
                let options = LpOptions::new().with_float_guidance(guidance);
                tx.send(lp.solve_with(options).unwrap()).unwrap();
            });
            let s = rx
                .recv_timeout(Duration::from_secs(20))
                .expect("the simplex method cycles on Beale's example");
            assert_eq!(
                (s.status(), s.objective()),
                (LpStatus::Optimal, Some(&best))
            );
            assert_eq!(s.values(), values);
            let stats = s.stats();
            assert_eq!(
                (stats.float_pivots > 0, stats.exact_pivots > 0),
                (guidance, !guidance)
            );
        }
    }
}

/// `bland_pivots` counts the pivots that Bland's rule selected. It once counted by the step just
/// made: the 25th degenerate pivot, which Dantzig's rule had selected, and not the pivot that ends
/// the run.
#[test]
fn bland_pivots_count_the_rule_that_selected_the_pivot() {
    // maximize the sum of the variables, each at most `rhs[j]` by a row of its own: one pivot per
    // variable in index order, of length `rhs[j]`.
    let stats = |rhs: &[i64]| {
        let mut lp = LinearProgram::maximize();
        for &b in rhs {
            let x = lp.add_variable(r(1), Some(r(0)), None).unwrap();
            lp.add_constraint([(x, r(1))], Relation::LessEqual, r(b))
                .unwrap();
        }
        let s = lp
            .solve_with(LpOptions::new().with_float_guidance(false))
            .unwrap();
        assert_eq!(s.objective(), Some(&r(rhs.iter().sum())));
        (s.stats().exact_pivots, s.stats().bland_pivots)
    };
    for (n, bland) in [(24, 0), (25, 0), (26, 1), (40, 15)] {
        assert_eq!(stats(&vec![0; n]), (n as u64, bland));
    }
    // Five more degenerate pivots and the one that moves the objective; then Dantzig's rule again.
    let mut rhs = vec![0; 30];
    rhs.extend([1, 1, 1]);
    assert_eq!(stats(&rhs), (33, 6));
}

#[test]
fn infeasible_programs_come_with_farkas_multipliers() {
    let mut lp = LinearProgram::minimize();
    let x = lp.add_variable(r(1), Some(r(0)), None).unwrap();
    let y = lp.add_variable(r(1), Some(r(0)), None).unwrap();
    lp.add_constraint([(x, r(1)), (y, r(1))], Relation::LessEqual, r(1))
        .unwrap();
    lp.add_constraint([(x, r(1)), (y, r(1))], Relation::GreaterEqual, r(2))
        .unwrap();
    for guidance in [false, true] {
        let s = lp
            .solve_with(LpOptions::new().with_float_guidance(guidance))
            .unwrap();
        assert_eq!(s.status(), LpStatus::Infeasible);
        assert!(s.objective().is_none() && s.values().is_empty());
        // Independently: with the multipliers, every point within the bounds gives a
        // combination below what the constraints force.
        let y = s.duals();
        assert!(!y[0].is_positive() && !y[1].is_negative());
        let g = &y[0] + &y[1]; // both variables have coefficient 1 in both rows
        assert!(
            !g.is_positive(),
            "x, y have no upper bound, so g must not be positive"
        );
        let rhs = &y[0] + &(&y[1] * &r(2));
        assert!(rhs.is_positive()); // max over x, y >= 0 of g (x + y) is 0 < rhs
        s.verify(&lp).unwrap();
    }
    // Bounds alone can conflict with a row.
    let mut lp = LinearProgram::maximize();
    let x = lp.add_variable(r(1), Some(r(0)), Some(r(3))).unwrap();
    lp.add_constraint([(x, r(2))], Relation::Equal, r(7))
        .unwrap();
    let s = lp.solve().unwrap();
    assert_eq!(s.status(), LpStatus::Infeasible);
    assert!(lp.add_variable(r(0), Some(r(2)), Some(r(1))).is_err());
}

#[test]
fn unbounded_programs_come_with_a_ray() {
    // maximize x + y, x >= 0, y free, x - y <= 1, -x + y <= 2, x - 2y <= 4
    let mut lp = LinearProgram::maximize();
    let x = lp.add_variable(r(1), Some(r(0)), None).unwrap();
    let y = lp.add_variable(r(1), None, None).unwrap();
    lp.add_constraint([(x, r(1)), (y, r(-1))], Relation::LessEqual, r(1))
        .unwrap();
    lp.add_constraint([(x, r(-1)), (y, r(1))], Relation::LessEqual, r(2))
        .unwrap();
    lp.add_constraint([(x, r(1)), (y, r(-2))], Relation::LessEqual, r(4))
        .unwrap();
    for guidance in [false, true] {
        let s = lp
            .solve_with(LpOptions::new().with_float_guidance(guidance))
            .unwrap();
        assert_eq!(s.status(), LpStatus::Unbounded);
        let (v, ray) = (s.values(), s.ray());
        // Every point along the ray is feasible and better.
        let mut last = None;
        for t in [r(0), r(1), r(1000)] {
            let p: Vec<Rational> = v.iter().zip(ray).map(|(a, d)| a + &(d * &t)).collect();
            assert!(!p[0].is_negative());
            assert!(&p[0] - &p[1] <= r(1) && &p[1] - &p[0] <= r(2));
            assert!(&p[0] - &(&p[1] * &r(2)) <= r(4));
            let value = &p[0] + &p[1];
            assert!(last.as_ref().is_none_or(|l| value > *l));
            last = Some(value);
        }
    }
    // A bounded objective along an unbounded region is optimal, not unbounded.
    let mut lp = LinearProgram::maximize();
    let x = lp.add_variable(r(1), Some(r(0)), None).unwrap();
    let y = lp.add_variable(r(-1), None, Some(r(5))).unwrap();
    lp.add_constraint([(x, r(1)), (y, r(-1))], Relation::LessEqual, r(1))
        .unwrap();
    let s = lp.solve().unwrap();
    assert_eq!(
        (s.status(), s.objective()),
        (LpStatus::Optimal, Some(&r(1)))
    );
}

#[test]
fn free_fixed_and_negative_variables() {
    // minimize x + 2y - z, x free, y fixed at -3, -5 <= z <= 2, x - z >= -1, x + y + z == 0
    let mut lp = LinearProgram::minimize();
    let x = lp.add_variable(r(1), None, None).unwrap();
    let y = lp.add_variable(r(2), Some(r(-3)), Some(r(-3))).unwrap();
    let z = lp.add_variable(r(-1), Some(r(-5)), Some(r(2))).unwrap();
    lp.add_constraint([(x, r(1)), (z, r(-1))], Relation::GreaterEqual, r(-1))
        .unwrap();
    lp.add_constraint([(x, r(1)), (y, r(1)), (z, r(1))], Relation::Equal, r(0))
        .unwrap();
    // x = 3 - z, so the objective is 3 - z - 6 - z = -3 - 2z with 3 - 2z >= -1: z <= 2.
    let s = lp.solve().unwrap();
    assert_eq!(s.status(), LpStatus::Optimal);
    assert_eq!(s.values(), &[r(1), r(-3), r(2)]);
    assert_eq!(s.objective(), Some(&r(-7)));
    assert_eq!(lp.goal(), Goal::Minimize);
    // An empty program and a program without constraints.
    let empty = LinearProgram::maximize();
    assert_eq!(empty.solve().unwrap().objective(), Some(&r(0)));
    let mut boxed = LinearProgram::maximize();
    boxed.add_variable(r(2), Some(r(-1)), Some(r(4))).unwrap();
    boxed.add_variable(r(-1), Some(r(-1)), Some(r(4))).unwrap();
    let s = boxed.solve().unwrap();
    assert_eq!(s.values(), &[r(4), r(-1)]);
    assert_eq!(s.reduced_costs(), &[r(2), r(-1)]);
    // Invalid models.
    let mut bad = LinearProgram::minimize();
    let a = bad.add_variable(r(1), None, None).unwrap();
    assert!(
        bad.add_constraint([(a, r(1)), (a, r(2))], Relation::Equal, r(0))
            .is_err()
    );
    assert!(
        bad.add_constraint([(a + 1, r(1))], Relation::Equal, r(0))
            .is_err()
    );
}

#[test]
fn klee_minty_cubes_and_degenerate_assignments() {
    // Klee–Minty: maximize Σ 2^(d-j) x_j s.t. Σ_{j<i} 2^(i-j+1) x_j + x_i <= 5^i.
    for d in 2..7usize {
        let mut lp = LinearProgram::maximize();
        let xs: Vec<usize> = (0..d)
            .map(|j| {
                lp.add_variable(Rational::from(1i64 << (d - 1 - j)), Some(r(0)), None)
                    .unwrap()
            })
            .collect();
        for i in 0..d {
            let mut row: Vec<(usize, Rational)> = (0..i)
                .map(|j| (xs[j], Rational::from(1i64 << (i - j + 1))))
                .collect();
            row.push((xs[i], r(1)));
            lp.add_constraint(
                row,
                Relation::LessEqual,
                Rational::from(5i64.pow(i as u32 + 1)),
            )
            .unwrap();
        }
        for guidance in [false, true] {
            let s = lp
                .solve_with(LpOptions::new().with_float_guidance(guidance))
                .unwrap();
            assert_eq!(
                s.objective(),
                Some(&Rational::from(5i64.pow(d as u32))),
                "d = {d}"
            );
        }
    }
    // The assignment polytope is highly degenerate; its optimum is integral.
    let n = 6;
    let cost = |i: usize, j: usize| r(((i * 7 + j * 3) % 11) as i64);
    let mut lp = LinearProgram::minimize();
    let mut x = vec![vec![0; n]; n];
    for (i, row) in x.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = lp.add_variable(cost(i, j), Some(r(0)), None).unwrap();
        }
    }
    for i in 0..n {
        lp.add_constraint((0..n).map(|j| (x[i][j], r(1))), Relation::Equal, r(1))
            .unwrap();
        lp.add_constraint((0..n).map(|j| (x[j][i], r(1))), Relation::Equal, r(1))
            .unwrap();
    }
    // Brute force over permutations.
    let mut best = i64::MAX;
    let mut perm: Vec<usize> = (0..n).collect();
    permutations(&mut perm, 0, &mut |p| {
        let c: i64 = p
            .iter()
            .enumerate()
            .map(|(i, &j)| ((i * 7 + j * 3) % 11) as i64)
            .sum();
        best = best.min(c);
    });
    for guidance in [false, true] {
        let s = lp
            .solve_with(LpOptions::new().with_float_guidance(guidance))
            .unwrap();
        assert_eq!(s.objective(), Some(&r(best)));
    }
}

fn permutations(p: &mut Vec<usize>, k: usize, f: &mut impl FnMut(&[usize])) {
    if k == p.len() {
        f(p);
        return;
    }
    for i in k..p.len() {
        p.swap(k, i);
        permutations(p, k + 1, f);
        p.swap(k, i);
    }
}

/// SplitMix64, for reproducible random programs.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn int(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }
}

/// Solves the square system `a x = b` by Gaussian elimination; `None` if singular.
fn solve_square(mut a: Vec<Vec<Rational>>, mut b: Vec<Rational>) -> Option<Vec<Rational>> {
    let n = b.len();
    for c in 0..n {
        let p = (c..n).find(|&i| !a[i][c].is_zero())?;
        a.swap(c, p);
        b.swap(c, p);
        for i in 0..n {
            if i != c && !a[i][c].is_zero() {
                let f = &a[i][c] / &a[c][c];
                for k in c..n {
                    let v = &a[i][k] - &(&f * &a[c][k]);
                    a[i][k] = v;
                }
                let v = &b[i] - &(&f * &b[c]);
                b[i] = v;
            }
        }
    }
    Some((0..n).map(|i| &b[i] / &a[i][i]).collect())
}

/// Brute force: the best objective over the vertices of the feasible region, `None` if there
/// is no vertex (the region is empty: every variable has a finite bound, so a nonempty region
/// has one). `extra_box` adds the bounds `|x_j| <= box` as further facets.
fn best_vertex(lp: &LinearProgram, extra_box: Option<&Rational>) -> Option<Rational> {
    let n = lp.variable_count();
    // Facets: (coefficients, rhs) as equalities, plus the feasibility test below.
    let mut facets: Vec<(Vec<Rational>, Rational)> = Vec::new();
    for i in 0..lp.constraint_count() {
        let (coefs, _, rhs) = lp.constraint(i);
        let mut a = vec![r(0); n];
        for (j, v) in coefs {
            a[*j] = v.clone();
        }
        facets.push((a, rhs.clone()));
    }
    for j in 0..n {
        let (lo, up) = lp.bounds(j);
        let unit = |s: i64| {
            let mut a = vec![r(0); n];
            a[j] = r(s);
            a
        };
        if let Some(l) = lo {
            facets.push((unit(1), l.clone()));
        }
        if let Some(u) = up {
            facets.push((unit(1), u.clone()));
        }
        if let Some(b) = extra_box {
            facets.push((unit(1), b.clone()));
            facets.push((unit(1), -b));
        }
    }
    let feasible = |x: &[Rational]| -> bool {
        for (j, xj) in x.iter().enumerate() {
            let (lo, up) = lp.bounds(j);
            let outside = extra_box.is_some_and(|b| *xj > *b || *xj < -b);
            if outside || lo.is_some_and(|l| xj < l) || up.is_some_and(|u| xj > u) {
                return false;
            }
        }
        (0..lp.constraint_count()).all(|i| {
            let (coefs, rel, rhs) = lp.constraint(i);
            let a = coefs.iter().fold(r(0), |s, (j, v)| &s + &(v * &x[*j]));
            match rel {
                Relation::LessEqual => a <= *rhs,
                Relation::GreaterEqual => a >= *rhs,
                Relation::Equal => a == *rhs,
            }
        })
    };
    let maximize = lp.goal() == Goal::Maximize;
    let mut best: Option<Rational> = None;
    let mut chosen = Vec::new();
    choose(facets.len(), n, 0, &mut chosen, &mut |pick| {
        let a: Vec<Vec<Rational>> = pick.iter().map(|&k| facets[k].0.clone()).collect();
        let b: Vec<Rational> = pick.iter().map(|&k| facets[k].1.clone()).collect();
        if let Some(x) = solve_square(a, b).filter(|x| feasible(x)) {
            let v = (0..n).fold(r(0), |s, j| &s + &(lp.cost(j) * &x[j]));
            let better = match &best {
                None => true,
                Some(b) => (maximize && v > *b) || (!maximize && v < *b),
            };
            if better {
                best = Some(v);
            }
        }
    });
    best
}

fn choose(
    total: usize,
    k: usize,
    from: usize,
    chosen: &mut Vec<usize>,
    f: &mut impl FnMut(&[usize]),
) {
    if chosen.len() == k {
        f(chosen);
        return;
    }
    for i in from..total {
        chosen.push(i);
        choose(total, k, i + 1, chosen, f);
        chosen.pop();
    }
}

/// A small random program; every variable keeps one finite bound so that the region has vertices.
fn random_program(rng: &mut Rng) -> LinearProgram {
    let n = rng.int(1, 4) as usize;
    let m = rng.int(0, 4) as usize;
    let goal = if rng.int(0, 1) == 0 {
        Goal::Minimize
    } else {
        Goal::Maximize
    };
    let mut lp = LinearProgram::new(goal);
    for _ in 0..n {
        let (lo, up) = match rng.int(0, 3) {
            0 => (Some(r(rng.int(-3, 0))), None),
            1 => (None, Some(r(rng.int(0, 3)))),
            2 => {
                let l = rng.int(-3, 2);
                (Some(r(l)), Some(r(l + rng.int(0, 3))))
            }
            _ => (Some(r(0)), None),
        };
        lp.add_variable(
            Rational::new(rng.int(-5, 5), rng.int(1, 3)).unwrap(),
            lo,
            up,
        )
        .unwrap();
    }
    for _ in 0..m {
        let mut row: Vec<(usize, Rational)> = Vec::new();
        for j in 0..n {
            if rng.int(0, 3) > 0 {
                row.push((j, r(rng.int(-4, 4))));
            }
        }
        let rel = match rng.int(0, 4) {
            0 => Relation::Equal,
            1 | 2 => Relation::LessEqual,
            _ => Relation::GreaterEqual,
        };
        lp.add_constraint(row, rel, r(rng.int(-6, 8))).unwrap();
    }
    lp
}

/// The status and the optimum by brute force, for a program every variable of which has a bound.
fn enumerated(lp: &LinearProgram) -> (LpStatus, Option<Rational>) {
    let huge = Rational::from(BigInt::from(10u64.pow(9)));
    match best_vertex(lp, None) {
        None => (LpStatus::Infeasible, None),
        Some(best) => {
            // The region is pointed: if the program is bounded, its optimum is a vertex
            // within the huge box, so the box changes nothing.
            let boxed = best_vertex(lp, Some(&huge)).expect("the box keeps the vertex");
            if boxed == best {
                (LpStatus::Optimal, Some(best))
            } else {
                (LpStatus::Unbounded, None)
            }
        }
    }
}

#[test]
fn random_programs_match_vertex_enumeration() {
    let mut rng = Rng(2026);
    let mut seen = [0usize; 3];
    for case in 0..400 {
        let lp = random_program(&mut rng);
        let expected = enumerated(&lp);
        for guidance in [false, true] {
            let s = lp
                .solve_with(LpOptions::new().with_float_guidance(guidance))
                .unwrap();
            assert_eq!(
                (s.status(), s.objective()),
                (expected.0, expected.1.as_ref()),
                "case {case}: {lp:?}"
            );
            s.verify(&lp).unwrap();
        }
        seen[expected.0 as usize] += 1;
    }
    // The generator covers every outcome.
    assert!(seen.iter().all(|&k| k >= 20), "{seen:?}");
}

/// The basis is optimal exactly if a solve that may not pivot from it ends with the same one.
fn stays_optimal(lp: &LinearProgram, basis: &LpBasis) -> Option<LpSolution> {
    let options = LpOptions::new()
        .with_float_guidance(false)
        .with_max_pivots(Some(0));
    match lp.solve_from(basis, options) {
        Ok(s) => (s.status() == LpStatus::Optimal && s.basis() == basis).then_some(s),
        Err(Error::NoConvergence { .. }) => None,
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn ranges_end_where_the_basis_stops_being_optimal() {
    let mut rng = Rng(905);
    let tiny = Rational::new(1, 1_000_000).unwrap();
    // Ends that were checked, sides without one, ends at the number as it is (degenerate bases), and
    // beyond how many ends the optimum left the line that the price or the value gives.
    let (mut ends, mut open, mut at_once, mut left) = (0, 0, 0, 0);
    for case in 0..300 {
        let lp = random_program(&mut rng);
        let guided = LpOptions::new().with_float_guidance(case % 2 == 0);
        let s = lp.solve_with(guided).unwrap();
        if s.status() != LpStatus::Optimal {
            let e = s.rhs_range(&lp, 0).or(s.cost_range(&lp, 0)).unwrap_err();
            assert!(matches!(e, Error::InvalidArgument(_)));
            continue;
        }
        let best = s.objective().unwrap();
        let (n, m) = (lp.variable_count(), lp.constraint_count());
        for k in 0..n + m {
            let (now, rate, range) = if k < n {
                (lp.cost(k), &s.values()[k], s.cost_range(&lp, k))
            } else {
                let i = k - n;
                (lp.constraint(i).2, &s.duals()[i], s.rhs_range(&lp, i))
            };
            let with = |value: &Rational| {
                let mut lp = lp.clone();
                if k < n {
                    lp.set_cost(k, value.clone()).unwrap();
                } else {
                    lp.set_rhs(k - n, value.clone()).unwrap();
                }
                lp
            };
            let line = |value: &Rational| best + &(rate * &(value - now));
            let (lower, upper) = range.unwrap();
            assert!(lower.as_ref().is_none_or(|l| l <= now), "case {case}: {k}");
            assert!(upper.as_ref().is_none_or(|u| u >= now), "case {case}: {k}");
            for (end, out) in [(lower, -&tiny), (upper, tiny.clone())] {
                let Some(end) = end else {
                    open += 1;
                    let far = now + &(&out * &r(10i64.pow(15)));
                    let t = stays_optimal(&with(&far), s.basis())
                        .unwrap_or_else(|| panic!("case {case}: {k} at {far} of {lp:?}"));
                    assert_eq!(t.objective(), Some(&line(&far)));
                    continue;
                };
                ends += 1;
                at_once += usize::from(end == *now);
                let changed = with(&end);
                let t = stays_optimal(&changed, s.basis())
                    .unwrap_or_else(|| panic!("case {case}: {k} at {end} of {lp:?}"));
                assert_eq!(t.objective(), Some(&line(&end)));
                assert_eq!(enumerated(&changed), (LpStatus::Optimal, Some(line(&end))));
                let beyond = &end + &out;
                let changed = with(&beyond);
                assert!(
                    stays_optimal(&changed, s.basis()).is_none(),
                    "case {case}: {k} at {beyond} of {lp:?}"
                );
                assert!(
                    s.rhs_range(&changed, 0)
                        .or(s.cost_range(&changed, 0))
                        .is_err()
                );
                left += usize::from(enumerated(&changed).1 != Some(line(&beyond)));
            }
        }
    }
    let seen = [ends, open, at_once, left];
    assert!(seen.iter().all(|&k| k >= 20), "{seen:?}");
}

#[test]
fn ranges_of_programs_with_long_fractions() {
    // Coefficients with denominators of their own, so that every row has a factor.
    let mut rng = Rng(9050);
    let mut number = |lo: i64, hi: i64| Rational::new(rng.int(lo, hi), rng.int(1, 97)).unwrap();
    for case in 0..20 {
        let mut lp = LinearProgram::maximize();
        for _ in 0..12 {
            lp.add_variable(number(1, 90), Some(r(0)), Some(number(100, 900)))
                .unwrap();
        }
        for _ in 0..8 {
            let row: Vec<_> = (0..12).map(|j| (j, number(0, 40))).collect();
            lp.add_constraint(row, Relation::LessEqual, number(200, 9000))
                .unwrap();
        }
        let s = lp.solve().unwrap();
        for k in 0..20 {
            let (lower, upper) = if k < 12 {
                s.cost_range(&lp, k).unwrap()
            } else {
                s.rhs_range(&lp, k - 12).unwrap()
            };
            for (end, out) in [(lower, q("-1/1000000000")), (upper, q("1/1000000000"))] {
                let Some(end) = end else { continue };
                for (value, inside) in [(end.clone(), true), (&end + &out, false)] {
                    let mut lp = lp.clone();
                    if k < 12 {
                        lp.set_cost(k, value).unwrap();
                    } else {
                        lp.set_rhs(k - 12, value).unwrap();
                    }
                    let there = stays_optimal(&lp, s.basis()).is_some();
                    assert_eq!(there, inside, "case {case}: {k}");
                }
            }
        }
    }
}

#[test]
fn ranges_that_cannot_be_given_are_errors() {
    let mut lp = beale();
    let s = lp.solve().unwrap();
    for (e, what) in [
        (s.rhs_range(&lp, 3), "unknown constraint 3 (there are 3)"),
        (s.cost_range(&lp, 4), "unknown variable 4 (there are 4)"),
    ] {
        assert!(e.unwrap_err().to_string().contains(what));
    }
    lp.add_variable(r(1), Some(r(0)), None).unwrap();
    let e = s.cost_range(&lp, 0).unwrap_err().to_string();
    assert!(e.contains("not optimal for this program"), "{e}");
}

/// `2^e` for any integer `e`.
fn power_of_two(e: i64) -> Rational {
    let p = Rational::from_f64(2f64.powi((e % 1000) as i32)).unwrap();
    let step = Rational::from_f64(2f64.powi(if e < 0 { -1000 } else { 1000 })).unwrap();
    (0..(e / 1000).abs()).fold(p, |p, _| &p * &step)
}

#[test]
fn exact_simplex_can_finish_without_a_pivot() {
    let mut lp = LinearProgram::maximize();
    let cost = power_of_two(1024);
    lp.add_variable(cost.clone(), Some(r(0)), Some(r(1)))
        .unwrap();
    let s = lp.solve().unwrap();
    assert_eq!(s.objective(), Some(&cost));
    assert_eq!(s.values(), &[r(1)]);
    assert_eq!(pivots(&s), 0);
    assert_eq!(s.stats().factorizations, 1);
    // Only this tells it from a proof of the basis from floating point.
    assert_eq!((s.stats().refinements, s.stats().exact_solves), (0, 1));
}

#[test]
fn refinement_stops_after_twenty_floating_point_solves() {
    // Initialization takes the first variable to one. Each refinement sees just one more cost.
    let mut lp = LinearProgram::maximize();
    let mut total = r(0);
    for j in 0..22 {
        let cost = power_of_two(-40 * j);
        total = &total + &cost;
        lp.add_variable(cost, Some(r(0)), Some(r(1))).unwrap();
    }
    let s = lp.solve().unwrap();
    assert_eq!(s.objective(), Some(&total));
    assert_eq!((s.stats().float_pivots, s.stats().exact_pivots), (20, 1));
    assert_eq!((s.stats().refinements, s.stats().exact_solves), (20, 1));
    // The budget counts the pivots of both engines, those of the refinements too.
    let within = |max| lp.solve_with(LpOptions::new().with_max_pivots(Some(max)));
    assert_eq!(within(21).unwrap().stats(), s.stats());
    for max in [20, 19, 1, 0] {
        assert_eq!(within(max).unwrap_err(), Error::NoConvergence(max));
    }
}

/// The status and the optimum do not depend on the units of the variables and the rows, however
/// far they take the numbers beyond the range of `f64`. The guiding simplex once panicked on rows
/// beyond it: infinity divided by infinity left it without a pivot.
#[test]
fn guidance_survives_every_scale() {
    let mut rng = Rng(276);
    for case in 0..150 {
        let lp = random_program(&mut rng);
        let expected = lp.solve().unwrap();
        let far = [40, 400, 1200][case % 3];
        // x[j] = 2^f[j] x'[j], and row i multiplied by 2^e[i]; or only the rows, by the same.
        let mut scale = |k: usize| -> Vec<i64> { (0..k).map(|_| rng.int(-far, far)).collect() };
        let (mut f, mut e) = (scale(lp.variable_count()), scale(lp.constraint_count()));
        if case % 2 == 0 {
            f.fill(0);
            e.fill(far);
        }
        let mut scaled = LinearProgram::new(lp.goal());
        for (j, &f) in f.iter().enumerate() {
            let (lo, up) = lp.bounds(j);
            let bound = |b: Option<&Rational>| b.map(|b| b * &power_of_two(-f));
            scaled
                .add_variable(lp.cost(j) * &power_of_two(f), bound(lo), bound(up))
                .unwrap();
        }
        for (i, &e) in e.iter().enumerate() {
            let (row, relation, rhs) = lp.constraint(i);
            let row: Vec<_> = row
                .iter()
                .map(|(j, a)| (*j, a * &power_of_two(e + f[*j])))
                .collect();
            scaled
                .add_constraint(row, relation, rhs * &power_of_two(e))
                .unwrap();
        }
        for guidance in [false, true] {
            let s = scaled
                .solve_with(LpOptions::new().with_float_guidance(guidance))
                .unwrap();
            assert_eq!(s.status(), expected.status(), "case {case}, {guidance}");
            assert_eq!(
                s.objective(),
                expected.objective(),
                "case {case}, {guidance}"
            );
        }
    }
}

/// Every number fits a `f64`, but what the simplex computes from them does not.
#[test]
fn guidance_survives_overflow_within_the_solve() {
    let x = |v: f64| Rational::from_f64(v).unwrap();
    // minimize -y, 1e-8 x - 1e305 y == -0.9e300, |x| <= 1e308, y >= 0: x is at its upper bound.
    let mut lp = LinearProgram::minimize();
    let a = lp
        .add_variable(r(0), Some(x(-1e308)), Some(x(1e308)))
        .unwrap();
    let b = lp.add_variable(r(-1), Some(r(0)), None).unwrap();
    lp.add_constraint([(a, x(1e-8)), (b, x(-1e305))], Relation::Equal, x(-0.9e300))
        .unwrap();
    let y = &(&(&x(1e-8) * &x(1e308)) + &x(0.9e300)) / &x(1e305);
    for guidance in [false, true] {
        let s = lp
            .solve_with(LpOptions::new().with_float_guidance(guidance))
            .unwrap();
        assert_eq!(s.objective(), Some(&-&y));
        assert_eq!(s.values(), &[x(1e308), y.clone()]);
    }
}

/// A shortest path as a flow program: nearly every step is degenerate. The guiding simplex, which
/// looked at an eighth of the columns at a time, cycled here up to its limit of 70,500 pivots, and
/// the basis it left cost the exact simplex another 13,000.
#[test]
fn guidance_ends_on_degenerate_programs() {
    let side = 25;
    let mut rng = Rng(2);
    let mut lp = LinearProgram::minimize();
    let mut rows = vec![Vec::new(); side * side];
    let mut arcs = Vec::new();
    for u in 0..side * side {
        let below = (u + side < side * side).then_some(u + side);
        let right = (u % side + 1 < side).then_some(u + 1);
        for v in below.into_iter().chain(right) {
            for (from, to) in [(u, v), (v, u)] {
                let cost = rng.int(1, 20);
                let x = lp.add_variable(r(cost), Some(r(0)), None).unwrap();
                rows[from].push((x, r(1)));
                rows[to].push((x, r(-1)));
                arcs.push((from, to, cost));
            }
        }
    }
    let last = rows.len() - 1;
    for (v, row) in rows.into_iter().enumerate() {
        let supply = i64::from(v == 0) - i64::from(v == last);
        lp.add_constraint(row, Relation::Equal, r(supply)).unwrap();
    }
    let s = lp.solve().unwrap();
    // Bellman–Ford.
    let mut distance = vec![i64::MAX / 2; last + 1];
    distance[0] = 0;
    while arcs.iter().fold(false, |changed, &(u, v, cost)| {
        let shorter = distance[u] + cost < distance[v];
        distance[v] = distance[v].min(distance[u] + cost);
        changed | shorter
    }) {}
    assert_eq!(s.objective(), Some(&r(distance[last])));
    let size = (lp.variable_count() + lp.constraint_count()) as u64;
    let stats = s.stats();
    assert!(
        stats.exact_pivots == 0 && stats.float_pivots < 2 * size,
        "{stats:?}"
    );
}

/// The guiding simplex works with numbers of a fixed precision, but the units of the program do not
/// have to suit it, and what is too small for it to see still counts. It does not take the exact
/// simplex to get that right.
#[test]
fn guidance_adapts_its_scale() {
    let mut rng = Rng(269);
    for case in 0..6 {
        let lp = transportation(&mut rng, 6, 12);
        let mut unit = |far: i64| power_of_two(rng.int(-far, far));
        let mut other = LinearProgram::minimize();
        let mut units = Vec::new();
        for j in 0..lp.variable_count() {
            // In the even cases with other units, in the odd ones with other costs by less than the
            // rounding error of an f64.
            let (cost, u) = if case % 2 == 0 {
                (lp.cost(j).clone(), unit(30))
            } else {
                (lp.cost(j) + &(&unit(2) * &power_of_two(-70)), r(1))
            };
            other.add_variable(&cost * &u, Some(r(0)), None).unwrap();
            units.push(u);
        }
        for i in 0..lp.constraint_count() {
            let (row, relation, rhs) = lp.constraint(i);
            let (u, rhs) = if case % 2 == 0 {
                (unit(30), rhs.clone())
            } else {
                (r(1), rhs - &(&unit(2) * &power_of_two(-70)))
            };
            let row = row.iter().map(|(j, a)| (*j, &(a * &units[*j]) * &u));
            other.add_constraint(row, relation, &rhs * &u).unwrap();
        }
        let exact = other
            .solve_with(LpOptions::new().with_float_guidance(false))
            .unwrap();
        let guided = other.solve().unwrap();
        assert_eq!(guided.objective(), exact.objective(), "case {case}");
        let same = guided.objective() == lp.solve().unwrap().objective();
        assert_eq!(same, case % 2 == 0, "case {case}");
        assert_eq!(guided.stats().exact_pivots, 0, "case {case}");
    }
}

/// Programs beyond what can be enumerated, with variables and constraints of every kind: the guided
/// and the exact solve agree, and the first does not need the second.
#[test]
fn larger_programs_agree_with_the_exact_simplex() {
    let mut rng = Rng(31);
    let mut seen = [0usize; 3];
    for case in 0..80 {
        let (n, m) = (rng.int(10, 40) as usize, rng.int(10, 40) as usize);
        let mut lp = LinearProgram::new([Goal::Minimize, Goal::Maximize][case % 2]);
        let mut point = Vec::new();
        for _ in 0..n {
            let low = rng.int(-5, 5);
            let up = low + rng.int(0, 9);
            let (lo, hi) = match rng.int(0, 9) {
                0 => (None, None),
                1 => (Some(low), None),
                2 => (None, Some(up)),
                _ => (Some(low), Some(up)),
            };
            lp.add_variable(r(rng.int(-9, 9)), lo.map(r), hi.map(r))
                .unwrap();
            point.push([low, up][rng.int(0, 1) as usize]);
        }
        for _ in 0..m {
            let row: BTreeMap<usize, i64> = (0..rng.int(1, 5))
                .map(|_| (rng.int(0, n as i64 - 1) as usize, rng.int(-4, 4)))
                .collect();
            // Usually through a point that satisfies all of them.
            let at: i64 = row.iter().map(|(&j, a)| a * point[j]).sum();
            let off = if rng.int(0, 200) == 0 { 50 } else { 0 };
            let (relation, rhs) = match rng.int(0, 4) {
                0 => (Relation::Equal, at + off),
                1 | 2 => (Relation::LessEqual, at + rng.int(0, 2) - off),
                _ => (Relation::GreaterEqual, at - rng.int(0, 2) + off),
            };
            let row = row.into_iter().map(|(j, a)| (j, r(a)));
            lp.add_constraint(row, relation, r(rhs)).unwrap();
        }
        let guided = lp.solve().unwrap();
        let exact = lp
            .solve_with(LpOptions::new().with_float_guidance(false))
            .unwrap();
        assert_eq!(
            (guided.status(), guided.objective()),
            (exact.status(), exact.objective()),
            "case {case}"
        );
        assert_eq!(guided.stats().exact_pivots, 0, "case {case}");
        assert_eq!(guided.stats().exact_solves, 0, "case {case}");
        assert_eq!(
            (exact.stats().refinements, exact.stats().exact_solves),
            (0, 1)
        );
        seen[guided.status() as usize] += 1;
    }
    assert!(seen.iter().all(|&k| k >= 5), "{seen:?}");
}

/// The certificate of a program proves something about another one, with a change in one or two
/// places, only if the answers of both are the same: every condition of the check counts.
#[test]
fn certificates_of_other_programs_are_rejected() {
    let mut rng = Rng(11);
    let mut seen = [[0usize; 2]; 3];
    for case in 0..400 {
        let lp = random_program(&mut rng);
        let s = lp.solve().unwrap();
        for _ in 0..8 {
            let goal = match (rng.int(0, 5), lp.goal()) {
                (0, Goal::Minimize) => Goal::Maximize,
                (0, Goal::Maximize) => Goal::Minimize,
                (_, goal) => goal,
            };
            let mut other = LinearProgram::new(goal);
            for j in 0..lp.variable_count() {
                let (low, up) = lp.bounds(j);
                other
                    .add_variable(lp.cost(j).clone(), low.cloned(), up.cloned())
                    .unwrap();
            }
            let changed = rng.int(0, 5) as usize;
            for i in 0..lp.constraint_count() {
                let (row, mut relation, rhs) = lp.constraint(i);
                let mut row = row.to_vec();
                if i == changed {
                    match row.first_mut() {
                        Some((_, a)) if rng.int(0, 1) == 0 => *a = &*a + &q("1/2"),
                        _ => {
                            let others =
                                [Relation::LessEqual, Relation::Equal, Relation::GreaterEqual];
                            relation = others[rng.int(0, 2) as usize];
                        }
                    }
                }
                other.add_constraint(row, relation, rhs.clone()).unwrap();
            }
            if rng.int(0, 1) == 0 {
                change_one(&mut other, &mut rng);
            }
            let accepted = s.verify(&other).is_ok();
            if accepted {
                let (status, best) = enumerated(&other);
                assert_eq!(
                    (s.status(), s.objective()),
                    (status, best.as_ref()),
                    "case {case}: the certificate of {lp:?} for {other:?}"
                );
            }
            seen[s.status() as usize][usize::from(accepted)] += 1;
        }
    }
    assert!(seen.iter().flatten().all(|&k| k >= 100), "{seen:?}");
}

/// A solution that was taken apart and put together is the same one, and one with other numbers is
/// rejected with the condition that these violate.
#[test]
fn solutions_from_parts_are_checked_like_others() {
    let mut rng = Rng(858);
    for _ in 0..200 {
        let lp = random_program(&mut rng);
        let parts = lp.solve().unwrap().into_parts();
        let again = LpSolution::from_parts(parts.clone()).unwrap();
        again.verify(&lp).unwrap();
        assert_eq!(again.into_parts(), parts);
        // The parts of one status are not those of another.
        for status in [LpStatus::Optimal, LpStatus::Infeasible, LpStatus::Unbounded] {
            let other = LpSolution::from_parts(LpParts {
                status,
                ..parts.clone()
            });
            assert!(
                status == parts.status
                    || other.is_err_and(|e| { e.to_string().contains("are not the parts of an") })
            );
        }
    }
    let mut lp = LinearProgram::maximize();
    let x = lp.add_variable(r(2), Some(r(0)), None).unwrap();
    lp.add_constraint([(x, r(1))], Relation::LessEqual, r(3))
        .unwrap();
    let parts = lp.solve().unwrap().into_parts();
    type Change = fn(&mut LpParts);
    let changes: [(Change, &str); 5] = [
        (|p| p.values.clear(), "wrong number of values"),
        (
            |p| p.values[0] = r(-1),
            "variable 0 = -1 violates its bounds",
        ),
        (|p| p.values[0] = r(4), "constraint 0: 4 <= 3 fails"),
        (
            |p| p.duals[0] = r(1),
            "reduced cost 0 does not match the duals",
        ),
        (
            |p| p.objective = Some(r(7)),
            "the objective value does not match the values",
        ),
    ];
    for (change, what) in changes {
        let mut parts = parts.clone();
        change(&mut parts);
        let error = LpSolution::from_parts(parts).unwrap().verify(&lp);
        assert_eq!(
            error.unwrap_err(),
            Error::InvalidArgument(format!("linear program certificate rejected: {what}"))
        );
    }
}

/// A budget ends exactly the solves that take more pivots, and changes nothing about the others.
#[test]
fn a_budget_of_pivots_stops_only_what_needs_more() {
    let mut rng = Rng(8580);
    let mut stopped = 0;
    for case in 0..200 {
        let lp = random_program(&mut rng);
        let options = LpOptions::new().with_float_guidance(case % 2 == 0);
        let free = lp.solve_with(options).unwrap();
        let used = pivots(&free) as u32;
        let within = |max| lp.solve_with(options.with_max_pivots(Some(max)));
        for max in [used, used + 1, u32::MAX] {
            let same = within(max).unwrap();
            assert_eq!(same.into_parts(), free.clone().into_parts(), "case {case}");
        }
        if used > 0 {
            assert_eq!(
                within(used - 1).unwrap_err(),
                Error::NoConvergence(used - 1)
            );
            stopped += 1;
        }
    }
    assert!(stopped >= 100, "{stopped}");
}

fn pivots(s: &LpSolution) -> u64 {
    s.stats().float_pivots + s.stats().exact_pivots
}

/// Ships from `a` plants to `b` customers at the least cost: supplies of 20 to 60, of which the
/// customers need 90%.
fn transportation(rng: &mut Rng, a: usize, b: usize) -> LinearProgram {
    let mut lp = LinearProgram::minimize();
    for _ in 0..a * b {
        lp.add_variable(r(rng.int(1, 40)), Some(r(0)), None)
            .unwrap();
    }
    let supply: Vec<i64> = (0..a).map(|_| rng.int(20, 60)).collect();
    let mut demand = vec![0; b];
    for _ in 0..supply.iter().sum::<i64>() * 9 / 10 {
        demand[rng.int(0, b as i64 - 1) as usize] += 1;
    }
    for (i, s) in supply.into_iter().enumerate() {
        let row = (0..b).map(|j| (i * b + j, r(1)));
        lp.add_constraint(row, Relation::LessEqual, r(s)).unwrap();
    }
    for (j, d) in demand.into_iter().enumerate() {
        let row = (0..a).map(|i| (i * b + j, r(1)));
        lp.add_constraint(row, Relation::GreaterEqual, r(d))
            .unwrap();
    }
    lp
}

/// One cost, bound or right-hand side of `lp` becomes another one.
fn change_one(lp: &mut LinearProgram, rng: &mut Rng) {
    let (n, m) = (lp.variable_count() as i64, lp.constraint_count() as i64);
    let j = rng.int(0, n - 1) as usize;
    let shift = |x: &Rational, by: i64| x + &r(by);
    match rng.int(0, if m > 0 { 3 } else { 1 }) {
        0 => {
            let c = shift(lp.cost(j), rng.int(-3, 3));
            lp.set_cost(j, c).unwrap();
        }
        1 => {
            // Another box, or the same variable without one of its bounds.
            let low = rng.int(-3, 2);
            let (low, up) = match rng.int(0, 2) {
                0 => (Some(low), None),
                1 => (None, Some(low)),
                _ => (Some(low), Some(low + rng.int(0, 3))),
            };
            lp.set_bounds(j, low.map(r), up.map(r)).unwrap();
        }
        _ => {
            let i = rng.int(0, m - 1) as usize;
            let b = shift(lp.constraint(i).2, rng.int(-4, 4));
            lp.set_rhs(i, b).unwrap();
        }
    }
}

/// After one change the last basis is a few pivots away from an optimal one, and without a change it
/// is optimal: the same solution, digit for digit, without a pivot.
#[test]
fn a_basis_saves_the_pivots_of_a_fresh_solve() {
    let mut rng = Rng(459);
    for guidance in [true, false] {
        let options = LpOptions::new().with_float_guidance(guidance);
        let base = transportation(&mut rng, 20, 50);
        let first = base.solve_with(options).unwrap();
        let again = base.solve_from(first.basis(), options).unwrap();
        assert_eq!(pivots(&again), 0);
        assert_eq!(
            (again.values(), again.duals(), again.basis()),
            (first.values(), first.duals(), first.basis())
        );
        let used = (0..base.variable_count())
            .find(|&j| first.values()[j].is_positive())
            .unwrap();
        type Change = fn(&mut LinearProgram, usize, &Rational);
        let changes: [(&str, Change); 3] = [
            ("cost", |lp, j, _| lp.set_cost(j, r(90)).unwrap()),
            ("bounds", |lp, j, x| {
                lp.set_bounds(j, Some(r(0)), Some(x - &r(1))).unwrap()
            }),
            ("right-hand side", |lp, _, _| {
                let more = lp.constraint(20).2 + &r(2);
                lp.set_rhs(20, more).unwrap()
            }),
        ];
        for (what, change) in changes {
            let mut lp = base.clone();
            change(&mut lp, used, &first.values()[used]);
            let fresh = lp.solve_with(options).unwrap();
            let warm = lp.solve_from(first.basis(), options).unwrap();
            assert_ne!(fresh.objective(), first.objective(), "{what}");
            assert_eq!(warm.objective(), fresh.objective(), "{what}");
            assert!(
                4 * pivots(&warm) < pivots(&fresh),
                "{what}: {} pivots from the basis, {} without",
                pivots(&warm),
                pivots(&fresh)
            );
            let repeated = lp.solve_from(first.basis(), options).unwrap();
            assert_eq!(repeated.values(), warm.values());
            assert_eq!(repeated.duals(), warm.duals());
            assert_eq!(repeated.stats(), warm.stats());
        }
    }
}

/// Chains of scenarios, each solved from the basis of the one before, whatever that was: optimal,
/// infeasible or unbounded.
#[test]
fn scenarios_match_vertex_enumeration() {
    let mut rng = Rng(4590);
    let mut seen = [0usize; 3];
    for case in 0..120 {
        let mut lp = random_program(&mut rng);
        let options = LpOptions::new().with_float_guidance(case % 2 == 0);
        let mut last = lp.solve_with(options).unwrap();
        for step in 0..5 {
            for _ in 0..rng.int(1, 3) {
                change_one(&mut lp, &mut rng);
            }
            let warm = lp.solve_from(last.basis(), options).unwrap();
            let (status, best) = enumerated(&lp);
            assert_eq!(
                (warm.status(), warm.objective()),
                (status, best.as_ref()),
                "case {case}, step {step}: {lp:?} from {:?}",
                last.basis().codes()
            );
            warm.verify(&lp).unwrap();
            seen[status as usize] += 1;
            last = warm;
        }
    }
    assert!(seen.iter().all(|&k| k >= 60), "{seen:?}");
}

/// Whatever a basis says, the answer is that of the program at hand.
#[test]
fn a_basis_that_does_not_fit_is_repaired_or_refused() {
    let mut rng = Rng(4591);
    let states = [
        BasisState::Basic,
        BasisState::Lower,
        BasisState::Upper,
        BasisState::Free,
    ];
    for case in 0..200 {
        let lp = random_program(&mut rng);
        let expected = enumerated(&lp);
        let mut pick = |k: usize| -> Vec<BasisState> {
            (0..k)
                .map(|_| match case % 5 {
                    kind @ 0..4 => states[kind],
                    _ => states[rng.int(0, 3) as usize],
                })
                .collect()
        };
        let basis = LpBasis::new(pick(lp.variable_count()), pick(lp.constraint_count()));
        for guidance in [false, true] {
            let options = LpOptions::new().with_float_guidance(guidance);
            let s = lp.solve_from(&basis, options).unwrap();
            assert_eq!(
                (s.status(), s.objective()),
                (expected.0, expected.1.as_ref()),
                "case {case}: {lp:?} from {:?}",
                basis.codes()
            );
        }
    }
    // Two proportional columns are no basis.
    let mut lp = LinearProgram::maximize();
    let x = lp.add_variable(r(1), Some(r(0)), None).unwrap();
    let y = lp.add_variable(r(1), Some(r(0)), None).unwrap();
    for rhs in [6, 8] {
        lp.add_constraint([(x, r(1)), (y, r(2))], Relation::LessEqual, r(rhs))
            .unwrap();
    }
    let singular = LpBasis::from_codes("BB", "UU").unwrap();
    for guidance in [false, true] {
        let options = LpOptions::new().with_float_guidance(guidance);
        let s = lp.solve_from(&singular, options).unwrap();
        assert_eq!(s.objective(), Some(&r(6)));
        assert!(s.stats().basis_repairs >= 1);
    }
    // More variables or constraints than the program: another program's.
    for (codes, what) in [
        (("BBL", "UU"), "3 variables"),
        (("BB", "UUB"), "3 constraints"),
    ] {
        let e = lp
            .solve_from(
                &LpBasis::from_codes(codes.0, codes.1).unwrap(),
                LpOptions::new(),
            )
            .unwrap_err();
        assert!(e.to_string().contains(what), "{e}");
    }
    assert_eq!(singular.codes(), ("BB".into(), "UU".into()));
    assert_eq!(singular.variables(), [BasisState::Basic; 2]);
    assert_eq!(singular.constraints(), [BasisState::Upper; 2]);
    for bad in [("bB", ""), ("", "B?")] {
        assert!(LpBasis::from_codes(bad.0, bad.1).is_err());
    }
}

/// A program that has grown since its basis was taken: new variables and constraints join it.
#[test]
fn a_basis_serves_a_program_that_has_grown() {
    let mut rng = Rng(4592);
    for guidance in [true, false] {
        let options = LpOptions::new().with_float_guidance(guidance);
        let mut lp = transportation(&mut rng, 6, 12);
        let before = lp.solve_with(options).unwrap();
        // The first plant ships at most half of what it does now, and what a new, dear lane carries.
        let lane = lp.add_variable(r(30), Some(r(0)), Some(r(10))).unwrap();
        assert_eq!(lane, 6 * 12);
        let shipped = before.values()[..12].iter().fold(r(0), |s, x| &s + x);
        let row = (0..12).map(|j| (j, r(1))).chain([(lane, r(-1))]);
        lp.add_constraint(row, Relation::LessEqual, &shipped / &r(2))
            .unwrap();
        let warm = lp.solve_from(before.basis(), options).unwrap();
        let fresh = lp.solve_with(options).unwrap();
        assert_eq!(warm.objective(), fresh.objective());
        assert!(warm.objective() > before.objective());
        assert!(2 * pivots(&warm) < pivots(&fresh));
        assert_eq!(warm.basis().variables().len(), lane + 1);
    }
}

#[test]
fn a_rejected_change_changes_nothing() {
    let mut lp = beale();
    let before = format!("{lp:?}");
    let rejected = [
        lp.set_cost(4, r(1)),
        lp.set_bounds(4, None, None),
        lp.set_bounds(0, Some(r(2)), Some(r(1))),
        lp.set_rhs(3, r(1)),
    ];
    for (e, what) in rejected.into_iter().zip([
        "unknown variable 4 (there are 4)",
        "unknown variable 4 (there are 4)",
        "variable 0: lower bound 2 exceeds upper bound 1",
        "unknown constraint 3 (there are 3)",
    ]) {
        assert!(e.unwrap_err().to_string().contains(what));
    }
    assert_eq!(format!("{lp:?}"), before);
}

#[test]
fn a_name_stands_for_one_variable_or_constraint() {
    let mut lp = LinearProgram::maximize();
    let x = lp
        .add_named_variable("x", r(3), Some(r(0)), Some(r(3)))
        .unwrap();
    let plain = lp.add_variable(r(2), Some(r(0)), None).unwrap();
    let row = [(x, r(1)), (plain, r(1))];
    let limit = lp
        .add_named_constraint("x", row, Relation::LessEqual, r(4))
        .unwrap();
    assert_eq!(
        (lp.variable_named("x"), lp.constraint_named("x")),
        (Some(x), Some(limit))
    );
    assert_eq!(
        (lp.variable_name(x), lp.variable_name(plain)),
        (Some("x"), None)
    );
    assert_eq!(
        (lp.variable_named("y"), lp.constraint_name(7)),
        (None, None)
    );

    // Whatever is refused leaves nothing behind, neither the variable nor its name.
    let twice = lp.add_named_variable("x", r(1), None, None).unwrap_err();
    assert_eq!(
        twice.to_string(),
        "invalid argument: the name \"x\" is that of variable 0 already"
    );
    let twice = lp
        .add_named_constraint("x", [(x, r(1))], Relation::Equal, r(0))
        .unwrap_err();
    assert_eq!(
        twice.to_string(),
        "invalid argument: the name \"x\" is that of constraint 0 already"
    );
    assert!(
        lp.add_named_variable("y", r(1), Some(r(2)), Some(r(1)))
            .is_err()
    );
    assert!(
        lp.add_named_constraint("y", [(9, r(1))], Relation::Equal, r(0))
            .is_err()
    );
    assert_eq!((lp.variable_count(), lp.constraint_count()), (2, 1));

    let mut other = lp.clone();
    let y = other
        .add_named_variable("y", r(1), Some(r(0)), None)
        .unwrap();
    assert_eq!(
        (other.variable_named("y"), lp.variable_named("y")),
        (Some(y), None)
    );
    assert_eq!(lp.solve().unwrap().objective(), Some(&r(11)));
}

/// Calls `f` with every point of integers between the bounds.
fn grid(bounds: &[(i64, i64)], point: &mut Vec<i64>, f: &mut impl FnMut(&[i64])) {
    let Some(&(lower, upper)) = bounds.get(point.len()) else {
        return f(point);
    };
    for x in lower..=upper {
        point.push(x);
        grid(bounds, point, f);
        point.pop();
    }
}

/// The status and the optimum of an integer program from all points of its integer variables, which
/// come first and have the bounds `boxes`: the best optimum of the programs that they leave.
fn best_point(lp: &LinearProgram, boxes: &[(i64, i64)]) -> (LpStatus, Option<Rational>) {
    let mut best = (LpStatus::Infeasible, None);
    grid(boxes, &mut Vec::new(), &mut |point| {
        let mut rest = lp.clone();
        for (j, &x) in point.iter().enumerate() {
            rest.set_integer(j, false).unwrap();
            rest.set_bounds(j, Some(r(x)), Some(r(x))).unwrap();
        }
        let (status, value) = if point.len() == lp.variable_count() {
            match rest_value(&rest, point) {
                Some(value) => (LpStatus::Optimal, Some(value)),
                None => (LpStatus::Infeasible, None),
            }
        } else {
            let s = rest.solve().unwrap();
            (s.status(), s.objective().cloned())
        };
        best = match (best.clone(), status) {
            ((LpStatus::Unbounded, _), _) | (_, LpStatus::Unbounded) => (LpStatus::Unbounded, None),
            (so_far, LpStatus::Infeasible) => so_far,
            ((_, None), _) => (status, value),
            ((_, Some(a)), _) => {
                let b = value.unwrap();
                let better = match lp.goal() {
                    Goal::Minimize => a.min(b),
                    Goal::Maximize => a.max(b),
                };
                (LpStatus::Optimal, Some(better))
            }
        };
    });
    best
}

/// The objective at a point, if the constraints hold there.
fn rest_value(lp: &LinearProgram, point: &[i64]) -> Option<Rational> {
    for i in 0..lp.constraint_count() {
        let (row, relation, rhs) = lp.constraint(i);
        let sum = row
            .iter()
            .fold(r(0), |sum, (j, a)| &sum + &(a * &r(point[*j])));
        let holds = match relation {
            Relation::LessEqual => sum <= *rhs,
            Relation::Equal => sum == *rhs,
            Relation::GreaterEqual => sum >= *rhs,
        };
        if !holds {
            return None;
        }
    }
    let terms = point.iter().enumerate();
    Some(terms.fold(r(0), |sum, (j, &x)| &sum + &(lp.cost(j) * &r(x))))
}

/// A small program with integer variables between bounds, some of them fractions, and then
/// `continuous` others, free ones among them.
fn random_integer_program(rng: &mut Rng, continuous: usize) -> (LinearProgram, Vec<(i64, i64)>) {
    let goal = [Goal::Minimize, Goal::Maximize][rng.int(0, 1) as usize];
    let mut lp = LinearProgram::new(goal);
    let mut boxes = Vec::new();
    let integers = rng.int(1, 4 - continuous as i64) as usize;
    for j in 0..integers {
        let lower = rng.int(-3, 2);
        let upper = lower + rng.int(0, 4);
        let part = Rational::new(rng.int(0, 2), 3).unwrap();
        let cost = Rational::new(rng.int(-9, 9), rng.int(1, 3)).unwrap();
        let bounds = (&r(lower) - &part, &r(upper) + &part);
        lp.add_variable(cost, Some(bounds.0), Some(bounds.1))
            .unwrap();
        lp.set_integer(j, true).unwrap();
        boxes.push((lower, upper));
    }
    for _ in 0..continuous {
        let (lower, upper) = [(None, None), (Some(r(0)), None), (Some(r(-2)), Some(r(3)))]
            [rng.int(0, 2) as usize]
            .clone();
        lp.add_variable(r(rng.int(-3, 3)), lower, upper).unwrap();
    }
    let n = integers + continuous;
    // Most programs have a point: the constraints hold at this one.
    let inside: Option<Vec<i64>> = (rng.int(0, 3) > 0).then(|| {
        let corner = boxes.iter().map(|&(lower, upper)| rng.int(lower, upper));
        corner.chain((0..continuous).map(|_| 1)).collect()
    });
    for _ in 0..rng.int(1, 3) {
        let row: Vec<_> = (0..n).map(|j| (j, r(rng.int(-7, 7)))).collect();
        let relation = match rng.int(0, 4) {
            0 => Relation::Equal,
            1 | 2 => Relation::LessEqual,
            _ => Relation::GreaterEqual,
        };
        let rhs = match &inside {
            None => r(rng.int(-9, 12)),
            Some(x) => {
                let there = row.iter().fold(r(0), |sum, (j, a)| &sum + &(a * &r(x[*j])));
                match relation {
                    Relation::LessEqual => &there + &r(rng.int(0, 5)),
                    Relation::Equal => there,
                    Relation::GreaterEqual => &there - &r(rng.int(0, 5)),
                }
            }
        };
        lp.add_constraint(row, relation, rhs).unwrap();
    }
    (lp, boxes)
}

#[test]
fn integer_programs_match_the_enumeration_of_their_points() {
    let mut rng = Rng(906);
    for continuous in [0, 1, 2] {
        let (mut seen, mut split) = ([0usize; 3], 0);
        for case in 0..300 {
            let (lp, boxes) = random_integer_program(&mut rng, continuous);
            let expected = best_point(&lp, &boxes);
            for guidance in [false, true] {
                let options = LpOptions::new().with_float_guidance(guidance);
                let s = lp.solve_with(options).unwrap();
                assert_eq!(
                    (s.status(), s.objective()),
                    (expected.0, expected.1.as_ref()),
                    "case {case}: {lp:?}"
                );
                s.verify(&lp).unwrap();
                assert_eq!(s.tree().is_none(), s.status() == LpStatus::Unbounded);
                let nodes = s.tree().map_or(1, <[LpNode]>::len);
                assert!(nodes == 1 || nodes as u64 <= s.stats().nodes);
                split += usize::from(nodes > 1);
                // The same program gives the same tree and counts, and any basis the same optimum.
                let again = lp.solve_with(options).unwrap();
                assert_eq!(again.clone().into_parts(), s.clone().into_parts());
                let from = lp.solve_from(s.basis(), options).unwrap();
                assert_eq!(
                    (from.status(), from.objective()),
                    (s.status(), s.objective())
                );
            }
            seen[expected.0 as usize] += 1;
        }
        let unbounded = seen[LpStatus::Unbounded as usize];
        assert!(
            seen[0] >= 20 && seen[1] >= 5 && split >= 40,
            "{seen:?} {split}"
        );
        assert_eq!(unbounded >= 5, continuous > 0, "{seen:?}");
    }
}

/// A tree is for the points of its program: for another one it is accepted only if the answer holds
/// there too.
#[test]
fn a_tree_is_only_accepted_where_its_answer_holds() {
    let mut rng = Rng(9061);
    let (mut accepted, mut rejected) = (0, 0);
    for case in 0..400 {
        let (mut lp, boxes) = random_integer_program(&mut rng, 0);
        let s = lp.solve().unwrap();
        let i = rng.int(0, lp.constraint_count() as i64 - 1) as usize;
        let rhs = lp.constraint(i).2 + &r(rng.int(-2, 2));
        lp.set_rhs(i, rhs).unwrap();
        if s.verify(&lp).is_ok() {
            let expected = best_point(&lp, &boxes);
            assert_eq!(
                (s.status(), s.objective().cloned()),
                expected,
                "case {case}"
            );
            accepted += 1;
        } else {
            rejected += 1;
        }
    }
    assert!(accepted >= 50 && rejected >= 50, "{accepted} {rejected}");
}

/// maximize 5x + 4y subject to 6x + 5y <= 9 for integers from 0: the relaxation has 15/2, the optimum
/// is 5.
fn two_boxes() -> LinearProgram {
    let mut lp = LinearProgram::maximize();
    for (cost, j) in [(5, 0), (4, 1)] {
        lp.add_variable(r(cost), Some(r(0)), None).unwrap();
        lp.set_integer(j, true).unwrap();
    }
    lp.add_constraint([(0, r(6)), (1, r(5))], Relation::LessEqual, r(9))
        .unwrap();
    lp
}

type Multipliers = Vec<(usize, Rational)>;

#[test]
fn changed_trees_are_rejected() {
    let lp = two_boxes();
    let parts = lp.solve().unwrap().into_parts();
    let tree = parts.tree.clone().unwrap();
    assert!(matches!(tree[0], LpNode::Branch { variable: 0, .. }));
    let leaf = tree
        .iter()
        .position(|node| matches!(node, LpNode::Bound { .. }))
        .unwrap();
    let rejected = |change: &dyn Fn(&mut LpParts), what: &str| {
        let mut parts = parts.clone();
        change(&mut parts);
        let error = LpSolution::from_parts(parts).unwrap().verify(&lp);
        let error = error.unwrap_err().to_string();
        assert!(error.contains(what), "{error} instead of {what}");
    };
    let branch = |parts: &mut LpParts,
                  change: &dyn Fn(&mut usize, &mut BigInt, &mut [usize; 2])| {
        let LpNode::Branch {
            variable,
            at,
            children,
        } = &mut parts.tree.as_mut().unwrap()[0]
        else {
            unreachable!()
        };
        change(variable, at, children);
    };
    rejected(&|p| p.tree = Some(Vec::new()), "there is no node 0");
    rejected(
        &|p| branch(p, &|_, _, c| c[1] = c[0]),
        "is part of two nodes",
    );
    rejected(&|p| branch(p, &|_, _, c| c[1] = 0), "is part of two nodes");
    rejected(&|p| branch(p, &|_, _, c| c[1] = 99), "there is no node 99");
    rejected(&|p| branch(p, &|v, _, _| *v = 7), "is no integer variable");
    rejected(&|p| branch(p, &|_, at, _| *at = BigInt::from(5)), "node ");
    rejected(
        &|p| {
            p.tree
                .as_mut()
                .unwrap()
                .push(LpNode::Infeasible { duals: vec![] });
        },
        "is part of no node",
    );
    let bound = |parts: &mut LpParts, change: &dyn Fn(&mut Rational, &mut Multipliers)| {
        let LpNode::Bound { bound, duals } = &mut parts.tree.as_mut().unwrap()[leaf] else {
            unreachable!()
        };
        change(bound, duals);
    };
    rejected(&|p| bound(p, &|b, _| *b = r(1)), "its multipliers prove");
    rejected(
        &|p| bound(p, &|_, d| *d = vec![(0, r(-1))]),
        "dual 0 has the wrong sign",
    );
    rejected(
        &|p| bound(p, &|_, d| *d = vec![(3, r(1))]),
        "not in the order of the constraints",
    );
    // A worse point is feasible, but the bounds do not prove it.
    rejected(
        &|p| (p.values, p.objective) = (vec![r(0), r(1)], Some(r(4))),
        "is better than the answer",
    );
    // The answer of the relaxation is better than every bound, but not an integer one.
    rejected(
        &|p| (p.values, p.objective) = (vec![q("3/2"), r(0)], Some(q("15/2"))),
        "variable 0 = 3/2 is not an integer",
    );
    // An optimum is no proof that there is none.
    rejected(
        &|p| {
            *p = LpParts {
                status: LpStatus::Infeasible,
                objective: None,
                values: vec![],
                ..p.clone()
            }
        },
        "is not shown to be infeasible",
    );
    // The leaves of a tree have the duals; an unbounded program has no tree.
    for change in [
        (|p: &mut LpParts| p.duals = vec![r(0)]) as fn(&mut LpParts),
        |p| {
            p.status = LpStatus::Unbounded;
            p.objective = None;
        },
    ] {
        let mut parts = parts.clone();
        change(&mut parts);
        assert!(LpSolution::from_parts(parts).is_err());
    }
    // Without the condition the tree is none for the program; the ranges need a basis.
    let s = lp.solve().unwrap();
    let mut relaxed = lp.clone();
    relaxed.set_integer(0, false).unwrap();
    assert!(s.verify(&relaxed).is_err());
    assert!(relaxed.solve().unwrap().verify(&lp).is_err());
    let error = s.rhs_range(&lp, 0).unwrap_err().to_string();
    assert!(
        error.contains("an integer program has no ranges"),
        "{error}"
    );
    assert!(relaxed.set_integer(2, true).is_err());
}

#[test]
fn integer_programs_without_an_optimum() {
    // Between the bounds of x is no integer.
    let mut lp = LinearProgram::minimize();
    lp.add_variable(r(1), Some(q("1/3")), Some(q("2/3")))
        .unwrap();
    lp.set_integer(0, true).unwrap();
    let s = lp.solve().unwrap();
    assert_eq!((s.status(), s.stats().nodes), (LpStatus::Infeasible, 0));
    s.verify(&lp).unwrap();

    // 2x + 2y = 7 has no integer solution, whatever is to be optimized.
    let mut lp = LinearProgram::maximize();
    for j in 0..2 {
        lp.add_variable(r(1), Some(r(0)), None).unwrap();
        lp.set_integer(j, true).unwrap();
    }
    lp.add_constraint([(0, r(2)), (1, r(2))], Relation::Equal, r(7))
        .unwrap();
    let s = lp.solve().unwrap();
    assert_eq!(s.status(), LpStatus::Infeasible);
    s.verify(&lp).unwrap();

    // 3x - 2y = 1 with x and y up to any size: the ray has integers.
    let mut free = LinearProgram::maximize();
    for j in 0..2 {
        free.add_variable(r(1), Some(q("1/2")), None).unwrap();
        free.set_integer(j, true).unwrap();
    }
    free.add_constraint([(0, r(3)), (1, r(-2))], Relation::Equal, r(1))
        .unwrap();
    let s = free.solve().unwrap();
    assert_eq!(s.status(), LpStatus::Unbounded);
    s.verify(&free).unwrap();
    assert!(s.ray().iter().chain(s.values()).all(Rational::is_integer));

    // The relaxation is unbounded, but z has no integer value: infeasible, not unbounded.
    free.add_variable(r(0), Some(r(0)), Some(r(1))).unwrap();
    free.set_integer(2, true).unwrap();
    free.add_constraint([(2, r(2))], Relation::Equal, r(1))
        .unwrap();
    let s = free.solve().unwrap();
    assert_eq!(s.status(), LpStatus::Infeasible);
    s.verify(&free).unwrap();

    // 2x - 2y = 1 has none either, but no bounds end the search: only the limit does.
    let mut endless = LinearProgram::maximize();
    for j in 0..2 {
        endless.add_variable(r(1), Some(r(0)), None).unwrap();
        endless.set_integer(j, true).unwrap();
    }
    endless
        .add_constraint([(0, r(2)), (1, r(-2))], Relation::Equal, r(1))
        .unwrap();
    let options = LpOptions::new().with_max_nodes(Some(50));
    match endless.solve_with(options) {
        Err(Error::IntegerProgramUnfinished(so_far)) => {
            assert_eq!((so_far.limit, so_far.what), (50, "nodes"));
            assert_eq!((so_far.best, so_far.bound), (None, None));
        }
        other => panic!("{other:?}"),
    }
}

/// A knapsack against the table of dynamic programming.
#[test]
fn knapsacks_match_dynamic_programming() {
    let mut rng = Rng(9062);
    for _ in 0..20 {
        let items: Vec<(i64, i64)> = (0..15).map(|_| (rng.int(5, 40), rng.int(5, 40))).collect();
        let room = items.iter().map(|(_, weight)| weight).sum::<i64>() / 2;
        let mut best = vec![0; room as usize + 1];
        for &(value, weight) in &items {
            for left in (weight as usize..best.len()).rev() {
                best[left] = best[left].max(best[left - weight as usize] + value);
            }
        }
        let mut lp = LinearProgram::maximize();
        for (j, &(value, _)) in items.iter().enumerate() {
            lp.add_variable(r(value), Some(r(0)), Some(r(1))).unwrap();
            lp.set_integer(j, true).unwrap();
        }
        let weights = items.iter().enumerate().map(|(j, &(_, w))| (j, r(w)));
        lp.add_constraint(weights, Relation::LessEqual, r(room))
            .unwrap();
        let s = lp.solve().unwrap();
        assert_eq!(s.objective(), Some(&r(best[room as usize])));
        s.verify(&lp).unwrap();
    }
}

/// Limits end exactly the searches that need more, with the best answer and the bound so far.
#[test]
fn limits_of_a_search_leave_what_is_known() {
    let mut rng = Rng(9063);
    let (mut with_answer, mut without) = (0, 0);
    for _ in 0..60 {
        let (lp, boxes) = random_integer_program(&mut rng, 0);
        let s = lp.solve().unwrap();
        let (_, optimum) = best_point(&lp, &boxes);
        let stats = s.stats();
        let pivots = (stats.float_pivots + stats.exact_pivots) as u32;
        let nodes = stats.nodes as u32;
        let enough = LpOptions::new()
            .with_max_pivots(Some(pivots))
            .with_max_nodes(Some(nodes));
        let same = lp.solve_with(enough).unwrap();
        assert_eq!(same.into_parts(), s.into_parts());
        let fewer = (0..nodes).map(|k| (k, "nodes", enough.with_max_nodes(Some(k))));
        let fewer =
            fewer.chain((0..pivots).map(|k| (k, "pivots", enough.with_max_pivots(Some(k)))));
        for (limit, what, options) in fewer {
            let so_far = match lp.solve_with(options) {
                Err(Error::IntegerProgramUnfinished(so_far)) => so_far,
                other => panic!("{other:?}"),
            };
            assert_eq!((so_far.limit, so_far.what), (limit, what));
            let not_better = |a: &Rational, b: &Rational| match lp.goal() {
                Goal::Minimize => a >= b,
                Goal::Maximize => a <= b,
            };
            if let (Some(bound), Some(optimum)) = (&so_far.bound, &optimum) {
                assert!(not_better(optimum, bound));
            }
            match &so_far.best {
                Some((objective, x)) => {
                    let x: Vec<i64> = x.iter().map(|x| x.numer().to_i64().unwrap()).collect();
                    assert_eq!(rest_value(&lp, &x).as_ref(), Some(objective));
                    assert!(not_better(objective, optimum.as_ref().unwrap()));
                    with_answer += 1;
                }
                None => without += 1,
            }
        }
    }
    assert!(
        with_answer >= 20 && without >= 20,
        "{with_answer} {without}"
    );
}

/// Two depots at a fixed cost each, with room for 10 and 6, and demands of 4, 3 and 2: whether the
/// second one is worth its cost depends on that cost.
#[test]
fn a_fixed_charge_is_paid_once() {
    let mut lp = LinearProgram::minimize();
    let open = [30, 14].map(|cost| {
        let j = lp.add_variable(r(cost), Some(r(0)), Some(r(1))).unwrap();
        lp.set_integer(j, true).unwrap();
        j
    });
    let ways = [[1, 4, 5], [3, 1, 2]]
        .map(|costs| costs.map(|cost| lp.add_variable(r(cost), Some(r(0)), None).unwrap()));
    for (k, demand) in [4, 3, 2].into_iter().enumerate() {
        let served = ways.iter().map(|way| (way[k], r(1)));
        lp.add_constraint(served, Relation::Equal, r(demand))
            .unwrap();
    }
    for ((open, way), room) in open.into_iter().zip(ways).zip([10, 6]) {
        let used = way.into_iter().map(|j| (j, r(1)));
        lp.add_constraint(used.chain([(open, r(-room))]), Relation::LessEqual, r(0))
            .unwrap();
    }
    // The first alone: 30 + 4 + 12 + 10 = 56. Both: 44 + 4 + 3 + 4 = 55. The second is too small.
    let s = lp.solve().unwrap();
    assert_eq!(s.objective(), Some(&r(55)));
    s.verify(&lp).unwrap();
    lp.set_cost(open[1], r(16)).unwrap();
    assert!(s.verify(&lp).is_err());
    let s = lp.solve_from(s.basis(), LpOptions::new()).unwrap();
    assert_eq!(s.objective(), Some(&r(56)));
    assert_eq!(&s.values()[..2], &[r(1), r(0)]);
}
