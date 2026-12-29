//! Versions made of neighbor lists.

use super::Neighbors;
use crate::bulk::{Content, Edge};
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};

/// A version with the edges of the lists `g`, for the functions of the library whose results do not
/// depend on the order of the lists. The ID of a node is its number, with as many leading zeros as the order
/// of the IDs takes to be that of the numbers. `weights` has the weight of every entry (without it, they are
/// all 1); of an undirected edge, that of the entry in the list of its smaller end counts.
/// `InvalidArgument` unless there is a weight for every entry and every neighbor is once in a list.
/// `O(n + m log m)`.
///
/// ```
/// use chronograph_core::algorithms::ordered::{NeighborLists, to_snapshot};
///
/// let lists = NeighborLists::new(vec![0, 2, 3, 4], vec![2, 1, 0, 0])?;
/// let version = to_snapshot(lists.view(), false, Some(&[7, 5, 5, 7]))?;
/// assert_eq!(version.edges(), [("0".into(), "1".into(), 5), ("0".into(), "2".into(), 7)]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn to_snapshot(g: Neighbors<'_>, directed: bool, weights: Option<&[u64]>) -> Result<Snapshot> {
    if let Some(weights) = weights {
        g.check_costs(weights)?;
    }
    let ticker = Ticker::new();
    let n = g.node_count();
    let width = n.saturating_sub(1).to_string().len();
    let nodes = (0..n).map(|v| {
        ticker.tick();
        format!("{v:0width$}").into()
    });
    let nodes = nodes.collect();
    let mut edges = Vec::new();
    let mut row: Vec<(u32, u64)> = Vec::new();
    for u in 0..n {
        ticker.tick();
        row.clear();
        let entries = g.of(u).iter().zip(g.entries(u));
        let own = entries.filter(|&(&v, _)| directed || v as usize >= u);
        row.extend(own.map(|(&v, k)| (v, weights.map_or(1, |weights| weights[k]))));
        cancel::sort_by(&mut row, |a, b| a.0.cmp(&b.0));
        if row.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(Error::InvalidArgument(
                "neighbor lists: a neighbor is there twice".into(),
            ));
        }
        edges.extend(row.iter().map(|&(v, weight)| Edge {
            u: u as u32,
            v,
            weight,
            attrs: None,
        }));
    }
    let mut graph = Graph::new(directed);
    graph.fill(Content {
        nodes,
        node_attrs: Vec::new(),
        edges,
        positions: None,
    })?;
    Ok(graph.commit(""))
}
