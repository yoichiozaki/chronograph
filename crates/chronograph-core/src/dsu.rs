//! What the connectivity and strong-component indexes share: disjoint-set forests in persistent
//! tries ([`crate::pvec`]) whose roots know the member with the smallest ID, which names the
//! component, and the comparison of two such forests.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use crate::cancel::Ticker;
use crate::diff::ValueChange;
use crate::error::{Error, Result};
use crate::graph::{Neighbors, Snapshot};
use crate::pvec::{PVec, Slot};
use crate::slots::{PerNode, Slots};
use crate::symbols::Handle;

/// One node of a disjoint-set forest.
pub(crate) trait SetSlot: Slot + PartialEq {
    /// The parent; at a root, the member of its set with the smallest ID.
    fn link(&self) -> Handle;
    fn set_link(&mut self, h: Handle);
    /// The number of members at a root, `0` elsewhere.
    fn size(&self) -> u32;
}

/// The root of `x`'s set, following (and counting) parent links.
pub(crate) fn find<E: SetSlot>(forest: &PVec<E>, mut x: Handle, steps: &mut u64) -> Handle {
    loop {
        let e = forest.get(x as usize).expect("node present in index");
        if e.size() > 0 {
            return x;
        }
        x = e.link();
        *steps += 1;
    }
}

/// The member with the smallest ID of the set rooted at `root`.
pub(crate) fn smallest<E: SetSlot>(forest: &PVec<E>, root: Handle) -> Handle {
    forest
        .get(root as usize)
        .expect("set root present in index")
        .link()
}

/// Completes a freshly labelled forest of `snapshot`, whose trees have depth one and whose roots
/// link to themselves: every root gets its member with the smallest ID.
pub(crate) fn name_sets<E: SetSlot>(forest: &mut PerNode<impl Slots, Vec<E>>, snapshot: &Snapshot) {
    let names = snapshot.names();
    let ranks = snapshot.tie_ranks(false);
    for slot in 0..forest.values.len() {
        let e = &forest.values[slot];
        if e.is_vacant() || e.size() > 0 {
            continue;
        }
        let h = forest.slots.handle(slot);
        let root = e.link();
        let known = forest[root].link();
        let smaller = match &ranks {
            Some(ranks) => ranks[h as usize] < ranks[known as usize],
            None => names.get(h) < names.get(known),
        };
        if smaller {
            forest[root].set_link(h);
        }
    }
}

/// The members of the set rooted at `root`, which is connected in `snapshot` (orientation
/// ignored), read from the adjacency until all are found.
fn members<E: SetSlot>(snapshot: &Snapshot, forest: &PVec<E>, root: Handle) -> Vec<Handle> {
    let state = snapshot.state();
    let size = forest.get(root as usize).map_or(0, SetSlot::size) as usize;
    let mut seen = HashSet::from([root]);
    let mut found = vec![root];
    let mut next = 0;
    let ticker = Ticker::new();
    while found.len() < size {
        ticker.tick();
        let x = found[next];
        next += 1;
        let inc = if snapshot.is_directed() {
            state.inc(x)
        } else {
            Neighbors::EMPTY
        };
        for a in state.out(x).iter().chain(inc) {
            #[cfg(test)]
            crate::graph::work::add(&crate::graph::work::DIFF_WORK, 1);
            if seen.insert(a.node) && find(forest, a.node, &mut 0) == root {
                found.push(a.node);
            }
        }
    }
    found
}

/// The nodes of both versions whose set is named differently in two forests of one lineage,
/// `(node, old, new)` sorted by ID.
///
/// If the sets of a node have different names, some entry on its path to the root differs. The
/// first one belongs to a node that both forests hold in the same two sets, since the links that
/// lead to it are the same in both. So the entries that differ give every pair of an old and a
/// new set with a renamed node in common, and the smaller set of each such pair is read for them:
/// each set at most once, never more than all nodes and edges of the two versions.
pub(crate) fn renamed<E: SetSlot>(
    (a, old): (&Snapshot, &PVec<E>),
    (b, new): (&Snapshot, &PVec<E>),
) -> Result<Vec<ValueChange<Arc<str>>>> {
    if !a.same_lineage(b) {
        return Err(Error::UnrelatedLineage);
    }
    let size = |forest: &PVec<E>, root: Handle| forest.get(root as usize).map_or(0, SetSlot::size);
    // The set to read for the sets rooted at `x` and `y`: whether it is the new one, and its root.
    let to_read = |x: Handle, y: Handle| {
        let read = if size(new, y) < size(old, x) {
            (true, y)
        } else {
            (false, x)
        };
        (smallest(old, x) != smallest(new, y)).then_some(read)
    };
    let mut sets = BTreeSet::new();
    old.diff_with(new, |i, x, y| {
        if x.is_some() && y.is_some() && x != y {
            let h = i as Handle;
            sets.extend(to_read(find(old, h, &mut 0), find(new, h, &mut 0)));
        }
    });
    let names = a.names();
    let mut out = Vec::new();
    let ticker = Ticker::new();
    for (is_new, root) in sets {
        let (snapshot, forest, other) = if is_new { (b, new, old) } else { (a, old, new) };
        for h in members(snapshot, forest, root) {
            ticker.tick();
            if other.get(h as usize).is_none() {
                continue;
            }
            let theirs = find(other, h, &mut 0);
            let (x, y) = if is_new {
                (theirs, root)
            } else {
                (root, theirs)
            };
            // A node whose other set is the smaller one is found when that one is read.
            if to_read(x, y) == Some((is_new, root)) {
                let name = |forest: &PVec<E>, root| names.arc(smallest(forest, root));
                out.push((names.arc(h), name(old, x), name(new, y)));
            }
        }
    }
    crate::cancel::sort(&mut out);
    Ok(out)
}
