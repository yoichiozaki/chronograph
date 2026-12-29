//! The check of a [`MulticommodityFlow`] against a snapshot and its commodities. It shares nothing with
//! the solver but how the input is read: it goes over the rows of the snapshot itself, with its own
//! shortest paths, and knows neither paths nor a basis.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashSet};

use super::frozen::Frozen;
use super::multicommodity::{
    Commodity, FlowObjective, MulticommodityFlow, RationalEdge, read_commodities, read_costs,
};
use super::parallel::map_items;
use crate::bigint::BigInt;
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::lp::LpStatus;
use crate::rational::{Fractions, Rational};

/// What a part of the check shows, or the first condition that fails.
type Checked<T> = std::result::Result<T, String>;

/// Checks `r` against the problem that `snapshot` and `commodities` are.
pub(super) fn check(
    snapshot: &Snapshot,
    commodities: &[Commodity],
    r: &MulticommodityFlow,
) -> Result<()> {
    let g = &snapshot.frozen();
    let commodities = read_commodities(g, commodities, r.objective())?;
    let entries = g.out_arrays().1.len();
    let mut problem = Problem {
        g,
        commodities,
        cost: vec![Rational::zero(); entries],
    };
    if let FlowObjective::MinCost(name) = r.objective() {
        read_costs(snapshot, g, name, |u, v, cost| {
            if let Some(e) = problem.entry(u, v) {
                problem.cost[e] = cost;
            }
        })?;
    }
    problem.check(r).map_err(|what| {
        Error::InvalidArgument(format!("multicommodity flow certificate rejected: {what}"))
    })
}

/// The rows of a snapshot are the edges: an entry of row `u` is an edge from `u`. An undirected edge
/// has one in the row of either end, of which that of the smaller one stands for it.
struct Problem<'a> {
    g: &'a Frozen,
    /// `(source, sink, demand)` per commodity.
    commodities: Vec<(usize, usize, Option<Rational>)>,
    /// The unit cost of an edge, at the entry that stands for it.
    cost: Vec<Rational>,
}

/// The offsets of the rows, the targets and the capacities of their entries.
type Rows<'a> = (&'a [usize], &'a [u32], &'a [u64]);

/// The entry that stands for the edge from `u` to `v`, unless there is none that can carry a flow.
fn entry(
    directed: bool,
    (offsets, targets, capacities): Rows,
    u: usize,
    v: usize,
) -> Option<usize> {
    let (u, v) = if directed || u < v { (u, v) } else { (v, u) };
    let row = &targets[offsets[u]..offsets[u + 1]];
    let e = offsets[u] + row.binary_search(&(v as u32)).ok()?;
    (u != v && capacities[e] > 0).then_some(e)
}

impl Problem<'_> {
    fn entry(&self, u: usize, v: usize) -> Option<usize> {
        entry(self.g.directed, self.g.out_arrays(), u, v)
    }

    /// The nodes and the entry of an edge given by the IDs of its ends.
    fn edge(&self, (u, v, _): &RationalEdge) -> Option<(usize, usize, usize)> {
        let (u, v) = (self.g.find(u)?, self.g.find(v)?);
        Some((u, v, self.entry(u, v)?))
    }

    fn capacity(&self, e: usize) -> Rational {
        Rational::from(self.g.out_arrays().2[e])
    }

    fn check(&self, r: &MulticommodityFlow) -> Checked<()> {
        let k = self.commodities.len();
        if r.routed().len() != k || r.flows().len() != k || r.potentials().len() != k {
            return Err("the result does not match the problem".into());
        }
        // The flows come first: whoever is told of the certificate knows that they are feasible.
        let value = match r.status() {
            LpStatus::Optimal => Some(self.check_flows(r)?),
            LpStatus::Infeasible => {
                if !matches!(r.objective(), FlowObjective::MinCost(_)) {
                    return Err("only a min-cost problem can be infeasible".into());
                }
                let routes = r.flows().iter().any(|flows| !flows.is_empty())
                    || r.routed().iter().any(|x| !x.is_zero());
                if routes {
                    return Err("an infeasible problem has no flow".into());
                }
                None
            }
            LpStatus::Unbounded => return Err("a flow is never unbounded".into()),
        };
        if r.value() != value.as_ref() {
            return Err("the value does not match the flows".into());
        }
        let bound = self.check_dual(r)?;
        if bound != *r.bound() {
            return Err("the stated bound does not follow from the certificate".into());
        }
        match value {
            Some(value) if value != bound => Err(format!(
                "the value {value} differs from the certificate's bound {bound}"
            )),
            None if !bound.is_positive() => Err("the infeasibility margin is not positive".into()),
            _ => Ok(()),
        }
    }

    /// The potentials and the lengths satisfy the conditions of the objective: the bound that follows.
    fn check_dual(&self, r: &MulticommodityFlow) -> Checked<Rational> {
        let mut length: BTreeMap<usize, &Rational> = BTreeMap::new();
        let mut volume = Rational::zero();
        for edge in r.lengths() {
            let (u, v, l) = edge;
            let Some((_, _, e)) = self.edge(edge) else {
                return Err(format!("length on a missing edge ({u:?}, {v:?})"));
            };
            if !l.is_positive() {
                return Err(format!("length of ({u:?}, {v:?}) must be positive"));
            }
            if length.insert(e, l).is_some() {
                return Err(format!("two lengths of ({u:?}, {v:?})"));
            }
            volume = &volume + &(l * &self.capacity(e));
        }
        // An infeasible problem is one without regard to the costs.
        let mut price = if r.status() == LpStatus::Infeasible {
            vec![Rational::zero(); self.cost.len()]
        } else {
            self.cost.clone()
        };
        for (e, l) in length {
            price[e] = &price[e] + l;
        }
        let one = Rational::one();
        let numbers = price.iter().chain(r.potentials()).chain([&one]);
        let integers = Fractions::new(numbers).numerators;
        let (price, rest) = integers.split_at(price.len());
        let (potentials, one) = (&rest[..r.potentials().len()], &rest[r.potentials().len()]);
        let mut demands = Rational::zero();
        for (i, distance) in self.distances(price).into_iter().enumerate() {
            let (demand, z) = (&self.commodities[i].2, &potentials[i]);
            // No path at all is longer than every path.
            let far = |least: &BigInt| distance.as_ref().is_none_or(|d| d >= least);
            let holds = match r.objective() {
                FlowObjective::MaxTotal => {
                    !z.is_negative() && (demand.is_some() || z.is_zero()) && far(&(one - z))
                }
                FlowObjective::MaxConcurrent => !z.is_negative() && far(z),
                FlowObjective::MinCost(_) => far(z),
            };
            if !holds {
                return Err(format!(
                    "commodity {i}: its potential violates the dual conditions"
                ));
            }
            if let Some(demand) = demand {
                demands = &demands + &(demand * &r.potentials()[i]);
            }
        }
        if *r.objective() == FlowObjective::MaxConcurrent && demands < Rational::one() {
            return Err("the potentials do not normalize the demands".into());
        }
        Ok(match r.objective() {
            FlowObjective::MaxTotal => &volume + &demands,
            FlowObjective::MaxConcurrent => volume,
            FlowObjective::MinCost(_) => &demands - &volume,
        })
    }

    /// The flows are conserved, meet the demands and fit the capacities together: their value.
    fn check_flows(&self, r: &MulticommodityFlow) -> Checked<Rational> {
        let ticker = Ticker::new();
        let mut load: BTreeMap<usize, Rational> = BTreeMap::new();
        let mut cost = Rational::zero();
        let mut total = Rational::zero();
        let lambda = r.value();
        if *r.objective() == FlowObjective::MaxConcurrent
            && lambda.is_none_or(Rational::is_negative)
        {
            return Err("λ must be nonnegative".into());
        }
        for (i, (flows, routed)) in r.flows().iter().zip(r.routed()).enumerate() {
            let (source, sink, demand) = &self.commodities[i];
            // What leaves a node without having come to it, and that is not meant to.
            let mut excess = BTreeMap::from([(*source, -routed), (*sink, routed.clone())]);
            for edge in flows {
                ticker.tick();
                let (u, v, f) = edge;
                let Some((tail, head, e)) = self.edge(edge) else {
                    return Err(format!(
                        "commodity {i}: flow on a missing edge ({u:?}, {v:?})"
                    ));
                };
                if !f.is_positive() {
                    return Err(format!("commodity {i}: flows must be positive"));
                }
                let add = |sums: &mut BTreeMap<usize, Rational>, at: usize, x: &Rational| {
                    let sum = sums.entry(at).or_insert_with(Rational::zero);
                    *sum = &*sum + x;
                };
                add(&mut load, e, f);
                add(&mut excess, tail, f);
                add(&mut excess, head, &-f);
                cost = &cost + &(f * &self.cost[e]);
            }
            if excess.values().any(|x| !x.is_zero()) {
                return Err(format!("commodity {i}: flow is not conserved at a node"));
            }
            if routed.is_negative() {
                return Err(format!("commodity {i}: negative flow"));
            }
            let enough = match (r.objective(), demand) {
                (FlowObjective::MaxTotal, demand) => demand.as_ref().is_none_or(|d| routed <= d),
                (FlowObjective::MaxConcurrent, Some(d)) => lambda.is_some_and(|l| *routed >= l * d),
                (FlowObjective::MinCost(_), Some(d)) => routed == d,
                (_, None) => false,
            };
            if !enough {
                return Err(format!(
                    "commodity {i}: the routed flow violates its demand"
                ));
            }
            total = &total + routed;
        }
        for (&e, load) in &load {
            if *load > self.capacity(e) {
                let (offsets, targets, _) = self.g.out_arrays();
                let u = offsets.partition_point(|&start| start <= e) - 1;
                let (u, v) = (self.g.id(u), self.g.id(targets[e] as usize));
                return Err(format!("edge ({u:?}, {v:?}) exceeds its capacity"));
            }
        }
        Ok(match (r.objective(), lambda) {
            (FlowObjective::MaxTotal, _) => total,
            (FlowObjective::MaxConcurrent, lambda) => lambda.expect("checked above").clone(),
            (FlowObjective::MinCost(_), _) => cost,
        })
    }

    /// The shortest distance of every commodity from its source to its sink, if there is a path. `price`
    /// is that of an edge, at the entry that stands for it, and never negative.
    fn distances(&self, price: &[BigInt]) -> Vec<Option<BigInt>> {
        // Sums of so many numbers of 64 bits as a path has edges fit 128.
        let words = price.iter().map(|x| x.to_u64().map(u128::from));
        match words.collect::<Option<Vec<u128>>>() {
            Some(words) => {
                let found = self.search_all(&words, 0, |a, b| a + b);
                found.into_iter().map(|d| d.map(BigInt::from)).collect()
            }
            None => self.search_all(price, BigInt::zero(), |a, b| a + b),
        }
    }

    fn search_all<L: Clone + Ord + Send + Sync>(
        &self,
        price: &[L],
        zero: L,
        add: impl Fn(&L, &L) -> L + Sync,
    ) -> Vec<Option<L>> {
        let mut by_source: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (i, (source, ..)) in self.commodities.iter().enumerate() {
            by_source.entry(*source).or_default().push(i);
        }
        let searches: Vec<(usize, Vec<usize>)> = by_source.into_iter().collect();
        let work = searches.len().saturating_mul(price.len()) / 4;
        // A `Frozen` counts what it does and is not for several threads.
        let (directed, rows) = (self.g.directed, self.g.out_arrays());
        let list = &self.commodities;
        let found = map_items(
            searches.len(),
            work,
            || (),
            |(), i| {
                let (source, commodities) = &searches[i];
                let sinks: Vec<usize> = commodities.iter().map(|&i| list[i].1).collect();
                search(directed, rows, *source, &sinks, price, &zero, &add)
            },
        );
        let mut distances = vec![None; self.commodities.len()];
        for ((_, commodities), found) in searches.iter().zip(found) {
            for (&i, distance) in commodities.iter().zip(found) {
                distances[i] = distance;
            }
        }
        distances
    }
}

/// The distances from `source` to the `sinks` (Dijkstra 1959).
fn search<L: Clone + Ord>(
    directed: bool,
    (offsets, targets, capacities): Rows,
    source: usize,
    sinks: &[usize],
    price: &[L],
    zero: &L,
    add: &impl Fn(&L, &L) -> L,
) -> Vec<Option<L>> {
    let ticker = Ticker::new();
    let mut distance: Vec<Option<L>> = vec![None; offsets.len() - 1];
    let mut settled = vec![false; offsets.len() - 1];
    let wanted: HashSet<usize> = sinks.iter().copied().collect();
    let mut missing = wanted.len();
    let mut queue = BinaryHeap::from([Reverse((zero.clone(), source))]);
    distance[source] = Some(zero.clone());
    while missing > 0
        && let Some(Reverse((d, u))) = queue.pop()
    {
        if std::mem::replace(&mut settled[u], true) {
            continue;
        }
        missing -= usize::from(wanted.contains(&u));
        for e in offsets[u]..offsets[u + 1] {
            ticker.tick();
            let v = targets[e] as usize;
            if settled[v] || capacities[e] == 0 {
                continue;
            }
            let edge = if directed || u < v {
                e
            } else {
                entry(directed, (offsets, targets, capacities), u, v)
                    .expect("an edge is in the rows of both ends")
            };
            let through = add(&d, &price[edge]);
            if distance[v].as_ref().is_none_or(|old| through < *old) {
                distance[v] = Some(through.clone());
                queue.push(Reverse((through, v)));
            }
        }
    }
    sinks.iter().map(|&t| distance[t].clone()).collect()
}
