//! The two iterative depth-first walks with low links: strongly connected components and
//! biconnected blocks.
//!
//! `arc(v, pos)` gives the neighbor of `v` at `pos`, `Some(None)` for one to skip and `None` after
//! the last. It is called once for each step, so it is also the place to look whether the call was
//! cancelled. A self-loop changes nothing.

use super::frozen::NONE;

/// The place of a node whose component is complete: later than that of any open node.
const DONE: u32 = NONE - 1;

/// What the walks note about every node.
pub(super) struct Marks {
    /// The place in the order of discovery, [`NONE`] before.
    index: Vec<u32>,
    low: Vec<u32>,
    next: u32,
}

impl Marks {
    pub(super) fn new(n: usize) -> Marks {
        Marks {
            index: vec![NONE; n],
            low: vec![0; n],
            next: 0,
        }
    }

    /// Prepares another walk after one that saw no other nodes than `nodes`.
    pub(super) fn reset(&mut self, nodes: &[usize]) {
        for &v in nodes {
            self.index[v] = NONE;
        }
        self.next = 0;
    }

    fn enter(&mut self, v: usize) {
        self.index[v] = self.next;
        self.low[v] = self.next;
        self.next += 1;
    }

    fn lower(&mut self, v: usize, to: u32) {
        self.low[v] = self.low[v].min(to);
    }
}

/// Tarjan's algorithm from `roots`: `found` gets the members of every strongly connected
/// component, in reverse topological order of the condensation (sinks first).
pub(super) fn strong_components(
    marks: &mut Marks,
    roots: impl IntoIterator<Item = usize>,
    mut arc: impl FnMut(usize, usize) -> Option<Option<usize>>,
    mut found: impl FnMut(&[usize]),
) {
    let mut open: Vec<usize> = Vec::new();
    let mut calls: Vec<(usize, usize)> = Vec::new();
    for root in roots {
        if marks.index[root] != NONE {
            continue;
        }
        marks.enter(root);
        open.push(root);
        calls.push((root, 0));
        while let Some((v, pos)) = calls.last_mut() {
            let v = *v;
            let next = arc(v, *pos);
            *pos += 1;
            match next {
                Some(Some(w)) if marks.index[w] == NONE => {
                    marks.enter(w);
                    open.push(w);
                    calls.push((w, 0));
                }
                Some(Some(w)) => marks.lower(v, marks.index[w]),
                Some(None) => {}
                None => {
                    calls.pop();
                    if let Some(&(parent, _)) = calls.last() {
                        marks.lower(parent, marks.low[v]);
                    }
                    if marks.low[v] == marks.index[v] {
                        let start = open.iter().rposition(|&w| w == v).unwrap_or(0);
                        for &w in &open[start..] {
                            marks.index[w] = DONE;
                        }
                        found(&open[start..]);
                        open.truncate(start);
                    }
                }
            }
        }
    }
}

/// Hopcroft and Tarjan's algorithm from `roots` in an undirected graph: `found` gets the edges of
/// every biconnected block, each once.
pub(super) fn blocks(
    marks: &mut Marks,
    roots: impl IntoIterator<Item = usize>,
    mut arc: impl FnMut(usize, usize) -> Option<Option<usize>>,
    mut found: impl FnMut(&[(usize, usize)]),
) {
    const NO_PARENT: usize = usize::MAX;
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut calls: Vec<(usize, usize, usize)> = Vec::new();
    for root in roots {
        if marks.index[root] != NONE {
            continue;
        }
        marks.enter(root);
        calls.push((NO_PARENT, root, 0));
        while let Some((parent, v, pos)) = calls.last_mut() {
            let (parent, v) = (*parent, *v);
            let next = arc(v, *pos);
            *pos += 1;
            match next {
                Some(Some(w)) if w != parent => {
                    if marks.index[w] == NONE {
                        marks.enter(w);
                        edges.push((v, w));
                        calls.push((v, w, 0));
                    } else if marks.index[w] < marks.index[v] {
                        marks.lower(v, marks.index[w]);
                        edges.push((v, w));
                    }
                }
                Some(_) => {}
                None => {
                    calls.pop();
                    if parent == NO_PARENT {
                        continue;
                    }
                    marks.lower(parent, marks.low[v]);
                    if marks.low[v] >= marks.index[parent] {
                        let start = edges.iter().rposition(|&e| e == (parent, v)).unwrap_or(0);
                        found(&edges[start..]);
                        edges.truncate(start);
                    }
                }
            }
        }
    }
}
