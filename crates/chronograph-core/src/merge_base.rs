//! What a merge applies ([`incoming`]): the changes of one version since the best common ancestors
//! that it has with another one.
//!
//! A version contains what its parents and the versions merged into them lead to
//! ([`crate::version::contained`]). The base of a merge is the version that both sides contain and
//! that contains every other such version. Without merges, that is the lowest common ancestor.
//!
//! Branches that have merged each other, neither with the other one's merge, have several best
//! common ancestors, none of which contains the others. Then every element (a node, the weight of
//! an edge, an attribute) has a base of its own: the value that a merge of these versions would give
//! it. Of two versions with different values, one that still has the value of *their* common history
//! is out of date, because the other one has changed it. If this leaves one value, it is the base.
//! If not, the versions have changed the element in different ways, and each side has decided on its
//! own what to make of it: the element has no base, and is a conflict if the sides differ.
//!
//! The simpler rule, that a side has changed nothing if it has the value of any of the ancestors, is
//! wrong where one side has undone a change: the value before the change is that of an ancestor, too,
//! and the undoing would get lost against another change without a conflict.
//!
//! # Work
//!
//! A merge looks only at the commits that one side alone contains, although the content of a merge
//! commit is known relative to its parent only and not relative to the version it merged. If none of
//! the commits that `v` has beyond `c` changes an element, it has the same value in both, provided
//! that the merges among them are [`VersionMeta::explained`]:
//!
//! * A commit that does not change it has the value of its parent. Where the parent contains `c`, go
//!   on there.
//! * A merge of `q` into `p` where only `q` contains `c` has the value of `p`. If that of `q` was
//!   another one, a commit that only `p` contains has changed it, because the merge is explained.
//!   `c` does not contain that commit, so it is among those looked at. Hence `q` has the same value.
//!
//! Merges that are not explained are rare, or come from a repository that something else has written.
//! With one of them among the commits, the values are compared along the parents instead, all the way
//! through the lowest common ancestor.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use crate::attrs::{Attrs, Value};
use crate::codec::put_value;
use crate::diff::{Composed, GraphDiff, Nets, assemble, compose_all, resolve_sides};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::multi::decode_record;
use crate::symbols::{Handle, NamesView};
use crate::version::{
    CommitDelta, VersionMeta, best_common, descendant_path, is_descendant, kept_beyond,
    paths_between, walk_back,
};

/// Pairs of versions that a merge compares at most to find the base of an element that the best
/// common ancestors do not agree on. Histories that need more do not come about by themselves.
const MAX_PAIRS: usize = 1 << 16;

/// A kind of elements, with the values that versions give them.
trait Kind {
    type Key: Clone + Eq + Hash;
    type Value: Clone + PartialEq;

    /// The changes of this kind in a composed path: `(before, after)`.
    fn composed(changes: &Composed) -> &HashMap<Self::Key, (Self::Value, Self::Value)>;
    /// The elements that a commit changes.
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Self::Key>;
    /// What a commit makes of one element: `(before, after)`.
    fn change(delta: &CommitDelta, key: &Self::Key) -> Option<(Self::Value, Self::Value)>;
    fn value(snapshot: &Snapshot, names: &NamesView, key: &Self::Key) -> Self::Value;
    /// Some order of the values that does not depend on the process.
    fn compare(a: &Self::Value, b: &Self::Value) -> Ordering;
}

struct Nodes;
struct Weights;
struct NodeAttrs;
struct EdgeAttrs;

impl Kind for Nodes {
    type Key = Handle;
    type Value = bool;

    fn composed(changes: &Composed) -> &HashMap<Handle, (bool, bool)> {
        &changes.nodes
    }
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Handle> {
        delta.nodes.iter().map(|c| c.node)
    }
    fn change(delta: &CommitDelta, key: &Handle) -> Option<(bool, bool)> {
        let i = delta.nodes.binary_search_by_key(key, |c| c.node).ok()?;
        Some((delta.nodes[i].before, delta.nodes[i].after))
    }
    fn value(snapshot: &Snapshot, _: &NamesView, key: &Handle) -> bool {
        snapshot.state().contains(*key)
    }
    fn compare(a: &bool, b: &bool) -> Ordering {
        a.cmp(b)
    }
}

impl Kind for Weights {
    type Key = (Handle, Handle);
    type Value = Option<u64>;

    fn composed(changes: &Composed) -> &HashMap<Self::Key, (Option<u64>, Option<u64>)> {
        &changes.edges
    }
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Self::Key> {
        delta.edges.iter().map(|c| (c.u, c.v))
    }
    fn change(delta: &CommitDelta, key: &Self::Key) -> Option<(Option<u64>, Option<u64>)> {
        let found = delta.edges.binary_search_by_key(key, |c| (c.u, c.v));
        let c = &delta.edges[found.ok()?];
        Some((c.before, c.after))
    }
    fn value(snapshot: &Snapshot, names: &NamesView, &(u, v): &Self::Key) -> Option<u64> {
        snapshot.state().edge_weight(u, v, names)
    }
    fn compare(a: &Option<u64>, b: &Option<u64>) -> Ordering {
        a.cmp(b)
    }
}

impl Kind for NodeAttrs {
    type Key = (Handle, Arc<str>);
    type Value = Option<Value>;

    fn composed(changes: &Composed) -> &HashMap<Self::Key, (Option<Value>, Option<Value>)> {
        &changes.node_attrs
    }
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Self::Key> {
        delta.node_attrs().iter().map(|c| (c.node, c.key.clone()))
    }
    fn change(
        delta: &CommitDelta,
        (node, key): &Self::Key,
    ) -> Option<(Option<Value>, Option<Value>)> {
        let changes = delta.node_attrs();
        let found = changes.binary_search_by(|c| (c.node, &*c.key).cmp(&(*node, &**key)));
        let c = &changes[found.ok()?];
        Some((c.before.clone(), c.after.clone()))
    }
    fn value(snapshot: &Snapshot, _: &NamesView, (node, key): &Self::Key) -> Option<Value> {
        let attrs = snapshot.state().node_attr_map(*node)?;
        attrs.get(&**key).cloned()
    }
    fn compare(a: &Option<Value>, b: &Option<Value>) -> Ordering {
        encoded(a).cmp(&encoded(b))
    }
}

impl Kind for EdgeAttrs {
    type Key = ((Handle, Handle), Arc<str>);
    type Value = Option<Value>;

    fn composed(changes: &Composed) -> &HashMap<Self::Key, (Option<Value>, Option<Value>)> {
        &changes.edge_attrs
    }
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Self::Key> {
        let changes = delta.edge_attrs().iter();
        changes.map(|c| ((c.u, c.v), c.key.clone()))
    }
    fn change(
        delta: &CommitDelta,
        ((u, v), key): &Self::Key,
    ) -> Option<(Option<Value>, Option<Value>)> {
        let changes = delta.edge_attrs();
        let found = changes.binary_search_by(|c| (c.u, c.v, &*c.key).cmp(&(*u, *v, &**key)));
        let c = &changes[found.ok()?];
        Some((c.before.clone(), c.after.clone()))
    }
    fn value(snapshot: &Snapshot, _: &NamesView, (edge, key): &Self::Key) -> Option<Value> {
        let attrs = snapshot.state().edge_attr_map(*edge)?;
        attrs.get(&**key).cloned()
    }
    fn compare(a: &Option<Value>, b: &Option<Value>) -> Ordering {
        encoded(a).cmp(&encoded(b))
    }
}

/// The canonical encoding of a value, empty if there is none.
fn encoded(value: &Option<Value>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(value) = value {
        put_value(&mut out, value);
    }
    out
}

/// What a merge of one version into another applies.
pub(crate) struct Incoming {
    pub(crate) changes: GraphDiff,
    /// Whether the merge will be [`VersionMeta::explained`].
    pub(crate) explained: bool,
}

/// The changes that a merge of `theirs` into `ours` applies to `ours`. Applied with the three-way
/// rule, they give the merged content, or the conflicts of the merge.
///
/// A merge that is made again on another version has a second history on this side: `also` is the
/// version it was made on first. The commits up to there were made again as well, so what they had
/// seen of `theirs` counts as known.
///
/// `UnrelatedLineage` without a common ancestor.
pub(crate) fn incoming(
    ours: &Snapshot,
    also: Option<&Arc<VersionMeta>>,
    theirs: &Snapshot,
) -> Result<Incoming> {
    if !ours.same_lineage(theirs) {
        return Err(Error::UnrelatedLineage);
    }
    let heads: Vec<_> = [Some(&ours.inner.meta), also]
        .into_iter()
        .flatten()
        .collect();
    let best = best_common(&heads, &theirs.inner.meta);
    let sides = Sides {
        ours,
        theirs,
        names: theirs.names(),
    };
    let seqs = |best: &[&Arc<VersionMeta>]| best.iter().map(|v| v.seq).collect::<Vec<_>>();
    let as_recorded =
        also.is_none() || seqs(&best) == seqs(&best_common(&heads[..1], &theirs.inner.meta));
    let since: Vec<Since<'_>> = best.iter().map(|b| sides.since(b)).collect();
    let (mut nets, explained, composed) = match &since[..] {
        [] => return Err(Error::UnrelatedLineage),
        [since] => (
            Nets {
                nodes: sides.differing::<Nodes>(since),
                edges: sides.differing::<Weights>(since),
                node_attrs: sides.differing::<NodeAttrs>(since),
                edge_attrs: sides.differing::<EdgeAttrs>(since),
            },
            true,
            matches!(since, Since::Composed(..)),
        ),
        _ => {
            let mut crossing = Crossing::new(&sides, &best, &since);
            let nets = Nets {
                nodes: crossing.settle::<Nodes>()?,
                edges: if theirs.is_multigraph() {
                    Vec::new()
                } else {
                    crossing.settle::<Weights>()?
                },
                node_attrs: crossing.settle::<NodeAttrs>()?,
                edge_attrs: crossing.settle::<EdgeAttrs>()?,
            };
            (nets, crossing.explained, false)
        }
    };
    if theirs.is_multigraph() && !composed {
        nets.edges = projected(theirs, &nets.edge_attrs);
    }
    Ok(Incoming {
        changes: assemble(theirs, nets),
        explained: explained && as_recorded,
    })
}

/// The two versions of a merge.
struct Sides<'a> {
    ours: &'a Snapshot,
    theirs: &'a Snapshot,
    names: NamesView,
}

/// What separates `theirs` from a version that it contains.
enum Since<'a> {
    /// The commits that lead to the version and to `theirs` from a common ancestor.
    Composed(Composed, Composed),
    /// The commits that `theirs` contains and the version does not, and the values of the version.
    Commits(Vec<&'a Arc<VersionMeta>>, View<'a>),
}

/// The values of a version, read from a snapshot and the commits that lead to both of them from a
/// common ancestor.
struct View<'a> {
    snapshot: &'a Snapshot,
    to_snapshot: Composed,
    to_version: Composed,
}

impl View<'_> {
    fn value<K: Kind>(&self, names: &NamesView, key: &K::Key) -> K::Value {
        if let Some((_, after)) = K::composed(&self.to_version).get(key) {
            after.clone()
        } else if let Some((before, _)) = K::composed(&self.to_snapshot).get(key) {
            before.clone()
        } else {
            K::value(self.snapshot, names, key)
        }
    }
}

impl<'a> Sides<'a> {
    fn since(&self, base: &'a Arc<VersionMeta>) -> Since<'a> {
        const RELATED: &str = "versions with a common history share a root";
        let theirs = &self.theirs.inner.meta;
        if let Some(path) = descendant_path(base, theirs) {
            return Since::Composed(Composed::default(), compose_all(&path));
        }
        let commits = kept_beyond(theirs, base);
        if commits.iter().any(|v| v.merged.is_some() && !v.explained) {
            let (to_base, to_theirs) = paths_between(base, theirs).expect(RELATED);
            return Since::Composed(compose_all(&to_base), compose_all(&to_theirs));
        }
        let snapshot = nearer(base, [self.ours, self.theirs]);
        let (to_snapshot, to_version) = paths_between(snapshot.meta(), base).expect(RELATED);
        let view = View {
            snapshot,
            to_snapshot: compose_all(&to_snapshot),
            to_version: compose_all(&to_version),
        };
        Since::Commits(commits, view)
    }

    /// The elements with another value in `theirs` than in the version that `since` leads from:
    /// `(element, value there, value in theirs)`.
    fn differing<K: Kind>(&self, since: &Since<'_>) -> Vec<(K::Key, K::Value, K::Value)> {
        match since {
            Since::Composed(to_base, to_theirs) => {
                resolve_sides(K::composed(to_base), K::composed(to_theirs))
            }
            Since::Commits(commits, base) => {
                let mut seen = HashSet::new();
                let keys = commits.iter().flat_map(|v| K::keys(&v.delta));
                let new = keys.filter(|key| seen.insert(key.clone()));
                let values = new.map(|key| {
                    let before = base.value::<K>(&self.names, &key);
                    let after = K::value(self.theirs, &self.names, &key);
                    (key, before, after)
                });
                values
                    .filter(|(_, before, after)| before != after)
                    .collect()
            }
        }
    }
}

/// The one of two snapshots whose line of parents meets that of `version` first.
fn nearer<'a>(version: &VersionMeta, [a, b]: [&'a Snapshot; 2]) -> &'a Snapshot {
    let (mut x, mut y, mut z) = (version, a.meta(), b.meta());
    loop {
        if std::ptr::eq(x, y) {
            return a;
        }
        if std::ptr::eq(x, z) {
            return b;
        }
        let newest = if x.seq > y.seq && x.seq > z.seq {
            &mut x
        } else if y.seq >= z.seq {
            &mut y
        } else {
            &mut z
        };
        match newest.parent.as_deref() {
            Some(parent) => *newest = parent,
            None => return a,
        }
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
    }
}

/// The changes of the projected edges of a multigraph that follow from those of its records:
/// `before` and `after` are the smallest weights of the parallel edges of a pair.
fn projected(
    theirs: &Snapshot,
    records: &[(<EdgeAttrs as Kind>::Key, Option<Value>, Option<Value>)],
) -> Vec<((Handle, Handle), Option<u64>, Option<u64>)> {
    let weight = |record: &Value| decode_record(record).map(|(weight, _)| weight);
    let mut pairs: HashMap<(Handle, Handle), HashMap<&str, Option<u64>>> = HashMap::new();
    for ((pair, key), before, _) in records {
        let before = before.as_ref().and_then(weight);
        pairs.entry(*pair).or_default().insert(key, before);
    }
    let edges = pairs.into_iter().map(|(pair, changed)| {
        let now: &Attrs = &theirs
            .state()
            .edge_attr_map(pair)
            .cloned()
            .unwrap_or_default();
        let same = now.iter().filter(|(key, _)| !changed.contains_key(&***key));
        let same = same.filter_map(|(_, record)| weight(record));
        let before = same.chain(changed.values().copied().flatten()).min();
        (pair, before, now.values().filter_map(weight).min())
    });
    edges.filter(|(_, before, after)| before != after).collect()
}

/// The best common ancestors of a merge, where there are several.
struct Crossing<'s, 'a> {
    sides: &'s Sides<'a>,
    best: &'s [&'a Arc<VersionMeta>],
    since: &'s [Since<'a>],
    /// The best common ancestors of two versions.
    pairs: HashMap<(u64, u64), Vec<&'a Arc<VersionMeta>>>,
    explained: bool,
}

/// Versions with the values that one element has there, newest first.
type Tips<'a, V> = Vec<(&'a Arc<VersionMeta>, V)>;

impl<'s, 'a> Crossing<'s, 'a> {
    fn new(sides: &'s Sides<'a>, best: &'s [&'a Arc<VersionMeta>], since: &'s [Since<'a>]) -> Self {
        Crossing {
            sides,
            best,
            since,
            pairs: HashMap::new(),
            explained: true,
        }
    }

    /// The elements that `theirs` has changed since the base that each of them has, as
    /// `(element, base, value in theirs)`. An element without a base is among them if the sides
    /// differ, with a value for its base that neither side has, so that it is a conflict.
    fn settle<K: Kind>(&mut self) -> Result<Vec<(K::Key, K::Value, K::Value)>> {
        let Sides {
            ours,
            theirs,
            names,
        } = self.sides;
        // The elements that have another value in one of the ancestors than in `theirs`.
        let mut there: HashMap<K::Key, Vec<Option<K::Value>>> = HashMap::new();
        for (i, since) in self.since.iter().enumerate() {
            for (key, before, _) in self.sides.differing::<K>(since) {
                let values = there.entry(key);
                values.or_insert_with(|| vec![None; self.best.len()])[i] = Some(before);
            }
        }
        let mut changes = Vec::new();
        for (key, values) in there {
            let after = K::value(theirs, names, &key);
            let values = values
                .into_iter()
                .map(|v| v.unwrap_or_else(|| after.clone()));
            let tips: Tips<'_, K::Value> = self.best.iter().copied().zip(values).collect();
            let mut dispute = Dispute::<K> {
                key: &key,
                pairs: &mut self.pairs,
                decided: HashMap::new(),
            };
            let before = match dispute.base(tips.clone())? {
                Some(base) => Some(base).filter(|base| *base != after),
                None => {
                    let now = K::value(ours, names, &key);
                    let origin = dispute.origin(&tips, [&now, &after]);
                    // Only a node can be without one, because it has two values: it is there or not.
                    // It stays, whichever side has it.
                    self.explained &= origin.is_some();
                    let stays = K::compare(&after, &now).is_gt().then_some(now.clone());
                    origin.or(stays).filter(|_| now != after)
                }
            };
            if let Some(before) = before {
                changes.push((key, before, after));
            }
        }
        self.explained = self.explained && self.explains::<K>(&changes);
        Ok(changes)
    }

    /// Whether commits explain the values that `ours` keeps against `theirs`: those that `theirs`
    /// has not changed since their base. If only some of the ancestors contain a commit that has
    /// changed such an element, `ours` can have its value without a change of its own.
    fn explains<K: Kind>(&self, changes: &[(K::Key, K::Value, K::Value)]) -> bool {
        let Sides {
            ours,
            theirs,
            names,
        } = self.sides;
        let taken: HashSet<&K::Key> = changes.iter().map(|(key, ..)| key).collect();
        let mut own: Option<HashSet<K::Key>> = None;
        for a in self.best {
            for b in self.best {
                let only_a = kept_beyond(a, b);
                for key in only_a.iter().flat_map(|v| K::keys(&v.delta)) {
                    if taken.contains(&key)
                        || K::value(ours, names, &key) == K::value(theirs, names, &key)
                    {
                        continue;
                    }
                    let own = own.get_or_insert_with(|| {
                        let commits = kept_beyond(&ours.inner.meta, &theirs.inner.meta);
                        let keys = commits.iter().flat_map(|v| K::keys(&v.delta));
                        keys.collect()
                    });
                    if !own.contains(&key) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

/// The search for the base of one element on whose value the best common ancestors disagree.
struct Dispute<'p, 'a, K: Kind> {
    key: &'p K::Key,
    pairs: &'p mut HashMap<(u64, u64), Vec<&'a Arc<VersionMeta>>>,
    /// Of two versions with different values: their best common ancestors, and the base that the
    /// element has there.
    decided: HashMap<(u64, u64), Decided<'a, K::Value>>,
}

type Decided<'a, V> = (Tips<'a, V>, Option<V>);

impl<'a, K: Kind> Dispute<'_, 'a, K> {
    /// The value that a merge of `tips` gives the element, `None` if it would be a conflict. Goes
    /// back through the ancestors of the ancestors for as long as they disagree, on a stack of its
    /// own.
    fn base(&mut self, tips: Tips<'a, K::Value>) -> Result<Option<K::Value>> {
        // What is to be decided, each entry for the pair of versions that it is the base of.
        let mut open = vec![(None, tips)];
        loop {
            let (_, tips) = open.last().expect("the first entry leaves last");
            let undecided = differing_pairs(tips).find(|p| !self.decided.contains_key(&seqs(*p)));
            if let Some((u, v)) = undecided {
                let pair = seqs((u, v));
                let below = self.below(u, v)?;
                if below.iter().all(|(_, value)| *value == below[0].1) {
                    let value = below[0].1.clone();
                    self.decided.insert(pair, (below, Some(value)));
                } else {
                    open.push((Some(pair), below));
                }
                continue;
            }
            let value = self.merged(tips);
            let (pair, tips) = open.pop().expect("the first entry leaves last");
            match pair {
                Some(pair) => self.decided.insert(pair, (tips, value)),
                None => return Ok(value),
            };
        }
    }

    /// The best common ancestors of two versions, with the values of the element there.
    fn below(
        &mut self,
        u: &(&'a Arc<VersionMeta>, K::Value),
        v: &(&'a Arc<VersionMeta>, K::Value),
    ) -> Result<Tips<'a, K::Value>> {
        let pair = seqs((u, v));
        if !self.pairs.contains_key(&pair) {
            if self.pairs.len() == MAX_PAIRS {
                return Err(Error::LimitExceeded(format!(
                    "the versions have merged each other too often to find the base of a merge: \
                     more than {MAX_PAIRS} pairs of common ancestors would have to be compared"
                )));
            }
            self.pairs.insert(pair, best_common(&[u.0], v.0));
        }
        let best = self.pairs[&pair].iter();
        let value = |c: &Arc<VersionMeta>| {
            let (from, value) = if is_descendant(c, u.0) { u } else { v };
            carried::<K>(from, value, c, self.key)
        };
        Ok(best.map(|&c| (c, value(c))).collect())
    }

    /// The value of those of `tips` that are up to date, if it is one. All pairs are decided.
    fn merged(&self, tips: &Tips<'a, K::Value>) -> Option<K::Value> {
        let mut outdated = HashSet::new();
        for (u, v) in differing_pairs(tips) {
            let (_, base) = &self.decided[&seqs((u, v))];
            for tip in [u, v] {
                if base.as_ref() == Some(&tip.1) {
                    outdated.insert(tip.0.seq);
                }
            }
        }
        let mut current = tips.iter().filter(|(v, _)| !outdated.contains(&v.seq));
        let (_, value) = current.next()?;
        current.all(|(_, v)| v == value).then(|| value.clone())
    }

    /// For an element without a base: a value that it had in the common history and has on neither
    /// side `now`, from as near as possible. First the values that the versions started from, then
    /// their own, then the same for their ancestors.
    fn origin(&self, tips: &Tips<'a, K::Value>, now: [&K::Value; 2]) -> Option<K::Value> {
        let mut level = vec![tips];
        let mut seen = HashSet::new();
        while !level.is_empty() {
            let (mut bases, mut below) = (Vec::new(), Vec::new());
            for pair in level.iter().flat_map(|tips| differing_pairs(tips)) {
                let (ancestors, base) = &self.decided[&seqs(pair)];
                match base {
                    Some(base) => bases.push(base),
                    None if seen.insert(seqs(pair)) => below.push(ancestors),
                    None => {}
                }
            }
            let own = level.iter().flat_map(|tips| tips.iter().map(|(_, v)| v));
            for values in [bases, own.collect()] {
                let other = values.into_iter().filter(|v| !now.contains(v));
                if let Some(value) = other.min_by(|a, b| K::compare(a, b)) {
                    return Some(value.clone());
                }
            }
            level = below;
        }
        None
    }
}

/// The pairs of `tips` with different values.
fn differing_pairs<'t, 'a, V: PartialEq>(
    tips: &'t Tips<'a, V>,
) -> impl Iterator<Item = (&'t (&'a Arc<VersionMeta>, V), &'t (&'a Arc<VersionMeta>, V))> {
    let pairs = tips.iter().enumerate();
    let pairs = pairs.flat_map(|(i, u)| tips[i + 1..].iter().map(move |v| (u, v)));
    pairs.filter(|(u, v)| u.1 != v.1)
}

fn seqs<V>((u, v): (&(&Arc<VersionMeta>, V), &(&Arc<VersionMeta>, V))) -> (u64, u64) {
    (u.0.seq, v.0.seq)
}

/// The value of an element at `to`, given the one at `from`, along the parents of the two.
fn carried<K: Kind>(
    from: &VersionMeta,
    value: &K::Value,
    to: &VersionMeta,
    key: &K::Key,
) -> K::Value {
    let (mut back, mut last) = (value.clone(), None);
    walk_back(from, to, |of_from, version| {
        let change = K::change(&version.delta, key);
        if of_from {
            back = change.map_or_else(|| back.clone(), |(before, _)| before);
        } else if last.is_none() {
            last = change.map(|(_, after)| after);
        }
    })
    .expect("versions with a common history share a root");
    last.unwrap_or(back)
}

#[cfg(test)]
mod tests;
