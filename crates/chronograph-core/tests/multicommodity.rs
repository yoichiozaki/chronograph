//! Multicommodity flows against independent oracles: one commodity against the maximum-flow
//! functions (Dinic), random instances against the arc-based linear program (a different
//! formulation, without column generation or pricing), tiny instances against vertex
//! enumeration over every path with its own elimination, and every certificate re-checked with
//! an independent Bellman–Ford on exact rationals.

use std::collections::BTreeMap;

use chronograph_core::algorithms::{
    Commodity, FlowObjective, FlowOptions, FlowParts, MulticommodityFlow, maximum_flow_value,
    multicommodity_flow, multicommodity_flow_from, multicommodity_flow_with,
};
use chronograph_core::lp::{LinearProgram, LpStatus, Relation};
use chronograph_core::{Error, Graph, Rational, Snapshot, Value, max_flow};

fn r(n: i64) -> Rational {
    Rational::from(n)
}

struct Rng(u64);

#[test]
fn reopening_an_unpriced_lane_requires_a_new_certificate() {
    let mut g = Graph::new(true);
    g.add_nodes(["s", "t"]).unwrap();
    g.add_edge("s", "t", 0).unwrap();
    let closed = g.commit("closed");
    g.set_weight("s", "t", 1).unwrap();
    let open = g.commit("open");
    for (objective, demand) in [
        (FlowObjective::MaxTotal, None),
        (FlowObjective::MaxConcurrent, Some(r(1))),
    ] {
        let list = [Commodity::new("s", "t", demand)];
        for (s, capacity) in [(&closed, 0), (&open, 1)] {
            let f = multicommodity_flow(s, &list, objective.clone()).unwrap();
            assert_eq!(f.value(), Some(&r(capacity)));
            assert_eq!(f.bound(), &r(capacity));
            assert_eq!(f.lengths().is_empty(), capacity == 0);
            check_certificate(s, &list, &f);
        }
    }
}

#[test]
fn pricing_adds_one_of_two_tied_improvements_per_round() {
    let mut g = Graph::new(true);
    g.add_nodes(["s", "a", "b", "t"]).unwrap();
    for (u, v) in [("s", "a"), ("s", "b"), ("a", "t"), ("b", "t"), ("s", "t")] {
        g.add_edge(u, v, 1).unwrap();
    }
    let s = g.commit("three paths");
    let list = [Commodity::new("s", "t", None)];
    let f = multicommodity_flow(&s, &list, FlowObjective::MaxTotal).unwrap();
    assert_eq!(f.value(), Some(&r(3)));
    assert_eq!((f.stats().columns, f.stats().rounds), (3, 3));
    check_certificate(&s, &list, &f);
}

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

/// A random graph on `n` nodes named `n0`…; capacities 0..=cap and a `cost` attribute on most
/// edges.
fn random_graph(rng: &mut Rng, directed: bool, n: usize, edges: usize, cap: i64) -> Snapshot {
    let mut g = Graph::new(directed);
    let names: Vec<String> = (0..n).map(|i| format!("n{i}")).collect();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    for _ in 0..edges {
        let (u, v) = (
            rng.int(0, n as i64 - 1) as usize,
            rng.int(0, n as i64 - 1) as usize,
        );
        if g.has_edge(&names[u], &names[v]) {
            continue;
        }
        let w = rng.int(0, cap) as u64;
        if rng.int(0, 4) > 0 {
            g.add_edge(&names[u], &names[v], w).unwrap();
            g.set_edge_attr(&names[u], &names[v], "cost", Value::Int(rng.int(0, 4)))
                .unwrap();
        } else {
            g.add_edge(&names[u], &names[v], w).unwrap();
        }
    }
    g.commit("random")
}

fn commodities(rng: &mut Rng, n: usize, k: usize, demands: bool) -> Vec<Commodity> {
    (0..k)
        .map(|_| {
            let s = rng.int(0, n as i64 - 1);
            let mut t = rng.int(0, n as i64 - 1);
            if t == s {
                t = (s + 1) % n as i64;
            }
            let demand = (demands || rng.int(0, 2) > 0).then(|| r(rng.int(0, 7)));
            Commodity::new(format!("n{s}"), format!("n{t}"), demand)
        })
        .collect()
}

/// The capacities and unit costs of the edges with positive capacity, as arcs: undirected
/// edges give both arcs and share an edge index.
struct Arcs {
    nodes: Vec<String>,
    /// (tail, head, edge)
    arcs: Vec<(usize, usize, usize)>,
    cap: Vec<u64>,
    cost: Vec<Rational>,
}

fn arcs_of(s: &Snapshot) -> Arcs {
    let nodes: Vec<String> = s.nodes().iter().map(|n| n.to_string()).collect();
    let index = |x: &str| nodes.iter().position(|n| n == x).unwrap();
    let (mut arcs, mut cap, mut cost) = (Vec::new(), Vec::new(), Vec::new());
    for (u, v, w) in s.edges() {
        if u == v || w == 0 {
            continue;
        }
        let e = cap.len();
        cap.push(w);
        let c = match s.edge_attrs(&u, &v).unwrap().get("cost") {
            Some(Value::Int(i)) => r(*i),
            Some(Value::Float(x)) => Rational::from_f64(*x).unwrap(),
            _ => r(0),
        };
        cost.push(c);
        arcs.push((index(&u), index(&v), e));
        if !s.is_directed() {
            arcs.push((index(&v), index(&u), e));
        }
    }
    Arcs {
        nodes,
        arcs,
        cap,
        cost,
    }
}

/// The arc-based linear program of the objective; its optimal value (or `None` if infeasible).
fn arc_program(s: &Snapshot, list: &[Commodity], objective: &FlowObjective) -> Option<Rational> {
    let a = arcs_of(s);
    let index = |x: &str| a.nodes.iter().position(|n| n == x).unwrap();
    let maximize = !matches!(objective, FlowObjective::MinCost(_));
    let mut lp = if maximize {
        LinearProgram::maximize()
    } else {
        LinearProgram::minimize()
    };
    let lambda = (*objective == FlowObjective::MaxConcurrent)
        .then(|| lp.add_variable(r(1), Some(r(0)), None).unwrap());
    let mut load: Vec<Vec<(usize, Rational)>> = vec![Vec::new(); a.cap.len()];
    for c in list {
        let (s_, t_) = (index(&c.source), index(&c.sink));
        let flow: Vec<usize> = a
            .arcs
            .iter()
            .map(|&(_, _, e)| {
                let cost = match objective {
                    FlowObjective::MinCost(_) => a.cost[e].clone(),
                    _ => r(0),
                };
                lp.add_variable(cost, Some(r(0)), None).unwrap()
            })
            .collect();
        let value_cost = if *objective == FlowObjective::MaxTotal {
            r(1)
        } else {
            r(0)
        };
        let upper = match objective {
            FlowObjective::MaxTotal => c.demand.clone(),
            _ => None,
        };
        let total = lp.add_variable(value_cost, Some(r(0)), upper).unwrap();
        for (i, &(_, _, e)) in a.arcs.iter().enumerate() {
            load[e].push((flow[i], r(1)));
        }
        for node in 0..a.nodes.len() {
            let mut row: Vec<(usize, Rational)> = Vec::new();
            for (i, &(u, v, _)) in a.arcs.iter().enumerate() {
                if u == node {
                    row.push((flow[i], r(1)));
                }
                if v == node {
                    row.push((flow[i], r(-1)));
                }
            }
            if node == s_ {
                row.push((total, r(-1)));
            } else if node == t_ {
                row.push((total, r(1)));
            }
            lp.add_constraint(row, Relation::Equal, r(0)).unwrap();
        }
        let d = c.demand.clone().unwrap_or_else(|| r(0));
        match objective {
            FlowObjective::MaxTotal => {}
            FlowObjective::MaxConcurrent => {
                lp.add_constraint(
                    [(total, r(1)), (lambda.unwrap(), -d)],
                    Relation::GreaterEqual,
                    r(0),
                )
                .unwrap();
            }
            FlowObjective::MinCost(_) => {
                lp.add_constraint([(total, r(1))], Relation::Equal, d)
                    .unwrap();
            }
        }
    }
    for (e, row) in load.into_iter().enumerate() {
        lp.add_constraint(row, Relation::LessEqual, Rational::from(a.cap[e]))
            .unwrap();
    }
    let solution = lp.solve().unwrap();
    match solution.status() {
        LpStatus::Optimal => solution.objective().cloned(),
        LpStatus::Infeasible => None,
        LpStatus::Unbounded => panic!("flow programs are bounded"),
    }
}

/// Independent check of a certificate: Bellman–Ford on exact rationals over the arcs.
fn check_certificate(s: &Snapshot, list: &[Commodity], result: &MulticommodityFlow) {
    let a = arcs_of(s);
    let mut len = vec![r(0); a.cap.len()];
    for (u, v, l) in result.lengths() {
        assert!(l.is_positive());
        let (iu, iv) = (
            a.nodes.iter().position(|n| **n == **u).unwrap(),
            a.nodes.iter().position(|n| **n == **v).unwrap(),
        );
        let &(_, _, e) = a
            .arcs
            .iter()
            .find(|&&(x, y, _)| (x, y) == (iu, iv))
            .expect("lengths name existing edges");
        len[e] = l.clone();
    }
    let with_costs = matches!(result.objective(), FlowObjective::MinCost(_))
        && result.status() == LpStatus::Optimal;
    let mut volume = r(0);
    for (e, l) in len.iter().enumerate() {
        volume = &volume + &(l * &Rational::from(a.cap[e]));
    }
    let mut demand = r(0);
    for (k, c) in list.iter().enumerate() {
        let n = a.nodes.len();
        let src = a.nodes.iter().position(|x| *x == c.source).unwrap();
        let dst = a.nodes.iter().position(|x| *x == c.sink).unwrap();
        let mut dist: Vec<Option<Rational>> = vec![None; n];
        dist[src] = Some(r(0));
        let mut changed = true;
        while std::mem::take(&mut changed) {
            for &(u, v, e) in &a.arcs {
                if let Some(du) = dist[u].clone() {
                    let mut w = &du + &len[e];
                    if with_costs {
                        w = &w + &a.cost[e];
                    }
                    if dist[v].as_ref().is_none_or(|dv| w < *dv) {
                        dist[v] = Some(w);
                        changed = true;
                    }
                }
            }
        }
        let z = &result.potentials()[k];
        match (result.objective(), &dist[dst]) {
            (FlowObjective::MaxTotal, Some(d)) => assert!(d + z >= r(1)),
            (FlowObjective::MaxTotal, None) => {}
            (_, Some(d)) => assert!(d >= z),
            (_, None) => {}
        }
        if let Some(d) = &c.demand {
            demand = &demand + &(d * z);
        }
    }
    let bound = match result.objective() {
        FlowObjective::MaxTotal => &volume + &demand,
        FlowObjective::MaxConcurrent => {
            assert!(demand >= r(1));
            volume
        }
        FlowObjective::MinCost(_) => &demand - &volume,
    };
    assert_eq!(&bound, result.bound());
    match result.status() {
        LpStatus::Optimal => assert_eq!(Some(&bound), result.value()),
        _ => assert!(bound.is_positive()),
    }
}

#[test]
fn one_commodity_equals_the_maximum_flow() {
    let mut rng = Rng(42);
    for case in 0..150 {
        let directed = case % 2 == 0;
        let n = rng.int(2, 9) as usize;
        let m = rng.int(0, 3 * n as i64) as usize;
        let s = random_graph(&mut rng, directed, n, m, 9);
        let (a, b) = (rng.int(0, n as i64 - 1), rng.int(0, n as i64 - 1));
        if a == b {
            continue;
        }
        let (src, dst) = (format!("n{a}"), format!("n{b}"));
        let one = [Commodity::new(src.clone(), dst.clone(), None)];
        let got = multicommodity_flow(&s, &one, FlowObjective::MaxTotal).unwrap();
        let dinic = maximum_flow_value(&s, &src, &dst).unwrap();
        assert_eq!(got.value(), Some(&Rational::from(dinic)), "case {case}");
        assert_eq!(
            Some(&Rational::from(max_flow(&s, &src, &dst).unwrap().value())),
            got.value()
        );
        check_certificate(&s, &one, &got);
    }
}

/// The same problem with another capacity, unit cost or demand.
fn changed(rng: &mut Rng, s: &Snapshot, list: &[Commodity]) -> (Snapshot, Vec<Commodity>) {
    let (mut g, mut list) = (s.branch(), list.to_vec());
    let edges = s.edges();
    let (u, v, w) = &edges[rng.int(0, edges.len() as i64 - 1) as usize];
    match rng.int(0, 2) {
        0 => g.set_weight(u, v, (w + rng.int(1, 3) as u64) % 7).unwrap(),
        1 => g.set_edge_attr(u, v, "cost", rng.int(0, 4)).unwrap(),
        _ => {
            let k = rng.int(0, list.len() as i64 - 1) as usize;
            list[k].demand = Some(r(rng.int(0, 7)));
        }
    }
    (g.commit("changed"), list)
}

#[test]
fn random_instances_match_the_arc_formulation() {
    let mut rng = Rng(7);
    let mut changes = Rng(8);
    let mut checked = [0usize; 3];
    let mut accepted = [[0usize; 2]; 3];
    for case in 0..240 {
        let directed = case % 2 == 0;
        let n = rng.int(3, 7) as usize;
        let m = rng.int(n as i64, 3 * n as i64) as usize;
        let s = random_graph(&mut rng, directed, n, m, 6);
        let objective = match case % 3 {
            0 => FlowObjective::MaxTotal,
            1 => FlowObjective::MaxConcurrent,
            _ => FlowObjective::MinCost("cost".into()),
        };
        let k = rng.int(1, 3) as usize;
        let list = commodities(&mut rng, n, k, objective != FlowObjective::MaxTotal);
        let got = match multicommodity_flow(&s, &list, objective.clone()) {
            Ok(got) => got,
            Err(Error::InvalidArgument(m)) if m.contains("positive demand") => continue,
            Err(e) => panic!("case {case}: {e}"),
        };
        let expected = arc_program(&s, &list, &objective);
        match &expected {
            Some(v) => {
                assert_eq!(got.status(), LpStatus::Optimal, "case {case}");
                assert_eq!(got.value(), Some(v), "case {case} {objective:?}");
            }
            None => assert_eq!(got.status(), LpStatus::Infeasible, "case {case}"),
        }
        check_certificate(&s, &list, &got);
        got.verify(&s, &list).unwrap();
        checked[case % 3] += 1;
        let parts = got.clone().into_parts();
        let saved = MulticommodityFlow::from_parts(parts.clone());
        saved.verify(&s, &list).unwrap();
        assert_eq!(saved.into_parts(), parts);
        // One budget for all rounds ends exactly the calls that take more.
        let used = (got.stats().float_pivots + got.stats().exact_pivots) as u32;
        let within = |max| {
            let options = FlowOptions::new().with_max_pivots(Some(max));
            multicommodity_flow_with(&s, &list, objective.clone(), options)
        };
        assert_eq!(within(used).unwrap().into_parts(), parts, "case {case}");
        if used > 0 {
            assert_eq!(
                within(used - 1).unwrap_err(),
                Error::NoConvergence(used - 1)
            );
        }
        // It proves something about another problem only if the answer there is the same.
        for _ in 0..6 {
            let (s, list) = changed(&mut changes, &s, &list);
            let proved = got.verify(&s, &list).is_ok();
            if proved {
                check_certificate(&s, &list, &got);
                let expected = arc_program(&s, &list, &objective);
                assert_eq!(got.value(), expected.as_ref(), "case {case} {objective:?}");
            }
            accepted[case % 3][usize::from(proved)] += 1;
        }
    }
    assert!(checked.iter().all(|&c| c >= 60), "{checked:?}");
    assert!(accepted.iter().flatten().all(|&c| c >= 60), "{accepted:?}");
}

/// Every simple path of a commodity, as arc lists.
fn simple_paths(a: &Arcs, s: usize, t: usize) -> Vec<Vec<usize>> {
    fn walk(
        a: &Arcs,
        x: usize,
        t: usize,
        seen: &mut Vec<bool>,
        path: &mut Vec<usize>,
        out: &mut Vec<Vec<usize>>,
    ) {
        if x == t {
            out.push(path.clone());
            return;
        }
        for (i, &(u, v, _)) in a.arcs.iter().enumerate() {
            if u == x && !seen[v] {
                seen[v] = true;
                path.push(i);
                walk(a, v, t, seen, path, out);
                path.pop();
                seen[v] = false;
            }
        }
    }
    let mut seen = vec![false; a.nodes.len()];
    seen[s] = true;
    let mut out = Vec::new();
    walk(a, s, t, &mut seen, &mut Vec::new(), &mut out);
    out
}

/// Brute force: the best value over the vertices of the path formulation with every path.
fn path_vertices(
    s: &Snapshot,
    list: &[Commodity],
    objective: &FlowObjective,
) -> Option<Option<Rational>> {
    let a = arcs_of(s);
    let index = |x: &str| a.nodes.iter().position(|n| n == x).unwrap();
    // Variables: every path of every commodity, then λ for the concurrent objective.
    let mut vars: Vec<(usize, Vec<usize>)> = Vec::new();
    for (k, c) in list.iter().enumerate() {
        for p in simple_paths(&a, index(&c.source), index(&c.sink)) {
            vars.push((k, p));
        }
    }
    let concurrent = *objective == FlowObjective::MaxConcurrent;
    let nv = vars.len() + usize::from(concurrent);
    if nv > 7 {
        return None; // too large to enumerate
    }
    // Constraints as (coefficients, relation, rhs); every variable is >= 0.
    let mut rows: Vec<(Vec<Rational>, Relation, Rational)> = Vec::new();
    for e in 0..a.cap.len() {
        let coef = vars
            .iter()
            .map(|(_, p)| r(p.iter().filter(|&&i| a.arcs[i].2 == e).count() as i64))
            .chain(concurrent.then(|| r(0)))
            .collect();
        rows.push((coef, Relation::LessEqual, Rational::from(a.cap[e])));
    }
    for (k, c) in list.iter().enumerate() {
        let mine = |j: usize| r(i64::from(vars[j].0 == k));
        let d = c.demand.clone().unwrap_or_else(|| r(0));
        match objective {
            FlowObjective::MaxTotal => {
                if let Some(d) = &c.demand {
                    let coef = (0..vars.len()).map(mine).collect();
                    rows.push((coef, Relation::LessEqual, d.clone()));
                }
            }
            FlowObjective::MaxConcurrent => {
                let mut coef: Vec<Rational> = (0..vars.len()).map(mine).collect();
                coef.push(-d);
                rows.push((coef, Relation::GreaterEqual, r(0)));
            }
            FlowObjective::MinCost(_) => {
                let coef = (0..vars.len()).map(mine).collect();
                rows.push((coef, Relation::Equal, d));
            }
        }
    }
    for j in 0..nv {
        let mut coef = vec![r(0); nv];
        coef[j] = r(1);
        rows.push((coef, Relation::GreaterEqual, r(0)));
    }
    let objective_of = |x: &[Rational]| -> Rational {
        match objective {
            FlowObjective::MaxTotal => x[..vars.len()].iter().fold(r(0), |s, v| &s + v),
            FlowObjective::MaxConcurrent => x[vars.len()].clone(),
            FlowObjective::MinCost(_) => vars.iter().zip(x).fold(r(0), |s, ((_, p), f)| {
                let c = p.iter().fold(r(0), |s, &i| &s + &a.cost[a.arcs[i].2]);
                &s + &(&c * f)
            }),
        }
    };
    let feasible = |x: &[Rational]| {
        rows.iter().all(|(coef, rel, rhs)| {
            let v = coef.iter().zip(x).fold(r(0), |s, (c, x)| &s + &(c * x));
            match rel {
                Relation::LessEqual => v <= *rhs,
                Relation::GreaterEqual => v >= *rhs,
                Relation::Equal => v == *rhs,
            }
        })
    };
    let maximize = !matches!(objective, FlowObjective::MinCost(_));
    let mut best: Option<Rational> = None;
    let mut pick = Vec::new();
    subsets(rows.len(), nv, 0, &mut pick, &mut |chosen| {
        let m: Vec<Vec<Rational>> = chosen.iter().map(|&i| rows[i].0.clone()).collect();
        let b: Vec<Rational> = chosen.iter().map(|&i| rows[i].2.clone()).collect();
        if let Some(x) = gauss(m, b).filter(|x| feasible(x)) {
            let v = objective_of(&x);
            if best
                .as_ref()
                .is_none_or(|b| (maximize && v > *b) || (!maximize && v < *b))
            {
                best = Some(v);
            }
        }
    });
    Some(best)
}

fn subsets(
    total: usize,
    k: usize,
    from: usize,
    pick: &mut Vec<usize>,
    f: &mut impl FnMut(&[usize]),
) {
    if pick.len() == k {
        f(pick);
        return;
    }
    for i in from..total {
        pick.push(i);
        subsets(total, k, i + 1, pick, f);
        pick.pop();
    }
}

fn gauss(mut a: Vec<Vec<Rational>>, mut b: Vec<Rational>) -> Option<Vec<Rational>> {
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

#[test]
fn tiny_instances_match_vertex_enumeration_over_all_paths() {
    let mut rng = Rng(99);
    let mut compared = 0;
    for case in 0..600 {
        let directed = case % 2 == 1;
        let n = rng.int(3, 5) as usize;
        let m = rng.int(2, 5) as usize;
        let s = random_graph(&mut rng, directed, n, m, 5);
        let objective = match case % 3 {
            0 => FlowObjective::MaxTotal,
            1 => FlowObjective::MaxConcurrent,
            _ => FlowObjective::MinCost("cost".into()),
        };
        let k = rng.int(1, 2) as usize;
        let list = commodities(&mut rng, n, k, objective != FlowObjective::MaxTotal);
        let Some(brute) = path_vertices(&s, &list, &objective) else {
            continue;
        };
        let Ok(got) = multicommodity_flow(&s, &list, objective.clone()) else {
            continue; // a concurrent problem without a positive demand
        };
        match brute {
            Some(v) => assert_eq!(got.value(), Some(&v), "case {case} {objective:?}"),
            None => assert_eq!(got.status(), LpStatus::Infeasible, "case {case}"),
        }
        compared += 1;
    }
    assert!(
        compared >= 200,
        "only {compared} instances were small enough"
    );
}

#[test]
fn shared_capacity_and_known_values() {
    // The classic instance where every pair has a path of capacity 1 but the three
    // commodities share a triangle: the maximum concurrent flow is 1/2.
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "c", 1)])
        .unwrap();
    let s = g.commit("triangle");
    let list = [
        Commodity::new("a", "b", Some(r(1))),
        Commodity::new("b", "c", Some(r(1))),
        Commodity::new("a", "c", Some(r(1))),
    ];
    let c = multicommodity_flow(&s, &list, FlowObjective::MaxConcurrent).unwrap();
    assert_eq!(c.value(), Some(&r(1))); // direct edges suffice
    let heavy: Vec<Commodity> = list
        .iter()
        .map(|c| Commodity::new(c.source.clone(), c.sink.clone(), Some(r(2))))
        .collect();
    let c = multicommodity_flow(&s, &heavy, FlowObjective::MaxConcurrent).unwrap();
    assert_eq!(c.value(), Some(&"1/2".parse().unwrap()));
    let total = multicommodity_flow(&s, &heavy, FlowObjective::MaxTotal).unwrap();
    assert_eq!(total.value(), Some(&r(3)));
    check_certificate(&s, &heavy, &c);
    // Directed: two commodities that must share one arc of capacity 3; the min cost routes the
    // cheaper detour for the rest.
    let mut g = Graph::directed();
    g.add_nodes(["s1", "s2", "m", "t1", "t2"]).unwrap();
    g.add_edges([
        ("s1", "m", 5),
        ("s2", "m", 5),
        ("m", "t1", 5),
        ("m", "t2", 5),
    ])
    .unwrap();
    g.add_edges([("s1", "t1", 2), ("s2", "t2", 2)]).unwrap();
    g.set_edge_attr("s1", "t1", "cost", Value::Int(10)).unwrap();
    g.set_edge_attr("s2", "t2", "cost", Value::Float(2.5))
        .unwrap();
    let mut w = g.commit("star").branch();
    w.set_weight("m", "t1", 3).unwrap();
    let s = w.commit("narrow");
    let list = [
        Commodity::new("s1", "t1", Some(r(4))),
        Commodity::new("s2", "t2", Some(r(6))),
    ];
    let cost = multicommodity_flow(&s, &list, FlowObjective::MinCost("cost".into())).unwrap();
    // s1: 3 via m (cost 0), 1 direct (cost 10); s2: 5 via m, 1 direct (2.5).
    assert_eq!(cost.value(), Some(&"25/2".parse().unwrap()));
    assert_eq!(cost.routed(), &[r(4), r(6)]);
    check_certificate(&s, &list, &cost);
    // Too much demand: infeasible with a metric certificate.
    let list = [
        Commodity::new("s1", "t1", Some(r(6))),
        Commodity::new("s2", "t2", Some(r(6))),
    ];
    let infeasible = multicommodity_flow(&s, &list, FlowObjective::MinCost("cost".into())).unwrap();
    assert_eq!(infeasible.status(), LpStatus::Infeasible);
    assert!(infeasible.value().is_none() && infeasible.bound().is_positive());
    check_certificate(&s, &list, &infeasible);
}

/// Demands beyond the range of `f64` leave the floating-point rounds of the master problem without
/// duals. The flows are exact all the same.
#[test]
fn demands_beyond_the_float_range() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 2), ("b", "c", 3), ("a", "c", 4)])
        .unwrap();
    let s = g.commit("triangle");
    let huge: Rational = format!("1{}", "0".repeat(400)).parse().unwrap();
    let list = [
        Commodity::new("a", "c", Some(huge.clone())),
        Commodity::new("a", "b", Some(r(1))),
    ];
    // Six units leave a, and the second commodity's share of them is negligible but not 0.
    let six_of = &r(6) / &(&huge + &r(1));
    for (objective, value) in [
        (FlowObjective::MaxTotal, Some(r(6))),
        (FlowObjective::MaxConcurrent, Some(six_of)),
        (FlowObjective::MinCost("cost".into()), None),
    ] {
        let got = multicommodity_flow(&s, &list, objective).unwrap();
        assert_eq!(got.value(), value.as_ref());
        check_certificate(&s, &list, &got);
    }
}

/// A square grid with capacities of 5 to 30 `unit`s, costs made from 1 to 9 by `cost`, and 30
/// commodities between random nodes with demands of 1 to 6 `unit`s.
fn grid(unit: u64, cost: impl Fn(i64) -> Value) -> (Snapshot, Vec<Commodity>) {
    let mut rng = Rng(269);
    let side = 12;
    let name = |i: usize| format!("n{:02}_{:02}", i / side, i % side);
    let names: Vec<String> = (0..side * side).map(name).collect();
    let mut g = Graph::undirected();
    g.add_nodes(names.iter().map(String::as_str)).unwrap();
    for u in 0..side * side {
        let below = (u + side < side * side).then_some(u + side);
        let right = (u % side + 1 < side).then_some(u + 1);
        for v in below.into_iter().chain(right) {
            let capacity = rng.int(5, 30) as u64 * unit;
            g.add_edge(&names[u], &names[v], capacity).unwrap();
            let c = cost(rng.int(1, 9));
            g.set_edge_attr(&names[u], &names[v], "cost", c).unwrap();
        }
    }
    let list = (0..30)
        .map(|_| {
            let s = rng.int(0, 143);
            let t = (s + rng.int(1, 143)) % 144;
            let demand = &r(rng.int(1, 6)) * &Rational::from(unit);
            Commodity::new(name(s as usize), name(t as usize), Some(demand))
        })
        .collect();
    (g.commit("grid"), list)
}

/// Networks that are too large for the other oracles, where the certificate proves the value: a few
/// rounds are enough, and the exact simplex has nothing to correct, whatever the units are and even
/// where paths differ in cost by less than the rounding error of an `f64`.
#[test]
fn larger_networks_take_few_rounds() {
    let mut values = Vec::new();
    for (unit, tenths) in [(1, false), (1 << 50, false), (1, true)] {
        let (s, list) = grid(unit, |c| match tenths {
            true => Value::Float(c as f64 / 10.0),
            false => Value::Int(c),
        });
        for objective in [
            FlowObjective::MaxTotal,
            FlowObjective::MaxConcurrent,
            FlowObjective::MinCost("cost".into()),
        ] {
            let got = multicommodity_flow(&s, &list, objective.clone()).unwrap();
            assert_eq!(got.status(), LpStatus::Optimal);
            check_certificate(&s, &list, &got);
            let stats = got.stats();
            assert!(
                stats.rounds <= 10 && stats.float_pivots <= 300 && stats.exact_pivots == 0,
                "{objective:?} {unit}: {stats:?}"
            );
            values.push(got.value().unwrap().clone());
        }
    }
    let large = Rational::from(1u64 << 50);
    assert_eq!(values[3], &values[0] * &large);
    assert_eq!(values[4], values[1]);
    assert_eq!(values[5], &values[2] * &large);
    let tenths = &values[8] * &r(10);
    let off = (&tenths - &values[2]).abs();
    assert!(off.is_positive() && off.to_f64() < 1e-9 * values[2].to_f64());
}

/// Where the best paths of all commodities fit together, nobody looks for others.
#[test]
fn flows_without_congestion_take_one_path_each() {
    let (s, mut list) = grid(1, Value::Int);
    for c in &mut list {
        c.demand = c.demand.as_ref().map(|d| d / &r(10));
    }
    let cost = FlowObjective::MinCost("cost".into());
    for objective in [FlowObjective::MaxTotal, cost] {
        let got = multicommodity_flow(&s, &list, objective).unwrap();
        check_certificate(&s, &list, &got);
        let stats = got.stats();
        assert_eq!((stats.columns, stats.rounds), (30, 1), "{stats:?}");
    }
}

/// Demands that all fit or just do not, by less than an `f64` shows or only on a path that costs far
/// more than the others.
#[test]
fn demands_at_the_limit_of_what_can_be_routed() {
    let (one, dear) = (r(1), r(1_000_000_000));
    let hair = &one / &Rational::from(10u64.pow(19));
    // Both commodities use the arc m → n, and the second one has an arc of its own if `detour`.
    let route = |capacity: u64, detour: bool, second: &Rational| {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b", "c", "d", "m", "n"]).unwrap();
        let mut arcs = vec![("a", "m", 9, 1), ("c", "m", 9, 1), ("m", "n", capacity, 1)];
        arcs.extend([("n", "b", 9, 1), ("n", "d", 9, 1)]);
        if detour {
            arcs.push(("c", "d", 9, 1_000_000_000));
        }
        for (u, v, capacity, cost) in arcs {
            g.add_edge(u, v, capacity).unwrap();
            g.set_edge_attr(u, v, "cost", Value::Int(cost)).unwrap();
        }
        let s = g.commit("shared");
        let list = [
            Commodity::new("a", "b", Some(r(1))),
            Commodity::new("c", "d", Some(second.clone())),
        ];
        let cost = FlowObjective::MinCost("cost".into());
        let got = multicommodity_flow(&s, &list, cost).unwrap();
        check_certificate(&s, &list, &got);
        (got.value().cloned(), got.bound().clone())
    };
    let less = &one - &hair;
    assert_eq!(route(2, false, &less).0, Some(&r(3) * &(&one + &less)));
    // What cannot be routed is the bound that the certificate proves.
    assert_eq!(route(2, false, &(&one + &hair)), (None, hair.clone()));
    assert_eq!(route(1, true, &one).0, Some(&r(3) + &dear));
    assert_eq!(route(1, true, &hair).0, Some(&r(3) + &(&dear * &hair)));
}

/// The message of a rejection, without what all of them start with.
/// From whatever flow the search starts, the value is that of the arc formulation and the certificate
/// proves it: the flow of the version before, one for other commodities or another objective, and one that
/// is none at all.
#[test]
fn a_start_changes_nothing_but_the_way_to_the_answer() {
    let mut rng = Rng(905);
    let (mut used, mut partly, mut infeasible) = (0, 0, 0);
    for case in 0..240 {
        let n = rng.int(3, 8) as usize;
        let edges = 3 * n + rng.int(0, 8) as usize;
        let before = random_graph(&mut rng, case % 2 == 0, n, edges, 9);
        let k = rng.int(1, 5) as usize;
        let list = commodities(&mut rng, n, k, true);
        let objectives = [
            FlowObjective::MaxTotal,
            FlowObjective::MaxConcurrent,
            FlowObjective::MinCost("cost".into()),
        ];
        let objective = &objectives[case % 3];
        let Ok(mut earlier) = multicommodity_flow(&before, &list, objective.clone()) else {
            continue; // No demand is positive.
        };
        let (s, mut list) = changed(&mut rng, &before, &list);
        match case % 5 {
            0 => list.reverse(),
            1 => list = commodities(&mut rng, n, k, true),
            2 => earlier = multicommodity_flow(&before, &list, FlowObjective::MaxTotal).unwrap(),
            3 => {
                let mut parts = earlier.into_parts();
                for (u, v, x) in parts.flows.iter_mut().flatten() {
                    *x = r(rng.int(-2, 5));
                    if rng.int(0, 3) == 0 {
                        std::mem::swap(u, v);
                    }
                }
                parts
                    .flows
                    .push(vec![("nowhere".into(), "n1".into(), r(1))]);
                earlier = MulticommodityFlow::from_parts(parts);
            }
            _ => {}
        }
        let options = FlowOptions::new();
        let Ok(got) = multicommodity_flow_from(&s, &list, objective.clone(), &earlier, options)
        else {
            assert!(multicommodity_flow(&s, &list, objective.clone()).is_err());
            continue;
        };
        got.verify(&s, &list).unwrap();
        check_certificate(&s, &list, &got);
        assert_eq!(
            got.value().cloned(),
            arc_program(&s, &list, objective),
            "case {case}"
        );
        let alone = multicommodity_flow(&s, &list, objective.clone()).unwrap();
        assert_eq!((got.value(), got.status()), (alone.value(), alone.status()));
        assert_eq!(alone.stats().start_columns, 0);
        let stats = got.stats();
        assert!(stats.start_columns <= stats.columns);
        used += usize::from(stats.start_columns > 0);
        partly += usize::from((1..stats.columns).contains(&stats.start_columns));
        infeasible += usize::from(got.value().is_none());
    }
    assert!(
        used > 100 && partly > 20 && infeasible > 10,
        "{used} {partly} {infeasible}"
    );
}

/// The paths of an optimal flow carry an optimal flow, so from its own result a problem needs no other
/// path, in whatever order the commodities are. After a closure, few are missing.
#[test]
fn a_flow_goes_on_from_the_paths_of_an_earlier_one() {
    let (s, mut list) = grid(1, Value::Int);
    for objective in [
        FlowObjective::MaxTotal,
        FlowObjective::MaxConcurrent,
        FlowObjective::MinCost("cost".into()),
    ] {
        let options = FlowOptions::new();
        let first = multicommodity_flow(&s, &list, objective.clone()).unwrap();
        list.reverse();
        let again =
            multicommodity_flow_from(&s, &list, objective.clone(), &first, options).unwrap();
        assert_eq!(again.value(), first.value());
        let stats = again.stats();
        assert!(stats.start_columns >= 30 && stats.start_columns <= first.stats().columns);

        let busiest = |f: &MulticommodityFlow| {
            let edges = f.flows().iter().flatten();
            let (u, v, _) = edges.max_by(|a, b| a.2.cmp(&b.2)).unwrap();
            (u.to_string(), v.to_string())
        };
        let (u, v) = busiest(&first);
        let mut g = s.branch();
        g.remove_edge(&u, &v).unwrap();
        let closed = g.commit("closed");
        let alone = multicommodity_flow(&closed, &list, objective.clone()).unwrap();
        let got = multicommodity_flow_from(&closed, &list, objective.clone(), &first, options);
        let got = got.unwrap();
        check_certificate(&closed, &list, &got);
        assert_eq!(got.value(), alone.value());
        let (with, without) = (got.stats(), alone.stats());
        assert!(
            with.start_columns > 25 && with.columns < without.columns,
            "{objective:?}: {with:?} {without:?}"
        );
    }
}

fn rejected(f: &MulticommodityFlow, s: &Snapshot, list: &[Commodity]) -> String {
    match f.verify(s, list) {
        Err(Error::InvalidArgument(m)) => {
            let what = m.strip_prefix("multicommodity flow certificate rejected: ");
            what.expect("a rejection").to_string()
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_plan_is_checked_against_later_versions() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 2), ("b", "c", 2), ("a", "c", 1)])
        .unwrap();
    let cost = |g: &mut Graph, u: &str, v: &str, c: i64| {
        g.set_edge_attr(u, v, "cost", Value::Int(c)).unwrap();
    };
    cost(&mut g, "a", "b", 1);
    cost(&mut g, "b", "c", 1);
    cost(&mut g, "a", "c", 5);
    let monday = g.commit("monday");
    let list = [
        Commodity::new("a", "c", Some(r(3))),
        Commodity::new("c", "a", Some(r(0))), // There is no path, and nothing to send.
    ];
    let plan = multicommodity_flow(&monday, &list, FlowObjective::MinCost("cost".into())).unwrap();
    assert_eq!(plan.value(), Some(&r(9)));
    plan.verify(&monday, &list).unwrap();

    // Another road that does not help, and more room where there is some already.
    let mut later = monday.branch();
    later.add_node("d").unwrap();
    later.add_edges([("a", "d", 9), ("d", "c", 9)]).unwrap();
    cost(&mut later, "a", "d", 5);
    plan.verify(&later.commit("a detour"), &list).unwrap();
    // It is cheaper now: the plan is still possible, but no longer the best.
    cost(&mut later, "a", "d", 1);
    let cheap = later.commit("cheap");
    assert_eq!(
        rejected(&plan, &cheap, &list),
        "commodity 0: its potential violates the dual conditions"
    );
    let better = multicommodity_flow(&cheap, &list, plan.objective().clone()).unwrap();
    assert!(better.value() < plan.value());

    let mut later = monday.branch();
    later.set_weight("a", "b", 1).unwrap();
    assert_eq!(
        rejected(&plan, &later.commit("one lane"), &list),
        "edge (\"a\", \"b\") exceeds its capacity"
    );
    later.set_weight("a", "b", 0).unwrap();
    assert_eq!(
        rejected(&plan, &later.commit("closed"), &list),
        "commodity 0: flow on a missing edge (\"a\", \"b\")"
    );
    later.remove_node("a").unwrap();
    assert_eq!(
        plan.verify(&later.commit("gone"), &list).unwrap_err(),
        Error::NodeNotFound("a".into())
    );
    assert_eq!(
        rejected(&plan, &monday, &list[..1]),
        "the result does not match the problem"
    );
}

#[test]
fn infeasible_demands_are_checked_against_later_versions() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c"]).unwrap();
    g.add_edges([("a", "b", 1), ("b", "c", 5)]).unwrap();
    let s = g.commit("narrow");
    let list = [Commodity::new("a", "c", Some(r(2)))];
    let none = multicommodity_flow(&s, &list, FlowObjective::MinCost("cost".into())).unwrap();
    assert_eq!(none.status(), LpStatus::Infeasible);
    none.verify(&s, &list).unwrap();
    g.set_weight("b", "c", 9).unwrap();
    none.verify(&g.commit("wider elsewhere"), &list).unwrap();
    g.set_weight("a", "b", 2).unwrap();
    // The lengths have another volume now, so the bound is not the one that they prove.
    assert_eq!(
        rejected(&none, &g.commit("wide"), &list),
        "the stated bound does not follow from the certificate"
    );
    let parts = none.into_parts();
    let claims = |change: fn(&mut FlowParts)| {
        let mut parts = parts.clone();
        change(&mut parts);
        rejected(&MulticommodityFlow::from_parts(parts), &s, &list)
    };
    assert_eq!(
        claims(|p| p.routed[0] = r(1)),
        "an infeasible problem has no flow"
    );
    assert_eq!(
        claims(|p| p.value = Some(r(0))),
        "the value does not match the flows"
    );
    assert_eq!(
        claims(|p| p.objective = FlowObjective::MaxTotal),
        "only a min-cost problem can be infeasible"
    );
    assert_eq!(
        claims(|p| {
            p.lengths.clear();
            p.potentials[0] = r(0);
            p.bound = r(0);
        }),
        "the infeasibility margin is not positive"
    );
}

/// Every condition of the check counts: one wrong number in a flow over an undirected edge that two
/// commodities use in opposite directions.
#[test]
fn a_changed_result_is_rejected() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "b", 9), ("b", "c", 4), ("c", "d", 9)])
        .unwrap();
    let s = g.commit("one bridge");
    let list = [
        Commodity::new("a", "d", Some(r(3))),
        Commodity::new("d", "a", Some(r(1))),
        Commodity::new("a", "b", Some(r(0))),
    ];
    let f = multicommodity_flow(&s, &list, FlowObjective::MaxConcurrent).unwrap();
    assert_eq!(f.value(), Some(&r(1)));
    check_certificate(&s, &list, &f);
    let forth = |u: &str, v: &str| f.flows()[0].iter().any(|e| (&*e.0, &*e.1) == (u, v));
    let back = |u: &str, v: &str| f.flows()[1].iter().any(|e| (&*e.0, &*e.1) == (u, v));
    assert!(forth("b", "c") && back("c", "b"));
    type Change = fn(&mut FlowParts);
    let changes: [(Change, &str); 14] = [
        (
            |p| p.status = LpStatus::Unbounded,
            "a flow is never unbounded",
        ),
        (|p| p.value = Some(r(-1)), "λ must be nonnegative"),
        (|p| p.value = None, "λ must be nonnegative"),
        (
            |p| p.value = Some(r(2)),
            "commodity 0: the routed flow violates its demand",
        ),
        (
            |p| p.value = Some(Rational::zero()),
            "the value 0 differs from the certificate's bound 1",
        ),
        (
            |p| p.flows[1][0].2 = r(2),
            "commodity 1: flow is not conserved at a node",
        ),
        (
            |p| p.flows[0].clear(),
            "commodity 0: flow is not conserved at a node",
        ),
        (
            |p| p.flows[0][0].2 = r(-3),
            "commodity 0: flows must be positive",
        ),
        (
            |p| p.flows[0][0].1 = "x".into(),
            "commodity 0: flow on a missing edge (\"a\", \"x\")",
        ),
        (
            |p| {
                p.routed[1] = r(2);
                p.flows[1].iter_mut().for_each(|e| e.2 = r(2));
            },
            "edge (\"b\", \"c\") exceeds its capacity",
        ),
        (
            |p| {
                let (u, v, l) = p.lengths[0].clone();
                p.lengths.push((v, u, l));
            },
            "two lengths of (\"c\", \"b\")",
        ),
        (
            |p| p.lengths[0].2 = r(0),
            "length of (\"b\", \"c\") must be positive",
        ),
        (
            |p| p.potentials[0] = r(1),
            "commodity 0: its potential violates the dual conditions",
        ),
        (
            |p| p.potentials.fill(r(0)),
            "the potentials do not normalize the demands",
        ),
    ];
    for (change, what) in changes {
        let mut parts = f.clone().into_parts();
        change(&mut parts);
        let changed = MulticommodityFlow::from_parts(parts);
        assert_eq!(rejected(&changed, &s, &list), what);
    }
}

#[test]
fn undirected_flows_cancel_and_conserve() {
    let mut rng = Rng(5);
    for _ in 0..40 {
        let s = random_graph(&mut rng, false, 6, 12, 4);
        let list = commodities(&mut rng, 6, 3, false);
        let got = multicommodity_flow(&s, &list, FlowObjective::MaxTotal).unwrap();
        let mut load: BTreeMap<(String, String), Rational> = BTreeMap::new();
        for (k, flows) in got.flows().iter().enumerate() {
            let mut balance: BTreeMap<String, Rational> = BTreeMap::new();
            for (u, v, f) in flows {
                // Never both directions of one edge for one commodity.
                assert!(!flows.iter().any(|(x, y, _)| x == v && y == u));
                let key = if u <= v {
                    (u.to_string(), v.to_string())
                } else {
                    (v.to_string(), u.to_string())
                };
                let e = load.entry(key).or_insert_with(|| r(0));
                *e = &*e + f;
                let b = balance.entry(u.to_string()).or_insert_with(|| r(0));
                *b = &*b + f;
                let b = balance.entry(v.to_string()).or_insert_with(|| r(0));
                *b = &*b - f;
            }
            for (node, b) in balance {
                let expected = if node == list[k].source {
                    got.routed()[k].clone()
                } else if node == list[k].sink {
                    -&got.routed()[k]
                } else {
                    r(0)
                };
                assert_eq!(b, expected);
            }
        }
        for ((u, v), l) in load {
            assert!(l <= Rational::from(s.weight(&u, &v).unwrap()));
        }
    }
}

#[test]
fn invalid_requests_are_rejected() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edge("a", "b", 3).unwrap();
    let s = g.commit("pair");
    let bad = |list: &[Commodity], objective: FlowObjective| {
        multicommodity_flow(&s, list, objective).unwrap_err()
    };
    assert_eq!(
        bad(&[Commodity::new("a", "x", None)], FlowObjective::MaxTotal),
        Error::NodeNotFound("x".into())
    );
    assert!(matches!(
        bad(&[Commodity::new("a", "a", None)], FlowObjective::MaxTotal),
        Error::InvalidArgument(_)
    ));
    assert!(matches!(
        bad(
            &[Commodity::new("a", "b", Some(r(-1)))],
            FlowObjective::MaxTotal
        ),
        Error::InvalidArgument(_)
    ));
    assert!(matches!(
        bad(
            &[Commodity::new("a", "b", None)],
            FlowObjective::MaxConcurrent
        ),
        Error::InvalidArgument(_)
    ));
    assert!(matches!(
        bad(
            &[Commodity::new("a", "b", Some(r(0)))],
            FlowObjective::MaxConcurrent
        ),
        Error::InvalidArgument(_)
    ));
    let mut w = s.branch();
    w.set_edge_attr("a", "b", "cost", Value::Str("cheap".into()))
        .unwrap();
    let t = w.commit("bad cost");
    assert!(matches!(
        multicommodity_flow(
            &t,
            &[Commodity::new("a", "b", Some(r(1)))],
            FlowObjective::MinCost("cost".into())
        ),
        Err(Error::InvalidArgument(_))
    ));
    let mut w = s.branch();
    w.set_edge_attr("a", "b", "cost", Value::Int(-2)).unwrap();
    let t = w.commit("negative cost");
    assert!(matches!(
        multicommodity_flow(
            &t,
            &[Commodity::new("a", "b", Some(r(1)))],
            FlowObjective::MinCost("cost".into())
        ),
        Err(Error::InvalidArgument(_))
    ));
    // Zero demands, unreachable sinks and no commodities are fine.
    let ok = multicommodity_flow(
        &s,
        &[
            Commodity::new("b", "a", Some(r(5))),
            Commodity::new("a", "b", Some(r(0))),
        ],
        FlowObjective::MaxTotal,
    )
    .unwrap();
    assert_eq!(ok.value(), Some(&r(0)));
    assert_eq!(
        multicommodity_flow(&s, &[], FlowObjective::MaxTotal)
            .unwrap()
            .value(),
        Some(&r(0))
    );
    let stuck = multicommodity_flow(
        &s,
        &[
            Commodity::new("b", "a", Some(r(5))),
            Commodity::new("a", "b", Some(r(1))),
        ],
        FlowObjective::MaxConcurrent,
    )
    .unwrap();
    assert_eq!(stuck.value(), Some(&r(0)));
}
