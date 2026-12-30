//! Trails that share their beginnings: each relationship is a link to those before it.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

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

/// A path: the node that it starts from, and its relationships.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Trail {
    pub(crate) start: u32,
    pub(crate) links: Links,
}

impl Trail {
    /// The nodes in the order of travel.
    pub(crate) fn nodes(&self) -> Vec<u32> {
        let mut nodes: Vec<u32> = self.links.back().map(|link| link.node).collect();
        nodes.push(self.start);
        nodes.reverse();
        nodes
    }

    /// The edges between each node and the next.
    pub(crate) fn edges(&self) -> Vec<(u32, u32)> {
        let mut edges: Vec<_> = self.links.back().map(|link| link.edge).collect();
        edges.reverse();
        edges
    }
}

/// Makes paths one after the other, each of which shares its beginning with the one before.
#[derive(Default)]
pub(crate) struct Paths {
    start: u32,
    edges: Vec<(u32, u32)>,
    links: Links,
}

impl Paths {
    /// The path from the node `start` along `edges`, each of which has the node before it as an end.
    pub(crate) fn path(&mut self, start: u32, edges: Vec<(u32, u32)>) -> Trail {
        let same = if start == self.start {
            let pairs = edges.iter().zip(&self.edges);
            pairs.take_while(|(a, b)| a == b).count()
        } else {
            0
        };
        self.links = self.links.first(same as u32).clone();
        let mut at = self.links.0.as_ref().map_or(start, |link| link.node);
        for &(tail, head) in &edges[same..] {
            at = if tail == at { head } else { tail };
            self.links.push(at, (tail, head));
        }
        (self.start, self.edges) = (start, edges);
        Trail {
            start,
            links: self.links.clone(),
        }
    }
}

#[cfg(test)]
pub(crate) mod probes {
    use std::cell::Cell;

    thread_local! {
        static LINKS: Cell<isize> = const { Cell::new(0) };
    }

    pub(super) fn count(by: isize) {
        LINKS.set(LINKS.get() + by);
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
