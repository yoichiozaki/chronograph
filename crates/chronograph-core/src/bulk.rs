//! Building a version in one pass.
//!
//! The first version of a lineage mostly comes as a whole: a document, a snapshot file, the graph of
//! another library. Its source has it in order, or can sort it once by numbers, so nothing has to be
//! looked up, hashed or searched edit by edit. [`Graph::fill`] takes a [`Content`] in order and builds
//! the persistent structures from the leaves up. They are the ones that the edits would have made: the
//! same handles, tries and buckets, so that later versions share what they always shared.

use std::collections::HashMap;
use std::sync::Arc;

use crate::adjacency::{Adj, Bucket};
use crate::attrs::Attrs;
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::{EdgeAttrBucket, Graph, NodeEntry, live_nodes_fit};
use crate::lookup::Lookups;
use crate::pvec::PVec;
use crate::symbols::{Handle, MAX_HANDLES, Mark};
use crate::version::Lineage;

/// What a version holds, in order. Positions refer to `nodes`.
#[derive(Clone, Default)]
pub(crate) struct Content {
    /// Node IDs, strictly increasing and not empty.
    pub(crate) nodes: Vec<Arc<str>>,
    /// The nodes with attributes by position, strictly increasing.
    pub(crate) node_attrs: Vec<(u32, Arc<Attrs>)>,
    /// Edges, strictly increasing by `(u, v)`; undirected ones have `u <= v`.
    pub(crate) edges: Vec<Edge>,
    /// The positions of the nodes by ID, if the source has them at hand.
    pub(crate) positions: Option<HashMap<Arc<str>, u32>>,
}

/// An edge between the nodes at positions `u` and `v`.
#[derive(Clone)]
pub(crate) struct Edge {
    pub(crate) u: u32,
    pub(crate) v: u32,
    pub(crate) weight: u64,
    /// Its attributes, valid and not empty, if it has any.
    pub(crate) attrs: Option<Arc<Attrs>>,
}

/// The positions of `names`, all different, in the order of the names.
///
/// A comparison of two strings visits both, and IRIs begin alike. So groups of names with the same
/// beginning are sorted by their next eight bytes, which lie side by side.
pub(crate) fn text_order(names: &[Arc<str>]) -> Vec<u32> {
    let ticker = Ticker::new();
    let mut sorted: Vec<(u64, u32)> = (0..names.len() as u32).map(|i| (0, i)).collect();
    let mut groups = vec![(0..names.len(), 0)];
    while let Some((range, depth)) = groups.pop() {
        let group = &mut sorted[range.clone()];
        // Few names are compared as they are, and so are names that differ late or only in length.
        if group.len() <= 8 || depth >= 256 {
            cancel::sort_by(group, |a, b| names[a.1 as usize].cmp(&names[b.1 as usize]));
            continue;
        }
        for (key, i) in group.iter_mut() {
            ticker.tick();
            let rest = names[*i as usize].as_bytes().get(depth..).unwrap_or(&[]);
            let mut next = [0; 8];
            let n = rest.len().min(8);
            next[..n].copy_from_slice(&rest[..n]);
            *key = u64::from_be_bytes(next);
        }
        cancel::sort_by(group, |a, b| a.0.cmp(&b.0));
        let mut start = range.start;
        for equal in group.chunk_by(|a, b| a.0 == b.0) {
            if equal.len() > 1 {
                groups.push((start..start + equal.len(), depth + 8));
            }
            start += equal.len();
        }
    }
    sorted.into_iter().map(|(_, i)| i).collect()
}

/// Adjacency lists by the position of their owner.
struct Lists {
    starts: Vec<usize>,
    entries: Vec<Adj>,
}

impl Lists {
    /// Groups `entries`, each with its owner among `n` nodes, which keep their order within a group.
    fn new(n: usize, entries: impl Iterator<Item = (u32, Adj)> + Clone) -> Lists {
        let mut starts = vec![0usize; n + 1];
        let ticker = Ticker::new();
        for (owner, _) in entries.clone() {
            ticker.tick();
            starts[owner as usize + 1] += 1;
        }
        for i in 0..n {
            starts[i + 1] += starts[i];
        }
        let mut next = starts.clone();
        let mut sorted = vec![Adj::new(0, 0); starts[n]];
        for (owner, entry) in entries {
            ticker.tick();
            sorted[next[owner as usize]] = entry;
            next[owner as usize] += 1;
        }
        Lists {
            starts,
            entries: sorted,
        }
    }

    fn bucket(&self, owner: u32) -> Bucket {
        let range = self.starts[owner as usize]..self.starts[owner as usize + 1];
        Bucket::from_sorted_iter(self.entries[range].iter().copied())
    }

    /// The number of lists that are not empty.
    fn used(&self) -> usize {
        self.starts.windows(2).filter(|w| w[0] < w[1]).count()
    }
}

impl Graph {
    /// Makes `content` the working state of a workspace without nodes, as if its nodes, edges and
    /// attributes had been added in order. `CapacityExceeded` is the only error, and then nothing
    /// changes, as after a cancellation. `O(n + m)`, plus the hashes of the IDs that the lineage does not
    /// know yet. If other branches have interned some of them in another order, the nodes and the edges
    /// with attributes are sorted by their handles, too.
    pub(crate) fn fill(&mut self, content: Content) -> Result<()> {
        if self.claims.is_some() || Arc::strong_count(&self.lineage) > 1 {
            return self.transaction(|g| g.fill_in(content));
        }
        // Nobody else can see the IDs of a lineage without a version. So they can be taken back all at
        // once, and claiming each of them, which would cost more than the rest, is not needed.
        struct TakeBack(Arc<Lineage>, Option<Mark>);
        impl Drop for TakeBack {
            fn drop(&mut self) {
                if let Some(mark) = self.1.take() {
                    self.0.symbols.restore(mark);
                }
            }
        }
        let mut before = TakeBack(self.lineage.clone(), Some(self.lineage.symbols.mark()));
        self.attempt(false, |g| g.fill_in(content))?;
        before.1 = None;
        Ok(())
    }

    fn fill_in(&mut self, content: Content) -> Result<()> {
        debug_assert!(self.state.node_count() == 0 && !self.state.has_attributes());
        let Content {
            nodes,
            node_attrs,
            mut edges,
            positions,
        } = content;
        debug_assert!(nodes.is_sorted_by(|a, b| a < b));
        debug_assert!(edges.is_sorted_by(|a, b| (a.u, a.v) < (b.u, b.v)));
        if nodes.is_empty() {
            return Ok(());
        }
        let symbols = &self.lineage.symbols;
        let known = || {
            let names: Vec<&str> = nodes.iter().map(|n| &**n).collect();
            symbols.lookup_many(&names).iter().flatten().count()
        };
        let fit = |new: usize| symbols.len().saturating_add(new) <= MAX_HANDLES;
        if !live_nodes_fit(0, nodes.len()) || !(fit(nodes.len()) || fit(nodes.len() - known())) {
            return Err(Error::CapacityExceeded);
        }
        let handles = if self.claims.is_none()
            && self.tentative.is_none()
            && symbols.intern_first(&nodes, positions)
        {
            (0..nodes.len() as Handle).collect()
        } else {
            symbols.intern_many(&nodes, self.claims.as_mut())?
        };
        let bound = handles.iter().map(|&h| h as usize + 1).max().unwrap_or(0);
        // In a new lineage the handles follow the IDs. Where other branches have interned IDs before,
        // the tries, which are in the order of the handles, need a sort.
        let in_order = handles.is_sorted();
        self.note_content(&handles, &node_attrs, &edges);

        let directed = self.lineage.directed;
        let handle = |position: u32| handles[position as usize];
        let tail = |e: &Edge| (e.u, Adj::new(handle(e.v), e.weight));
        let head = |e: &Edge| (e.v, Adj::new(handle(e.u), e.weight));
        // Each list comes out in the order of its neighbors' IDs. For an undirected node that is
        // first the edges that it ends, whose other ends are smaller, then those that it starts.
        let (out, inc) = if directed {
            let out = Lists::new(nodes.len(), edges.iter().map(tail));
            (out, Some(Lists::new(nodes.len(), edges.iter().map(head))))
        } else {
            let both = |e| std::iter::once(tail(e)).chain((e.u != e.v).then(|| head(e)));
            (Lists::new(nodes.len(), edges.iter().flat_map(both)), None)
        };
        let mut order: Vec<(Handle, u32)> = handles.iter().copied().zip(0..).collect();
        if !in_order {
            order.sort_unstable();
        }
        self.state.nodes = PVec::from_sorted(order.iter().map(|&(h, position)| {
            let entry = NodeEntry {
                out: out.bucket(position),
                inc: inc
                    .as_ref()
                    .map_or_else(Bucket::empty, |l| l.bucket(position)),
            };
            (h as usize, entry)
        }));
        self.state.bound = self.state.bound.max(bound);
        self.state.edge_count = edges.len();
        let heaviest = edges.iter().map(|e| e.weight).max().unwrap_or(0);
        self.state.weight_bound = self.state.weight_bound.max(heaviest);

        // Those that a statement has made of the empty graph. Whoever needs one makes it of the new content.
        self.state.lookups = Lookups::default();
        let mut attributed: Vec<(Handle, Arc<Attrs>)> = node_attrs
            .into_iter()
            .map(|(position, attrs)| (handle(position), attrs))
            .collect();
        // The attributes of edges are stored with the first handle of the canonical key.
        let mut owned: Vec<(Handle, Handle, usize)> = edges
            .iter()
            .enumerate()
            .filter(|(_, e)| e.attrs.is_some())
            .map(|(i, e)| {
                let (u, v) = self.key(handle(e.u), handle(e.v));
                (u, v, i)
            })
            .collect();
        if !in_order {
            attributed.sort_unstable_by_key(|a| a.0);
            owned.sort_unstable();
        }
        let attributed = attributed
            .into_iter()
            .map(|(h, attrs)| (h as usize, Some(attrs)));
        self.state.node_attrs = PVec::from_sorted(attributed);
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::EDGE_ATTR_ENTRIES_WRITTEN, owned.len());
        self.state.edge_attrs = PVec::from_sorted(owned.chunk_by(|a, b| a.0 == b.0).map(|own| {
            let mut attrs = |i: usize| edges[i].attrs.take().expect("filtered");
            let bucket: EdgeAttrBucket = own.iter().map(|&(_, v, i)| (v, attrs(i))).collect();
            (own[0].0 as usize, Some(bucket))
        }));

        for lists in [Some(&out), inc.as_ref()].into_iter().flatten() {
            self.storage.buckets_rebuilt += lists.used() as u64;
            self.storage.bucket_entries_written += lists.entries.len() as u64;
        }
        self.storage.trie_nodes_created += self.state.nodes.node_count()
            + self.state.node_attrs.node_count()
            + self.state.edge_attrs.node_count();
        Ok(())
    }

    /// Records the additions of [`Graph::fill`] for the next commit's change set.
    fn note_content(
        &mut self,
        handles: &[Handle],
        node_attrs: &[(u32, Arc<Attrs>)],
        edges: &[Edge],
    ) {
        let ticker = Ticker::new();
        if !self.has_pending() {
            // A new lineage has no version to compare with.
            self.note_node(handles[0], false, true);
            return;
        }
        for &h in handles {
            ticker.tick();
            self.note_node(h, false, true);
        }
        for (position, attrs) in node_attrs {
            ticker.tick();
            for (key, value) in attrs.iter() {
                let h = handles[*position as usize];
                self.note_node_attr(h, key.clone(), None, Some(value.clone()));
            }
        }
        for e in edges {
            ticker.tick();
            let edge = self.key(handles[e.u as usize], handles[e.v as usize]);
            self.note_edge(edge, None, Some(e.weight));
            for (key, value) in e.attrs.iter().flat_map(|a| a.iter()) {
                self.note_edge_attr(edge, key.clone(), None, Some(value.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_order_is_the_order_of_the_names() {
        let long = "http://example.org/a/long/beginning/".repeat(9);
        let mut state = 1u64;
        let mut next = |n: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) % n
        };
        for n in [0, 1, 7, 9, 300, 3_000] {
            let mut names: Vec<Arc<str>> = (0..n)
                .map(|_| {
                    // Beginnings of one another, of other names and of the padding.
                    let beginning = &long[..next(long.len() as u64 + 1) as usize];
                    let end = ["", "\0", "\0\0\0", "\u{e9}", "a", "aaaaaaaaa"][next(6) as usize];
                    format!("{beginning}{end}{}", next(40)).into()
                })
                .collect();
            names.sort();
            names.dedup();
            // Shuffled, so that the order has something to do.
            for i in (1..names.len()).rev() {
                names.swap(i, next(i as u64 + 1) as usize);
            }
            let mut expected: Vec<u32> = (0..names.len() as u32).collect();
            expected.sort_by_key(|&i| &names[i as usize]);
            assert_eq!(text_order(&names), expected);
        }
    }
}
