//! Searches in the order of given neighbor lists, with the results of NetworkX.
//!
//! The other functions of the library go through nodes and neighbors in the order of their IDs, so that
//! a result does not depend on how a graph came about. In NetworkX it does: a node lists its neighbors
//! in the order in which their edges were added, and that order decides which of several shortest paths
//! a function returns, which component comes first, and which of the nodes that could come next in a
//! topological order does. The functions of this module take the lists as they are and make the same
//! choices as NetworkX 3.7. The Python package uses them for its backend of NetworkX.
//!
//! A node is a number below the number of nodes, and nodes are in the order of their numbers. Whether a
//! graph is directed shows in what the caller passes: a function that needs both directions takes the
//! outgoing and the incoming lists, which are the same ones for an undirected graph. An undirected edge is
//! in the lists of both ends, a self-loop once. Costs lie beside the targets, one for every entry.
//!
//! ```
//! use chronograph_core::algorithms::ordered::{NeighborLists, bfs_edges, dijkstra};
//!
//! // 0 -> 2, 0 -> 1, 1 -> 3, 2 -> 3: node 0 lists 2 before 1.
//! let lists = NeighborLists::new(vec![0, 2, 3, 4, 4], vec![2, 1, 3, 3])?;
//! let g = lists.view();
//! assert_eq!(bfs_edges(g, 0, None)?, [(0, 2), (0, 1), (2, 3)]);
//!
//! let costs = [0.5, 0.25, 1.0, 0.75];
//! let search = dijkstra(g, &costs, &[0], None, None)?;
//! assert_eq!(search.nodes, [0, 1, 2, 3]); // the nearest first
//! // Over 1 and over 2 it is as far to 3. The way that was found first counts, over the nearer node.
//! assert_eq!((search.distance(3), search.path(3)), (Some(1.25), Some(vec![0, 1, 3])));
//! # Ok::<(), chronograph_core::Error>(())
//! ```
//!
//! From a version, [`CompressedAdjacency::out_view`] and [`CompressedAdjacency::in_view`] give the lists
//! in the order of the IDs, without a copy.

// To make the choices of NetworkX, the algorithms here follow its code step by step. So its notice belongs to them:
//
// Copyright (c) 2004-2026, NetworkX Developers
// Aric Hagberg <hagberg@lanl.gov>
// Dan Schult <dschult@colgate.edu>
// Pieter Swart <swart@lanl.gov>
// All rights reserved.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are
// met:
//
//   * Redistributions of source code must retain the above copyright
//     notice, this list of conditions and the following disclaimer.
//
//   * Redistributions in binary form must reproduce the above
//     copyright notice, this list of conditions and the following
//     disclaimer in the documentation and/or other materials provided
//     with the distribution.
//
//   * Neither the name of the NetworkX Developers nor the names of its
//     contributors may be used to endorse or promote products derived
//     from this software without specific prior written permission.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
// "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
// LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
// A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
// OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
// SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
// LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
// DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
// THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
// (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
// OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

use std::cmp::Ordering;
use std::fmt::Debug;
use std::ops::Range;

use super::CompressedAdjacency;
use crate::cancel::Ticker;
use crate::error::{Error, Result};

mod betweenness;
mod cliques;
mod components;
mod cycles;
mod dag;
mod edges;
mod library;
mod matrix;
mod paths;
mod power;
mod reached;
mod search;
mod simple;
mod spanning;
#[cfg(test)]
mod tests;
mod version;
mod votes;

pub use betweenness::*;
pub use cliques::*;
pub use components::*;
pub use cycles::*;
pub use dag::*;
pub use edges::*;
pub use library::*;
pub use matrix::*;
pub use paths::*;
pub use power::*;
pub use search::*;
pub use simple::*;
pub use spanning::*;
pub use version::to_snapshot;
pub use votes::voterank;

/// No node, in an array of nodes.
pub const NO_NODE: u32 = u32::MAX;

/// Neighbor lists that own their arrays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeighborLists {
    offsets: Vec<usize>,
    targets: Vec<u32>,
}

impl NeighborLists {
    /// The lists in which node `v` has the neighbors `targets[offsets[v]..offsets[v + 1]]`.
    /// `InvalidArgument` unless the offsets start at 0, never fall and end at the number of targets, and
    /// every target is a node.
    pub fn new(offsets: Vec<usize>, targets: Vec<u32>) -> Result<NeighborLists> {
        let invalid = |what: &str| Err(Error::InvalidArgument(format!("neighbor lists: {what}")));
        if offsets.first() != Some(&0) || offsets.last() != Some(&targets.len()) {
            return invalid("the offsets must start at 0 and end at the number of targets");
        }
        if !offsets.is_sorted() {
            return invalid("the offsets must not fall");
        }
        let nodes = offsets.len() - 1;
        if nodes >= NO_NODE as usize {
            return Err(Error::CapacityExceeded);
        }
        if targets.iter().any(|&v| v as usize >= nodes) {
            return invalid("every target must be a node");
        }
        Ok(NeighborLists { offsets, targets })
    }

    /// The lists, for the functions of this module.
    pub fn view(&self) -> Neighbors<'_> {
        Neighbors {
            offsets: &self.offsets,
            targets: &self.targets,
        }
    }
}

/// The neighbors of every node, each list in an order of its own.
#[derive(Clone, Copy, Debug)]
pub struct Neighbors<'a> {
    offsets: &'a [usize],
    targets: &'a [u32],
}

impl CompressedAdjacency {
    /// The outgoing lists (all neighbors if undirected), in the order of the IDs.
    pub fn out_view(&self) -> Neighbors<'_> {
        Neighbors {
            offsets: self.out_offsets(),
            targets: self.out_targets(),
        }
    }

    /// The incoming lists (the same as the outgoing ones if undirected), in the order of the IDs.
    pub fn in_view(&self) -> Neighbors<'_> {
        Neighbors {
            offsets: self.in_offsets(),
            targets: self.in_sources(),
        }
    }
}

impl<'a> Neighbors<'a> {
    /// The number of nodes.
    pub fn node_count(self) -> usize {
        self.offsets.len() - 1
    }

    /// The number of entries of all lists.
    pub fn entry_count(self) -> usize {
        self.targets.len()
    }

    /// The neighbors of `v`.
    #[inline]
    pub fn of(self, v: usize) -> &'a [u32] {
        &self.targets[self.entries(v)]
    }

    /// Where the list of `v` lies among the entries of all lists, and its costs among all costs.
    #[inline]
    pub fn entries(self, v: usize) -> Range<usize> {
        self.offsets[v]..self.offsets[v + 1]
    }

    /// For every entry `u` in the list of `v` the place of the entry `v` in the list of `u` in `others`,
    /// which are the lists of the other direction, or these if the graph is undirected.
    /// `InvalidArgument` if there is none. `O(n + m)`.
    pub fn opposites(self, others: Neighbors<'_>) -> Result<Vec<usize>> {
        let n = self.node_count();
        let missing = || Error::InvalidArgument("neighbor lists: an entry has no opposite".into());
        if others.node_count() != n || others.entry_count() != self.entry_count() {
            return Err(missing());
        }
        // The entries of `others` by their target: those that `v` has to find come together.
        let ticker = Ticker::new();
        let mut next = vec![0usize; n + 1];
        for &v in others.targets {
            next[v as usize + 1] += 1;
        }
        for v in 0..n {
            next[v + 1] += next[v];
        }
        let starts = next.clone();
        let mut by_target = vec![(0u32, 0usize); others.entry_count()];
        for u in 0..n {
            ticker.tick();
            for k in others.entries(u) {
                let place = &mut next[others.targets[k] as usize];
                by_target[*place] = (u as u32, k);
                *place += 1;
            }
        }
        let mut place = vec![(NO_NODE, 0usize); n];
        let mut out = vec![0usize; self.entry_count()];
        for v in 0..n {
            ticker.tick();
            for &(u, k) in &by_target[starts[v]..starts[v + 1]] {
                place[u as usize] = (v as u32, k);
            }
            for k in self.entries(v) {
                match place[self.targets[k] as usize] {
                    (of, there) if of == v as u32 => out[k] = there,
                    _ => return Err(missing()),
                }
            }
        }
        Ok(out)
    }

    /// `InvalidArgument` if one of `nodes` is none of the graph.
    pub fn check(self, nodes: impl IntoIterator<Item = usize>) -> Result<()> {
        let n = self.node_count();
        match nodes.into_iter().find(|&v| v >= n) {
            None => Ok(()),
            Some(v) => Err(Error::InvalidArgument(format!(
                "node {v} of a graph with {n} nodes"
            ))),
        }
    }

    /// `InvalidArgument` unless there is a cost for every entry.
    pub fn check_costs<C>(self, costs: &[C]) -> Result<()> {
        if costs.len() == self.entry_count() {
            return Ok(());
        }
        Err(Error::InvalidArgument(format!(
            "{} costs for {} entries",
            costs.len(),
            self.entry_count()
        )))
    }
}

/// Polls for the reading of a list of this length.
#[inline(always)]
fn read(ticker: &Ticker, entries: usize) {
    ticker.tick_by(1 + entries / 256);
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for u64 {}
    impl Sealed for i64 {}
    impl Sealed for f64 {}
    impl Sealed for super::Number {}
    impl Sealed for super::Total {}
}

/// What an edge can cost: `u64` and `i64`, whose sums are exact, `f64`, whose sums round as in every
/// language, [`Number`], which is one of both, as in Python, and what a path of such edges costs.
pub trait Cost: Copy + Debug + Send + Sync + sealed::Sealed {
    /// The cost of a path. Its default is the cost of a path without edges.
    type Sum: Copy + Debug + Default + PartialEq + PartialOrd + Send + Sync + Into<Total>;

    /// The cost of a path of cost `path` and this edge behind it.
    fn after(self, path: Self::Sum) -> Self::Sum;

    /// The cost of two paths, one behind the other.
    fn join(a: Self::Sum, b: Self::Sum) -> Self::Sum;

    /// The cost itself, as that of a path of one edge.
    fn alone(self) -> Self::Sum {
        self.after(Self::Sum::default())
    }
}

macro_rules! whole_cost {
    ($t:ty) => {
        impl Cost for $t {
            type Sum = i128;

            #[inline]
            fn after(self, path: i128) -> i128 {
                path + i128::from(self)
            }

            #[inline]
            fn join(a: i128, b: i128) -> i128 {
                a + b
            }
        }
    };
}
whole_cost!(u64);
whole_cost!(i64);

impl Cost for f64 {
    type Sum = f64;

    #[inline]
    fn after(self, path: f64) -> f64 {
        path + self
    }

    #[inline]
    fn join(a: f64, b: f64) -> f64 {
        a + b
    }
}

/// A whole number or a float.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    /// A whole number.
    Int(i64),
    /// A float.
    Float(f64),
}

/// A sum of [`Number`]s: exact as long as all of them are whole, and a float from the first other one
/// on. Two of them compare by their exact values.
#[derive(Clone, Copy, Debug)]
pub enum Total {
    /// The exact sum of whole numbers.
    Int(i128),
    /// A sum with floats in it.
    Float(f64),
}

impl Total {
    /// The value as a float, rounded if it has to be.
    pub fn as_f64(self) -> f64 {
        match self {
            Total::Int(x) => x as f64,
            Total::Float(x) => x,
        }
    }
}

impl std::ops::Neg for Total {
    type Output = Total;

    fn neg(self) -> Total {
        match self {
            Total::Int(x) => Total::Int(-x),
            Total::Float(x) => Total::Float(-x),
        }
    }
}

impl std::ops::Add for Total {
    type Output = Total;

    fn add(self, other: Total) -> Total {
        match (self, other) {
            (Total::Int(a), Total::Int(b)) => Total::Int(a + b),
            (a, b) => Total::Float(a.as_f64() + b.as_f64()),
        }
    }
}

impl Default for Total {
    fn default() -> Total {
        Total::Int(0)
    }
}

impl From<i128> for Total {
    fn from(x: i128) -> Total {
        Total::Int(x)
    }
}

impl From<u64> for Total {
    fn from(x: u64) -> Total {
        Total::Int(x.into())
    }
}

impl From<i64> for Total {
    fn from(x: i64) -> Total {
        Total::Int(x.into())
    }
}

impl From<f64> for Total {
    fn from(x: f64) -> Total {
        Total::Float(x)
    }
}

impl From<Number> for Total {
    fn from(x: Number) -> Total {
        match x {
            Number::Int(x) => Total::Int(x.into()),
            Number::Float(x) => Total::Float(x),
        }
    }
}

/// How a whole number compares with a float, by their exact values.
fn compare_whole(a: i128, b: f64) -> Option<Ordering> {
    /// 2^127, the first float beyond every `i128`.
    const BEYOND: f64 = 170_141_183_460_469_231_731_687_303_715_884_105_728.0;
    if b.is_nan() {
        return None;
    }
    if b >= BEYOND {
        return Some(Ordering::Less);
    }
    if b < -BEYOND {
        return Some(Ordering::Greater);
    }
    let whole = b.trunc();
    match a.cmp(&(whole as i128)) {
        Ordering::Equal => 0.0f64.partial_cmp(&(b - whole)),
        other => Some(other),
    }
}

impl PartialOrd for Total {
    fn partial_cmp(&self, other: &Total) -> Option<Ordering> {
        match (*self, *other) {
            (Total::Int(a), Total::Int(b)) => Some(a.cmp(&b)),
            (Total::Float(a), Total::Float(b)) => a.partial_cmp(&b),
            (Total::Int(a), Total::Float(b)) => compare_whole(a, b),
            (Total::Float(a), Total::Int(b)) => compare_whole(b, a).map(Ordering::reverse),
        }
    }
}

impl PartialEq for Total {
    fn eq(&self, other: &Total) -> bool {
        self.partial_cmp(other) == Some(Ordering::Equal)
    }
}

impl Cost for Total {
    type Sum = Total;

    #[inline]
    fn after(self, path: Total) -> Total {
        path + self
    }

    #[inline]
    fn join(a: Total, b: Total) -> Total {
        a + b
    }
}

impl Cost for Number {
    type Sum = Total;

    #[inline]
    fn after(self, path: Total) -> Total {
        path + self.into()
    }

    #[inline]
    fn join(a: Total, b: Total) -> Total {
        a + b
    }
}
