//! Shortest paths between all nodes in tables.

use super::{Cost, NO_NODE, Neighbors, Total};
use crate::algorithms::memory::{check_dense, reserve, square};
use crate::cancel::Ticker;
use crate::error::Result;

/// Distances and predecessors for every pair of nodes (see [`floyd_warshall`]).
#[derive(Clone, Debug, PartialEq)]
pub struct AllPairs<S> {
    /// The distance from `u` to `v` at `u * n + v`, for `n` nodes; `None` if there is no path.
    pub distances: Vec<Option<S>>,
    /// At the same place the node before `v` on a shortest path from `u`, [`NO_NODE`] if there is none.
    pub previous: Vec<u32>,
    /// For every node the others that it leads to, and itself if it has a self-loop: its neighbors first, then
    /// the rest in the order in which the method finds them.
    pub found: Vec<Vec<u32>>,
}

/// Shortest paths between all pairs of nodes by the method of Floyd and Warshall, whatever the sign of
/// the costs; `None` if there is a cycle of negative cost. `LimitExceeded` if there is no memory for the
/// tables. `O(n³)`.
pub fn floyd_warshall<C: Cost>(g: Neighbors<'_>, costs: &[C]) -> Result<Option<AllPairs<C::Sum>>> {
    g.check_costs(costs)?;
    let ticker = Ticker::new();
    let n = g.node_count();
    check_dense(n, n, size_of::<Option<C::Sum>>() + 2 * size_of::<u32>())?;
    let zero = C::Sum::default();
    let mut distances: Vec<Option<C::Sum>> = square(n, None)?;
    let mut previous = square(n, NO_NODE)?;
    let mut found = Vec::with_capacity(n);
    for u in 0..n {
        for (&v, &cost) in g.of(u).iter().zip(&costs[g.entries(u)]) {
            distances[u * n + v as usize] = Some(cost.alone());
            previous[u * n + v as usize] = u as u32;
        }
        found.push(g.of(u).to_vec());
        let own = &mut distances[u * n + u];
        if own.is_some_and(|own| own < zero) {
            return Ok(None);
        }
        *own = Some(zero);
    }
    let (mut onward, mut before) = (Vec::new(), Vec::new());
    for w in 0..n {
        onward.clear();
        onward.extend_from_slice(&distances[w * n..(w + 1) * n]);
        before.clear();
        before.extend_from_slice(&previous[w * n..(w + 1) * n]);
        for u in 0..n {
            ticker.tick_by(1 + n / 64);
            let Some(first) = distances[u * n + w] else {
                continue;
            };
            let row = distances[u * n..(u + 1) * n].iter_mut();
            let row = row.zip(&mut previous[u * n..(u + 1) * n]);
            for (v, ((own, last), (&rest, &there))) in
                row.zip(onward.iter().zip(&before)).enumerate()
            {
                let Some(rest) = rest else { continue };
                let way = C::join(first, rest);
                match own {
                    Some(own) if way < *own => {}
                    None if way.into() < Total::Float(f64::INFINITY) => {
                        reserve(&mut found[u], 1, "a list of the nodes that one leads to")?;
                        found[u].push(v as u32);
                    }
                    _ => continue,
                }
                *own = Some(way);
                *last = there;
            }
            // From here on, costs would double with every node: there is no answer to look for.
            if distances[u * n + u].is_some_and(|own| own < zero) {
                return Ok(None);
            }
        }
    }
    Ok(Some(AllPairs {
        distances,
        previous,
        found,
    }))
}
