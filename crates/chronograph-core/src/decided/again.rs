//! What a merge that is made again makes of what it has decided ([`super::Merge`]).
//!
//! That holds where both sides have what the merge has seen of them. One side is the version that it is made on.
//! The other side is the version merged, with what the new base has made of that since: what has been taken
//! back there is not there any more. What the merge has seen there is what the version merged has, and what the
//! base of these commits had made of that: a merge can have been made again before.
//!
//! * A value comes out as it did if it is like that on both sides, whoever has won.
//! * A node or an edge that one side had removed, and that is there in the merge, is there because of what the
//!   other side had made of it. So it is there again if one of these things is as it was. If the first side had
//!   removed it, it comes back with everything that the other side has of it by now, but for what the caller has
//!   decided against. If the other side had removed it, it stays with everything that it has now.
//! * If it is there anyway, because somebody has made it again, then everything that it has is a value by itself.
//!   So is what the merge has left out of it. If the first side does not have it, and it is there because the caller
//!   has decided so, it is as if it came back by itself: it has what the other side has of it by now, and not what the
//!   version merged had.
//! * A node or an edge that is not there in the merge goes, with what hangs on it. If something of that is new,
//!   it is a conflict.
//! * What is said about a triple is one value if the merge has had a conflict about it. Otherwise each annotation is
//!   one, and whether the triple is asserted.
//!
//! What neither side had is a change of the merge itself. If it does not come out like that, it is made by the
//! three-way rule, as on a commit after the merge. If the first side had removed what has such a value, the
//! value speaks for it as long as the other side has it.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::{Answers, Held, Merge, Part, edge, ends, held, node};
use crate::attrs::Value;
use crate::cancel::poll;
use crate::diff::{EdgeAttrDiff, GraphDiff};
use crate::error::Result;
use crate::graph::{Graph, Snapshot};
use crate::merge::Nodes;
use crate::merge_base::incoming;
use crate::rdf::annotations::{
    Held as Kept, Place, Reader, Said, Statement, made_equal, put_together, says_the_same,
    triple_of,
};
use crate::resolve::{Content, Element, MergeOptions, Pair, Resolution, Theirs, pair};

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

/// `version` with other values, as far as it has what can have them.
pub(super) fn with(
    version: &Snapshot,
    values: &[(Part, Option<Held>)],
    nodes: Nodes,
) -> Result<Snapshot> {
    let (now, mut out) = (Content::of_snapshot(version), Outcome::default());
    for ((of, key), value) in values {
        match (key, ends(of), value) {
            (Some(key), _, value) => {
                let value = match value {
                    Some(Held::Value(value)) => Some(value.clone()),
                    _ => None,
                };
                out.values.insert((of.clone(), key.clone()), value);
            }
            (None, Some(ends), Some(Held::Weight(weight))) => {
                out.weights.insert(ends, Some(*weight));
            }
            (None, Some(_), _) => out.remove(of, &now),
            (None, None, _) => {}
        }
    }
    let changes = out.changes(&now, nodes == Nodes::Explicit);
    if changes.is_empty() {
        return Ok(version.clone());
    }
    let mut w = version.branch().draft();
    w.apply_elements(&changes, nodes)?;
    Ok(w.commit(""))
}

/// A merge that is made again.
pub(super) struct Again<'a> {
    merge: &'a Merge,
    /// Its versions then, see [`Merge`].
    ours: Content<'a>,
    theirs: Content<'a>,
    made: Content<'a>,
    plain: Content<'a>,
    /// The version that it is made on now, and the base of all commits, then and now.
    tip: &'a Snapshot,
    base: &'a Snapshot,
    onto: &'a Snapshot,
    /// The version merged, and what comes of it now.
    merged: &'a Snapshot,
    brought: Brought<'a>,
    /// The other side, then and now: the base with everything that the version merged has beside it.
    before: OnceCell<Graph>,
    other: OnceCell<Graph>,
    answers: &'a Answers,
    nodes: Nodes,
}

impl<'a> Again<'a> {
    pub(super) fn new(
        merge: &'a Merge,
        [tip, base, onto, merged]: [&'a Snapshot; 4],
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
            base,
            onto,
            merged,
            brought: Brought::new(brought, tip.is_directed(), tip.is_multigraph()),
            before: OnceCell::new(),
            other: OnceCell::new(),
            answers,
            nodes,
        }
    }

    /// What holds of what it has decided, as a change set for `w`, and what it has changed itself.
    pub(super) fn changes(&self, w: &Graph) -> Result<(GraphDiff, GraphDiff)> {
        let mut making = Making {
            again: self,
            w,
            now: Content::of_graph(w),
            come: HashSet::new(),
            go: HashSet::new(),
            linked: HashSet::new(),
            done: HashSet::new(),
            out: Outcome::default(),
            own: GraphDiff::default(),
        };
        match self.merge.entities {
            true => making.nodes()?,
            false => making.alone()?,
        }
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
    fn has_known(&self, part: &Part, now: Held) -> Result<bool> {
        let mut known = [&self.ours, &self.theirs, &self.plain].into_iter();
        let is_known = known.any(|version| held(version, part).as_ref() == Some(&now))
            || self.brought.takes(part, &now);
        Ok(is_known || held(&self.before()?, part) == Some(now))
    }

    /// The other side: what the new base and the version merged are together.
    fn other(&self) -> Result<Content<'_>> {
        Ok(Content::of_graph(self.other_graph()?))
    }

    fn other_graph(&self) -> Result<&Graph> {
        self.together(&self.other, self.onto, self.merged)
    }

    /// The other side when the merge was made.
    fn before(&self) -> Result<Content<'_>> {
        Ok(Content::of_graph(self.before_graph()?))
    }

    fn before_graph(&self) -> Result<&Graph> {
        self.together(&self.before, self.base, &self.merge.theirs)
    }

    fn together<'s>(
        &'s self,
        made: &'s OnceCell<Graph>,
        base: &Snapshot,
        merged: &Snapshot,
    ) -> Result<&'s Graph> {
        if made.get().is_none() {
            let incoming = incoming(base, None, merged, self.nodes)?;
            let changes = incoming.changes(base, merged);
            let mut w = base.branch().draft();
            let mut first = MergeOptions::from(self.nodes).with_resolution(Resolution::Ours);
            let merged = || merged.clone();
            w.apply_settled(&changes, Theirs::Version(&merged), &mut first)?;
            let _ = made.set(w);
        }
        Ok(made.get().expect("it has just been made"))
    }

    /// What the merge has seen of this on the other side. If it is the merge that brings it now, or if only the base
    /// lacked what can have it, that is what the version merged has.
    fn seen(&self, part: &Part) -> Result<Option<Held>> {
        let before = self.before()?;
        let is_missing = |of: Element| self.theirs.has(&of) && !before.has(&of);
        let is_merged = self.brought.has(part) || self.places(part).any(is_missing);
        Ok(held(if is_merged { &self.theirs } else { &before }, part))
    }

    /// What has to be there for its own sake to have this.
    fn places(&self, part: &Part) -> impl Iterator<Item = Element> {
        let (of, is_element) = (part.0.clone(), part.1.is_none());
        let entities = self.merge.entities(&part.0);
        entities.filter(move |place| !is_element || *place != of)
    }

    /// Whether the other side had an element when the merge was made. The base of the commits can lack it because
    /// their own side has removed it before, and have it although the version merged has removed it.
    fn had(&self, of: &Element) -> Result<bool> {
        let is_brought = self.brought.has(&(of.clone(), None));
        Ok(self.theirs.has(of) || (!is_brought && self.before()?.has(of)))
    }

    /// Whether the version that the merge is made on has this like the one that it was made on.
    fn is_ours(&self, part: &Part) -> bool {
        held(&Content::of_snapshot(self.tip), part) == held(&self.ours, part)
    }

    /// Whether the other side has this like the version merged: the merge brings it, or it is there already. If
    /// there was no edge or node to have it, the other side has to lack that, too.
    fn is_theirs(&self, part: &Part) -> Result<bool> {
        if self.brought.has(part) {
            return Ok(true);
        }
        for of in self.places(part) {
            if self.other()?.has(&of) && !self.before()?.has(&of) && !self.theirs.has(&of) {
                return Ok(false);
            }
        }
        self.has_seen(part, held(&self.other()?, part).as_ref())
    }

    /// Whether the other side had this when the merge was made, or the version merged itself.
    fn has_seen(&self, part: &Part, value: Option<&Held>) -> Result<bool> {
        let sides = [held(&self.before()?, part), held(&self.theirs, part)];
        Ok(sides.iter().any(|side| side.as_ref() == value))
    }

    /// Whether the caller has decided against this, with this value.
    fn is_refused(&self, part: &Part, value: Option<&Held>) -> bool {
        let Answers {
            refused, current, ..
        } = self.answers;
        let mut all = [refused, &current.refused].into_iter();
        value.is_some() && all.any(|refused| refused.get(part) == value)
    }

    /// Whether the caller has decided against this as `side` has it, or against the edge that has it.
    fn is_dropped(&self, part: &Part, side: &Content<'_>) -> bool {
        let element = (part.0.clone(), None);
        let mut both = [part, &element].into_iter();
        both.any(|part| self.is_refused(part, held(side, part).as_ref()))
    }

    /// Whether what `theirs` had made of something is still to come: the merge brings it, or the other side has it.
    fn comes(&self, part: &Part) -> Result<bool> {
        let brought = self.brought.has(part);
        let side = match brought {
            true => Content::of_snapshot(&self.merge.theirs),
            false => self.other()?,
        };
        if self.is_dropped(part, &side) {
            return Ok(false);
        }
        let now = held(&side, part);
        if !brought && held(&self.made, part).is_some() && self.is_own(part)? {
            return Ok(!self.answers.refused.contains_key(part) && self.other()?.has(&part.0));
        }
        Ok(brought || (now.is_some() && self.has_seen(part, now.as_ref())?))
    }

    /// Whether an element that one side had removed is there, as in the merge: one of the things that the other side
    /// had made of it is as it was.
    fn speaks_for(&self, of: &Element) -> Result<bool> {
        let Some(conflicts) = self.merge.absent.get(of) else {
            // Nobody had made anything of it. The merge has decided about the element alone.
            let part = (of.clone(), None);
            return Ok(self.is_ours(&part) && self.is_theirs(&part)?);
        };
        let (tip, had) = (Content::of_snapshot(self.tip), self.ours.has(of));
        for part in conflicts.iter().flat_map(|&n| &self.merge.uses[n]) {
            let is_same = if had {
                held(&tip, part).is_some() && self.is_ours(part) && !self.is_dropped(part, &tip)
            } else {
                self.comes(part)?
            };
            if is_same {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the merge has made something here that neither side had.
    fn is_own(&self, part: &Part) -> Result<bool> {
        let made = held(&self.made, part);
        Ok(made != held(&self.ours, part) && made != self.seen(part)?)
    }

    /// What an element that comes back has as this part: what the merge has, if the other side has there what it had
    /// then, and otherwise what it has by now. `knows` tells whether it has the element.
    fn carried(&self, part: &Part, knows: bool) -> Result<Option<Held>> {
        let now = match knows && !self.brought.has(part) {
            true => held(&self.other()?, part),
            false => held(&self.theirs, part),
        };
        let is_seen = self.has_seen(part, now.as_ref())?;
        // (A question about the edges between two nodes does not name the parallel ones. Nobody has asked about
        // those that were there before.)
        let is_parallel = self.tip.is_multigraph() && part.0.1.is_some();
        let is_asked = !is_parallel || !is_seen || self.merge.used.contains(part);
        if is_asked && self.is_refused(part, now.as_ref()) {
            return Ok(None);
        }
        // (The merge says nothing about what belongs to something that it did not have.)
        let is_decided = is_seen && self.places(part).all(|of| self.made.has(&of));
        Ok(if is_decided {
            held(&self.made, part)
        } else {
            now
        })
    }

    /// The nodes or the edges that are there only because the caller has just decided so.
    fn wanted(&self, are_nodes: bool) -> impl Iterator<Item = &'a Element> {
        let (tip, kept) = (Content::of_snapshot(self.tip), &self.answers.current.kept);
        let kept = kept.iter().filter(move |of| of.1.is_none() == are_nodes);
        kept.filter(move |of| self.merge.is_entity(of) && !tip.has(of))
    }

    /// Whether the merge has left out an element that `theirs` had. That decides about everything that it had.
    fn is_left_out(&self, of: &Element) -> bool {
        !self.made.has(of) && !self.ours.has(of)
    }
}

/// The changes that it makes in a workspace.
struct Making<'m, 'a> {
    again: &'m Again<'a>,
    w: &'m Graph,
    now: Content<'m>,
    /// The nodes that come back and those that go, with everything that hangs on them, and the edges that come back
    /// by themselves.
    come: HashSet<Arc<str>>,
    go: HashSet<Arc<str>>,
    linked: HashSet<Pair>,
    /// Parallel edges of triples, which are looked at as a whole.
    done: HashSet<Place>,
    out: Outcome,
    own: GraphDiff,
}

impl Making<'_, '_> {
    /// Nodes that follow from their edges and attributes come and go with these. Others stand alone.
    fn alone(&mut self) -> Result<()> {
        let (again, amended) = (self.again, &self.again.merge.amended);
        let made = amended.added_nodes.iter().chain(&amended.removed_nodes);
        for id in made.chain(&again.brought.nodes).collect::<BTreeSet<_>>() {
            poll();
            let part = (node(id), None);
            let comes = again.made.has(&part.0);
            if comes && !again.made.is_alone(id) {
                continue; // it comes with what it has
            }
            if again.is_ours(&part) && again.is_theirs(&part)? {
                self.out.nodes.insert(id.clone(), comes);
            } else if comes && !again.ours.has(&part.0) && !again.had(&part.0)? {
                self.own.added_nodes.push(id.clone());
            }
        }
        Ok(())
    }

    fn nodes(&mut self) -> Result<()> {
        let (again, merge) = (self.again, self.again.merge);
        let made = [&merge.amended, &merge.changed].into_iter();
        let made = made.flat_map(|d| d.added_nodes.iter().chain(&d.removed_nodes));
        let absent = merge.absent.keys().filter(|(_, v)| v.is_none());
        let named = absent.map(|(id, _)| id).chain(&again.brought.nodes);
        let decided: BTreeSet<&Arc<str>> = made.chain(named).collect();
        let stays = |id: &&Arc<str>| again.made.has(&node(id));
        let (stay, go): (Vec<_>, Vec<_>) = decided.into_iter().partition(stays);
        for id in stay {
            poll();
            self.keep_node(id)?;
        }
        self.come
            .extend(again.wanted(true).map(|(id, _)| id.clone()));
        for id in self.come.clone() {
            self.bring(&id)?;
        }
        let mut taken = HashSet::new();
        for id in go {
            poll();
            self.drop_node(id, &mut taken)?;
        }
        Ok(())
    }

    /// A node that is there in the merge.
    fn keep_node(&mut self, id: &Arc<str>) -> Result<()> {
        let (again, of) = (self.again, node(id));
        let had = again.ours.has(&of);
        if !had && !again.had(&of)? {
            self.own.added_nodes.push(id.clone());
        } else if !self.now.has(&of)
            && had == Content::of_snapshot(again.tip).has(&of)
            && again.speaks_for(&of)?
        {
            self.out.nodes.insert(id.clone(), true);
            match had {
                true => self.restore(&of),
                false => drop(self.come.insert(id.clone())),
            }
        }
        Ok(())
    }

    /// A node that is not there in the merge. `taken` are the edges that go with other nodes.
    fn drop_node(&mut self, id: &Arc<str>, taken: &mut HashSet<Element>) -> Result<()> {
        let again = self.again;
        let part = (node(id), None);
        let of = &part.0;
        if !self.now.has(of) {
            return Ok(());
        }
        // (An edge that leads back to the node is there twice.)
        let edges: BTreeSet<Element> = self.now.edges_at(id).iter().map(edge).collect();
        let kept = &again.answers.current.kept;
        let is_kept = std::iter::once(of)
            .chain(&edges)
            .any(|of| kept.contains(of));
        // The merge has removed it itself, or one of the two sides had.
        let is_own = again.ours.has(of) && again.had(of)?;
        if is_kept || !again.is_ours(&part) || !(is_own || again.is_theirs(&part)?) {
            return Ok(());
        }
        let all = edges.len();
        let mut known = BTreeSet::new();
        for of in edges {
            if self.is_known(&of)? {
                known.insert(of);
            }
        }
        let mut edges = known;
        if self.is_known(of)? && edges.len() == all {
            self.go.insert(id.clone());
            self.out.remove(of, &self.now);
        } else if again.nodes == Nodes::Explicit {
            // Somebody has made something else of it: that is a conflict with the removal.
            self.go.insert(id.clone());
            self.own.removed_nodes.push(id.clone());
            self.take_known(of)?;
            // Its other end can go, too.
            edges.retain(|of| taken.insert(of.clone()));
            for of in &edges {
                let ends = ends(of).expect("an edge");
                let weight = self.now.weight(&ends).expect("it is there");
                if !self.now.is_multi() {
                    self.own.removed_edges.push((ends.0, ends.1, weight));
                }
                self.take_known(of)?;
            }
        }
        Ok(())
    }

    /// Gives back what the merge would take away without a conflict: an element with everything that it has. What is
    /// as it was then is what the merge has made of it.
    fn restore(&mut self, of: &Element) {
        poll();
        let again = self.again;
        let tip = Content::of_snapshot(again.tip);
        let stays = |part: &Part| {
            let now = held(&tip, part);
            match now == held(&again.ours, part) {
                true => held(&again.made, part),
                false => now,
            }
        };
        let versions = [&tip, &again.made];
        let keys = versions.map(|version| version.attrs(of)).into_iter();
        let keys = keys.flatten().flat_map(|attrs| attrs.keys());
        for key in keys.collect::<BTreeSet<_>>() {
            let part = (of.clone(), Some(key.clone()));
            let value = match stays(&part) {
                Some(Held::Value(value)) if !again.is_dropped(&part, &tip) => Some(value),
                _ => None,
            };
            self.out.values.insert((of.clone(), key.clone()), value);
        }
        match ends(of) {
            Some(ends) if !tip.is_multi() => {
                let part = (of.clone(), None);
                let weight = match stays(&part) {
                    Some(Held::Weight(weight)) if !again.is_dropped(&part, &tip) => Some(weight),
                    _ => None,
                };
                self.out.weights.insert(ends, weight);
            }
            Some(_) => {}
            None => {
                let edges = versions.map(|version| version.edges_at(&of.0));
                for ends in edges.into_iter().flatten().collect::<BTreeSet<Pair>>() {
                    self.restore(&edge(&ends));
                }
            }
        }
    }

    /// Whether the caller has decided about this in the merge that is being made, or that there is nothing to have it.
    fn is_answered(&self, part: &Part) -> bool {
        let answers = self.again.answers;
        let mut entities = self.again.merge.entities(&part.0);
        let is_there = |of: &Element| match ends(of) {
            Some(ends) => {
                let weight = self.out.weights.get(&ends);
                weight.map_or_else(|| self.now.has(of), Option::is_some)
            }
            None => (self.out.nodes.get(&of.0).copied()).unwrap_or_else(|| self.now.has(of)),
        };
        let is_gone = |of: Element| answers.elements.contains(&of) && !is_there(&of);
        answers.current.values.contains(part) || entities.any(is_gone)
    }

    /// The attributes of an element, or its parallel edges, that the merge has known or not.
    fn attrs(&self, of: &Element, known: bool) -> Result<Vec<(Arc<str>, Value)>> {
        let mut out = Vec::new();
        for (key, value) in self.now.attrs(of).into_iter().flat_map(|a| a.iter()) {
            let part = (of.clone(), Some(key.clone()));
            if self.again.has_known(&part, Held::Value(value.clone()))? == known {
                out.push((key.clone(), value.clone()));
            }
        }
        Ok(out)
    }

    /// Whether the merge has known everything that an edge or a node has now.
    fn is_known(&self, of: &Element) -> Result<bool> {
        let weight = ends(of).filter(|_| !self.now.is_multi());
        let weight = weight.and_then(|ends| self.now.weight(&ends));
        let part = (of.clone(), None);
        if let Some(weight) = weight
            && !self.again.has_known(&part, Held::Weight(weight))?
        {
            return Ok(false);
        }
        Ok(self.attrs(of, false)?.is_empty())
    }

    /// Adds to the changes of the merge itself that the attributes of an element go which the merge has known.
    fn take_known(&mut self, of: &Element) -> Result<()> {
        for (key, value) in self.attrs(of, true)? {
            let (id, before) = (of.0.clone(), Some(value));
            match &of.1 {
                Some(v) => (self.own.edge_attr_changes).push((id, v.clone(), key, before, None)),
                None => self.own.node_attr_changes.push((id, key, before, None)),
            }
        }
        Ok(())
    }

    /// Gives an element that comes back its attributes. In a multigraph, those of an edge are the parallel edges.
    /// (If it is there already, it has those of the version merged.)
    fn give(&mut self, of: &Element, knows: bool) -> Result<()> {
        let other = self.again.other()?;
        let attrs = [&self.again.made, &other, &self.now].map(|version| version.attrs(of));
        let keys = attrs.into_iter().flatten().flat_map(|attrs| attrs.keys());
        for key in keys.collect::<BTreeSet<_>>() {
            let part = (of.clone(), Some(key.clone()));
            let value = match self.carried(&part, knows)? {
                Some(Held::Value(value)) => Some(value),
                _ => None,
            };
            self.out.values.insert((of.clone(), key.clone()), value);
        }
        Ok(())
    }

    /// [`Again::carried`], unless the caller has just decided about this value itself.
    fn carried(&self, part: &Part, knows: bool) -> Result<Option<Held>> {
        match self.again.answers.current.values.contains(part) {
            true => Ok(held(&self.now, part)),
            false => self.again.carried(part, knows),
        }
    }

    /// Gives a node that comes back its attributes and its edges.
    fn bring(&mut self, id: &Arc<str>) -> Result<()> {
        let (again, with) = (self.again, node(id));
        let other = again.other()?;
        self.give(&with, other.has(&with))?;
        let edges = [&again.made, &other, &self.now].map(|version| version.edges_at(id));
        for ends in edges.into_iter().flatten().collect::<BTreeSet<Pair>>() {
            poll();
            // An end that comes back can be missing on the other side.
            let is_known = |id: &Arc<str>| !self.come.contains(id) || other.has(&node(id));
            let knows = is_known(&ends.0) && is_known(&ends.1);
            if self.now.is_multi() {
                self.give(&edge(&ends), knows)?;
            } else {
                self.link(&ends, knows)?;
            }
        }
        Ok(())
    }

    /// Gives an edge that comes back its weight and its attributes.
    fn link(&mut self, ends: &Pair, knows: bool) -> Result<()> {
        let of = edge(ends);
        if let Some(Held::Weight(weight)) = self.carried(&(of.clone(), None), knows)? {
            self.out.weights.insert(ends.clone(), Some(weight));
            let knows = knows && self.again.other()?.has(&of);
            self.give(&of, knows)?;
        } else {
            self.out.remove(&of, &self.now);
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
        let Again {
            merge, ours, made, ..
        } = self.again;
        let was_removed = |id: &Arc<str>| {
            let of = node(id);
            merge.entities && ours.has(&of) && !made.has(&of)
        };
        let goes = self.go.contains(u) || self.go.contains(v);
        goes || (!merge.edges.contains(ends) && (was_removed(u) || was_removed(v)))
    }

    fn edges(&mut self) -> Result<()> {
        let merge = self.again.merge;
        let made = [&merge.amended, &merge.changed].into_iter();
        let edges = made.flat_map(|d| {
            let edges = d.added_edges.iter().chain(&d.removed_edges);
            let edges = edges.map(|(u, v, _)| (u.clone(), v.clone()));
            let changed = d.weight_changes.iter();
            edges.chain(changed.map(|(u, v, ..)| (u.clone(), v.clone())))
        });
        let named = merge.edges.iter().chain(self.again.brought.edges.keys());
        let decided: BTreeSet<Pair> = edges.chain(named.cloned()).collect();
        for of in self.again.wanted(false) {
            let ends = ends(of).expect("an edge");
            if !self.follows(&ends) {
                self.linked.insert(ends.clone());
                self.link(&ends, self.again.other()?.has(of))?;
            }
        }
        for ends in &decided {
            poll();
            self.edge(ends)?;
        }
        Ok(())
    }

    /// An edge about which the merge has decided, or about an end of it.
    fn edge(&mut self, ends: &Pair) -> Result<()> {
        let again = self.again;
        let part = (edge(ends), None);
        let of = &part.0;
        let mut entities = again.merge.entities(of).filter(|end| end != of);
        let is_answered = again.answers.current.values.contains(&part);
        if is_answered || self.is_with_end(ends) || entities.any(|end| again.is_left_out(&end)) {
            return Ok(());
        }
        let [o, m] = [&again.ours, &again.made].map(|v| v.weight(ends));
        let t = match again.seen(&part)? {
            Some(Held::Weight(weight)) => Some(weight),
            _ => None,
        };
        let Some(weight) = m else {
            return self.drop_edge(&part, o.or(t));
        };
        let (had, had_they) = (o.is_some(), again.had(of)?);
        let has_come = !had && self.follows(ends);
        let mut is_there = self.now.weight(ends).is_some();
        if !is_there && !has_come && had != had_they {
            let is_here = Content::of_snapshot(again.tip).has(of);
            if had == is_here && again.speaks_for(of)? {
                if had {
                    self.restore(of);
                    is_there = true;
                } else {
                    self.linked.insert(ends.clone());
                    self.link(ends, again.other()?.has(of))?;
                }
            }
        }
        if is_there && again.is_ours(&part) && again.is_theirs(&part)? {
            self.out.weights.insert(ends.clone(), m);
        }
        if again.is_own(&part)? && !self.is_answered(&part) {
            let (u, v) = ends.clone();
            // If nobody has the edge any more, that is in conflict with what somebody had.
            match o.or(t) {
                Some(before) => self.own.weight_changes.push((u, v, before, weight)),
                None => self.own.added_edges.push((u, v, weight)),
            }
        }
        Ok(())
    }

    /// An edge that is not there in the merge, and what it was before.
    fn drop_edge(&mut self, part: &Part, before: Option<u64>) -> Result<()> {
        let (again, of) = (self.again, &part.0);
        let ends = ends(of).expect("an edge");
        let (Some(_), Some(before)) = (self.now.weight(&ends), before) else {
            return Ok(());
        };
        if again.answers.current.kept.contains(of) {
            return Ok(());
        }
        let holds = again.is_ours(part) && again.is_theirs(part)?;
        let is_own = again.ours.has(of) && again.had(of)? && !self.is_answered(part);
        if holds && self.is_known(of)? {
            self.out.remove(of, &self.now);
        } else if holds || is_own {
            // Somebody has made something else of it: that is a conflict with the removal.
            self.own.removed_edges.push((ends.0, ends.1, before));
            self.take_known(of)?;
        }
        Ok(())
    }

    /// The attributes of what is there with and without the merge, and parallel edges.
    fn values(&mut self) -> Result<()> {
        let merge = self.again.merge;
        let made = [&merge.amended, &merge.changed].into_iter();
        let values = made.flat_map(|d| {
            let of_nodes = d.node_attr_changes.iter();
            let of_nodes = of_nodes.map(|(id, key, ..)| (node(id), Some(key.clone())));
            let of_edges = d.edge_attr_changes.iter();
            of_nodes.chain(of_edges.map(|(u, v, key, ..)| {
                let of = (u.clone(), Some(v.clone()));
                (of, Some(key.clone()))
            }))
        });
        let named = merge.values.iter().filter(|(_, key)| key.is_some());
        let brought = self.again.brought.values.keys();
        let brought = brought.map(|(of, key)| (of.clone(), Some(key.clone())));
        let decided: BTreeSet<Part> = values.chain(named.cloned()).chain(brought).collect();
        for part in decided {
            poll();
            self.value(part)?;
        }
        Ok(())
    }

    fn value(&mut self, part: Part) -> Result<()> {
        let (again, merge) = (self.again, self.again.merge);
        let of = &part.0;
        let key = part.1.clone().expect("a value has a key");
        let mut entities = merge.entities(of);
        let is_answered = again.answers.current.values.contains(&part);
        if is_answered || entities.any(|of| again.is_left_out(&of)) {
            return Ok(());
        }
        let [o, m] = [&again.ours, &again.made].map(|v| held(v, &part));
        let has_come = match ends(of) {
            Some(ends) if self.now.is_multi() => {
                let place = (ends.0.clone(), ends.1.clone(), key.clone());
                if self.done.contains(&place) || self.is_with_end(&ends) {
                    return Ok(());
                }
                o.is_none() && self.follows(&ends)
            }
            Some(ends) => {
                self.linked.contains(&ends) || (!again.ours.has(of) && self.follows(&ends))
            }
            None => self.come.contains(&of.0),
        };
        if merge.is_entity(of) && !again.made.has(of) {
            // It goes with its attributes. If it stays after all, what has been decided about one of them holds
            // for that.
            let goes = of.1.is_some() || self.go.contains(&of.0);
            if goes || !merge.values.contains(&part) {
                return Ok(());
            }
        }
        if !has_come && again.is_ours(&part) && again.is_theirs(&part)? {
            let value = match &m {
                Some(Held::Value(value)) => Some(value.clone()),
                _ => None,
            };
            self.out.values.insert((of.clone(), key.clone()), value);
        }
        if again.is_own(&part)? && !self.is_answered(&part) {
            let t = again.seen(&part)?;
            // Where nobody has the value or its element any more, that is in conflict with what the other side had.
            let is_new = merge.is_entity(of) && !again.ours.has(of);
            let is_gone = o.is_none() && held(&again.other()?, &part).is_none();
            let before = if is_new || is_gone { t } else { o };
            self.change((of.clone(), key), before, m);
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

    /// A triple that the merge has put together from what both sides say about it. For the versions see
    /// [`put_together`]. `None` if it is one thing, which its parallel edge says.
    fn parts(&mut self, place: &Place, versions: [&Reader<'_>; 7]) -> Option<()> {
        let statement = Statement::of([&*place.0, &*place.1, &*place.2], |_| true)?;
        let kept = versions.iter().map(|version| version.held(&statement));
        let kept: Vec<Kept> = kept.collect::<Option<_>>()?;
        let said: Vec<Said> = kept.iter().map(Kept::said).collect();
        let [ours, theirs, made, before, tip, now, other] = &said[..] else {
            unreachable!("one for each version");
        };
        if [ours, theirs, made].into_iter().all(Said::is_simple) {
            return None;
        }
        let then = put_together([ours, theirs, made, before], [tip, now, other]);
        for (u, v, key, _, after) in statement.make(versions[5], &kept[5], &then)? {
            self.out.values.insert(((u, Some(v)), key), after);
        }
        Some(())
    }

    /// Triples with all of their annotations, in whichever form a version keeps them.
    fn triples(&mut self) -> Result<()> {
        let (again, merge) = (self.again, self.again.merge);
        let made = [&merge.amended, &merge.changed].into_iter();
        let made = made.flat_map(|d| &d.edge_attr_changes);
        let made = made.filter_map(|(u, v, key, ..)| triple_of([u, v, key]));
        let named = merge.values.iter().filter_map(|((u, v), key)| {
            let (v, key) = (v.as_ref()?, key.as_ref()?);
            triple_of([u, v, key])
        });
        let brought = again.brought.values.keys();
        let brought = brought.filter_map(|((u, v), key)| triple_of([u, v.as_ref()?, key]));
        let decided: BTreeSet<Place> = made.chain(named).chain(brought).collect();
        if decided.is_empty() {
            return Ok(());
        }
        let [ours, theirs, made, plain, tip] = [
            &merge.ours,
            &merge.theirs,
            &merge.made,
            &merge.plain,
            again.tip,
        ]
        .map(Reader::of_snapshot);
        let now = Reader::of_graph(self.w);
        let before = Reader::of_graph(again.before_graph()?);
        let other = Reader::of_graph(again.other_graph()?);
        for place in decided {
            poll();
            let edge = [&*place.0, &*place.1, &*place.2];
            let (u, v, key) = place.clone();
            let part = ((u, Some(v)), Some(key));
            // By themselves, the edges in which one of the versions keeps it are nothing.
            let mut places = changed(&place, &ours, &theirs).0;
            let values = &again.brought.values;
            let is_brought = (places.iter()).any(|(u, v, key)| {
                values.contains_key(&((u.clone(), Some(v.clone())), key.clone()))
            });
            places.extend(changed(&place, &plain, &made).0);
            places.extend(changed(&place, &tip, &now).0);
            self.done.extend(places);
            self.done.insert(place.clone());
            if again.answers.current.values.contains(&part) {
                continue;
            }
            let versions = [&ours, &theirs, &made, &before, &tip, &now, &other];
            if !merge.values.contains(&part) && self.parts(&place, versions).is_some() {
                continue;
            }
            let is_of_theirs = says_the_same(edge, &made, &theirs);
            // The merge brings all that the version merged says, or what it has brought then.
            let is_as_then = |v| says_the_same(edge, &now, v);
            let is_all = is_brought && (is_as_then(&plain) || is_as_then(&theirs));
            // If the merge brings only a part of what the version merged says, the new base has taken back the rest,
            // unless the caller has decided against all that the new base says.
            let holds = match says_the_same(edge, &tip, &ours) {
                true if is_all
                    || [&before, &theirs]
                        .iter()
                        .any(|v| says_the_same(edge, &other, v)) =>
                {
                    Some(&made)
                }
                true if is_brought && is_of_theirs => {
                    let is_refused = again.answers.refused.contains_key(&part);
                    Some(if is_refused { &made } else { &other })
                }
                _ => None,
            };
            if let Some(then) = holds {
                for (u, v, key, _, after) in changed(&place, &now, then).1 {
                    self.out.values.insert(((u, Some(v)), key), after);
                }
            }
            let mut sides = [&ours, &theirs, &before].into_iter();
            let is_own = !sides.any(|side| says_the_same(edge, &made, side));
            if is_own && !self.is_answered(&part) {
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
