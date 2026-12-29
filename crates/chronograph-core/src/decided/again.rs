//! What a merge that is made again makes of what it has amended ([`super::Merge`]).
//!
//! That holds where both sides have what the merge has seen of them. One side is the version that it is made on.
//! The other side is the version merged, with what the new base has made of that since: what has been taken
//! back there is not there any more.
//!
//! * A value comes out as it did if it is like that on both sides.
//! * A node or an edge that the first side had removed is there because of what the other side has made of it.
//!   So it comes back if one of these things is as it was, and then with everything that the other side has
//!   of it by now. If the commits before the merge have been in conflict with one of these things, and the
//!   caller has decided against it, then this counts.
//! * If it is there anyway, because the caller has decided so or somebody has made it again, then everything
//!   that it has is a value by itself. So is what the merge has left out of it.
//! * A node or an edge that goes takes along what hangs on it. If something of that is new, it is a conflict.
//!
//! What neither side had is a change of the merge itself. If it does not come out like that, it is made by the
//! three-way rule, as on a commit after the merge. If the first side had removed what has such a value, the
//! value speaks for it as long as the other side has it.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::{Answers, Merge, Part, edge, ends, name, node};
use crate::attrs::Value;
use crate::cancel::poll;
use crate::diff::{EdgeAttrDiff, GraphDiff};
use crate::error::Result;
use crate::graph::{Graph, Snapshot};
use crate::merge::{Conflict, Nodes};
use crate::merge_base::incoming;
use crate::rdf::annotations::{Place, Reader, made_equal, says_the_same, triple_of};
use crate::resolve::{Content, Element, MergeOptions, Pair, Resolution, Theirs, pair};

/// What a version has as a [`Part`].
#[derive(Clone, PartialEq)]
enum Held {
    Node,
    Weight(u64),
    Value(Value),
}

fn held(content: &Content<'_>, (of, key): &Part) -> Option<Held> {
    match (key, ends(of)) {
        (Some(key), _) => content.attr(of, key).cloned().map(Held::Value),
        (None, Some(ends)) => content.weight(&ends).map(Held::Weight),
        (None, None) => content.has(of).then_some(Held::Node),
    }
}

/// The parts that a change set changes. For what it takes away, that is with what was there.
struct Brought<'d> {
    nodes: HashSet<Arc<str>>,
    edges: HashMap<Pair, Option<u64>>,
    values: HashMap<(Element, Arc<str>), Option<&'d Value>>,
}

impl<'d> Brought<'d> {
    fn new(d: &'d GraphDiff, directed: bool, multi: bool) -> Self {
        let ends = |u: &Arc<str>, v: &Arc<str>| {
            poll();
            pair(u, v, directed)
        };
        // A pair of nodes with many parallel edges can have the same weight as before.
        let records = d.edge_attr_changes.iter().filter(|_| multi);
        let edges = records.map(|(u, v, ..)| (ends(u, v), None));
        let edges = edges.chain(d.added_edges.iter().map(|(u, v, _)| (ends(u, v), None)));
        let changed = d.weight_changes.iter();
        let edges = edges.chain(changed.map(|(u, v, ..)| (ends(u, v), None)));
        let removed = d.removed_edges.iter();
        let edges = edges.chain(removed.map(|(u, v, weight)| (ends(u, v), Some(*weight))));
        fn gone<'d>(before: &'d Option<Value>, after: &Option<Value>) -> Option<&'d Value> {
            before.as_ref().filter(|_| after.is_none())
        }
        let of_nodes = d.node_attr_changes.iter();
        let of_nodes =
            of_nodes.map(|(id, key, before, after)| ((node(id), key.clone()), gone(before, after)));
        let of_edges = d.edge_attr_changes.iter();
        let of_edges = of_edges.map(|(u, v, key, before, after)| {
            ((edge(&ends(u, v)), key.clone()), gone(before, after))
        });
        let nodes = d.added_nodes.iter().chain(&d.removed_nodes);
        Brought {
            nodes: nodes.cloned().collect(),
            edges: edges.collect(),
            values: of_nodes.chain(of_edges).collect(),
        }
    }

    fn has(&self, (of, key): &Part) -> bool {
        match (key, ends(of)) {
            (Some(key), _) => self.values.contains_key(&(of.clone(), key.clone())),
            (None, Some(ends)) => self.edges.contains_key(&ends),
            (None, None) => self.nodes.contains(&of.0),
        }
    }

    /// Whether it takes away what is there now.
    fn takes(&self, (of, key): &Part, now: &Held) -> bool {
        match (key, ends(of), now) {
            (Some(key), _, Held::Value(now)) => {
                self.values.get(&(of.clone(), key.clone())) == Some(&Some(now))
            }
            (None, Some(ends), Held::Weight(now)) => self.edges.get(&ends) == Some(&Some(*now)),
            _ => false,
        }
    }
}

/// What some elements become.
#[derive(Default)]
struct Outcome {
    nodes: BTreeMap<Arc<str>, bool>,
    /// Not for a multigraph: there, the parallel edges are values.
    weights: BTreeMap<Pair, Option<u64>>,
    values: BTreeMap<(Element, Arc<str>), Option<Value>>,
}

impl Outcome {
    /// An element of `now` goes, with everything that it has.
    fn remove(&mut self, of: &Element, now: &Content<'_>) {
        poll();
        for key in now.attrs(of).into_iter().flat_map(|attrs| attrs.keys()) {
            self.values.insert((of.clone(), key.clone()), None);
        }
        if let Some(ends) = ends(of) {
            self.weights.insert(ends, None);
            return;
        }
        self.nodes.insert(of.0.clone(), false);
        for ends in now.edges_at(&of.0) {
            self.remove(&edge(&ends), now);
        }
    }

    /// The change set that makes of `now` what they become. An edge needs its ends if nodes are `entities`, and an
    /// attribute its edge or its node.
    fn changes(self, now: &Content<'_>, entities: bool) -> GraphDiff {
        let has_node = |id: &Arc<str>| {
            let then = self.nodes.get(id).copied();
            !entities || then.unwrap_or_else(|| now.has(&node(id)))
        };
        let has_edge = |ends: &Pair| {
            let weight = || {
                let then = self.weights.get(ends).copied();
                then.unwrap_or_else(|| now.weight(ends))
            };
            has_node(&ends.0) && has_node(&ends.1) && (now.is_multi() || weight().is_some())
        };
        let mut out = GraphDiff::default();
        for (id, then) in &self.nodes {
            match (now.has(&node(id)), then) {
                (false, true) => out.added_nodes.push(id.clone()),
                (true, false) => out.removed_nodes.push(id.clone()),
                _ => {}
            }
        }
        let weights = self.weights.iter().filter(|_| !now.is_multi());
        for (ends @ (u, v), weight) in weights {
            poll();
            let (u, v) = (u.clone(), v.clone());
            match (now.weight(ends), weight.filter(|_| has_edge(ends))) {
                (None, Some(w)) => out.added_edges.push((u, v, w)),
                (Some(w), None) => out.removed_edges.push((u, v, w)),
                (Some(a), Some(b)) if a != b => out.weight_changes.push((u, v, a, b)),
                _ => {}
            }
        }
        for ((of, key), value) in &self.values {
            poll();
            let is_there = ends(of).map_or_else(|| has_node(&of.0), |ends| has_edge(&ends));
            let before = now.attr(of, key).cloned();
            let after = value.clone().filter(|_| is_there);
            if before == after {
                continue;
            }
            let (id, key) = (of.0.clone(), key.clone());
            match &of.1 {
                Some(v) => (out.edge_attr_changes).push((id, v.clone(), key, before, after)),
                None => out.node_attr_changes.push((id, key, before, after)),
            }
        }
        out
    }
}

/// A merge that is made again.
pub(super) struct Again<'a> {
    merge: &'a Merge,
    /// Its versions then, see [`Merge`].
    ours: Content<'a>,
    theirs: Content<'a>,
    made: Content<'a>,
    plain: Content<'a>,
    /// The version that it is made on now, and the new base of all commits.
    tip: &'a Snapshot,
    onto: &'a Snapshot,
    /// The version merged, and what comes of it now.
    merged: &'a Snapshot,
    brought: Brought<'a>,
    /// The new base with everything that the version merged has beside it: the other side.
    other: OnceCell<Graph>,
    answers: &'a Answers,
    nodes: Nodes,
}

impl<'a> Again<'a> {
    pub(super) fn new(
        merge: &'a Merge,
        [tip, onto, merged]: [&'a Snapshot; 3],
        brought: &'a GraphDiff,
        answers: &'a Answers,
        nodes: Nodes,
    ) -> Self {
        Again {
            merge,
            ours: Content::of_snapshot(&merge.ours),
            theirs: Content::of_snapshot(&merge.theirs),
            made: Content::of_snapshot(&merge.made),
            plain: Content::of_snapshot(&merge.plain),
            tip,
            onto,
            merged,
            brought: Brought::new(brought, tip.is_directed(), tip.is_multigraph()),
            other: OnceCell::new(),
            answers,
            nodes,
        }
    }

    /// What it has amended and what holds of that, as a change set for `w`, and what it has changed itself.
    pub(super) fn changes(&self, w: &Graph) -> Result<(GraphDiff, GraphDiff)> {
        let mut making = Making {
            again: self,
            w,
            now: Content::of_graph(w),
            come: HashSet::new(),
            go: HashSet::new(),
            done: HashSet::new(),
            out: Outcome::default(),
            own: GraphDiff::default(),
        };
        making.nodes()?;
        if !w.is_multigraph() {
            making.edges()?;
        } else if w.is_directed() && !self.merge.entities {
            making.triples()?;
        }
        making.values()?;
        let Making { now, out, own, .. } = making;
        Ok((out.changes(&now, self.merge.entities), own))
    }

    /// Whether the merge has known what something has now: one of the versions that it has seen or could have
    /// made has it, or what the merge brings takes it away.
    fn has_known(&self, part: &Part, now: Held) -> bool {
        let mut known = [&self.ours, &self.theirs, &self.plain].into_iter();
        known.any(|version| held(version, part).as_ref() == Some(&now))
            || self.brought.takes(part, &now)
    }

    /// The other side: what the new base and the version merged are together.
    fn other(&self) -> Result<Content<'_>> {
        Ok(Content::of_graph(self.other_graph()?))
    }

    fn other_graph(&self) -> Result<&Graph> {
        if self.other.get().is_none() {
            let incoming = incoming(self.onto, None, self.merged, self.nodes)?;
            let changes = incoming.changes(self.onto, self.merged);
            let mut w = self.onto.branch();
            let mut first = MergeOptions::from(self.nodes).with_resolution(Resolution::Ours);
            let merged = || self.merged.clone();
            w.apply_settled(&changes, Theirs::Version(&merged), &mut first)?;
            let _ = self.other.set(w);
        }
        Ok(self.other.get().expect("it has just been made"))
    }

    /// Whether the version that the merge is made on has this like the one that it was made on.
    fn is_ours(&self, part: &Part) -> bool {
        held(&Content::of_snapshot(self.tip), part) == held(&self.ours, part)
    }

    /// Whether the other side has this like the version merged: the merge brings it, or it is there already. If
    /// the version merged has nothing for want of an edge or a node to have it, the other side has to lack
    /// that, too.
    fn is_theirs(&self, part: &Part) -> Result<bool> {
        if self.brought.has(part) {
            return Ok(true);
        }
        let (of, key) = part;
        let nodes = ends(of).into_iter().flat_map(|(u, v)| [node(&u), node(&v)]);
        let own = key.as_ref().map(|_| of.clone());
        for of in nodes.chain(own) {
            let is_missing = self.merge.is_entity(&of) && !self.theirs.has(&of);
            let there = (of, None);
            if is_missing && !self.brought.has(&there) && self.other()?.has(&there.0) {
                return Ok(false);
            }
        }
        Ok(held(&self.other()?, part) == held(&self.theirs, part))
    }

    /// Whether the merge has to have an element that it would not have if every conflict were decided for
    /// `ours`. If `ours` had removed it, that is so because of what `theirs` had made of it.
    fn is_back(&self, part: &Part) -> Result<bool> {
        let (of, _) = part;
        match self.merge.absent.get(of) {
            Some(conflicts) if !self.ours.has(of) => {
                for &number in conflicts {
                    if self.speaks_for(of, &self.merge.conflicts[number])? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            _ => self.is_theirs(part),
        }
    }

    /// Whether the other side still has what `theirs` had made of an element, or of what hangs on it, in this
    /// conflict. The commits before the merge have been in conflict with that if the new base has it. If it
    /// was the caller who has decided about it, that counts.
    fn speaks_for(&self, of: &Element, conflict: &Conflict) -> Result<bool> {
        let (_, about, _) = name(conflict, self.tip.is_directed());
        let part = match conflict {
            Conflict::Edge { .. } | Conflict::MissingEndpoint { .. } => (about, None),
            Conflict::Attribute { key, .. } | Conflict::MissingAttributeTarget { key, .. } => {
                (about, Some(key.as_str().into()))
            }
            // Here it is `ours` that has made something of it.
            Conflict::NodeInUse { .. } | Conflict::AttributesInUse { .. } => return Ok(false),
        };
        if self.brought.has(&part) {
            return Ok(true);
        }
        let is_whole = matches!(conflict, Conflict::MissingEndpoint { .. });
        let ends = ends(&part.0).filter(|_| is_whole);
        let is_same = |now: Content<'_>| match &ends {
            Some(ends) => now.edge(ends) == self.theirs.edge(ends),
            None => held(&now, &part) == held(&self.theirs, &part),
        };
        let is_answered = self.answers.uses.contains(&(of.clone(), part.clone()));
        if !is_whole && self.is_own(&part) {
            return Ok(!is_answered && self.other()?.has(&part.0));
        }
        let is_known = is_answered && is_same(Content::of_snapshot(self.onto));
        Ok(!is_known && is_same(self.other()?))
    }

    /// Whether the merge has a value here that neither side had.
    fn is_own(&self, part: &Part) -> bool {
        let made = held(&self.made, part);
        made.is_some() && made != held(&self.ours, part) && made != held(&self.theirs, part)
    }

    /// What an element that comes back has as this part: what the merge has. If that is what `theirs` had, it is
    /// what the other side has by now, provided that it `knows` the element. If the caller has decided that
    /// the element goes in spite of it, that holds for this part.
    fn carried(&self, of: &Element, part: &Part, knows: bool) -> Result<Option<Held>> {
        let made = held(&self.made, part);
        if self.answers.uses.contains(&(of.clone(), part.clone())) {
            return Ok(None);
        }
        if knows && !self.brought.has(part) && made == held(&self.theirs, part) {
            return Ok(held(&self.other()?, part));
        }
        Ok(made)
    }

    /// Whether the caller has decided about this in the merge that is being made, or about whether there is something
    /// to have it.
    fn is_answered(&self, part: &Part) -> bool {
        let elements = &self.answers.elements;
        let with_end = |(u, v): Pair| elements.contains(&node(&u)) || elements.contains(&node(&v));
        self.answers.values.contains(part)
            || elements.contains(&part.0)
            || ends(&part.0).is_some_and(with_end)
    }
}

/// The changes that it makes in a workspace.
struct Making<'m, 'a> {
    again: &'m Again<'a>,
    w: &'m Graph,
    now: Content<'m>,
    /// The nodes that come and those that go, with everything that hangs on them.
    come: HashSet<Arc<str>>,
    go: HashSet<Arc<str>>,
    /// Parallel edges of triples, which are looked at as a whole.
    done: HashSet<Place>,
    out: Outcome,
    own: GraphDiff,
}

impl Making<'_, '_> {
    fn nodes(&mut self) -> Result<()> {
        let (again, merge) = (self.again, self.again.merge);
        for id in &merge.amended.added_nodes {
            poll();
            let part = (node(id), None);
            if !merge.entities && !again.made.is_alone(id) {
                continue; // it comes with what it has
            }
            if again.is_ours(&part) && again.is_back(&part)? {
                self.out.nodes.insert(id.clone(), true);
                if merge.entities {
                    self.come.insert(id.clone());
                }
            } else if merge.entities && self.now.has(&part.0) {
                self.leave_out(&part.0)?;
            } else if !again.ours.has(&part.0) && !again.theirs.has(&part.0) {
                self.own.added_nodes.push(id.clone());
            }
        }
        for id in self.come.clone() {
            self.bring(&id)?;
        }
        let mut taken = HashSet::new();
        for id in &merge.amended.removed_nodes {
            poll();
            let part = (node(id), None);
            let of = &part.0;
            let holds = again.is_ours(&part) && again.is_theirs(&part)?;
            if !merge.entities {
                if holds {
                    self.out.nodes.insert(id.clone(), false);
                }
                continue;
            }
            // (One that leads back to the node is there twice.)
            let mut edges: BTreeSet<Element> = self.now.edges_at(id).iter().map(edge).collect();
            let mut all = std::iter::once(of).chain(&edges);
            let is_kept = all.any(|of| again.answers.kept.contains(of));
            let is_own = again.ours.has(of) && again.theirs.has(of);
            if is_kept || !(holds || is_own) {
                continue;
            }
            let all = edges.len();
            edges.retain(|of| self.is_known(of));
            if holds && self.is_known(of) && edges.len() == all {
                self.go.insert(id.clone());
                self.out.remove(of, &self.now);
            } else if again.nodes == Nodes::Explicit {
                // Somebody has made something else of it: that is a conflict with the removal.
                self.go.insert(id.clone());
                self.own.removed_nodes.push(id.clone());
                self.take_known(of);
                // Its other end can go, too.
                edges.retain(|of| taken.insert(of.clone()));
                for of in &edges {
                    let ends = ends(of).expect("an edge");
                    let weight = self.now.weight(&ends).expect("it is there");
                    if !self.now.is_multi() {
                        self.own.removed_edges.push((ends.0, ends.1, weight));
                    }
                    self.take_known(of);
                }
            }
        }
        Ok(())
    }

    /// The attributes of an element, or its parallel edges, that the merge has known or not.
    fn attrs(&self, of: &Element, known: bool) -> Vec<(Arc<str>, Value)> {
        let attrs = self.now.attrs(of).into_iter().flat_map(|a| a.iter());
        let attrs = attrs.filter(|(key, value)| {
            let part = (of.clone(), Some((*key).clone()));
            self.again.has_known(&part, Held::Value((*value).clone())) == known
        });
        attrs.map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// Whether the merge has known everything that an edge or a node has now.
    fn is_known(&self, of: &Element) -> bool {
        let weight = ends(of).filter(|_| !self.now.is_multi());
        let weight = weight.and_then(|ends| self.now.weight(&ends));
        let part = (of.clone(), None);
        weight.is_none_or(|weight| self.again.has_known(&part, Held::Weight(weight)))
            && self.attrs(of, false).is_empty()
    }

    /// Adds to the changes of the merge itself that the attributes of an element go which the merge has known.
    fn take_known(&mut self, of: &Element) {
        for (key, value) in self.attrs(of, true) {
            let (id, before) = (of.0.clone(), Some(value));
            match &of.1 {
                Some(v) => (self.own.edge_attr_changes).push((id, v.clone(), key, before, None)),
                None => self.own.node_attr_changes.push((id, key, before, None)),
            }
        }
    }

    /// Gives an element that comes back its attributes. In a multigraph, those of an edge are the parallel edges,
    /// which come back with the node `with`.
    fn give(&mut self, of: &Element, with: &Element, knows: bool) -> Result<()> {
        let other = self.again.other()?;
        let attrs = [self.again.made.attrs(of), other.attrs(of)];
        let keys = attrs.into_iter().flatten().flat_map(|attrs| attrs.keys());
        for key in keys.collect::<BTreeSet<_>>() {
            let part = (of.clone(), Some(key.clone()));
            let value = match self.again.carried(with, &part, knows)? {
                Some(Held::Value(value)) => Some(value),
                _ => None,
            };
            self.out.values.insert((of.clone(), key.clone()), value);
        }
        Ok(())
    }

    /// Gives a node that comes back its attributes and its edges.
    fn bring(&mut self, id: &Arc<str>) -> Result<()> {
        let (again, with) = (self.again, node(id));
        let other = again.other()?;
        self.give(&with, &with, other.has(&with))?;
        let edges = [&again.made, &other].map(|version| version.edges_at(id));
        for ends in edges.into_iter().flatten().collect::<BTreeSet<Pair>>() {
            poll();
            let of = edge(&ends);
            // An end that comes back can be missing on the other side.
            let is_known = |id: &Arc<str>| !self.come.contains(id) || other.has(&node(id));
            let knows = is_known(&ends.0) && is_known(&ends.1);
            if self.now.is_multi() {
                self.give(&of, &with, knows)?;
            } else if let Some(Held::Weight(weight)) =
                again.carried(&with, &(of.clone(), None), knows)?
            {
                self.out.weights.insert(ends, Some(weight));
                self.give(&of, &of, knows && other.has(&of))?;
            }
        }
        Ok(())
    }

    /// Takes away what the merge has left out of a node or an edge that `theirs` had, where this is there without
    /// having come with the merge.
    fn leave_out(&mut self, of: &Element) -> Result<()> {
        let again = self.again;
        let attrs = again.theirs.attrs(of).into_iter();
        for key in attrs.flat_map(|attrs| attrs.keys()) {
            let part = (of.clone(), Some(key.clone()));
            let is_left_out = again.made.attr(of, key).is_none();
            if is_left_out && again.is_ours(&part) && again.is_theirs(&part)? {
                self.out.values.insert((of.clone(), key.clone()), None);
            }
        }
        if ends(of).is_some() {
            return Ok(());
        }
        for ends in again.theirs.edges_at(&of.0) {
            poll();
            let part = (edge(&ends), None);
            let of = &part.0;
            if self.now.is_multi() {
                self.leave_out(of)?;
            } else if !again.made.has(of)
                && !again.answers.kept.contains(of)
                && again.is_ours(&part)
                && again.is_theirs(&part)?
            {
                self.out.remove(of, &self.now);
            }
        }
        Ok(())
    }

    /// Whether an edge comes with one of its ends.
    fn follows(&self, (u, v): &Pair) -> bool {
        self.come.contains(u) || self.come.contains(v)
    }

    /// Whether an edge that the merge does not have goes with one of its ends, or stays with it, because the merge
    /// has nothing against the edge itself.
    fn is_with_end(&self, ends @ (u, v): &Pair) -> bool {
        let merge = self.again.merge;
        let goes = self.go.contains(u) || self.go.contains(v);
        let removed = &merge.amended.removed_nodes;
        let was_removed = |id: &Arc<str>| merge.entities && removed.binary_search(id).is_ok();
        goes || (!merge.edges.contains(ends) && (was_removed(u) || was_removed(v)))
    }

    fn edges(&mut self) -> Result<()> {
        let (again, merge) = (self.again, self.again.merge);
        let edges = merge.amended.added_edges.iter();
        let edges = edges
            .chain(&merge.amended.removed_edges)
            .map(|(u, v, _)| (u, v));
        let changed = merge.amended.weight_changes.iter();
        let edges = edges.chain(changed.map(|(u, v, ..)| (u, v)));
        for (u, v) in edges {
            poll();
            let ends = (u.clone(), v.clone());
            if self.is_with_end(&ends) {
                continue;
            }
            let part = (edge(&ends), None);
            let of = &part.0;
            let [o, t, m] = [&again.ours, &again.theirs, &again.made].map(|v| v.weight(&ends));
            let comes = m.is_some() && again.plain.weight(&ends).is_none();
            if comes && o.is_none() && self.follows(&ends) {
                continue; // it has come with the node
            }
            let holds = again.is_ours(&part)
                && match comes {
                    true => again.is_back(&part)?,
                    false => again.is_theirs(&part)?,
                };
            if holds {
                if comes {
                    let knows = again.other()?.has(of);
                    let weight = match again.carried(of, &part, knows)? {
                        Some(Held::Weight(weight)) => Some(weight),
                        _ => m,
                    };
                    self.out.weights.insert(ends, weight);
                    self.give(of, of, knows)?;
                } else if m.is_some() {
                    self.out.weights.insert(ends, m);
                } else if !again.answers.kept.contains(of) {
                    self.out.remove(of, &self.now);
                }
                continue;
            }
            if comes && self.now.has(of) {
                self.leave_out(of)?;
            }
            if m != o && m != t && !again.is_answered(&part) {
                let (u, v) = ends;
                match (o, m) {
                    (Some(a), Some(b)) => self.own.weight_changes.push((u, v, a, b)),
                    (Some(a), None) => {
                        self.own.removed_edges.push((u, v, a));
                        self.take_known(of);
                    }
                    // Nobody has the edge any more, or nobody has had it.
                    (None, Some(w)) => match t {
                        Some(before) => self.own.weight_changes.push((u, v, before, w)),
                        None => self.own.added_edges.push((u, v, w)),
                    },
                    (None, None) => {}
                }
            }
        }
        Ok(())
    }

    /// The attributes of what is there with and without the amendments, and parallel edges.
    fn values(&mut self) -> Result<()> {
        let (again, merge, multi) = (self.again, self.again.merge, self.now.is_multi());
        let of_nodes = merge.amended.node_attr_changes.iter();
        let of_nodes = of_nodes.map(|(id, key, ..)| (node(id), key));
        let of_edges = merge.amended.edge_attr_changes.iter();
        let of_edges = of_edges.map(|(u, v, key, ..)| ((u.clone(), Some(v.clone())), key));
        for (of, key) in of_nodes.chain(of_edges) {
            poll();
            let part = (of.clone(), Some(key.clone()));
            let [o, t, m] = [&again.ours, &again.theirs, &again.made].map(|v| held(v, &part));
            let is_own = m != o && m != t && !again.is_answered(&part);
            match ends(&of) {
                Some(ends) if multi => {
                    let place = (ends.0.clone(), ends.1.clone(), key.clone());
                    let has_come = o.is_none() && self.follows(&ends);
                    if self.done.contains(&place) || self.is_with_end(&ends) || has_come {
                        continue;
                    }
                }
                None if !merge.entities => {}
                _ if again.plain.has(&of) == again.made.has(&of) => {}
                // It has come with its attributes. If not, it can be there for another reason.
                _ if again.made.has(&of) => {
                    let has_come = match ends(&of) {
                        Some(ends) => self.out.weights.contains_key(&ends),
                        None => self.come.contains(&of.0),
                    };
                    if has_come {
                        continue;
                    }
                }
                // It goes with its attributes. If it stays after all, what has been decided about one of them holds
                // for that.
                _ => {
                    let goes = of.1.is_some() || self.go.contains(&of.0);
                    if goes || !merge.values.contains(&part) {
                        continue;
                    }
                }
            }
            let is_new = merge.is_entity(&of) && !again.ours.has(&of);
            let is_there = !is_new || self.now.has(&of);
            if is_there && again.is_ours(&part) && again.is_theirs(&part)? {
                let value = match m {
                    Some(Held::Value(value)) => Some(value),
                    _ => None,
                };
                self.out.values.insert((of, key.clone()), value);
            } else if is_own {
                // Where nobody has the value or its element any more, that is in conflict with what `theirs` had.
                let is_gone = o.is_none() && held(&again.other()?, &part).is_none();
                self.change((of, key.clone()), if is_new || is_gone { t } else { o }, m);
            }
        }
        Ok(())
    }

    /// Adds a value to the changes of the merge itself.
    fn change(
        &mut self,
        (of, key): (Element, Arc<str>),
        before: Option<Held>,
        after: Option<Held>,
    ) {
        let [before, after] = [before, after].map(|held| match held {
            Some(Held::Value(value)) => Some(value),
            _ => None,
        });
        match of.1 {
            Some(v) => (self.own.edge_attr_changes).push((of.0, v, key, before, after)),
            None => self.own.node_attr_changes.push((of.0, key, before, after)),
        }
    }

    /// Triples with all of their annotations, in whichever form a version keeps them.
    fn triples(&mut self) -> Result<()> {
        let (again, merge) = (self.again, self.again.merge);
        let rows = merge.amended.edge_attr_changes.iter();
        let triples = rows.filter_map(|(u, v, key, ..)| triple_of([u, v, key]));
        let [ours, theirs, made, plain, tip] = [
            &merge.ours,
            &merge.theirs,
            &merge.made,
            &merge.plain,
            again.tip,
        ]
        .map(Reader::of_snapshot);
        let now = Reader::of_graph(self.w);
        for place in triples.collect::<BTreeSet<Place>>() {
            poll();
            let edge = [&*place.0, &*place.1, &*place.2];
            self.done.extend(changed(&place, &plain, &made).0);
            let is_ours = says_the_same(edge, &tip, &ours);
            let same = |other: &Graph| says_the_same(edge, &Reader::of_graph(other), &theirs);
            let mut places = changed(&place, &ours, &theirs).0.into_iter();
            let is_brought =
                places.any(|(u, v, key)| again.brought.values.contains_key(&((u, Some(v)), key)));
            if is_ours && (is_brought || same(again.other_graph()?)) {
                for (u, v, key, _, after) in changed(&place, &now, &made).1 {
                    self.out.values.insert(((u, Some(v)), key), after);
                }
                continue;
            }
            let part = (
                (place.0.clone(), Some(place.1.clone())),
                Some(place.2.clone()),
            );
            let mut sides = [&ours, &theirs].into_iter();
            let is_own = sides.all(|side| !says_the_same(edge, side, &made));
            if is_own && !again.is_answered(&part) {
                let changes = changed(&place, &ours, &made).1;
                self.own.edge_attr_changes.extend(changes);
            }
        }
        Ok(())
    }
}

/// The parallel edges in which one of two versions keeps a triple with its annotations, and what makes the
/// first one say what the second one says.
fn changed(place: &Place, from: &Reader<'_>, to: &Reader<'_>) -> (Vec<Place>, Vec<EdgeAttrDiff>) {
    let edge = [&*place.0, &*place.1, &*place.2];
    made_equal(edge, from, to).unwrap_or_else(|| {
        // Without annotations in triples of their own, the parallel edge says everything.
        let [before, after] = [from, to].map(|version| version.record(edge).cloned());
        let (u, v, key) = place.clone();
        (vec![place.clone()], vec![(u, v, key, before, after)])
    })
}
