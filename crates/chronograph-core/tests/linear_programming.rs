//! The exact linear-programming solver against independent oracles: vertex enumeration with
//! its own rational Gaussian elimination on random small programs, textbook instances
//! (Beale's cycling example, Klee–Minty cubes, degenerate assignment polytopes), and the
//! certificates of infeasible and unbounded programs checked from their definitions.

use std::sync::mpsc;
use std::time::Duration;

use chronograph_core::lp::{Goal, LinearProgram, LpOptions, LpStatus, Relation};
use chronograph_core::{BigInt, Rational};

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

#[test]
fn beale_example_terminates() {
    for guidance in [false, true] {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let lp = beale();
            let s = lp
                .solve_with(LpOptions::new().with_float_guidance(guidance))
                .unwrap();
            tx.send((
                s.status(),
                s.objective().cloned(),
                s.values().to_vec(),
                s.stats(),
            ))
            .unwrap();
        });
        let (status, objective, values, stats) = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the simplex method cycles on Beale's example");
        assert_eq!(status, LpStatus::Optimal);
        assert_eq!(objective, Some(q("-1/20")));
        assert_eq!(values, [q("1/25"), r(0), r(1), r(0)]);
        if !guidance {
            assert!(stats.exact_pivots > 0 && stats.float_pivots == 0);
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

#[test]
fn random_programs_match_vertex_enumeration() {
    let mut rng = Rng(2026);
    let huge = Rational::from(BigInt::from(10u64.pow(9)));
    let mut seen = [0usize; 3];
    for case in 0..400 {
        let lp = random_program(&mut rng);
        let expected = match best_vertex(&lp, None) {
            None => LpStatus::Infeasible,
            Some(best) => {
                // The region is pointed: if the program is bounded, its optimum is a vertex
                // within the huge box, so the box changes nothing.
                let boxed = best_vertex(&lp, Some(&huge)).expect("the box keeps the vertex");
                if boxed == best {
                    LpStatus::Optimal
                } else {
                    LpStatus::Unbounded
                }
            }
        };
        for guidance in [false, true] {
            let s = lp
                .solve_with(LpOptions::new().with_float_guidance(guidance))
                .unwrap();
            assert_eq!(s.status(), expected, "case {case}: {lp:?}");
            if expected == LpStatus::Optimal {
                assert_eq!(
                    s.objective(),
                    best_vertex(&lp, None).as_ref(),
                    "case {case}"
                );
            }
            s.verify(&lp).unwrap();
        }
        seen[expected as usize] += 1;
    }
    // The generator covers every outcome.
    assert!(seen.iter().all(|&k| k >= 20), "{seen:?}");
}

/// `2^e` for any integer `e`.
fn power_of_two(e: i64) -> Rational {
    let p = Rational::from_f64(2f64.powi((e % 1000) as i32)).unwrap();
    let step = Rational::from_f64(2f64.powi(if e < 0 { -1000 } else { 1000 })).unwrap();
    (0..(e / 1000).abs()).fold(p, |p, _| &p * &step)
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

#[test]
fn tampered_certificates_are_rejected() {
    let mut lp = LinearProgram::maximize();
    let x = lp.add_variable(r(3), Some(r(0)), Some(r(3))).unwrap();
    let y = lp.add_variable(r(2), Some(r(0)), None).unwrap();
    lp.add_constraint([(x, r(1)), (y, r(1))], Relation::LessEqual, r(4))
        .unwrap();
    let s = lp.solve().unwrap();
    assert_eq!(s.objective(), Some(&r(11)));
    // The same certificate does not prove a program with another right-hand side.
    let mut other = LinearProgram::maximize();
    other.add_variable(r(3), Some(r(0)), Some(r(3))).unwrap();
    other.add_variable(r(2), Some(r(0)), None).unwrap();
    other
        .add_constraint([(x, r(1)), (y, r(1))], Relation::LessEqual, r(5))
        .unwrap();
    assert!(s.verify(&other).is_err());
}
