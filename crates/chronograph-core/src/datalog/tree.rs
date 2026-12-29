//! Persistent B+ trees of fixed-arity `u32` tuples, shared between versions by path copying.
//!
//! Every relation of a Datalog materialization (and every secondary index of one) is a [`Tree`]:
//! sorted tuples of interned value IDs with a payload. Keys are stored flat in the leaves (`arity`
//! words per entry), so a binary tuple costs 8 bytes. Nodes live behind `Arc`s: cloning a tree is
//! `O(1)`, and an insertion or removal copies only the nodes on the path from the root to the
//! touched leaf when they are shared with another version (`Arc::make_mut`), so a uniquely owned
//! tree (a fresh evaluation) is updated in place and versions share every untouched node.
//! Removals rebalance underfull nodes by borrowing from or merging with a sibling, so the tree
//! stays balanced along any history of edits.
//!
//! What goes through many nodes polls for a cancellation ([`crate::cancel`]); lookups and edits of
//! single entries do not.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::cancel::{self, Ticker};
use crate::pmap::part_start;

/// Key words per leaf (a leaf of binary tuples holds 64 entries).
const LEAF_WORDS: usize = 128;
/// Entries per leaf, whatever the arity.
const MIN_LEAF_CAP: usize = 8;
/// Children per inner node.
const MAX_KIDS: usize = 32;
/// Inner nodes with fewer children are rebalanced.
const MIN_KIDS: usize = MAX_KIDS / 4;

fn leaf_cap(arity: usize) -> usize {
    (LEAF_WORDS / arity.max(1)).max(MIN_LEAF_CAP)
}

fn leaf_min(arity: usize) -> usize {
    leaf_cap(arity) / 4
}

#[derive(Clone)]
enum Node<V> {
    /// `vals.len()` entries; `keys` holds `arity` words per entry, sorted.
    Leaf { keys: Vec<u32>, vals: Vec<V> },
    /// `seps` holds `kids.len() - 1` separators: separator `j` is a lower bound of every key of
    /// child `j + 1` and greater than every key of child `j`.
    Inner {
        seps: Vec<u32>,
        kids: Vec<Arc<Node<V>>>,
    },
}

/// A persistent sorted map from `arity`-tuples of `u32` to `V`.
#[derive(Clone)]
pub(crate) struct Tree<V> {
    arity: usize,
    len: usize,
    root: Option<Arc<Node<V>>>,
}

#[inline]
fn key_at(keys: &[u32], ar: usize, i: usize) -> &[u32] {
    &keys[i * ar..(i + 1) * ar]
}

/// Position of `key` among the `n` sorted keys (`Err`: the insertion point).
fn search(keys: &[u32], n: usize, ar: usize, key: &[u32]) -> Result<usize, usize> {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        match key_at(keys, ar, mid).cmp(key) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Ok(mid),
        }
    }
    Err(lo)
}

/// The child of an inner node with `nk` children that covers `key`.
fn child_index(seps: &[u32], nk: usize, ar: usize, key: &[u32]) -> usize {
    let (mut lo, mut hi) = (0, nk - 1);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if key_at(seps, ar, mid) <= key {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Number of the first `n` keys whose first `prefix.len()` words sort before `prefix`.
fn prefix_start(keys: &[u32], n: usize, ar: usize, prefix: &[u32]) -> usize {
    let p = prefix.len();
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if &key_at(keys, ar, mid)[..p] < prefix {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// `Arc::make_mut`, counting the node in `copies` when it was shared and had to be copied.
fn cow<'a, V: Clone>(node: &'a mut Arc<Node<V>>, copies: &mut u64) -> &'a mut Node<V> {
    if Arc::get_mut(node).is_none() {
        *copies += 1;
    }
    Arc::make_mut(node)
}

/// A split-off right sibling and its separator.
type Split<V> = Option<(Vec<u32>, Arc<Node<V>>)>;

fn insert_rec<V: Clone>(
    node: &mut Arc<Node<V>>,
    key: &[u32],
    val: V,
    ar: usize,
    copies: &mut u64,
) -> (Option<V>, Split<V>) {
    match cow(node, copies) {
        Node::Leaf { keys, vals } => match search(keys, vals.len(), ar, key) {
            Ok(i) => (Some(std::mem::replace(&mut vals[i], val)), None),
            Err(i) => {
                keys.splice(i * ar..i * ar, key.iter().copied());
                vals.insert(i, val);
                if vals.len() <= leaf_cap(ar) {
                    return (None, None);
                }
                let mid = vals.len() / 2;
                let rkeys = keys.split_off(mid * ar);
                let rvals = vals.split_off(mid);
                let sep = rkeys[..ar].to_vec();
                *copies += 1;
                let right = Node::Leaf {
                    keys: rkeys,
                    vals: rvals,
                };
                (None, Some((sep, Arc::new(right))))
            }
        },
        Node::Inner { seps, kids } => {
            let i = child_index(seps, kids.len(), ar, key);
            let (old, split) = insert_rec(&mut kids[i], key, val, ar, copies);
            let Some((sep, right)) = split else {
                return (old, None);
            };
            kids.insert(i + 1, right);
            seps.splice(i * ar..i * ar, sep);
            if kids.len() <= MAX_KIDS {
                return (old, None);
            }
            let mid = kids.len() / 2;
            let rkids = kids.split_off(mid);
            let rseps = seps.split_off(mid * ar);
            let up = seps.split_off((mid - 1) * ar);
            *copies += 1;
            let right = Node::Inner {
                seps: rseps,
                kids: rkids,
            };
            (old, Some((up, Arc::new(right))))
        }
    }
}

/// Removes `key`; returns its value and whether the node underflowed.
fn remove_rec<V: Clone>(
    node: &mut Arc<Node<V>>,
    key: &[u32],
    ar: usize,
    copies: &mut u64,
) -> (Option<V>, bool) {
    match cow(node, copies) {
        Node::Leaf { keys, vals } => match search(keys, vals.len(), ar, key) {
            Ok(i) => {
                keys.drain(i * ar..(i + 1) * ar);
                let v = vals.remove(i);
                (Some(v), vals.len() < leaf_min(ar))
            }
            Err(_) => (None, false),
        },
        Node::Inner { seps, kids } => {
            let i = child_index(seps, kids.len(), ar, key);
            let (old, under) = remove_rec(&mut kids[i], key, ar, copies);
            if under {
                rebalance(seps, kids, i, ar, copies);
            }
            (old, kids.len() < MIN_KIDS)
        }
    }
}

/// Child `i` underflowed: merge it with a neighbour, or move entries over from the neighbour.
fn rebalance<V: Clone>(
    seps: &mut Vec<u32>,
    kids: &mut Vec<Arc<Node<V>>>,
    i: usize,
    ar: usize,
    copies: &mut u64,
) {
    if kids.len() < 2 {
        return;
    }
    let l = i.saturating_sub(1);
    let r = l + 1;
    let (a, b) = kids.split_at_mut(r);
    let left = cow(&mut a[l], copies);
    let right = cow(&mut b[0], copies);
    let sep = &mut seps[l * ar..(l + 1) * ar];
    let merged = match (left, right) {
        (Node::Leaf { keys: lk, vals: lv }, Node::Leaf { keys: rk, vals: rv }) => {
            let total = lv.len() + rv.len();
            if total <= leaf_cap(ar) {
                lk.append(rk);
                lv.append(rv);
                true
            } else {
                let want = total / 2;
                if lv.len() < want {
                    let m = want - lv.len();
                    lk.extend(rk.drain(..m * ar));
                    lv.extend(rv.drain(..m));
                } else {
                    let moved_keys: Vec<u32> = lk.drain(want * ar..).collect();
                    let moved_vals: Vec<V> = lv.drain(want..).collect();
                    rk.splice(0..0, moved_keys);
                    rv.splice(0..0, moved_vals);
                }
                sep.copy_from_slice(&rk[..ar]);
                false
            }
        }
        (
            Node::Inner {
                seps: ls,
                kids: lkids,
            },
            Node::Inner {
                seps: rs,
                kids: rkids,
            },
        ) => {
            let total = lkids.len() + rkids.len();
            if total <= MAX_KIDS {
                ls.extend_from_slice(sep);
                ls.append(rs);
                lkids.append(rkids);
                true
            } else {
                let want = total / 2;
                if lkids.len() < want {
                    // The first `m` children of the right node move to the left one.
                    let m = want - lkids.len();
                    ls.extend_from_slice(sep);
                    ls.extend(rs.drain(..(m - 1) * ar));
                    let up: Vec<u32> = rs.drain(..ar).collect();
                    lkids.extend(rkids.drain(..m));
                    sep.copy_from_slice(&up);
                } else {
                    // The children of the left node past `want` move to the right one.
                    let mut moved: Vec<u32> = ls.drain((want - 1) * ar..).collect();
                    let up: Vec<u32> = moved.drain(..ar).collect();
                    moved.extend_from_slice(sep);
                    rs.splice(0..0, moved);
                    let moved_kids: Vec<Arc<Node<V>>> = lkids.drain(want..).collect();
                    rkids.splice(0..0, moved_kids);
                    sep.copy_from_slice(&up);
                }
                false
            }
        }
        _ => unreachable!("siblings in a B+ tree have the same height"),
    };
    if merged {
        kids.remove(r);
        seps.drain(l * ar..(l + 1) * ar);
    }
}

enum Scan {
    /// The node was exhausted; later nodes may hold more matches.
    More,
    /// A key past the prefix was reached: no later node matches.
    End,
    /// The visitor stopped the scan.
    Abort,
}

fn scan_rec<V>(
    node: &Node<V>,
    prefix: &[u32],
    ar: usize,
    f: &mut dyn FnMut(&[u32], &V) -> bool,
) -> Scan {
    let p = prefix.len();
    match node {
        Node::Leaf { keys, vals } => {
            let start = prefix_start(keys, vals.len(), ar, prefix);
            if start == 0 {
                cancel::poll(); // Most likely the scan comes from the leaf before this one.
            }
            for (i, val) in vals.iter().enumerate().skip(start) {
                let k = key_at(keys, ar, i);
                if &k[..p] != prefix {
                    return Scan::End;
                }
                if !f(k, val) {
                    return Scan::Abort;
                }
            }
            Scan::More
        }
        Node::Inner { seps, kids } => {
            let first = prefix_start(seps, kids.len() - 1, ar, prefix);
            for (j, kid) in kids.iter().enumerate().skip(first) {
                if j > first && &key_at(seps, ar, j - 1)[..p] > prefix {
                    return Scan::End;
                }
                match scan_rec(kid, prefix, ar, f) {
                    Scan::More => {}
                    other => return other,
                }
            }
            Scan::More
        }
    }
}

/// What [`Tree::diff`] has still to visit of one tree, the next part on top: nodes with their
/// height (a leaf has height 1), and entries (height 0) of leaves that were opened.
enum Part<'a, V> {
    Node(&'a Arc<Node<V>>, usize),
    Entry(&'a [u32], &'a V),
}

impl<'a, V> Part<'a, V> {
    fn height(&self) -> usize {
        match self {
            Part::Node(_, height) => *height,
            Part::Entry(..) => 0,
        }
    }

    /// The smallest key.
    fn first_key(&self, ar: usize) -> &'a [u32] {
        match self {
            Part::Entry(key, _) => key,
            Part::Node(node, _) => {
                let mut node: &Node<V> = node;
                loop {
                    match node {
                        Node::Leaf { keys, .. } => return key_at(keys, ar, 0),
                        Node::Inner { kids, .. } => node = &kids[0],
                    }
                }
            }
        }
    }

    fn is_shared_with(&self, other: &Self) -> bool {
        matches!((self, other), (Part::Node(a, _), Part::Node(b, _)) if Arc::ptr_eq(a, b))
    }
}

/// Replaces the node on top of `stack` by its children or entries.
fn open<V>(stack: &mut Vec<Part<'_, V>>, ar: usize) {
    if let Some(Part::Node(node, height)) = stack.pop() {
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::DIFF_WORK, 1);
        match &**node {
            Node::Leaf { keys, vals } => {
                let entry = |(i, v)| Part::Entry(key_at(keys, ar, i), v);
                stack.extend(vals.iter().enumerate().map(entry).rev());
            }
            Node::Inner { kids, .. } => {
                stack.extend(kids.iter().map(|kid| Part::Node(kid, height - 1)).rev());
            }
        }
    }
}

impl<V: Clone> Tree<V> {
    /// An empty tree of `arity`-tuples.
    pub(crate) fn new(arity: usize) -> Self {
        Tree {
            arity,
            len: 0,
            root: None,
        }
    }

    /// Builds a tree from `vals.len()` entries whose keys (`arity` words each) are strictly
    /// increasing. `O(n)`: leaves are filled evenly to between half and all of their capacity.
    pub(crate) fn from_sorted(arity: usize, keys: &[u32], vals: Vec<V>) -> Self {
        let n = vals.len();
        debug_assert_eq!(keys.len(), n * arity);
        if n == 0 {
            return Tree::new(arity);
        }
        let leaves = n.div_ceil(leaf_cap(arity));
        let mut level: Vec<(Vec<u32>, Arc<Node<V>>)> = Vec::with_capacity(leaves);
        let mut values = vals.into_iter();
        let mut start = 0;
        let ticker = Ticker::new();
        for i in 0..leaves {
            ticker.tick();
            let end = part_start(n, leaves, i + 1);
            let leaf_keys = keys[start * arity..end * arity].to_vec();
            let leaf_vals: Vec<V> = values.by_ref().take(end - start).collect();
            let low = leaf_keys[..arity].to_vec();
            let leaf = Node::Leaf {
                keys: leaf_keys,
                vals: leaf_vals,
            };
            level.push((low, Arc::new(leaf)));
            start = end;
        }
        while level.len() > 1 {
            let total = level.len();
            let groups = total.div_ceil(MAX_KIDS);
            let mut next = Vec::with_capacity(groups);
            let mut items = level.into_iter();
            let mut start = 0;
            for g in 0..groups {
                let end = part_start(total, groups, g + 1);
                let mut seps = Vec::new();
                let mut kids = Vec::with_capacity(end - start);
                let mut low = Vec::new();
                for j in start..end {
                    let (k, node) = items.next().expect("counted");
                    if j == start {
                        low = k;
                    } else {
                        seps.extend_from_slice(&k);
                    }
                    kids.push(node);
                }
                next.push((low, Arc::new(Node::Inner { seps, kids })));
                start = end;
            }
            level = next;
        }
        Tree {
            arity,
            len: n,
            root: level.pop().map(|(_, node)| node),
        }
    }

    /// Number of entries.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The value stored under `key`.
    pub(crate) fn get(&self, key: &[u32]) -> Option<&V> {
        debug_assert_eq!(key.len(), self.arity);
        let ar = self.arity;
        let mut node = self.root.as_deref()?;
        loop {
            match node {
                Node::Leaf { keys, vals } => {
                    return search(keys, vals.len(), ar, key).ok().map(|i| &vals[i]);
                }
                Node::Inner { seps, kids } => node = &kids[child_index(seps, kids.len(), ar, key)],
            }
        }
    }

    /// Whether `key` is present.
    pub(crate) fn contains(&self, key: &[u32]) -> bool {
        self.get(key).is_some()
    }

    /// Stores `val` under `key`, returning the previous value. `copies` counts the nodes that
    /// had to be copied (shared with another version) or were newly allocated.
    pub(crate) fn insert(&mut self, key: &[u32], val: V, copies: &mut u64) -> Option<V> {
        debug_assert_eq!(key.len(), self.arity);
        let ar = self.arity;
        let Some(root) = self.root.as_mut() else {
            *copies += 1;
            self.root = Some(Arc::new(Node::Leaf {
                keys: key.to_vec(),
                vals: vec![val],
            }));
            self.len = 1;
            return None;
        };
        let (old, split) = insert_rec(root, key, val, ar, copies);
        if let Some((sep, right)) = split {
            let left = self.root.take().expect("root present");
            *copies += 1;
            self.root = Some(Arc::new(Node::Inner {
                seps: sep,
                kids: vec![left, right],
            }));
        }
        if old.is_none() {
            self.len += 1;
        }
        old
    }

    /// Removes `key`, returning its value. Copies nothing when the key is absent.
    pub(crate) fn remove(&mut self, key: &[u32], copies: &mut u64) -> Option<V> {
        debug_assert_eq!(key.len(), self.arity);
        self.get(key)?;
        let ar = self.arity;
        let root = self.root.as_mut().expect("a present key has a root");
        let (old, _) = remove_rec(root, key, ar, copies);
        loop {
            let only = match self.root.as_deref() {
                Some(Node::Inner { kids, .. }) if kids.len() == 1 => kids[0].clone(),
                Some(Node::Leaf { vals, .. }) if vals.is_empty() => {
                    self.root = None;
                    break;
                }
                _ => break,
            };
            self.root = Some(only);
        }
        self.len -= 1;
        old
    }

    /// Calls `f` for every entry whose key starts with `prefix`, in key order, until `f`
    /// returns `false`. Returns `false` if `f` stopped the scan.
    pub(crate) fn scan(&self, prefix: &[u32], f: &mut dyn FnMut(&[u32], &V) -> bool) -> bool {
        debug_assert!(prefix.len() <= self.arity);
        match &self.root {
            None => true,
            Some(root) => !matches!(scan_rec(root, prefix, self.arity, f), Scan::Abort),
        }
    }

    /// Whether some key starts with `prefix`.
    pub(crate) fn has_prefix(&self, prefix: &[u32]) -> bool {
        !self.scan(prefix, &mut |_, _| false)
    }

    /// Calls `f(key, old, new)` in key order for every entry of `self` (old) and `other` (new)
    /// outside the nodes that both trees share; `None` where a tree has no such key. Entries with
    /// equal values are reported too, if their nodes are different.
    ///
    /// Both trees are walked in key order side by side, the part with the smaller first key first,
    /// and of two parts with the same first key the higher one is opened. The parts on top of the
    /// two stacks then hold the smallest keys not visited yet, and a node that both trees share is
    /// on top of both at the same time, wherever it hangs in them, because no part that contains it
    /// is left over in one of them only. So shared nodes are never opened, and the cost follows
    /// the number of the others.
    pub(crate) fn diff<'a>(
        &'a self,
        other: &'a Self,
        mut f: impl FnMut(&'a [u32], Option<&'a V>, Option<&'a V>),
    ) {
        #[cfg(test)]
        let mut f = |key: &'a [u32], old: Option<&'a V>, new: Option<&'a V>| {
            crate::graph::work::add(&crate::graph::work::DIFF_WORK, 1);
            f(key, old, new);
        };
        let ar = self.arity;
        let [mut old, mut new] = [self, other].map(|tree| {
            let mut height = 0;
            let mut node = tree.root.as_deref();
            while let Some(n) = node {
                height += 1;
                node = match n {
                    Node::Leaf { .. } => None,
                    Node::Inner { kids, .. } => Some(&*kids[0]),
                };
            }
            let root = tree.root.iter();
            root.map(|root| Part::Node(root, height))
                .collect::<Vec<_>>()
        });
        let ticker = Ticker::new();
        loop {
            ticker.tick();
            // Whether the next part of the old and of the new tree is due.
            let (x, y) = match (old.last(), new.last()) {
                (None, None) => return,
                (Some(_), None) => (true, false),
                (None, Some(_)) => (false, true),
                (Some(x), Some(y)) if x.is_shared_with(y) => {
                    old.pop();
                    new.pop();
                    continue;
                }
                (Some(x), Some(y)) => match x.first_key(ar).cmp(y.first_key(ar)) {
                    Ordering::Less => (true, false),
                    Ordering::Greater => (false, true),
                    Ordering::Equal => (x.height() >= y.height(), y.height() >= x.height()),
                },
            };
            match (
                x.then(|| old.last()).flatten(),
                y.then(|| new.last()).flatten(),
            ) {
                (Some(Part::Entry(key, a)), Some(Part::Entry(_, b))) => {
                    f(key, Some(a), Some(b));
                    old.pop();
                    new.pop();
                }
                (Some(Part::Entry(key, a)), _) => {
                    f(key, Some(a), None);
                    old.pop();
                }
                (_, Some(Part::Entry(key, b))) => {
                    f(key, None, Some(b));
                    new.pop();
                }
                _ => {
                    if x {
                        open(&mut old, ar);
                    }
                    if y {
                        open(&mut new, ar);
                    }
                }
            }
        }
    }

    /// Whether both trees are the same object in memory (both empty counts as the same).
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        match (&self.root, &other.root) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    /// Number of nodes (for sharing tests).
    #[cfg(test)]
    pub(crate) fn node_count(&self) -> usize {
        fn go<V>(n: &Node<V>) -> usize {
            match n {
                Node::Leaf { .. } => 1,
                Node::Inner { kids, .. } => 1 + kids.iter().map(|k| go(k)).sum::<usize>(),
            }
        }
        self.root.as_deref().map_or(0, go)
    }

    /// Checks the structural invariants (sorted keys within their separators, balanced height,
    /// node sizes, length); returns the height.
    #[cfg(test)]
    pub(crate) fn check(&self) -> usize {
        fn go<V>(
            n: &Node<V>,
            ar: usize,
            bounds: (Option<&[u32]>, Option<&[u32]>),
            root: bool,
            count: &mut usize,
        ) -> usize {
            let (lo, hi) = bounds;
            match n {
                Node::Leaf { keys, vals } => {
                    assert_eq!(keys.len(), vals.len() * ar);
                    assert!(vals.len() <= leaf_cap(ar));
                    assert!(root || vals.len() >= leaf_min(ar), "underfull leaf");
                    for i in 0..vals.len() {
                        let k = key_at(keys, ar, i);
                        if i > 0 {
                            assert!(key_at(keys, ar, i - 1) < k, "unsorted leaf");
                        }
                        assert!(lo.is_none_or(|lo| lo <= k), "key below its separator");
                        assert!(hi.is_none_or(|hi| k < hi), "key above its separator");
                    }
                    *count += vals.len();
                    1
                }
                Node::Inner { seps, kids } => {
                    assert!(!root || kids.len() >= 2, "root with one child");
                    assert!(kids.len() <= MAX_KIDS);
                    assert!(root || kids.len() >= MIN_KIDS, "underfull inner node");
                    assert_eq!(seps.len(), (kids.len() - 1) * ar);
                    let mut height = None;
                    for (j, kid) in kids.iter().enumerate() {
                        let klo = if j == 0 {
                            lo
                        } else {
                            Some(key_at(seps, ar, j - 1))
                        };
                        let khi = if j + 1 == kids.len() {
                            hi
                        } else {
                            Some(key_at(seps, ar, j))
                        };
                        let h = go(kid, ar, (klo, khi), false, count);
                        assert!(height.is_none_or(|x| x == h), "unbalanced");
                        height = Some(h);
                    }
                    height.unwrap_or(0) + 1
                }
            }
        }
        let mut count = 0;
        let h = self
            .root
            .as_deref()
            .map_or(0, |r| go(r, self.arity, (None, None), true, &mut count));
        assert_eq!(count, self.len, "length");
        h
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    /// A small deterministic generator (xorshift).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn entries(t: &Tree<u64>, prefix: &[u32]) -> Vec<(Vec<u32>, u64)> {
        let mut out = Vec::new();
        t.scan(prefix, &mut |k, v| {
            out.push((k.to_vec(), *v));
            true
        });
        out
    }

    fn model_entries(m: &BTreeMap<Vec<u32>, u64>, prefix: &[u32]) -> Vec<(Vec<u32>, u64)> {
        m.iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }

    #[test]
    fn random_operations_match_a_sorted_map() {
        for arity in [0usize, 1, 2, 3, 5] {
            let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ arity as u64);
            let mut t: Tree<u64> = Tree::new(arity);
            let mut m: BTreeMap<Vec<u32>, u64> = BTreeMap::new();
            let span = [1u64, 3000, 60, 14, 9, 5][arity];
            for step in 0..8000 {
                let key: Vec<u32> = (0..arity).map(|_| rng.below(span) as u32).collect();
                let mut copies = 0;
                if rng.below(3) == 0 {
                    assert_eq!(t.remove(&key, &mut copies), m.remove(&key));
                } else {
                    let v = rng.next();
                    assert_eq!(t.insert(&key, v, &mut copies), m.insert(key.clone(), v));
                }
                if step % 97 == 0 {
                    t.check();
                    let plen = rng.below(arity as u64 + 1) as usize;
                    let prefix: Vec<u32> = (0..plen).map(|_| rng.below(span) as u32).collect();
                    assert_eq!(entries(&t, &prefix), model_entries(&m, &prefix));
                    assert_eq!(
                        t.has_prefix(&prefix),
                        !model_entries(&m, &prefix).is_empty()
                    );
                }
                assert_eq!(t.len(), m.len());
            }
            t.check();
            assert_eq!(entries(&t, &[]), model_entries(&m, &[]));
            // Draining everything shrinks the tree back to nothing.
            let keys: Vec<Vec<u32>> = m.keys().cloned().collect();
            for k in keys {
                let mut copies = 0;
                assert!(t.remove(&k, &mut copies).is_some());
                m.remove(&k);
                if m.len().is_multiple_of(50) {
                    t.check();
                }
            }
            assert_eq!(t.len(), 0);
            assert_eq!(t.node_count(), 0);
        }
    }

    #[test]
    fn bulk_builds_match_incremental_ones() {
        for arity in [1usize, 2, 3] {
            for n in [0usize, 1, 7, 64, 65, 500, 5000] {
                let mut keys = Vec::new();
                let mut vals = Vec::new();
                for i in 0..n as u32 {
                    let k = match arity {
                        1 => vec![i],
                        2 => vec![i / 7, i % 7],
                        _ => vec![i / 49, i / 7 % 7, i % 7],
                    };
                    keys.extend_from_slice(&k);
                    vals.push(u64::from(i));
                }
                let t = Tree::from_sorted(arity, &keys, vals.clone());
                t.check();
                assert_eq!(t.len(), n);
                let got = entries(&t, &[]);
                assert_eq!(got.len(), n);
                for (i, (k, v)) in got.iter().enumerate() {
                    assert_eq!(&k[..], &keys[i * arity..(i + 1) * arity]);
                    assert_eq!(*v, vals[i]);
                }
                // A bulk-built tree keeps working under edits.
                let mut t2 = t.clone();
                let mut copies = 0;
                for i in 0..n.min(300) {
                    t2.remove(&keys[i * arity..(i + 1) * arity], &mut copies);
                    t2.insert(&[u32::MAX; 3][..arity], 0, &mut copies);
                }
                t2.check();
                assert_eq!(t.len(), n);
            }
        }
    }

    #[test]
    fn versions_share_untouched_nodes() {
        let mut t: Tree<u64> = Tree::new(2);
        let mut copies = 0;
        for i in 0..20_000u32 {
            t.insert(&[i / 100, i % 100], u64::from(i), &mut copies);
        }
        let before = t.node_count();
        let height = t.check();
        let mut child = t.clone();
        let mut copies = 0;
        child.insert(&[7, 1000], 1, &mut copies);
        // One root-to-leaf path is copied, plus at most the nodes a split allocates.
        assert!(copies <= 2 * height as u64 + 1, "copied {copies} nodes");
        assert_eq!(t.node_count(), before);
        assert!(!t.contains(&[7, 1000]) && child.contains(&[7, 1000]));
        let mut copies = 0;
        child.remove(&[3, 3], &mut copies);
        assert!(copies <= 2 * height as u64 + 1, "copied {copies} nodes");
        assert!(t.contains(&[3, 3]) && !child.contains(&[3, 3]));
        // Removing an absent key copies nothing.
        let mut copies = 0;
        assert_eq!(child.remove(&[3, 3], &mut copies), None);
        assert_eq!(copies, 0);
        t.check();
        child.check();
    }

    /// The addresses of a tree's nodes.
    fn nodes(t: &Tree<u64>) -> BTreeSet<usize> {
        fn go(n: &Arc<Node<u64>>, out: &mut BTreeSet<usize>) {
            out.insert(Arc::as_ptr(n) as usize);
            if let Node::Inner { kids, .. } = &**n {
                kids.iter().for_each(|k| go(k, out));
            }
        }
        let mut out = BTreeSet::new();
        t.root.iter().for_each(|root| go(root, &mut out));
        out
    }

    #[test]
    fn differences_match_sorted_maps_and_open_no_shared_node() {
        use crate::graph::work::{DIFF_WORK, take};
        type Version = (Tree<u64>, BTreeMap<Vec<u32>, u64>);
        for arity in [0usize, 1, 2, 3, 5] {
            let mut rng = Rng(0x2545_f491_4f6c_dd1d ^ arity as u64);
            let span = [1u64, 6000, 80, 18, 10, 6][arity];
            let key = |rng: &mut Rng| -> Vec<u32> {
                (0..arity).map(|_| rng.below(span) as u32).collect()
            };
            let mut start: Version = (Tree::new(arity), BTreeMap::new());
            for _ in 0..4000 {
                let k = key(&mut rng);
                start.0.insert(&k, 0, &mut 0);
                start.1.insert(k, 0);
            }
            let mut versions = vec![(Tree::new(arity), BTreeMap::new()), start];
            for _ in 0..60 {
                let from = rng.below(versions.len() as u64) as usize;
                let (mut t, mut m) = versions[from].clone();
                // A few edits, or many in one range of keys, which merges and splits nodes.
                let n = [1, 3, 40, 900][rng.below(4) as usize];
                let (at, removes) = (key(&mut rng), rng.below(4));
                for _ in 0..n {
                    let mut k = key(&mut rng);
                    if n > 40 && arity > 0 {
                        k[0] = at[0];
                    }
                    if rng.below(4) < removes {
                        t.remove(&k, &mut 0);
                        m.remove(&k);
                    } else {
                        let v = rng.below(3);
                        t.insert(&k, v, &mut 0);
                        m.insert(k, v);
                    }
                }
                t.check();
                versions.push((t, m));
                let (new, new_map) = versions.last().unwrap();
                for (old, old_map) in [
                    &versions[from],
                    &versions[rng.below(versions.len() as u64) as usize],
                ] {
                    for ((a, am), (b, bm)) in [
                        ((old, old_map), (new, new_map)),
                        ((new, new_map), (old, old_map)),
                    ] {
                        take(&DIFF_WORK);
                        let mut calls = Vec::new();
                        a.diff(b, |k, x, y| {
                            calls.push((k.to_vec(), x.copied(), y.copied()))
                        });
                        let opened = take(&DIFF_WORK) - calls.len();
                        assert_eq!(opened, nodes(a).symmetric_difference(&nodes(b)).count());
                        assert!(
                            calls.windows(2).all(|w| w[0].0 < w[1].0),
                            "in key order, once"
                        );
                        for (k, x, y) in &calls {
                            assert_eq!((am.get(k), bm.get(k)), (x.as_ref(), y.as_ref()));
                        }
                        let keys: BTreeSet<&Vec<u32>> = am.keys().chain(bm.keys()).collect();
                        let changed = keys.into_iter().filter(|k| am.get(*k) != bm.get(*k));
                        let listed = calls.iter().filter(|(_, x, y)| x != y).map(|(k, ..)| k);
                        assert!(changed.eq(listed));
                    }
                }
            }
        }
    }
}
