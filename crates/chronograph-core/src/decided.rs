//! What merges have decided, for where they are made again.
//!
//! A merge that has settled conflicts ([`MergeOptions`]) has a content that does not follow from the two
//! versions alone. When [`crate::rebase`] and the others make it again, it must decide in the same way, but
//! it must not bring back what others have taken back since. So it is no commit with changes of its own.
//! It is made again as a merge, and its content tells what it has decided. Nothing has to tell how:
//!
//! * The two versions have the conflicts that the merge had. If all of them are decided for the version that
//!   it was made on, the two give a content. What the merge has instead is what it has *amended*.
//! * A conflict is the same one if it is about the same thing and both sides have there what they had. Nobody
//!   is asked about it again.
//! * What the merge has amended comes out again where both sides have what they had ([`again`]).
//! * A value that neither side had is a change of the merge itself. It is made again like that of a commit.
//! * The commits before the merge are in conflict with what it has merged if the new base has that already. The
//!   merge has decided about it, but after all of them. So they go on with what they have, and the merge
//!   makes of it what it has made of it before.
//!
//! Every other conflict is a new one, and the caller has to decide. So does a merge without conflicts leave it
//! to the caller what becomes of the commits before it: it has decided nothing.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::cancel::poll;
use crate::diff::{GraphDiff, diff};
use crate::error::Result;
use crate::graph::{Graph, Snapshot};
use crate::merge::{Conflict, Nodes, make_merge};
use crate::rdf::annotations::{Reader, says_the_same, triple_of};
use crate::resolve::{Content, Element, MergeOptions, Pair, Resolution, Theirs, pair};
use crate::rewrite::merge_again;
use crate::version::{VersionMeta, is_descendant};

mod again;

/// A value that an element has: an attribute or a parallel edge by its key. Without a key, that is the weight of
/// an edge, or that a node is there.
type Part = (Element, Option<Arc<str>>);

/// The kind of a conflict, the element that it is about, and the attribute or the missing end.
type Name = (u8, Element, String);

fn node(id: &Arc<str>) -> Element {
    (id.clone(), None)
}

fn edge((u, v): &Pair) -> Element {
    (u.clone(), Some(v.clone()))
}

/// The ends of an edge; `None` for a node.
fn ends((u, v): &Element) -> Option<Pair> {
    Some((u.clone(), v.clone()?))
}

fn name(conflict: &Conflict, directed: bool) -> Name {
    let of = |u: &str, v: Option<&String>| match v {
        Some(v) => edge(&pair(&u.into(), &v.as_str().into(), directed)),
        None => (u.into(), None),
    };
    let (kind, of, what) = match conflict {
        Conflict::Edge { u, v, .. } => (0, of(u, Some(v)), ""),
        Conflict::NodeInUse { node, .. } => (1, of(node, None), ""),
        Conflict::MissingEndpoint { u, v, node } => (2, of(u, Some(v)), &**node),
        Conflict::Attribute { u, v, key, .. } => (3, of(u, v.as_ref()), &**key),
        Conflict::MissingAttributeTarget { u, v, key } => (4, of(u, v.as_ref()), &**key),
        Conflict::AttributesInUse { u, v, .. } => (5, of(u, v.as_ref()), ""),
    };
    (kind, of, what.into())
}

/// The parallel edge that asserts a triple, for one that is about an annotation of it.
fn of_triple(part: Part) -> Part {
    let ((u, Some(v)), Some(key)) = &part else {
        return part;
    };
    match triple_of([u, v, key]) {
        Some((s, o, key)) => ((s, Some(o)), Some(key)),
        None => part,
    }
}

/// Whether two versions have the same parallel edge, and say the same about the triple that it asserts.
fn is_in_both(((u, v), key): &Part, a: &Snapshot, b: &Snapshot) -> bool {
    let (Some(v), Some(key)) = (v, key) else {
        return true;
    };
    says_the_same(
        [u, v, key],
        &Reader::of_snapshot(a),
        &Reader::of_snapshot(b),
    )
}

/// A merge that its two versions do not give without a decision.
struct Merge {
    /// Its number among the commits that are made again.
    at: usize,
    /// The version that it was made on, the one that it has merged, and what came out.
    ours: Snapshot,
    theirs: Snapshot,
    made: Snapshot,
    /// What the two give with every conflict decided for `ours`, and what the merge has instead.
    plain: Snapshot,
    amended: GraphDiff,
    /// Whether nodes are entities of their own in the conflicts.
    entities: bool,
    conflicts: Vec<Conflict>,
    names: HashMap<Name, usize>,
    /// The values and the edges that the conflicts are about.
    values: HashSet<Part>,
    edges: HashSet<Pair>,
    /// The nodes and edges that they are about and that one of the two does not have, with their conflicts.
    absent: HashMap<Element, Vec<usize>>,
}

impl Merge {
    /// `made`, a merge of `theirs` into `ours`. `nodes` is the rule for nodes in its conflicts.
    fn new(at: usize, [ours, theirs, made]: [Snapshot; 3], nodes: Nodes) -> Result<Merge> {
        let mut conflicts = Vec::new();
        let mut options = MergeOptions::from(nodes).with_resolver(|conflict| {
            conflicts.push(conflict.clone());
            Ok(Resolution::Ours)
        });
        let plain = make_merge(&ours, None, &theirs, &mut options, |w| Ok(w.commit("")))?;
        drop(options);
        let mut merge = Merge {
            at,
            amended: diff(&plain, &made)?,
            plain,
            ours,
            theirs,
            made,
            entities: nodes == Nodes::Explicit,
            conflicts: Vec::new(),
            names: HashMap::new(),
            values: HashSet::new(),
            edges: HashSet::new(),
            absent: HashMap::new(),
        };
        for conflict in conflicts {
            poll();
            merge.add(conflict);
        }
        Ok(merge)
    }

    fn add(&mut self, conflict: Conflict) {
        let (number, directed) = (self.conflicts.len(), self.made.is_directed());
        let name = name(&conflict, directed);
        let of = name.1.clone();
        let mut about = vec![of.clone()];
        match &conflict {
            Conflict::Edge { .. } => drop(self.values.insert((of, None))),
            Conflict::Attribute { key, .. } | Conflict::MissingAttributeTarget { key, .. } => {
                let part = (of, Some(key.as_str().into()));
                self.values.insert(of_triple(part.clone()));
                self.values.insert(part);
            }
            Conflict::NodeInUse { edges, .. } => {
                let edges = edges.iter();
                let edges =
                    edges.map(|(u, v)| pair(&u.as_str().into(), &v.as_str().into(), directed));
                self.edges.extend(edges);
            }
            Conflict::MissingEndpoint { .. } | Conflict::AttributesInUse { .. } => {}
        }
        if let Some((u, v)) = ends(&name.1) {
            about.extend([node(&u), node(&v)]);
            self.edges.insert((u, v));
        }
        let sides = [&self.ours, &self.theirs].map(Content::of_snapshot);
        for of in about {
            let is_absent = sides.iter().any(|side| !side.has(&of));
            if is_absent && self.is_entity(&of) {
                self.absent.entry(of).or_default().push(number);
            }
        }
        self.names.insert(name, number);
        self.conflicts.push(conflict);
    }

    /// Whether the element is there or not for its own sake. Parallel edges are values, and nodes can follow from
    /// their edges and attributes.
    fn is_entity(&self, (_, v): &Element) -> bool {
        match v {
            Some(_) => !self.made.is_multigraph(),
            None => self.entities,
        }
    }

    /// Whether the merge has had a conflict about this value, or about whether its element is there.
    fn is_about(&self, part: &Part) -> bool {
        self.values.contains(part) || self.absent.contains_key(&part.0)
    }

    /// The element and its ends, as far as they are there for their own sake.
    fn entities(&self, of: &Element) -> impl Iterator<Item = Element> {
        let ends = ends(of).into_iter().flat_map(|(u, v)| [node(&u), node(&v)]);
        ends.chain([of.clone()]).filter(|of| self.is_entity(of))
    }

    /// Whether the conflicts explain everything that the merge has amended. If not, nodes have followed from their
    /// edges in it, or somebody has made it in another way.
    fn is_explained(&self) -> bool {
        let d = &self.amended;
        let knows = |u: &Arc<str>, v: Option<&Arc<str>>, key: Option<&Arc<str>>| {
            poll();
            // What a reifier says belongs to its triple, and an edge comes and goes with its ends.
            let is_note = v.is_some() && key.is_some() && u.starts_with("_:");
            let part = of_triple(((u.clone(), v.cloned()), key.cloned()));
            let mut with = self.entities(&part.0);
            is_note || self.values.contains(&part) || with.any(|of| self.absent.contains_key(&of))
        };
        let nodes = !self.entities || {
            let mut nodes = d.added_nodes.iter().chain(&d.removed_nodes);
            nodes.all(|id| knows(id, None, None))
        };
        let edges = self.made.is_multigraph() || {
            let mut edges = d.added_edges.iter().chain(&d.removed_edges);
            let mut changed = d.weight_changes.iter();
            edges.all(|(u, v, _)| knows(u, Some(v), None))
                && changed.all(|(u, v, ..)| knows(u, Some(v), None))
        };
        let mut of_nodes = d.node_attr_changes.iter();
        let mut of_edges = d.edge_attr_changes.iter();
        nodes
            && edges
            && of_nodes.all(|(id, key, ..)| knows(id, None, Some(key)))
            && of_edges.all(|(u, v, key, ..)| knows(u, Some(v), Some(key)))
    }

    /// Whether the merge has had this conflict, which comes up where it is made again on `tip`: about the same
    /// thing, and with the same on that side. The other side is the version merged, then and now.
    fn has_had(&self, conflict: &Conflict, tip: &Snapshot) -> bool {
        let directed = tip.is_directed();
        let name = name(conflict, directed);
        let Some(&number) = self.names.get(&name) else {
            return false;
        };
        let of = &name.1;
        let [now, then] = [tip, &self.ours].map(Content::of_snapshot);
        if self.entities(of).any(|of| now.has(&of) != then.has(&of)) {
            return false;
        }
        match (&self.conflicts[number], conflict) {
            (
                Conflict::Edge { ours, theirs, .. },
                Conflict::Edge {
                    ours: o, theirs: t, ..
                },
            ) => (ours, theirs) == (o, t),
            (
                Conflict::Attribute { ours, theirs, .. },
                Conflict::Attribute {
                    key,
                    ours: o,
                    theirs: t,
                    ..
                },
            ) => {
                let part = of_triple((of.clone(), Some(key.as_str().into())));
                (ours, theirs) == (o, t) && is_in_both(&part, tip, &self.ours)
            }
            (Conflict::NodeInUse { edges, .. }, Conflict::NodeInUse { edges: e, .. }) => {
                let pairs = e.iter();
                let mut pairs =
                    pairs.map(|(u, v)| pair(&u.as_str().into(), &v.as_str().into(), directed));
                edges == e && pairs.all(|ends| now.edge(&ends) == then.edge(&ends))
            }
            (Conflict::AttributesInUse { keys, .. }, Conflict::AttributesInUse { keys: k, .. }) => {
                keys == k && k.iter().all(|key| now.attr(of, key) == then.attr(of, key))
            }
            _ => true,
        }
    }

    /// Whether a commit before the merge has a conflict on `tip` with something about which the merge has decided
    /// later: `tip` has there what the merged version has, and the merge has had a conflict about it, and about
    /// everything that would come back with the commit.
    fn knows(&self, conflict: &Conflict, tip: &Snapshot) -> bool {
        let directed = tip.is_directed();
        let (_, of, _) = name(conflict, directed);
        let [now, theirs] = [tip, &self.theirs].map(Content::of_snapshot);
        if let Conflict::MissingEndpoint { node, .. } = conflict {
            let end = (node.as_str().into(), None);
            return self.absent.contains_key(&end) && !theirs.has(&end);
        }
        let is_decided = |of: &Element| {
            let is_there = now.has(of);
            is_there == theirs.has(of) && (is_there || self.absent.contains_key(of))
        };
        if !self.entities(&of).all(|of| is_decided(&of)) {
            return false;
        }
        match conflict {
            Conflict::Edge { ours, .. } => {
                let part = (of, None);
                let weight = ends(&part.0).and_then(|ends| theirs.weight(&ends));
                self.is_about(&part) && *ours == weight
            }
            Conflict::Attribute { key, ours, .. } => {
                let is_same = ours.as_ref() == theirs.attr(&of, key);
                let part = of_triple((of, Some(key.as_str().into())));
                is_same && self.is_about(&part) && is_in_both(&part, tip, &self.theirs)
            }
            Conflict::NodeInUse { edges, .. } => {
                let edges = edges.iter();
                let mut pairs =
                    edges.map(|(u, v)| pair(&u.as_str().into(), &v.as_str().into(), directed));
                self.absent.contains_key(&of)
                    && pairs.all(|ends| now.edge(&ends) == theirs.edge(&ends))
            }
            Conflict::AttributesInUse { keys, .. } => {
                self.absent.contains_key(&of)
                    && (keys.iter()).all(|key| now.attr(&of, key) == theirs.attr(&of, key))
            }
            // Everything that is missing is decided.
            Conflict::MissingAttributeTarget { .. } | Conflict::MissingEndpoint { .. } => true,
        }
    }
}

/// What the caller has decided about new conflicts.
#[derive(Default)]
struct Answers {
    /// The elements that were there on one side only, and what the other side had made of them.
    elements: HashSet<Element>,
    uses: HashSet<(Element, Part)>,
    /// In the commit that is being made: those of them that stay, and the values that have been decided.
    kept: HashSet<Element>,
    values: HashSet<Part>,
}

/// What all merges have decided that are made again together with other commits.
pub(crate) struct Decisions {
    /// The rule for nodes with which each merge is made again, by its number among the commits.
    rules: HashMap<usize, Nodes>,
    /// Those that their two versions do not give without a decision, in the order of the commits.
    merges: Vec<Merge>,
    answers: RefCell<Answers>,
}

impl Decisions {
    /// Those of the merges in `path`, commits of `snapshot`'s history in their order, which are made again by the
    /// rule `nodes`.
    pub(crate) fn new(snapshot: &Snapshot, path: &[&VersionMeta], nodes: Nodes) -> Result<Self> {
        let mut decisions = Decisions {
            rules: HashMap::new(),
            merges: Vec::new(),
            answers: RefCell::default(),
        };
        // From the last one to the first one, so that each version is made from one that is near.
        let (mut version, mut near) = (&snapshot.inner.meta, snapshot.clone());
        let mut merged_last: Option<Snapshot> = None;
        for (at, meta) in path.iter().enumerate().rev() {
            let (Some(parent), Some(merged)) = (&meta.parent, &meta.merged) else {
                continue;
            };
            // Nodes that are entities of their own in it can follow from their edges now.
            let is_plain =
                |rule: Option<Nodes>| rule.is_some_and(|r| r == nodes || r == Nodes::Explicit);
            let mut rule = meta.made_with();
            if is_plain(rule) {
                decisions.rules.insert(at, nodes);
                continue;
            }
            while !std::ptr::eq(&**version, *meta) {
                poll();
                version = version.parent.as_ref().expect("a commit of its history");
            }
            let made = near.rewind(version);
            let ours = made.rewind(parent);
            let from = merged_last.filter(|last| is_descendant(merged, last.meta()));
            let theirs = from.as_ref().unwrap_or(&ours).rewind(merged);
            (near, merged_last) = (ours.clone(), Some(theirs.clone()));
            rule = rule.or_else(|| Some(merge_again(snapshot, meta, &ours, &theirs)?.1));
            if is_plain(rule) {
                decisions.rules.insert(at, nodes);
                continue;
            }
            let sides = [ours, theirs, made];
            let merge = Merge::new(at, sides.clone(), nodes)?;
            let is_settled = rule.is_none();
            if is_settled && nodes == Nodes::Explicit && !merge.is_explained() {
                let implied = Merge::new(at, sides, Nodes::Implied)?;
                rule = implied.is_explained().then_some(Nodes::Implied);
            }
            decisions.rules.insert(at, rule.unwrap_or(nodes));
            // One that comes out by the other rule for nodes has decided nothing else.
            if is_settled || !merge.conflicts.is_empty() {
                decisions.merges.push(merge);
            }
        }
        decisions.merges.reverse();
        Ok(decisions)
    }

    /// The rule for nodes with which the merge number `at` is made again.
    pub(crate) fn rule(&self, at: usize) -> Nodes {
        self.rules[&at]
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.merges.is_empty()
    }

    fn merge(&self, at: usize) -> Option<&Merge> {
        let found = self.merges.binary_search_by_key(&at, |merge| merge.at);
        Some(&self.merges[found.ok()?])
    }

    /// `options` for the commit number `at`, which makes the changes of `theirs` on `tip`. They are asked where
    /// nothing is decided.
    pub(crate) fn options<'o>(
        &'o self,
        at: usize,
        tip: &'o Snapshot,
        theirs: &'o dyn Fn() -> Snapshot,
        options: &'o mut MergeOptions<'_>,
    ) -> MergeOptions<'o> {
        let mut answers = self.answers.borrow_mut();
        answers.kept.clear();
        answers.values.clear();
        let version = OnceCell::new();
        MergeOptions::from(options.nodes).with_resolver(move |conflict| {
            let here = self.merge(at);
            if here.is_some_and(|merge| merge.has_had(conflict, tip)) {
                // What it has decided otherwise is amended afterwards.
                return Ok(Resolution::Ours);
            }
            let from = self.merges.partition_point(|merge| merge.at <= at);
            let mut later = self.merges[from..].iter().inspect(|_| poll());
            if later.any(|merge| merge.knows(conflict, tip)) {
                return Ok(Resolution::Theirs);
            }
            let made = options.ask(conflict)?;
            if made != Resolution::Unresolved {
                self.note(conflict, &made, tip, version.get_or_init(theirs));
            }
            Ok(made)
        })
    }

    fn note(&self, conflict: &Conflict, made: &Resolution, tip: &Snapshot, theirs: &Snapshot) {
        use Resolution::{Ours, Value, Weight};
        let mut answers = self.answers.borrow_mut();
        let directed = tip.is_directed();
        let (_, mut of, _) = name(conflict, directed);
        let with = |key: &String| (of.clone(), Some(key.as_str().into()));
        let mut uses: Vec<Part> = Vec::new();
        match conflict {
            Conflict::Edge { .. } => uses.push((of.clone(), None)),
            Conflict::Attribute { key, .. } => uses.push(with(key)),
            Conflict::MissingAttributeTarget { key, .. } => uses.push(with(key)),
            Conflict::AttributesInUse { keys, .. } => uses.extend(keys.iter().map(with)),
            Conflict::MissingEndpoint { node, .. } => {
                uses.push((of, None));
                of = (node.as_str().into(), None);
            }
            Conflict::NodeInUse { edges, .. } => {
                let edges = edges.iter();
                let edges =
                    edges.map(|(u, v)| pair(&u.as_str().into(), &v.as_str().into(), directed));
                uses.extend(edges.map(|ends| (edge(&ends), None)));
            }
        }
        if let Conflict::Edge { .. } | Conflict::Attribute { .. } = conflict {
            answers.values.extend(uses.iter().cloned());
            answers.values.extend(uses.iter().cloned().map(of_triple));
        }
        let is_here = Content::of_snapshot(tip).has(&of);
        if is_here && Content::of_snapshot(theirs).has(&of) {
            return;
        }
        if is_here && matches!(made, Ours | Weight(Some(_)) | Value(Some(_))) {
            answers.kept.insert(of.clone());
        }
        answers
            .uses
            .extend(uses.into_iter().map(|part| (of.clone(), part)));
        answers.elements.insert(of);
    }

    /// Makes in `w` what the merge number `at` has amended, and what it has changed itself, as far as that holds.
    /// `w` is `tip` with `brought`, what the merge brings of `theirs` now, and `onto` is the new base of all
    /// commits. Whether there is something.
    pub(crate) fn amend(
        &self,
        at: usize,
        w: &mut Graph,
        [tip, onto, theirs]: [&Snapshot; 3],
        brought: &GraphDiff,
        options: &mut MergeOptions<'_>,
    ) -> Result<bool> {
        let Some(merge) = self.merge(at).filter(|merge| !merge.amended.is_empty()) else {
            return Ok(false);
        };
        let nodes = options.nodes;
        let answers = self.answers.borrow();
        let again = again::Again::new(merge, [tip, onto, theirs], brought, &answers, nodes);
        let (amended, mut own) = again.changes(w)?;
        drop(answers);
        if !amended.is_empty() {
            w.apply_elements(&amended, nodes)?;
        }
        retain_new(&mut own, &Content::of_graph(w));
        if !own.is_empty() {
            w.combine(&own, Theirs::Version(&|| merge.made.clone()), options)?;
        }
        Ok(!amended.is_empty() || !own.is_empty())
    }
}

/// Leaves out what is in `now` already.
fn retain_new(changes: &mut GraphDiff, now: &Content<'_>) {
    let is_there = |u: &Arc<str>, v: &Arc<str>| now.has(&(u.clone(), Some(v.clone())));
    let weight = |u: &Arc<str>, v: &Arc<str>| now.weight(&(u.clone(), v.clone()));
    let d = changes;
    d.added_nodes.retain(|id| !now.has(&node(id)));
    d.removed_nodes.retain(|id| now.has(&node(id)));
    d.added_edges.retain(|(u, v, w)| weight(u, v) != Some(*w));
    d.removed_edges.retain(|(u, v, _)| is_there(u, v));
    d.weight_changes
        .retain(|(u, v, _, w)| weight(u, v) != Some(*w));
    d.node_attr_changes
        .retain(|(id, key, _, value)| now.attr(&node(id), key) != value.as_ref());
    d.edge_attr_changes.retain(|(u, v, key, _, value)| {
        now.attr(&(u.clone(), Some(v.clone())), key) != value.as_ref()
    });
}
