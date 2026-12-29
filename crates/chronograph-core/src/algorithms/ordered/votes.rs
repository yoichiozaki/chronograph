//! The election of the nodes that spread something best.

use super::{Neighbors, read};
use crate::cancel::Ticker;

/// At most `count` nodes by the method VoteRank (Zhang et al., 2016). In every round, each node votes for its
/// neighbors, in a directed graph for those that lead to it, with its ability, which is 1 at first. The node with
/// the most votes is elected, the first one of several. From then on it has no vote and gets none, and the ability
/// of its neighbors goes down by one over the mean degree. The election ends early when nobody gets a vote.
///
/// `parallel` says for how many edges an entry stands. The votes are added up in the order of the edges: the
/// abilities are no round numbers, so the order can decide between two nodes with as many votes.
/// `O(count (n + m))`.
pub fn voterank(
    g: Neighbors<'_>,
    directed: bool,
    parallel: impl Fn(usize) -> usize,
    count: usize,
) -> Vec<u32> {
    let ticker = Ticker::new();
    let n = g.node_count();
    let mut degrees = 0;
    for u in 0..n {
        for (&w, k) in g.of(u).iter().zip(g.entries(u)) {
            // An undirected self-loop is in one list, but has two ends.
            let ends = if !directed && w as usize == u { 2 } else { 1 };
            degrees += ends * parallel(k);
        }
    }
    let loss = 1.0 / (degrees as f64 / n as f64);
    let mut ability = vec![1.0f64; n];
    let mut votes = vec![0.0f64; n];
    let mut elected: Vec<u32> = Vec::new();
    for _ in 0..count.min(n) {
        votes.fill(0.0);
        for u in 0..n {
            let entries = g.entries(u);
            read(&ticker, entries.len());
            for (&w, k) in g.of(u).iter().zip(entries) {
                let w = w as usize;
                if !directed && w < u {
                    continue; // This edge has come with its other end.
                }
                for _ in 0..parallel(k) {
                    votes[u] += ability[w];
                    if !directed {
                        votes[w] += ability[u];
                    }
                }
            }
        }
        for &v in &elected {
            votes[v as usize] = 0.0;
        }
        let first = |best: usize, v: usize| if votes[v] > votes[best] { v } else { best };
        let best = (1..n).fold(0, first);
        if votes[best] == 0.0 {
            break;
        }
        elected.push(best as u32);
        ability[best] = 0.0;
        for (&w, k) in g.of(best).iter().zip(g.entries(best)) {
            for _ in 0..parallel(k) {
                let left = &mut ability[w as usize];
                *left = (*left - loss).max(0.0);
            }
        }
    }
    elected
}
