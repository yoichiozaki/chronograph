//! Indexes of node labels, attribute values and relationship types, for the lookups of the query
//! language.
//!
//! An [`Index`] has one entry `(value, node)` for every label of a node, or for its value of one
//! attribute, in a persistent B+ tree ordered by value and then by node ID. The nodes with one
//! value are therefore a run of entries in ID order, the order in which a query goes through
//! nodes, and a range of values is a run too. The position of a run is found in `O(log n)`, and
//! with it the number of its entries.
//!
//! Values that a query considers equal compare as equal here (`1` and `1.0`). The converse does not
//! hold (NaN equals nothing, nor does a list with a null in it), so a run holds every node that a
//! condition accepts, and perhaps others: whoever reads it still checks each node.
//!
//! The index of types has an entry `(type, first node, second node)` for every edge whose attribute
//! `type` is a string, the nodes as in the key of its attributes. (The attributes of an edge of a
//! multigraph are its parallel edges, so none has a type.)
//!
//! **Versions.** Nobody has to create an index. The first statement that can use one builds it, in
//! one pass over the attributes and a sort. From there it follows the versions:
//!
//! * A workspace keeps the indexes it has up to date with every write (`Graph::write_node_attrs`,
//!   `Graph::write_edge_attrs_of`), and its commits and their branches share them.
//! * A snapshot without an index takes one of an ancestor, from the few that the lineage keeps at
//!   hand ([`Recent`]), and applies the changes of the commits between them. It builds a new one
//!   if there is none or if the changes are many.
//!
//! An index only moves *forward*, to descendants of the version it was built on. Its tree may
//! still name nodes that are gone (as separators between its nodes), and a node handle is sure to
//! keep its ID only in the history of a version that has used it: a failed transaction or request
//! gives the handles it took to other IDs (see `symbols`).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use crate::attrs::{Attrs, Value, node_labels};
use crate::cancel::{self, Ticker};
use crate::graph::GraphState;
use crate::pmap::{Iter, PMap};
use crate::query::{cmp_values, value_prefix};
use crate::symbols::{Handle, NamesView};
use crate::version::{CommitDelta, Lineage, VersionMeta};

/// What an index finds nodes by, or edges.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    /// Their labels, as the query language understands them (attributes `label` and `labels`).
    Label,
    /// Their value of an attribute.
    Attr(Arc<str>),
    /// The types of edges.
    Type,
}

/// A node, with a zero, or the key of the attributes of an edge.
type Place = (Handle, Handle);

impl Kind {
    /// Whether the index is one of edges.
    fn of_edges(&self) -> bool {
        matches!(self, Kind::Type)
    }

    /// Whether the entries of a node, or of an edge, depend on its attribute `key`.
    fn reads(&self, key: &str) -> bool {
        match self {
            Kind::Label => key == "label" || key == "labels",
            Kind::Attr(own) => **own == *key,
            Kind::Type => key == "type",
        }
    }

    /// The attributes of what is at `place`.
    fn attrs<'s>(&self, state: &'s GraphState, place: Place) -> Option<&'s Arc<Attrs>> {
        match self.of_edges() {
            true => state.edge_attr_map(place),
            false => state.node_attr_map(place.0),
        }
    }

    /// The values under which the index has a node, or an edge, whose attributes are `get`.
    fn values<'v>(&self, get: impl Fn(&str) -> Option<&'v Value>) -> Vec<Value> {
        match self {
            Kind::Label => node_labels(get("label"), get("labels"))
                .into_iter()
                .map(Value::Str)
                .collect(),
            Kind::Attr(key) => get(key).cloned().into_iter().collect(),
            Kind::Type => {
                let name = get("type").filter(|v| matches!(v, Value::Str(_)));
                name.cloned().into_iter().collect()
            }
        }
    }
}

/// A value and the place that has it.
type Entry = (Value, u32, u32);

/// The order of entries: by value, then by `nodes`, the ID order of (first) nodes.
fn compare(a: &Entry, b: &Entry, nodes: &impl Fn(u32, u32) -> Ordering) -> Ordering {
    cmp_values(&a.0, &b.0).then_with(|| {
        if a.1 == b.1 {
            a.2.cmp(&b.2)
        } else {
            nodes(a.1, b.1)
        }
    })
}

/// The entries of one kind for one version (see the module documentation). Cloning is `O(1)`.
#[derive(Clone)]
pub(crate) struct Index {
    tree: PMap<Entry, ()>,
}

impl Index {
    /// Follows a change of the values at `place`.
    fn change(
        &mut self,
        (first, second): Place,
        old: &[Value],
        new: &[Value],
        nodes: &impl Fn(u32, u32) -> Ordering,
    ) {
        let order = |a: &Entry, b: &Entry| compare(a, b, nodes);
        let mut copies = 0;
        for v in old.iter().filter(|v| !new.contains(v)) {
            let entry = (v.clone(), first, second);
            let gone = self.tree.remove(&entry, &order, &mut copies);
            debug_assert!(
                gone.is_some(),
                "the index lacks a value of {first}, {second}"
            );
        }
        for v in new.iter().filter(|v| !old.contains(v)) {
            let entry = (v.clone(), first, second);
            self.tree.insert(entry, (), &order, &mut copies);
        }
    }

    /// The run of entries behind all those whose values are `before` it, and with none that is
    /// not `within`. Both must hold up to some point of the order of values and not behind it.
    pub(crate) fn run(
        &self,
        before: impl Fn(&Value) -> bool,
        within: impl Fn(&Value) -> bool,
    ) -> Range<usize> {
        let start = self.tree.partition_point(&|e: &Entry| before(&e.0));
        let end = self.tree.partition_point(&|e: &Entry| within(&e.0));
        start..end.max(start)
    }

    /// The run of the nodes whose value compares as equal to `value`: in ID order.
    pub(crate) fn equal(&self, value: &Value) -> Range<usize> {
        self.run(
            |v| cmp_values(v, value) == Ordering::Less,
            |v| cmp_values(v, value) != Ordering::Greater,
        )
    }

    /// The nodes of a run, by value and then by ID.
    pub(crate) fn nodes(&self, run: Range<usize>) -> Nodes<'_> {
        Nodes(self.tree.iter_from(run.start).take(run.len()))
    }

    /// The edges of a run of the index of types.
    pub(crate) fn edges(&self, run: Range<usize>) -> impl Iterator<Item = (u32, u32)> {
        let entries = self.tree.iter_from(run.start).take(run.len());
        entries.map(|((_, first, second), ())| (*first, *second))
    }
}

/// The nodes of a run of an index (see [`Index::nodes`]).
pub(crate) struct Nodes<'a>(std::iter::Take<Iter<'a, Entry, ()>>);

impl Iterator for Nodes<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        self.0.next().map(|((_, node, _), ())| *node)
    }
}

/// The indexes that a version or a workspace has. Cloning is `O(1)`.
#[derive(Clone, Default)]
pub(crate) struct Lookups(Option<Arc<Vec<(Kind, Index)>>>);

impl Lookups {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub(crate) fn get(&self, kind: &Kind) -> Option<&Index> {
        let mut all = self.0.iter().flat_map(|all| all.iter());
        all.find(|(k, _)| k == kind).map(|(_, index)| index)
    }

    pub(crate) fn has_all(&self, kinds: &[Kind]) -> bool {
        kinds.iter().all(|k| self.get(k).is_some())
    }

    /// Those of `kinds`.
    pub(crate) fn only(&self, kinds: &[Kind]) -> Lookups {
        let mut out = Lookups::default();
        for kind in kinds {
            if let Some(index) = self.get(kind) {
                out.add(kind, index.clone());
            }
        }
        out
    }

    /// Adds the indexes of `other`, for the same content, that are missing here.
    pub(crate) fn join(&mut self, other: &Lookups) {
        for (kind, index) in other.0.iter().flat_map(|all| all.iter()) {
            self.add(kind, index.clone());
        }
    }

    /// Adds an index, unless there is one of its kind.
    fn add(&mut self, kind: &Kind, index: Index) {
        if self.get(kind).is_none() {
            Arc::make_mut(self.0.get_or_insert_default()).push((kind.clone(), index));
        }
    }

    /// Those of `kinds` that are missing, each once.
    fn missing<'k>(&self, kinds: &'k [Kind]) -> Vec<&'k Kind> {
        let mut out: Vec<&Kind> = kinds.iter().filter(|k| self.get(k).is_none()).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether there is an index of edges.
    pub(crate) fn of_edges(&self) -> bool {
        self.get(&Kind::Type).is_some()
    }

    /// Follows a change of the attributes of `node`, whose place among the others is given by
    /// `nodes`.
    pub(crate) fn change(
        &mut self,
        node: u32,
        old: Option<&Attrs>,
        new: Option<&Attrs>,
        nodes: &impl Fn(u32, u32) -> Ordering,
    ) {
        self.change_at((node, 0), false, old, new, nodes);
    }

    /// The same for an edge, given the key of its attributes.
    pub(crate) fn change_edge(
        &mut self,
        edge: (u32, u32),
        old: Option<&Attrs>,
        new: Option<&Attrs>,
        nodes: &impl Fn(u32, u32) -> Ordering,
    ) {
        self.change_at(edge, true, old, new, nodes);
    }

    fn change_at(
        &mut self,
        place: Place,
        edge: bool,
        old: Option<&Attrs>,
        new: Option<&Attrs>,
        nodes: &impl Fn(u32, u32) -> Ordering,
    ) {
        let Some(all) = &mut self.0 else { return };
        let values =
            |kind: &Kind, attrs: Option<&Attrs>| kind.values(|key| attrs.and_then(|m| m.get(key)));
        let differs =
            |kind: &Kind| kind.of_edges() == edge && values(kind, old) != values(kind, new);
        if !all.iter().any(|(kind, _)| differs(kind)) {
            return;
        }
        for (kind, index) in Arc::make_mut(all) {
            if kind.of_edges() == edge {
                index.change(place, &values(kind, old), &values(kind, new), nodes);
            }
        }
    }

    /// Checks that the indexes have what the attributes of `state` say, in the right order.
    #[cfg(test)]
    pub(crate) fn verify(&self, state: &GraphState, lineage: &Lineage) {
        let names = lineage.symbols.view();
        let nodes = |a: u32, b: u32| names.get(a).cmp(names.get(b));
        for (kind, index) in self.0.iter().flat_map(|all| all.iter()) {
            let mut expected: Vec<Entry> = Vec::new();
            for h in state.sorted_nodes(&lineage.symbols, &names) {
                let places: Vec<Place> = match kind.of_edges() {
                    true => {
                        let edges = state.edge_attr_bucket(h).into_iter().flat_map(|b| b.iter());
                        edges.map(|(second, _)| (h, *second)).collect()
                    }
                    false => vec![(h, 0)],
                };
                for place in places {
                    let attrs = kind.attrs(state, place);
                    let values = kind.values(|key| attrs.and_then(|m| m.get(key)));
                    expected.extend(values.into_iter().map(|v| (v, place.0, place.1)));
                }
            }
            expected.sort_by(|a, b| cmp_values(&a.0, &b.0));
            let entries: Vec<Entry> = index.tree.iter().map(|(e, ())| e.clone()).collect();
            assert_eq!(entries, expected, "the index of {kind:?}");
            index
                .tree
                .check(&|a: &Entry, b: &Entry| compare(a, b, &nodes));
        }
    }
}

/// The former values of attributes of a node or an edge, by key: `None` for one that was not set.
type Former = Vec<(Arc<str>, Option<Value>)>;

/// The values that attributes had in an older version, where they may differ from a newer one.
#[derive(Default)]
struct Before(BTreeMap<Place, Former>);

impl Before {
    /// Notes the value that an attribute had before a change, unless an earlier change of it is
    /// noted. Changes come oldest first.
    fn note(&mut self, place: Place, key: &Arc<str>, value: &Option<Value>) {
        let known = self.0.entry(place).or_default();
        if known.iter().all(|(k, _)| k != key) {
            known.push((key.clone(), value.clone()));
        }
    }

    fn get(&self, place: Place, key: &str) -> Option<Option<&Value>> {
        let known = self.0.get(&place)?;
        let (_, value) = known.iter().find(|(k, _)| **k == *key)?;
        Some(value.as_ref())
    }
}

/// The attributes of a version: those of `state`, except for the values in `before`.
struct Content<'a> {
    state: &'a GraphState,
    before: &'a Before,
}

impl Content<'_> {
    fn values(&self, kind: &Kind, place: Place) -> Vec<Value> {
        let attrs = kind.attrs(self.state, place);
        kind.values(|key| match self.before.get(place, key) {
            Some(value) => value,
            None => attrs.and_then(|m| m.get(key)),
        })
    }

    /// The most changes by which an index moves to this version: each costs about eight times as
    /// much as a node, or an edge, costs in a build.
    fn limit(&self, kind: &Kind) -> usize {
        let places = match kind.of_edges() {
            true => self.state.edge_count,
            false => self.state.node_attrs.len(),
        };
        places / 8 + 64
    }

    /// The index of `kind`, built in one pass and a sort. `O(n log n)` for the `n` nodes, or edges,
    /// that have attributes.
    /// Whether it may leave the order of the nodes with the lineage is `keep`.
    fn build(&self, kind: &Kind, lineage: &Lineage, keep: bool) -> Index {
        let ticker = Ticker::new();
        #[cfg(test)]
        probes::count(&probes::BUILT);
        let mut entries: Vec<(u64, Entry)> = Vec::new();
        let mut add = |place: Place, values: Vec<Value>| {
            for v in values {
                entries.push((value_prefix(&v), (v, place.0, place.1)));
            }
        };
        let mut read = |place: Place, attrs: Option<&Attrs>| {
            ticker.tick();
            if !self.before.0.contains_key(&place) {
                add(place, kind.values(|key| attrs?.get(key)));
            }
        };
        if kind.of_edges() {
            for (h, bucket) in self.state.edge_attrs.iter() {
                for (second, attrs) in bucket.iter().flat_map(|b| b.iter()) {
                    read((h as Handle, *second), Some(attrs));
                }
            }
        } else {
            for (h, attrs) in self.state.node_attrs.iter() {
                read((h as Handle, 0), attrs.as_deref());
            }
        }
        for &place in self.before.0.keys() {
            ticker.tick();
            add(place, self.values(kind, place));
        }
        let names = lineage.symbols.view();
        let ranks = self.state.ranks(&lineage.symbols, keep);
        let nodes = |x: u32, y: u32| match &ranks {
            // (A node that is gone from `state` may have no rank there.)
            Some(ranks) if self.before.0.is_empty() => ranks[x as usize].cmp(&ranks[y as usize]),
            _ => names.get(x).cmp(names.get(y)),
        };
        // Most comparisons end at the prefixes, which are in the order of their values.
        cancel::sort_by(&mut entries, |(p, a), (q, b)| {
            p.cmp(q).then_with(|| compare(a, b, &nodes))
        });
        let entries = entries.into_iter().map(|(_, e)| (e, ())).collect();
        Index {
            tree: PMap::from_sorted(entries),
        }
    }

    /// Moves `index` here from the older version that had the values `older`. `O(c log n)` for
    /// `c` nodes or edges in `older`.
    fn advance(&self, mut index: Index, kind: &Kind, older: &Before, names: &NamesView) -> Index {
        let ticker = Ticker::new();
        if older.0.is_empty() {
            return index;
        }
        #[cfg(test)]
        probes::count(&probes::ADVANCED);
        let nodes = |a: u32, b: u32| names.get(a).cmp(names.get(b));
        for &place in older.0.keys() {
            ticker.tick();
            let new = self.values(kind, place);
            let old = kind.values(|key| match older.get(place, key) {
                Some(value) => value,
                None => match self.before.get(place, key) {
                    Some(value) => value,
                    None => kind.attrs(self.state, place)?.get(key),
                },
            });
            index.change(place, &old, &new, &nodes);
        }
        index
    }

    /// The index of `kind` for `version`, whose content this is: moved on from an ancestor's, or
    /// built. The lineage keeps it at hand.
    fn index(&self, kind: &Kind, version: &Arc<VersionMeta>, lineage: &Lineage) -> Index {
        let near = lineage.recent.nearest(kind, version, self.limit(kind));
        let index = match near {
            Some((index, older)) => self.advance(index, kind, &older, &lineage.symbols.view()),
            None => self.build(kind, lineage, true),
        };
        lineage.recent.keep(kind, version, &index);
        index
    }
}

/// Completes `own`, the indexes that `version` with the content `state` has, to those of `kinds`.
pub(crate) fn of_version(
    own: &mut Lookups,
    kinds: &[Kind],
    state: &GraphState,
    version: &Arc<VersionMeta>,
    lineage: &Lineage,
) {
    let before = &Before::default();
    for kind in own.missing(kinds) {
        let index = Content { state, before }.index(kind, version, lineage);
        own.add(kind, index);
    }
}

/// Completes `own` like [`of_version`], with indexes that nobody else gets to see.
pub(crate) fn apart(own: &mut Lookups, kinds: &[Kind], state: &GraphState, lineage: &Lineage) {
    let before = &Before::default();
    for kind in own.missing(kinds) {
        let index = Content { state, before }.build(kind, lineage, false);
        own.add(kind, index);
    }
}

/// Changes of attributes: place, key and first value.
pub(crate) type Changes<'p> =
    Box<dyn Iterator<Item = (Place, &'p Arc<str>, &'p Option<Value>)> + 'p>;

/// Completes `state.lookups`, the indexes of a workspace, to those of `kinds`. `parent` is the
/// version that it started from, and `pending` its changes since then, to edges or to nodes.
pub(crate) fn of_workspace<'p>(
    state: &mut GraphState,
    kinds: &[Kind],
    parent: Option<(&Arc<VersionMeta>, impl Fn(bool) -> Changes<'p>)>,
    lineage: &Lineage,
) {
    let mut own = state.lookups.clone();
    let none = &Before::default();
    for kind in own.missing(kinds) {
        let here = Content {
            state,
            before: none,
        };
        let mut since = Before::default();
        let near = parent.as_ref().filter(|(_, pending)| {
            for (place, key, before) in pending(kind.of_edges()) {
                if kind.reads(key) {
                    since.note(place, key, before);
                }
            }
            since.0.len() <= here.limit(kind)
        });
        let index = match near {
            // By way of the parent, from whose index other branches can start.
            Some((version, _)) => {
                let there = Content {
                    state,
                    before: &since,
                };
                let index = there.index(kind, version, lineage);
                here.advance(index, kind, &since, &lineage.symbols.view())
            }
            None => here.build(kind, lineage, true),
        };
        own.add(kind, index);
    }
    state.lookups = own;
}

/// How many versions of each index a lineage keeps at hand.
const HELD: usize = 4;

/// An index with the version it describes.
struct Held<I> {
    version: Weak<VersionMeta>,
    index: I,
}

/// The indexes of one kind that versions of a lineage used last, from which later versions start. They do
/// not keep the versions alive, and are dropped after them.
pub(crate) struct Shelf<I>(Vec<Held<I>>);

impl<I> Default for Shelf<I> {
    fn default() -> Shelf<I> {
        Shelf(Vec::new())
    }
}

impl<I: Clone> Shelf<I> {
    /// The index of the nearest version at hand that `version` is or descends from, with the
    /// commits since then, newest first. `None` without one, or if it is more than `limit` changes
    /// away: a commit counts as one and `changes` of it.
    pub(crate) fn nearest<'v>(
        &mut self,
        version: &'v VersionMeta,
        limit: usize,
        changes: impl Fn(&CommitDelta) -> usize,
    ) -> Option<(I, Vec<&'v VersionMeta>)> {
        let held = &mut self.0;
        let mut path = Vec::new();
        let mut spent = 0;
        let mut cur = version;
        let found = loop {
            // (No version that is gone is met: a version keeps its ancestors.)
            if let Some(i) = held
                .iter()
                .position(|h| std::ptr::eq(h.version.as_ptr(), cur))
            {
                break i;
            }
            let Some(parent) = cur.parent.as_deref() else {
                // A history that was started anew has the content of the version it continues.
                let continued = |h: &Held<I>| {
                    let old = h.version.upgrade();
                    old.is_some_and(|v| cur.continues.is_some() && cur.continues == v.successor())
                };
                break held.iter().position(continued)?;
            };
            spent += 1 + changes(&cur.delta);
            if spent > limit {
                return None;
            }
            path.push(cur);
            cur = parent;
        };
        // The last one is the one used last.
        let found = held.remove(found);
        let index = found.index.clone();
        held.push(found);
        Some((index, path))
    }

    /// Keeps the index of `version` at hand, if need be in place of the one that has not been
    /// used for the longest time.
    pub(crate) fn keep(&mut self, version: &Arc<VersionMeta>, index: &I) {
        let held = &mut self.0;
        held.retain(|h| {
            h.version.strong_count() > 0 && !std::ptr::eq(h.version.as_ptr(), Arc::as_ptr(version))
        });
        if held.len() == HELD {
            held.remove(0);
        }
        held.push(Held {
            version: Arc::downgrade(version),
            index: index.clone(),
        });
    }
}

/// A shelf for each kind of index.
#[derive(Default)]
pub(crate) struct Recent(Mutex<Vec<(Kind, Shelf<Index>)>>);

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Recent {
    /// [`Shelf::nearest`], with the values that `version` differs in.
    fn nearest(&self, kind: &Kind, version: &VersionMeta, limit: usize) -> Option<(Index, Before)> {
        let ticker = Ticker::new();
        let (index, path) = {
            let mut all = lock(&self.0);
            let (_, shelf) = all.iter_mut().find(|(k, _)| k == kind)?;
            shelf.nearest(version, limit, |delta| match kind.of_edges() {
                true => delta.edge_attrs().len(),
                false => delta.node_attrs().len(),
            })?
        };
        let mut before = Before::default();
        for meta in path.into_iter().rev() {
            let mut note = |place: Place, key: &Arc<str>, value: &Option<Value>| {
                ticker.tick();
                if kind.reads(key) {
                    before.note(place, key, value);
                }
            };
            if kind.of_edges() {
                for c in meta.delta.edge_attrs() {
                    note((c.u, c.v), &c.key, &c.before);
                }
            } else {
                for c in meta.delta.node_attrs() {
                    note((c.node, 0), &c.key, &c.before);
                }
            }
        }
        Some((index, before))
    }

    fn keep(&self, kind: &Kind, version: &Arc<VersionMeta>, index: &Index) {
        let mut all = lock(&self.0);
        let i = all.iter().position(|(k, _)| k == kind).unwrap_or_else(|| {
            all.push((kind.clone(), Shelf::default()));
            all.len() - 1
        });
        all[i].1.keep(version, index);
    }
}

/// Counters of how indexes come about, for tests.
#[cfg(test)]
pub(crate) mod probes {
    use std::cell::Cell;
    use std::thread::LocalKey;

    thread_local! {
        pub(crate) static BUILT: Cell<usize> = const { Cell::new(0) };
        pub(crate) static ADVANCED: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn count(counter: &'static LocalKey<Cell<usize>>) {
        counter.with(|c| c.set(c.get() + 1));
    }

    /// The indexes built and moved since the last call.
    pub(crate) fn take() -> (usize, usize) {
        (
            BUILT.with(|c| c.replace(0)),
            ADVANCED.with(|c| c.replace(0)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::graph::{Graph, Snapshot};
    use crate::query::{execute, query};

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % n
        }

        fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
            &from[self.below(from.len())]
        }
    }

    fn values() -> Vec<Value> {
        let list = |items: &[Value]| Value::from(items.to_vec());
        let map = |k: &str, v: Value| Value::Map(Arc::new(BTreeMap::from([(Arc::from(k), v)])));
        let big = 1i64 << 53;
        let mut out: Vec<Value> = [
            "", "a", "ab", "ab\0", "abc", "abcdefg", "abcdefgh", "b", "é",
        ]
        .map(Value::from)
        .to_vec();
        out.extend([0, 1, 2, -1, big, big + 1, -big - 1, i64::MAX, i64::MIN].map(Value::Int));
        let floats = [
            0.0,
            -0.0,
            1.0,
            1.5,
            -1.0,
            9007199254740992.0,
            1e300,
            -1e300,
            5e-324,
        ];
        out.extend(floats.map(Value::Float));
        out.extend([f64::NAN, f64::INFINITY, f64::NEG_INFINITY].map(Value::Float));
        out.extend([Value::Bool(false), Value::Bool(true), Value::Null]);
        let one = [Value::Int(1), Value::Float(1.0), Value::Null, "a".into()];
        out.extend(one.iter().map(|v| list(std::slice::from_ref(v))));
        out.extend([list(&[]), list(&one), list(&one[..2])]);
        out.extend(one.map(|v| map("k", v)));
        out.push(map("l", Value::Int(0)));
        out
    }

    #[test]
    fn index_values_are_in_the_order_of_queries() {
        use crate::query::cmp_total_of;
        let values = values();
        for a in &values {
            for b in &values {
                let order = cmp_values(a, b);
                assert_eq!(order, cmp_total_of(a, b), "{a:?} and {b:?}");
                let (p, q) = (value_prefix(a), value_prefix(b));
                assert!(p == q || p.cmp(&q) == order, "{a:?} and {b:?}: {p} and {q}");
            }
        }
    }

    const KEYS: [&str; 5] = ["x", "y", "label", "labels", "z"];

    fn kinds(rng: &mut Rng) -> Vec<Kind> {
        let all = [
            Kind::Label,
            Kind::Attr("x".into()),
            Kind::Attr("y".into()),
            Kind::Type,
        ];
        all.into_iter().filter(|_| rng.below(2) == 0).collect()
    }

    fn change_edge(rng: &mut Rng, g: &mut Graph) {
        let mut id = || format!("{}{}", rng.pick(&["b", "a", "c"]), rng.below(20));
        let (u, v) = (id(), id());
        for id in [&u, &v] {
            if !g.has_node(id) {
                g.add_node(id).unwrap();
            }
        }
        let value = match rng.below(5) {
            0 => Value::Int(1),
            i => ["S", "T", "T", "Type"][i - 1].into(),
        };
        let key = *rng.pick(&["type", "type", "x"]);
        match (rng.below(6), g.has_edge(&u, &v)) {
            (_, false) => g.add_edge_with_attrs(&u, &v, 1, [(key, value)]).unwrap(),
            (0, _) => g.remove_edge(&u, &v).unwrap(),
            (1, _) => _ = g.remove_edge_attr(&u, &v, key),
            _ => g.set_edge_attr(&u, &v, key, value).unwrap(),
        }
    }

    fn change(rng: &mut Rng, g: &mut Graph, values: &[Value]) {
        if rng.below(2) == 0 {
            return change_edge(rng, g);
        }
        let id = format!("{}{}", rng.pick(&["b", "a", "c"]), rng.below(20));
        let key = *rng.pick(&KEYS);
        // (Null removes the attribute.)
        let value = match key {
            "label" => Value::from(*rng.pick(&["L", "M"])),
            "labels" => Value::from(vec!["M".into(), Value::Int(1), "N".into()]),
            _ => rng.pick(values).clone(),
        };
        match (rng.below(8), g.has_node(&id)) {
            (_, false) => g.add_node_with_attrs(&id, [(key, value)]).unwrap(),
            (0, _) => g.remove_node(&id).unwrap(),
            (1, _) => _ = g.remove_node_attr(&id, key),
            _ => g.set_node_attr(&id, key, value).unwrap(),
        }
    }

    fn verify_version(s: &Snapshot, kinds: &[Kind]) {
        let state = s.with_lookups(kinds);
        assert!(state.lookups.has_all(kinds));
        state.lookups.verify(&state, &s.inner.lineage);
    }

    fn verify_workspace(g: &mut Graph, kinds: &[Kind]) {
        let state = g.with_lookups(kinds);
        assert!(state.lookups.has_all(kinds));
        state.lookups.verify(&state, &g.lineage);
    }

    #[test]
    fn a_transaction_without_claims_sees_earlier_workspace_changes() {
        let mut g = Graph::directed();
        g.add_node_with_attrs("a", [("x", Value::Int(1))]).unwrap();
        let parent = g.commit("first");
        let kinds = [Kind::Attr("x".into())];
        verify_version(&parent, &kinds);
        g.set_node_attr("a", "x", 2).unwrap();
        g.attempt(false, |g| {
            verify_workspace(g, &kinds);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn indexes_follow_every_history() {
        let values: Vec<Value> = values().into_iter().filter(|v| !v.is_null()).collect();
        let (mut built, mut advanced) = (0, 0);
        probes::take();
        for seed in 1..=40 {
            let mut rng = Rng(seed * 0x9E37_79B9);
            let mut g = Graph::new(seed % 2 == 0);
            for _ in 0..rng.below(120) {
                change(&mut rng, &mut g, &values);
            }
            let mut versions = vec![g.commit("0")];
            for step in 0..30 {
                let mut from = rng.pick(&versions).clone();
                if rng.below(3) == 0 {
                    verify_version(&from, &kinds(&mut rng));
                }
                if rng.below(8) == 0 {
                    from = from.without_history();
                }
                let mut g = from.branch();
                for _ in 0..rng.below(8) {
                    change(&mut rng, &mut g, &values);
                    if rng.below(6) == 0 {
                        verify_workspace(&mut g, &kinds(&mut rng));
                    }
                    if rng.below(6) == 0 {
                        // Its new nodes give their handles to those of later changes.
                        let asked = kinds(&mut rng);
                        let failed: Result<(), Error> = g.transaction(|g| {
                            for i in 0..3 {
                                let id = format!("{}-{step}-{i}", rng.pick(&["a", "d"]));
                                g.add_node_with_attrs(&id, [("x", Value::Int(1))])?;
                            }
                            verify_workspace(g, &asked);
                            Err(Error::CapacityExceeded)
                        });
                        assert!(failed.is_err());
                        verify_workspace(&mut g, &asked);
                    }
                }
                let s = g.commit("next");
                verify_version(&s, &kinds(&mut rng));
                // The workspace goes on with the indexes of its last version.
                change(&mut rng, &mut g, &values);
                verify_workspace(&mut g, &kinds(&mut rng));
                if let Some(parent) = &s.meta().parent
                    && rng.below(3) == 0
                {
                    verify_version(&s.rewind(parent), &kinds(&mut rng));
                }
                versions.push(s);
            }
            let (b, a) = probes::take();
            (built, advanced) = (built + b, advanced + a);
        }
        assert!(built > 100 && advanced > 100, "{built}, {advanced}");
    }

    /// The IDs of a refused attempt leave the lineage, and later IDs get their handles. So no index that has
    /// seen them may go on, also if somebody asks the attempt for its parent.
    #[test]
    fn the_parent_of_a_refused_version_has_none_of_its_indexes() {
        fn people(g: &mut Graph, names: impl Iterator<Item = String>) {
            for name in names {
                let attrs = [("label", "Person".into()), ("x", Value::Int(1))];
                g.add_node_with_attrs(&name, attrs).unwrap();
                g.add_edge_with_attrs(&name, "hub", 1, [("type", "KNOWS".into())])
                    .unwrap();
            }
        }
        let kinds = [Kind::Label, Kind::Attr("x".into()), Kind::Type];
        for kept in [false, true] {
            let mut g = Graph::directed();
            g.add_node("hub").unwrap();
            people(&mut g, (0..200).map(|i| format!("m{:03}", 2 * i)));
            let base = g.commit("base");
            let mut w = base.tentatively().branch();
            people(&mut w, (0..200).map(|i| format!("m{:03}", 2 * i + 1)));
            let attempt = w.commit("attempt");
            verify_version(&attempt, &kinds);
            if kept {
                attempt.keep_names();
            }
            let parent = attempt.rewind(attempt.meta().parent.as_ref().unwrap());
            assert_eq!(parent.lookups().has_all(&kinds), kept);
            drop((attempt, w));
            let mut next = parent.branch();
            for c in ["a", "z"] {
                people(&mut next, (0..200).map(|i| format!("{c}{i:03}")));
            }
            verify_workspace(&mut next, &kinds);
            next.remove_node("m010").unwrap();
            verify_version(&next.commit("next"), &kinds);
        }
    }

    #[test]
    fn a_lineage_builds_an_index_once() {
        let mut g = Graph::directed();
        for i in 0..1000 {
            let attrs = [("x", Value::Int(i % 100)), ("label", "L".into())];
            g.add_node_with_attrs(&format!("n{i}"), attrs).unwrap();
        }
        let first = g.commit("first");
        let params = BTreeMap::new();
        let find = |s: &Snapshot| {
            let r = query(s, "MATCH (a {x: 7}) RETURN count(*)", &params).unwrap();
            r.rows[0][0].clone()
        };
        probes::take();
        assert_eq!((find(&first), probes::take()), (Value::Int(10), (1, 0)));
        assert_eq!((find(&first), probes::take()), (Value::Int(10), (0, 0)));
        // Later versions start from the one of the last version that has it, here two commits
        // before.
        g.set_node_attr("n1", "x", 7).unwrap();
        g.commit("not asked");
        g.set_node_attr("n2", "x", 7).unwrap();
        let second = g.commit("second");
        assert_eq!((find(&second), probes::take()), (Value::Int(12), (0, 1)));
        // A branch takes over what its version has by then, and hands it on.
        let mut side = first.branch();
        side.remove_node("n7").unwrap();
        assert_eq!(find(&side.commit("side")), Value::Int(9));
        assert_eq!(probes::take(), (0, 0));
        // A version with a history of its own has the content of another one.
        assert_eq!(
            (find(&second.without_history()), probes::take()),
            (Value::Int(12), (0, 0))
        );
        // The same goes for statements that change a workspace.
        let mut w = second.branch();
        let merge = "UNWIND range(1, 50) AS i MERGE (a:L {x: 200 + i % 5})";
        execute(&mut w, merge, &params).unwrap();
        assert_eq!(probes::take(), (1, 0), "the labels");
        execute(&mut w, merge, &params).unwrap();
        w.set_node_attr("n3", "x", 7).unwrap();
        assert_eq!(find(&w.commit("third")), Value::Int(13));
        assert_eq!(probes::take(), (0, 0));
        // With changes of its own, a workspace starts from its version, which keeps the index.
        let mut w = g.commit("same").branch();
        w.set_node_attr("n4", "x", 7).unwrap();
        execute(&mut w, "MERGE (a {x: 7})", &params).unwrap();
        assert_eq!(probes::take(), (0, 1));
        // Too many changes make building it anew the better way.
        for i in 0..400 {
            g.set_node_attr(&format!("n{i}"), "x", -i).unwrap();
        }
        let many = g.commit("many");
        assert_eq!((find(&many), probes::take()), (Value::Int(6), (1, 0)));
    }

    #[test]
    fn versions_share_their_indexes() {
        let mut g = Graph::directed();
        for i in 0..20_000 {
            let id = format!("n{i}");
            g.add_node_with_attrs(&id, [("x", Value::Int(i % 1000))])
                .unwrap();
        }
        let first = g.commit("first");
        let kind = [Kind::Attr("x".into())];
        let old = first.with_lookups(&kind);
        g.set_node_attr("n5", "x", 777).unwrap();
        let new = g.commit("second").with_lookups(&kind);
        let tree = |state: &GraphState| state.lookups.get(&kind[0]).unwrap().tree.clone();
        let (nodes, shared) = tree(&new).shared_nodes(&tree(&old));
        assert!(nodes > 600 && nodes - shared <= 8, "{shared} of {nodes}");
    }
}
