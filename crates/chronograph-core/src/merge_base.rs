//! What a merge applies ([`incoming`]), and where it starts from.
//!
//! A version contains itself, the history of its parent and, for a merge, the history of the version
//! it merged ([`crate::version::contained`]). The base of a merge is the version that both sides
//! contain and that contains every other such version. Without merges, that is the lowest common
//! ancestor.
//!
//! Branches that have merged each other, neither with the other one's merge, have several best
//! common ancestors, none of which contains the others. Then every element (a node, the weight of an
//! edge, an attribute) has a base of its own: the value that a merge of these versions gives it. So
//! one rule says what a merge makes of any versions. Of two that have different values, one is *out
//! of date*:
//!
//! * the one without a commit of its own (which the other one does not contain) that has changed the
//!   element, if the other one has such a commit;
//! * otherwise the one that still has the value of the element's base.
//!
//! The merge has the value of those that are not out of date. If they have several, that is a
//! conflict, and an element on which the ancestors conflict has no base.
//!
//! With one best common ancestor, that is the usual three-way rule: a side without a commit of its
//! own that has changed the element has the value of the ancestor (see below). With several, it
//! would be wrong to call a side unchanged because it has the value of any of them. Where it has
//! undone a change, the value before that is the value of an ancestor, too, and the undoing would
//! get lost against another change without a conflict.
//!
//! # Work
//!
//! A merge commit has no change of its own, provided that it is [`VersionMeta::explained`]. If none
//! of the commits that a version `v` has beyond `c`, which it contains, has changed an element, `v`
//! has the value of `c`. Go back from `v` to `c`: a commit that does not change the element has the
//! value of its parent. A merge has that of its side that contains `c`. If the other side had another
//! value and won, a commit that it alone contains would have changed the element, and `c` does not
//! contain this commit either.
//!
//! So a merge looks only at what the commits have changed that one side alone contains, and it reads
//! them, newest first, only as far as it has to. Both sides can also differ in an element that none
//! of these commits has changed, if they merged the same changes in another order. Then each of the
//! best common ancestors lacks a change of the element that another one has: otherwise both sides
//! would have the value of the one that has them all. So it is enough to look at what one of them
//! lacks.
//!
//! A merge that is not explained counts as a commit that can have changed everything. Merges are
//! seldom like that unless something else has written them to a repository.
//!
//! # Nodes that follow from their edges
//!
//! In a merge with [`crate::Nodes::Implied`], edges and attributes are decided as above, and nodes
//! follow from them. Such a merge can take a node that no commit has removed, and keep one that a
//! commit has removed. It counts as a commit that has changed these nodes, which it knows
//! ([`CommitDelta::own_nodes`]), so what is said above holds for later merges as well, whether they
//! decide about nodes or not. Only nodes that stand alone, without edges and attributes, are still
//! decided like the other elements: nothing else tells whether they are there.
//!
//! # Annotations of triples
//!
//! In RDF, an annotation is such an element, too, whether a version keeps it in the parallel edge of its
//! triple or in triples of a reifier ([`crate::rdf::annotations`]). A commit that only moves it from
//! one to the other has not changed it. The parallel edges follow from the annotations that come out,
//! so a merge can give them values that no commit has. It knows these edges as well
//! ([`CommitDelta::own_edges`]). A merge that gives a copy of an annotation another number, because the
//! one before it is gone, is not explained.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::Rc;
use std::sync::Arc;

use crate::attrs::Value;
use crate::cancel::{Ticker, poll, poll_by};
use crate::codec::put_value;
use crate::diff::{Composed, GraphDiff, Nets, assemble, compose_all, net_changes, resolve_sides};
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot, edge_target, node_target};
use crate::multi::{decode_record, projected_weights};
use crate::rdf::annotations::{self, Place, Reader, Settled, Sides, Statement};
use crate::symbols::{Handle, NamesView};
use crate::version::{
    CommitDelta, Meeting, Own, ParallelKey, VersionMeta, best_common, descendant_path,
    is_descendant, paths_between, straight,
};

/// Pairs of versions that are compared at most to find the base of one element. More would take that
/// many rounds in which both of two branches change it and merge each other without a conflict. Then
/// the merge fails: a pair that was left out could contradict what the others say.
const MAX_PAIRS: usize = 100;

const RELATED: &str = "versions with a common history share a root";

/// The sides of a merge.
const OURS: usize = 0;
const THEIRS: usize = 1;

/// A kind of elements, with the values that versions give them.
trait Kind {
    type Key: Clone;
    type Value: Clone + PartialEq;

    /// The value of an element that is not there.
    const ABSENT: Self::Value;

    /// What a composed path makes of one element: `(before, after)`.
    fn along(changes: &Composed, key: &Self::Key) -> Option<(Self::Value, Self::Value)>;
    /// Whether one of these commits, whose changes are `changed`, has changed the element.
    fn is_among(changed: &mut Changed, commits: &[&Arc<VersionMeta>], key: &Self::Key) -> bool;
    /// What a commit makes of one element: `(before, after)`.
    fn change(delta: &CommitDelta, key: &Self::Key) -> Option<(Self::Value, Self::Value)>;
    fn value(snapshot: &Snapshot, names: &NamesView, key: &Self::Key) -> Self::Value;
    /// Some order of the values that does not depend on the process.
    fn compare(a: &Self::Value, b: &Self::Value) -> Ordering;
    /// How a message names the element.
    fn name(of: &Snapshot, key: &Self::Key) -> String;
}

/// The kinds whose elements the commits list.
trait Listed: Kind<Key: Eq + Hash> {
    /// The changes of this kind in a composed path: `(before, after)`.
    fn composed(changes: &Composed) -> &HashMap<Self::Key, (Self::Value, Self::Value)>;
    fn among(changed: &Changed) -> &HashSet<Self::Key>;
    /// The elements that a commit changes.
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Self::Key>;
}

/// One element with its value before a change and after it.
type Net<K> = (<K as Kind>::Key, <K as Kind>::Value, <K as Kind>::Value);

struct Nodes;
struct Weights;
struct NodeAttrs;
struct EdgeAttrs;
/// Annotations of triples, each of which has two places in a version ([`Note`]).
struct Notes;

impl Listed for Nodes {
    fn composed(changes: &Composed) -> &HashMap<Handle, (bool, bool)> {
        &changes.nodes
    }
    fn among(changed: &Changed) -> &HashSet<Self::Key> {
        &changed.nodes
    }
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Handle> {
        delta.nodes.iter().map(|c| c.node)
    }
}

impl Kind for Nodes {
    type Key = Handle;
    type Value = bool;

    const ABSENT: Self::Value = false;

    fn along(changes: &Composed, key: &Handle) -> Option<(bool, bool)> {
        Self::composed(changes).get(key).copied()
    }
    fn is_among(changed: &mut Changed, _: &[&Arc<VersionMeta>], key: &Handle) -> bool {
        Self::among(changed).contains(key)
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
    fn name(of: &Snapshot, key: &Self::Key) -> String {
        node_target(of.names().get(*key)).to_string()
    }
}

impl Listed for Weights {
    fn composed(changes: &Composed) -> &HashMap<Self::Key, (Option<u64>, Option<u64>)> {
        &changes.edges
    }
    fn among(changed: &Changed) -> &HashSet<Self::Key> {
        &changed.edges
    }
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Self::Key> {
        delta.edges.iter().map(|c| (c.u, c.v))
    }
}

impl Kind for Weights {
    type Key = (Handle, Handle);
    type Value = Option<u64>;

    const ABSENT: Self::Value = None;

    fn along(changes: &Composed, key: &Self::Key) -> Option<(Option<u64>, Option<u64>)> {
        Self::composed(changes).get(key).copied()
    }
    fn is_among(changed: &mut Changed, _: &[&Arc<VersionMeta>], key: &Self::Key) -> bool {
        Self::among(changed).contains(key)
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
    fn name(of: &Snapshot, key: &Self::Key) -> String {
        edge_name(of, *key)
    }
}

impl Listed for NodeAttrs {
    fn composed(changes: &Composed) -> &HashMap<Self::Key, (Option<Value>, Option<Value>)> {
        &changes.node_attrs
    }
    fn among(changed: &Changed) -> &HashSet<Self::Key> {
        &changed.node_attrs
    }
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Self::Key> {
        delta.node_attrs().iter().map(|c| (c.node, c.key.clone()))
    }
}

impl Kind for NodeAttrs {
    type Key = (Handle, Arc<str>);
    type Value = Option<Value>;

    const ABSENT: Self::Value = None;

    fn along(changes: &Composed, key: &Self::Key) -> Option<(Option<Value>, Option<Value>)> {
        Self::composed(changes).get(key).cloned()
    }
    fn is_among(changed: &mut Changed, _: &[&Arc<VersionMeta>], key: &Self::Key) -> bool {
        Self::among(changed).contains(key)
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
    fn name(of: &Snapshot, (node, key): &Self::Key) -> String {
        format!("attribute {key:?} of {}", Nodes::name(of, node))
    }
}

impl Listed for EdgeAttrs {
    fn composed(changes: &Composed) -> &HashMap<Self::Key, (Option<Value>, Option<Value>)> {
        &changes.edge_attrs
    }
    fn among(changed: &Changed) -> &HashSet<Self::Key> {
        &changed.edge_attrs
    }
    fn keys(delta: &CommitDelta) -> impl Iterator<Item = Self::Key> {
        let changes = delta.edge_attrs().iter();
        changes.map(|c| ((c.u, c.v), c.key.clone()))
    }
}

impl Kind for EdgeAttrs {
    type Key = ((Handle, Handle), Arc<str>);
    type Value = Option<Value>;

    const ABSENT: Self::Value = None;

    fn along(changes: &Composed, key: &Self::Key) -> Option<(Option<Value>, Option<Value>)> {
        Self::composed(changes).get(key).cloned()
    }
    fn is_among(changed: &mut Changed, _: &[&Arc<VersionMeta>], key: &Self::Key) -> bool {
        Self::among(changed).contains(key)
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
    fn name(of: &Snapshot, (edge, key): &Self::Key) -> String {
        format!("attribute {key:?} of {}", edge_name(of, *edge))
    }
}

/// An annotation of a triple, by the two parallel edges that say whether a version has it, if their
/// ends have ever been nodes. The first one is that of the triple, whose record is the second value if
/// this is its only annotation. The other one leads from the reifier to the triple term.
#[derive(Clone)]
struct Note {
    folded: Option<(<EdgeAttrs as Kind>::Key, Value)>,
    reifies: Option<<EdgeAttrs as Kind>::Key>,
}

impl Note {
    /// Whether the annotation is there before and after what `change` tells of the two parallel edges.
    /// `None` if that says nothing about it. (An annotation that moves is there before and after.)
    fn change(
        &self,
        change: impl Fn(&<EdgeAttrs as Kind>::Key) -> Option<(Option<Value>, Option<Value>)>,
    ) -> Option<(bool, bool)> {
        let folded = self.folded.as_ref().and_then(|(edge, only)| {
            let (before, after) = change(edge)?;
            Some([before, after].map(|record| record.as_ref() == Some(only)))
        });
        let reifies = self.reifies.as_ref().and_then(&change);
        let reifies = reifies.map(|(before, after)| [before.is_some(), after.is_some()]);
        let [before, after] = [0, 1].map(|i| {
            [folded, reifies]
                .into_iter()
                .flatten()
                .any(|there| there[i])
        });
        (before || after).then_some((before, after))
    }
}

impl Kind for Notes {
    type Key = Note;
    type Value = bool;

    const ABSENT: Self::Value = false;

    fn along(changes: &Composed, note: &Note) -> Option<(bool, bool)> {
        note.change(|edge| EdgeAttrs::along(changes, edge))
    }
    fn is_among(changed: &mut Changed, commits: &[&Arc<VersionMeta>], note: &Note) -> bool {
        let folded = note.folded.iter().map(|(edge, _)| edge);
        folded.chain(&note.reifies).any(|edge| {
            let mut commits = changed.commits_of(commits, edge);
            commits.any(|version| {
                let change = Self::change(&version.delta, note);
                change.is_some_and(|(before, after)| before != after)
            })
        })
    }
    fn change(delta: &CommitDelta, note: &Note) -> Option<(bool, bool)> {
        note.change(|edge| EdgeAttrs::change(delta, edge))
    }
    fn value(snapshot: &Snapshot, names: &NamesView, note: &Note) -> bool {
        let record = |edge| EdgeAttrs::value(snapshot, names, edge);
        let folded = note.folded.as_ref();
        folded.is_some_and(|(edge, only)| record(edge).as_ref() == Some(only))
            || note
                .reifies
                .as_ref()
                .is_some_and(|edge| record(edge).is_some())
    }
    fn compare(a: &bool, b: &bool) -> Ordering {
        a.cmp(b)
    }
    fn name(of: &Snapshot, note: &Note) -> String {
        let edges = note
            .folded
            .iter()
            .map(|(edge, _)| edge)
            .chain(&note.reifies);
        let mut names = edges.map(|edge| EdgeAttrs::name(of, edge));
        format!("an annotation in {}", names.next().unwrap_or_default())
    }
}

fn edge_name(of: &Snapshot, (u, v): (Handle, Handle)) -> String {
    let names = of.names();
    let (u, v) = (names.get(u), names.get(v));
    let swapped = !of.is_directed() && v < u;
    let (u, v) = if swapped { (v, u) } else { (u, v) };
    edge_target(u, v).to_string()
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
    nets: Nets,
    /// Whether the merge will be [`VersionMeta::explained`].
    pub(crate) explained: bool,
    /// Whether it is certain that a merge of these two versions alone gives the same.
    pub(crate) plain: bool,
    /// Where nodes follow from their edges: what would become of them if they did not.
    apart: Option<NodesApart>,
    /// What becomes of annotations where the changes of single edges do not tell.
    settled: Option<Settled>,
}

/// What a merge makes of nodes if each one is decided by itself, like every other element.
#[derive(Default)]
struct NodesApart {
    /// Those that change in `ours`, and whether they are there afterwards.
    changed: HashMap<Handle, bool>,
    /// Those whose base takes too long to find.
    open: Vec<Handle>,
}

/// What a merge gives if every element is decided by itself.
#[derive(Default)]
pub(crate) struct Expected {
    /// The nodes that the merge concerns, and whether each one is there then (`None`: that is not known).
    nodes: HashMap<Handle, Option<bool>>,
    /// The parallel edges that are something else in the merge.
    edges: Vec<Place>,
}

impl Expected {
    /// What a merge into `ours`, with the content of `merged`, has changed itself
    /// ([`CommitDelta::own_nodes`], [`CommitDelta::own_edges`]).
    pub(crate) fn others(mut self, ours: &Snapshot, merged: &Graph) -> Own {
        let find = |id: &str| merged.lineage.symbols.lookup(id);
        let edges = self.edges.into_iter();
        let edges = edges.filter_map(|(u, v, key)| Some(((find(&u)?, find(&v)?), key)));
        let mut edges: Vec<ParallelKey> = edges.collect();
        for node in edges.iter().flat_map(|&((u, v), _)| [u, v]) {
            let there = self.nodes.entry(node);
            there.or_insert_with(|| Some(ours.state().contains(node)));
        }
        let nodes = self.nodes.into_iter();
        let others = nodes.filter(|(node, there)| *there != Some(merged.state.contains(*node)));
        let mut nodes: Vec<Handle> = others.map(|(node, _)| node).collect();
        nodes.sort_unstable();
        edges.sort_unstable();
        Own {
            nodes: nodes.into(),
            edges: edges.into(),
        }
    }
}

impl Incoming {
    /// What is to be expected in a merge into `ours`; nothing if nodes do not follow from their edges.
    pub(crate) fn expected(&self, ours: &Snapshot) -> Expected {
        let Some(apart) = &self.apart else {
            return Expected::default();
        };
        let ticker = Ticker::new();
        let edges = self.nets.edges.iter().map(|(ends, ..)| ends);
        let edges = edges.chain(self.nets.edge_attrs.iter().map(|((ends, _), ..)| ends));
        let ends = edges.flat_map(|&(u, v)| [u, v]);
        let nodes = ends.chain(self.nets.node_attrs.iter().map(|((node, _), ..)| *node));
        let now = nodes.map(|node| {
            ticker.tick();
            (node, Some(ours.state().contains(node)))
        });
        let mut nodes: HashMap<Handle, Option<bool>> = now.collect();
        let changed = apart.changed.iter();
        nodes.extend(changed.map(|(node, after)| (*node, Some(*after))));
        nodes.extend(apart.open.iter().map(|node| (*node, None)));
        let edges = self.settled.as_ref().map(|settled| settled.own.clone());
        Expected {
            nodes,
            edges: edges.unwrap_or_default(),
        }
    }

    /// The change set that gives the merged content, or the conflicts of the merge, if it is applied
    /// to `ours` with the three-way rule. `theirs` is the version that was merged.
    pub(crate) fn changes(self, ours: &Snapshot, theirs: &Snapshot) -> GraphDiff {
        let mut changes = assemble(theirs, self.nets);
        if let Some(settled) = self.settled {
            settled.put_into(&mut changes, &Reader::of_snapshot(ours));
        }
        changes
    }

    /// The same without the changes that `ours` has already.
    pub(crate) fn beyond(mut self, ours: &Snapshot) -> Self {
        fn retain<K: Listed>(ours: &Snapshot, nets: &mut Vec<Net<K>>) {
            let (names, ticker) = (ours.names(), Ticker::new());
            nets.retain(|(key, _, after)| {
                ticker.tick();
                K::value(ours, &names, key) != *after
            });
        }
        retain::<Nodes>(ours, &mut self.nets.nodes);
        retain::<NodeAttrs>(ours, &mut self.nets.node_attrs);
        retain::<EdgeAttrs>(ours, &mut self.nets.edge_attrs);
        if ours.is_multigraph() {
            self.nets.edges = projected(ours, &self.nets.edge_attrs);
        } else {
            retain::<Weights>(ours, &mut self.nets.edges);
        }
        self
    }
}

/// What a merge of `theirs` into `ours` applies.
///
/// A merge that is made again on another version has a second history on this side: `also` is the
/// version it was made on first. The commits up to there were made again as well, so what they had
/// seen of `theirs` counts as known.
///
/// Where nodes follow from their edges (`rule`), it leaves out those of `theirs` that only come if an
/// edge or an attribute of theirs does.
///
/// `UnrelatedLineage` without a common ancestor.
pub(crate) fn incoming(
    ours: &Snapshot,
    also: Option<&Arc<VersionMeta>>,
    theirs: &Snapshot,
    rule: crate::Nodes,
) -> Result<Incoming> {
    if !ours.same_lineage(theirs) {
        return Err(Error::UnrelatedLineage);
    }
    let (mine, other) = (&ours.inner.meta, &theirs.inner.meta);
    let implied = rule == crate::Nodes::Implied;
    let annotated = implied && ours.is_multigraph() && ours.is_directed();
    let names = theirs.names();
    let settle = |records: &[Net<EdgeAttrs>], known| {
        let changes = records.iter().map(|(((u, v), key), before, after)| {
            let edge = [names.arc_ref(*u), names.arc_ref(*v), key];
            (edge, [before, after])
        });
        annotations::settle(changes, &Reader::of_snapshot(ours), known)
    };
    let since = |base: &Arc<VersionMeta>, path: &[&VersionMeta], plain| {
        let changes = compose_all(path);
        let nodes = net_changes(changes.nodes);
        let apart = implied.then(|| NodesApart {
            changed: nodes
                .iter()
                .map(|&(node, _, after)| (node, after))
                .collect(),
            ..NodesApart::default()
        });
        let edge_attrs = net_changes(changes.edge_attrs);
        // Nothing has to be settled if `ours` is the base.
        let settled = (annotated && !Arc::ptr_eq(base, mine))
            .then(|| settle(&edge_attrs, Vec::new()))
            .flatten();
        Incoming {
            nets: Nets {
                nodes,
                edges: net_changes(changes.edges),
                node_attrs: net_changes(changes.node_attrs),
                edge_attrs,
            },
            explained: settled.as_ref().is_none_or(|settled| !settled.renumbered),
            plain,
            apart,
            settled,
        }
    };
    if also.is_none()
        && let Some((base, path)) = straight(mine, other)
    {
        return Ok(since(base, &path, true));
    }
    let heads: Vec<_> = [Some(mine), also].into_iter().flatten().collect();
    let sides = Split::new(&heads, other);
    let plain = also.is_none() || {
        let best = best_common(&[mine], other);
        let same = |v: &&Arc<VersionMeta>| sides.best.iter().any(|w| Arc::ptr_eq(v, w));
        best.len() == sides.best.len() && best.iter().all(same)
    };
    match sides.best[..] {
        [] => return Err(Error::UnrelatedLineage),
        [base] => {
            if let Some(path) = descendant_path(base, other) {
                return Ok(since(base, &path, plain));
            }
        }
        _ => {}
    }
    let one = sides.best.len() == 1;
    let mut merge = ByElement::new(ours, theirs, sides, plain);
    let (nodes, apart) = if implied {
        let (nodes, apart) = merge.settle_nodes_apart()?;
        (nodes, Some(apart))
    } else {
        (merge.settle::<Nodes>()?, None)
    };
    let node_attrs = merge.settle::<NodeAttrs>()?;
    let edge_attrs = merge.settle::<EdgeAttrs>()?;
    let known = if annotated {
        merge.annotated()?
    } else {
        Vec::new()
    };
    let settled = annotated.then(|| settle(&edge_attrs, known)).flatten();
    let edges = if ours.is_multigraph() {
        projected(ours, &edge_attrs)
    } else {
        merge.settle::<Weights>()?
    };
    Ok(Incoming {
        nets: Nets {
            nodes,
            edges,
            node_attrs,
            edge_attrs,
        },
        explained: merge.explained && settled.as_ref().is_none_or(|settled| !settled.renumbered),
        plain: also.is_none() || (plain && one),
        apart,
        settled,
    })
}

/// What changes of the records of a multigraph `ours` make of its projected edges: the weight of a
/// pair is the smallest one of its parallel edges.
fn projected(ours: &Snapshot, records: &[Net<EdgeAttrs>]) -> Vec<Net<Weights>> {
    type Parallel<'k> = HashMap<&'k str, [Option<u64>; 2]>;
    let weight = |record: &Value| decode_record(record).map(|(weight, _)| weight);
    let ticker = Ticker::new();
    let mut pairs: HashMap<(Handle, Handle), Parallel<'_>> = HashMap::new();
    for ((pair, key), before, after) in records {
        ticker.tick();
        let weights = [before, after].map(|record| record.as_ref().and_then(weight));
        pairs.entry(*pair).or_default().insert(key, weights);
    }
    let edges = pairs.into_iter().map(|(pair, changed)| {
        ticker.tick_by(1 + changed.len());
        let now = ours.state().edge_attr_map(pair);
        let [before, after] = projected_weights(now, &changed);
        (pair, before, after)
    });
    edges.filter(|(_, before, after)| before != after).collect()
}

/// The elements that some commits have changed.
#[derive(Default)]
struct Changed {
    nodes: HashSet<Handle>,
    edges: HashSet<(Handle, Handle)>,
    node_attrs: HashSet<(Handle, Arc<str>)>,
    edge_attrs: HashSet<((Handle, Handle), Arc<str>)>,
    /// Whether a merge that is not explained is among the commits.
    anything: bool,
    /// How many commits have been read.
    read: usize,
    /// The commits, by their positions, that have changed a parallel edge, and how many of them have been
    /// read for that, which only annotations need ([`Changed::commits_of`]).
    by_edge: HashMap<ParallelKey, Vec<usize>>,
    indexed: usize,
}

impl Changed {
    fn read(&mut self, commits: &[&Arc<VersionMeta>]) {
        for version in &commits[self.read..] {
            if version.merged.is_some() {
                self.anything |= !version.explained;
                self.nodes.extend(version.delta.own_nodes());
                self.edge_attrs
                    .extend(version.delta.own_edges().iter().cloned());
                continue;
            }
            poll_by(1 + version.delta.nodes.len() + version.delta.edges.len());
            self.nodes.extend(Nodes::keys(&version.delta));
            self.edges.extend(Weights::keys(&version.delta));
            self.node_attrs.extend(NodeAttrs::keys(&version.delta));
            self.edge_attrs.extend(EdgeAttrs::keys(&version.delta));
        }
        self.read = commits.len();
    }

    /// The commits among these that have changed a parallel edge. A merge has no changes of its own.
    fn commits_of<'c>(
        &mut self,
        commits: &'c [&Arc<VersionMeta>],
        edge: &ParallelKey,
    ) -> impl Iterator<Item = &'c VersionMeta> {
        for (i, version) in commits.iter().enumerate().skip(self.indexed) {
            poll_by(1 + version.delta.edge_attrs().len());
            for edge in EdgeAttrs::keys(&version.delta).filter(|_| version.merged.is_none()) {
                self.by_edge.entry(edge).or_default().push(i);
            }
        }
        self.indexed = commits.len();
        let found = self.by_edge.get(edge).into_iter().flatten();
        found.map(|&i| &**commits[i])
    }
}

/// Two versions (or one with a second history and another one), their best common ancestors, and
/// what the commits have changed that only one side contains.
struct Split<'a> {
    /// Those on the lines of parents of the versions come first: their values are the nearest.
    best: Rc<[&'a Arc<VersionMeta>]>,
    walk: Meeting<'a>,
    changed: [Changed; 2],
}

impl<'a> Split<'a> {
    fn new(heads: &[&'a Arc<VersionMeta>], other: &'a Arc<VersionMeta>) -> Self {
        let walk = Meeting::new(heads, other);
        let mut best = walk.best.clone();
        if best.len() > 1 {
            let near = |v: &VersionMeta| {
                let mut versions = heads.iter().chain([&other]);
                versions.any(|&head| is_descendant(v, head))
            };
            best.sort_by_cached_key(|v| !near(v));
        }
        let mut split = Split {
            best: best.into(),
            walk,
            changed: Default::default(),
        };
        split.read();
        split
    }

    fn read(&mut self) {
        for (changed, commits) in self.changed.iter_mut().zip(&self.walk.own) {
            changed.read(commits);
        }
    }

    /// Reads all commits of one side, or as many as come out in `steps` steps.
    fn finish(&mut self, side: usize, steps: usize) {
        for _ in 0..steps {
            if self.walk.is_done(side) {
                break;
            }
            self.walk.step();
        }
        self.read();
    }

    /// Whether one of the commits read so far that only `side` contains has changed the element.
    fn has<K: Kind>(&mut self, side: usize, key: &K::Key) -> bool {
        let changed = &mut self.changed[side];
        changed.anything || K::is_among(changed, &self.walk.own[side], key)
    }

    /// Whether a commit that only `side` contains has changed the element.
    fn changed<K: Kind>(&mut self, side: usize, key: &K::Key) -> bool {
        while !self.has::<K>(side, key) {
            if self.walk.is_done(side) {
                return false;
            }
            self.walk.step();
            self.read();
        }
        true
    }

    /// Whether it is known without another step that none has.
    fn is_unchanged<K: Kind>(&mut self, side: usize, key: &K::Key) -> bool {
        self.walk.is_done(side) && !self.has::<K>(side, key)
    }
}

/// The values of a version, read from a snapshot and from the commits that lead to both of them from
/// a common ancestor. The commits are read, newest first, as far as they are needed.
struct View<'a> {
    snapshot: &'a Snapshot,
    /// Where the ways back from the snapshot and from the version have got to.
    at: [&'a VersionMeta; 2],
    /// What the commits on the two ways have changed.
    ways: [Composed; 2],
}

impl View<'_> {
    fn value<K: Kind>(&mut self, names: &NamesView, key: &K::Key) -> K::Value {
        loop {
            poll();
            let [to_snapshot, to_version] = &mut self.ways;
            if let Some((_, after)) = K::along(to_version, key) {
                return after;
            }
            let [x, y] = self.at;
            if std::ptr::eq(x, y) {
                return match K::along(to_snapshot, key) {
                    Some((before, _)) => before,
                    None => K::value(self.snapshot, names, key),
                };
            }
            let (way, newer) = if x.is_later_than(y) { (0, x) } else { (1, y) };
            self.ways[way].start_with(&newer.delta);
            self.at[way] = newer.parent.as_deref().expect(RELATED);
            #[cfg(test)]
            crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
        }
    }
}

/// The value of an element at `to`, given the one at `from`, along the parents of the two.
fn carried<K: Kind>(
    from: &VersionMeta,
    value: &K::Value,
    to: &VersionMeta,
    key: &K::Key,
) -> K::Value {
    let ticker = Ticker::new();
    let (mut x, mut y, mut value) = (from, to, value.clone());
    while !std::ptr::eq(x, y) {
        ticker.tick();
        let of_from = x.is_later_than(y);
        let newer = if of_from { &mut x } else { &mut y };
        match K::change(&newer.delta, key) {
            Some((before, _)) if of_from => value = before,
            Some((_, after)) => return after,
            None => {}
        }
        *newer = newer.parent.as_deref().expect(RELATED);
        #[cfg(test)]
        crate::graph::work::add(&crate::graph::work::LINKS_FOLLOWED, 1);
    }
    value
}

/// Versions with the values that one element has there.
type Tips<'a, V> = Vec<(&'a Arc<VersionMeta>, V)>;

/// Where the values of some versions can be read.
enum Known<'p, 'a, V> {
    /// The best common ancestors of the merge: from its sides.
    Sides,
    /// Those of two versions: from the values of these.
    Above([&'p (&'a Arc<VersionMeta>, V); 2]),
}

/// The search for the base of one element.
struct Element<'k, 'a, K: Kind> {
    key: &'k K::Key,
    /// Pairs of versions with different values, by their numbers ([`numbers`]): their best common
    /// ancestors, and the base that the element has there.
    decided: HashMap<(u64, u64), Decided<'a, K::Value>>,
    compared: usize,
}

type Decided<'a, V> = (Tips<'a, V>, Option<V>);

/// A merge that decides element by element, because its base is not a version that `theirs` descends
/// from.
struct ByElement<'a> {
    ours: &'a Snapshot,
    theirs: &'a Snapshot,
    names: NamesView,
    sides: Split<'a>,
    /// Pairs of versions by their numbers ([`numbers`]).
    pairs: HashMap<(u64, u64), Split<'a>>,
    /// The values of the best common ancestors, by their numbers.
    views: HashMap<u64, View<'a>>,
    /// The pairs of one best common ancestor and each other one, with the side of the latter.
    lacking: Vec<((u64, u64), usize)>,
    /// The ways to the two sides from their lowest common ancestor, if the commits do not tell in
    /// which elements the sides can differ.
    ways: Option<[Composed; 2]>,
    /// Whether the values alone decide, by the three-way rule with the only best common ancestor.
    by_value: bool,
    explained: bool,
}

/// The numbers of two versions, the newer one first.
fn numbers(u: &VersionMeta, v: &VersionMeta) -> (u64, u64) {
    (u.seq.max(v.seq), u.seq.min(v.seq))
}

impl<'a> ByElement<'a> {
    /// `plain` tells whether `sides` begins at the best common ancestors of the two versions.
    fn new(ours: &'a Snapshot, theirs: &'a Snapshot, sides: Split<'a>, plain: bool) -> Self {
        let by_value = !plain && sides.best.len() == 1;
        let mut merge = ByElement {
            ours,
            theirs,
            names: theirs.names(),
            sides,
            pairs: HashMap::new(),
            views: HashMap::new(),
            lacking: Vec::new(),
            ways: None,
            by_value,
            explained: true,
        };
        merge.sides.finish(THEIRS, usize::MAX);
        // Whether `ours` has changed an element, too, is good to know in full if that takes no more
        // than twice the work.
        let steps = merge.sides.walk.own[THEIRS].len().max(64);
        merge.sides.finish(OURS, steps);

        let best = merge.sides.best.clone();
        for v in best.iter() {
            merge.lacking.clear();
            for u in best.iter().filter(|u| !Arc::ptr_eq(u, v)) {
                let (_, side) = merge.pair(u, v);
                merge.lacking.push((numbers(u, v), side));
            }
            let done = |(pair, side): &_| merge.pairs[pair].walk.is_done(*side);
            if merge.lacking.iter().all(done) {
                break;
            }
        }
        let mut anything = !plain || merge.sides.changed[THEIRS].anything;
        for (pair, side) in &merge.lacking {
            let split = merge.pairs.get_mut(pair).expect("asked for above");
            split.finish(*side, usize::MAX);
            anything |= split.changed[*side].anything;
        }
        if anything {
            let (to_ours, to_theirs) = paths_between(ours.meta(), theirs.meta()).expect(RELATED);
            merge.ways = Some([compose_all(&to_ours), compose_all(&to_theirs)]);
        }
        merge
    }

    /// The elements in which the sides can differ although `ours` has not changed them, with their
    /// values there and in `theirs`.
    fn differing<K: Listed>(&self) -> Vec<Net<K>> {
        if let Some([to_ours, to_theirs]) = &self.ways {
            return resolve_sides(K::composed(to_ours), K::composed(to_theirs));
        }
        let lacking = self.lacking.iter();
        let lacking = lacking.flat_map(|(pair, side)| K::among(&self.pairs[pair].changed[*side]));
        let theirs = K::among(&self.sides.changed[THEIRS]).iter();
        let keys: HashSet<&K::Key> = theirs.chain(lacking).collect();
        let ticker = Ticker::new();
        let value = |snapshot, key| K::value(snapshot, &self.names, key);
        let values = keys.into_iter().map(|key| {
            ticker.tick();
            let (now, after) = (value(self.ours, key), value(self.theirs, key));
            (key.clone(), now, after)
        });
        values.filter(|(_, now, after)| now != after).collect()
    }

    /// The elements that the merge changes in `ours`, or cannot decide: `(element, base, value in
    /// theirs)`.
    fn settle<K: Listed>(&mut self) -> Result<Vec<Net<K>>> {
        let mut changes = Vec::new();
        for (key, now, after) in self.differing::<K>() {
            poll();
            if let Some(base) = self.base_of_change::<K>(&key, &now, &after)? {
                changes.push((key, base, after));
            }
        }
        Ok(changes)
    }

    /// [`ByElement::settle`] for nodes that follow from their edges, and what it would be otherwise.
    fn settle_nodes_apart(&mut self) -> Result<(Vec<Net<Nodes>>, NodesApart)> {
        let (mut changes, mut apart) = (Vec::new(), NodesApart::default());
        for (node, now, after) in self.differing::<Nodes>() {
            poll();
            let base = self.base_of_change::<Nodes>(&node, &now, &after);
            let side = if now { self.ours } else { self.theirs };
            let alone = side.state().is_alone(node);
            match base {
                // Its edges and attributes tell.
                Err(Error::LimitExceeded(_)) if !alone => apart.open.push(node),
                base => {
                    if let Some(base) = base? {
                        apart.changed.insert(node, after);
                        if now || alone {
                            changes.push((node, base, after));
                        }
                    }
                }
            }
        }
        Ok((changes, apart))
    }

    /// What the base and `theirs` have of the triples that one of them says something else about than the
    /// base, or than one of the common versions: [`ByElement::differing`] for annotations, which are
    /// elements of their own.
    ///
    /// Without a triple that has had reifiers of its own in one of these versions, there is nothing to
    /// decide here. Every annotation is the only one of its triple then, and a part of its parallel edge.
    fn annotated(&mut self) -> Result<Vec<(Statement, Sides)>> {
        let symbols = &self.ours.inner.lineage.symbols;
        let edge = |u: &str, v: &str, key: &Arc<str>| {
            Some(((symbols.lookup(u)?, symbols.lookup(v)?), key.clone()))
        };
        let mut reified: HashSet<Handle> = HashSet::new();
        for ((r, term), key) in self.touched() {
            if annotations::is_reification(self.names.get(*r), self.names.get(*term), key) {
                reified.insert(*term);
            }
        }
        let is_reified = |term: &str| {
            let sides = [self.ours, self.theirs];
            let there = |h| reified.contains(&h) || sides.iter().any(|s| s.state().contains(h));
            symbols.lookup(term).is_some_and(there)
        };
        let mut statements: HashMap<Place, Statement> = HashMap::new();
        for ((u, v), key) in self.touched() {
            poll();
            let (u, v) = (self.names.get(*u), self.names.get(*v));
            if let Some(statement) = Statement::of([u, v, key], is_reified) {
                statements.insert(statement.place.clone(), statement);
            }
        }

        let mut known = Vec::new();
        for statement in statements.into_values() {
            poll();
            let sides = [self.ours, self.theirs].map(|s| Reader::of_snapshot(s).held(&statement));
            let [Some(ours), Some(theirs)] = sides else {
                continue;
            };
            let (now, after) = (&ours.record, &theirs.record);
            let (u, v, key) = &statement.place;
            let asserts = edge(u, v, key);
            let base = match &asserts {
                Some(edge) if now != after => self.base_of_change::<EdgeAttrs>(edge, now, after)?,
                _ => None,
            };
            let old = base.unwrap_or_else(|| after.clone());
            let apart = old != *now && old != *after && now != after;
            let disputed = match &asserts {
                Some(edge) if apart => self.base_value::<EdgeAttrs>(edge)?.is_none(),
                _ => false,
            };
            let mut before = annotations::Notes::new();
            if !disputed {
                before.extend(statement.folded(old.as_ref()).flatten());
            }
            let all = theirs.notes.iter().chain(&ours.notes);
            for (label, attrs) in all.collect::<annotations::Borrowed<'_>>() {
                let note = Note {
                    folded: asserts.clone().zip(annotations::only(label, attrs)),
                    reifies: edge(&format!("_:{label}"), &statement.term, &statement.reifies),
                };
                let [now, after] = [&ours, &theirs].map(|side| side.notes.contains_key(label));
                let was_there = if now != after {
                    let base = self.base_of_change::<Notes>(&note, &now, &after)?;
                    base.unwrap_or(after)
                } else {
                    // It is there on both sides, which matters only for a conflict.
                    apart && self.base_value::<Notes>(&note)? == Some(true)
                };
                if was_there {
                    before.insert(label.clone(), attrs.clone());
                }
            }
            let sides = Sides {
                records: [old, theirs.record],
                notes: [before, theirs.notes],
                disputed,
            };
            known.push((statement, sides));
        }
        Ok(known)
    }

    /// The parallel edges that [`ByElement::differing`] looks at: those that commits have changed that
    /// `theirs` or one of the common versions has more than another one.
    fn touched(&self) -> impl Iterator<Item = &ParallelKey> {
        let ways = self.ways.iter().flatten();
        let ways = ways.flat_map(|way| EdgeAttrs::composed(way).keys());
        let lacking = self.lacking.iter();
        let lacking = lacking.map(|(pair, side)| &self.pairs[pair].changed[*side]);
        let own = [&self.sides.changed[THEIRS]].into_iter().chain(lacking);
        ways.chain(own.flat_map(EdgeAttrs::among))
    }

    /// The value of an element in the version that the merge starts from, or the one that a merge of
    /// these versions gives it. `None` for a conflict.
    fn base_value<K: Kind>(&mut self, key: &K::Key) -> Result<Option<K::Value>> {
        let best = self.sides.best.clone();
        if self.by_value {
            return Ok(Some(self.value::<K>(best[0], key, &Known::Sides)));
        }
        let mut element = Element::<K>::new(key);
        Ok(self.base(&mut element, &best, &Known::Sides)?.1)
    }

    /// The base of an element that is `now` in `ours` and becomes `after` or a conflict. `None` if it
    /// stays because `theirs` is out of date.
    fn base_of_change<K: Kind>(
        &mut self,
        key: &K::Key,
        now: &K::Value,
        after: &K::Value,
    ) -> Result<Option<K::Value>> {
        let by_theirs = self.sides.has::<K>(THEIRS, key);
        if self.by_value {
            // `ours` may not contain the ancestor itself.
            let base = self.value::<K>(self.sides.best[0], key, &Known::Sides);
            return Ok(Some(base).filter(|base| base != after));
        }
        if !by_theirs {
            if self.sides.changed::<K>(OURS, key) {
                return Ok(None);
            }
            self.explained = false;
        } else if self.sides.is_unchanged::<K>(OURS, key) {
            return Ok(Some(now.clone()));
        }
        let mut element = Element::<K>::new(key);
        let best = self.sides.best.clone();
        let (tips, base) = self.base(&mut element, &best, &Known::Sides)?;
        // If `ours` has the value of the base, it makes no difference whether it has changed it.
        if base.as_ref() == Some(now) || (by_theirs && !self.sides.changed::<K>(OURS, key)) {
            return Ok(Some(now.clone()));
        }
        Ok(match base.or_else(|| element.origin(&tips, [now, after])) {
            Some(base) => Some(base).filter(|base| base != after),
            None if *now != K::ABSENT && *after != K::ABSENT => Some(K::ABSENT),
            // The element has only ever been like this or absent, so there is no base that would
            // make it a conflict. It stays, whichever side has it.
            None => Some(now.clone()).filter(|now| *now == K::ABSENT),
        })
    }

    /// The pair of `u` and `v`, and the side of `u` there.
    fn pair(
        &mut self,
        u: &'a Arc<VersionMeta>,
        v: &'a Arc<VersionMeta>,
    ) -> (&mut Split<'a>, usize) {
        let (new, old) = if u.seq > v.seq { (u, v) } else { (v, u) };
        let split = self.pairs.entry(numbers(u, v));
        let split = split.or_insert_with(|| Split::new(&[new], old));
        (split, usize::from(u.seq < v.seq))
    }

    /// Whether it is known without another step that `u` contains no change of the element that `v`
    /// lacks.
    fn adds_nothing<K: Kind>(
        &mut self,
        u: &'a Arc<VersionMeta>,
        v: &'a Arc<VersionMeta>,
        key: &K::Key,
    ) -> bool {
        let (split, side) = self.pair(u, v);
        split.is_unchanged::<K>(side, key)
    }

    /// Whether it is known without another step that `u` is out of date against `v`, or has the same
    /// value. The latter if `v` adds nothing either: then one of their best common ancestors has to
    /// contain all changes.
    fn is_behind<K: Kind>(
        &mut self,
        u: &'a Arc<VersionMeta>,
        v: &'a Arc<VersionMeta>,
        key: &K::Key,
    ) -> bool {
        self.adds_nothing::<K>(u, v, key) && {
            let best = self.pair(u, v).0.best.clone();
            best.iter().any(|b| {
                let mut others = best.iter().filter(|a| !Arc::ptr_eq(a, b));
                others.all(|a| self.adds_nothing::<K>(a, b, key))
            })
        }
    }

    /// Whether `u` and `v` have one best common ancestor and `u` has its value.
    fn is_as_before<K: Kind>(
        &mut self,
        u: &'a Arc<VersionMeta>,
        v: &'a Arc<VersionMeta>,
        key: &K::Key,
        known: &Known<'_, 'a, K::Value>,
    ) -> bool {
        let best = self.pair(u, v).0.best.clone();
        let [base] = best[..] else {
            return false;
        };
        let from = if is_descendant(base, u) { u } else { v };
        let there = self.value::<K>(from, key, known);
        let before = carried::<K>(from, &there, base, key);
        before == self.value::<K>(u, key, known)
    }

    fn value<K: Kind>(
        &mut self,
        version: &'a Arc<VersionMeta>,
        key: &K::Key,
        known: &Known<'_, 'a, K::Value>,
    ) -> K::Value {
        match known {
            Known::Sides => {
                let (ours, theirs) = (self.ours, self.theirs);
                let view = self.views.entry(version.seq).or_insert_with(|| {
                    let near = is_descendant(version, theirs.meta());
                    let snapshot = if near { theirs } else { ours };
                    View {
                        snapshot,
                        at: [snapshot.meta(), version],
                        ways: Default::default(),
                    }
                });
                view.value::<K>(&self.names, key)
            }
            Known::Above([u, v]) => {
                let (from, value) = if is_descendant(version, u.0) { u } else { v };
                carried::<K>(from, value, version, key)
            }
        }
    }

    /// The value that a merge of the versions `best` gives the element, `None` for a conflict; and the
    /// values that it was found from.
    fn base<K: Kind>(
        &mut self,
        element: &mut Element<'_, 'a, K>,
        best: &[&'a Arc<VersionMeta>],
        known: &Known<'_, 'a, K::Value>,
    ) -> Result<Decided<'a, K::Value>> {
        let key = element.key;
        // As a rule, one of them has the latest change, and it takes no more than that to see it.
        for look in [false, true] {
            let latest = best.iter().find(|v| {
                let mut others = best.iter().filter(|u| !Arc::ptr_eq(u, v));
                others.all(|u| {
                    self.is_behind::<K>(u, v, key)
                        || (look && self.is_as_before::<K>(u, v, key, known))
                })
            });
            if let Some(&version) = latest {
                let value = self.value::<K>(version, key, known);
                return Ok((vec![(version, value.clone())], Some(value)));
            }
        }
        let tips = best.iter().map(|&v| (v, self.value::<K>(v, key, known)));
        let tips: Tips<'a, K::Value> = tips.collect();
        let mut outdated = HashSet::new();
        for [u, v] in differing(&tips) {
            let below = self.pair(u.0, v.0).0.best.clone();
            if below.len() > 1 {
                let [by_u, by_v] = [(u, v), (v, u)].map(|(tip, other)| {
                    let (split, side) = self.pair(tip.0, other.0);
                    split.changed::<K>(side, key)
                });
                if by_u != by_v {
                    outdated.insert(if by_u { v.0.seq } else { u.0.seq });
                    continue;
                }
            }
            let pair = numbers(u.0, v.0);
            if !element.decided.contains_key(&pair) {
                if element.compared == MAX_PAIRS {
                    return Err(Error::LimitExceeded(format!(
                        "{} has changed on both sides again and again while they merged each other: \
                         more than {MAX_PAIRS} pairs of versions would have to be compared to find \
                         the value that they started from (give it one value on both sides, and \
                         merge then)",
                        K::name(self.theirs, key)
                    )));
                }
                element.compared += 1;
                let decided = self.base(element, &below, &Known::Above([u, v]))?;
                element.decided.insert(pair, decided);
            }
            let (_, base) = &element.decided[&pair];
            let tips = [u, v].into_iter();
            let old = tips.filter(|(_, value)| base.as_ref() == Some(value));
            outdated.extend(old.map(|(version, _)| version.seq));
        }
        let mut current = tips.iter().filter(|(v, _)| !outdated.contains(&v.seq));
        let base = current.next().map(|(_, value)| value);
        let base = base.filter(|base| current.all(|(_, value)| value == *base));
        let base = base.cloned();
        Ok((tips, base))
    }
}

impl<'k, 'a, K: Kind> Element<'k, 'a, K> {
    fn new(key: &'k K::Key) -> Self {
        Element {
            key,
            decided: HashMap::new(),
            compared: 0,
        }
    }

    /// For an element without a base: a value that it had in the common history and has on neither
    /// side `now`, from as near as possible. First the values that the versions `tips` started from,
    /// then their own, then the same for their ancestors.
    fn origin(&self, tips: &Tips<'a, K::Value>, now: [&K::Value; 2]) -> Option<K::Value> {
        let mut level = vec![tips];
        let mut seen = HashSet::new();
        while !level.is_empty() {
            let (mut bases, mut below) = (Vec::new(), Vec::new());
            for [u, v] in level.iter().flat_map(|tips| differing(tips)) {
                let pair = numbers(u.0, v.0);
                match self.decided.get(&pair) {
                    Some((_, Some(base))) => bases.push(base),
                    Some((ancestors, None)) if seen.insert(pair) => below.push(ancestors),
                    _ => {}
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
fn differing<'t, 'a, V: PartialEq>(
    tips: &'t Tips<'a, V>,
) -> impl Iterator<Item = [&'t (&'a Arc<VersionMeta>, V); 2]> {
    let pairs = tips.iter().enumerate();
    let pairs = pairs.flat_map(|(i, u)| tips[i + 1..].iter().map(move |v| [u, v]));
    pairs.filter(|[u, v]| u.1 != v.1)
}

#[cfg(test)]
mod tests;
