//! A persistent ordered map: a B+ tree shared between versions by path copying, whose keys are
//! ordered by a comparator passed to every operation (so that keys can hold node handles that
//! compare by their IDs), with entry counts for positional access.
//!
//! Nodes live behind `Arc`s: cloning a map is `O(1)`, and an insertion or removal copies only
//! the nodes on the path from the root to the touched leaf (and a sibling when it rebalances)
//! when they are shared with another version (`Arc::make_mut`), so a uniquely owned map is
//! updated in place and versions share every untouched node. Keys and values should be cheap to
//! clone (handles or `Arc`s): a copied leaf clones its entries.
//!
//! Iterating and building a whole map polls for a cancellation ([`crate::cancel`]) at every leaf;
//! updates never do.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::cancel::Ticker;

/// Entries per leaf and children per inner node.
const MAX: usize = 32;
/// Nodes (other than the root) with fewer entries or children are rebalanced.
const MIN: usize = MAX / 4;

#[derive(Clone)]
enum Node<K, V> {
    Leaf(Vec<(K, V)>),
    Inner(Inner<K, V>),
}

#[derive(Clone)]
struct Inner<K, V> {
    /// `seps[i]` is greater than every key of `kids[i]` and at most every key of `kids[i + 1]`.
    seps: Vec<K>,
    kids: Vec<Arc<Node<K, V>>>,
    /// Entries below this node.
    len: usize,
}

impl<K, V> Node<K, V> {
    fn len(&self) -> usize {
        match self {
            Node::Leaf(entries) => entries.len(),
            Node::Inner(inner) => inner.len,
        }
    }

    /// Entries of a leaf, children of an inner node.
    fn width(&self) -> usize {
        match self {
            Node::Leaf(entries) => entries.len(),
            Node::Inner(inner) => inner.kids.len(),
        }
    }
}

/// The child of `inner` whose range holds `key`.
fn child<K, V>(inner: &Inner<K, V>, key: &K, cmp: &impl Fn(&K, &K) -> Ordering) -> usize {
    inner
        .seps
        .partition_point(|s| cmp(s, key) != Ordering::Greater)
}

/// `Arc::make_mut`, counting the node in `copies` when it was shared and had to be copied.
fn cow<'a, K: Clone, V: Clone>(
    node: &'a mut Arc<Node<K, V>>,
    copies: &mut u64,
) -> &'a mut Node<K, V> {
    if Arc::get_mut(node).is_none() {
        *copies += 1;
    }
    Arc::make_mut(node)
}

/// A split-off right sibling and its separator.
type Split<K, V> = Option<(K, Arc<Node<K, V>>)>;

fn insert_rec<K: Clone, V: Clone>(
    node: &mut Arc<Node<K, V>>,
    key: K,
    val: V,
    cmp: &impl Fn(&K, &K) -> Ordering,
    copies: &mut u64,
) -> (Option<V>, Split<K, V>) {
    match cow(node, copies) {
        Node::Leaf(entries) => match entries.binary_search_by(|(k, _)| cmp(k, &key)) {
            Ok(i) => (Some(std::mem::replace(&mut entries[i].1, val)), None),
            Err(i) => {
                entries.insert(i, (key, val));
                if entries.len() <= MAX {
                    return (None, None);
                }
                let right = entries.split_off(entries.len() / 2);
                *copies += 1;
                let sep = right[0].0.clone();
                (None, Some((sep, Arc::new(Node::Leaf(right)))))
            }
        },
        Node::Inner(inner) => {
            let i = child(inner, &key, cmp);
            let (old, split) = insert_rec(&mut inner.kids[i], key, val, cmp, copies);
            if old.is_none() {
                inner.len += 1;
            }
            let Some((sep, right)) = split else {
                return (old, None);
            };
            inner.seps.insert(i, sep);
            inner.kids.insert(i + 1, right);
            if inner.kids.len() <= MAX {
                return (old, None);
            }
            let mid = inner.kids.len() / 2;
            let kids = inner.kids.split_off(mid);
            let mut seps = inner.seps.split_off(mid - 1);
            let up = seps.remove(0);
            let moved: usize = kids.iter().map(|k| k.len()).sum();
            inner.len -= moved;
            *copies += 1;
            let right = Inner {
                seps,
                kids,
                len: moved,
            };
            (old, Some((up, Arc::new(Node::Inner(right)))))
        }
    }
}

/// Removes `key` (known to be present) below `node`.
fn remove_rec<K: Clone, V: Clone>(
    node: &mut Arc<Node<K, V>>,
    key: &K,
    cmp: &impl Fn(&K, &K) -> Ordering,
    copies: &mut u64,
) -> Option<(K, V)> {
    match cow(node, copies) {
        Node::Leaf(entries) => {
            let i = entries.binary_search_by(|(k, _)| cmp(k, key)).ok()?;
            Some(entries.remove(i))
        }
        Node::Inner(inner) => {
            let i = child(inner, key, cmp);
            let out = remove_rec(&mut inner.kids[i], key, cmp, copies)?;
            inner.len -= 1;
            if inner.kids[i].width() < MIN {
                rebalance(inner, i, copies);
            }
            Some(out)
        }
    }
}

/// Child `i` of `inner` underflowed: merge it with a neighbour, or move one entry (or child)
/// over from the neighbour.
fn rebalance<K: Clone, V: Clone>(inner: &mut Inner<K, V>, i: usize, copies: &mut u64) {
    if inner.kids.len() < 2 {
        return;
    }
    // Work on the pair (l, l + 1) that contains child i.
    let l = if i + 1 < inner.kids.len() { i } else { i - 1 };
    if inner.kids[l].width() + inner.kids[l + 1].width() <= MAX {
        // Merge the right node into the left one.
        let right = inner.kids.remove(l + 1);
        let sep = inner.seps.remove(l);
        let left = cow(&mut inner.kids[l], copies);
        let right = Arc::unwrap_or_clone(right);
        match (left, right) {
            (Node::Leaf(a), Node::Leaf(b)) => a.extend(b),
            (Node::Inner(a), Node::Inner(b)) => {
                a.seps.push(sep);
                a.seps.extend(b.seps);
                a.kids.extend(b.kids);
                a.len += b.len;
            }
            _ => unreachable!("siblings have the same height"),
        }
        return;
    }
    let (lo, hi) = inner.kids.split_at_mut(l + 1);
    let left = cow(&mut lo[l], copies);
    let right = cow(&mut hi[0], copies);
    let sep = &mut inner.seps[l];
    match (left, right) {
        (Node::Leaf(a), Node::Leaf(b)) => {
            if a.len() < b.len() {
                a.push(b.remove(0));
            } else {
                let last = a.pop().expect("a leaf with more entries than its sibling");
                b.insert(0, last);
            }
            *sep = b[0].0.clone();
        }
        (Node::Inner(a), Node::Inner(b)) => {
            if a.kids.len() < b.kids.len() {
                let kid = b.kids.remove(0);
                let up = b.seps.remove(0);
                let n = kid.len();
                a.seps.push(std::mem::replace(sep, up));
                a.kids.push(kid);
                a.len += n;
                b.len -= n;
            } else {
                let kid = a.kids.pop().expect("an inner node with more children");
                let up = a.seps.pop().expect("an inner node with more children");
                let n = kid.len();
                b.seps.insert(0, std::mem::replace(sep, up));
                b.kids.insert(0, kid);
                b.len += n;
                a.len -= n;
            }
        }
        _ => unreachable!("siblings have the same height"),
    }
}

/// A persistent sorted map (see the module documentation). Every operation takes the
/// comparator of the keys, which must be the same total order for the whole life of the map.
pub(crate) struct PMap<K, V> {
    root: Option<Arc<Node<K, V>>>,
}

impl<K, V> Clone for PMap<K, V> {
    fn clone(&self) -> Self {
        PMap {
            root: self.root.clone(),
        }
    }
}

impl<K: Clone, V: Clone> PMap<K, V> {
    /// An empty map.
    pub(crate) fn new() -> Self {
        PMap { root: None }
    }

    /// Builds a map from entries whose keys are strictly increasing. `O(n)`: nodes are filled
    /// evenly to between half and all of their capacity.
    pub(crate) fn from_sorted(entries: Vec<(K, V)>) -> Self {
        let ticker = Ticker::new();
        if entries.is_empty() {
            return PMap::new();
        }
        let mut level: Vec<Arc<Node<K, V>>> = Vec::new();
        let mut firsts: Vec<K> = Vec::new();
        for chunk in even_chunks(entries) {
            ticker.tick();
            firsts.push(chunk[0].0.clone());
            level.push(Arc::new(Node::Leaf(chunk)));
        }
        while level.len() > 1 {
            let mut next = Vec::new();
            let mut next_firsts = Vec::new();
            let pairs: Vec<(K, Arc<Node<K, V>>)> = firsts.into_iter().zip(level).collect();
            for chunk in even_chunks(pairs) {
                let mut kids = Vec::with_capacity(chunk.len());
                let mut seps = Vec::with_capacity(chunk.len());
                for (j, (first, kid)) in chunk.into_iter().enumerate() {
                    if j == 0 {
                        next_firsts.push(first);
                    } else {
                        seps.push(first);
                    }
                    kids.push(kid);
                }
                let len = kids.iter().map(|k| k.len()).sum();
                next.push(Arc::new(Node::Inner(Inner { seps, kids, len })));
            }
            level = next;
            firsts = next_firsts;
        }
        PMap { root: level.pop() }
    }

    /// Number of entries.
    pub(crate) fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |r| r.len())
    }

    /// The value stored under `key`.
    pub(crate) fn get(&self, key: &K, cmp: &impl Fn(&K, &K) -> Ordering) -> Option<&V> {
        let mut node = self.root.as_deref()?;
        loop {
            match node {
                Node::Leaf(entries) => {
                    return entries
                        .binary_search_by(|(k, _)| cmp(k, key))
                        .ok()
                        .map(|i| &entries[i].1);
                }
                Node::Inner(inner) => node = &inner.kids[child(inner, key, cmp)],
            }
        }
    }

    /// Stores `val` under `key` (keeping the stored key if one compares equal), returning the
    /// previous value. `copies` counts the nodes copied (shared with another version) or
    /// allocated.
    pub(crate) fn insert(
        &mut self,
        key: K,
        val: V,
        cmp: &impl Fn(&K, &K) -> Ordering,
        copies: &mut u64,
    ) -> Option<V> {
        let Some(root) = self.root.as_mut() else {
            *copies += 1;
            self.root = Some(Arc::new(Node::Leaf(vec![(key, val)])));
            return None;
        };
        let (old, split) = insert_rec(root, key, val, cmp, copies);
        if let Some((sep, right)) = split {
            let left = self.root.take().expect("a root");
            let len = left.len() + right.len();
            *copies += 1;
            self.root = Some(Arc::new(Node::Inner(Inner {
                seps: vec![sep],
                kids: vec![left, right],
                len,
            })));
        }
        old
    }

    /// Removes `key`, returning the stored key and value. Copies nothing when it is absent.
    pub(crate) fn remove(
        &mut self,
        key: &K,
        cmp: &impl Fn(&K, &K) -> Ordering,
        copies: &mut u64,
    ) -> Option<(K, V)> {
        self.get(key, cmp)?;
        let root = self.root.as_mut().expect("a present key has a root");
        let out = remove_rec(root, key, cmp, copies);
        let collapse = match self.root.as_deref() {
            Some(Node::Leaf(entries)) => entries.is_empty(),
            Some(Node::Inner(inner)) => inner.kids.len() == 1,
            None => false,
        };
        if collapse {
            self.root = match self.root.take().map(Arc::unwrap_or_clone) {
                Some(Node::Inner(mut inner)) => inner.kids.pop(),
                _ => None,
            };
        }
        out
    }

    /// The entry with the smallest key.
    pub(crate) fn first(&self) -> Option<(&K, &V)> {
        let mut node = self.root.as_deref()?;
        loop {
            match node {
                Node::Leaf(entries) => return entries.first().map(|(k, v)| (k, v)),
                Node::Inner(inner) => node = &inner.kids[0],
            }
        }
    }

    /// The number of entries before the first one whose key `pred` rejects: `pred` must hold for
    /// every key up to some point of the order and for none behind it. `O(log n)`.
    pub(crate) fn partition_point(&self, pred: &impl Fn(&K) -> bool) -> usize {
        let Some(mut node) = self.root.as_deref() else {
            return 0;
        };
        let mut before = 0;
        loop {
            match node {
                Node::Leaf(entries) => {
                    return before + entries.partition_point(|(k, _)| pred(k));
                }
                Node::Inner(inner) => {
                    let i = inner.seps.partition_point(pred);
                    before += inner.kids[..i].iter().map(|k| k.len()).sum::<usize>();
                    node = &inner.kids[i];
                }
            }
        }
    }

    /// The entries in key order.
    pub(crate) fn iter(&self) -> Iter<'_, K, V> {
        self.iter_from(0)
    }

    /// The entries in key order, starting with the one at position `skip` (`O(log n)` to
    /// find).
    pub(crate) fn iter_from(&self, mut skip: usize) -> Iter<'_, K, V> {
        let mut stack = Vec::new();
        let ticker = Ticker::new();
        let Some(mut node) = self.root.as_deref() else {
            return Iter { stack, ticker };
        };
        if skip >= node.len() {
            return Iter { stack, ticker };
        }
        loop {
            match node {
                Node::Leaf(_) => {
                    stack.push((node, skip));
                    return Iter { stack, ticker };
                }
                Node::Inner(inner) => {
                    let mut i = 0;
                    while skip >= inner.kids[i].len() {
                        skip -= inner.kids[i].len();
                        i += 1;
                    }
                    stack.push((node, i + 1));
                    node = &inner.kids[i];
                }
            }
        }
    }

    /// Whether both maps are the same object in memory (both empty counts as the same).
    #[cfg(test)]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        match (&self.root, &other.root) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Number of nodes, and of those shared with `other` (for sharing tests).
    pub(crate) fn shared_nodes(&self, other: &Self) -> (usize, usize) {
        fn collect<K, V>(n: &Arc<Node<K, V>>, out: &mut Vec<*const Node<K, V>>) {
            out.push(Arc::as_ptr(n));
            if let Node::Inner(inner) = &**n {
                for k in &inner.kids {
                    collect(k, out);
                }
            }
        }
        let (mut mine, mut theirs) = (Vec::new(), Vec::new());
        if let Some(r) = &self.root {
            collect(r, &mut mine);
        }
        if let Some(r) = &other.root {
            collect(r, &mut theirs);
        }
        let theirs: std::collections::HashSet<_> = theirs.into_iter().collect();
        let shared = mine.iter().filter(|p| theirs.contains(p)).count();
        (mine.len(), shared)
    }

    /// Checks the structural invariants (sorted keys within their separators, equal leaf
    /// depths, node sizes, entry counts); returns the height.
    #[cfg(test)]
    pub(crate) fn check(&self, cmp: &impl Fn(&K, &K) -> Ordering) -> usize {
        fn go<K, V>(
            n: &Node<K, V>,
            lo: Option<&K>,
            hi: Option<&K>,
            root: bool,
            cmp: &impl Fn(&K, &K) -> Ordering,
        ) -> usize {
            if !root {
                assert!(n.width() >= MIN, "an underfull node");
            }
            assert!(n.width() <= MAX, "an overfull node");
            match n {
                Node::Leaf(entries) => {
                    assert!(!entries.is_empty(), "an empty leaf");
                    for w in entries.windows(2) {
                        assert_eq!(cmp(&w[0].0, &w[1].0), Ordering::Less, "unsorted leaf");
                    }
                    for (k, _) in entries {
                        if let Some(lo) = lo {
                            assert_ne!(cmp(k, lo), Ordering::Less, "a key below its range");
                        }
                        if let Some(hi) = hi {
                            assert_eq!(cmp(k, hi), Ordering::Less, "a key above its range");
                        }
                    }
                    1
                }
                Node::Inner(inner) => {
                    assert_eq!(inner.seps.len() + 1, inner.kids.len());
                    assert!(inner.kids.len() >= 2, "an inner node with one child");
                    let len: usize = inner.kids.iter().map(|k| k.len()).sum();
                    assert_eq!(len, inner.len, "a wrong entry count");
                    let mut height = None;
                    for (i, kid) in inner.kids.iter().enumerate() {
                        let l = if i == 0 { lo } else { Some(&inner.seps[i - 1]) };
                        let h = if i == inner.seps.len() {
                            hi
                        } else {
                            Some(&inner.seps[i])
                        };
                        let kh = go(kid, l, h, false, cmp);
                        assert!(height.is_none_or(|x| x == kh), "unbalanced");
                        height = Some(kh);
                    }
                    height.expect("children") + 1
                }
            }
        }
        self.root
            .as_deref()
            .map_or(0, |r| go(r, None, None, true, cmp))
    }
}

/// Where part `i` starts, and the one before it ends, when `n` items are cut into `parts` parts as
/// equal as possible (`i` from 0 to `parts`). The product need not fit the `usize` of a 32-bit
/// machine.
pub(crate) fn part_start(n: usize, parts: usize, i: usize) -> usize {
    (n as u64 * i as u64 / parts as u64) as usize
}

/// `items` in consecutive chunks of between `MAX / 2` and `MAX` items (fewer for a single
/// chunk), as even as possible.
fn even_chunks<T>(items: Vec<T>) -> Vec<Vec<T>> {
    let n = items.len();
    let count = n.div_ceil(MAX).max(1);
    let (base, extra) = (n / count, n % count);
    let mut out = Vec::with_capacity(count);
    let mut it = items.into_iter();
    for c in 0..count {
        let size = base + usize::from(c < extra);
        out.push(it.by_ref().take(size).collect());
    }
    out
}

/// In-order iterator over a [`PMap`].
pub(crate) struct Iter<'a, K, V> {
    /// Nodes on the path to the next entry, each with the next entry (leaf) or child (inner)
    /// to visit.
    stack: Vec<(&'a Node<K, V>, usize)>,
    ticker: Ticker,
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let (node, i) = self.stack.last_mut()?;
            match node {
                Node::Leaf(entries) => {
                    if let Some((k, v)) = entries.get(*i) {
                        *i += 1;
                        return Some((k, v));
                    }
                    self.stack.pop();
                }
                Node::Inner(inner) => {
                    let Some(kid) = inner.kids.get(*i) else {
                        self.stack.pop();
                        continue;
                    };
                    *i += 1;
                    let mut n: &'a Node<K, V> = kid;
                    while let Node::Inner(inner) = n {
                        self.stack.push((n, 1));
                        n = &inner.kids[0];
                    }
                    self.ticker.tick();
                    self.stack.push((n, 0));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// Keys compared in reverse, to check that the comparator (not `Ord`) orders the map.
    fn rev(a: &u32, b: &u32) -> Ordering {
        b.cmp(a)
    }

    fn entries(m: &PMap<u32, u64>) -> Vec<(u32, u64)> {
        m.iter().map(|(k, v)| (*k, *v)).collect()
    }

    fn model_entries(m: &BTreeMap<u32, u64>) -> Vec<(u32, u64)> {
        m.iter().rev().map(|(k, v)| (*k, *v)).collect()
    }

    #[test]
    fn random_operations_match_a_sorted_map() {
        for (seed, space) in [(7u64, 40u64), (11, 400), (13, 5000)] {
            let mut rng = Rng(seed);
            let mut map = PMap::new();
            let mut model = BTreeMap::new();
            let mut versions = Vec::new();
            for step in 0..6000u64 {
                let key = rng.below(space) as u32;
                let mut copies = 0;
                if rng.below(3) == 0 {
                    assert_eq!(
                        map.remove(&key, &rev, &mut copies).map(|e| e.1),
                        model.remove(&key)
                    );
                } else {
                    assert_eq!(
                        map.insert(key, step, &rev, &mut copies),
                        model.insert(key, step)
                    );
                }
                if step % 97 == 0 {
                    map.check(&rev);
                    assert_eq!(entries(&map), model_entries(&model));
                    versions.push((map.clone(), model.clone()));
                }
                assert_eq!(map.len(), model.len());
                assert_eq!(map.get(&key, &rev), model.get(&key));
            }
            // Earlier versions were never modified.
            for (m, model) in &versions {
                m.check(&rev);
                assert_eq!(entries(m), model_entries(model));
                let all = model_entries(model);
                for skip in [0, 1, all.len() / 2, all.len().saturating_sub(1), all.len()] {
                    let got: Vec<(u32, u64)> = m.iter_from(skip).map(|(k, v)| (*k, *v)).collect();
                    assert_eq!(got, all[skip.min(all.len())..]);
                }
                assert_eq!(m.first().map(|(k, v)| (*k, *v)), all.first().copied());
                for bound in [0, 1, space as u32 / 3, space as u32] {
                    assert_eq!(
                        m.partition_point(&|k| *k > bound),
                        all.partition_point(|(k, _)| *k > bound)
                    );
                }
            }
        }
    }

    #[test]
    fn bulk_builds_match_incremental_ones() {
        for n in [0usize, 1, 7, 8, 31, 32, 33, 64, 65, 1000, 1025, 40_000] {
            let sorted: Vec<(u32, u64)> = (0..n as u32).rev().map(|k| (k, u64::from(k))).collect();
            let map = PMap::from_sorted(sorted.clone());
            map.check(&rev);
            assert_eq!(entries(&map), sorted);
            assert_eq!(map.len(), n);
            let mut shrunk = map.clone();
            let mut copies = 0;
            for k in 0..(n as u32).min(300) {
                shrunk.remove(&k, &rev, &mut copies);
            }
            shrunk.check(&rev);
            assert_eq!(shrunk.len(), n - n.min(300));
            assert_eq!(entries(&map), sorted, "the bulk-built version is unchanged");
        }
    }

    #[test]
    fn parts_are_even_and_cover_everything() {
        // The last product is 2^32 here; tests/wasm/smoke.mjs builds such a tree with 32 bits.
        let start = |i| part_start(524_288, 8192, i);
        assert_eq!((start(0), start(8191), start(8192)), (0, 524_224, 524_288));
        for (n, parts) in [(1, 1), (65, 2), (1000, 16), (4097, 65)] {
            assert_eq!(
                (part_start(n, parts, 0), part_start(n, parts, parts)),
                (0, n)
            );
            for i in 0..parts {
                let size = part_start(n, parts, i + 1) - part_start(n, parts, i);
                assert!(
                    size == n / parts || size == n.div_ceil(parts),
                    "{n} {parts} {i}"
                );
            }
        }
    }

    #[test]
    fn versions_share_untouched_nodes() {
        let sorted: Vec<(u32, u64)> = (0..100_000u32).rev().map(|k| (k, 0)).collect();
        let base = PMap::from_sorted(sorted);
        let mut copies = 0;
        let mut child = base.clone();
        assert!(child.ptr_eq(&base));
        child.insert(50_000, 1, &rev, &mut copies);
        let height = base.check(&rev);
        // One path is copied: a leaf and its inner nodes.
        assert_eq!(copies, height as u64);
        let (nodes, shared) = child.shared_nodes(&base);
        assert_eq!(nodes - shared, height);
        // Removing an absent key copies nothing.
        let mut again = child.clone();
        let before = copies;
        assert!(again.remove(&200_000, &rev, &mut copies).is_none());
        assert_eq!(copies, before);
        assert!(again.ptr_eq(&child));
    }
}
