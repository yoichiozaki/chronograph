//! Adjacency buckets: one direction of one node's adjacency, sorted by neighbor ID.
//!
//! A bucket of at most [`FLAT_MAX`] entries is one immutable array; a longer bucket is a list of
//! immutable blocks of [`BLOCK_MIN`] to [`BLOCK`] entries, the chunked layout of C-trees and
//! PaC-trees (decision 63). Editing a flat bucket copies its array. Editing a chunked bucket
//! copies the blocks the edit touches (merging a block that becomes too small into a neighbor and
//! splitting one that becomes too large) and the block list: `O(BLOCK + degree / BLOCK)` entries
//! instead of `O(degree)`, while every other block stays shared with each version that holds
//! it. Whether a bucket is flat depends on its length only. Readers see a [`Neighbors`] view,
//! which iterates and indexes either layout in neighbor order.

use std::cmp::Ordering;
use std::iter::FusedIterator;
use std::sync::{Arc, OnceLock};

use crate::pmap::part_start;
use crate::symbols::{Handle, NamesView};

/// Adjacency entry: neighbor handle plus weight, packed into 12 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Adj {
    pub(crate) node: Handle,
    w: [u32; 2],
}

impl Adj {
    #[inline]
    pub(crate) fn new(node: Handle, weight: u64) -> Self {
        Adj {
            node,
            w: [weight as u32, (weight >> 32) as u32],
        }
    }

    #[inline]
    pub(crate) fn weight(&self) -> u64 {
        ((self.w[1] as u64) << 32) | self.w[0] as u64
    }
}

/// Most entries of a flat bucket: longer buckets are chunked.
const FLAT_MAX: usize = 64;
/// Most entries of a block of a chunked bucket.
pub(crate) const BLOCK: usize = 64;
/// Fewest entries of a block: a block that would hold fewer is merged with a neighbor.
const BLOCK_MIN: usize = BLOCK / 4;

/// One block of a chunked bucket, with the position of its first entry in the bucket.
#[derive(Clone)]
pub(crate) struct Block {
    start: usize,
    entries: Arc<[Adj]>,
}

impl Block {
    /// Whether both blocks are the same allocation.
    #[cfg(test)]
    pub(crate) fn same_block(&self, other: &Block) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries)
    }
}

/// One direction of one node's adjacency (see the module documentation).
#[derive(Clone)]
pub(crate) enum Bucket {
    /// At most [`FLAT_MAX`] entries in one array.
    Flat(Arc<[Adj]>),
    /// More than [`FLAT_MAX`] entries in blocks of [`BLOCK_MIN`] to [`BLOCK`] entries.
    Chunked(Arc<Vec<Block>>),
}

// The chunked layout fits beside the array pointer's niche, so node entries keep their size.
const _: () = assert!(std::mem::size_of::<Bucket>() == std::mem::size_of::<Arc<[Adj]>>());

/// A place in a bucket to go on from, for readers that cannot keep a borrow (see [`Bucket::next`]).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Place {
    block: usize,
    entry: usize,
}

/// One change to a bucket entry (see [`Bucket::apply`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum BucketOp {
    /// Add an entry with this weight.
    Insert(u64),
    /// Remove the entry.
    Remove,
    /// Give the entry this weight.
    Reweigh(u64),
}

fn empty_flat() -> Arc<[Adj]> {
    static EMPTY: OnceLock<Arc<[Adj]>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::from(Vec::new())).clone()
}

fn empty_list() -> Arc<Vec<Block>> {
    static EMPTY: OnceLock<Arc<Vec<Block>>> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(Vec::new())).clone()
}

impl Bucket {
    /// The empty bucket, one allocation shared by every node without entries.
    pub(crate) fn empty() -> Bucket {
        Bucket::Flat(empty_flat())
    }

    /// A marker no bucket of a node equals (a chunked bucket without blocks); vacant slots of
    /// the node trie hold it.
    pub(crate) fn vacant() -> Bucket {
        Bucket::Chunked(empty_list())
    }

    /// Whether this is the marker of [`Bucket::vacant`].
    #[inline]
    pub(crate) fn is_vacant(&self) -> bool {
        matches!(self, Bucket::Chunked(b) if b.is_empty())
    }

    /// Whether this is the shared empty bucket.
    pub(crate) fn is_shared_empty(&self) -> bool {
        matches!(self, Bucket::Flat(a) if Arc::ptr_eq(a, &empty_flat()))
    }

    /// A bucket holding `entries` (distinct and sorted by neighbor ID): flat up to
    /// [`FLAT_MAX`] entries, otherwise cut into blocks of equal size (within one entry).
    pub(crate) fn from_sorted(entries: Vec<Adj>) -> Bucket {
        if entries.is_empty() {
            Bucket::empty()
        } else if entries.len() <= FLAT_MAX {
            Bucket::Flat(entries.into())
        } else {
            let mut blocks = Vec::with_capacity(entries.len().div_ceil(BLOCK));
            cut(&entries, &mut blocks);
            renumber(&mut blocks);
            Bucket::Chunked(Arc::new(blocks))
        }
    }

    /// [`Bucket::from_sorted`] for entries an iterator yields; a flat bucket is collected
    /// straight into its array.
    pub(crate) fn from_sorted_iter(entries: impl ExactSizeIterator<Item = Adj>) -> Bucket {
        match entries.len() {
            0 => Bucket::empty(),
            1..=FLAT_MAX => Bucket::Flat(entries.collect()),
            _ => Bucket::from_sorted(entries.collect()),
        }
    }

    /// Number of entries.
    pub(crate) fn len(&self) -> usize {
        match self {
            Bucket::Flat(a) => a.len(),
            Bucket::Chunked(b) => b.last().map_or(0, |x| x.start + x.entries.len()),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The entries in neighbor order.
    #[inline]
    pub(crate) fn view(&self) -> Neighbors<'_> {
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::BUCKET_VIEWS, 1);
        match self {
            Bucket::Flat(a) => Neighbors {
                first: a,
                rest: &[],
                len: a.len(),
            },
            Bucket::Chunked(b) => Neighbors {
                first: b.first().map_or(&[], |x| &x.entries),
                rest: b.get(1..).unwrap_or_default(),
                len: self.len(),
            },
        }
    }

    /// The entry at `place`, which then is behind it; `None` at the end.
    pub(crate) fn next(&self, place: &mut Place) -> Option<Adj> {
        loop {
            let entries = match self {
                Bucket::Flat(a) if place.block == 0 => a,
                Bucket::Flat(_) => return None,
                Bucket::Chunked(blocks) => &blocks.get(place.block)?.entries,
            };
            if let Some(a) = entries.get(place.entry) {
                place.entry += 1;
                return Some(*a);
            }
            place.block += 1;
            place.entry = 0;
        }
    }

    /// Whether both are the same allocation (the same array, or the same block list).
    pub(crate) fn same_allocation(&self, other: &Bucket) -> bool {
        match (self, other) {
            (Bucket::Flat(a), Bucket::Flat(b)) => Arc::ptr_eq(a, b),
            (Bucket::Chunked(a), Bucket::Chunked(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// The blocks of a chunked bucket (empty for a flat one).
    pub(crate) fn blocks(&self) -> &[Block] {
        match self {
            Bucket::Flat(_) => &[],
            Bucket::Chunked(b) => b,
        }
    }

    /// What this bucket holds that `other` (the same node's bucket in another version, if
    /// any) does not share: `None` if nothing, otherwise the entries in arrays of its own and
    /// the bytes of those arrays plus, for a chunked bucket, of its block list (diagnostic).
    pub(crate) fn unshared(&self, other: Option<&Bucket>) -> Option<(u64, u64)> {
        use crate::pvec::{arc_bytes, arc_slice_bytes};
        if self.is_shared_empty() || other.is_some_and(|o| self.same_allocation(o)) {
            return None;
        }
        match self {
            Bucket::Flat(a) => Some((a.len() as u64, arc_slice_bytes::<Adj>(a.len()))),
            Bucket::Chunked(list) => {
                let theirs: std::collections::HashSet<*const Adj> = other
                    .map(Bucket::blocks)
                    .unwrap_or_default()
                    .iter()
                    .map(|b| b.entries.as_ptr())
                    .collect();
                let mut entries = 0;
                let mut bytes = arc_bytes::<Vec<Block>>()
                    + (list.capacity() * std::mem::size_of::<Block>()) as u64;
                for b in list
                    .iter()
                    .filter(|b| !theirs.contains(&b.entries.as_ptr()))
                {
                    entries += b.entries.len() as u64;
                    bytes += arc_slice_bytes::<Adj>(b.entries.len());
                }
                Some((entries, bytes))
            }
        }
    }

    /// Applies `ops`: `(neighbor, change)` pairs sorted by neighbor in bucket order (`before`
    /// is that strict order), at most one per neighbor; removals and reweights name present
    /// entries, insertions absent ones. Only what the changes touch is copied: a flat bucket's
    /// array, or a chunked bucket's block list and the blocks the changes fall into (plus a
    /// neighbor when a block would become too small). Returns `None` when the bucket changed in
    /// place (reweights of a flat array no other version shares), otherwise the number of
    /// entries written into new arrays.
    pub(crate) fn apply(
        &mut self,
        ops: &[(Handle, BucketOp)],
        before: impl Fn(Handle, Handle) -> bool,
    ) -> Option<usize> {
        debug_assert!(!ops.is_empty());
        debug_assert!(ops.windows(2).all(|w| before(w[0].0, w[1].0)));
        let reweights_only = ops.iter().all(|op| matches!(op.1, BucketOp::Reweigh(_)));
        if let Bucket::Flat(entries) = self
            && reweights_only
            && let Some(slice) = Arc::get_mut(entries)
        {
            for &(n, op) in ops {
                let BucketOp::Reweigh(w) = op else {
                    unreachable!("reweights only")
                };
                let pos = leading_before(slice, n, &before);
                assert!(
                    slice.get(pos).is_some_and(|a| a.node == n),
                    "validated reweight of {n} names an absent entry"
                );
                slice[pos] = Adj::new(n, w);
            }
            return None;
        }
        let inserted = ops
            .iter()
            .filter(|op| matches!(op.1, BucketOp::Insert(_)))
            .count();
        let removed = ops
            .iter()
            .filter(|op| matches!(op.1, BucketOp::Remove))
            .count();
        let len = self.len() + inserted - removed;
        let (next, written) = match &*self {
            Bucket::Chunked(blocks) if len > FLAT_MAX => {
                let (blocks, written) = rebuild(blocks, ops, &before);
                (Bucket::Chunked(Arc::new(blocks)), written)
            }
            _ => {
                let mut out = Vec::with_capacity(len);
                match &*self {
                    Bucket::Flat(entries) => merge_into(&mut out, entries, ops, &before),
                    Bucket::Chunked(_) => {
                        let all: Vec<Adj> = self.view().iter().copied().collect();
                        merge_into(&mut out, &all, ops, &before);
                    }
                }
                (Bucket::from_sorted(out), len)
            }
        };
        debug_assert_eq!(next.len(), len);
        *self = next;
        Some(written)
    }

    /// Checks the layout invariants (tests).
    #[cfg(test)]
    pub(crate) fn check(&self) -> Result<(), String> {
        match self {
            Bucket::Flat(a) if a.len() > FLAT_MAX => Err(format!("flat bucket of {}", a.len())),
            Bucket::Flat(_) => Ok(()),
            Bucket::Chunked(blocks) => {
                if self.len() <= FLAT_MAX {
                    return Err(format!("chunked bucket of {}", self.len()));
                }
                let mut start = 0;
                for (i, b) in blocks.iter().enumerate() {
                    if b.start != start {
                        return Err(format!("block {i} starts at {} not {start}", b.start));
                    }
                    if !(BLOCK_MIN..=BLOCK).contains(&b.entries.len()) {
                        return Err(format!("block {i} holds {}", b.entries.len()));
                    }
                    start += b.entries.len();
                }
                Ok(())
            }
        }
    }
}

/// Appends `entries` with `ops` applied (see [`Bucket::apply`]) to `out`: bulk copies of the
/// runs between changes, each change found by an exponential search from the previous one, so
/// `k` changes cost `O(k log(len / k))` comparisons rather than one per entry.
fn merge_into(
    out: &mut Vec<Adj>,
    entries: &[Adj],
    ops: &[(Handle, BucketOp)],
    before: &impl Fn(Handle, Handle) -> bool,
) {
    let mut rest = entries;
    for &(n, op) in ops {
        let p = leading_before(rest, n, before);
        out.extend_from_slice(&rest[..p]);
        rest = &rest[p..];
        let present = rest.first().is_some_and(|a| a.node == n);
        assert!(
            present != matches!(op, BucketOp::Insert(_)),
            "validated bucket change {op:?} of {n} does not match the bucket"
        );
        match op {
            BucketOp::Insert(w) | BucketOp::Reweigh(w) => out.push(Adj::new(n, w)),
            BucketOp::Remove => {}
        }
        if present {
            rest = &rest[1..];
        }
    }
    out.extend_from_slice(rest);
}

/// The number of leading entries of `rest` that come before `n`: probes positions 0, 1, 3, 7, …
/// until one does not, then searches the last gap, in `O(log answer)` comparisons.
fn leading_before(rest: &[Adj], n: Handle, before: &impl Fn(Handle, Handle) -> bool) -> usize {
    let (mut known, mut probe) = (0, 0);
    while probe < rest.len() && before(rest[probe].node, n) {
        known = probe + 1;
        probe = 2 * probe + 1;
    }
    let end = probe.min(rest.len());
    known + rest[known..end].partition_point(|a| before(a.node, n))
}

/// The block list of a chunked bucket of more than [`FLAT_MAX`] entries after `ops`, and the
/// entries written. Untouched blocks are reused. The entries of consecutive touched blocks are
/// gathered and cut again into blocks of [`BLOCK_MIN`] to [`BLOCK`] entries; fewer than
/// [`BLOCK_MIN`] gathered entries take the next block along (or, at the end, the previous one).
fn rebuild(
    blocks: &[Block],
    ops: &[(Handle, BucketOp)],
    before: &impl Fn(Handle, Handle) -> bool,
) -> (Vec<Block>, usize) {
    let mut out: Vec<Block> = Vec::with_capacity(blocks.len() + ops.len().div_ceil(BLOCK) + 1);
    let mut pending: Vec<Adj> = Vec::new();
    let mut written = 0;
    let mut rest = ops;
    for (i, block) in blocks.iter().enumerate() {
        // The changes before the next block's first entry fall into this block.
        let take = match blocks.get(i + 1) {
            Some(next) => {
                let first = next.entries[0].node;
                rest.partition_point(|op| before(op.0, first))
            }
            None => rest.len(),
        };
        let (mine, later) = rest.split_at(take);
        rest = later;
        if !mine.is_empty() {
            merge_into(&mut pending, &block.entries, mine, before);
        } else if pending.is_empty() {
            out.push(block.clone());
        } else if pending.len() >= BLOCK_MIN {
            written += flush(&mut pending, &mut out);
            out.push(block.clone());
        } else {
            pending.extend_from_slice(&block.entries);
        }
    }
    if !pending.is_empty() {
        if pending.len() < BLOCK_MIN
            && let Some(previous) = out.pop()
        {
            let mut joined = Vec::with_capacity(previous.entries.len() + pending.len());
            joined.extend_from_slice(&previous.entries);
            joined.append(&mut pending);
            pending = joined;
        }
        written += flush(&mut pending, &mut out);
    }
    renumber(&mut out);
    out.shrink_to_fit();
    (out, written)
}

/// Cuts `pending` into blocks of at most [`BLOCK`] entries, as equal as possible, appends them
/// to `out` and empties `pending`. Returns the entries written.
fn flush(pending: &mut Vec<Adj>, out: &mut Vec<Block>) -> usize {
    cut(pending, out);
    let n = pending.len();
    pending.clear();
    n
}

fn cut(entries: &[Adj], out: &mut Vec<Block>) {
    let n = entries.len();
    let k = n.div_ceil(BLOCK);
    let mut from = 0;
    for j in 1..=k {
        let to = part_start(n, k, j);
        out.push(Block {
            start: 0,
            entries: Arc::from(&entries[from..to]),
        });
        from = to;
    }
}

fn renumber(blocks: &mut [Block]) {
    let mut start = 0;
    for b in blocks {
        b.start = start;
        start += b.entries.len();
    }
}

/// The entries of one bucket in neighbor order, flat or chunked (see the module
/// documentation). Copying it is cheap; iterating, indexing and searching cost the same as on
/// an array for flat buckets, and one more step per block (or a binary search over the blocks)
/// for chunked ones.
#[derive(Clone, Copy)]
pub(crate) struct Neighbors<'a> {
    /// The entries of a flat bucket, or the first block of a chunked one.
    first: &'a [Adj],
    /// The other blocks of a chunked bucket.
    rest: &'a [Block],
    len: usize,
}

impl<'a> Neighbors<'a> {
    /// No entries (the incoming side of an undirected graph, or a missing node).
    pub(crate) const EMPTY: Neighbors<'static> = Neighbors {
        first: &[],
        rest: &[],
        len: 0,
    };

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub(crate) fn iter(&self) -> NeighborIter<'a> {
        NeighborIter {
            current: self.first.iter(),
            rest: self.rest.iter(),
        }
    }

    /// The entry at position `i` in neighbor order.
    #[inline]
    pub(crate) fn get(&self, i: usize) -> Option<&'a Adj> {
        if let Some(a) = self.first.get(i) {
            return Some(a);
        }
        if i >= self.len {
            return None;
        }
        let k = self.rest.partition_point(|b| {
            #[cfg(test)]
            crate::graph::work::add(&crate::graph::work::BLOCKS_COMPARED, 1);
            b.start <= i
        });
        let block = &self.rest[k - 1];
        block.entries.get(i - block.start)
    }
}

impl std::ops::Index<usize> for Neighbors<'_> {
    type Output = Adj;

    #[inline]
    fn index(&self, i: usize) -> &Adj {
        match self.get(i) {
            Some(a) => a,
            None => panic!("position {i} beyond {} entries", self.len),
        }
    }
}

impl<'a> IntoIterator for Neighbors<'a> {
    type Item = &'a Adj;
    type IntoIter = NeighborIter<'a>;

    #[inline]
    fn into_iter(self) -> NeighborIter<'a> {
        self.iter()
    }
}

impl<'a> IntoIterator for &Neighbors<'a> {
    type Item = &'a Adj;
    type IntoIter = NeighborIter<'a>;

    #[inline]
    fn into_iter(self) -> NeighborIter<'a> {
        self.iter()
    }
}

/// Iterator over a [`Neighbors`] view.
#[derive(Clone)]
pub(crate) struct NeighborIter<'a> {
    current: std::slice::Iter<'a, Adj>,
    rest: std::slice::Iter<'a, Block>,
}

impl<'a> NeighborIter<'a> {
    /// The first entry of the next block, once the current one is exhausted and another block
    /// follows (rare: blocks hold at least 16 entries).
    #[cold]
    fn next_block(&mut self) -> Option<&'a Adj> {
        loop {
            self.current = self.rest.next()?.entries.iter();
            if let Some(a) = self.current.next() {
                return Some(a);
            }
        }
    }
}

impl<'a> Iterator for NeighborIter<'a> {
    type Item = &'a Adj;

    #[inline]
    fn next(&mut self) -> Option<&'a Adj> {
        match self.current.next() {
            Some(a) => Some(a),
            // The end of a flat bucket, without a call.
            None if self.rest.as_slice().is_empty() => None,
            None => self.next_block(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.current.len() + self.rest.clone().map(|b| b.entries.len()).sum::<usize>();
        (n, Some(n))
    }

    fn fold<B, F>(self, init: B, mut f: F) -> B
    where
        F: FnMut(B, &'a Adj) -> B,
    {
        let mut acc = self.current.fold(init, &mut f);
        for block in self.rest {
            acc = block.entries.iter().fold(acc, &mut f);
        }
        acc
    }
}

impl ExactSizeIterator for NeighborIter<'_> {}

impl FusedIterator for NeighborIter<'_> {}

/// Binary search for `target` in a bucket sorted by external ID: `Ok(position)` if present,
/// otherwise `Err` with the position it would take.
#[inline]
pub(crate) fn bucket_find(
    b: Neighbors<'_>,
    target: Handle,
    names: &NamesView,
) -> std::result::Result<usize, usize> {
    let key = names.get(target);
    let order = |a: &Adj| {
        if a.node == target {
            Ordering::Equal
        } else {
            names.get(a.node).cmp(key)
        }
    };
    // The block holding the position: the last one whose first entry is not after `target`.
    let k = b
        .rest
        .partition_point(|block| order(&block.entries[0]) != Ordering::Greater);
    if k == 0 {
        return b.first.binary_search_by(order);
    }
    let block = &b.rest[k - 1];
    match block.entries.binary_search_by(order) {
        Ok(i) => Ok(block.start + i),
        Err(i) => Err(block.start + i),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbols::SymbolTable;
    use std::collections::BTreeMap;

    /// Pseudo-random numbers (an LCG; the tests need no statistical quality).
    struct Lcg(u64);

    impl Lcg {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % n as u64) as usize
        }
    }

    /// Names whose byte order differs from the handle order, so a comparison by handle would be
    /// caught: handle `h` is named by a key that reverses the low bits.
    fn names(n: usize) -> NamesView {
        let table = SymbolTable::default();
        let ids: Vec<String> = (0..n)
            .map(|h| format!("{:08}", (h as u32).reverse_bits() >> 8))
            .collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        table.intern_many(&refs, None).unwrap();
        table.view()
    }

    /// The model: entries keyed by name.
    fn expected(model: &BTreeMap<String, (Handle, u64)>) -> Vec<Adj> {
        model.values().map(|&(h, w)| Adj::new(h, w)).collect()
    }

    /// Compares a bucket with the model's entries over `universe` handles, absent ones included.
    fn assert_matches(
        bucket: &Bucket,
        want: &[Adj],
        (names, universe): (&NamesView, usize),
        context: &str,
    ) {
        bucket.check().unwrap_or_else(|e| panic!("{context}: {e}"));
        let view = bucket.view();
        assert_eq!(view.len(), want.len(), "{context}");
        let listed: Vec<Adj> = view.iter().copied().collect();
        assert_eq!(listed, want, "{context}");
        assert_eq!(view.iter().len(), want.len(), "{context}");
        let folded = view.iter().fold(Vec::new(), |mut v, a| {
            v.push(*a);
            v
        });
        assert_eq!(folded, want, "{context}");
        for (i, a) in want.iter().enumerate() {
            assert_eq!(view.get(i), Some(a), "{context}: position {i}");
            assert_eq!(view[i], *a);
            assert_eq!(bucket_find(view, a.node, names), Ok(i), "{context}");
        }
        assert_eq!(view.get(want.len()), None);
        for h in 0..universe as Handle {
            if let Err(p) = want.binary_search_by(|a| names.get(a.node).cmp(names.get(h))) {
                assert_eq!(bucket_find(view, h, names), Err(p), "{context}: absent {h}");
            }
        }
    }

    /// Random batches of insertions, removals and reweights, applied to a bucket and to a
    /// model, starting from every length around the flat limit and the block sizes. Batches are
    /// sorted by name like the callers sort them; positions at either end of a block are drawn
    /// often, since that is where blocks split and merge, and every fourth batch drains one
    /// block (often the last) to around the smallest block size, so blocks merge with the next
    /// one or, at the end, with the previous one.
    #[test]
    fn every_operation_matches_a_sorted_model() {
        let universe = 600usize;
        let names = names(universe);
        let before = |x: Handle, y: Handle| names.get(x) < names.get(y);
        let mut rng = Lcg(0x5EED);
        for start in [
            0usize, 1, 15, 16, 17, 63, 64, 65, 66, 127, 128, 129, 300, 520,
        ] {
            let mut model: BTreeMap<String, (Handle, u64)> = BTreeMap::new();
            while model.len() < start {
                let h = rng.below(universe) as Handle;
                model.insert(names.get(h).to_string(), (h, rng.below(1000) as u64));
            }
            let mut bucket = Bucket::from_sorted(expected(&model));
            assert_matches(
                &bucket,
                &expected(&model),
                (&names, universe),
                &format!("start {start}"),
            );
            for round in 0..60 {
                // A batch of 1 to 40 changes, at most one per neighbor.
                let k = 1 + rng.below(if round % 3 == 0 { 40 } else { 3 });
                let mut batch: BTreeMap<String, (Handle, BucketOp)> = BTreeMap::new();
                let current: Vec<(Handle, u64)> = model.values().copied().collect();
                let blocks = bucket.blocks();
                if round % 4 == 1 && !blocks.is_empty() {
                    let last = blocks.len() - 1;
                    let b = &blocks[if rng.below(2) == 0 {
                        last
                    } else {
                        rng.below(last)
                    }];
                    let keep = rng.below(BLOCK_MIN + 2).min(b.entries.len());
                    for a in &b.entries[keep..] {
                        batch.insert(names.get(a.node).to_string(), (a.node, BucketOp::Remove));
                    }
                }
                for _ in 0..k {
                    let op = if !current.is_empty() && rng.below(3) > 0 {
                        // Present entry, often at either end of a block.
                        let i = if !blocks.is_empty() && rng.below(2) == 0 {
                            let b = &blocks[rng.below(blocks.len())];
                            let offset = rng.below(3);
                            if rng.below(2) == 0 {
                                b.start + offset
                            } else {
                                b.start + b.entries.len() - 1 - offset
                            }
                        } else {
                            rng.below(current.len())
                        };
                        let h = current[i].0;
                        if rng.below(2) == 0 {
                            (h, BucketOp::Remove)
                        } else {
                            (h, BucketOp::Reweigh(rng.below(1 << 20) as u64 * (1 << 33)))
                        }
                    } else {
                        let h = rng.below(universe) as Handle;
                        if model.contains_key(names.get(h)) {
                            continue;
                        }
                        (h, BucketOp::Insert(u64::MAX - rng.below(9) as u64))
                    };
                    batch.insert(names.get(op.0).to_string(), op);
                }
                let ops: Vec<(Handle, BucketOp)> = batch.values().copied().collect();
                if ops.is_empty() {
                    continue;
                }
                let previous = bucket.clone();
                let old_entries: Vec<Adj> = previous.view().iter().copied().collect();
                let result = bucket.apply(&ops, before);
                for (name, &(h, op)) in &batch {
                    match op {
                        BucketOp::Insert(w) | BucketOp::Reweigh(w) => {
                            model.insert(name.clone(), (h, w));
                        }
                        BucketOp::Remove => {
                            model.remove(name);
                        }
                    }
                }
                let context = format!("start {start}, round {round}, {k} changes");
                assert_matches(&bucket, &expected(&model), (&names, universe), &context);
                // The previous version is intact, and shares every block the batch did not
                // rewrite: blocks of the new version are either the previous blocks or new
                // allocations whose entries are counted as written.
                assert_eq!(
                    previous.view().iter().copied().collect::<Vec<_>>(),
                    old_entries
                );
                let reused: usize = bucket
                    .blocks()
                    .iter()
                    .filter(|b| {
                        previous
                            .blocks()
                            .iter()
                            .any(|p| Arc::ptr_eq(&p.entries, &b.entries))
                    })
                    .map(|b| b.entries.len())
                    .sum();
                let written = result.expect("a shared bucket is never changed in place");
                assert_eq!(written + reused, bucket.len(), "{context}");
            }
        }
    }

    #[test]
    fn an_edit_of_a_chunked_bucket_copies_one_block_and_the_list() {
        let names = names(4096);
        let before = |x: Handle, y: Handle| names.get(x) < names.get(y);
        // 47 full blocks.
        let n = 47 * BLOCK;
        let mut all: Vec<Adj> = (0..n as Handle).map(|h| Adj::new(h, 1)).collect();
        all.sort_by(|a, b| names.get(a.node).cmp(names.get(b.node)));
        let base = Bucket::from_sorted(all.clone());
        assert_eq!(base.blocks().len(), 47);
        // An insertion splits its full block in two; every other block is shared.
        let mut next = base.clone();
        let written = next.apply(&[(3500, BucketOp::Insert(7))], before);
        assert_eq!(written, Some(BLOCK + 1));
        let shared = next
            .blocks()
            .iter()
            .filter(|b| {
                base.blocks()
                    .iter()
                    .any(|p| Arc::ptr_eq(&p.entries, &b.entries))
            })
            .count();
        assert_eq!((next.blocks().len(), shared), (48, 46));
        // A reweight copies the one block that holds the entry.
        let mut reweighed = base.clone();
        let target = all[1234].node;
        assert_eq!(
            reweighed.apply(&[(target, BucketOp::Reweigh(9))], before),
            Some(BLOCK)
        );
        assert_eq!(reweighed.view()[1234].weight(), 9);
        assert!(!base.same_allocation(&reweighed));
        assert_eq!(base.view()[1234].weight(), 1);
        // Draining a block to 4 entries merges them with the next block, or for the last block
        // with the previous one, cut again in two; the other 45 blocks are shared.
        for drained in [10, 46] {
            let mut next = base.clone();
            let gone = drained * BLOCK + 4..(drained + 1) * BLOCK;
            let doomed: Vec<(Handle, BucketOp)> = all[gone.clone()]
                .iter()
                .map(|a| (a.node, BucketOp::Remove))
                .collect();
            assert_eq!(next.apply(&doomed, before), Some(BLOCK + 4));
            next.check().unwrap();
            let left: Vec<Adj> = next.view().iter().copied().collect();
            assert_eq!(left, [&all[..gone.start], &all[gone.end..]].concat());
            let shared = next
                .blocks()
                .iter()
                .filter(|b| {
                    base.blocks()
                        .iter()
                        .any(|p| Arc::ptr_eq(&p.entries, &b.entries))
                })
                .count();
            assert_eq!((next.blocks().len(), shared), (47, 45), "block {drained}");
        }
        // Removing all but a flat bucket's worth of entries flattens the bucket.
        let mut shrinking = base.clone();
        let doomed: Vec<(Handle, BucketOp)> = all[..n - 58]
            .iter()
            .map(|a| (a.node, BucketOp::Remove))
            .collect();
        assert_eq!(shrinking.apply(&doomed, before), Some(58));
        assert!(matches!(shrinking, Bucket::Flat(_)));
        let left: Vec<Adj> = shrinking.view().iter().copied().collect();
        assert_eq!(left, all[n - 58..]);
    }

    #[test]
    fn flat_reweights_of_an_unshared_array_happen_in_place() {
        let names = names(8);
        let before = |x: Handle, y: Handle| names.get(x) < names.get(y);
        let mut entries: Vec<Adj> = (0..8).map(|h| Adj::new(h, 1)).collect();
        entries.sort_by(|a, b| names.get(a.node).cmp(names.get(b.node)));
        let mut bucket = Bucket::from_sorted(entries);
        let shared = bucket.clone();
        // Shared: a copy is written.
        assert_eq!(bucket.apply(&[(3, BucketOp::Reweigh(5))], before), Some(8));
        // Now unique: changed in place, nothing written.
        assert_eq!(bucket.apply(&[(3, BucketOp::Reweigh(6))], before), None);
        let w = |b: &Bucket| b.view().iter().find(|a| a.node == 3).unwrap().weight();
        assert_eq!((w(&shared), w(&bucket)), (1, 6));
        assert!(Bucket::empty().is_shared_empty() && !bucket.is_shared_empty());
        assert_eq!(Neighbors::EMPTY.iter().count(), 0);
    }
}
