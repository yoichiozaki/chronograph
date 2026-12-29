//! Multicommodity flows: several commodities share the edge capacities of one snapshot.
//!
//! Path-based column generation (Ford and Fulkerson, *A suggested computation for maximal
//! multi-commodity network flows*, 1958) on the linear-programming solver of [`crate::lp`]. The
//! restricted master problem holds the paths found so far; pricing finds, for each commodity, a
//! shortest path under the master problem's dual edge prices.
//!
//! - The first paths are the best ones that each commodity has without the others. If they do not fit
//!   together, a few passes of the multiplicative-weights method find more, which nearly solves the
//!   problem without a master problem.
//! - The rounds run in floating point. The master problem keeps its basis and its factorization from
//!   one to the next, and gets new rows and columns.
//! - When they find no more paths, the last basis is solved exactly and priced again with its exact
//!   duals (shortest paths on exact lengths). The process stops only when no path of any commodity
//!   has a negative reduced cost in exact arithmetic.
//! - Where demands have to be met in full, what the paths do not route yet has a price, until they
//!   route everything. Where that does not come about, the amount that is not routed is minimized on
//!   its own (phase 1). If the least one is positive, it proves that there is no such flow.
//!
//! The final duals are the certificate: edge lengths under which every path is long enough, so the
//! dual bound they prove equals the flow's value. Every result is checked against its certificate
//! before it is returned.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BinaryHeap, HashSet};
use std::sync::Arc;

use super::for_each_attributed_edge;
use super::frozen::Frozen;
use super::parallel::map_items;
use crate::attrs::Value;
use crate::bigint::BigInt;
use crate::cancel::{Ticker, poll_by};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::lp::form::{Form, Var};
use crate::lp::lift::Claim;
use crate::lp::num::Num;
use crate::lp::simplex::{End, Simplex, Work, pivot_limit};
use crate::lp::{BasisState, LpBasis, LpStatus, Outcome, exact_outcome, prove};
use crate::rational::{Fractions, Rational};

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
    /// Pricing rounds (one shortest-path search per distinct source each), after the passes that
    /// find the first paths.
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
    from: Vec<u32>,
    to: Vec<u32>,
    edge: Vec<u32>,
    /// Edge endpoints (`u < v` if undirected) and capacities.
    ends: Vec<(u32, u32)>,
    cap: Vec<u64>,
}

fn edge_position(index: usize, directed: bool, arc_limit: u32) -> Result<u32> {
    // Both edge and predecessor arc positions reserve u32::MAX for a missing entry.
    let edge_limit = if directed { arc_limit } else { arc_limit / 2 };
    if index >= edge_limit as usize {
        return Err(Error::LimitExceeded(format!(
            "a multicommodity flow network can have at most {arc_limit} arcs"
        )));
    }
    Ok(index as u32)
}

impl Network {
    fn new(g: &Frozen, arc_limit: u32) -> Result<Network> {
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
                entry_edge[e] = edge_position(ends.len(), g.directed, arc_limit)?;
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
        let (mut from, mut to, mut edge) = (Vec::new(), Vec::new(), Vec::new());
        for u in 0..n {
            g.tick();
            for e in offsets[u]..offsets[u + 1] {
                if entry_edge[e] != u32::MAX {
                    from.push(u as u32);
                    to.push(targets[e]);
                    edge.push(entry_edge[e]);
                }
            }
            start.push(to.len());
        }
        Ok(Network {
            directed: g.directed,
            start,
            from,
            to,
            edge,
            ends,
            cap,
        })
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
        let net = Network::new(g, u32::MAX)?;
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

    /// The commodities that `takes_part` selects, by their source.
    fn origins(&self, takes_part: impl Fn(usize) -> bool) -> Vec<Origin> {
        let mut by_source: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (k, c) in self.commodities.iter().enumerate() {
            if takes_part(k) {
                by_source.entry(c.0).or_default().push(k);
            }
        }
        let origin = |(source, commodities): (usize, Vec<usize>)| Origin {
            source,
            sinks: commodities.iter().map(|&k| self.commodities[k].1).collect(),
            commodities,
        };
        by_source.into_iter().map(origin).collect()
    }

    /// `f` of every origin, in their order.
    fn for_origins<R: Send>(&self, origins: &[Origin], f: impl Fn(&Origin) -> R + Sync) -> Vec<R> {
        // Underestimated on purpose: every call starts its threads anew, and on a busy machine it
        // takes longer to wait for them than to make a few small searches.
        let work = origins.len().saturating_mul(self.net.to.len()) / 4;
        map_items(origins.len(), work, || (), |(), i| f(&origins[i]))
    }
}

/// The commodities with one source, and their sinks.
struct Origin {
    source: usize,
    commodities: Vec<usize>,
    sinks: Vec<usize>,
}

impl Origin {
    /// Every commodity with its sink.
    fn pairs(&self) -> impl Iterator<Item = (usize, usize)> {
        let commodities = self.commodities.iter().copied();
        commodities.zip(self.sinks.iter().copied())
    }
}

/// Path lengths.
trait Length: Clone + Send + Sync {
    fn zero() -> Self;
    fn plus(&self, other: &Self) -> Self;
    fn order(&self, other: &Self) -> Ordering;
}

impl Length for f64 {
    fn zero() -> Self {
        0.0
    }
    fn plus(&self, other: &Self) -> Self {
        self + other
    }
    fn order(&self, other: &Self) -> Ordering {
        self.total_cmp(other)
    }
}

impl Length for u128 {
    fn zero() -> Self {
        0
    }
    fn plus(&self, other: &Self) -> Self {
        self + other
    }
    fn order(&self, other: &Self) -> Ordering {
        self.cmp(other)
    }
}

impl Length for BigInt {
    fn zero() -> Self {
        BigInt::zero()
    }
    fn plus(&self, other: &Self) -> Self {
        self + other
    }
    fn order(&self, other: &Self) -> Ordering {
        self.cmp(other)
    }
}

/// What a search minimizes: the length of a path, then its number of edges. As long as the master
/// problem prices few edges, a path has many detours of the same length, and a column that takes one
/// without need gets in the way of others.
#[derive(Clone)]
struct Label<L> {
    length: L,
    edges: u32,
}

impl<L: Length> Ord for Label<L> {
    fn cmp(&self, other: &Self) -> Ordering {
        let by_length = self.length.order(&other.length);
        by_length.then(self.edges.cmp(&other.edges))
    }
}

impl<L: Length> PartialOrd for Label<L> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<L: Length> PartialEq for Label<L> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl<L: Length> Eq for Label<L> {}

/// Shortest paths from one node.
struct Tree<L> {
    /// The labels of the nodes reached, final for the sinks of the search.
    label: Vec<Option<Label<L>>>,
    /// The arc into each of them.
    via: Vec<u32>,
}

impl<L: Length> Tree<L> {
    /// Searches from `source` under the lengths `len` per edge until every sink has its final label.
    /// Ties go to the smaller node index; a label changes only on strict improvement.
    fn search(net: &Network, source: usize, sinks: &[usize], len: &[L]) -> Self {
        let n = net.n();
        let mut label: Vec<Option<Label<L>>> = vec![None; n];
        let mut via = vec![u32::MAX; n];
        let mut done = vec![false; n];
        let mut wanted = vec![false; n];
        sinks.iter().for_each(|&t| wanted[t] = true);
        let mut open = wanted.iter().filter(|&&w| w).count();
        let mut heap = BinaryHeap::new();
        let start = Label {
            length: L::zero(),
            edges: 0,
        };
        label[source] = Some(start.clone());
        heap.push(Reverse((start, source as u32)));
        let ticker = Ticker::new();
        while open > 0 {
            ticker.tick();
            let Some(Reverse((at, x))) = heap.pop() else {
                break;
            };
            let x = x as usize;
            if std::mem::replace(&mut done[x], true) {
                continue;
            }
            open -= usize::from(wanted[x]);
            for a in net.start[x]..net.start[x + 1] {
                let y = net.to[a] as usize;
                if done[y] {
                    continue;
                }
                let next = Label {
                    length: at.length.plus(&len[net.edge[a] as usize]),
                    edges: at.edges + 1,
                };
                if label[y].as_ref().is_none_or(|old| next < *old) {
                    label[y] = Some(next.clone());
                    via[y] = a as u32;
                    heap.push(Reverse((next, y as u32)));
                }
            }
        }
        Tree { label, via }
    }

    /// The length of the shortest path to sink `t`, if there is one.
    fn length(&self, t: usize) -> Option<&L> {
        self.label[t].as_ref().map(|l| &l.length)
    }

    /// The arcs of the path to `t`, in travel order.
    fn path(&self, net: &Network, t: usize) -> Vec<u32> {
        let mut arcs = Vec::new();
        let mut a = self.via[t];
        while a != u32::MAX {
            arcs.push(a);
            a = self.via[net.from[a as usize] as usize];
        }
        poll_by(arcs.len());
        arcs.reverse();
        arcs
    }
}

/// Integers as machine numbers, if they fit 64 bits: sums of so many as a path has edges fit 128.
/// Negative ones, which only stand for limits that no length is below, become 0.
fn as_words(numbers: &[BigInt]) -> Option<Vec<u128>> {
    let word = |x: &BigInt| {
        if x.is_negative() {
            Some(0)
        } else {
            x.to_u64().map(u128::from)
        }
    };
    numbers.iter().map(word).collect()
}

/// The numbers of a problem, exact or, in other units, for floating point.
struct Numbers<T> {
    /// Per edge.
    capacity: Vec<T>,
    cost: Vec<T>,
    /// Per commodity.
    demand: Vec<Option<T>>,
}

impl Numbers<Rational> {
    fn new(p: &Problem<'_>) -> Self {
        Numbers {
            capacity: p.net.cap.iter().map(|&c| Rational::from(c)).collect(),
            cost: p.cost.clone(),
            demand: p.commodities.iter().map(|c| c.2.clone()).collect(),
        }
    }

    /// The same problem with flows and costs in units that make the largest number of either kind one
    /// that the tolerances of the floating-point simplex suit. Which paths are best is the same.
    fn to_f64(&self) -> Numbers<f64> {
        let flow = unit(self.capacity.iter().chain(self.demand.iter().flatten()));
        let cost = unit(self.cost.iter());
        let scaled = |x: &Rational, unit: &Rational| (x * unit).to_f64();
        Numbers {
            capacity: self.capacity.iter().map(|c| scaled(c, &flow)).collect(),
            cost: self.cost.iter().map(|c| scaled(c, &cost)).collect(),
            demand: (self.demand.iter())
                .map(|d| d.as_ref().map(|d| scaled(d, &flow)))
                .collect(),
        }
    }
}

/// A power of two that brings the largest of the numbers between about 1 and `2^20`.
fn unit<'a>(numbers: impl Iterator<Item = &'a Rational>) -> Rational {
    let size = |x: &Rational| x.numer().bits() as i64 - x.denom().bits() as i64;
    let largest = numbers.filter(|x| !x.is_zero()).map(size).max();
    let exponent = largest.map_or(0, |bits| bits.clamp(0, 20) - bits);
    let power = Rational::from_integer(BigInt::one().shl(exponent.unsigned_abs()));
    if exponent < 0 {
        power.recip().expect("a positive number")
    } else {
        power
    }
}

/// What the master problem minimizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The artificial flow of a min-cost problem.
    One,
    /// The objective.
    Two,
}

/// A generated path: its commodity and its arcs in travel order.
struct PathColumn {
    commodity: usize,
    arcs: Vec<u32>,
}

/// Passes over the commodities that look for good first paths, after one without prices. For minimum
/// costs there are twice as many, because the master problem takes more rounds and pivots there, and
/// better paths save more of them.
const PASSES: u32 = 15;

/// From so many origins, and at most a sixteenth of them, the passes search under the same prices, in
/// parallel if that pays. More would send too many commodities the same way.
const BATCH: usize = 8;

/// The column generation state.
struct Master<'p, 'a> {
    p: &'p Problem<'a>,
    exact: Numbers<Rational>,
    float: Numbers<f64>,
    /// The commodities that take part.
    origins: Vec<Origin>,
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
    basis: LpBasis,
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
        let basis = LpBasis {
            variables: vec![BasisState::Lower; specials],
            constraints: vec![BasisState::Basic; rows],
        };
        let exact = Numbers::new(p);
        Master {
            p,
            float: exact.to_f64(),
            exact,
            origins: p.origins(|k| p.active(k)),
            crow,
            erow: vec![None; p.net.ends.len()],
            edge_of_row: Vec::new(),
            commodity_rows: rows,
            specials,
            paths: Vec::new(),
            seen: HashSet::new(),
            basis,
            stats: MulticommodityStats::default(),
        }
    }

    fn rows(&self) -> usize {
        self.commodity_rows + self.edge_of_row.len()
    }

    fn edges(&self, path: &PathColumn) -> impl Iterator<Item = usize> {
        let edge = |&a: &u32| self.p.net.edge[a as usize] as usize;
        path.arcs.iter().map(edge)
    }

    fn path_cost<T: Num>(&self, path: &PathColumn, numbers: &Numbers<T>) -> T {
        let costs = self.edges(path).map(|e| &numbers.cost[e]);
        costs.fold(T::zero(), |s, c| s.add(c))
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
                self.basis.constraints.push(BasisState::Basic);
            }
        }
        self.paths.push(PathColumn { commodity, arcs });
        self.basis.variables.push(BasisState::Lower);
        self.stats.columns += 1;
        true
    }

    /// Finds paths to start with: for every commodity the best one that there is without the others,
    /// and, if these do not fit the capacities together, those that it would take in turn if every use
    /// of an edge made it dearer.
    ///
    /// The prices follow the multiplicative-weights method for packing problems (Plotkin, Shmoys and
    /// Tardos 1995; Garg and Könemann 2007). In every pass, each commodity sends its demand along the
    /// path that is cheapest at the moment, the price of an edge grows with the share of its capacity
    /// that this takes, and between the passes all prices fall by as much as those of an edge grow
    /// that is just used up. The prices so come near the duals of the whole problem and the paths near
    /// those of an optimal flow, which saves most of the rounds of the master problem.
    fn first_paths(&mut self) {
        let (p, net) = (self.p, &self.p.net);
        let max_total = p.objective == FlowObjective::MaxTotal;
        let edges = net.ends.len();
        let mut price = vec![0.0; edges];
        let mut len = self.float.cost.clone();
        // What an edge usually costs, and the part of the demands that a concurrent flow can hope for.
        let (mut usual, mut part) = (1.0, 1.0);
        let origins = std::mem::take(&mut self.origins);
        let batch = (origins.len() / 16).clamp(1, BATCH);
        let passes = match p.objective {
            FlowObjective::MinCost(_) => 2 * PASSES,
            _ => PASSES,
        };
        for pass in 0..=passes {
            let known = self.paths.len();
            let growth = 4.0 / f64::from(pass + 1);
            let mut load = vec![0.0f64; edges];
            // Whether every commodity gets what it can use.
            let mut enough = p.objective != FlowObjective::MaxConcurrent;
            for batch in origins.chunks(batch) {
                let trees = p.for_origins(batch, |origin| {
                    Tree::search(net, origin.source, &origin.sinks, &len)
                });
                for (origin, tree) in batch.iter().zip(&trees) {
                    for (commodity, t) in origin.pairs() {
                        let Some(&length) = tree.length(t) else {
                            continue;
                        };
                        if max_total && length >= 1.0 {
                            enough = false; // It costs more than it is worth.
                            continue;
                        }
                        let arcs = tree.path(net, t);
                        let path = PathColumn { commodity, arcs };
                        let room = self.edges(&path).map(|e| self.float.capacity[e]);
                        let room = room.fold(f64::INFINITY, f64::min);
                        let amount = match self.float.demand[commodity] {
                            Some(d) if d <= room || !max_total => d,
                            _ => {
                                enough = false;
                                room
                            }
                        };
                        for e in self.edges(&path) {
                            let share = amount / self.float.capacity[e];
                            load[e] += share;
                            let dearer = price[e] * (1.0 + growth * (part * share).min(1.0));
                            price[e] = dearer.min(1e12 * usual);
                            len[e] = self.float.cost[e] + price[e];
                        }
                        self.add(commodity, path.arcs);
                    }
                }
            }
            let fullest = load.iter().fold(0.0, |a: f64, &b| a.max(b));
            let solved = enough && fullest <= 1.0 && (max_total || pass == 0);
            if solved || self.paths.len() == known {
                break;
            }
            if pass == 0 {
                // In a maximum flow, paths cost about 1 altogether.
                let arcs: usize = self.paths.iter().map(|path| path.arcs.len()).sum();
                usual = match p.objective {
                    FlowObjective::MinCost(_) => self.float.cost.iter().sum::<f64>() / edges as f64,
                    _ => self.paths.len() as f64 / arcs as f64,
                };
                usual = if usual > 0.0 { usual } else { 1.0 };
                price.fill(0.1 * usual);
            } else {
                price.iter_mut().for_each(|p| *p /= 1.0 + growth);
            }
            for (len, (cost, price)) in len.iter_mut().zip(self.float.cost.iter().zip(&price)) {
                *len = cost + price;
            }
            if p.objective == FlowObjective::MaxConcurrent {
                part = 1.0 / fullest;
            }
        }
        self.origins = origins;
    }

    /// The cost and the entries of a path's column.
    fn column<T: Num>(
        &self,
        path: &PathColumn,
        numbers: &Numbers<T>,
        phase: Phase,
    ) -> (T, Vec<(u32, T)>) {
        let (cost, sign) = match (&self.p.objective, phase) {
            (FlowObjective::MaxTotal, _) => (T::one().neg(), T::one()),
            (FlowObjective::MaxConcurrent, _) => (T::zero(), T::one().neg()),
            (FlowObjective::MinCost(_), Phase::One) => (T::zero(), T::one()),
            (FlowObjective::MinCost(_), Phase::Two) => (self.path_cost(path, numbers), T::one()),
        };
        let own = self.crow[path.commodity].map(|r| (r as u32, sign));
        let shared = self.edges(path).map(|e| {
            let r = self.erow[e].expect("rows exist for path edges");
            (r as u32, T::one())
        });
        (cost, own.into_iter().chain(shared).collect())
    }

    fn check_dimensions(&self) -> Result<()> {
        let size = self.rows().max(self.specials + self.paths.len());
        crate::lp::check_position(size.saturating_sub(1))
    }

    /// The restricted master problem in computational form (a minimization).
    fn form<T: Num>(&self, numbers: &Numbers<T>, phase: Phase) -> Result<Form<T>> {
        self.check_dimensions()?;
        let (zero, one) = (T::zero(), T::one());
        let mut form = Form::new();
        for (row, d) in self.crow.iter().zip(&numbers.demand) {
            if row.is_some() {
                let (lower, upper) = match self.p.objective {
                    FlowObjective::MaxTotal => (None, d.clone()),
                    FlowObjective::MaxConcurrent => (None, Some(zero.clone())),
                    FlowObjective::MinCost(_) => (d.clone(), d.clone()),
                };
                form.add_row(lower, upper);
            }
        }
        for &e in &self.edge_of_row {
            form.add_row(None, Some(numbers.capacity[e as usize].clone()));
        }
        match &self.p.objective {
            FlowObjective::MaxTotal => {}
            FlowObjective::MaxConcurrent => {
                let rows = self.crow.iter().zip(&numbers.demand);
                let entries = rows.filter_map(|(row, d)| Some(((*row)? as u32, d.clone()?)));
                form.add_column(one.neg(), Some(zero.clone()), None, entries);
            }
            FlowObjective::MinCost(_) => {
                for row in &self.crow {
                    let (cost, upper) = match phase {
                        Phase::One => (one.clone(), None),
                        Phase::Two => (zero.clone(), Some(zero.clone())),
                    };
                    let entry = row.map(|r| (r as u32, one.clone()));
                    form.add_column(cost, Some(zero.clone()), upper, entry);
                }
            }
        }
        for path in &self.paths {
            poll_by(1 + path.arcs.len());
            let (cost, entries) = self.column(path, numbers, phase);
            form.add_column(cost, Some(zero.clone()), None, entries);
        }
        Ok(form)
    }

    /// Solves the master problem in floating point and takes over the basis, unless it means nothing.
    fn solve_roughly(&mut self, s: &mut Simplex<f64>) -> End {
        let before = s.work.pivots;
        let end = s.solve(Some(pivot_limit(s.form.sizes())));
        self.stats.float_pivots += s.work.pivots - before;
        if end != End::Overflow {
            self.basis = s.basis();
        }
        end
    }

    /// Looks for paths that take the demands of a min-cost problem all together, in floating point:
    /// what is not routed costs more than on any path, so that the costs fall at the same time.
    /// Returns whether the last basis routes everything. It gives up after a round that routes no more
    /// than the one before.
    fn routes_all(&mut self) -> Result<bool> {
        let costs = self
            .paths
            .iter()
            .map(|path| self.path_cost(path, &self.float));
        let dearest = costs.fold(0.0, f64::max);
        let mut form = self.form(&self.float, Phase::Two)?;
        for v in (0..self.specials).map(Var::structural) {
            form.cost[v] = if dearest > 0.0 { 10.0 * dearest } else { 1.0 };
            form.upper[v] = None;
        }
        let demands = self.float.demand.iter().flatten().sum::<f64>();
        let mut s = Simplex::new(form, Some(&self.basis));
        let mut missing = f64::INFINITY;
        loop {
            let end = self.solve_roughly(&mut s);
            let rest = s.values()[..self.specials].iter().sum::<f64>();
            if end != End::Optimal || rest >= missing {
                return Ok(false);
            }
            if rest <= 1e-9 * demands {
                return Ok(true);
            }
            missing = rest;
            let known = (self.edge_of_row.len(), self.paths.len());
            self.stats.rounds += 1;
            if self.price_roughly(s.duals(), Phase::Two) == 0 {
                return Ok(false);
            }
            self.extend(&mut s, known, Phase::Two)?;
        }
    }

    /// Adds the rows and paths from the given ones on to the floating-point master problem.
    fn extend(
        &self,
        s: &mut Simplex<f64>,
        (rows, paths): (usize, usize),
        phase: Phase,
    ) -> Result<()> {
        self.check_dimensions()?;
        for &e in &self.edge_of_row[rows..] {
            s.add_row(None, Some(self.float.capacity[e as usize]));
        }
        for path in &self.paths[paths..] {
            let (cost, entries) = self.column(path, &self.float, phase);
            s.add_column(cost, Some(0.0), None, entries);
        }
        Ok(())
    }

    /// Searches a shortest path of every commodity under `len` per edge and adds those that are
    /// shorter than the commodity's `limit`. Returns how many were new.
    fn price<L: Length>(&mut self, len: &[L], limit: &[L]) -> usize {
        let (p, net) = (self.p, &self.p.net);
        let found = p.for_origins(&self.origins, |origin| {
            let tree = Tree::search(net, origin.source, &origin.sinks, len);
            let pairs = origin.pairs();
            pairs
                .filter(|&(k, t)| {
                    let length = tree.length(t);
                    length.is_some_and(|l| l.order(&limit[k]) == Ordering::Less)
                })
                .map(|(k, t)| (k, tree.path(net, t)))
                .collect::<Vec<_>>()
        });
        let mut new = 0;
        for (k, arcs) in found.into_iter().flatten() {
            new += usize::from(self.add(k, arcs));
        }
        new
    }

    /// The path lengths of `phase` that the duals `y` of the master problem ask for, and per commodity
    /// the length below which a path improves the solution.
    fn pricing<T: Num>(&self, y: &[T], numbers: &Numbers<T>, phase: Phase) -> (Vec<T>, Vec<T>) {
        // The price of a `<=` row, which rounding can make negative.
        let price = |r: usize| {
            let z = y[r].neg();
            if z.sign() == Ordering::Less {
                T::zero()
            } else {
                z
            }
        };
        let mut len = match phase {
            Phase::One => vec![T::zero(); numbers.cost.len()],
            Phase::Two => numbers.cost.clone(),
        };
        for (r, &e) in self.edge_of_row.iter().enumerate() {
            len[e as usize] = len[e as usize].add(&price(self.commodity_rows + r));
        }
        let limits = self.crow.iter().map(|row| match (&self.p.objective, *row) {
            (FlowObjective::MaxTotal, Some(r)) => T::one().sub(&price(r)),
            (FlowObjective::MaxTotal, None) => T::one(),
            (FlowObjective::MaxConcurrent, Some(r)) => price(r),
            (FlowObjective::MinCost(_), Some(r)) => y[r].clone(),
            (_, None) => T::zero(), // It does not take part.
        });
        let limits = limits.collect();
        (len, limits)
    }

    /// Prices with the duals of the floating-point master problem.
    fn price_roughly(&mut self, y: &[f64], phase: Phase) -> usize {
        let (len, mut limits) = self.pricing(y, &self.float, phase);
        // Not for what is within the tolerance of the simplex method.
        limits.iter_mut().for_each(|l| *l -= 1e-9 * (1.0 + l.abs()));
        self.price(&len, &limits)
    }

    /// Prices with exact duals.
    fn price_exactly(&mut self, y: &[Rational], phase: Phase) -> usize {
        let (len, limits) = self.pricing(y, &self.exact, phase);
        let scaled = Fractions::new(len.iter().chain(&limits)).numerators;
        if let Some(words) = as_words(&scaled) {
            let (len, limits) = words.split_at(len.len());
            self.price(len, limits)
        } else {
            let (len, limits) = scaled.split_at(len.len());
            self.price(len, limits)
        }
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
/// problem on a multigraph. [`Error::LimitExceeded`] for more than 2³² − 1 positive non-loop
/// arcs, or more than 2³¹ rows or columns in a restricted master problem.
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
    master.first_paths();
    let min_cost = matches!(p.objective, FlowObjective::MinCost(_));
    let mut solution = None;
    if !min_cost || master.routes_all()? {
        solution = column_generation(&mut master, Phase::Two)?;
    }
    if min_cost
        && solution.is_none()
        && let Some((x, y)) = column_generation(&mut master, Phase::One)?
    {
        // Phase 1 minimizes the artificial flow: positive means infeasible.
        if x[..master.specials].iter().any(Rational::is_positive) {
            return Ok(infeasible(&master, &y));
        }
        solution = column_generation(&mut master, Phase::Two)?;
    }
    let (x, y) = solution.ok_or_else(|| {
        Error::InvalidArgument("internal error: a restricted master problem was not optimal".into())
    })?;
    Ok(optimal(&master, &x, &y))
}

/// Column generation for one phase until exact pricing finds no improving path; returns the
/// exact master solution and duals, or `None` if the paths so far do not satisfy the constraints.
fn column_generation(
    master: &mut Master<'_, '_>,
    phase: Phase,
) -> Result<Option<(Vec<Rational>, Vec<Rational>)>> {
    // The floating-point master problem, unless its numbers leave the range of `f64`.
    let mut float = Some(Simplex::new(
        master.form(&master.float, phase)?,
        Some(&master.basis),
    ));
    let mut float_rounds = 0;
    loop {
        master.stats.rounds += 1;
        let known = (master.edge_of_row.len(), master.paths.len());
        if let Some(s) = float.as_mut().filter(|_| float_rounds < FLOAT_ROUND_LIMIT) {
            float_rounds += 1;
            match master.solve_roughly(s) {
                End::Optimal if master.price_roughly(s.duals(), phase) > 0 => {
                    master.extend(s, known, phase)?;
                    continue;
                }
                End::Overflow => float = None,
                _ => {}
            }
        }
        master.stats.exact_rounds += 1;
        let form = master.form(&master.exact, phase)?;
        let mut work = Work::default();
        let proved = prove(&form, &mut master.basis, &mut Claim::Optimal, &mut work);
        master.stats.float_pivots += work.pivots;
        let outcome = proved.unwrap_or_else(|| {
            let mut exact = Simplex::new(form, Some(&master.basis));
            let outcome = exact_outcome(&mut exact);
            work.add(&exact.work);
            master.stats.exact_pivots += exact.work.pivots;
            master.basis = exact.basis();
            outcome
        });
        if let Some(s) = float.as_mut().filter(|_| work.pivots > 0) {
            s.install(&master.basis);
        }
        let Outcome::Optimal { x, y, .. } = outcome else {
            return Ok(None);
        };
        if master.price_exactly(&y, phase) == 0 {
            master.stats.rows = master.rows() as u64;
            return Ok(Some((x, y)));
        }
        if let Some(s) = &mut float {
            master.extend(s, known, phase)?;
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
    let mut arcs: Vec<BTreeMap<(u32, u32), Rational>> = vec![BTreeMap::new(); k];
    for (i, path) in master.paths.iter().enumerate() {
        let f = &x[master.specials + i];
        if f.is_zero() {
            continue;
        }
        routed[path.commodity] = &routed[path.commodity] + f;
        for &a in &path.arcs {
            ticker.tick();
            let (from, to) = (p.net.from[a as usize], p.net.to[a as usize]);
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
                &s + &(&x[master.specials + i] * &master.path_cost(path, &master.exact))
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

/// The shortest distance of every commodity from its source to its sink under the lengths `len` per
/// edge (`None`: not connected).
fn distances(p: &Problem<'_>, len: &[BigInt]) -> Vec<Option<BigInt>> {
    fn search<L: Length>(p: &Problem<'_>, len: &[L]) -> Vec<Option<L>> {
        let (origins, net) = (p.origins(|_| true), &p.net);
        let found = p.for_origins(&origins, |origin| {
            let tree = Tree::search(net, origin.source, &origin.sinks, len);
            let lengths = origin.sinks.iter().map(|&t| tree.length(t).cloned());
            lengths.collect::<Vec<_>>()
        });
        let mut distances = vec![None; p.commodities.len()];
        for (origin, found) in origins.iter().zip(found) {
            for (&k, length) in origin.commodities.iter().zip(found) {
                distances[k] = length;
            }
        }
        distances
    }
    match as_words(len) {
        Some(words) => {
            let found = search(p, &words);
            found.into_iter().map(|d| d.map(BigInt::from)).collect()
        }
        None => search(p, len),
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
    let one = Rational::one();
    let numbers = priced.iter().chain(&r.potentials).chain([&one]);
    let scaled = Fractions::new(numbers).numerators;
    let (priced, rest) = scaled.split_at(priced.len());
    let (potentials, one) = rest.split_at(k);
    let mut weighted = Rational::zero();
    for (i, dist) in distances(p, priced).into_iter().enumerate() {
        let (d, z) = (&p.commodities[i].2, &potentials[i]);
        let enough = |least: &BigInt| dist.as_ref().is_none_or(|dist| dist >= least);
        let ok = match &p.objective {
            FlowObjective::MaxTotal => {
                !z.is_negative() && (d.is_some() || z.is_zero()) && enough(&(&one[0] - z))
            }
            FlowObjective::MaxConcurrent => !z.is_negative() && enough(z),
            FlowObjective::MinCost(_) => enough(z),
        };
        if !ok {
            return fail(format!(
                "commodity {i}: its potential violates the dual conditions"
            ));
        }
        if let Some(d) = d {
            weighted = &weighted + &(d * &r.potentials[i]);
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
        let mut balance: BTreeMap<usize, Rational> = BTreeMap::new();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_and_arc_positions_never_use_the_missing_marker() {
        for directed in [true, false] {
            let mut g = crate::Graph::new(directed);
            g.add_nodes(["a", "b", "c", "d"]).unwrap();
            let limit = if directed { 7 } else { 3 };
            for (u, v) in [
                ("a", "d"),
                ("b", "a"),
                ("b", "c"),
                ("b", "d"),
                ("c", "a"),
                ("c", "b"),
                ("c", "d"),
            ]
            .into_iter()
            .take(limit)
            {
                g.add_edge(u, v, 1).unwrap();
            }
            let s = g.commit("fits");
            assert_eq!(Network::new(&s.frozen(), 7).unwrap().ends.len(), limit);
            g.add_edge("d", if directed { "a" } else { "c" }, 1)
                .unwrap();
            let s = g.commit("too many arcs");
            assert!(matches!(
                Network::new(&s.frozen(), 7),
                Err(Error::LimitExceeded(_))
            ));
            let first = if directed { u32::MAX } else { u32::MAX / 2 };
            assert_eq!(
                edge_position(first as usize - 1, directed, u32::MAX).unwrap(),
                first - 1
            );
            assert!(matches!(
                edge_position(first as usize, directed, u32::MAX),
                Err(Error::LimitExceeded(_))
            ));
        }
    }
}
