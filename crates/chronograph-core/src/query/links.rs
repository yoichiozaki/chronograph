//! Trails that share their beginnings: each relationship is a link to those before it.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// A relationship of a trail: the node that it leads to, and its edge.
pub(crate) type Hop = (u32, (u32, u32));

/// Relationships one after the other. A copy costs nothing, and what goes on from the same
/// beginning has it once.
#[derive(Clone, Default)]
pub(crate) struct Links(Option<Arc<Link>>);

/// The last relationship of a trail.
pub(crate) struct Link {
    /// The trail without it.
    before: Links,
    /// A shorter trail that this one starts with, which makes ways back logarithmic (the
    /// "jump pointers" of Myers, An applicative random-access stack, 1983).
    jump: Links,
    /// The node that it leads to.
    pub(crate) node: u32,
    pub(crate) edge: (u32, u32),
    /// The number of relationships of the trail, and their hash.
    len: u32,
    hash: u64,
}

impl Link {
    /// Whether the trail goes along an arc from its head to its tail.
    pub(crate) fn against(&self) -> bool {
        self.edge.0 == self.node && self.edge.1 != self.node
    }
}

impl Links {
    pub(crate) fn len(&self) -> u32 {
        self.0.as_ref().map_or(0, |link| link.len)
    }

    /// Whether the trail is worth the search for others that begin alike (see [`Joined`]).
    pub(crate) fn is_long(&self) -> bool {
        self.len() >= 8
    }

    fn hash(&self) -> u64 {
        self.0.as_ref().map_or(0, |link| link.hash)
    }

    fn jump(&self) -> &Links {
        self.0.as_ref().map_or(self, |link| &link.jump)
    }

    /// Goes on along `edge` to `node`.
    pub(crate) fn push(&mut self, node: u32, edge: (u32, u32)) {
        let before = std::mem::take(self);
        let (near, far) = (before.jump(), before.jump().jump());
        let jump = if before.len() - near.len() == near.len() - far.len() {
            far.clone()
        } else {
            before.clone()
        };
        let mut hash = before.hash();
        for part in [node, edge.0, edge.1] {
            hash = (hash.rotate_left(5) ^ u64::from(part)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            hash ^= hash >> 32;
        }
        #[cfg(test)]
        probes::count(1);
        *self = Links(Some(Arc::new(Link {
            len: before.len() + 1,
            before,
            jump,
            node,
            edge,
            hash,
        })));
    }

    /// Takes back the last relationship.
    pub(crate) fn pop(&mut self) {
        if let Some(link) = self.0.take() {
            *self = link.before.clone();
        }
    }

    pub(crate) fn last(&self) -> Option<&Link> {
        self.0.as_deref()
    }

    /// The first `n` relationships, of which there are not fewer.
    pub(crate) fn first(&self, n: u32) -> &Links {
        let mut at = self;
        while let Some(link) = at.0.as_ref().filter(|link| link.len > n) {
            at = if link.jump.len() >= n {
                &link.jump
            } else {
                &link.before
            };
        }
        at
    }

    /// The first relationships in which two trails of the same length differ.
    pub(crate) fn first_difference<'a>(&'a self, other: &'a Self) -> Option<(&'a Link, &'a Link)> {
        if self == other {
            return None;
        }
        let (mut a, mut b) = (self.0.as_ref()?, other.0.as_ref()?);
        loop {
            (a, b) = if a.jump != b.jump {
                (a.jump.0.as_ref()?, b.jump.0.as_ref()?)
            } else if a.before != b.before {
                (a.before.0.as_ref()?, b.before.0.as_ref()?)
            } else {
                return Some((a, b));
            }
        }
    }

    /// The order of two trails: that of the first links that differ, or else the shorter one first.
    pub(crate) fn cmp_by(
        &self,
        other: &Self,
        order: impl FnOnce(&Link, &Link) -> Ordering,
    ) -> Ordering {
        let (n, m) = (self.len(), other.len());
        let both = n.min(m);
        let first = self.first(both).first_difference(other.first(both));
        first.map_or(n.cmp(&m), |(a, b)| order(a, b))
    }

    /// Whether both are the same links, not only equal ones.
    pub(crate) fn is(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
    }

    /// The longest beginning of `other` that `same` finds in this trail as well. If it does, it has to find
    /// all shorter ones, too.
    fn beginning<'o>(&self, other: &'o Self, same: impl Fn(&Self, &Self) -> bool) -> &'o Self {
        let both = self.len().min(other.len());
        let (mut a, mut b) = (self.first(both), other.first(both));
        while !same(a, b) {
            let (Some(x), Some(y)) = (&a.0, &b.0) else {
                break;
            };
            (a, b) = match same(&x.jump, &y.jump) {
                true => (&x.before, &y.before),
                false => (&x.jump, &y.jump),
            };
        }
        b
    }

    /// This trail on the links of `beginning`, which it has to begin with.
    fn on(&self, beginning: &Self) -> Links {
        let own = self.first(beginning.len());
        if own.is(beginning) {
            return self.clone();
        }
        let rest = (self.len() - beginning.len()) as usize;
        let rest: Vec<&Link> = self.back().take(rest).collect();
        let mut out = beginning.clone();
        for link in rest.into_iter().rev() {
            out.push(link.node, link.edge);
        }
        out
    }

    /// The links from the last to the first.
    pub(crate) fn back(&self) -> impl Iterator<Item = &Link> {
        std::iter::successors(self.0.as_deref(), |link| link.before.0.as_deref())
    }
}

impl PartialEq for Links {
    /// The hash tells most trails apart; equal ones are followed back to where they are one.
    fn eq(&self, other: &Self) -> bool {
        if (self.len(), self.hash()) != (other.len(), other.hash()) {
            return false;
        }
        for (a, b) in self.back().zip(other.back()) {
            if std::ptr::eq(a, b) {
                return true;
            }
            if (a.node, a.edge) != (b.node, b.edge) {
                return false;
            }
        }
        true
    }
}

impl Eq for Links {}

impl Hash for Links {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash());
    }
}

impl fmt::Debug for Links {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut edges: Vec<_> = self.back().map(|link| link.edge).collect();
        edges.reverse();
        f.debug_list().entries(edges).finish()
    }
}

impl Drop for Link {
    /// One link after the other: a trail may be longer than the stack is deep. What a link jumps to
    /// is still held by the links before it, so letting go of that first never drops it.
    fn drop(&mut self) {
        #[cfg(test)]
        probes::count(-1);
        self.jump = Links(None);
        let mut next = self.before.0.take();
        while let Some(mut link) = next.and_then(Arc::into_inner) {
            link.jump = Links(None);
            next = link.before.0.take();
        }
    }
}

/// Puts trails, one after the other, on the links of others that somebody holds, as far as they begin alike.
/// What one search finds shares its beginnings anyway, but nothing with what an earlier one has found.
#[derive(Default)]
pub(crate) struct Joined {
    /// The last trail as it was found, and as it is held.
    found: Links,
    held: Links,
    /// How many links of that the trail after it goes on from.
    same: u32,
}

impl Joined {
    /// Puts `links` on those that the last trail is held in, as far as it was found with it.
    /// [`Joined::join`] has to follow.
    pub(crate) fn follow(&mut self, links: &mut Links) {
        self.same = self.found.beginning(links, Links::is).len();
        let held = links.on(self.held.first(self.same));
        self.found = std::mem::replace(links, held);
    }

    /// Puts `links` on those of the trail among `near` and the last one that begins alike for longest, if that
    /// is longer still.
    pub(crate) fn join<'l>(&mut self, links: &mut Links, near: impl Iterator<Item = &'l Links>) {
        let alike = |a: &Links, b: &Links| (a.len(), a.hash()) == (b.len(), b.hash());
        let near = near.map(|other| links.beginning(other, alike));
        let near = near.max_by_key(|beginning| beginning.len());
        let last = links.beginning(&self.held, alike);
        let best = near.filter(|b| b.len() > last.len()).unwrap_or(last);
        // (Two different trails can have one hash.)
        if best.len() > self.same && *links.first(best.len()) == *best {
            *links = links.on(best);
        }
        self.held = links.clone();
    }
}

/// A path: the node that it starts from, and its relationships.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Trail {
    pub(crate) start: u32,
    pub(crate) links: Links,
}

impl Trail {
    /// The path from the node `start` along `edges`, each of which has the node before it as an end.
    pub(crate) fn along(start: u32, edges: impl IntoIterator<Item = (u32, u32)>) -> Self {
        let (mut at, mut links) = (start, Links::default());
        for (tail, head) in edges {
            at = if tail == at { head } else { tail };
            links.push(at, (tail, head));
        }
        Trail { start, links }
    }

    /// The nodes in the order of travel.
    pub(crate) fn nodes(&self) -> Vec<u32> {
        let mut nodes: Vec<u32> = self.links.back().map(|link| link.node).collect();
        nodes.push(self.start);
        nodes.reverse();
        nodes
    }

    /// Its relationships as a list.
    pub(crate) fn edges(&self) -> Part {
        Part::new(self.links.clone(), 0)
    }
}

/// The relationships of a trail behind the first `from`: what a variable-length relationship takes of a
/// match.
#[derive(Clone, Debug)]
pub(crate) struct Part {
    links: Links,
    from: u32,
}

impl Part {
    /// `links` behind the first `from`, of which there are not fewer.
    pub(crate) fn new(links: Links, from: u32) -> Self {
        Part { links, from }
    }

    /// The trail along `hops`.
    pub(crate) fn along(hops: impl IntoIterator<Item = Hop>) -> Self {
        let mut links = Links::default();
        for (node, edge) in hops {
            links.push(node, edge);
        }
        Part { links, from: 0 }
    }

    pub(crate) fn len(&self) -> u32 {
        self.links.len() - self.from
    }

    /// The trail that it is a part of.
    pub(crate) fn whole(&self) -> &Links {
        &self.links
    }

    pub(crate) fn whole_mut(&mut self) -> &mut Links {
        &mut self.links
    }

    /// Whether both are the same links, not only equal ones.
    pub(crate) fn is(&self, other: &Self) -> bool {
        self.from == other.from && self.links.is(&other.links)
    }

    /// Where its last link is, if something else has that, too.
    pub(crate) fn shared_at(&self) -> Option<(usize, u32)> {
        let link = self.links.0.as_ref();
        let link = link.filter(|link| Arc::strong_count(link) > 1);
        link.map(|link| (Arc::as_ptr(link).addr(), self.from))
    }

    /// The links from the last to the first.
    pub(crate) fn back(&self) -> impl Iterator<Item = &Link> {
        self.links.back().take(self.len() as usize)
    }

    /// The relationships in the order of travel, each with the node that it leads to.
    pub(crate) fn hops(&self) -> Vec<Hop> {
        let mut hops: Vec<Hop> = self.back().map(|link| (link.node, link.edge)).collect();
        hops.reverse();
        hops
    }

    /// Relationship number `i`, which takes the logarithm of the length.
    pub(crate) fn get(&self, i: usize) -> Option<(u32, u32)> {
        let n = u32::try_from(i).ok().filter(|i| *i < self.len())? + 1;
        self.links.first(self.from + n).last().map(|link| link.edge)
    }

    /// The relationships from number `from` on and before `to`, of which there are not fewer.
    pub(crate) fn slice(&self, from: u32, to: u32) -> Part {
        let links = self.links.first(self.from + to);
        Part::new(links.clone(), self.from + from)
    }

    /// The first relationships in which two parts of the same length differ.
    fn first_difference(&self, other: &Self) -> Option<[(u32, u32); 2]> {
        if self.is(other) {
            return None;
        }
        let first = [self.get(0)?, other.get(0)?];
        if first[0] != first[1] {
            return Some(first);
        }
        if self.from == 0 && other.from == 0 {
            match self.links.first_difference(&other.links) {
                None => return None,
                Some((a, b)) if a.edge != b.edge => return Some([a.edge, b.edge]),
                // The same relationship to its other end, which a list does not tell.
                Some(_) => {}
            }
        }
        let mut found = None;
        for (a, b) in self.back().zip(other.back()) {
            if std::ptr::eq(a, b) {
                break;
            }
            if a.edge != b.edge {
                found = Some([a.edge, b.edge]);
            }
        }
        found
    }

    /// The order of two lists of relationships: that of the first ones that differ, or else the shorter
    /// one first.
    pub(crate) fn cmp_by(
        &self,
        other: &Self,
        order: impl FnOnce((u32, u32), (u32, u32)) -> Ordering,
    ) -> Ordering {
        let (n, m) = (self.len(), other.len());
        let both = n.min(m);
        let first = self.slice(0, both).first_difference(&other.slice(0, both));
        first.map_or(n.cmp(&m), |[a, b]| order(a, b))
    }
}

/// Lists of the same relationships are equal, whichever way an undirected one was followed.
impl PartialEq for Part {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.first_difference(other).is_none()
    }
}

/// Puts trails that were found as a whole on links, each on those of the one before as far as they are the
/// same.
#[derive(Default)]
pub(crate) struct Consecutive {
    hops: Vec<Hop>,
    links: Links,
}

impl Consecutive {
    /// `before`, which is the same every time, and `hops` behind it.
    pub(crate) fn next(&mut self, before: &Links, hops: &[Hop]) -> Links {
        let same = hops.iter().zip(&self.hops);
        let same = same.take_while(|(a, b)| a == b).count();
        if same == 0 {
            self.links = before.clone();
        } else {
            self.links = self.links.first(before.len() + same as u32).clone();
        }
        for &(node, edge) in &hops[same..] {
            self.links.push(node, edge);
        }
        self.hops.clear();
        self.hops.extend(hops);
        self.links.clone()
    }
}

#[cfg(test)]
pub(crate) mod probes {
    use std::cell::Cell;

    thread_local! {
        static LINKS: Cell<isize> = const { Cell::new(0) };
        static MADE: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn count(by: isize) {
        LINKS.set(LINKS.get() + by);
        MADE.set(MADE.get() + usize::from(by > 0));
    }

    /// The links that this thread made, also those that are gone.
    pub(crate) fn made() -> usize {
        MADE.get()
    }

    /// The links that this thread made and that are still there.
    pub(crate) fn links() -> isize {
        LINKS.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn along(nodes: &[u32]) -> Links {
        let mut links = Links::default();
        for w in nodes.windows(2) {
            links.push(w[1], (w[0], w[1]));
        }
        links
    }

    #[test]
    fn trails_are_compared_as_lists_of_their_relationships() {
        let mut all: Vec<Vec<u32>> = vec![vec![0]];
        for i in 0..200 {
            // Every trail goes on from an earlier one.
            let mut next = all[(i * 7) % all.len()].clone();
            next.extend((0..=i % 5).map(|k| (i * k % 3) as u32));
            all.push(next);
        }
        let links: Vec<Links> = all.iter().map(|nodes| along(nodes)).collect();
        for (a, x) in all.iter().zip(&links) {
            for n in 0..a.len() {
                assert_eq!(*x.first(n as u32), along(&a[..=n]));
            }
            for (b, y) in all.iter().zip(&links) {
                assert_eq!(x == y, a == b);
                assert_eq!(x.cmp_by(y, |l, m| l.node.cmp(&m.node)), a.cmp(b));
            }
        }
    }

    /// Lists with links in common, some of a relationship in both directions, are compared, read and cut
    /// like lists that are written out.
    #[test]
    fn parts_are_lists_of_their_relationships() {
        let mut state = 11u32;
        let mut below = |n: u32| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) % n
        };
        let mut trails = vec![(Vec::new(), Links::default())];
        for _ in 0..60 {
            let (mut edges, mut links) = trails[below(trails.len() as u32) as usize].clone();
            for _ in 0..=below(4) {
                let edge = (0, below(2));
                edges.push(edge);
                links.push(if below(4) == 0 { edge.0 } else { edge.1 }, edge);
            }
            trails.push((edges, links));
        }
        let mut parts = Vec::new();
        for (edges, links) in &trails {
            for from in [0, below(links.len() + 1), below(links.len() + 1)] {
                let part = Part::new(links.clone(), from);
                parts.push((&edges[from as usize..], part));
            }
        }
        for (a, x) in &parts {
            let edges: Vec<(u32, u32)> = x.hops().iter().map(|(_, edge)| *edge).collect();
            assert_eq!(edges, *a);
            for i in 0..=a.len() {
                assert_eq!(x.get(i), a.get(i).copied());
                let cut = x.slice(i as u32 / 2, i as u32);
                let cut: Vec<_> = cut.hops().iter().map(|(_, edge)| *edge).collect();
                assert_eq!(cut, a[i / 2..i]);
            }
            for (b, y) in &parts {
                assert_eq!(x == y, a == b, "{a:?} {b:?}");
                assert_eq!(x.cmp_by(y, |l, m| l.cmp(&m)), a.cmp(b), "{a:?} {b:?}");
            }
        }
    }

    /// Trails that were found one by one hold every beginning once, whatever comes in which order.
    #[test]
    fn joined_trails_have_each_beginning_once() {
        let mut state = 7u32;
        let mut below = |n: u32| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) % n
        };
        for round in 0..60 {
            let before = probes::links();
            // By their nodes, as in the state of a standing query.
            let mut held: std::collections::BTreeMap<Vec<u32>, Links> = Default::default();
            let mut joined = Joined::default();
            for _ in 0..80 {
                let mut nodes = match held.len() as u32 {
                    0 => vec![0],
                    n => held.keys().nth(below(n) as usize).unwrap().clone(),
                };
                nodes.truncate(1 + below(nodes.len() as u32) as usize);
                nodes.extend((0..=below(12)).map(|_| below(3)));
                // What one search finds shares its links, and what the next one finds has its own.
                let search = along(&nodes);
                for n in 2..=nodes.len() {
                    if below(3) == 0 {
                        continue;
                    }
                    let mut links = search.first(n as u32 - 1).clone();
                    joined.follow(&mut links);
                    let first = held.range(..=nodes[..n].to_vec()).next_back();
                    let second = held.range(nodes[..n].to_vec()..).next();
                    joined.join(&mut links, first.into_iter().chain(second).map(|(_, l)| l));
                    assert_eq!(links, along(&nodes[..n]));
                    held.insert(nodes[..n].to_vec(), links);
                }
                if below(4) == 0 {
                    joined = Joined::default();
                }
            }
            drop(joined);
            let beginnings: std::collections::BTreeSet<&[u32]> = held
                .keys()
                .flat_map(|nodes| (2..=nodes.len()).map(|n| &nodes[..n]))
                .collect();
            let links = probes::links() - before;
            assert_eq!(links, beginnings.len() as isize, "round {round}");
            drop(held);
            assert_eq!(probes::links(), before);
        }
    }

    #[test]
    fn a_long_trail_is_dropped_without_recursion() {
        let before = probes::links();
        let nodes: Vec<u32> = (0..300_000).collect();
        let long = along(&nodes);
        let shared = long.first(1_000).clone();
        drop(long);
        assert_eq!(probes::links() - before, 1_000);
        drop(shared);
        assert_eq!(probes::links(), before);
    }
}
