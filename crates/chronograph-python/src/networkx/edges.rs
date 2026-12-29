//! Lists with an entry for every parallel edge, for the searches that follow edges.

use chronograph_core as core;
use core::algorithms::ordered::{self, Along, EdgeLists, Followed, NeighborLists};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};

use super::{Lists, Names};
use crate::IntoPyResult;
use crate::cancel::Compute;

/// Lists with an entry for every parallel edge, and beside the entries the numbers of the edges: their places among
/// the outgoing ones, of an undirected edge the first one.
type Numbered = (NeighborLists, Vec<usize>);

/// What a search along edges looks for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Goal {
    DepthFirst,
    BreadthFirst,
    Cycle,
}

impl Lists {
    /// Where the parallel edges of an outgoing entry are.
    pub(super) fn slots(&self, entry: usize) -> std::ops::Range<usize> {
        self.starts()
            .map_or(entry..entry + 1, |s| s[entry]..s[entry + 1])
    }

    fn numbered(&self, incoming: bool) -> core::Result<Numbered> {
        let opposite = if incoming || !self.directed {
            Some(self.opposite()?)
        } else {
            None
        };
        let g = self.side(incoming);
        let (mut offsets, mut targets, mut numbers) = (vec![0], Vec::new(), Vec::new());
        for v in 0..g.node_count() {
            for (&w, k) in g.of(v).iter().zip(g.entries(v)) {
                let own = match opposite {
                    Some(opposite) if incoming || opposite[k] < k => self.slots(opposite[k]),
                    _ => self.slots(k),
                };
                targets.extend(std::iter::repeat_n(w, own.len()));
                numbers.extend(own);
            }
            offsets.push(targets.len());
        }
        Ok((NeighborLists::new(offsets, targets)?, numbers))
    }

    /// The edges that a search from ``nodes`` follows, or those of the first cycle that it finds.
    pub(super) fn followed(
        &self,
        py: Python<'_>,
        goal: Goal,
        nodes: &[u32],
        along: Along,
    ) -> PyResult<Option<Vec<Followed>>> {
        py.compute(|| {
            let out = self.numbered(false)?;
            let inc = if along == Along::Out {
                out.clone()
            } else {
                self.numbered(true)?
            };
            let g = EdgeLists {
                out: (out.0.view(), &out.1),
                inc: (inc.0.view(), &inc.1),
                along,
            };
            match goal {
                Goal::DepthFirst => ordered::edge_dfs(g, nodes).map(Some),
                Goal::BreadthFirst => ordered::edge_bfs(g, nodes).map(Some),
                Goal::Cycle => ordered::find_cycle(g, nodes),
            }
        })
        .py()
    }

    /// The steps of the walk that NetworkX makes from a node along all edges of a copy of the graph, whose edges are
    /// turned around if it is directed.
    pub(super) fn walked(&self, py: Python<'_>, source: usize) -> PyResult<Vec<(u32, u32, usize)>> {
        py.compute(|| {
            let g = self.out();
            // The copy gets the edges one by one, from each node to its neighbors, and lists them in that order.
            let mut lists: Vec<Vec<(u32, usize)>> = vec![Vec::new(); g.node_count()];
            for u in 0..g.node_count() {
                for (&v, k) in g.of(u).iter().zip(g.entries(u)) {
                    if !self.directed && (v as usize) < u {
                        continue;
                    }
                    for slot in self.slots(k) {
                        lists[v as usize].push((u as u32, slot));
                        if !self.directed && v as usize != u {
                            lists[u].push((v, slot));
                        }
                    }
                }
            }
            let (mut offsets, mut targets, mut numbers) = (vec![0], Vec::new(), Vec::new());
            for list in lists {
                targets.extend(list.iter().map(|entry| entry.0));
                numbers.extend(list.iter().map(|entry| entry.1));
                offsets.push(targets.len());
            }
            let turned = NeighborLists::new(offsets, targets)?;
            ordered::euler_walk(turned.view(), &numbers, source)
        })
        .py()
    }
}

impl<'py> Names<'_, 'py> {
    /// An edge as NetworkX has it: its ends, its key in a multigraph, and more.
    pub(super) fn edge(
        &self,
        ends: (u32, u32),
        key: Option<(&Bound<'py, PyList>, usize)>,
        more: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let mut items = vec![self.one(ends.0)?, self.one(ends.1)?];
        if let Some((keys, place)) = key {
            items.push(keys.get_item(place)?);
        }
        items.extend(more.cloned());
        PyTuple::new(self.py, items)
    }
}
