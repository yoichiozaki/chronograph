//! What merges have decided, for where they are made again.
//!
//! A merge that has settled conflicts ([`MergeOptions`]) has a content that does not follow from the two
//! versions alone. When [`crate::rebase`] and the others make it again, it must decide in the same way, but
//! it must not bring back what others have taken back since. So it is no commit with changes of its own.
//! It is made again as a merge, and what it has decided is found out from its content:
//!
//! * The two versions have the conflicts that the merge had, and its content shows what has become of each.
//!   If they give the same content with that, it is what the merge has decided ([`Decided::by`]).
//! * The decision holds where the same conflict comes up again: about the same thing, with the same on both
//!   sides.
//! * The commits before the merge are in conflict with what it has merged if the new base has that already.
//!   The merge has decided that as well, but after all of them, and seen from the other side. So they are
//!   made again on the version that was merged, and then the merge. If its content comes out, the conflicts
//!   on the way are decided like that ([`Merge::before`]).
//! * If no conflict asks for it, the merge changes itself what it has decided ([`Decisions::make_own`]): a
//!   value that neither side has had takes the place of what one of them had. And if the other side has won,
//!   and the new base has what it had, then that comes back if the commits before the merge have changed it
//!   without a conflict.
//!
//! Every other conflict is a new one, and the caller has to decide. So does a merge without conflicts leave it
//! to the caller what becomes of the commits before it: it has decided nothing.

use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::attrs::Value;
use crate::cancel::poll;
use crate::diff::{GraphDiff, commit_diff, diff};
use crate::error::Result;
use crate::graph::{Graph, Snapshot};
use crate::merge::{Conflict, Nodes, make_merge};
use crate::resolve::{Content, Element, MergeOptions, Pair, Resolution, Theirs, pair};
use crate::rewrite::{replay_by, version_of};
use crate::version::{VersionMeta, line_beyond};

/// What a conflict is about: its kind, the node or the edge, and an attribute or an end.
type About = (u8, Arc<str>, Option<Arc<str>>, String);

fn about(conflict: &Conflict, directed: bool) -> About {
    let element = |u: &str, v: Option<&String>| match v {
        Some(v) => {
            let (u, v) = pair(&u.into(), &v.as_str().into(), directed);
            (u, Some(v))
        }
        None => (u.into(), None),
    };
    let (kind, (u, v), what) = match conflict {
        Conflict::Edge { u, v, .. } => (0, element(u, Some(v)), ""),
        Conflict::NodeInUse { node, .. } => (1, element(node, None), ""),
        Conflict::MissingEndpoint { u, v, node } => (2, element(u, Some(v)), &**node),
        Conflict::Attribute { u, v, key, .. } => (3, element(u, v.as_ref()), &**key),
        Conflict::MissingAttributeTarget { u, v, key } => (4, element(u, v.as_ref()), &**key),
        Conflict::AttributesInUse { u, v, .. } => (5, element(u, v.as_ref()), ""),
    };
    (kind, u, v, what.into())
}

/// Whether both sides have the same in two conflicts about the same thing.
fn is_same(a: &Conflict, b: &Conflict) -> bool {
    match (a, b) {
        (
            Conflict::Edge { ours, theirs, .. },
            Conflict::Edge {
                ours: o, theirs: t, ..
            },
        ) => (ours, theirs) == (o, t),
        (
            Conflict::Attribute { ours, theirs, .. },
            Conflict::Attribute {
                ours: o, theirs: t, ..
            },
        ) => (ours, theirs) == (o, t),
        (Conflict::NodeInUse { edges, .. }, Conflict::NodeInUse { edges: e, .. }) => edges == e,
        (Conflict::AttributesInUse { keys, .. }, Conflict::AttributesInUse { keys: k, .. }) => {
            keys == k
        }
        _ => true,
    }
}

/// Conflicts, and what has become of each.
#[derive(Default)]
struct Table(HashMap<About, Vec<(Conflict, Resolution)>>);

impl Table {
    fn new(decisions: Vec<(Conflict, Resolution)>, directed: bool) -> Table {
        let mut table = Table::default();
        for (conflict, made) in decisions {
            poll();
            let about = about(&conflict, directed);
            table.0.entry(about).or_default().push((conflict, made));
        }
        table
    }

    fn get(&self, about: &About, conflict: &Conflict) -> Option<&Resolution> {
        let mut known = self.0.get(about)?.iter();
        let (_, made) = known.find(|(known, _)| is_same(known, conflict))?;
        Some(made)
    }
}

/// What a change set says of each element.
fn by_element(changes: &GraphDiff, directed: bool) -> HashMap<Element, GraphDiff> {
    let mut out: HashMap<Element, GraphDiff> = HashMap::new();
    let edge = |u: &Arc<str>, v: &Arc<str>| {
        poll();
        let (u, v) = pair(u, v, directed);
        (u, Some(v))
    };
    for n in &changes.added_nodes {
        let of = out.entry((n.clone(), None)).or_default();
        of.added_nodes.push(n.clone());
    }
    for n in &changes.removed_nodes {
        let of = out.entry((n.clone(), None)).or_default();
        of.removed_nodes.push(n.clone());
    }
    for change @ (u, v, _) in &changes.added_edges {
        let of = out.entry(edge(u, v)).or_default();
        of.added_edges.push(change.clone());
    }
    for change @ (u, v, _) in &changes.removed_edges {
        let of = out.entry(edge(u, v)).or_default();
        of.removed_edges.push(change.clone());
    }
    for change @ (u, v, ..) in &changes.weight_changes {
        let of = out.entry(edge(u, v)).or_default();
        of.weight_changes.push(change.clone());
    }
    for change @ (n, ..) in &changes.node_attr_changes {
        let of = out.entry((n.clone(), None)).or_default();
        of.node_attr_changes.push(change.clone());
    }
    for change @ (u, v, ..) in &changes.edge_attr_changes {
        let of = out.entry(edge(u, v)).or_default();
        of.edge_attr_changes.push(change.clone());
    }
    out
}

/// A merge that somebody has made, to find out what it has made of conflicts.
struct Outcome<'a> {
    content: Content<'a>,
    nodes: Nodes,
    /// Whether a side wins that has what the merge has. In RDF, it wins the triple with all annotations.
    /// Otherwise values are values.
    sides: bool,
    /// Whether the merge itself comes later, with the values that neither side has.
    later: bool,
}

impl Outcome<'_> {
    fn ends(&self, u: &str, v: &str) -> Pair {
        pair(&u.into(), &v.into(), self.content.is_directed())
    }

    fn weight(&self, u: &str, v: &str) -> Option<u64> {
        self.content.weight(&self.ends(u, v))
    }

    fn attr(&self, u: &str, v: &Option<String>, key: &str) -> Option<&Value> {
        let attrs = match v {
            Some(v) => self.content.edge_attrs(&self.ends(u, v)),
            None => self.content.node_attrs(u),
        };
        attrs?.get(key)
    }

    fn has(&self, id: &str) -> bool {
        self.content.find(id).is_some()
    }

    /// What has probably become of a conflict.
    fn of(&self, conflict: &Conflict) -> Resolution {
        let theirs_if = |theirs: bool| match theirs {
            true => Resolution::Theirs,
            false => Resolution::Ours,
        };
        match conflict {
            Conflict::Edge {
                u, v, ours, theirs, ..
            } => match self.weight(u, v) {
                weight if weight == *ours => Resolution::Ours,
                weight if weight == *theirs => Resolution::Theirs,
                // Until then, there is one that has a value to replace.
                _ if self.later => theirs_if(theirs.is_some()),
                weight => Resolution::Weight(weight),
            },
            Conflict::Attribute {
                u,
                v,
                key,
                ours,
                theirs,
                ..
            } => match self.attr(u, v, key) {
                value if self.sides && value == ours.as_ref() => Resolution::Ours,
                value if self.sides && value == theirs.as_ref() => Resolution::Theirs,
                _ if self.later => theirs_if(theirs.is_some()),
                value => Resolution::Value(value.cloned()),
            },
            // The node is there with one of its edges, or none of them can be.
            Conflict::NodeInUse { node, edges } => {
                let is_kept = edges.iter().any(|(u, v)| {
                    let other = if u == node { v } else { u };
                    self.weight(u, v).is_some() || !self.has(other)
                });
                theirs_if(!(self.has(node) && is_kept))
            }
            Conflict::MissingEndpoint { u, v, node } => {
                let other = if u == node { v } else { u };
                let is_kept = self.weight(u, v).is_some() || !self.has(other);
                theirs_if(self.has(node) && is_kept)
            }
            Conflict::MissingAttributeTarget { u, v, key } => {
                theirs_if(self.attr(u, v, key).is_some())
            }
            Conflict::AttributesInUse { u, v, keys } => {
                let is_kept = keys.iter().any(|key| self.attr(u, v, key).is_some());
                theirs_if(!is_kept)
            }
        }
    }

    /// Decisions with which `make` comes to the same as the merge. It tells the elements that differ, or
    /// `None` if it fails. The content does not tell everything about nodes: one can be there although a
    /// conflict was decided against it, because of another one. So decisions about nodes and their edges
    /// are turned round where the result differs, a few times.
    fn decisions(
        &self,
        mut make: impl FnMut(&mut MergeOptions<'_>) -> Option<HashSet<Element>>,
    ) -> Option<Vec<(Conflict, Resolution)>> {
        const ATTEMPTS: usize = 6;
        let directed = self.content.is_directed();
        // The decisions that are turned round, and those that have been for the sake of a node.
        let (mut turned, mut tried) = (HashSet::<About>::new(), HashSet::<About>::new());
        for _ in 0..ATTEMPTS {
            let mut decisions = Vec::new();
            let mut options = MergeOptions::from(self.nodes).with_resolver(|conflict| {
                let made = match self.of(conflict) {
                    made if !turned.contains(&about(conflict, directed)) => made,
                    Resolution::Ours => Resolution::Theirs,
                    _ => Resolution::Ours,
                };
                decisions.push((conflict.clone(), made.clone()));
                Ok(made)
            });
            let differing = make(&mut options)?;
            drop(options);
            if differing.is_empty() {
                return Some(decisions);
            }
            let wrong = self.wrong(&decisions, &differing, &mut tried);
            if wrong.is_empty() {
                return None;
            }
            for about in wrong {
                if !turned.remove(&about) {
                    turned.insert(about);
                }
            }
        }
        None
    }

    /// The decisions about nodes and their edges that are to be turned round if the result differs from the
    /// merge in these elements. A node comes with one of them, so one is turned for each that is missing.
    fn wrong(
        &self,
        decisions: &[(Conflict, Resolution)],
        differing: &HashSet<Element>,
        tried: &mut HashSet<About>,
    ) -> Vec<About> {
        let directed = self.content.is_directed();
        let mut keeps: HashMap<&str, Vec<(About, bool)>> = HashMap::new();
        for (conflict, made) in decisions {
            let (node, keeps_it) = match conflict {
                Conflict::MissingEndpoint { node, .. } => (node, *made == Resolution::Theirs),
                Conflict::NodeInUse { node, .. } => (node, *made == Resolution::Ours),
                _ => continue,
            };
            let of = keeps.entry(node).or_default();
            of.push((about(conflict, directed), keeps_it));
        }
        let mut wrong = Vec::new();
        for (node, conflicts) in keeps {
            if !differing.contains(&(node.into(), None)) {
                continue;
            }
            let kept = conflicts.iter().filter(|(_, keeps)| *keeps);
            if !self.has(node) {
                wrong.extend(kept.map(|(about, _)| about.clone()));
            } else if kept.count() == 0 {
                let mut others = conflicts.into_iter().map(|(about, _)| about);
                wrong.extend(others.find(|about| tried.insert(about.clone())));
            }
        }
        if wrong.is_empty() {
            let is_edge = |u: &str, v: &str| {
                let (u, v) = self.ends(u, v);
                differing.contains(&(u, Some(v)))
            };
            let by_edge = decisions.iter().filter(|(conflict, _)| match conflict {
                Conflict::MissingEndpoint { u, v, .. } => is_edge(u, v),
                Conflict::NodeInUse { edges, .. } => edges.iter().any(|(u, v)| is_edge(u, v)),
                _ => false,
            });
            wrong.extend(by_edge.map(|(conflict, _)| about(conflict, directed)));
        }
        wrong
    }
}

/// What one merge has decided about its conflicts.
pub(crate) struct Decided {
    /// The rule for nodes that it was made with.
    pub(crate) nodes: Nodes,
    pub(crate) decisions: Vec<(Conflict, Resolution)>,
}

impl Decided {
    /// What the commit `meta` of `snapshot`'s history, a merge of `merged` into `parent`, has decided.
    /// `None` if it cannot have been made by settling conflicts, one by one.
    pub(crate) fn by(
        snapshot: &Snapshot,
        meta: &VersionMeta,
        parent: &Snapshot,
        merged: &Snapshot,
    ) -> Option<Decided> {
        let directed = snapshot.is_directed();
        let version = version_of(snapshot, meta);
        let expected = by_element(&commit_diff(snapshot, meta), directed);
        let ways = [
            (Nodes::Explicit, true),
            (Nodes::Implied, true),
            (Nodes::Implied, false),
        ];
        ways.into_iter().find_map(|(nodes, sides)| {
            let outcome = Outcome {
                content: Content::of_snapshot(&version),
                nodes,
                sides,
                later: false,
            };
            let decisions = outcome.decisions(|options| {
                let commit = |w: &mut Graph| Ok(w.commit(""));
                let made = make_merge(parent, None, merged, options, commit).ok()?;
                let made = by_element(&commit_diff(&made, made.meta()), directed);
                let elements = expected.keys().chain(made.keys());
                let differing = elements.filter(|e| expected.get(*e) != made.get(*e));
                Some(differing.cloned().collect())
            })?;
            Some(Decided { nodes, decisions })
        })
    }
}

/// A merge that is made again, with what it has decided.
struct Merge<'p> {
    at: usize,
    meta: &'p VersionMeta,
    decisions: Table,
    before: OnceCell<Table>,
}

impl Merge<'_> {
    /// What it has decided about conflicts of the commits before it with the version that it merged:
    /// nothing if its content does not come out like that.
    fn before(&self, snapshot: &Snapshot, nodes: Nodes) -> &Table {
        self.before.get_or_init(|| {
            let decisions = self.try_before(snapshot, nodes).unwrap_or_default();
            Table::new(decisions, snapshot.is_directed())
        })
    }

    fn try_before(&self, snapshot: &Snapshot, nodes: Nodes) -> Option<Vec<(Conflict, Resolution)>> {
        let (parent, merged) = (self.meta.parent.as_ref()?, self.meta.merged.as_ref()?);
        let (version, onto) = (version_of(snapshot, self.meta), snapshot.rewind(merged));
        let mut path = line_beyond(merged, parent).ok()?;
        path.push(self.meta);
        let outcome = Outcome {
            content: Content::of_snapshot(&version),
            nodes,
            sides: true,
            later: true,
        };
        outcome.decisions(|options| {
            let find = |version: &Arc<VersionMeta>| Ok((snapshot.clone(), version.clone()));
            let made = replay_by(snapshot, &path, &onto, options, find, false).ok()?;
            let differing = diff(&made, &version).ok()?;
            Some(
                by_element(&differing, snapshot.is_directed())
                    .into_keys()
                    .collect(),
            )
        })
    }
}

/// What all merges have decided that are made again together with other commits of `snapshot`'s history.
pub(crate) struct Decisions<'p> {
    snapshot: &'p Snapshot,
    /// The rule for nodes that the commits are made again with.
    nodes: Nodes,
    /// Whether they also count for the commits before a merge.
    looks_ahead: bool,
    /// How many commits may still be made again to find out about those before a merge.
    budget: Cell<usize>,
    /// In the order of the commits.
    merges: Vec<Merge<'p>>,
}

impl<'p> Decisions<'p> {
    /// For `commits` commits.
    pub(crate) fn new(
        snapshot: &'p Snapshot,
        commits: usize,
        nodes: Nodes,
        looks_ahead: bool,
    ) -> Self {
        Decisions {
            snapshot,
            nodes,
            looks_ahead,
            budget: Cell::new(4 * commits + 100),
            merges: Vec::new(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.merges.is_empty()
    }

    /// Adds the merge `meta`, which is the commit number `at`, after those before it. It has had conflicts
    /// by the rule for nodes that the commits are made again with.
    pub(crate) fn add(
        &mut self,
        at: usize,
        meta: &'p VersionMeta,
        decisions: Vec<(Conflict, Resolution)>,
    ) {
        self.merges.push(Merge {
            at,
            meta,
            decisions: Table::new(decisions, self.snapshot.is_directed()),
            before: OnceCell::new(),
        });
    }

    /// What has been decided about a conflict of the commit number `at`: by itself, or by a later merge.
    fn find(&self, at: usize, conflict: &Conflict) -> Option<&Resolution> {
        let about = about(conflict, self.snapshot.is_directed());
        let from = self.merges.partition_point(|merge| merge.at < at);
        for merge in &self.merges[from..] {
            poll();
            let table = if merge.at == at {
                &merge.decisions
            } else if self.looks_ahead && self.can_try(merge) {
                merge.before(self.snapshot, self.nodes)
            } else {
                break;
            };
            if let Some(made) = table.get(&about, conflict) {
                return Some(made);
            }
        }
        None
    }

    /// Whether there is enough left to look at the commits before the merge, or this has been done.
    fn can_try(&self, merge: &Merge<'_>) -> bool {
        let (left, needed) = (self.budget.get(), merge.at + 1);
        let is_known = merge.before.get().is_some();
        if !is_known && needed <= left {
            self.budget.set(left - needed);
        }
        is_known || needed <= left
    }

    /// `options` for the commit number `at`. They are asked where nothing is decided.
    pub(crate) fn options<'o>(
        &'o self,
        at: usize,
        options: &'o mut MergeOptions<'_>,
    ) -> MergeOptions<'o> {
        MergeOptions::from(options.nodes).with_resolver(move |conflict| {
            match self.find(at, conflict) {
                Some(made) => Ok(made.clone()),
                None => options.ask(conflict),
            }
        })
    }

    /// Makes the changes in `w` that the merge number `at` makes itself: `w` is the new base `onto` with
    /// the commits before the merge and with what it brings of `theirs`. Whether there are any.
    pub(crate) fn make_own(
        &self,
        at: usize,
        w: &mut Graph,
        onto: &Snapshot,
        theirs: &Snapshot,
        options: &mut MergeOptions<'_>,
    ) -> Result<bool> {
        let Ok(merge) = self.merges.binary_search_by_key(&at, |merge| merge.at) else {
            return Ok(false);
        };
        let (mut conflicts, mut decisions) = (Vec::new(), Vec::new());
        let mut disputed = GraphDiff::default();
        let (now, before) = (Content::of_graph(w), Content::of_snapshot(onto));
        let ends = |u: &str, v: &str| pair(&u.into(), &v.into(), now.is_directed());
        for (conflict, made) in self.merges[merge].decisions.0.values().flatten() {
            poll();
            let mut conflict = conflict.clone();
            let own = match (&mut conflict, made) {
                (
                    Conflict::Edge {
                        u, v, ours, theirs, ..
                    },
                    made,
                ) => {
                    let ends = ends(u, v);
                    let value = match made {
                        Resolution::Weight(value) => Some(value),
                        Resolution::Theirs => None,
                        _ => continue,
                    };
                    let held = now.weight(&ends);
                    let own = Own::of(&held, &before.weight(&ends), [ours, theirs], value);
                    if let (Own::Disputed, Some(value)) = (&own, value) {
                        let (u, v) = ends;
                        match (*ours, *value) {
                            (None, Some(w)) => disputed.added_edges.push((u, v, w)),
                            (Some(w), None) => disputed.removed_edges.push((u, v, w)),
                            (Some(a), Some(b)) => disputed.weight_changes.push((u, v, a, b)),
                            (None, None) => {}
                        }
                    }
                    *ours = held;
                    own
                }
                (
                    Conflict::Attribute {
                        u,
                        v,
                        key,
                        ours,
                        theirs,
                        ..
                    },
                    made,
                ) => {
                    let ends = v.as_ref().map(|v| ends(u, v));
                    let value = match made {
                        Resolution::Value(value) => Some(value),
                        Resolution::Theirs => None,
                        _ => continue,
                    };
                    let [held, was] = [&now, &before].map(|content| {
                        let attrs = match &ends {
                            Some(ends) => content.edge_attrs(ends),
                            None => content.node_attrs(u),
                        };
                        attrs.and_then(|attrs| attrs.get(&**key)).cloned()
                    });
                    let own = Own::of(&held, &was, [ours, theirs], value);
                    if let (Own::Disputed, Some(value)) = (&own, value) {
                        let (key, from, to) = ((**key).into(), ours.clone(), value.clone());
                        match ends {
                            Some((u, v)) => disputed.edge_attr_changes.push((u, v, key, from, to)),
                            None => disputed
                                .node_attr_changes
                                .push(((**u).into(), key, from, to)),
                        }
                    }
                    *ours = held;
                    own
                }
                _ => continue,
            };
            if let Own::Made = own {
                conflicts.push(conflict);
                decisions.push(made.clone());
            }
        }
        if conflicts.is_empty() && disputed.is_empty() {
            return Ok(false);
        }
        let mut decisions = decisions.into_iter();
        let mut rule = MergeOptions::from(options.nodes)
            .with_resolver(|_| Ok(decisions.next().expect("one for each conflict")));
        let theirs = || theirs.clone();
        let settled = w.settled(
            &GraphDiff::default(),
            conflicts,
            Theirs::Version(&theirs),
            &mut rule,
        )?;
        w.apply_elements(&settled, options.nodes)?;
        w.combine(&disputed, Theirs::Changes(&disputed), options)?;
        Ok(true)
    }
}

/// What a merge that is made again does itself about a value that it has decided.
enum Own {
    Nothing,
    Made,
    /// Somebody else has changed it as well.
    Disputed,
}

impl Own {
    /// `held` is what there is now, `before` what the new base has, and `made` the value of the merge if it is
    /// neither of the `sides`, `ours` and `theirs`. Otherwise it is that of `theirs`.
    fn of<T: PartialEq>(held: &T, before: &T, sides: [&T; 2], made: Option<&T>) -> Own {
        let [ours, theirs] = sides;
        match made {
            Some(made) if held == made => Own::Nothing,
            Some(_) if held == ours || held == theirs => Own::Made,
            Some(_) => Own::Disputed,
            // The new base has it from `theirs`, and the commits before the merge have changed it once more.
            None if before == theirs && held == ours => Own::Made,
            None => Own::Nothing,
        }
    }
}
