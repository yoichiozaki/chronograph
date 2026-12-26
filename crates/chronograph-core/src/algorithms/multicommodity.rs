//! Multicommodity flows: several commodities share the edge capacities of one snapshot.
//!
//! Path-based column generation (Ford and Fulkerson, *A suggested computation for maximal
//! multi-commodity network flows*, 1958) on the exact linear-programming solver of
//! [`crate::lp`]. The restricted master problem holds the paths found so far; pricing finds,
//! for each commodity, a shortest path under the master problem's dual edge prices. Rounds price
//! with floating-point duals while that finds paths; then the master problem is solved exactly,
//! priced again with its exact duals (shortest paths on exact rational lengths), and the
//! process stops only when no path of any commodity has a negative reduced cost in exact
//! arithmetic. The final duals are the certificate: edge lengths under which every path is
//! long enough, so the dual bound they prove equals the flow's value. Every result is checked
//! against its certificate before it is returned.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashSet};
use std::sync::Arc;

use super::for_each_attributed_edge;
use super::frozen::Frozen;
use crate::attrs::Value;
use crate::bigint::BigInt;
use crate::cancel::{Ticker, poll_by};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::lp::simplex::{Form, Hint, Phase, Simplex, State, guide};
use crate::lp::{LpStatus, Outcome, exact_outcome};
use crate::rational::Rational;

/// One commodity of a [`multicommodity_flow`]: flow from `source` to `sink`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commodity {
    /// Where the commodity's flow starts.
    pub source: String,
    /// Where it ends.
    pub sink: String,
    /// Its demand: an upper bound on its flow for [`FlowObjective::MaxTotal`] (`None`: no
    /// bound), and required by the other objectives.
    pub demand: Option<Rational>,
}

impl Commodity {
    /// A commodity from `source` to `sink` with an optional demand.
    pub fn new(
        source: impl Into<String>,
        sink: impl Into<String>,
        demand: Option<Rational>,
    ) -> Self {
        Commodity {
            source: source.into(),
            sink: sink.into(),
            demand,
        }
    }
}

/// What a [`multicommodity_flow`] optimizes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FlowObjective {
    /// The largest total flow, each commodity at most its demand when one is given.
    MaxTotal,
    /// The largest `λ` such that `λ` times every demand can be routed at once (the maximum
    /// concurrent flow).
    MaxConcurrent,
    /// Every demand routed in full at the least total cost; unit costs per edge come from the
    /// named edge attribute (an `int` or a finite `float`, nonnegative; an edge without it
    /// costs 0).
    MinCost(String),
}

impl FlowObjective {
    /// `"max_total"`, `"max_concurrent"` or `"min_cost"`.
    pub fn as_str(&self) -> &'static str {
        match self {
            FlowObjective::MaxTotal => "max_total",
            FlowObjective::MaxConcurrent => "max_concurrent",
            FlowObjective::MinCost(_) => "min_cost",
        }
    }
}

/// Work done by a [`multicommodity_flow`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MulticommodityStats {
    /// Pricing rounds (one shortest-path search per distinct source each).
    pub rounds: u64,
    /// Rounds whose master problem was solved and priced in exact arithmetic.
    pub exact_rounds: u64,
    /// Paths generated (columns of the master problem).
    pub columns: u64,
    /// Rows of the final master problem: the commodities with a constraint and the edges some
    /// generated path uses.
    pub rows: u64,
    /// Pivots of the floating-point simplex, all rounds.
    pub float_pivots: u64,
    /// Pivots of the exact simplex, all rounds.
    pub exact_pivots: u64,
}

/// An edge `(u, v)` with an exact rational value.
pub type RationalEdge = (Arc<str>, Arc<str>, Rational);

/// The exact result of [`multicommodity_flow`] with its certificate.
///
/// The certificate is a pair of edge `lengths` (nonnegative, listed where positive) and one
/// `potential` per commodity, over the edges of positive capacity (self-loops and edges of
/// capacity 0 carry nothing and take no part). Writing `dist(k)` for the shortest
/// `source_k → sink_k` distance under the lengths (plus the unit costs for
/// [`FlowObjective::MinCost`]), `c_e` for capacities and `d_k` for demands:
///
/// | Objective | Conditions | `bound` |
/// |---|---|---|
/// | max total | `dist(k) + potential_k >= 1`, `potential_k >= 0` (0 without a demand) | `Σ c_e length_e + Σ d_k potential_k` |
/// | max concurrent | `dist(k) >= potential_k >= 0`, `Σ d_k potential_k >= 1` | `Σ c_e length_e` |
/// | min cost | `dist(k) >= potential_k` | `Σ d_k potential_k - Σ c_e length_e` |
/// | min cost, infeasible | `dist(k) >= potential_k` without costs | `Σ d_k potential_k - Σ c_e length_e > 0` |
///
/// By weak duality the bound limits every feasible flow (from above when maximizing, from below
/// for costs); an optimal result has `bound == value`. For an infeasible min-cost problem the
/// positive bound shows that the demands, measured in the lengths, exceed the capacity volume.
#[derive(Clone, Debug)]
pub struct MulticommodityFlow {
    objective: FlowObjective,
    status: LpStatus,
    value: Option<Rational>,
    routed: Vec<Rational>,
    flows: Vec<Vec<RationalEdge>>,
    lengths: Vec<RationalEdge>,
    potentials: Vec<Rational>,
    bound: Rational,
    stats: MulticommodityStats,
}

impl MulticommodityFlow {
    /// The objective solved.
    pub fn objective(&self) -> &FlowObjective {
        &self.objective
    }

    /// [`LpStatus::Optimal`], or [`LpStatus::Infeasible`] for a min-cost problem whose demands
    /// cannot all be routed.
    pub fn status(&self) -> LpStatus {
        self.status
    }

    /// The optimal total flow, `λ` or total cost; `None` if infeasible.
    pub fn value(&self) -> Option<&Rational> {
        self.value.as_ref()
    }

    /// Flow routed per commodity, in input order (for the concurrent objective at least `λ`
    /// times the demand).
    pub fn routed(&self) -> &[Rational] {
        &self.routed
    }

    /// Per commodity, in input order: the positive flow on each edge as `(u, v, flow)` in the
    /// direction it runs, sorted (opposite flows of one commodity on an undirected edge cancel).
    pub fn flows(&self) -> &[Vec<RationalEdge>] {
        &self.flows
    }

    /// The certificate's edge lengths, positive ones only, as `(u, v, length)` sorted (`u <= v`
    /// for undirected edges).
    pub fn lengths(&self) -> &[RationalEdge] {
        &self.lengths
    }

    /// The certificate's potential per commodity, in input order.
    pub fn potentials(&self) -> &[Rational] {
        &self.potentials
    }

    /// The dual bound the certificate proves (see the type documentation).
    pub fn bound(&self) -> &Rational {
        &self.bound
    }

    /// Work counters.
    pub fn stats(&self) -> MulticommodityStats {
        self.stats
    }

    /// Checks the flows and the certificate against the problem in exact arithmetic, with its
    /// own shortest-path searches: `Ok(())`, or [`Error::InvalidArgument`] naming the first
    /// failed condition. [`multicommodity_flow`] calls it before returning.
    pub fn verify(&self, snapshot: &Snapshot, commodities: &[Commodity]) -> Result<()> {
        let g = snapshot.frozen();
        let problem = Problem::new(snapshot, &g, commodities, &self.objective)?;
        check(&problem, self)
    }
}

/// The edges of positive capacity, as arcs for searches.
struct Network {
    directed: bool,
    start: Vec<usize>,
    to: Vec<u32>,
    edge: Vec<u32>,
    /// Edge endpoints (`u < v` if undirected) and capacities.
    ends: Vec<(u32, u32)>,
    cap: Vec<u64>,
}

impl Network {
    fn new(g: &Frozen) -> Network {
        let n = g.n();
        let (offsets, targets, weights) = g.out_arrays();
        let mut entry_edge = vec![u32::MAX; targets.len()];
        let mut ends = Vec::new();
        let mut cap = Vec::new();
        for u in 0..n {
            g.tick();
            for e in offsets[u]..offsets[u + 1] {
                let v = targets[e] as usize;
                if u == v || weights[e] == 0 || (!g.directed && v < u) {
                    continue;
                }
                entry_edge[e] = ends.len() as u32;
                ends.push((u as u32, v as u32));
                cap.push(weights[e]);
            }
        }
        if !g.directed {
            for u in 0..n {
                for e in offsets[u]..offsets[u + 1] {
                    g.tick();
                    let v = targets[e] as usize;
                    if v < u && weights[e] != 0 {
                        let row = &targets[offsets[v]..offsets[v + 1]];
                        let at = row.binary_search(&(u as u32)).expect("symmetric adjacency");
                        entry_edge[e] = entry_edge[offsets[v] + at];
                    }
                }
            }
        }
        let mut start = vec![0];
        let (mut to, mut edge) = (Vec::new(), Vec::new());
        for u in 0..n {
            g.tick();
            for e in offsets[u]..offsets[u + 1] {
                if entry_edge[e] != u32::MAX {
                    to.push(targets[e]);
                    edge.push(entry_edge[e]);
                }
            }
            start.push(to.len());
        }
        Network {
            directed: g.directed,
            start,
            to,
            edge,
            ends,
            cap,
        }
    }

    fn n(&self) -> usize {
        self.start.len() - 1
    }

    /// The edge from `u` to `v`, if it has positive capacity.
    fn find(&self, u: usize, v: usize) -> Option<u32> {
        let row = &self.to[self.start[u]..self.start[u + 1]];
        row.binary_search(&(v as u32))
            .ok()
            .map(|i| self.edge[self.start[u] + i])
    }
}

/// A validated problem: the network, the commodities as node indexes and the unit costs.
struct Problem<'a> {
    g: &'a Frozen,
    net: Network,
    objective: FlowObjective,
    /// `(source, sink, demand)` per commodity.
    commodities: Vec<(usize, usize, Option<Rational>)>,
    /// Unit cost per edge (min cost only; zeros otherwise).
    cost: Vec<Rational>,
}

fn cost_value(value: &Value) -> Option<Rational> {
    let r = match value {
        Value::Int(i) => Rational::from(*i),
        Value::Float(x) => Rational::from_f64(*x)?,
        _ => return None,
    };
    (!r.is_negative()).then_some(r)
}

impl<'a> Problem<'a> {
    fn new(
        snapshot: &Snapshot,
        g: &'a Frozen,
        commodities: &[Commodity],
        objective: &FlowObjective,
    ) -> Result<Self> {
        let net = Network::new(g);
        let mut list = Vec::with_capacity(commodities.len());
        for (k, c) in commodities.iter().enumerate() {
            let (s, t) = (g.index(&c.source)?, g.index(&c.sink)?);
            if s == t {
                return Err(Error::InvalidArgument(format!(
                    "commodity {k}: source and sink must differ"
                )));
            }
            if c.demand.as_ref().is_some_and(Rational::is_negative) {
                return Err(Error::InvalidArgument(format!(
                    "commodity {k}: the demand must be nonnegative"
                )));
            }
            if c.demand.is_none() && *objective != FlowObjective::MaxTotal {
                return Err(Error::InvalidArgument(format!(
                    "commodity {k}: the {} objective needs a demand for every commodity",
                    objective.as_str()
                )));
            }
            list.push((s, t, c.demand.clone()));
        }
        if *objective == FlowObjective::MaxConcurrent
            && list
                .iter()
                .all(|(_, _, d)| d.as_ref().is_none_or(Rational::is_zero))
        {
            return Err(Error::InvalidArgument(
                "the maximum concurrent flow needs a commodity with a positive demand".into(),
            ));
        }
        let mut cost = vec![Rational::zero(); net.ends.len()];
        if let FlowObjective::MinCost(name) = objective {
            if snapshot.is_multigraph() {
                return Err(Error::InvalidArgument(
                    "minimum-cost multicommodity flows read edge costs from attributes, which \
                     needs a graph without parallel edges"
                        .into(),
                ));
            }
            for_each_attributed_edge(snapshot, g, |u, v, attrs| {
                let Some(value) = attrs.get(name.as_str()) else {
                    return Ok(());
                };
                let c = cost_value(value).ok_or_else(|| {
                    Error::InvalidArgument(format!(
                        "edge ({:?}, {:?}): attribute {name:?} must be a nonnegative int or \
                         finite float, got {value}",
                        &*g.ids[u], &*g.ids[v]
                    ))
                })?;
                if let Some(e) = net.find(u, v) {
                    cost[e as usize] = c;
                }
                Ok(())
            })?;
        }
        Ok(Problem {
            g,
            net,
            objective: objective.clone(),
            commodities: list,
            cost,
        })
    }

    /// Whether commodity `k` takes part in the master problem (a zero demand routes nothing).
    fn active(&self, k: usize) -> bool {
        self.commodities[k].2.as_ref().is_none_or(|d| !d.is_zero())
    }
}

/// Dijkstra keys.
trait Key: Clone + Ord {
    fn zero() -> Self;
    fn plus(&self, other: &Self) -> Self;
}

impl Key for u128 {
    fn zero() -> Self {
        0
    }
    fn plus(&self, other: &Self) -> Self {
        self + other
    }
}

impl Key for Rational {
    fn zero() -> Self {
        Rational::zero()
    }
    fn plus(&self, other: &Self) -> Self {
        self + other
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct F(f64);

impl Eq for F {}

impl PartialOrd for F {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for F {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl Key for F {
    fn zero() -> Self {
        F(0.0)
    }
    fn plus(&self, other: &Self) -> Self {
        F(self.0 + other.0)
    }
}

/// Shortest distances from `s` under `len` per edge, and the arc into each reached node.
/// Ties go to the smaller node index; a label changes only on strict improvement.
fn dijkstra<K: Key>(net: &Network, s: usize, len: &[K]) -> (Vec<Option<K>>, Vec<u32>) {
    let ticker = Ticker::new();
    let n = net.n();
    let mut dist: Vec<Option<K>> = vec![None; n];
    let mut via = vec![u32::MAX; n];
    let mut done = vec![false; n];
    let mut heap = BinaryHeap::new();
    dist[s] = Some(K::zero());
    heap.push(Reverse((K::zero(), s as u32)));
    while let Some(Reverse((d, x))) = heap.pop() {
        ticker.tick();
        let x = x as usize;
        if done[x] {
            continue;
        }
        done[x] = true;
        for a in net.start[x]..net.start[x + 1] {
            let y = net.to[a] as usize;
            if done[y] {
                continue;
            }
            let nd = d.plus(&len[net.edge[a] as usize]);
            if dist[y].as_ref().is_none_or(|old| nd < *old) {
                dist[y] = Some(nd.clone());
                via[y] = a as u32;
                heap.push(Reverse((nd, y as u32)));
            }
        }
    }
    (dist, via)
}

/// The tail of arc `a`.
fn tail(net: &Network, a: usize) -> usize {
    net.start.partition_point(|&s| s <= a) - 1
}

/// The arcs of the search-tree path from the search's source to `t`, in travel order.
fn tree_path(net: &Network, via: &[u32], s: usize, t: usize) -> Vec<u32> {
    let ticker = Ticker::new();
    let mut arcs = Vec::new();
    let mut v = t;
    while v != s {
        ticker.tick();
        let a = via[v] as usize;
        arcs.push(a as u32);
        v = tail(net, a);
    }
    arcs.reverse();
    arcs
}

/// Exact shortest distances under rational lengths: on integers when a common denominator
/// keeps every scaled length within 64 bits, otherwise on rationals.
fn exact_distances(net: &Network, s: usize, len: &[Rational]) -> (Vec<Option<Rational>>, Vec<u32>) {
    let ticker = Ticker::new();
    let mut lcm = BigInt::one();
    for l in len {
        ticker.tick();
        let d = l.denom();
        if !d.is_one() {
            let g = lcm.gcd(d);
            lcm = &lcm * &d.div_rem(&g).expect("nonzero").0;
        }
    }
    let scaled: Option<Vec<u128>> = len
        .iter()
        .map(|l| {
            ticker.tick();
            let factor = lcm.div_rem(l.denom()).expect("nonzero").0;
            (l.numer() * &factor).to_u64().map(u128::from)
        })
        .collect();
    match scaled {
        Some(ints) => {
            let (dist, via) = dijkstra(net, s, &ints);
            let unscale = |d: u128| Rational::new(BigInt::from(d), lcm.clone()).expect("positive");
            (dist.into_iter().map(|d| d.map(unscale)).collect(), via)
        }
        None => dijkstra(net, s, len),
    }
}

/// A generated path: its commodity and its arcs in travel order.
struct PathColumn {
    commodity: usize,
    arcs: Vec<u32>,
}

/// The column generation state.
struct Master<'p, 'a> {
    p: &'p Problem<'a>,
    /// Row of each commodity constraint (`None`: no constraint).
    crow: Vec<Option<usize>>,
    /// Row of each edge some path uses, in the order rows were created.
    erow: Vec<Option<usize>>,
    edge_of_row: Vec<u32>,
    commodity_rows: usize,
    /// Special columns before the paths: `λ` (concurrent) or one artificial per commodity
    /// (min cost).
    specials: usize,
    paths: Vec<PathColumn>,
    seen: HashSet<(usize, Vec<u32>)>,
    hint: Hint,
    stats: MulticommodityStats,
}

impl<'p, 'a> Master<'p, 'a> {
    fn new(p: &'p Problem<'a>) -> Self {
        let k = p.commodities.len();
        let mut crow = vec![None; k];
        let mut rows = 0;
        for (i, (_, _, d)) in p.commodities.iter().enumerate() {
            if p.active(i) && (d.is_some() || p.objective != FlowObjective::MaxTotal) {
                crow[i] = Some(rows);
                rows += 1;
            }
        }
        let specials = match p.objective {
            FlowObjective::MaxTotal => 0,
            FlowObjective::MaxConcurrent => 1,
            FlowObjective::MinCost(_) => k,
        };
        let mut hint = Hint {
            cols: Vec::new(),
            rows: vec![State::Basic; rows],
        };
        hint.cols.resize(specials, State::Lower);
        Master {
            p,
            crow,
            erow: vec![None; p.net.ends.len()],
            edge_of_row: Vec::new(),
            commodity_rows: rows,
            specials,
            paths: Vec::new(),
            seen: HashSet::new(),
            hint,
            stats: MulticommodityStats::default(),
        }
    }

    fn rows(&self) -> usize {
        self.commodity_rows + self.edge_of_row.len()
    }

    fn path_cost(&self, path: &PathColumn) -> Rational {
        path.arcs.iter().fold(Rational::zero(), |s, &a| {
            &s + &self.p.cost[self.p.net.edge[a as usize] as usize]
        })
    }

    /// Adds a path unless known; returns whether it was new.
    fn add(&mut self, commodity: usize, arcs: Vec<u32>) -> bool {
        if !self.seen.insert((commodity, arcs.clone())) {
            return false;
        }
        for &a in &arcs {
            let e = self.p.net.edge[a as usize] as usize;
            if self.erow[e].is_none() {
                self.erow[e] = Some(self.rows());
                self.edge_of_row.push(e as u32);
                self.hint.rows.push(State::Basic);
            }
        }
        self.paths.push(PathColumn { commodity, arcs });
        self.hint.cols.push(State::Lower);
        self.stats.columns += 1;
        true
    }

    /// The restricted master problem in computational form (a minimization).
    fn form(&self, phase: Phase) -> Form<Rational> {
        let p = self.p;
        let m = self.rows();
        let one = Rational::one();
        let mut start = vec![0];
        let (mut index, mut value) = (Vec::new(), Vec::new());
        let mut cost = Vec::new();
        let (mut lower, mut upper) = (Vec::new(), Vec::new());
        match &p.objective {
            FlowObjective::MaxTotal => {}
            FlowObjective::MaxConcurrent => {
                for (k, row) in self.crow.iter().enumerate() {
                    if let Some(r) = row {
                        index.push(*r as u32);
                        value.push(p.commodities[k].2.clone().expect("a demand"));
                    }
                }
                start.push(index.len());
                cost.push(-&one);
                lower.push(Some(Rational::zero()));
                upper.push(None);
            }
            FlowObjective::MinCost(_) => {
                for row in &self.crow {
                    if let Some(r) = row {
                        index.push(*r as u32);
                        value.push(one.clone());
                    }
                    start.push(index.len());
                    lower.push(Some(Rational::zero()));
                    if phase == Phase::One {
                        cost.push(one.clone());
                        upper.push(None);
                    } else {
                        cost.push(Rational::zero());
                        upper.push(Some(Rational::zero()));
                    }
                }
            }
        }
        for path in &self.paths {
            poll_by(1 + path.arcs.len());
            if let Some(r) = self.crow[path.commodity] {
                index.push(r as u32);
                value.push(match p.objective {
                    FlowObjective::MaxConcurrent => -&one,
                    _ => one.clone(),
                });
            }
            for &a in &path.arcs {
                let e = p.net.edge[a as usize] as usize;
                index.push(self.erow[e].expect("rows exist for path edges") as u32);
                value.push(one.clone());
            }
            start.push(index.len());
            cost.push(match (&p.objective, phase) {
                (FlowObjective::MaxTotal, _) => -&one,
                (FlowObjective::MaxConcurrent, _) | (FlowObjective::MinCost(_), Phase::One) => {
                    Rational::zero()
                }
                (FlowObjective::MinCost(_), Phase::Two) => self.path_cost(path),
            });
            lower.push(Some(Rational::zero()));
            upper.push(None);
        }
        let n = cost.len();
        cost.extend(std::iter::repeat_n(Rational::zero(), m));
        for (k, row) in self.crow.iter().enumerate() {
            if row.is_some() {
                let d = p.commodities[k].2.clone();
                let (l, u) = match p.objective {
                    FlowObjective::MaxTotal => (None, d),
                    FlowObjective::MaxConcurrent => (None, Some(Rational::zero())),
                    FlowObjective::MinCost(_) => (d.clone(), d),
                };
                lower.push(l);
                upper.push(u);
            }
        }
        for &e in &self.edge_of_row {
            lower.push(None);
            upper.push(Some(Rational::from(p.net.cap[e as usize])));
        }
        Form {
            m,
            n,
            start,
            index,
            value,
            cost,
            lower,
            upper,
        }
    }

    /// Prices every active commodity under per-edge lengths `len` and thresholds `theta`
    /// (a path improves when it is shorter than its commodity's threshold); adds the improving
    /// shortest paths. Returns how many were new.
    fn price<K: Key>(
        &mut self,
        len: &[K],
        theta: &[Option<K>],
        distances: impl Fn(&Network, usize, &[K]) -> (Vec<Option<K>>, Vec<u32>),
    ) -> usize {
        let p = self.p;
        let mut sources: Vec<usize> = (0..p.commodities.len())
            .filter(|&k| p.active(k) && theta[k].is_some())
            .map(|k| p.commodities[k].0)
            .collect();
        sources.sort_unstable();
        sources.dedup();
        let mut added = 0;
        for s in sources {
            let (dist, via) = distances(&p.net, s, len);
            for k in 0..p.commodities.len() {
                let (ks, t, _) = &p.commodities[k];
                if *ks != s || !p.active(k) {
                    continue;
                }
                let (Some(d), Some(th)) = (&dist[*t], &theta[k]) else {
                    continue;
                };
                if d < th {
                    let arcs = tree_path(&p.net, &via, s, *t);
                    added += usize::from(self.add(k, arcs));
                }
            }
        }
        added
    }

    /// The pricing lengths and thresholds of `phase` from duals `y` of the master problem:
    /// lengths `base + price` per edge, thresholds per commodity (`None`: never improving).
    fn pricing<T: Dual>(&self, y: &[T], phase: Phase) -> (Vec<T>, Vec<Option<T>>) {
        let p = self.p;
        let mut len: Vec<T> = match (&p.objective, phase) {
            (FlowObjective::MinCost(_), Phase::Two) => p.cost.iter().map(T::of).collect(),
            _ => vec![T::of(&Rational::zero()); p.net.ends.len()],
        };
        for (r, &e) in self.edge_of_row.iter().enumerate() {
            let price = y[self.commodity_rows + r].price();
            len[e as usize] = len[e as usize].plus(&price);
        }
        let theta = (0..p.commodities.len())
            .map(|k| {
                if !p.active(k) {
                    return None;
                }
                let yk = self.crow[k].map(|r| y[r].clone());
                let one = T::of(&Rational::one());
                Some(match p.objective {
                    // 1 - z_k with z_k = -y_k
                    FlowObjective::MaxTotal => match yk {
                        Some(v) => one.plus(&v),
                        None => one,
                    },
                    // z_k = -y_k
                    FlowObjective::MaxConcurrent => yk.expect("a row").price(),
                    FlowObjective::MinCost(_) => yk.expect("a row"),
                })
            })
            .collect();
        (len, theta)
    }
}

/// Dual values of the master problem, in floating point or exact.
trait Dual: Clone {
    fn of(r: &Rational) -> Self;
    fn plus(&self, other: &Self) -> Self;
    /// `-self`, the price of a `<=` row (clamped at zero for floating-point noise).
    fn price(&self) -> Self;
}

impl Dual for f64 {
    fn of(r: &Rational) -> Self {
        r.to_f64()
    }
    fn plus(&self, other: &Self) -> Self {
        self + other
    }
    fn price(&self) -> Self {
        (-self).max(0.0)
    }
}

impl Dual for Rational {
    fn of(r: &Rational) -> Self {
        r.clone()
    }
    fn plus(&self, other: &Self) -> Self {
        self + other
    }
    fn price(&self) -> Self {
        -self
    }
}

/// The maximum total, maximum concurrent or minimum-cost multicommodity flow of `snapshot`,
/// with edge weights as capacities (an undirected edge's capacity is shared by both
/// directions and all commodities), exactly, with a checked certificate (see
/// [`MulticommodityFlow`]). One commodity with [`FlowObjective::MaxTotal`] and no demand gives
/// exactly [`crate::algorithms::maximum_flow_value`].
///
/// [`Error::NodeNotFound`] for unknown endpoints; [`Error::InvalidArgument`] for a commodity
/// whose source is its sink, a negative demand, a missing demand where the objective needs one,
/// a concurrent problem without a positive demand, an invalid cost attribute or a min-cost
/// problem on a multigraph.
///
/// ```
/// use chronograph_core::{Graph, Rational};
/// use chronograph_core::algorithms::{Commodity, FlowObjective, multicommodity_flow};
///
/// // Two commodities cross the edges b-c and a-d, of capacity 4 together.
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c", "d"])?;
/// g.add_edges([("a", "b", 2), ("b", "c", 3), ("c", "d", 2), ("a", "d", 1)])?;
/// let s = g.commit("network");
/// let pair = [
///     Commodity::new("a", "c", Some(Rational::from(3))),
///     Commodity::new("b", "d", Some(Rational::from(2))),
/// ];
/// let best = multicommodity_flow(&s, &pair, FlowObjective::MaxConcurrent)?;
/// assert_eq!(best.value(), Some(&"4/5".parse()?)); // 5 units of demand against capacity 4
/// assert_eq!(best.bound(), best.value().unwrap()); // the certificate proves it
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn multicommodity_flow(
    snapshot: &Snapshot,
    commodities: &[Commodity],
    objective: FlowObjective,
) -> Result<MulticommodityFlow> {
    let g = snapshot.frozen();
    let problem = Problem::new(snapshot, &g, commodities, &objective)?;
    let result = solve(&problem)?;
    check(&problem, &result)?;
    Ok(result)
}

/// Rounds priced with floating-point duals before every round is exact.
const FLOAT_ROUND_LIMIT: u64 = 2000;

fn solve(p: &Problem<'_>) -> Result<MulticommodityFlow> {
    let mut master = Master::new(p);
    // Seed: a fewest-edge path per commodity.
    let hops = vec![1u128; p.net.ends.len()];
    let seed: Vec<Option<u128>> = vec![Some(u128::MAX); p.commodities.len()];
    master.price(&hops, &seed, dijkstra::<u128>);
    let phases: &[Phase] = match p.objective {
        FlowObjective::MinCost(_) => &[Phase::One, Phase::Two],
        _ => &[Phase::Two],
    };
    let mut last: Option<(Vec<Rational>, Vec<Rational>)> = None;
    for &phase in phases {
        let (x, y) = column_generation(&mut master, phase)?;
        if phase == Phase::One {
            // Phase 1 minimizes the artificial flow: positive means infeasible.
            let artificial = x[..master.specials]
                .iter()
                .fold(Rational::zero(), |s, v| &s + v);
            if artificial.is_positive() {
                return Ok(infeasible(&master, &y));
            }
        }
        last = Some((x, y));
    }
    let (x, y) = last.expect("one phase ran");
    Ok(optimal(&master, &x, &y))
}

/// Column generation for one phase until exact pricing finds no improving path; returns the
/// exact master solution and duals (computational form).
fn column_generation(
    master: &mut Master<'_, '_>,
    phase: Phase,
) -> Result<(Vec<Rational>, Vec<Rational>)> {
    let mut float_rounds = 0;
    loop {
        master.stats.rounds += 1;
        let form = master.form(phase);
        if float_rounds < FLOAT_ROUND_LIMIT {
            float_rounds += 1;
            let found = guide(&form, Some(&master.hint));
            master.stats.float_pivots += found.work.pivots;
            if let Some(basis) = found.basis {
                master.hint = basis;
            }
            // Without floating-point duals the round goes on in exact arithmetic.
            if let Some(y) = found.duals {
                let (len, theta) = master.pricing(&y, phase);
                let len: Vec<F> = len.into_iter().map(F).collect();
                // Only clearly improving paths: tolerance against rounding in the duals.
                let theta: Vec<Option<F>> = theta
                    .into_iter()
                    .map(|t| t.map(|t| F(t - 1e-9 * (1.0 + t.abs()))))
                    .collect();
                if master.price(&len, &theta, dijkstra::<F>) > 0 {
                    continue;
                }
            }
        }
        master.stats.exact_rounds += 1;
        let mut ex = Simplex::<Rational>::new(&form, Some(&master.hint));
        let outcome = exact_outcome(&mut ex);
        master.stats.exact_pivots += ex.work.pivots;
        master.hint = ex.hint();
        let Outcome::Optimal { x, y, .. } = outcome else {
            return Err(Error::InvalidArgument(
                "internal error: a restricted master problem was not optimal".into(),
            ));
        };
        let (len, theta) = master.pricing(&y, phase);
        if master.price(&len, &theta, exact_distances) == 0 {
            master.stats.rows = master.rows() as u64;
            return Ok((x, y));
        }
    }
}

/// Commodity duals `z_k` in the certificate's convention.
fn potentials(master: &Master<'_, '_>, y: &[Rational]) -> Vec<Rational> {
    let p = master.p;
    (0..p.commodities.len())
        .map(|k| {
            if !p.active(k) {
                // A zero demand: any potential satisfies the conditions at no cost.
                return match p.objective {
                    FlowObjective::MaxTotal => Rational::one(),
                    _ => Rational::zero(),
                };
            }
            match (master.crow[k], &p.objective) {
                (None, _) => Rational::zero(),
                (Some(r), FlowObjective::MinCost(_)) => y[r].clone(),
                (Some(r), _) => -&y[r],
            }
        })
        .collect()
}

fn edge_lengths(master: &Master<'_, '_>, y: &[Rational]) -> Vec<Rational> {
    let mut len = vec![Rational::zero(); master.p.net.ends.len()];
    for (r, &e) in master.edge_of_row.iter().enumerate() {
        len[e as usize] = -&y[master.commodity_rows + r];
    }
    len
}

fn named_lengths(p: &Problem<'_>, len: &[Rational]) -> Vec<RationalEdge> {
    let mut out: Vec<RationalEdge> = len
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.is_zero())
        .map(|(e, l)| {
            let (u, v) = p.net.ends[e];
            let (u, v) = if p.net.directed || u <= v {
                (u, v)
            } else {
                (v, u)
            };
            (p.g.id(u as usize), p.g.id(v as usize), l.clone())
        })
        .collect();
    out.sort();
    out
}

fn infeasible(master: &Master<'_, '_>, y: &[Rational]) -> MulticommodityFlow {
    let p = master.p;
    let len = edge_lengths(master, y);
    MulticommodityFlow {
        objective: p.objective.clone(),
        status: LpStatus::Infeasible,
        value: None,
        routed: vec![Rational::zero(); p.commodities.len()],
        flows: vec![Vec::new(); p.commodities.len()],
        lengths: named_lengths(p, &len),
        potentials: potentials(master, y),
        bound: Rational::zero(),
        stats: master.stats,
    }
    .with_bound(p, &len)
}

fn optimal(master: &Master<'_, '_>, x: &[Rational], y: &[Rational]) -> MulticommodityFlow {
    let ticker = Ticker::new();
    let p = master.p;
    let k = p.commodities.len();
    let mut routed = vec![Rational::zero(); k];
    // Per commodity: flow per (tail, head) of the arcs used.
    let mut arcs: Vec<std::collections::BTreeMap<(u32, u32), Rational>> =
        vec![Default::default(); k];
    for (i, path) in master.paths.iter().enumerate() {
        let f = &x[master.specials + i];
        if f.is_zero() {
            continue;
        }
        routed[path.commodity] = &routed[path.commodity] + f;
        for &a in &path.arcs {
            ticker.tick();
            let (from, to) = (tail(&p.net, a as usize) as u32, p.net.to[a as usize]);
            let entry = arcs[path.commodity]
                .entry((from, to))
                .or_insert_with(Rational::zero);
            *entry = &*entry + f;
        }
    }
    let flows: Vec<Vec<RationalEdge>> = arcs
        .into_iter()
        .map(|map| {
            let mut out: Vec<RationalEdge> = Vec::new();
            for (&(u, v), f) in &map {
                let f = if p.net.directed {
                    f.clone()
                } else {
                    // Opposite flows of one commodity on an undirected edge cancel.
                    let back = map.get(&(v, u)).cloned().unwrap_or_else(Rational::zero);
                    let net = f - &back;
                    if !net.is_positive() {
                        continue;
                    }
                    net
                };
                out.push((p.g.id(u as usize), p.g.id(v as usize), f));
            }
            out.sort();
            out
        })
        .collect();
    let value = match &p.objective {
        FlowObjective::MaxTotal => routed.iter().fold(Rational::zero(), |s, r| &s + r),
        FlowObjective::MaxConcurrent => x[0].clone(),
        FlowObjective::MinCost(_) => master
            .paths
            .iter()
            .enumerate()
            .fold(Rational::zero(), |s, (i, path)| {
                &s + &(&x[master.specials + i] * &master.path_cost(path))
            }),
    };
    let len = edge_lengths(master, y);
    let potentials = potentials(master, y);
    MulticommodityFlow {
        objective: p.objective.clone(),
        status: LpStatus::Optimal,
        value: Some(value),
        routed,
        flows,
        lengths: named_lengths(p, &len),
        potentials,
        bound: Rational::zero(),
        stats: master.stats,
    }
    .with_bound(p, &len)
}

impl MulticommodityFlow {
    /// Fills in the dual bound of the certificate.
    fn with_bound(mut self, p: &Problem<'_>, len: &[Rational]) -> Self {
        self.bound = dual_bound(p, len, &self.potentials);
        self
    }
}

fn dual_bound(p: &Problem<'_>, len: &[Rational], potentials: &[Rational]) -> Rational {
    let volume = len
        .iter()
        .zip(&p.net.cap)
        .fold(Rational::zero(), |s, (l, &c)| {
            &s + &(l * &Rational::from(c))
        });
    let demand =
        p.commodities
            .iter()
            .zip(potentials)
            .fold(Rational::zero(), |s, ((_, _, d), z)| match d {
                Some(d) => &s + &(d * z),
                None => s,
            });
    match p.objective {
        FlowObjective::MaxTotal => &volume + &demand,
        FlowObjective::MaxConcurrent => volume,
        FlowObjective::MinCost(_) => &demand - &volume,
    }
}

/// Checks a result against problem `p` from scratch (see [`MulticommodityFlow::verify`]).
fn check(p: &Problem<'_>, r: &MulticommodityFlow) -> Result<()> {
    let fail = |what: String| -> Result<()> {
        Err(Error::InvalidArgument(format!(
            "multicommodity flow certificate rejected: {what}"
        )))
    };
    let k = p.commodities.len();
    if r.objective != p.objective
        || r.routed.len() != k
        || r.flows.len() != k
        || r.potentials.len() != k
    {
        return fail("the result does not match the problem".into());
    }
    let net = &p.net;
    let edge_of = |u: &str, v: &str| -> Option<(usize, bool)> {
        let (a, b) = (p.g.find(u)?, p.g.find(v)?);
        let e = net.find(a, b)? as usize;
        Some((e, net.ends[e] == (a as u32, b as u32)))
    };
    // Lengths, by edge.
    let mut len = vec![Rational::zero(); net.ends.len()];
    for (u, v, l) in &r.lengths {
        let Some((e, _)) = edge_of(u, v) else {
            return fail(format!("length on a missing edge ({u:?}, {v:?})"));
        };
        if !l.is_positive() {
            return fail(format!("length of ({u:?}, {v:?}) must be positive"));
        }
        len[e] = l.clone();
    }
    // Dual conditions: shortest distances under the lengths (plus costs).
    let priced: Vec<Rational> = match (&p.objective, r.status) {
        (FlowObjective::MinCost(_), LpStatus::Optimal) => {
            len.iter().zip(&p.cost).map(|(l, c)| l + c).collect()
        }
        _ => len.clone(),
    };
    let mut sources: Vec<usize> = p.commodities.iter().map(|c| c.0).collect();
    sources.sort_unstable();
    sources.dedup();
    let mut weighted = Rational::zero();
    for s in sources {
        let (dist, _) = exact_distances(net, s, &priced);
        for (i, (ks, t, d)) in p.commodities.iter().enumerate() {
            if *ks != s {
                continue;
            }
            let z = &r.potentials[i];
            let ok = match (&p.objective, &dist[*t]) {
                (FlowObjective::MaxTotal, dist) => {
                    !z.is_negative()
                        && (d.is_some() || z.is_zero())
                        && dist.as_ref().is_none_or(|dist| dist + z >= Rational::one())
                }
                (FlowObjective::MaxConcurrent, dist) => {
                    !z.is_negative() && dist.as_ref().is_none_or(|dist| *dist >= *z)
                }
                (FlowObjective::MinCost(_), dist) => dist.as_ref().is_none_or(|dist| *dist >= *z),
            };
            if !ok {
                return fail(format!(
                    "commodity {i}: its potential violates the dual conditions"
                ));
            }
            if let Some(d) = d {
                weighted = &weighted + &(d * z);
            }
        }
    }
    let bound = dual_bound(p, &len, &r.potentials);
    if bound != r.bound {
        return fail("the stated bound does not follow from the certificate".into());
    }
    if r.status == LpStatus::Infeasible {
        if !matches!(p.objective, FlowObjective::MinCost(_)) {
            return fail("only a min-cost problem can be infeasible".into());
        }
        return if bound.is_positive() {
            Ok(())
        } else {
            fail("the infeasibility margin is not positive".into())
        };
    }
    if p.objective == FlowObjective::MaxConcurrent && weighted < Rational::one() {
        return fail("the potentials do not normalize the demands".into());
    }
    // Primal: conservation, capacities and demands.
    let mut load = vec![Rational::zero(); net.ends.len()];
    let mut cost = Rational::zero();
    for (i, flows) in r.flows.iter().enumerate() {
        let (s, t, d) = &p.commodities[i];
        let mut balance: std::collections::BTreeMap<usize, Rational> = Default::default();
        for (u, v, f) in flows {
            let Some((e, _)) = edge_of(u, v) else {
                return fail(format!(
                    "commodity {i}: flow on a missing edge ({u:?}, {v:?})"
                ));
            };
            if !f.is_positive() {
                return fail(format!("commodity {i}: flows must be positive"));
            }
            load[e] = &load[e] + f;
            cost = &cost + &(f * &p.cost[e]);
            let (a, b) = (p.g.find(u).expect("found"), p.g.find(v).expect("found"));
            let out = balance.entry(a).or_insert_with(Rational::zero);
            *out = &*out + f;
            let inn = balance.entry(b).or_insert_with(Rational::zero);
            *inn = &*inn - f;
        }
        for (&node, b) in &balance {
            let expected = if node == *s {
                r.routed[i].clone()
            } else if node == *t {
                -&r.routed[i]
            } else {
                Rational::zero()
            };
            if *b != expected {
                return fail(format!("commodity {i}: flow is not conserved at a node"));
            }
        }
        if r.routed[i].is_negative() {
            return fail(format!("commodity {i}: negative flow"));
        }
        if !r.routed[i].is_zero() && !balance.contains_key(s) {
            return fail(format!("commodity {i}: routed flow without edge flows"));
        }
        let ok = match (&p.objective, d) {
            (FlowObjective::MaxTotal, Some(d)) => r.routed[i] <= *d,
            (FlowObjective::MaxTotal, None) => true,
            (FlowObjective::MaxConcurrent, Some(d)) => r
                .value
                .as_ref()
                .is_some_and(|lambda| r.routed[i] >= lambda * d),
            (FlowObjective::MinCost(_), Some(d)) => r.routed[i] == *d,
            (_, None) => false,
        };
        if !ok {
            return fail(format!(
                "commodity {i}: the routed flow violates its demand"
            ));
        }
    }
    for (e, l) in load.iter().enumerate() {
        if *l > Rational::from(net.cap[e]) {
            return fail(format!("edge {:?} exceeds its capacity", net.ends[e]));
        }
    }
    let value = match &p.objective {
        FlowObjective::MaxTotal => r.routed.iter().fold(Rational::zero(), |s, x| &s + x),
        FlowObjective::MaxConcurrent => match &r.value {
            Some(v) if !v.is_negative() => v.clone(),
            _ => return fail("λ must be nonnegative".into()),
        },
        FlowObjective::MinCost(_) => cost,
    };
    if r.value.as_ref() != Some(&value) {
        return fail("the value does not match the flows".into());
    }
    if value != bound {
        return fail(format!(
            "the value {value} differs from the certificate's bound {bound}"
        ));
    }
    Ok(())
}
