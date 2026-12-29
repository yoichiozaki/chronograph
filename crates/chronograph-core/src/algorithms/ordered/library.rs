//! Functions of the library that tell more here than there.

use super::super::{clustering, community, links};
use crate::error::Result;
use crate::graph::Snapshot;

/// The communities of [`greedy_modularity_communities`](super::super::greedy_modularity_communities), each at
/// the place of the node that the others have joined. The other places are empty. There are more than `best_n` if
/// no two of them are adjacent.
pub fn merged_by_modularity(
    snapshot: &Snapshot,
    resolution: f64,
    cutoff: usize,
    best_n: Option<usize>,
    weighted: bool,
) -> Result<Vec<Vec<usize>>> {
    community::merged_by_modularity(snapshot, resolution, cutoff, best_n, weighted, false)
}

/// The similarities of [`simrank_similarity`](super::super::simrank_similarity) as the rows of a matrix, once
/// `close` holds for every old and new value. None if that takes more iterations.
pub fn simrank(
    snapshot: &Snapshot,
    importance_factor: f64,
    max_iterations: u32,
    weighted: bool,
    close: impl Fn(f64, f64) -> bool,
) -> Result<Option<Vec<f64>>> {
    links::simrank(snapshot, importance_factor, max_iterations, weighted, close)
}

/// The values of [`square_clustering`](super::super::square_clustering) by node, None where no square is
/// possible.
pub fn square_shares(snapshot: &Snapshot) -> Result<Vec<Option<f64>>> {
    clustering::square_shares(snapshot)
}
