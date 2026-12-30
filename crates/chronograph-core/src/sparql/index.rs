//! What patterns look up that no adjacency list leads to: the edges by their keys, the named graphs and
//! the annotations.
//!
//! An index belongs to one version, whose first query that needs it pays for it. It comes about like
//! those of [`crate::lookup`]: it is moved on from that of an ancestor by what has changed since then, or
//! built from all edges if there is none at hand or if the changes are many. Everything in it is persistent, so
//! the versions of a lineage share what they have in common. It only moves *forward*, for the reason that
//! [`crate::lookup`] gives.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::places::blanks_in;
use super::store::{Annotation, Source, annotation};
use crate::attrs::{Attrs, Value};
use crate::cancel::{Ticker, sort_by};
use crate::lookup::lock;
use crate::multi::decode_record;
use crate::once::Once;
use crate::pmap::PMap;
use crate::rdf::check::Kind;
use crate::rdf::mapping::split_key;
use crate::symbols::{Handle, NamesView};
use crate::version::VersionMeta;

/// The ends of edges, in node ID order.
pub(super) type Pairs = PMap<Ends, ()>;

type Ends = (Handle, Handle);

/// The annotation of an edge, by which it is found.
pub(super) struct Annotated {
    ends: Ends,
    key: Arc<str>,
    pub(super) of: Annotation,
}

/// A triple of an annotation: its position among the triples of this one.
pub(super) type Place = (Arc<Annotated>, u32);

/// The annotation triples of a snapshot (edge attributes unfolded into blank reifiers, as
/// [`crate::rdf::serialize`] writes them), in the order of their edges: by subject, object and key.
#[derive(Clone)]
struct Annotations {
    items: PMap<Arc<Annotated>, ()>,
    /// Those that have a reifier, by its node ID.
    by_label: PMap<Arc<Annotated>, ()>,
    /// The triples by their predicates and by the node IDs of their objects.
    by_pred: PMap<Place, ()>,
    by_obj: PMap<Place, ()>,
}

/// See the module documentation.
#[derive(Clone)]
pub(crate) struct Index {
    /// The edges of each key. The keys of one graph stand together ([`by_graph`]).
    by_key: PMap<Arc<str>, Pairs>,
    /// Node IDs of the named graphs, sorted; computed on first use.
    graphs: Once<Arc<[Arc<str>]>>,
    /// Labels of blank nodes that need not be nodes, and at how many places they are: inside triple terms,
    /// names of graphs, and the reifiers of the annotations.
    hidden: PMap<Arc<str>, u32>,
    annotations: Annotations,
    /// The nodes that have edges to others but can be no subjects, and the nodes that are no terms. Mostly
    /// there are none.
    no_subjects: PMap<Handle, ()>,
    no_terms: PMap<Handle, ()>,
    /// See [`Index::shared_blanks`].
    shared: Once<Arc<HashMap<Arc<str>, Vec<usize>>>>,
}

impl std::fmt::Debug for Index {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Index")
            .field("keys", &self.by_key.len())
            .field("annotations", &self.annotations.items.len())
            .finish()
    }
}

/// The order of edge keys: by graph, the default graph first, then by predicate.
fn by_graph(a: &Arc<str>, b: &Arc<str>) -> Ordering {
    (split_key(a).1.cmp(&split_key(b).1)).then_with(|| a.cmp(b))
}

/// The order of edges.
fn by_ends(names: &NamesView, a: Ends, b: Ends) -> Ordering {
    let by_id = |a, b| match a == b {
        true => Ordering::Equal,
        false => names.get(a).cmp(names.get(b)),
    };
    by_id(a.0, b.0).then_with(|| by_id(a.1, b.1))
}

fn by_edge(names: &NamesView, a: &Annotated, b: &Annotated) -> Ordering {
    by_ends(names, a.ends, b.ends).then_with(|| a.key.cmp(&b.key))
}

fn by_place(names: &NamesView, a: &Place, b: &Place) -> Ordering {
    by_edge(names, &a.0, &b.0).then(a.1.cmp(&b.1))
}

impl Annotated {
    /// The node ID of the reifier.
    fn label(&self) -> &str {
        self.of.label.as_deref().unwrap_or_default()
    }

    fn pred(&self, place: u32) -> &str {
        &self.of.quads[place as usize].0
    }

    fn obj(&self, place: u32) -> &str {
        self.of.quads[place as usize].1.as_deref().unwrap_or("")
    }
}

/// The attributes of a parallel edge, if it has any.
fn attributes(record: Option<&Value>) -> Option<Arc<Attrs>> {
    let (_, attrs) = decode_record(record?)?;
    (!attrs.is_empty()).then_some(attrs)
}

/// The part of a label by which it can meet that of a reifier (see [`crate::rdf::mapping::reifier`]). Different
/// triples have reifiers with different ones.
fn base(label: &str) -> Option<&str> {
    let (base, rest) = label.split_at_checked(33)?;
    let digits = |c: u8| matches!(c, b'0'..=b'9' | b'a'..=b'f');
    let hash = base.strip_prefix('r')?;
    (hash.bytes().all(digits) && (rest.is_empty() || rest.starts_with('x'))).then_some(base)
}

/// The entries of `counts` as a map in the order of their keys.
fn sorted<K: Clone + Ord, V: Clone>(entries: impl IntoIterator<Item = (K, V)>) -> PMap<K, V> {
    let mut entries: Vec<(K, V)> = entries.into_iter().collect();
    sort_by(&mut entries, |a, b| a.0.cmp(&b.0));
    PMap::from_sorted(entries)
}

fn keys<K: Clone>(entries: Vec<K>) -> PMap<K, ()> {
    PMap::from_sorted(entries.into_iter().map(|k| (k, ())).collect())
}

/// Puts `h` into `nodes`, or takes it out.
fn mark(nodes: &mut PMap<Handle, ()>, h: Handle, there: bool) {
    if there {
        nodes.insert(h, (), &Ord::cmp, &mut 0);
    } else {
        nodes.remove(&h, &Ord::cmp, &mut 0);
    }
}

/// Triples grouped by one of their terms, in their order.
fn grouped<'a>(
    items: &'a [Arc<Annotated>],
    term: impl Fn(&'a Annotated, usize) -> Option<&'a str>,
) -> PMap<Place, ()> {
    let ticker = Ticker::new();
    let mut lists: HashMap<&str, Vec<Place>> = HashMap::new();
    for a in items {
        for j in 0..a.of.quads.len() {
            ticker.tick();
            if let Some(term) = term(a, j) {
                let list = lists.entry(term).or_default();
                list.push((a.clone(), j as u32));
            }
        }
    }
    let mut lists: Vec<(&str, Vec<Place>)> = lists.into_iter().collect();
    sort_by(&mut lists, |a, b| a.0.cmp(b.0));
    keys(lists.into_iter().flat_map(|(_, list)| list).collect())
}

impl Annotations {
    /// From annotations in their order.
    fn build(items: Vec<Arc<Annotated>>) -> Annotations {
        let labelled = items.iter().filter(|a| a.of.label.is_ok());
        let mut by_label: Vec<Arc<Annotated>> = labelled.cloned().collect();
        sort_by(&mut by_label, |a, b| a.label().cmp(b.label()));
        Annotations {
            by_label: keys(by_label),
            by_pred: grouped(&items, |a, j| Some(&*a.of.quads[j].0)),
            by_obj: grouped(&items, |a, j| a.of.quads[j].1.as_deref()),
            items: keys(items),
        }
    }

    /// Adds an annotation or removes it.
    fn change(&mut self, names: &NamesView, a: &Arc<Annotated>, there: bool) {
        fn change<K: Clone>(
            map: &mut PMap<K, ()>,
            key: K,
            there: bool,
            order: impl Fn(&K, &K) -> Ordering,
        ) {
            if there {
                map.insert(key, (), &order, &mut 0);
            } else {
                let gone = map.remove(&key, &order, &mut 0);
                debug_assert!(gone.is_some(), "the index lacks an annotation");
            }
        }
        change(&mut self.items, a.clone(), there, |a, b| {
            by_edge(names, a, b)
        });
        if a.of.label.is_ok() {
            change(&mut self.by_label, a.clone(), there, |a, b| {
                a.label().cmp(b.label())
            });
        }
        for (j, (_, object)) in (0..).zip(&a.of.quads) {
            let place = (a.clone(), j);
            if object.is_some() {
                change(&mut self.by_obj, place.clone(), there, |a, b| {
                    let terms = a.0.obj(a.1).cmp(b.0.obj(b.1));
                    terms.then_with(|| by_place(names, a, b))
                });
            }
            change(&mut self.by_pred, place, there, |a, b| {
                let terms = a.0.pred(a.1).cmp(b.0.pred(b.1));
                terms.then_with(|| by_place(names, a, b))
            });
        }
    }

    /// The annotation of an edge.
    fn of_edge(&self, names: &NamesView, ends: Ends, key: &str) -> Option<&Arc<Annotated>> {
        let order = |a: &Annotated| by_ends(names, a.ends, ends).then_with(|| (*a.key).cmp(key));
        let at = self.items.partition_point(&|a| order(a).is_lt());
        let (found, ()) = self.items.iter_from(at).next()?;
        order(found).is_eq().then_some(found)
    }

    /// The first annotation whose reifier has a node ID that is not before `label`.
    fn labelled(&self, label: &str) -> Option<&Arc<Annotated>> {
        let at = self.by_label.partition_point(&|a| a.label() < label);
        self.by_label.iter_from(at).next().map(|(a, ())| a)
    }
}

impl Index {
    /// The index of a version with the content `src`, moved on from an ancestor's, or built. The lineage
    /// keeps it at hand.
    pub(super) fn of_version(src: &Source, version: &Arc<VersionMeta>) -> Arc<Index> {
        // A change costs a few searches in trees, so moving on pays off while the changes are few.
        let limit = (src.state.node_count() + src.state.edge_count) / 8 + 64;
        let recent = &src.lineage.recent_sparql;
        let near = lock(recent).nearest(version, limit, |delta| {
            delta.nodes.len() + delta.edge_attrs().len()
        });
        let index = match near {
            Some((index, path)) if path.is_empty() => index,
            Some((index, path)) => Arc::new(index.advance(src, &path)),
            None => Arc::new(Index::build(src)),
        };
        lock(recent).keep(version, &index);
        index
    }

    pub(super) fn build(src: &Source) -> Index {
        let mut by_key: HashMap<Arc<str>, Vec<Ends>> = HashMap::new();
        let mut annotated: Vec<(Handle, Handle, Arc<str>, Arc<Attrs>)> = Vec::new();
        let mut hidden: HashMap<Arc<str>, u32> = HashMap::new();
        let (mut no_subjects, mut no_terms) = (Vec::new(), Vec::new());
        let state = &src.state;
        let ticker = Ticker::new();
        let nodes = src.sorted_nodes();
        for &h in &nodes {
            ticker.tick();
            let id = src.names.get(h);
            let kind = Kind::of(id);
            for label in blanks_in(id) {
                *hidden.entry(label).or_default() += 1;
            }
            if kind == Kind::None {
                no_terms.push((h, ()));
            }
            if kind != Kind::Resource && !state.out(h).is_empty() {
                no_subjects.push((h, ()));
            }
        }
        for h in nodes {
            for a in state.out(h) {
                ticker.tick();
                let Some(records) = state.edge_attr_map((h, a.node)) else {
                    continue;
                };
                for (key, rec) in records.iter() {
                    ticker.tick();
                    #[cfg(test)]
                    probes::add(&probes::LOOKED, 1);
                    match by_key.get_mut(&**key) {
                        Some(list) => list.push((h, a.node)),
                        None => {
                            by_key.insert(key.clone(), vec![(h, a.node)]);
                        }
                    }
                    if let Some(attrs) = attributes(Some(rec)) {
                        annotated.push((h, a.node, key.clone(), attrs));
                    }
                }
            }
        }
        let mut by_key: Vec<(Arc<str>, Vec<Ends>)> = by_key.into_iter().collect();
        sort_by(&mut by_key, |a, b| by_graph(&a.0, &b.0));
        let by_key = by_key.into_iter().map(|(key, list)| (key, keys(list)));
        let mut index = Index {
            by_key: PMap::from_sorted(by_key.collect()),
            graphs: Once::default(),
            hidden: PMap::new(),
            annotations: Annotations::build(Vec::new()),
            no_subjects: sorted(no_subjects),
            no_terms: sorted(no_terms),
            shared: Once::default(),
        };
        let graphs = index.graphs();
        for label in graphs.iter().filter_map(|g| g.strip_prefix("_:")) {
            *hidden.entry(label.into()).or_default() += 1;
        }
        index.hidden = sorted(hidden.iter().map(|(label, n)| (label.clone(), *n)));
        let mut items = Vec::with_capacity(annotated.len());
        for (s, o, key, attrs) in annotated {
            ticker.tick_by(8);
            let a = index.annotate(src, (s, o), key, &attrs);
            if let Ok(label) = &a.of.label {
                *hidden.entry(label["_:".len()..].into()).or_default() += 1;
            }
            items.push(a);
        }
        if !items.is_empty() {
            index.hidden = sorted(hidden);
            index.annotations = Annotations::build(items);
        }
        #[cfg(test)]
        probes::add(&probes::BUILT, 1);
        index
    }

    /// The annotation of an edge. It has the label that it would have in every other order, because only
    /// labels in the data can be in its way, and never that of another annotation (see [`base`]).
    fn annotate(&self, src: &Source, ends: Ends, key: Arc<str>, attrs: &Attrs) -> Arc<Annotated> {
        let (s, o) = (src.names.get(ends.0), src.names.get(ends.1));
        let of = annotation(src, s, o, &key, attrs, &|label| self.hides(label));
        Arc::new(Annotated { ends, key, of })
    }

    /// The index of a version with the content `src` to which the commits of `path`, newest first, lead from
    /// that of this index.
    fn advance(&self, src: &Source, path: &[&VersionMeta]) -> Index {
        let ticker = Ticker::new();
        let (state, names) = (&src.state, &src.names);
        // What was there before the first change. The oldest one comes last.
        let mut nodes: HashMap<Handle, bool> = HashMap::new();
        let mut edges: HashMap<(Ends, &Arc<str>), Option<&Value>> = HashMap::new();
        for meta in path {
            for c in &meta.delta.nodes {
                ticker.tick();
                nodes.insert(c.node, c.before);
            }
            for c in meta.delta.edge_attrs() {
                ticker.tick();
                edges.insert(((c.u, c.v), &c.key), c.before.as_ref());
            }
        }
        let mut index = self.clone();
        // The annotations that change, and what the labels begin with that others may have to give way to.
        let mut changed: HashSet<(Ends, Arc<str>)> = HashSet::new();
        let mut met: BTreeSet<String> = BTreeSet::new();
        let mut meet = |label: &str| met.extend(base(label).map(|base| format!("_:{base}")));
        for (h, before) in nodes {
            ticker.tick();
            let after = state.contains(h);
            if before == after {
                continue;
            }
            let id = names.get(h);
            if let Some(label) = id.strip_prefix("_:") {
                meet(label);
            }
            for label in blanks_in(id) {
                meet(&label);
                index.hide(label, after);
            }
            if Kind::of(id) == Kind::None {
                mark(&mut index.no_terms, h, after);
            }
        }
        for ((ends, key), before) in edges {
            ticker.tick();
            #[cfg(test)]
            probes::add(&probes::LOOKED, 1);
            let after = state
                .edge_attr_map(ends)
                .and_then(|records| records.get(key));
            if before.is_some() != after.is_some() {
                let graph = index.change(names, ends, key, after.is_some());
                if let Some(label) = graph.and_then(|g| g.strip_prefix("_:")) {
                    meet(label);
                    index.hide(label.into(), after.is_some());
                }
                if Kind::of(names.get(ends.0)) != Kind::Resource {
                    let used = !state.out(ends.0).is_empty();
                    mark(&mut index.no_subjects, ends.0, used);
                }
            }
            if attributes(before) != attributes(after) {
                changed.insert((ends, key.clone()));
            }
        }
        for label in &met {
            // Different triples, so at most one.
            let a = index.annotations.labelled(label);
            if let Some(a) = a.filter(|a| a.label().starts_with(label)) {
                changed.insert((a.ends, a.key.clone()));
            }
        }
        for (ends, key) in &changed {
            ticker.tick_by(8);
            if let Some(old) = index.annotations.of_edge(names, *ends, key).cloned() {
                index.put(names, &old, false);
            }
        }
        for (ends, key) in changed {
            ticker.tick_by(8);
            let record = state.edge_attr_map(ends).and_then(|r| r.get(&key));
            if let Some(attrs) = attributes(record) {
                let new = index.annotate(src, ends, key, &attrs);
                index.put(names, &new, true);
            }
        }
        #[cfg(test)]
        probes::add(&probes::ADVANCED, 1);
        index
    }

    /// Adds an edge with a key, or removes it. Returns the graph of the key if this makes it a graph or ends
    /// it.
    fn change<'k>(
        &mut self,
        names: &NamesView,
        ends: Ends,
        key: &'k Arc<str>,
        there: bool,
    ) -> Option<&'k str> {
        let order = |a: &_, b: &_| by_ends(names, *a, *b);
        let graph = split_key(key).1;
        if graph.is_some() {
            self.shared = Once::default();
        }
        let of_key = self.by_key.get(key, &by_graph);
        let new = of_key.is_none();
        let mut pairs = of_key.cloned().unwrap_or_else(PMap::new);
        if there {
            pairs.insert(ends, (), &order, &mut 0);
        } else {
            let gone = pairs.remove(&ends, &order, &mut 0);
            debug_assert!(gone.is_some(), "the index lacks an edge");
        }
        let last = pairs.len() == 0;
        let had = graph.is_some_and(|g| self.keys_of(Some(g)).next().is_some());
        if last {
            self.by_key.remove(key, &by_graph, &mut 0);
        } else {
            self.by_key.insert(key.clone(), pairs, &by_graph, &mut 0);
        }
        if graph.is_none() || !(new || last) {
            return None;
        }
        let has = self.keys_of(graph).next().is_some();
        if had == has {
            return None;
        }
        self.graphs = Once::default();
        graph
    }

    /// Adds an annotation or removes it.
    fn put(&mut self, names: &NamesView, a: &Arc<Annotated>, there: bool) {
        self.annotations.change(names, a, there);
        if let Ok(label) = &a.of.label {
            self.hide(label["_:".len()..].into(), there);
        }
    }

    /// Counts a place of a hidden label more or less.
    fn hide(&mut self, label: Arc<str>, there: bool) {
        let count = self.hidden.get(&label, &Ord::cmp).copied().unwrap_or(0);
        match if there { count + 1 } else { count - 1 } {
            0 => {
                self.hidden.remove(&label, &Ord::cmp, &mut 0);
            }
            count => {
                self.hidden.insert(label, count, &Ord::cmp, &mut 0);
            }
        }
    }

    /// Whether a blank node that need not be a node has this label.
    pub(super) fn hides(&self, label: &str) -> bool {
        self.hidden.len() > 0 && self.hidden.get(&label.into(), &Ord::cmp).is_some()
    }

    /// Whether the edges from `s` to `o` are triples if their keys are those of triples.
    pub(super) fn fit(&self, s: Handle, o: Handle) -> bool {
        self.all_fit()
            || self.no_subjects.get(&s, &Ord::cmp).is_none()
                && self.no_terms.get(&o, &Ord::cmp).is_none()
    }

    /// Whether the ends of all edges are those of triples.
    pub(super) fn all_fit(&self) -> bool {
        self.no_subjects.len() == 0 && self.no_terms.len() == 0
    }

    /// The node IDs of the named graphs, sorted.
    pub(super) fn graphs(&self) -> Arc<[Arc<str>]> {
        let graphs = self.graphs.get_or_init(|| {
            let ticker = Ticker::new();
            let mut graphs: Vec<Arc<str>> = Vec::new();
            let after = |g: Option<&str>| {
                let at = self.by_key.partition_point(&|key| split_key(key).1 <= g);
                let next = self.by_key.iter_from(at).next();
                next.and_then(|(key, _)| split_key(key).1)
            };
            let mut next = after(None);
            while let Some(graph) = next {
                ticker.tick();
                graphs.push(graph.into());
                next = after(Some(graph));
            }
            graphs.into()
        });
        graphs.clone()
    }

    /// The keys with this graph, `None` for the default graph, sorted, and their edges.
    pub(super) fn keys_of<'a>(
        &'a self,
        graph: Option<&'a str>,
    ) -> impl Iterator<Item = (&'a Arc<str>, &'a Pairs)> {
        let at = self.by_key.partition_point(&|key| split_key(key).1 < graph);
        let rest = self.by_key.iter_from(at);
        rest.take_while(move |(key, _)| split_key(key).1 == graph)
    }

    /// The edges with this key.
    pub(super) fn pairs(&self, key: &Arc<str>) -> Option<&Pairs> {
        self.by_key.get(key, &by_graph)
    }

    /// All annotations.
    pub(super) fn annotations(&self) -> Cursor<Arc<Annotated>> {
        let items = &self.annotations.items;
        Cursor::new(items, 0, items.len())
    }

    /// The annotation whose reifier has this node ID.
    pub(super) fn annotation(&self, label: &str) -> Option<&Arc<Annotated>> {
        let found = self.annotations.labelled(label);
        found.filter(|a| a.label() == label)
    }

    /// The annotation triples with this predicate.
    pub(super) fn with_predicate(&self, p: &str) -> Cursor<Place> {
        let places = &self.annotations.by_pred;
        let from = places.partition_point(&|(a, j)| a.pred(*j) < p);
        let to = places.partition_point(&|(a, j)| a.pred(*j) <= p);
        Cursor::new(places, from, to)
    }

    /// The annotation triples whose object has this node ID.
    pub(super) fn with_object(&self, o: &str) -> Cursor<Place> {
        let places = &self.annotations.by_obj;
        let from = places.partition_point(&|(a, j)| a.obj(*j) < o);
        let to = places.partition_point(&|(a, j)| a.obj(*j) <= o);
        Cursor::new(places, from, to)
    }

    /// The blank nodes (node IDs) that occur in more than one named graph, also inside triple
    /// terms, with the positions of these graphs in [`Index::graphs`]; computed on first use from all
    /// edges of the named graphs.
    pub(super) fn shared_blanks(&self, src: &Source) -> &HashMap<Arc<str>, Vec<usize>> {
        self.shared.get_or_init(|| {
            let ticker = Ticker::new();
            let mut graphs_of: HashMap<Arc<str>, Vec<usize>> = HashMap::new();
            for (i, g) in self.graphs().iter().enumerate() {
                let mut add = |blank: &str| match graphs_of.get_mut(blank) {
                    Some(list) if list.last() == Some(&i) => {}
                    Some(list) => list.push(i),
                    None => {
                        graphs_of.insert(blank.into(), vec![i]);
                    }
                };
                for (_, pairs) in self.keys_of(Some(g)) {
                    for (&(s, o), ()) in pairs.iter() {
                        ticker.tick();
                        for id in [src.names.get(s), src.names.get(o)] {
                            if id.starts_with("_:") {
                                add(id);
                            }
                            for label in blanks_in(id) {
                                add(&format!("_:{label}"));
                            }
                        }
                    }
                }
            }
            graphs_of.retain(|_, list| list.len() > 1);
            Arc::new(graphs_of)
        })
    }
}

/// A run of the keys of a map, read piece by piece. It borrows nothing, so whoever reads it can stop at
/// any time. The pieces grow: the first of many is not paid for with a large one.
pub(super) struct Cursor<K> {
    map: PMap<K, ()>,
    at: usize,
    end: usize,
    size: usize,
    read: std::vec::IntoIter<K>,
}

impl<K: Clone> Cursor<K> {
    const FIRST: usize = 16;
    const MOST: usize = 1024;

    pub(super) fn new(map: &PMap<K, ()>, from: usize, to: usize) -> Cursor<K> {
        Cursor {
            map: map.clone(),
            at: from,
            end: to,
            size: Cursor::<K>::FIRST,
            read: Vec::new().into_iter(),
        }
    }

    /// How many keys nobody has read.
    pub(super) fn len(&self) -> usize {
        self.read.len() + self.end - self.at
    }

    /// The next piece, empty at the end. Not to be mixed with [`Cursor::next`].
    pub(super) fn piece(&mut self) -> Vec<K> {
        let size = self.size.min(self.end - self.at);
        let piece: Vec<K> = (self.map.iter_from(self.at).take(size))
            .map(|(key, ())| key.clone())
            .collect();
        self.at += size;
        self.size = (2 * self.size).min(Cursor::<K>::MOST);
        #[cfg(test)]
        probes::add(&probes::LOOKED, size);
        piece
    }

    pub(super) fn next(&mut self) -> Option<K> {
        if self.read.len() == 0 {
            self.read = self.piece().into_iter();
        }
        self.read.next()
    }
}

/// Counters of what indexes cost, for tests.
#[cfg(test)]
pub(crate) mod probes {
    use std::cell::Cell;
    use std::thread::LocalKey;

    thread_local! {
        pub(crate) static BUILT: Cell<usize> = const { Cell::new(0) };
        pub(crate) static ADVANCED: Cell<usize> = const { Cell::new(0) };
        /// The edges that somebody has looked at to make an index or to read its lists.
        pub(crate) static LOOKED: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn add(counter: &'static LocalKey<Cell<usize>>, n: usize) {
        counter.with(|c| c.set(c.get() + n));
    }

    /// The three numbers since the last call.
    pub(crate) fn take() -> [usize; 3] {
        [&BUILT, &ADVANCED, &LOOKED].map(|counter| counter.with(|c| c.replace(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{Graph, Snapshot};
    use crate::merge::merge;
    use crate::rewrite::revert;
    use crate::sparql::{QueryOptions, explain, query};

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    /// Everything that an index says.
    fn content(index: &Index, names: &NamesView) -> Vec<String> {
        let mut out = vec![format!("{:?}", index.graphs())];
        for (key, pairs) in index.by_key.iter() {
            let ends = pairs.iter().map(|(p, ())| (names.get(p.0), names.get(p.1)));
            out.push(format!("{key}: {:?}", ends.collect::<Vec<_>>()));
        }
        let hidden: Vec<_> = index.hidden.iter().collect();
        out.push(format!("{hidden:?}"));
        let mut items = index.annotations();
        while let Some(a) = items.next() {
            let label = a.of.label.as_ref().map_err(|e| e.to_string());
            out.push(format!("{label:?} {:?}", a.of.quads));
        }
        for places in [&index.annotations.by_pred, &index.annotations.by_obj] {
            let places = places
                .iter()
                .map(|((a, j), ())| (a.label(), &a.of.quads[*j as usize]));
            out.push(format!("{:?}", places.collect::<Vec<_>>()));
        }
        let labels = index.annotations.by_label.iter();
        let labels: Vec<_> = labels.map(|(a, ())| a.label()).collect();
        out.push(format!("{labels:?}"));
        for nodes in [&index.no_subjects, &index.no_terms] {
            // (They stand in the order of their handles, which another graph gives otherwise.)
            let mut nodes: Vec<&str> = nodes.iter().map(|(h, ())| names.get(*h)).collect();
            nodes.sort_unstable();
            out.push(format!("{nodes:?}"));
        }
        out
    }

    /// What queries that need the index say of a version, and how they are evaluated.
    fn answers(s: &Snapshot, asked: &[&str]) -> Vec<String> {
        let options = QueryOptions::default();
        let answer = |q: &&str| match query(s, q, &options) {
            Ok(rows) => format!("{rows:?} {:?}", explain(s, q, &options, true)),
            Err(e) => e.to_string(),
        };
        asked.iter().map(answer).collect()
    }

    const NODES: [&str; 9] = [
        "urn:a",
        "urn:b",
        "urn:c",
        "_:x",
        "\"1\"",
        "<<( _:y <urn:p> <urn:a> )>>",
        "<<( <urn:a> <urn:p> _:y )>>",
        "no term",
        "urn:d",
    ];

    /// Changes a workspace somewhere. `labels` are those that reifiers have had.
    fn change(rng: &mut Rng, g: &mut Graph, labels: &[String]) {
        let reifier = &labels[rng.below(labels.len())];
        let id = |rng: &mut Rng| match rng.below(12) {
            0 => reifier.clone(),
            1 => format!("<<( {reifier} <urn:p> <urn:b> )>>"),
            _ => NODES[rng.below(NODES.len())].to_string(),
        };
        let (s, o) = (id(rng), id(rng));
        let p = ["urn:p", "urn:q", "urn:r"][rng.below(3)];
        let key = match rng.below(12) {
            0 => format!("{p} {reifier}"),
            1 | 2 => format!("{p} urn:g"),
            3 => format!("{p} _:x"),
            4 => "none".to_string(),
            _ => p.to_string(),
        };
        // (What cannot be done is left out.)
        match rng.below(10) {
            0 => drop(g.remove_node(&s)),
            1..=3 => drop(g.remove_parallel_edge(&s, &o, &key)),
            n => {
                for id in [&s, &o] {
                    if !g.has_node(id) {
                        g.add_node(id).unwrap();
                    }
                }
                let value = Value::Int(rng.below(3) as i64);
                let mut attrs = vec![("urn:note", value.clone()), ("bad key ", value)];
                attrs.truncate([0, 0, 1, 1, 1, 2][n - 4]);
                let _ = g.remove_parallel_edge(&s, &o, &key);
                g.add_parallel_edge(&s, &o, Some(&key), 1, attrs).unwrap();
            }
        }
    }

    #[test]
    fn the_index_follows_every_history() {
        let asked = [
            "SELECT * { ?s <urn:p> ?o }",
            "SELECT * { ?s <urn:q> ?o . ?s <urn:p> ?x . ?x <urn:r> ?y } LIMIT 7",
            "SELECT * { ?r <urn:note> ?n }",
            "SELECT * { ?r ?p <<( <urn:a> <urn:p> <urn:b> )>> }",
            "SELECT * { GRAPH ?g { ?s ?p ?o } }",
            "SELECT * FROM <urn:g> FROM NAMED <urn:g> { ?s <urn:p> ?o . GRAPH ?g { ?s <urn:q> ?o } }",
            "SELECT * { ?s ?p ?o }",
        ];
        let (mut built, mut advanced, mut answered, mut failed) = (0, 0, 0, 0);
        for seed in 1..=40 {
            let mut rng = Rng(seed * 0x9E37_79B9);
            let mut labels = vec!["_:x".to_string()];
            let mut g = Graph::new_multi(true);
            for _ in 0..rng.below(80) {
                change(&mut rng, &mut g, &labels);
            }
            let mut versions = vec![g.commit("0")];
            for _ in 0..25 {
                let from = versions[rng.below(versions.len())].clone();
                let next = match rng.below(8) {
                    0 => Ok(from.without_history()),
                    1 => merge(&from, &versions[rng.below(versions.len())], "merge"),
                    2 => revert(&from, from.version_id(), "revert"),
                    _ => {
                        let mut g = from.branch();
                        for _ in 0..rng.below(6) {
                            change(&mut rng, &mut g, &labels);
                        }
                        Ok(g.commit("next"))
                    }
                };
                let Ok(next) = next else { continue };
                versions.push(next);
                if rng.below(3) == 0 {
                    continue; // nobody asks this one yet
                }
                let s = &versions[versions.len() - 1 - rng.below(versions.len().min(4))];
                let copy = Snapshot::from_bytes(&s.to_bytes()).unwrap();
                probes::take();
                let now = answers(s, &asked);
                let [b, a, _] = probes::take();
                (built, advanced) = (built + b, advanced + a);
                assert_eq!(now, answers(&copy, &asked), "{seed}");
                let (index, fresh) = (s.inner.sparql.get(), copy.inner.sparql.get());
                let (index, fresh) = (index.unwrap(), fresh.unwrap());
                let (said, wanted) = (content(index, &s.names()), content(fresh, &copy.names()));
                assert_eq!(said, wanted, "{seed}");
                let good = now.iter().filter(|a| a.starts_with("Solutions")).count();
                (answered, failed) = (answered + good, failed + now.len() - good);
                let mut items = index.annotations();
                while let Some(a) = items.next() {
                    if a.of.label.is_ok() {
                        labels.push(a.label().to_string());
                    }
                }
            }
        }
        assert!(built > 40 && advanced > 100, "{built}, {advanced}");
        assert!(answered > 100 && failed > 100, "{answered}, {failed}");
    }

    #[test]
    fn the_first_query_on_a_version_looks_at_what_has_changed() {
        let mut g = Graph::new_multi(true);
        let none = Vec::<(&str, Value)>::new;
        for i in 0..5_000 {
            let (s, o) = (format!("urn:s{i}"), format!("\"{i}\""));
            g.add_nodes([&s, &o]).unwrap();
            g.add_parallel_edge(&s, &o, Some("urn:p"), 1, none())
                .unwrap();
        }
        let ask = |s: &Snapshot| {
            probes::take();
            let q = "SELECT * { ?s <urn:p> ?o } LIMIT 1";
            query(s, q, &QueryOptions::default()).unwrap();
            probes::take()
        };
        let [built, advanced, looked] = ask(&g.commit("first"));
        assert!(built == 1 && advanced == 0 && looked >= 5_000, "{looked}");
        g.remove_parallel_edge("urn:s7", "\"7\"", "urn:p").unwrap();
        g.commit("nobody asks");
        g.remove_node("urn:s8").unwrap();
        let second = g.commit("second");
        let [built, advanced, looked] = ask(&second);
        assert!(built == 0 && advanced == 1 && looked < 40, "{looked}");
        let [built, advanced, _] = ask(&second.without_history());
        assert_eq!((built, advanced), (0, 0));
    }
}
