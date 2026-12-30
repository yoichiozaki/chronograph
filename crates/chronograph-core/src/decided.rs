//! What merges have decided, for where they are made again.
//!
//! A merge that has settled conflicts ([`MergeOptions`]) has a content that does not follow from the two
//! versions alone. When [`crate::rebase`] and the others make it again, it must decide in the same way, but
//! it must not bring back what others have taken back since. So it is no commit with changes of its own.
//! It is made again as a merge, and its content tells what it has decided. Nothing has to tell how:
//!
//! * The two versions have the conflicts that the merge had. If all of them are decided for the version that
//!   it was made on, the two give a content. What the merge has instead is what it has *amended*. That and what
//!   the conflicts were about is what it has decided.
//! * A conflict is the same one if it is about the same thing and both sides have there what they had. Nobody
//!   is asked about it again.
//! * What the merge has decided comes out again where both sides have what they had ([`again`]), also where that
//!   is no conflict any more. So does everything else that it has made of its first version: on the new base, a
//!   commit before the merge can bring something back that the merge takes away.
//! * A value that neither side had is a change of the merge itself. It is made again like that of a commit.
//! * The commits before the merge are in conflict with what it has merged if the new base has that already. The
//!   merge has decided about it, but after all of them. So they go on with what they have, and the merge
//!   makes of it what it has made of it before.
//! * A merge in which nodes have followed from their edges can have conflicts because they are entities now, and one
//!   in which somebody has settled these can have the same content. Nobody can tell which one it is. Either way it is
//!   made again by its own rule: edges and values as above, and nodes follow from them.
//!
//! Every other conflict is a new one, and the caller has to decide. So does a merge without conflicts leave it
//! to the caller what becomes of the commits before it: it has decided nothing. An answer of the caller counts
//! more than what a merge has decided. It is about the values that were in conflict, and about no others. But an
//! edge that the caller takes away does not stay for something that has been decided about it before.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::attrs::Value;
use crate::cancel::poll;
use crate::diff::{GraphDiff, diff};
use crate::error::Result;
use crate::graph::{Graph, Snapshot};
use crate::merge::{Conflict, Nodes, RULES, explain};
use crate::merge_base::incoming;
use crate::rdf::annotations::{Reader, says_the_same, triple_of};
use crate::resolve::{Content, Element, MergeOptions, Pair, Resolution, Theirs, pair};
use crate::travel::Rewound;
use crate::version::VersionMeta;

mod again;

/// A value that an element has: an attribute or a parallel edge by its key. Without a key, that is the weight of
/// an edge, or that a node is there.
type Part = (Element, Option<Arc<str>>);

/// The changes of parallel edges: what was there and what is there then.
type Rows = HashMap<Part, [Option<Value>; 2]>;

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

/// Whether two versions that have the same value here say the same about the triple that it asserts, if it is one.
fn is_in_both(((u, v), key): &Part, a: &Snapshot, b: &Snapshot) -> bool {
    let (Some(v), Some(key)) = (v, key) else {
        return true;
    };
    if !a.is_multigraph() || !a.is_directed() {
        return true;
    }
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
    /// Everything that the merge has made of `ours`.
    changed: GraphDiff,
    /// Whether nodes are entities of their own in the conflicts.
    entities: bool,
    conflicts: Vec<Conflict>,
    names: HashMap<Name, usize>,
    /// What each conflict is about, and all of that: where one side does not have an element, what the other one
    /// has made of it.
    uses: Vec<Vec<Part>>,
    used: HashSet<Part>,
    /// The values and the edges that the conflicts are about.
    values: HashSet<Part>,
    edges: HashSet<Pair>,
    /// The nodes and edges that they are about and that one of the two does not have, with their conflicts.
    absent: HashMap<Element, Vec<usize>>,
    /// The same merge by the other rule, if that is how it is made again.
    by_rule: Option<Box<Merge>>,
}

impl Merge {
    /// `made`, a merge of `theirs` into `ours`. `nodes` is the rule for nodes in its conflicts.
    fn new(at: usize, [ours, theirs, made]: [Snapshot; 3], nodes: Nodes) -> Result<Merge> {
        let mut conflicts = Vec::new();
        let mut options = MergeOptions::from(nodes).with_resolver(|conflict| {
            conflicts.push(conflict.clone());
            Ok(Resolution::Ours)
        });
        let changes = incoming(&ours, None, &theirs, nodes)?.changes(&ours, &theirs);
        let mut plain = ours.branch().draft();
        plain.apply_settled(&changes, Theirs::Version(&|| theirs.clone()), &mut options)?;
        let plain = plain.commit("");
        drop(options);
        let directed = ours.is_directed();
        let rows = changes.edge_attr_changes.into_iter();
        let rows = rows.filter(|_| ours.is_multigraph() && !conflicts.is_empty());
        let rows = rows.map(|(u, v, key, before, after)| {
            let part = (edge(&pair(&u, &v, directed)), Some(key));
            (part, [before, after])
        });
        let rows: Rows = rows.collect();
        let mut merge = Merge {
            at,
            amended: diff(&plain, &made)?,
            changed: diff(&ours, &made)?,
            plain,
            ours,
            theirs,
            made,
            entities: nodes == Nodes::Explicit,
            conflicts: Vec::new(),
            names: HashMap::new(),
            uses: Vec::new(),
            used: HashSet::new(),
            values: HashSet::new(),
            edges: HashSet::new(),
            absent: HashMap::new(),
            by_rule: None,
        };
        for conflict in conflicts {
            poll();
            merge.add(conflict, &rows);
        }
        Ok(merge)
    }

    /// What a conflict is about. In a multigraph, the edges between two nodes are those of the parallel edges that one
    /// side has made: `rows` are the changes of the merge.
    fn uses(&self, conflict: &Conflict, of: &Element, rows: &Rows) -> Vec<Part> {
        let with = |key: &String| (of.clone(), Some(key.as_str().into()));
        let is_multi = self.made.is_multigraph();
        let edges = |of: Element, side: &Snapshot, is_new: &dyn Fn(&Part, &Value) -> bool| {
            if !is_multi {
                return vec![(of, None)];
            }
            let side = Content::of_snapshot(side);
            let records = side
                .attrs(&of)
                .into_iter()
                .flat_map(|records| records.iter());
            let parts = records.map(|(key, record)| ((of.clone(), Some(key.clone())), record));
            let parts = parts.filter(|(part, record)| is_new(part, record));
            parts.map(|(part, _)| part).collect()
        };
        match conflict {
            Conflict::Edge { .. } => vec![(of.clone(), None)],
            Conflict::Attribute { key, .. } | Conflict::MissingAttributeTarget { key, .. } => {
                vec![with(key)]
            }
            Conflict::AttributesInUse { keys, .. } => keys.iter().map(with).collect(),
            Conflict::MissingEndpoint { .. } => edges(of.clone(), &self.theirs, &|part, _| {
                rows.get(part).is_some_and(|[_, after]| after.is_some())
            }),
            Conflict::NodeInUse { edges: pairs, .. } => {
                let directed = self.made.is_directed();
                let pairs = pairs.iter();
                let pairs =
                    pairs.map(|(u, v)| pair(&u.as_str().into(), &v.as_str().into(), directed));
                let uses = pairs.map(|ends| {
                    // What the change takes away as it is, nobody has made anything of.
                    edges(edge(&ends), &self.ours, &|part, record| {
                        let is_gone = |[before, after]: &[Option<Value>; 2]| {
                            after.is_none() && before.as_ref() == Some(record)
                        };
                        !rows.get(part).is_some_and(is_gone)
                    })
                });
                uses.flatten().collect()
            }
        }
    }

    fn add(&mut self, conflict: Conflict, rows: &Rows) {
        let (number, directed) = (self.conflicts.len(), self.made.is_directed());
        let name = name(&conflict, directed);
        let of = name.1.clone();
        let uses = self.uses(&conflict, &of, rows);
        self.used.extend(uses.iter().cloned());
        self.uses.push(uses);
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
        // Nodes that are no entities follow from what they have. One that stands alone does not.
        let is_known = |id: &Arc<str>, version: &Snapshot| match self.entities {
            true => knows(id, None, None),
            false => !Content::of_snapshot(version).is_alone(id),
        };
        let nodes = d.added_nodes.iter().all(|id| is_known(id, &self.made))
            && d.removed_nodes.iter().all(|id| is_known(id, &self.plain));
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

    /// What the merge has made of something that is in conflict where it is made again, as an answer: that is with
    /// what the branch goes on.
    fn outcome(&self, conflict: &Conflict) -> Resolution {
        use Resolution::{Ours, Theirs, Value, Weight};
        let (_, of, _) = name(conflict, self.made.is_directed());
        let made = Content::of_snapshot(&self.made);
        match conflict {
            Conflict::Edge { ours, theirs, .. } => {
                match ends(&of).and_then(|ends| made.weight(&ends)) {
                    weight if weight == *theirs => Theirs,
                    weight if weight == *ours => Ours,
                    weight => Weight(weight),
                }
            }
            Conflict::Attribute {
                key, ours, theirs, ..
            } => {
                let value = made.attr(&of, key).cloned();
                let part = of_triple((of, Some(key.as_str().into())));
                match value {
                    value if value == *theirs && is_in_both(&part, &self.made, &self.theirs) => {
                        Theirs
                    }
                    value if value == *ours => Ours,
                    value => Value(value),
                }
            }
            Conflict::NodeInUse { .. } | Conflict::AttributesInUse { .. } if made.has(&of) => Ours,
            Conflict::MissingEndpoint { .. } if !made.has(&of) => Ours,
            Conflict::MissingAttributeTarget { key, .. } if made.attr(&of, key).is_none() => Ours,
            _ => Theirs,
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
            Conflict::Edge {
                ours, theirs: to, ..
            } => {
                let ends = ends(&of).expect("an edge");
                let is_same = match to {
                    Some(_) => *ours == theirs.weight(&ends),
                    // The edge would take its attributes along.
                    None => now.edge(&ends) == theirs.edge(&ends),
                };
                is_same && self.is_about(&(of, None))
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
    /// The elements that only one side had.
    elements: HashSet<Element>,
    /// What the new base has made of something that a commit takes away, where the caller has decided for the commit:
    /// what was there then.
    refused: HashMap<Part, Held>,
    current: Current,
}

/// The answers about the commit that is being made.
#[derive(Default)]
struct Current {
    /// The values that have been decided, and what they are then.
    values: HashSet<Part>,
    made: Vec<(Part, Option<Held>)>,
    /// The elements that are there because of an answer.
    kept: HashSet<Element>,
    /// What the commit has made of something that is missing, where the caller has decided against it.
    refused: HashMap<Part, Held>,
}

/// What all merges have decided that are made again together with other commits.
pub(crate) struct Decisions {
    /// The rule for nodes with which each merge is made again, by its number among the commits.
    rules: HashMap<usize, Nodes>,
    /// Those that their two versions do not give without a decision, in the order of the commits.
    merges: Vec<Merge>,
    /// The version that the commits were made on, if there are such merges.
    base: Option<Snapshot>,
    answers: RefCell<Answers>,
}

impl Decisions {
    /// Those of the merges in `path`, commits of `snapshot`'s history in their order, which are made again by the
    /// rule `nodes`.
    pub(crate) fn new(
        snapshot: &Snapshot,
        path: &[&Arc<VersionMeta>],
        nodes: Nodes,
    ) -> Result<Self> {
        let mut decisions = Decisions {
            rules: HashMap::new(),
            merges: Vec::new(),
            base: None,
            answers: RefCell::default(),
        };
        // From the last one to the first one, so that each version is made from one that is near.
        let mut rewound = Rewound::default();
        for (at, &meta) in path.iter().enumerate().rev() {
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
            let [made, ours, theirs] =
                [meta, parent, merged].map(|version| rewound.version(snapshot, version));
            rule = rule.or_else(|| Some(explain(&meta.delta, &ours, &theirs, &RULES)?.0));
            if is_plain(rule) {
                decisions.rules.insert(at, nodes);
                continue;
            }
            let sides = [ours, theirs, made];
            let is_settled = rule.is_none();
            let mut merge = Merge::new(at, sides.clone(), nodes)?;
            if nodes == Nodes::Explicit && !(is_settled && merge.is_explained()) {
                let implied = Merge::new(at, sides, Nodes::Implied)?;
                if implied.is_explained() {
                    rule = Some(Nodes::Implied);
                    merge.by_rule = Some(Box::new(implied));
                }
            }
            decisions.rules.insert(at, rule.unwrap_or(nodes));
            if is_settled || !merge.conflicts.is_empty() {
                decisions.merges.push(merge);
            }
        }
        if !decisions.merges.is_empty() {
            let base = path.first().and_then(|first| first.parent.as_ref());
            decisions.base = base.map(|base| rewound.version(snapshot, base));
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

    /// The merge number `at`, by the rule with which it is made again.
    fn merge(&self, at: usize) -> Option<&Merge> {
        let found = self.merges.binary_search_by_key(&at, |merge| merge.at);
        let merge = &self.merges[found.ok()?];
        Some(merge.by_rule.as_deref().unwrap_or(merge))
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
        self.answers.borrow_mut().current = Current::default();
        let version = OnceCell::new();
        MergeOptions::from(options.nodes).with_resolver(move |conflict| {
            let here = self.merge(at);
            if here.is_some_and(|merge| merge.has_had(conflict, tip)) {
                // What it has decided otherwise is amended afterwards.
                return Ok(match self.has_dropped(conflict, tip) {
                    true => Resolution::Theirs,
                    false => Resolution::Ours,
                });
            }
            let from = self.merges.partition_point(|merge| merge.at <= at);
            let mut later = self.merges[from..].iter().inspect(|_| poll());
            if later.any(|merge| merge.knows(conflict, tip)) {
                return Ok(here.map_or(Resolution::Theirs, |merge| merge.outcome(conflict)));
            }
            let made = options.ask(conflict)?;
            if made != Resolution::Unresolved {
                self.note(conflict, &made, tip, version.get_or_init(theirs));
            }
            Ok(made)
        })
    }

    /// Whether the caller has just taken the edge of `tip` away that has the attribute of this conflict. It does
    /// not stay for something that has been decided before.
    fn has_dropped(&self, conflict: &Conflict, tip: &Snapshot) -> bool {
        let Conflict::Attribute { v: Some(_), .. } = conflict else {
            return false;
        };
        let part = (name(conflict, tip.is_directed()).1, None);
        let weight = held(&Content::of_snapshot(tip), &part);
        weight.is_some() && self.answers.borrow().refused.get(&part) == weight.as_ref()
    }

    fn note(&self, conflict: &Conflict, made: &Resolution, tip: &Snapshot, theirs: &Snapshot) {
        use Resolution::{Ours, Theirs, Value, Weight};
        let mut answers = self.answers.borrow_mut();
        let answers = &mut *answers;
        let directed = tip.is_directed();
        let [here, there] = [tip, theirs].map(Content::of_snapshot);
        let (_, mut of, _) = name(conflict, directed);
        let with = |key: &String| (of.clone(), Some(key.as_str().into()));
        let link = |of: Element| (of, None);
        // What it is about, whether the commit takes that away, and whether it is there in the end.
        let is_there = |ours: bool, theirs: bool| match made {
            Ours => ours,
            Theirs => theirs,
            Weight(weight) => weight.is_some(),
            Value(value) => value.is_some(),
            Resolution::Unresolved => false,
        };
        let (parts, is_taken, stays): (Vec<Part>, bool, bool) = match conflict {
            Conflict::Edge { ours, theirs, .. } => {
                let stays = is_there(ours.is_some(), theirs.is_some());
                (vec![link(of.clone())], theirs.is_none(), stays)
            }
            Conflict::Attribute {
                key, ours, theirs, ..
            } => {
                let stays = is_there(ours.is_some(), theirs.is_some());
                (vec![with(key)], theirs.is_none(), stays)
            }
            Conflict::MissingAttributeTarget { key, .. } => {
                (vec![with(key)], false, *made == Theirs)
            }
            Conflict::AttributesInUse { keys, .. } => {
                (keys.iter().map(with).collect(), true, *made == Ours)
            }
            Conflict::MissingEndpoint { node, .. } => {
                let parts = vec![link(std::mem::replace(
                    &mut of,
                    (node.as_str().into(), None),
                ))];
                (parts, false, *made == Theirs)
            }
            Conflict::NodeInUse { edges, .. } => {
                let ends = |(u, v): &(String, String)| {
                    pair(&u.as_str().into(), &v.as_str().into(), directed)
                };
                let parts = edges.iter().map(|ends_of| link(edge(&ends(ends_of))));
                (parts.collect(), true, *made == Ours)
            }
        };
        if let Conflict::Edge { .. } | Conflict::Attribute { .. } = conflict {
            for part in &parts {
                let value = match made {
                    Ours => held(&here, part),
                    Theirs => held(&there, part),
                    Weight(weight) => weight.map(Held::Weight),
                    Value(value) => value.clone().map(Held::Value),
                    Resolution::Unresolved => None,
                };
                let current = &mut answers.current;
                current
                    .values
                    .extend([part.clone(), of_triple(part.clone())]);
                current.made.push((part.clone(), value));
            }
        }
        if !stays {
            let (side, refused) = match is_taken {
                true => (&here, &mut answers.refused),
                false => (&there, &mut answers.current.refused),
            };
            for part in parts {
                poll();
                // Between two nodes of a multigraph, that is every parallel edge.
                let is_link = side.is_multi() && part.1.is_none() && part.0.1.is_some();
                let keys = side.attrs(&part.0).filter(|_| is_link).into_iter();
                let all = keys.flat_map(|records| records.keys());
                let all = all.map(|key| (part.0.clone(), Some(key.clone())));
                let all: Vec<Part> = all.collect();
                let parts = if is_link { all } else { vec![part] };
                let parts = parts.into_iter();
                refused.extend(parts.filter_map(|part| Some((part.clone(), held(side, &part)?))));
            }
        }
        if here.has(&of) && there.has(&of) {
            return;
        }
        if stays {
            answers.current.kept.insert(of.clone());
        }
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
        let (Some(merge), Some(base)) = (self.merge(at), &self.base) else {
            return Ok(false);
        };
        let nodes = options.nodes;
        let answers = self.answers.borrow();
        let versions = [tip, base, onto, theirs];
        let again = again::Again::new(merge, versions, brought, &answers, nodes);
        let (amended, mut own) = again.changes(w)?;
        drop(answers);
        if !amended.is_empty() {
            w.apply_elements(&amended, nodes)?;
        }
        // (An annotation can move from one parallel edge to another one, which is more than two changes.)
        let is_annotated = w.is_multigraph() && w.is_directed() && nodes == Nodes::Implied;
        retain_new(&mut own, &Content::of_graph(w), !is_annotated);
        if !own.is_empty() {
            // What the caller has decided is not there again with something else.
            let answered = again::with(&merge.made, &self.answers.borrow().current.made, nodes)?;
            w.combine(&own, Theirs::Version(&|| answered.clone()), options)?;
        }
        Ok(!amended.is_empty() || !own.is_empty())
    }
}

/// Leaves out what is in `now` already, and of the `values` of edges as well if they are changes by themselves.
fn retain_new(changes: &mut GraphDiff, now: &Content<'_>, values: bool) {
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
        !values || now.attr(&(u.clone(), Some(v.clone())), key) != value.as_ref()
    });
}
