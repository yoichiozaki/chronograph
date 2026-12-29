//! Persistent vector (radix trie) with path copying.
//!
//! Indices are dense `usize` positions (node handles). Branches have 32 children; leaves hold
//! `L` slots, a power of two from 2 to 32 chosen per use (32 unless stated): small leaves make a
//! path copy cheaper, large ones make the trie shallower and its leaves fewer. Every update
//! copies only the nodes on the path from the root to the touched leaf (`O(log_32 n)` branches of
//! 32 pointers and one leaf); all other subtrees stay shared with every version that still
//! references them. Updates on a uniquely owned path mutate in place (`Arc::make_mut`), so a
//! workspace applying many edits before a commit pays for copies only once per touched path. A
//! leaf whose last occupied slot is vacated is dropped together with the branches it leaves
//! empty, so the trie only holds regions with occupied slots (plus the root).
//!
//! Whatever goes through many leaves, to read them or to build new ones, polls for a cancellation
//! ([`crate::cancel`]) at every leaf. Updates of single slots never do.

use std::sync::Arc;

use crate::cancel::Ticker;

pub(crate) const BITS: u32 = 5;
pub(crate) const FANOUT: usize = 1 << BITS;
const MASK: usize = FANOUT - 1;

/// Slot payload with an explicit vacant representation.
pub(crate) trait Slot: Clone {
    fn vacant() -> Self;
    fn is_vacant(&self) -> bool;
}

impl<T: Clone> Slot for Option<T> {
    #[inline]
    fn vacant() -> Self {
        None
    }
    #[inline]
    fn is_vacant(&self) -> bool {
        self.is_none()
    }
}

#[derive(Clone)]
struct Leaf<S, const L: usize> {
    slots: [S; L],
}

#[derive(Clone)]
enum Branch<S, const L: usize> {
    Inner([Option<Arc<Branch<S, L>>>; FANOUT]),
    Leaves([Option<Arc<Leaf<S, L>>>; FANOUT]),
}

impl<S: Slot, const L: usize> Leaf<S, L> {
    fn empty() -> Self {
        Leaf {
            slots: std::array::from_fn(|_| S::vacant()),
        }
    }
}

impl<S, const L: usize> Branch<S, L> {
    /// Empty branch for a node at `level` (level 1 holds leaves).
    fn empty(level: u32) -> Self {
        if level == 1 {
            Branch::Leaves(std::array::from_fn(|_| None))
        } else {
            Branch::Inner(std::array::from_fn(|_| None))
        }
    }
}

/// The branches above `nodes`, which come with their positions in their level, in order.
fn parents<S, N, const L: usize>(
    nodes: Vec<(usize, Arc<N>)>,
    branch: impl Fn([Option<Arc<N>>; FANOUT]) -> Branch<S, L>,
) -> Vec<(usize, Arc<Branch<S, L>>)> {
    let mut nodes = nodes.into_iter().peekable();
    let mut out = Vec::with_capacity(nodes.len().div_ceil(FANOUT));
    while let Some(&(i, _)) = nodes.peek() {
        let first = i & !MASK;
        let kids = std::array::from_fn(|k| nodes.next_if(|n| n.0 == first + k).map(|n| n.1));
        out.push((i >> BITS, Arc::new(branch(kids))));
    }
    out
}

/// Index arithmetic of a trie whose leaves hold `L` slots.
struct Geometry<const L: usize>;

impl<const L: usize> Geometry<L> {
    /// Index bits a leaf resolves; using it rejects leaf widths that are not a power of two
    /// from 2 to `FANOUT` at compile time.
    const LEAF_BITS: u32 = {
        assert!(L.is_power_of_two() && L >= 2 && L <= FANOUT);
        L.trailing_zeros()
    };

    /// Shift of the child index in a branch at `level` (level 1 holds leaves): the number of
    /// index bits each child covers.
    #[inline]
    const fn shift(level: u32) -> u32 {
        Self::LEAF_BITS + BITS * (level - 1)
    }

    /// Child of a branch at `level` that covers index `i`.
    #[inline]
    const fn child(i: usize, level: u32) -> usize {
        (i >> Self::shift(level)) & MASK
    }

    /// Slot of index `i` inside its leaf.
    #[inline]
    const fn slot(i: usize) -> usize {
        i & (L - 1)
    }
}

/// Copy-on-write accounting for one or more updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CopyStats {
    /// Shared trie nodes (branches and leaves) that had to be copied.
    pub copied: u64,
    /// Trie nodes newly allocated because the path did not exist yet (new roots included).
    pub created: u64,
}

/// Persistent sparse vector with leaves of `L` slots. Cloning is `O(1)` and shares the whole
/// trie.
#[derive(Clone)]
pub(crate) struct PVec<S, const L: usize = FANOUT> {
    root: Arc<Branch<S, L>>,
    /// Level of the root; `1` means the root's children are leaves. Capacity is
    /// `L · FANOUT^height` slots.
    height: u32,
    len: usize,
}

impl<S: Slot, const L: usize> Default for PVec<S, L> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: Slot, const L: usize> PVec<S, L> {
    pub(crate) fn new() -> Self {
        PVec {
            root: Arc::new(Branch::empty(1)),
            height: 1,
            len: 0,
        }
    }

    /// Number of non-vacant slots.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn capacity_bits(&self) -> u32 {
        Geometry::<L>::shift(self.height + 1)
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> Option<&S> {
        if (i >> self.capacity_bits()) != 0 {
            return None;
        }
        let mut node: &Branch<S, L> = &self.root;
        let mut level = self.height;
        loop {
            let k = Geometry::<L>::child(i, level);
            match node {
                Branch::Inner(kids) => {
                    node = kids[k].as_deref()?;
                    level -= 1;
                }
                Branch::Leaves(kids) => {
                    let slot = &kids[k].as_deref()?.slots[Geometry::<L>::slot(i)];
                    return if slot.is_vacant() { None } else { Some(slot) };
                }
            }
        }
    }

    /// Adds root levels until index `i` fits; returns the number of roots allocated.
    fn grow_to(&mut self, i: usize) -> u64 {
        let mut grown = 0;
        while (i >> self.capacity_bits()) != 0 {
            let old = std::mem::replace(&mut self.root, Arc::new(Branch::empty(self.height + 1)));
            self.height += 1;
            if let Some(Branch::Inner(kids)) = Arc::get_mut(&mut self.root) {
                kids[0] = Some(old);
            }
            grown += 1;
        }
        grown
    }

    /// Path-copies down to slot `i` (creating missing nodes, including new roots), applies `f`
    /// and keeps `len` consistent. Copies are reported in `stats`, new nodes (grown roots
    /// included) as created.
    pub(crate) fn update<R>(
        &mut self,
        i: usize,
        stats: &mut CopyStats,
        f: impl FnOnce(&mut S) -> R,
    ) -> R {
        stats.created += self.grow_to(i);
        let mut level = self.height;
        if Arc::get_mut(&mut self.root).is_none() {
            stats.copied += 1;
        }
        let mut node: &mut Branch<S, L> = Arc::make_mut(&mut self.root);
        let (was_vacant, now_vacant, out) = loop {
            let k = Geometry::<L>::child(i, level);
            match node {
                Branch::Inner(kids) => {
                    let child = kids[k].get_or_insert_with(|| {
                        stats.created += 1;
                        Arc::new(Branch::empty(level - 1))
                    });
                    if Arc::get_mut(child).is_none() {
                        stats.copied += 1;
                    }
                    node = Arc::make_mut(child);
                    level -= 1;
                }
                Branch::Leaves(kids) => {
                    let leaf = kids[k].get_or_insert_with(|| {
                        stats.created += 1;
                        Arc::new(Leaf::empty())
                    });
                    if Arc::get_mut(leaf).is_none() {
                        stats.copied += 1;
                    }
                    let slot = &mut Arc::make_mut(leaf).slots[Geometry::<L>::slot(i)];
                    let was = slot.is_vacant();
                    let out = f(slot);
                    break (was, slot.is_vacant(), out);
                }
            }
        };
        match (was_vacant, now_vacant) {
            (true, false) => self.len += 1,
            (false, true) => {
                self.len -= 1;
                self.prune(i);
            }
            _ => {}
        }
        out
    }

    /// After slot `i` became vacant: removes its leaf if every slot of it is vacant, and every
    /// branch below the root left without children, so vacant regions keep no trie nodes and
    /// iteration does not visit them. The path to `i` was just made unique by `update`, so
    /// nothing is copied.
    fn prune(&mut self, i: usize) {
        fn go<S: Slot, const L: usize>(node: &mut Branch<S, L>, i: usize, level: u32) -> bool {
            let k = Geometry::<L>::child(i, level);
            match node {
                Branch::Inner(kids) => {
                    let Some(child) = kids[k].as_mut() else {
                        return false;
                    };
                    if go(Arc::make_mut(child), i, level - 1) {
                        kids[k] = None;
                    }
                    kids.iter().all(Option::is_none)
                }
                Branch::Leaves(kids) => {
                    if kids[k]
                        .as_ref()
                        .is_some_and(|leaf| leaf.slots.iter().all(Slot::is_vacant))
                    {
                        kids[k] = None;
                    }
                    kids.iter().all(Option::is_none)
                }
            }
        }
        go(Arc::make_mut(&mut self.root), i, self.height);
    }

    /// Stores `value` at `i`, returning the previous slot value (vacant if none).
    pub(crate) fn set(&mut self, i: usize, value: S, stats: &mut CopyStats) -> S {
        if value.is_vacant() && self.get(i).is_none() {
            return S::vacant();
        }
        self.update(i, stats, |slot| std::mem::replace(slot, value))
    }

    /// Builds a trie from dense slots in `O(n)`.
    pub(crate) fn from_dense(slots: &[S]) -> Self {
        let ticker = Ticker::new();
        let len = slots.iter().filter(|s| !s.is_vacant()).count();
        let leaves: Vec<Option<Arc<Leaf<S, L>>>> = slots
            .chunks(L)
            .map(|chunk| {
                ticker.tick();
                if chunk.iter().all(Slot::is_vacant) {
                    None
                } else {
                    Some(Arc::new(Leaf {
                        slots: std::array::from_fn(|j| {
                            chunk.get(j).cloned().unwrap_or_else(S::vacant)
                        }),
                    }))
                }
            })
            .collect();
        let mut level: Vec<Option<Arc<Branch<S, L>>>> = leaves
            .chunks(FANOUT)
            .map(|chunk| {
                if chunk.iter().all(Option::is_none) {
                    None
                } else {
                    Some(Arc::new(Branch::Leaves(std::array::from_fn(|j| {
                        chunk.get(j).cloned().flatten()
                    }))))
                }
            })
            .collect();
        let mut height = 1;
        while level.len() > 1 {
            level = level
                .chunks(FANOUT)
                .map(|chunk| {
                    if chunk.iter().all(Option::is_none) {
                        None
                    } else {
                        Some(Arc::new(Branch::Inner(std::array::from_fn(|j| {
                            chunk.get(j).cloned().flatten()
                        }))))
                    }
                })
                .collect();
            height += 1;
        }
        let root = level
            .pop()
            .flatten()
            .unwrap_or_else(|| Arc::new(Branch::empty(height)));
        PVec { root, height, len }
    }

    /// Builds a trie from its occupied slots, `(index, value)` with strictly increasing indices, in
    /// `O(slots)` however far apart they are. The trie is as high as its last slot needs, as if the
    /// slots had been set one by one.
    pub(crate) fn from_sorted(slots: impl IntoIterator<Item = (usize, S)>) -> Self {
        Self::from_sorted_within(0, slots)
    }

    /// [`PVec::from_sorted`], but as high as [`PVec::from_dense`] makes it for `n` slots.
    pub(crate) fn from_sorted_within(
        n: usize,
        slots: impl IntoIterator<Item = (usize, S)>,
    ) -> Self {
        let ticker = Ticker::new();
        let mut rest = slots.into_iter().peekable();
        let mut len = 0;
        let mut leaves: Vec<(usize, Arc<Leaf<S, L>>)> = Vec::new();
        while let Some(&(i, _)) = rest.peek() {
            ticker.tick();
            debug_assert!(leaves.last().is_none_or(|l| l.0 < i / L), "sorted slots");
            let first = i - Geometry::<L>::slot(i);
            let slots = std::array::from_fn(|j| match rest.next_if(|s| s.0 == first + j) {
                Some((_, value)) => {
                    len += 1;
                    value
                }
                None => S::vacant(),
            });
            leaves.push((i / L, Arc::new(Leaf { slots })));
        }
        let mut level = parents(leaves, Branch::Leaves);
        let mut height = 1;
        let last = n.saturating_sub(1);
        while level.last().is_some_and(|last| last.0 > 0)
            || last >> (Geometry::<L>::shift(height) + BITS) != 0
        {
            level = parents(level, Branch::Inner);
            height += 1;
        }
        let root = match level.pop() {
            Some((_, root)) => root,
            None => Arc::new(Branch::empty(height)),
        };
        PVec { root, height, len }
    }

    /// Iterates non-vacant slots in index order.
    pub(crate) fn iter(&self) -> Iter<'_, S, L> {
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::PVEC_ITERATORS, 1);
        Iter {
            stack: vec![(&*self.root, 0, 0, self.height)],
            leaf: None,
            ticker: Ticker::new(),
        }
    }

    /// Calls `f` for every non-vacant slot in index order without allocating: unlike
    /// [`PVec::iter`] it keeps no heap stack, recursing once per trie level instead.
    pub(crate) fn for_each(&self, mut f: impl FnMut(usize, &S)) {
        self.for_each_leaf(&mut |base, leaf| {
            for (j, s) in leaf.slots.iter().enumerate() {
                if !s.is_vacant() {
                    f(base + j, s);
                }
            }
        });
    }

    /// Dense copy of slots `0..n`. Every non-vacant slot must lie below `n`. `O(n)` plus one walk
    /// over the trie's leaves.
    pub(crate) fn to_dense(&self, n: usize) -> Vec<S> {
        let mut out = vec![S::vacant(); n];
        self.for_each_leaf(&mut |base, leaf| {
            for (j, s) in leaf.slots.iter().enumerate() {
                if let Some(slot) = out.get_mut(base + j) {
                    *slot = s.clone();
                } else {
                    debug_assert!(s.is_vacant(), "non-vacant slot beyond the dense length");
                }
            }
        });
        out
    }

    /// After path copying from `base`, re-share blocks whose contents were restored.
    /// Only unshared paths present in both tries need comparison.
    pub(crate) fn reshare_restored(&mut self, base: &Self)
    where
        S: PartialEq,
    {
        fn restore<S: PartialEq, const L: usize>(
            new: &mut Arc<Branch<S, L>>,
            old: Old<'_, S, L>,
            ticker: &Ticker,
        ) {
            if let Old::Node(prev) = old
                && Arc::ptr_eq(new, prev)
            {
                return;
            }
            let mut same = true;
            match Arc::get_mut(new).expect("path copies are unique until published") {
                Branch::Inner(kids) => {
                    for (k, child) in kids.iter_mut().enumerate() {
                        let prev = old.kid(k);
                        if let Some(node) = child
                            && !matches!(prev, Old::Absent)
                        {
                            restore(node, prev, ticker);
                        }
                        same &= match prev {
                            Old::Node(node) => same_node(child, Some(node)),
                            Old::Absent => child.is_none(),
                            Old::Above(..) => false,
                        };
                    }
                }
                Branch::Leaves(kids) => {
                    for (k, child) in kids.iter_mut().enumerate() {
                        let prev = old.leaf(k);
                        if same_node(child, prev) {
                            continue;
                        }
                        ticker.tick();
                        if let (Some(leaf), Some(base)) = (child, prev)
                            && leaf.slots == base.slots
                        {
                            *leaf = base.clone();
                        } else {
                            same = false;
                        }
                    }
                }
            }
            if same && let Old::Node(prev) = old {
                *new = prev.clone();
            }
        }

        let old = match self.height - base.height {
            0 => Old::Node(&base.root),
            above => Old::Above(&base.root, above),
        };
        restore(&mut self.root, old, &Ticker::new());
    }

    /// Builds a trie holding exactly `dense` (vacant beyond its end) that reuses every leaf and
    /// branch of `base` whose contents are unchanged, so the result shares untouched regions with
    /// `base` exactly as path copying would, and returns it with the number of slots whose
    /// contents differ from `base`. `base` must not hold non-vacant slots at or beyond
    /// `dense.len()`. `O(dense.len())`. Every newly allocated node (new roots of a taller trie
    /// included) is counted in `stats`: as a copy where `base` had a node at that position, as
    /// created otherwise.
    pub(crate) fn from_dense_sharing(dense: &[S], base: &Self, stats: &mut CopyStats) -> (Self, u64)
    where
        S: PartialEq,
    {
        let mut height = base.height;
        if let Some(last) = dense.iter().rposition(|s| !s.is_vacant()) {
            while (last >> Geometry::<L>::shift(height + 1)) != 0 {
                height += 1;
            }
        }
        let old = match height - base.height {
            0 => Old::Node(&base.root),
            above => Old::Above(&base.root, above),
        };
        let mut tally = Tally::default();
        let root = build_sharing(dense, old, height, 0, stats, &mut tally).unwrap_or_else(|| {
            stats.created += 1;
            Arc::new(Branch::empty(height))
        });
        let len = base.len.checked_add_signed(tally.occupied);
        let trie = PVec {
            root,
            height,
            len: len.expect("occupied slots stay within usize"),
        };
        (trie, tally.differing)
    }

    /// Calls `f(index, old, new)` for every index whose slots may differ between `self` (old)
    /// and `other` (new), in no particular order. Subtrees shared by pointer are skipped, so
    /// the cost is proportional to the number of unshared trie nodes. Indices where both sides
    /// are vacant are skipped; indices with equal values in unshared leaves are reported and
    /// must be filtered by `f`.
    pub(crate) fn diff_with<F>(&self, other: &Self, mut f: F)
    where
        F: FnMut(usize, Option<&S>, Option<&S>),
    {
        #[cfg(test)]
        let mut f = |i: usize, x: Option<&S>, y: Option<&S>| {
            crate::graph::work::add(&crate::graph::work::DIFF_WORK, 1);
            f(i, x, y)
        };
        let ticker = Ticker::new();
        let mut a = Some(&*self.root);
        let mut b = Some(&*other.root);
        let (mut ah, mut bh) = (self.height, other.height);
        while ah > bh {
            if let Some(Branch::Inner(kids)) = a {
                for (k, kid) in kids.iter().enumerate().skip(1) {
                    if let Some(kid) = kid {
                        let base = k << Geometry::<L>::shift(ah);
                        report_all(kid, ah - 1, base, &ticker, &mut |i, s| f(i, Some(s), None));
                    }
                }
                a = kids[0].as_deref();
            }
            ah -= 1;
        }
        while bh > ah {
            if let Some(Branch::Inner(kids)) = b {
                for (k, kid) in kids.iter().enumerate().skip(1) {
                    if let Some(kid) = kid {
                        let base = k << Geometry::<L>::shift(bh);
                        report_all(kid, bh - 1, base, &ticker, &mut |i, s| f(i, None, Some(s)));
                    }
                }
                b = kids[0].as_deref();
            }
            bh -= 1;
        }
        walk_diff(a, b, ah, 0, &ticker, &mut f);
    }

    /// Diagnostic: number of leaves in `self`, and how many are pointer-shared with the leaf
    /// at the same position in `other`.
    pub(crate) fn leaf_sharing(&self, other: &Self) -> (u64, u64) {
        let mut total = 0;
        let mut shared = 0;
        self.for_each_leaf(&mut |base, leaf| {
            total += 1;
            if other.leaf_at(base).is_some_and(|o| std::ptr::eq(o, leaf)) {
                shared += 1;
            }
        });
        (total, shared)
    }

    fn leaf_at(&self, i: usize) -> Option<&Leaf<S, L>> {
        if (i >> self.capacity_bits()) != 0 {
            return None;
        }
        let mut node: &Branch<S, L> = &self.root;
        let mut level = self.height;
        loop {
            let k = Geometry::<L>::child(i, level);
            match node {
                Branch::Inner(kids) => {
                    node = kids[k].as_deref()?;
                    level -= 1;
                }
                Branch::Leaves(kids) => return kids[k].as_deref(),
            }
        }
    }

    fn for_each_leaf(&self, f: &mut dyn FnMut(usize, &Leaf<S, L>)) {
        fn go<S, const L: usize>(
            node: &Branch<S, L>,
            level: u32,
            base: usize,
            ticker: &Ticker,
            f: &mut dyn FnMut(usize, &Leaf<S, L>),
        ) {
            let span = Geometry::<L>::shift(level);
            match node {
                Branch::Inner(kids) => {
                    for (k, kid) in kids.iter().enumerate() {
                        if let Some(kid) = kid {
                            go(kid, level - 1, base + (k << span), ticker, f);
                        }
                    }
                }
                Branch::Leaves(kids) => {
                    for (k, kid) in kids.iter().enumerate() {
                        if let Some(leaf) = kid {
                            ticker.tick();
                            f(base + (k << span), leaf);
                        }
                    }
                }
            }
        }
        go(&self.root, self.height, 0, &Ticker::new(), f);
    }

    /// Diagnostic identity of the leaf holding index `i` (address of the shared allocation).
    #[cfg(test)]
    pub(crate) fn leaf_identity(&self, i: usize) -> Option<usize> {
        self.leaf_at(i).map(|l| l as *const Leaf<S, L> as usize)
    }

    /// Whether both vectors are the same trie (root pointer identity).
    #[cfg(test)]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.root, &other.root)
    }

    /// Diagnostic: number of trie nodes (branches + leaves).
    pub(crate) fn node_count(&self) -> u64 {
        fn go<S, const L: usize>(node: &Branch<S, L>) -> u64 {
            match node {
                Branch::Inner(kids) => 1 + kids.iter().flatten().map(|k| go(k)).sum::<u64>(),
                Branch::Leaves(kids) => 1 + kids.iter().flatten().count() as u64,
            }
        }
        go(&self.root)
    }

    /// Diagnostic: the trie nodes of `self` that are not the same allocation as the node at the
    /// same position in `other`, as `(branches, leaves)`: what `self` holds beyond `other`.
    /// Shared subtrees are skipped whole, so the cost is proportional to the unshared nodes.
    pub(crate) fn unshared_nodes(&self, other: &Self) -> (u64, u64) {
        fn walk<S, const L: usize>(
            a: &Branch<S, L>,
            b: Option<&Branch<S, L>>,
            counts: &mut (u64, u64),
        ) {
            if b.is_some_and(|b| std::ptr::eq(a, b)) {
                return;
            }
            counts.0 += 1;
            match a {
                Branch::Inner(kids) => {
                    for (k, kid) in kids.iter().enumerate() {
                        if let Some(kid) = kid {
                            let theirs = match b {
                                Some(Branch::Inner(o)) => o[k].as_deref(),
                                _ => None,
                            };
                            walk(kid, theirs, counts);
                        }
                    }
                }
                Branch::Leaves(kids) => {
                    for (k, kid) in kids.iter().enumerate() {
                        if let Some(leaf) = kid {
                            let theirs = match b {
                                Some(Branch::Leaves(o)) => o[k].as_deref(),
                                _ => None,
                            };
                            if !theirs.is_some_and(|o| std::ptr::eq(&**leaf, o)) {
                                counts.1 += 1;
                            }
                        }
                    }
                }
            }
        }
        // A taller `other` holds `self`'s positions below its first children; levels of a
        // taller `self` above `other`'s root are its own, and so is everything beyond their
        // first child.
        let mut theirs: Option<&Branch<S, L>> = Some(&other.root);
        let mut their_height = other.height;
        while their_height > self.height {
            theirs = match theirs {
                Some(Branch::Inner(kids)) => kids[0].as_deref(),
                _ => None,
            };
            their_height -= 1;
        }
        let mut counts = (0, 0);
        let (mut mine, mut height): (&Branch<S, L>, u32) = (&self.root, self.height);
        while height > their_height {
            counts.0 += 1;
            let Branch::Inner(kids) = mine else {
                unreachable!("levels above 1 are inner branches")
            };
            for kid in kids.iter().skip(1).flatten() {
                walk(kid, None, &mut counts);
            }
            match kids[0].as_deref() {
                Some(first) => (mine, height) = (first, height - 1),
                None => return counts,
            }
        }
        walk(mine, theirs, &mut counts);
        counts
    }

    /// Heap bytes of one branch allocation (see [`arc_bytes`]).
    pub(crate) fn branch_bytes() -> u64 {
        arc_bytes::<Branch<S, L>>()
    }

    /// Heap bytes of one leaf allocation (see [`arc_bytes`]).
    pub(crate) fn leaf_bytes() -> u64 {
        arc_bytes::<Leaf<S, L>>()
    }
}

/// Bytes an `Arc<T>` requests from the allocator: the two reference counts and the value,
/// padded to the alignment (allocator overhead excluded).
pub(crate) fn arc_bytes<T>() -> u64 {
    arc_layout_bytes(std::alloc::Layout::new::<T>())
}

/// Bytes an `Arc<[T]>` of `len` elements requests from the allocator.
pub(crate) fn arc_slice_bytes<T>(len: usize) -> u64 {
    arc_layout_bytes(std::alloc::Layout::array::<T>(len).expect("an allocated slice's layout"))
}

fn arc_layout_bytes(value: std::alloc::Layout) -> u64 {
    let counts = std::alloc::Layout::new::<[usize; 2]>();
    let (layout, _) = counts.extend(value).expect("an allocated value's layout");
    layout.pad_to_align().size() as u64
}

/// The base's node at one position of a trie being rebuilt by [`PVec::from_dense_sharing`].
enum Old<'a, S, const L: usize> {
    Absent,
    Node(&'a Arc<Branch<S, L>>),
    /// A level of a taller trie, `n` levels above the base's root: its first child leads down to
    /// that root and every other child is absent.
    Above(&'a Arc<Branch<S, L>>, u32),
}

impl<S, const L: usize> Clone for Old<'_, S, L> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, const L: usize> Copy for Old<'_, S, L> {}

impl<'a, S, const L: usize> Old<'a, S, L> {
    fn kid(self, k: usize) -> Old<'a, S, L> {
        match self {
            Old::Absent => Old::Absent,
            Old::Node(node) => match &**node {
                Branch::Inner(kids) => kids[k].as_ref().map_or(Old::Absent, Old::Node),
                Branch::Leaves(_) => unreachable!("trie levels out of sync"),
            },
            Old::Above(root, n) if k == 0 => {
                if n == 1 {
                    Old::Node(root)
                } else {
                    Old::Above(root, n - 1)
                }
            }
            Old::Above(..) => Old::Absent,
        }
    }

    fn leaf(self, k: usize) -> Option<&'a Arc<Leaf<S, L>>> {
        match self {
            Old::Node(node) => match &**node {
                Branch::Leaves(kids) => kids[k].as_ref(),
                Branch::Inner(_) => unreachable!("trie levels out of sync"),
            },
            Old::Absent => None,
            Old::Above(..) => unreachable!("a level above the base is never a leaf level"),
        }
    }
}

fn same_node<T>(new: &Option<Arc<T>>, old: Option<&Arc<T>>) -> bool {
    match (new, old) {
        (None, None) => true,
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

/// Slot-level differences found by [`build_sharing`]: slots whose contents changed, and the
/// change in the number of occupied slots.
#[derive(Default)]
struct Tally {
    differing: u64,
    occupied: isize,
    ticker: Ticker,
}

/// Recursive worker of [`PVec::from_dense_sharing`]: the subtree at `level` covering indices
/// from `start`, reusing the base's node at the same position (`old`) when nothing below
/// changed.
fn build_sharing<S: Slot + PartialEq, const L: usize>(
    dense: &[S],
    old: Old<'_, S, L>,
    level: u32,
    start: usize,
    stats: &mut CopyStats,
    tally: &mut Tally,
) -> Option<Arc<Branch<S, L>>> {
    if start >= dense.len() {
        // Nothing below is populated; a base subtree here can only hold vacant slots.
        return None;
    }
    let span = 1usize << Geometry::<L>::shift(level);
    let mut same = matches!(old, Old::Node(_));
    let built = if level == 1 {
        Branch::Leaves(std::array::from_fn(|k| {
            let prev = old.leaf(k);
            let child = share_leaf(dense, prev, start + k * L, stats, tally);
            same &= same_node(&child, prev);
            child
        }))
    } else {
        Branch::Inner(std::array::from_fn(|k| {
            let prev = old.kid(k);
            let child = build_sharing(dense, prev, level - 1, start + k * span, stats, tally);
            same &= match prev {
                Old::Node(node) => same_node(&child, Some(node)),
                Old::Absent => child.is_none(),
                Old::Above(..) => false,
            };
            child
        }))
    };
    if same && let Old::Node(node) = old {
        return Some(node.clone());
    }
    let empty = match &built {
        Branch::Inner(kids) => kids.iter().all(Option::is_none),
        Branch::Leaves(kids) => kids.iter().all(Option::is_none),
    };
    if empty {
        return None;
    }
    if matches!(old, Old::Node(_)) {
        stats.copied += 1;
    } else {
        stats.created += 1;
    }
    Some(Arc::new(built))
}

fn share_leaf<S: Slot + PartialEq, const L: usize>(
    dense: &[S],
    base: Option<&Arc<Leaf<S, L>>>,
    start: usize,
    stats: &mut CopyStats,
    tally: &mut Tally,
) -> Option<Arc<Leaf<S, L>>> {
    tally.ticker.tick();
    let chunk = dense
        .get(start..)
        .map_or(&[][..], |rest| &rest[..rest.len().min(L)]);
    let vacant = S::vacant();
    let mut differing = 0;
    let mut occupied = false;
    for j in 0..L {
        let new = chunk.get(j).unwrap_or(&vacant);
        let old = base.map_or(&vacant, |b| &b.slots[j]);
        occupied |= !new.is_vacant();
        if new != old {
            differing += 1;
            tally.occupied += isize::from(!new.is_vacant()) - isize::from(!old.is_vacant());
        }
    }
    tally.differing += differing;
    if differing == 0 {
        return base.cloned();
    }
    if !occupied {
        return None;
    }
    if base.is_some() {
        stats.copied += 1;
    } else {
        stats.created += 1;
    }
    Some(Arc::new(Leaf {
        slots: std::array::from_fn(|j| chunk.get(j).cloned().unwrap_or_else(S::vacant)),
    }))
}

fn report_all<S: Slot, const L: usize>(
    node: &Branch<S, L>,
    level: u32,
    base: usize,
    ticker: &Ticker,
    f: &mut dyn FnMut(usize, &S),
) {
    let span = Geometry::<L>::shift(level);
    match node {
        Branch::Inner(kids) => {
            for (k, kid) in kids.iter().enumerate() {
                if let Some(kid) = kid {
                    report_all(kid, level - 1, base + (k << span), ticker, f);
                }
            }
        }
        Branch::Leaves(kids) => {
            for (k, kid) in kids.iter().enumerate() {
                if let Some(leaf) = kid {
                    ticker.tick();
                    for (j, s) in leaf.slots.iter().enumerate() {
                        if !s.is_vacant() {
                            f(base + (k << span) + j, s);
                        }
                    }
                }
            }
        }
    }
}

fn walk_diff<S: Slot, F, const L: usize>(
    a: Option<&Branch<S, L>>,
    b: Option<&Branch<S, L>>,
    level: u32,
    base: usize,
    ticker: &Ticker,
    f: &mut F,
) where
    F: FnMut(usize, Option<&S>, Option<&S>),
{
    let span = Geometry::<L>::shift(level);
    match (a, b) {
        (None, None) => {}
        (Some(x), Some(y)) if std::ptr::eq(x, y) => {}
        (Some(x), None) => {
            report_all(x, level, base, ticker, &mut |i, s| f(i, Some(s), None));
        }
        (None, Some(y)) => {
            report_all(y, level, base, ticker, &mut |i, s| f(i, None, Some(s)));
        }
        (Some(Branch::Inner(ka)), Some(Branch::Inner(kb))) => {
            for k in 0..FANOUT {
                walk_diff(
                    ka[k].as_deref(),
                    kb[k].as_deref(),
                    level - 1,
                    base + (k << span),
                    ticker,
                    f,
                );
            }
        }
        (Some(Branch::Leaves(ka)), Some(Branch::Leaves(kb))) => {
            for k in 0..FANOUT {
                let (la, lb) = (ka[k].as_deref(), kb[k].as_deref());
                if let (Some(x), Some(y)) = (la, lb)
                    && std::ptr::eq(x, y)
                {
                    continue;
                }
                ticker.tick();
                let leaf_base = base + (k << span);
                for j in 0..L {
                    let sa = la.map(|l| &l.slots[j]).filter(|s| !s.is_vacant());
                    let sb = lb.map(|l| &l.slots[j]).filter(|s| !s.is_vacant());
                    if sa.is_some() || sb.is_some() {
                        f(leaf_base + j, sa, sb);
                    }
                }
            }
        }
        // Equal levels always hold the same branch kind.
        _ => unreachable!("trie levels out of sync"),
    }
}

/// Iterator over non-vacant slots in index order.
pub(crate) struct Iter<'a, S, const L: usize = FANOUT> {
    stack: Vec<(&'a Branch<S, L>, usize, usize, u32)>,
    leaf: Option<(&'a Leaf<S, L>, usize, usize)>,
    ticker: Ticker,
}

impl<'a, S: Slot, const L: usize> Iterator for Iter<'a, S, L> {
    type Item = (usize, &'a S);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some((leaf, pos, base)) = &mut self.leaf {
                while *pos < L {
                    let p = *pos;
                    *pos += 1;
                    let s = &leaf.slots[p];
                    if !s.is_vacant() {
                        return Some((*base + p, s));
                    }
                }
                self.leaf = None;
            }
            let top = self.stack.last_mut()?;
            if top.1 >= FANOUT {
                self.stack.pop();
                continue;
            }
            let (node, k, base, level) = (top.0, top.1, top.2, top.3);
            top.1 += 1;
            let child_base = base + (k << Geometry::<L>::shift(level));
            match node {
                Branch::Inner(kids) => {
                    if let Some(kid) = kids[k].as_deref() {
                        self.stack.push((kid, 0, child_base, level - 1));
                    }
                }
                Branch::Leaves(kids) => {
                    if let Some(leaf) = kids[k].as_deref() {
                        self.ticker.tick();
                        self.leaf = Some((leaf, 0, child_base));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default leaf width (32 slots).
    type Pv<T> = PVec<Option<T>>;

    #[test]
    fn set_get_grow_and_iterate() {
        let mut v: PVec<Option<u64>> = PVec::new();
        let mut st = CopyStats::default();
        for i in [0usize, 5, 31, 32, 1023, 1024, 40_000, 3] {
            assert!(v.set(i, Some(i as u64 * 10), &mut st).is_none());
        }
        assert_eq!(v.len(), 8);
        assert_eq!(v.get(40_000), Some(&Some(400_000)));
        assert_eq!(v.get(40_001), None);
        assert_eq!(v.get(usize::MAX >> 1), None);
        let idx: Vec<usize> = v.iter().map(|(i, _)| i).collect();
        assert_eq!(idx, vec![0, 3, 5, 31, 32, 1023, 1024, 40_000]);
        assert_eq!(v.set(5, None, &mut st), Some(50));
        assert_eq!(v.len(), 7);
        assert_eq!(v.set(6, None, &mut st), None);
        assert_eq!(v.len(), 7);
    }

    #[test]
    fn clone_shares_and_update_copies_only_path() {
        let dense: Vec<Option<u32>> = (0..100_000u32).map(Some).collect();
        let base = Pv::from_dense(&dense);
        assert_eq!(base.len(), 100_000);
        let mut child = base.clone();
        let mut st = CopyStats::default();
        child.set(50_000, Some(7), &mut st);
        // Root, two inner levels and one leaf are copied; nothing else.
        assert_eq!(st.copied as u32, base.height + 1);
        assert_eq!(st.created, 0);
        let (total, shared) = child.leaf_sharing(&base);
        assert_eq!(total, shared + 1);
        assert_ne!(child.leaf_identity(50_000), base.leaf_identity(50_000));
        assert_eq!(child.leaf_identity(0), base.leaf_identity(0));
        assert_eq!(base.get(50_000), Some(&Some(50_000)));
        assert_eq!(child.get(50_000), Some(&Some(7)));
        // Second update on the now-unique path copies nothing.
        let mut st2 = CopyStats::default();
        child.set(50_001, Some(8), &mut st2);
        assert_eq!(st2, CopyStats::default());
    }

    #[test]
    fn diff_reports_only_unshared_regions() {
        let dense: Vec<Option<u32>> = (0..5000u32)
            .map(|i| if i % 3 == 0 { None } else { Some(i) })
            .collect();
        let a = Pv::from_dense(&dense);
        let mut b = a.clone();
        let mut st = CopyStats::default();
        b.set(10, Some(99), &mut st);
        b.set(4000, None, &mut st);
        b.set(70_000, Some(1), &mut st); // grows height
        let mut seen = Vec::new();
        a.diff_with(&b, |i, x, y| {
            if x != y {
                seen.push((i, x.copied().flatten(), y.copied().flatten()));
            }
        });
        seen.sort_unstable();
        assert_eq!(
            seen,
            vec![
                (10, Some(10), Some(99)),
                (4000, Some(4000), None),
                (70_000, None, Some(1))
            ]
        );
        let mut reverse = Vec::new();
        b.diff_with(&a, |i, x, y| {
            if x != y {
                reverse.push(i);
            }
        });
        reverse.sort_unstable();
        assert_eq!(reverse, vec![10, 4000, 70_000]);
    }

    #[test]
    fn from_dense_matches_incremental_construction() {
        for n in [0usize, 1, 31, 32, 33, 1024, 1025, 33_000] {
            let dense: Vec<Option<usize>> = (0..n)
                .map(|i| if i % 7 == 3 { None } else { Some(i) })
                .collect();
            let a = Pv::from_dense(&dense);
            let mut b = Pv::new();
            let mut st = CopyStats::default();
            for (i, x) in dense.iter().enumerate() {
                if x.is_some() {
                    b.set(i, *x, &mut st);
                }
            }
            assert_eq!(a.len(), b.len());
            assert!(a.iter().eq(b.iter()));
        }
    }

    #[test]
    fn from_sorted_matches_setting_every_slot() {
        fn check<const L: usize>() {
            let mut state = 0x9E37_79B9_7F4A_7C15u64;
            for (n, gap) in [
                (0, 1),
                (1, 1),
                (1, 70_000),
                (40, 1),
                (3_000, 1),
                (900, 7),
                (60, 5_000),
            ] {
                let mut next = 0;
                let items: Vec<(usize, Option<usize>)> = (0..n)
                    .map(|i| {
                        state = state
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1);
                        next += 1 + (state >> 33) as usize % gap;
                        (next - 1, Some(i))
                    })
                    .collect();
                let built: PVec<Option<usize>, L> = PVec::from_sorted(items.iter().copied());
                let mut one_by_one: PVec<Option<usize>, L> = PVec::new();
                for &(i, x) in &items {
                    one_by_one.set(i, x, &mut CopyStats::default());
                }
                assert!(built.iter().eq(one_by_one.iter()), "L = {L}, {n} slots");
                assert!(built.iter().map(|(i, x)| (i, *x)).eq(items));
                assert_eq!((built.len(), built.height), (n, one_by_one.height));
                // Equal leaves at equal places: later versions share what they would have shared.
                assert_eq!(
                    built.leaf_sharing(&built).0,
                    one_by_one.leaf_sharing(&one_by_one).0
                );
                assert_eq!(built.to_dense(next), one_by_one.to_dense(next));
            }
        }
        check::<2>();
        check::<8>();
        check::<32>();
    }

    #[test]
    fn to_dense_round_trips() {
        let dense: Vec<Option<u32>> = (0..70_000u32).map(|i| (i % 5 != 0).then_some(i)).collect();
        let v = Pv::from_dense(&dense);
        assert_eq!(v.to_dense(dense.len()), dense);
        let mut longer = v.to_dense(dense.len() + 100);
        assert!(longer[dense.len()..].iter().all(Option::is_none));
        longer.truncate(dense.len());
        assert_eq!(longer, dense);
        assert!(
            PVec::<Option<u32>>::new()
                .to_dense(3)
                .iter()
                .all(Option::is_none)
        );
    }

    #[test]
    fn sorted_slots_within_a_size_make_the_trie_of_the_dense_array() {
        for n in [
            0, 1, 31, 32, 33, 1_000, 1_024, 1_025, 32_768, 32_769, 100_010,
        ] {
            for step in [1, 7, 900, 200_000] {
                // Vacant at the end, and everywhere for the largest step.
                let slot = |i: usize| (i % step == step / 2 && i < n / 2).then_some(i as u32);
                let dense: Vec<_> = (0..n).map(slot).collect();
                let slots = (0..n).filter_map(|i| Some((i, Some(slot(i)?))));
                let (mut a, mut b) = (Pv::from_dense(&dense), Pv::from_sorted_within(n, slots));
                assert_eq!((a.height, a.len()), (b.height, b.len()), "{n} by {step}");
                assert_eq!(b.to_dense(n), dense, "{n} by {step}");
                let (mut one, mut two) = (CopyStats::default(), CopyStats::default());
                a.set(n / 3, Some(9), &mut one);
                b.set(n / 3, Some(9), &mut two);
                assert_eq!(
                    (one.copied, a.len()),
                    (two.copied, b.len()),
                    "{n} by {step}"
                );
            }
        }
    }

    #[test]
    fn from_dense_sharing_reuses_every_unchanged_block() {
        let dense: Vec<Option<u32>> = (0..40_000u32).map(Some).collect();
        let base = Pv::from_dense(&dense);
        // Unchanged contents: the very same trie, nothing allocated.
        let mut st = CopyStats::default();
        let (same, differing) = Pv::from_dense_sharing(&dense, &base, &mut st);
        assert!(same.ptr_eq(&base));
        assert_eq!((st.copied, differing), (0, 0));
        // Two changes in different leaves: exactly those leaves and their paths are new.
        let mut edited = dense.clone();
        edited[7] = Some(1);
        edited[39_000] = None;
        let mut st = CopyStats::default();
        let (v, differing) = Pv::from_dense_sharing(&edited, &base, &mut st);
        assert_eq!(differing, 2);
        assert_eq!(v.to_dense(edited.len()), edited);
        assert_eq!(v.len(), 39_999);
        let (leaves, shared) = v.leaf_sharing(&base);
        assert_eq!(leaves - shared, 2);
        // 2 leaves + their level-1 branches (2) + level-2 branches (2) + the root.
        assert_eq!(st.copied, 7);
        // Same result as path copying.
        let mut path_copied = base.clone();
        let mut pc = CopyStats::default();
        path_copied.set(7, Some(1), &mut pc);
        path_copied.set(39_000, None, &mut pc);
        assert!(v.iter().eq(path_copied.iter()));
        let mut changes = Vec::new();
        base.diff_with(&v, |i, x, y| {
            if x != y {
                changes.push(i);
            }
        });
        changes.sort_unstable();
        assert_eq!(changes, vec![7, 39_000]);
    }

    #[test]
    fn vacated_leaves_and_empty_branches_are_dropped() {
        let full: Vec<Option<u32>> = (0..2048u32).map(Some).collect();
        let base = Pv::from_dense(&full);
        assert_eq!(base.leaf_sharing(&base).0, 64);
        // Vacating one whole leaf drops it; the same contents built densely look alike.
        let mut v = base.clone();
        let mut st = CopyStats::default();
        for i in 32..64 {
            v.set(i, None, &mut st);
        }
        let mut dense = full.clone();
        dense[32..64].fill(None);
        let expected = Pv::from_dense(&dense);
        assert_eq!(v.len(), 2016);
        assert!(v.iter().eq(expected.iter()));
        assert_eq!(v.leaf_sharing(&v).0, expected.leaf_sharing(&expected).0);
        assert_eq!(v.node_count(), expected.node_count());
        // Vacating every slot leaves the bare root; the original keeps all of its leaves.
        let mut empty = base.clone();
        for i in 0..2048 {
            empty.set(i, None, &mut st);
        }
        assert_eq!((empty.len(), empty.node_count()), (0, 1));
        assert_eq!(empty.iter().count(), 0);
        assert_eq!((base.len(), base.leaf_sharing(&base).0), (2048, 64));
        // The pruned trie grows back as usual.
        empty.set(1500, Some(7), &mut st);
        assert_eq!(empty.iter().collect::<Vec<_>>(), [(1500, &Some(7))]);
    }

    #[test]
    fn from_dense_sharing_grows_and_clears() {
        let base = Pv::from_dense(&(0..100u32).map(Some).collect::<Vec<_>>());
        // Longer than the base's capacity: the trie grows, old leaves stay shared.
        let mut dense = base.to_dense(100);
        dense.resize(5_000, None);
        dense[4_999] = Some(9);
        let mut st = CopyStats::default();
        let (grown, differing) = Pv::from_dense_sharing(&dense, &base, &mut st);
        assert_eq!((grown.len(), differing), (101, 1));
        assert_eq!(grown.to_dense(5_000), dense);
        assert_eq!(grown.leaf_identity(0), base.leaf_identity(0));
        // All vacant: an empty trie.
        let (empty, differing) =
            Pv::from_dense_sharing(&vec![None; 100], &base, &mut CopyStats::default());
        assert_eq!((empty.len(), differing), (0, 100));
        assert_eq!(empty.iter().count(), 0);
        let none: Vec<Option<u32>> = Vec::new();
        assert_eq!(
            Pv::from_dense_sharing(&none, &Pv::new(), &mut st).0.len(),
            0
        );
    }

    /// Addresses of every branch and leaf allocation of a trie (an oracle for sharing that does
    /// not walk positions).
    fn allocations<S, const L: usize>(v: &PVec<S, L>) -> (Vec<usize>, Vec<usize>) {
        fn go<S, const L: usize>(node: &Branch<S, L>, out: &mut (Vec<usize>, Vec<usize>)) {
            out.0.push(node as *const Branch<S, L> as usize);
            match node {
                Branch::Inner(kids) => kids.iter().flatten().for_each(|k| go(k, out)),
                Branch::Leaves(kids) => out.1.extend(
                    kids.iter()
                        .flatten()
                        .map(|l| &**l as *const Leaf<S, L> as usize),
                ),
            }
        }
        let mut out = (Vec::new(), Vec::new());
        go(&v.root, &mut out);
        out
    }

    /// Random edits of a clone of a dense build, compared after every round with a dense model:
    /// contents, iteration, dense conversion, diffs, rebuilds that share unchanged blocks, and
    /// the unshared allocations against the original.
    fn matches_a_dense_model<const L: usize>() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) % n as u64) as usize
        };
        for (round, n) in [1usize, 7, 40, 300, 2_500, 9_000].into_iter().enumerate() {
            let mut model: Vec<Option<u32>> =
                (0..n).map(|i| (next(3) != 0).then_some(i as u32)).collect();
            let base: PVec<Option<u32>, L> = PVec::from_dense(&model);
            let original = model.clone();
            let mut v = base.clone();
            let mut st = CopyStats::default();
            // Indices up to twice the dense length grow the trie; a third of the writes vacate.
            for step in 0..300 {
                let i = next(2 * n + 2);
                let value = (next(3) != 0).then_some((round * 1000 + step) as u32);
                if i >= model.len() {
                    model.resize(i + 1, None);
                }
                assert_eq!(
                    v.set(i, value, &mut st),
                    std::mem::replace(&mut model[i], value)
                );
            }
            let present: Vec<(usize, u32)> = model
                .iter()
                .enumerate()
                .filter_map(|(i, x)| x.map(|x| (i, x)))
                .collect();
            assert_eq!(v.len(), present.len(), "L = {L}, n = {n}");
            for (i, x) in model.iter().enumerate() {
                assert_eq!(v.get(i).copied().flatten(), *x, "L = {L}, index {i}");
            }
            assert_eq!(v.get(model.len() + 7), None);
            let listed: Vec<(usize, u32)> = v.iter().map(|(i, x)| (i, x.unwrap())).collect();
            assert_eq!(listed, present);
            let mut visited = Vec::new();
            v.for_each(|i, x| visited.push((i, x.unwrap())));
            assert_eq!(visited, present);
            assert_eq!(v.to_dense(model.len()), model);
            // The diff against the original lists exactly the changed indices.
            let mut changed = Vec::new();
            base.diff_with(&v, |i, x, y| {
                if x != y {
                    changed.push((i, x.copied().flatten(), y.copied().flatten()));
                }
            });
            changed.sort_unstable();
            let expected: Vec<(usize, Option<u32>, Option<u32>)> = (0..model.len())
                .map(|i| (i, original.get(i).copied().flatten(), model[i]))
                .filter(|(_, x, y)| x != y)
                .collect();
            assert_eq!(changed, expected, "L = {L}, n = {n}");
            // Dense rebuilds: the same contents and leaves; sharing rebuilds reuse every block
            // the edits left unchanged, like path copying.
            let fresh: PVec<Option<u32>, L> = PVec::from_dense(&model);
            assert!(fresh.iter().eq(v.iter()));
            assert_eq!(fresh.leaf_sharing(&fresh).0, v.leaf_sharing(&v).0);
            let (shared, differing) =
                PVec::from_dense_sharing(&model, &base, &mut CopyStats::default());
            assert_eq!(differing, expected.len() as u64, "L = {L}, n = {n}");
            assert!(shared.iter().eq(v.iter()));
            let unchanged_blocks = (0..model.len().div_ceil(L))
                .filter(|b| {
                    let range = b * L..((b + 1) * L).min(model.len());
                    model[range.clone()].iter().any(Option::is_some)
                        && range
                            .clone()
                            .all(|i| original.get(i).copied().flatten() == model[i])
                })
                .count() as u64;
            assert_eq!(
                shared.leaf_sharing(&base).1,
                unchanged_blocks,
                "L = {L}, n = {n}"
            );
            // Unshared allocations, by position and by identity.
            let (branches, leaves) = v.unshared_nodes(&base);
            let (total, kept) = v.leaf_sharing(&base);
            assert_eq!(leaves, total - kept);
            let (mine, theirs) = (allocations(&v), allocations(&base));
            let fresh_of = |a: &[usize], b: &[usize]| a.iter().filter(|p| !b.contains(p)).count();
            assert_eq!(
                branches as usize,
                fresh_of(&mine.0, &theirs.0),
                "L = {L}, n = {n}"
            );
            assert_eq!(
                leaves as usize,
                fresh_of(&mine.1, &theirs.1),
                "L = {L}, n = {n}"
            );
            assert_eq!(v.unshared_nodes(&v), (0, 0));
            assert_eq!(
                base.unshared_nodes(&v).1 as usize,
                fresh_of(&theirs.1, &mine.1)
            );
        }
    }

    #[test]
    fn every_leaf_width_matches_a_dense_model() {
        matches_a_dense_model::<2>();
        matches_a_dense_model::<4>();
        matches_a_dense_model::<8>();
        matches_a_dense_model::<16>();
        matches_a_dense_model::<32>();
    }

    #[test]
    fn small_leaves_copy_small_paths() {
        // 2^15 slots: leaves of 8 slots under branches of 32 (three levels of branches).
        let dense: Vec<Option<u64>> = (0..32_768u64).map(Some).collect();
        let base: PVec<Option<u64>, 8> = PVec::from_dense(&dense);
        assert_eq!(base.height, 3);
        assert_eq!(base.leaf_sharing(&base).0, 4096);
        let mut child = base.clone();
        let mut st = CopyStats::default();
        child.set(20_000, Some(1), &mut st);
        assert_eq!((st.copied, st.created), (4, 0));
        assert_eq!(child.unshared_nodes(&base), (3, 1));
        assert_eq!(PVec::<Option<u64>, 8>::leaf_bytes(), 16 + 8 * 16);
        assert_eq!(Pv::<u64>::leaf_bytes(), 16 + 32 * 16);
        assert_eq!(
            Pv::<u64>::branch_bytes(),
            PVec::<Option<u64>, 8>::branch_bytes()
        );
        // Beyond 8 · 32^3 slots the trie needs a fourth level of branches.
        child.set(262_144, Some(2), &mut st);
        assert_eq!(child.height, 4);
        assert_eq!(child.get(262_144), Some(&Some(2)));
        assert_eq!(child.get(20_000), Some(&Some(1)));
    }

    #[test]
    fn from_dense_sharing_grows_only_for_occupied_slots_and_counts_new_roots() {
        // 100 slots: height 1, capacity 1,024.
        let base = Pv::from_dense(&(0..100u32).map(Some).collect::<Vec<_>>());
        // A longer array whose extra slots stay vacant: the same trie, nothing allocated.
        let mut dense = base.to_dense(100);
        dense.resize(5_000, None);
        let mut st = CopyStats::default();
        let (same, differing) = Pv::from_dense_sharing(&dense, &base, &mut st);
        assert!(same.ptr_eq(&base));
        assert_eq!((st, differing), (CopyStats::default(), 0));
        // One occupied slot beyond the capacity: a new root, branch and leaf are created and the
        // old root is shared below the new one, exactly as path copying allocates them.
        dense[4_999] = Some(9);
        let mut st = CopyStats::default();
        let (grown, differing) = Pv::from_dense_sharing(&dense, &base, &mut st);
        assert_eq!(
            (st, differing),
            (
                CopyStats {
                    copied: 0,
                    created: 3
                },
                1
            )
        );
        let mut path_copied = base.clone();
        let mut pc = CopyStats::default();
        path_copied.set(4_999, Some(9), &mut pc);
        assert_eq!(pc, st);
        assert!(grown.iter().eq(path_copied.iter()));
        assert_eq!(grown.node_count(), path_copied.node_count());
        assert_eq!(grown.leaf_identity(0), base.leaf_identity(0));
    }
}
