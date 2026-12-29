//! What becomes of conflicts where the changes of two sides come together: [`MergeOptions`].
//!
//! For a weight or an attribute that is simple, because a side has a value to give. But a conflict can
//! also be about whether something is there: one side has removed a node or an edge, and the other one
//! has changed it or linked to it. A removal takes everything along that hangs on the element, and
//! nothing tells whether an edge has gone for its own sake or with its node. So a decision is about the
//! removal as a whole:
//!
//! * if it wins, all that the other side has made of the element goes with it;
//! * if it loses, the element is there as the other side has it: with its attributes, and a node with
//!   those of its edges whose other end is there, too.
//!
//! An element with several conflicts stays or comes back if one of them is decided like that. The others
//! then hold for their own part of it: one attribute, or the edges that they are about.
//!
//! In RDF, the conflict is about a triple ([`crate::rdf::annotations`]), and the side that wins has said
//! everything about it: whether it is asserted, and all of its annotations, wherever they are kept.
//!
//! What comes out is a change set without conflicts ([`Graph::settled`]), which is applied like any other
//! one. It is made of what the elements in question are now and what they become, so nothing in it depends
//! on what a change began with.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use crate::attrs::{Attrs, Value, check_value};
use crate::cancel::{self, Ticker};
use crate::diff::GraphDiff;
use crate::error::{Error, Result};
use crate::graph::{Graph, GraphState, Snapshot};
use crate::merge::{Conflict, Nodes};
use crate::multi::decode_record;
use crate::rdf::annotations::{ByTriple, Place, Reader, Then};
use crate::symbols::{Handle, NamesView, SymbolTable};

/// What a rule makes of one [`Conflict`] (see [`MergeOptions`]).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Resolution {
    /// Nothing. It stays a conflict, and the call fails with it.
    Unresolved,
    /// What is there stays: the side that the conflict calls `ours`.
    Ours,
    /// The change is made: the side that the conflict calls `theirs`.
    Theirs,
    /// The edge of a [`Conflict::Edge`] gets this weight, or goes (`None`).
    Weight(Option<u64>),
    /// The attribute of a [`Conflict::Attribute`] gets this value, or goes (`None`). For a parallel edge
    /// of a multigraph that is a record, as in the conflict: a map with its `weight` and its `attrs`.
    Value(Option<Value>),
}

type Resolver<'r> = dyn FnMut(&Conflict) -> Result<Resolution> + 'r;

enum Rule<'r> {
    Always(Resolution),
    Ask(Box<Resolver<'r>>),
}

/// What becomes of the timestamp of a commit that is replayed on a version with a later time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Times {
    /// It stays, so the commit does not fit there: [`Error::TimeOrder`].
    #[default]
    Keep,
    /// The commit gets the time of the version that it follows, and one that is late enough keeps its
    /// own. Then a timestamp says that the commit was not published before that moment.
    Move,
}

/// How the functions that bring the changes of two sides together do it: [`crate::merge_with`],
/// [`crate::merge_changes_with`], [`Graph::apply_diff_with`], [`crate::rebase_with`],
/// [`crate::amend_with`], [`crate::revert_with`] and [`crate::Repository::publish_with`]. Where they
/// take `impl Into<MergeOptions>`, a [`Nodes`] will do.
///
/// Without a rule for conflicts, one of them fails the call. With [`MergeOptions::with_resolution`] or
/// [`MergeOptions::with_resolver`] it is settled, and everything else is merged as before:
///
/// * A weight, an attribute or a parallel edge that both sides have changed gets the value of the side
///   that wins, or another one.
/// * One side has removed a node or an edge, and the other one has changed it, or linked to the node. If
///   the removal wins, all of that goes, too. If it loses, the element is there as the other side has
///   it, with its attributes, and a node with those of its edges whose other end is there. An element
///   with several conflicts goes only if all of them are decided like that.
/// * With [`Nodes::Implied`] and RDF, the side that wins has said everything about the triple: whether it
///   is there, and all of its annotations.
///
/// So `merge(a, b)` for `ours` has the content of `merge(b, a)` for `theirs`. `ours` is always what is
/// there already, as in [`Conflict`]: the version that is merged into, the new base of a rebase, the ref
/// that a version is published to.
///
/// ```
/// use chronograph_core::{Conflict, Graph, MergeOptions, Resolution, merge_with};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["shop", "depot"])?;
/// g.add_edge("depot", "shop", 5)?;
/// let base = g.commit("base");
/// let mut a = base.branch();
/// a.set_weight("depot", "shop", 7)?;
/// let mut b = base.branch();
/// b.set_weight("depot", "shop", 4)?;
/// let (a, b) = (a.commit("roadworks"), b.commit("new road"));
///
/// let ours = MergeOptions::new().with_resolution(Resolution::Ours);
/// assert_eq!(merge_with(&a, &b, "", None, ours)?.weight("depot", "shop")?, 7);
/// let slower = MergeOptions::new().with_resolver(|conflict| {
///     Ok(match conflict {
///         Conflict::Edge { ours, theirs, .. } => Resolution::Weight(*ours.max(theirs)),
///         _ => Resolution::Unresolved,
///     })
/// });
/// assert_eq!(merge_with(&b, &a, "", None, slower)?.weight("depot", "shop")?, 7);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub struct MergeOptions<'r> {
    pub(crate) nodes: Nodes,
    pub(crate) times: Times,
    rule: Rule<'r>,
}

impl Default for MergeOptions<'_> {
    fn default() -> Self {
        MergeOptions {
            nodes: Nodes::Explicit,
            times: Times::Keep,
            rule: Rule::Always(Resolution::Unresolved),
        }
    }
}

impl From<Nodes> for MergeOptions<'_> {
    fn from(nodes: Nodes) -> Self {
        MergeOptions::new().with_nodes(nodes)
    }
}

impl fmt::Debug for MergeOptions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("MergeOptions");
        out.field("nodes", &self.nodes).field("times", &self.times);
        match &self.rule {
            Rule::Always(resolution) => out.field("resolution", resolution),
            Rule::Ask(_) => out.field("resolver", &format_args!("..")),
        };
        out.finish()
    }
}

impl<'r> MergeOptions<'r> {
    /// Nodes are entities of their own, and a conflict fails the call.
    pub fn new() -> Self {
        MergeOptions::default()
    }

    /// Whether nodes follow from their edges. Always [`Nodes::Implied`] for RDF.
    pub fn with_nodes(mut self, nodes: Nodes) -> Self {
        self.nodes = nodes;
        self
    }

    /// What becomes of the timestamps of commits that are replayed ([`crate::rebase_with`],
    /// [`crate::Repository::publish_with`]). Functions that replay nothing do not read it.
    pub fn with_times(mut self, times: Times) -> Self {
        self.times = times;
        self
    }

    /// Settles every conflict in the same way: [`Resolution::Ours`] or [`Resolution::Theirs`].
    pub fn with_resolution(mut self, resolution: Resolution) -> Self {
        self.rule = Rule::Always(resolution);
        self
    }

    /// Asks `resolver` about every conflict, once for each. Its error ends the call, and nothing has
    /// changed. A function that replays several commits asks for each of them, and
    /// [`crate::Repository::publish_with`] asks again if it has to start again.
    pub fn with_resolver(
        mut self,
        resolver: impl FnMut(&Conflict) -> Result<Resolution> + 'r,
    ) -> Self {
        self.rule = Rule::Ask(Box::new(resolver));
        self
    }

    /// Whether some conflict may be settled.
    pub(crate) fn settles(&self) -> bool {
        !matches!(self.rule, Rule::Always(Resolution::Unresolved))
    }

    pub(crate) fn ask(&mut self, conflict: &Conflict) -> Result<Resolution> {
        match &mut self.rule {
            Rule::Always(resolution) => Ok(resolution.clone()),
            Rule::Ask(resolver) => resolver(conflict),
        }
    }
}

/// Where changes come from: what `theirs` has beside them.
#[derive(Clone, Copy)]
pub(crate) enum Theirs<'t> {
    /// The version that they lead to, which is only read if a conflict asks for it.
    Version(&'t dyn Fn() -> Snapshot),
    /// Nobody knows more than the change set says, which is this one as it was given.
    Changes(&'t GraphDiff),
}

/// Two nodes with an edge between them, in the order of their IDs if edges have no direction.
pub(crate) type Pair = (Arc<str>, Arc<str>);

/// A node, or an edge with its other end.
pub(crate) type Element = (Arc<str>, Option<Arc<str>>);

type Change<T> = (T, T);

/// A workspace or a version, read by node IDs.
pub(crate) struct Content<'a> {
    state: &'a GraphState,
    symbols: &'a SymbolTable,
    names: NamesView,
    directed: bool,
    multi: bool,
}

impl<'a> Content<'a> {
    pub(crate) fn of_graph(g: &'a Graph) -> Self {
        Content {
            state: &g.state,
            symbols: &g.lineage.symbols,
            names: g.names_view(),
            directed: g.is_directed(),
            multi: g.is_multigraph(),
        }
    }

    pub(crate) fn of_snapshot(s: &'a Snapshot) -> Self {
        Content {
            state: s.state(),
            symbols: &s.inner.lineage.symbols,
            names: s.names(),
            directed: s.is_directed(),
            multi: s.is_multigraph(),
        }
    }

    pub(crate) fn is_multi(&self) -> bool {
        self.multi
    }

    fn find(&self, id: &str) -> Option<Handle> {
        self.state.find(self.symbols, id)
    }

    fn node_attrs(&self, id: &str) -> Option<&'a Arc<Attrs>> {
        self.state.node_attr_map(self.find(id)?)
    }

    pub(crate) fn weight(&self, (u, v): &Pair) -> Option<u64> {
        let (u, v) = (self.find(u)?, self.find(v)?);
        self.state.edge_weight(u, v, &self.names)
    }

    /// The attributes of an edge, which are its parallel edges in a multigraph.
    fn edge_attrs(&self, (u, v): &Pair) -> Option<&'a Arc<Attrs>> {
        let (u, v) = (self.find(u)?, self.find(v)?);
        let key = if self.directed || u <= v {
            (u, v)
        } else {
            (v, u)
        };
        self.state.edge_attr_map(key)
    }

    /// The weight of an edge and its attributes, which are its parallel edges in a multigraph.
    pub(crate) fn edge(&self, ends: &Pair) -> Option<(u64, Option<&'a Arc<Attrs>>)> {
        let attrs = self.edge_attrs(ends).filter(|attrs| !attrs.is_empty());
        Some((self.weight(ends)?, attrs))
    }

    /// Whether a node or an edge is there.
    pub(crate) fn has(&self, (u, v): &Element) -> bool {
        match v {
            Some(v) => self.weight(&(u.clone(), v.clone())).is_some(),
            None => self.find(u).is_some(),
        }
    }

    pub(crate) fn attrs(&self, (u, v): &Element) -> Option<&'a Arc<Attrs>> {
        match v {
            Some(v) => self.edge_attrs(&(u.clone(), v.clone())),
            None => self.node_attrs(u),
        }
    }

    pub(crate) fn attr(&self, of: &Element, key: &str) -> Option<&'a Value> {
        self.attrs(of)?.get(key)
    }

    /// Whether a node has neither edges nor attributes.
    pub(crate) fn is_alone(&self, id: &str) -> bool {
        let has_attrs = || self.node_attrs(id).is_some_and(|attrs| !attrs.is_empty());
        let node = self.find(id);
        node.is_some_and(|h| self.state.out(h).is_empty() && self.state.inc(h).is_empty())
            && !has_attrs()
    }

    /// The edges at a node.
    pub(crate) fn edges_at(&self, id: &str) -> Vec<Pair> {
        let Some(h) = self.find(id) else {
            return Vec::new();
        };
        let ticker = Ticker::new();
        let pair = |u: Handle, v: Handle| {
            ticker.tick();
            pair(self.names.arc_ref(u), self.names.arc_ref(v), self.directed)
        };
        let out = self.state.out(h).iter().map(|a| pair(h, a.node));
        let inc = self.state.inc(h).iter().map(|a| pair(a.node, h));
        out.chain(inc).collect()
    }
}

pub(crate) fn pair(u: &Arc<str>, v: &Arc<str>, directed: bool) -> Pair {
    if directed || u <= v {
        (u.clone(), v.clone())
    } else {
        (v.clone(), u.clone())
    }
}

/// The changes of the attributes of an element, by their keys.
type AttrChanges<'c> = Vec<(&'c Arc<str>, Change<&'c Option<Value>>)>;

/// A change set by its elements.
struct Changes<'c> {
    nodes: HashMap<&'c str, bool>,
    weights: HashMap<Pair, Change<Option<u64>>>,
    attrs: HashMap<Element, AttrChanges<'c>>,
}

impl<'c> Changes<'c> {
    fn new(d: &'c GraphDiff, directed: bool) -> Self {
        let ticker = Ticker::new();
        let pair = |u, v| {
            ticker.tick();
            pair(u, v, directed)
        };
        let nodes = d.added_nodes.iter().map(|n| (&**n, true));
        let nodes = nodes.chain(d.removed_nodes.iter().map(|n| (&**n, false)));
        let mut weights = HashMap::new();
        weights.extend(
            d.added_edges
                .iter()
                .map(|(u, v, w)| (pair(u, v), (None, Some(*w)))),
        );
        weights.extend(
            d.removed_edges
                .iter()
                .map(|(u, v, w)| (pair(u, v), (Some(*w), None))),
        );
        let changed = d.weight_changes.iter();
        weights.extend(changed.map(|(u, v, a, b)| (pair(u, v), (Some(*a), Some(*b)))));
        let mut attrs: HashMap<Element, AttrChanges> = HashMap::new();
        for (n, k, before, after) in &d.node_attr_changes {
            ticker.tick();
            let of = attrs.entry((n.clone(), None)).or_default();
            of.push((k, (before, after)));
        }
        for (u, v, k, before, after) in &d.edge_attr_changes {
            let of = attrs.entry(edge(&pair(u, v))).or_default();
            of.push((k, (before, after)));
        }
        Changes {
            nodes: nodes.collect(),
            weights,
            attrs,
        }
    }

    fn attrs(&self, of: &Element) -> &[(&'c Arc<str>, Change<&'c Option<Value>>)] {
        self.attrs.get(of).map_or(&[], Vec::as_slice)
    }

    /// The attributes that it gives to an element that it brings.
    fn given(&self, of: &Element) -> Attrs {
        let given = self.attrs(of).iter();
        let given = given.filter_map(|(k, (_, after))| Some(((*k).clone(), (*after).clone()?)));
        given.collect()
    }

    /// The value that it gives to an attribute.
    fn after(&self, of: &Element, key: &str) -> Option<Value> {
        let mut attrs = self.attrs(of).iter();
        let (_, (_, after)) = attrs.find(|(k, _)| &***k == key)?;
        (*after).clone()
    }
}

fn edge((u, v): &Pair) -> Element {
    (u.clone(), Some(v.clone()))
}

fn node(id: &Arc<str>) -> Element {
    (id.clone(), None)
}

/// What has been decided.
#[derive(Default)]
struct Decisions {
    weights: HashMap<Pair, Option<u64>>,
    /// Attributes, and parallel edges.
    values: HashMap<Element, BTreeMap<Arc<str>, Option<Value>>>,
    /// Elements that are there although a side has removed them.
    there: HashSet<Element>,
    /// Edges with a conflict of their own.
    disputed: HashSet<Pair>,
    /// Edges that a removed node would have left, and that go although it stays.
    cut: HashSet<Pair>,
    /// Edges of the change that do not come, for want of an end.
    unlinked: HashSet<Pair>,
}

impl Decisions {
    fn value(&mut self, of: Element, key: &str, value: Option<Value>) {
        if value.is_some() {
            self.there.insert(of.clone());
        }
        self.values.entry(of).or_default().insert(key.into(), value);
    }

    /// Takes over what a rule has made of a conflict. `false` if it needs to know more than the change
    /// set tells: the weight of an edge that is gone here.
    fn add(
        &mut self,
        conflict: &Conflict,
        resolution: Resolution,
        changes: &Changes<'_>,
        now: &Content<'_>,
        knows_theirs: bool,
    ) -> Result<bool> {
        use Resolution::{Ours, Theirs, Value, Weight};
        let ends = |u: &str, v: &str| pair(&u.into(), &v.into(), now.directed);
        let element = |u: &str, v: &Option<String>| match v {
            Some(v) => edge(&ends(u, v)),
            None => (u.into(), None),
        };
        let wrong = |what: &str| {
            Err(Error::InvalidArgument(format!(
                "a rule cannot settle this conflict with {what}: {conflict}"
            )))
        };
        if let Conflict::Edge { u, v, .. }
        | Conflict::Attribute { u, v: Some(v), .. }
        | Conflict::MissingAttributeTarget { u, v: Some(v), .. }
        | Conflict::AttributesInUse { u, v: Some(v), .. } = conflict
        {
            self.disputed.insert(ends(u, v));
        }
        match conflict {
            Conflict::Edge {
                u, v, ours, theirs, ..
            } => {
                let weight = match resolution {
                    Ours => *ours,
                    Theirs => *theirs,
                    Weight(weight) => weight,
                    _ => return wrong("the value of an attribute"),
                };
                let ends = ends(u, v);
                if weight.is_some() {
                    self.there.insert(edge(&ends));
                }
                self.weights.insert(ends, weight);
            }
            Conflict::Attribute {
                u,
                v,
                key,
                ours,
                theirs,
                ..
            } => {
                let value = match resolution {
                    Ours => ours.clone(),
                    Theirs => theirs.clone(),
                    Value(value) => value,
                    _ => return wrong("a weight"),
                };
                if let Some(value) = &value {
                    check_value(value)?;
                }
                if let Some(v) = v
                    && value.is_some()
                    && !(knows_theirs || now.multi)
                {
                    // An edge that is gone here, and of which the change set may know this only.
                    let ends = ends(u, v);
                    if now.weight(&ends).is_none() && !changes.weights.contains_key(&ends) {
                        return Ok(false);
                    }
                }
                self.value(element(u, v), key, value);
            }
            Conflict::NodeInUse { node, edges } => match resolution {
                Ours => drop(self.there.insert((node.as_str().into(), None))),
                Theirs => self.cut.extend(edges.iter().map(|(u, v)| ends(u, v))),
                _ => return wrong("a value"),
            },
            Conflict::MissingEndpoint { u, v, node } => match resolution {
                Ours => drop(self.unlinked.insert(ends(u, v))),
                Theirs => drop(self.there.insert((node.as_str().into(), None))),
                _ => return wrong("a value"),
            },
            Conflict::MissingAttributeTarget { u, v, key } => {
                let of = element(u, v);
                match resolution {
                    Ours => self.value(of, key, None),
                    Theirs if v.is_some() && !knows_theirs => return Ok(false),
                    Theirs => {
                        let value = changes.after(&of, key);
                        self.value(of, key, value);
                    }
                    _ => return wrong("a value"),
                }
            }
            Conflict::AttributesInUse { u, v, keys } => {
                let of = element(u, v);
                match resolution {
                    Ours => drop(self.there.insert(of)),
                    Theirs => keys
                        .iter()
                        .for_each(|key| self.value(of.clone(), key, None)),
                    _ => return wrong("a value"),
                }
            }
        }
        Ok(true)
    }

    fn settle(&self, attrs: &mut Attrs, of: &Element) {
        for (key, value) in self.values.get(of).into_iter().flatten() {
            match value {
                Some(value) => drop(attrs.insert(key.clone(), value.clone())),
                None => drop(attrs.remove(key)),
            }
        }
    }

    fn is_decided(&self, of: &Element, key: &str) -> bool {
        self.values.get(of).is_some_and(|v| v.contains_key(key))
    }
}

/// Makes the elements that a change set and its conflicts concern.
struct Settling<'a> {
    now: Content<'a>,
    theirs: Option<Content<'a>>,
    changes: Changes<'a>,
    decisions: Decisions,
    /// Whether nodes are entities of their own.
    entities: bool,
}

impl Settling<'_> {
    fn is_removed(&self, id: &str) -> bool {
        self.changes.nodes.get(id) == Some(&false)
    }

    fn is_wanted(&self, id: &Arc<str>) -> bool {
        self.decisions.there.contains(&node(id))
    }

    /// Whether the node is there in the end.
    fn is_there(&self, id: &Arc<str>) -> bool {
        let without = match self.now.find(id) {
            Some(_) => !self.is_removed(id),
            None => self.changes.nodes.get(&**id) == Some(&true),
        };
        without || self.is_wanted(id)
    }

    /// Whether the node is not in the version that the change comes from. A merge that starts from several
    /// versions can have a change that does not say so.
    fn is_gone(&self, id: &str) -> bool {
        let theirs = self.theirs.as_ref();
        self.is_removed(id) || theirs.is_some_and(|theirs| theirs.find(id).is_none())
    }

    /// Whether the change removes the node, and has lost.
    fn stays(&self, id: &Arc<str>) -> bool {
        self.entities && self.is_wanted(id) && self.now.find(id).is_some() && self.is_gone(id)
    }

    /// Whether the node was removed here, and that has lost.
    fn returns(&self, id: &Arc<str>) -> bool {
        self.entities && self.is_wanted(id) && self.now.find(id).is_none()
    }

    /// The attributes of a node in the end; `None` if it is not there.
    fn node(&self, id: &Arc<str>) -> Option<Attrs> {
        let of = node(id);
        if self.entities && !self.is_there(id) {
            return None;
        }
        let own = |content: &Content<'_>| content.node_attrs(id).map(|attrs| (**attrs).clone());
        let mut attrs = if self.now.find(id).is_some() {
            let attrs = own(&self.now).unwrap_or_default();
            if self.stays(id) {
                attrs
            } else {
                self.changed(attrs, &of)
            }
        } else {
            let theirs = self.theirs.as_ref().filter(|_| self.returns(id));
            theirs.map_or_else(|| self.changes.given(&of), |t| own(t).unwrap_or_default())
        };
        self.decisions.settle(&mut attrs, &of);
        Some(attrs)
    }

    /// `attrs` with the changes that begin with them.
    fn changed(&self, mut attrs: Attrs, of: &Element) -> Attrs {
        for (key, (before, after)) in self.changes.attrs(of) {
            if attrs.get(*key) == before.as_ref() {
                match after {
                    Some(value) => drop(attrs.insert((*key).clone(), value.clone())),
                    None => drop(attrs.remove(*key)),
                }
            }
        }
        attrs
    }

    fn has_ends(&self, (u, v): &Pair) -> bool {
        !self.entities || (self.is_there(u) && self.is_there(v))
    }

    /// The weight and the attributes of an edge in the end; `None` if it is not there.
    fn edge(&self, ends: &Pair) -> Option<(u64, Attrs)> {
        let of = edge(ends);
        let (u, v) = ends;
        if !self.has_ends(ends) {
            return None;
        }
        let decided = self.decisions.weights.get(ends).copied();
        let change = self.changes.weights.get(ends);
        let disputed = self.decisions.disputed.contains(ends);
        let is_wanted = self.decisions.there.contains(&of);
        // A removal is about the edge itself, or took it along with a node.
        let is_kept = |along: bool| if disputed { is_wanted } else { along };
        let attrs_in = |content: &Content<'_>| -> Attrs {
            let attrs = content.edge_attrs(ends);
            attrs.map(|attrs| (**attrs).clone()).unwrap_or_default()
        };
        let (weight, mut attrs) = match self.now.weight(ends) {
            Some(_) if self.decisions.cut.contains(ends) => return None,
            Some(weight) if change.is_some_and(|(_, after)| after.is_none()) => {
                if !is_kept(self.stays(u) || self.stays(v)) {
                    return None;
                }
                (decided.flatten().unwrap_or(weight), attrs_in(&self.now))
            }
            Some(weight) => {
                let weight = match (decided, change) {
                    (Some(decided), _) => decided?,
                    (None, Some((before, Some(after)))) if *before == Some(weight) => *after,
                    _ => weight,
                };
                let attrs = attrs_in(&self.now);
                // A merge can start from an edge that is in none of its versions, so the change does not
                // name it. If `theirs` has none, and has lost, it stays as it is, by itself or with its node.
                let along = (is_wanted || self.stays(u) || self.stays(v))
                    && (self.theirs.as_ref()).is_some_and(|theirs| theirs.weight(ends).is_none());
                let attrs = if along {
                    attrs
                } else {
                    self.changed(attrs, &of)
                };
                (weight, attrs)
            }
            None if self.decisions.unlinked.contains(ends) => return None,
            None if is_kept(self.returns(u) || self.returns(v)) => {
                let theirs = self.theirs.as_ref();
                let weight = theirs.and_then(|t| t.weight(ends));
                let weight = weight.or_else(|| change.and_then(|(_, after)| *after));
                let attrs = theirs.map_or_else(|| self.changes.given(&of), attrs_in);
                (decided.flatten().or(weight)?, attrs)
            }
            None => {
                // One that comes is in no conflict itself, even if its attributes are.
                let (_, after) = change.filter(|(before, _)| before.is_none())?;
                ((*after)?, self.changes.given(&of))
            }
        };
        self.decisions.settle(&mut attrs, &of);
        Some((weight, attrs))
    }

    /// The parallel edges between two nodes in the end.
    fn records(&self, ends: &Pair) -> Attrs {
        let of = edge(ends);
        let (u, v) = ends;
        if !self.has_ends(ends) {
            return Attrs::new();
        }
        let now = self.now.edge_attrs(ends);
        let now = |key: &str| now.and_then(|records| records.get(key));
        let changes = self.changes.attrs(&of);
        let mut out = self.now.edge_attrs(ends).map(|r| (**r).clone());
        if self.decisions.cut.contains(ends) {
            // What the change knows of goes or stays with it, and the others do not.
            let known: HashSet<&str> = changes.iter().map(|(key, _)| &***key).collect();
            if let Some(out) = &mut out {
                out.retain(|key, _| known.contains(&**key));
            }
        }
        let mut out = out.unwrap_or_default();
        let unlinked = self.decisions.unlinked.contains(ends);
        let (stay, return_) = (
            self.stays(u) || self.stays(v),
            self.returns(u) || self.returns(v),
        );
        for (key, (before, after)) in changes {
            let held = now(key);
            if self.decisions.is_decided(&of, key) || held != before.as_ref() {
                continue;
            }
            match after {
                None if stay => {}
                None => drop(out.remove(*key)),
                Some(_) if held.is_none() && unlinked => {}
                Some(record) => drop(out.insert((*key).clone(), record.clone())),
            }
        }
        if let Some(theirs) = self.theirs.as_ref().filter(|_| return_) {
            let given: HashSet<&str> = changes.iter().map(|(key, _)| &***key).collect();
            for (key, record) in theirs.edge_attrs(ends).into_iter().flat_map(|r| r.iter()) {
                if now(key).is_none() && !given.contains(&**key) {
                    out.insert(key.clone(), record.clone());
                }
            }
        }
        self.decisions.settle(&mut out, &of);
        out
    }

    /// The change set that makes the elements what they become.
    fn changes(&self, changes: &GraphDiff) -> GraphDiff {
        let ticker = Ticker::new();
        let mut out = GraphDiff::default();
        let mut nodes: BTreeSet<Arc<str>> = BTreeSet::new();
        let mut edges: BTreeSet<Pair> = BTreeSet::new();
        let elements = self
            .changes
            .attrs
            .keys()
            .chain(self.decisions.values.keys());
        for (u, v) in elements.chain(&self.decisions.there) {
            ticker.tick();
            match v {
                Some(v) => drop(edges.insert((u.clone(), v.clone()))),
                None => drop(nodes.insert(u.clone())),
            }
        }
        edges.extend(self.changes.weights.keys().cloned());
        edges.extend(self.decisions.weights.keys().cloned());
        edges.extend(self.decisions.cut.iter().cloned());
        if self.entities {
            nodes.extend(changes.added_nodes.iter().cloned());
            nodes.extend(changes.removed_nodes.iter().cloned());
            for id in &nodes {
                if self.now.find(id).is_some() {
                    if self.is_removed(id) {
                        edges.extend(self.now.edges_at(id));
                    }
                } else if let Some(theirs) = self.theirs.as_ref().filter(|_| self.returns(id)) {
                    edges.extend(theirs.edges_at(id));
                }
            }
        } else {
            // They follow from the rest, except for those that stand alone.
            let ends = self.changes.weights.keys().flat_map(|(u, v)| [u, v]);
            let of = self.changes.attrs.keys();
            let of = of.flat_map(|(u, v)| [Some(u), v.as_ref()]).flatten();
            let mentioned: HashSet<&Arc<str>> = ends.chain(of).collect();
            let added = changes
                .added_nodes
                .iter()
                .filter(|n| !mentioned.contains(n));
            out.added_nodes = added.cloned().collect();
            out.removed_nodes = changes.removed_nodes.clone();
        }

        let empty = Attrs::new();
        for id in nodes {
            ticker.tick();
            let (held, attrs) = (self.now.find(&id), self.now.node_attrs(&id));
            let then = self.node(&id);
            if self.entities {
                match (held, &then) {
                    (Some(_), None) => out.removed_nodes.push(id.clone()),
                    (None, Some(_)) => out.added_nodes.push(id.clone()),
                    _ => {}
                }
            }
            let then = then.unwrap_or_default();
            for (key, before, after) in differing(attrs.map_or(&empty, |a| a), &then) {
                let change = (id.clone(), key, before, after);
                out.node_attr_changes.push(change);
            }
        }
        for ends in edges {
            ticker.tick();
            let (u, v) = ends.clone();
            let attrs = self.now.edge_attrs(&ends);
            let then = if self.now.multi {
                self.records(&ends)
            } else {
                let then = self.edge(&ends);
                let (u, v) = ends.clone();
                match (self.now.weight(&ends), then.as_ref().map(|(w, _)| *w)) {
                    (Some(w), None) => out.removed_edges.push((u, v, w)),
                    (None, Some(w)) => out.added_edges.push((u, v, w)),
                    (Some(a), Some(b)) if a != b => out.weight_changes.push((u, v, a, b)),
                    _ => {}
                }
                then.map(|(_, attrs)| attrs).unwrap_or_default()
            };
            for (key, before, after) in differing(attrs.map_or(&empty, |a| a), &then) {
                let change = (u.clone(), v.clone(), key, before, after);
                out.edge_attr_changes.push(change);
            }
        }
        out
    }
}

/// The entries in which two maps differ, by their keys: `(key, before, after)`.
fn differing(before: &Attrs, after: &Attrs) -> Vec<(Arc<str>, Option<Value>, Option<Value>)> {
    let keys: BTreeSet<&Arc<str>> = before.keys().chain(after.keys()).collect();
    let values = keys.into_iter().map(|key| {
        let [before, after] = [before, after].map(|attrs| attrs.get(key).cloned());
        (key.clone(), before, after)
    });
    values
        .filter(|(_, before, after)| before != after)
        .collect()
}

impl Graph {
    /// `changes`, whose conflicts with this workspace are `conflicts`, with every conflict settled:
    /// what is left to do has none. [`Error::MergeConflict`] with those that the rule leaves open.
    ///
    /// Without a version of `theirs`, what comes back here has what the change set says about it, and an
    /// edge whose weight it does not tell stays a conflict.
    pub(crate) fn settled(
        &self,
        changes: &GraphDiff,
        conflicts: Vec<Conflict>,
        theirs: Theirs<'_>,
        options: &mut MergeOptions<'_>,
    ) -> Result<GraphDiff> {
        let ticker = Ticker::new();
        let now = Content::of_graph(self);
        let by_element = Changes::new(changes, now.directed);
        let (mut decisions, mut open) = (Decisions::default(), Vec::new());
        // Triples that a side has won.
        let mut triples = Vec::new();
        for conflict in conflicts {
            ticker.tick();
            let resolution = options.ask(&conflict)?;
            let wins = match resolution {
                Resolution::Unresolved => {
                    open.push(conflict);
                    continue;
                }
                Resolution::Ours => Some(false),
                Resolution::Theirs => Some(true),
                _ => None,
            };
            if now.multi
                && let Resolution::Value(Some(record)) = &resolution
                && matches!(&conflict, Conflict::Attribute { v: Some(_), .. })
                && decode_record(record).is_none()
            {
                return Err(Error::InvalidArgument(format!(
                    "a parallel edge is a map with its \"weight\" and its \"attrs\", not {record}"
                )));
            }
            let knows_theirs = matches!(theirs, Theirs::Version(_));
            if !decisions.add(&conflict, resolution, &by_element, &now, knows_theirs)? {
                open.push(conflict);
            } else if let (
                Some(wins),
                Conflict::Attribute {
                    u, v: Some(v), key, ..
                },
            ) = (wins, conflict)
            {
                triples.push(([u, v, key], wins));
            }
        }
        if !open.is_empty() {
            return Err(Error::MergeConflict(open));
        }
        // An edge that is there has its ends.
        let edges = decisions
            .there
            .iter()
            .filter_map(|(u, v)| Some([u, v.as_ref()?]));
        let ends: Vec<Element> = edges.flatten().map(node).collect();
        decisions.there.extend(ends);

        let version = match theirs {
            Theirs::Version(theirs) => Some(theirs()),
            Theirs::Changes(_) => None,
        };
        let settling = Settling {
            now,
            theirs: version.as_ref().map(Content::of_snapshot),
            changes: by_element,
            decisions,
            entities: options.nodes == Nodes::Explicit,
        };
        let mut out = settling.changes(changes);
        let annotated = settling.now.multi && settling.now.directed && !settling.entities;
        if annotated && !triples.is_empty() {
            let now = Reader::of_graph(self);
            let then = match (&version, theirs) {
                (None, Theirs::Changes(given)) => Then::Changes(ByTriple::new(given)),
                (version, _) => {
                    let version = version.as_ref().expect("the version, or its changes");
                    Then::Version(Reader::of_snapshot(version))
                }
            };
            let (mut places, mut edits) = (HashSet::<Place>::new(), Vec::new());
            for (place, wins) in &triples {
                ticker.tick();
                let place = [&*place[0], &*place[1], &*place[2]];
                if let Some((of, changes)) = then.made_equal(place, &now) {
                    places.extend(of);
                    edits.extend(changes.into_iter().filter(|_| *wins));
                }
            }
            out.edge_attr_changes.retain(|(u, v, key, ..)| {
                ticker.tick();
                !places.contains(&(u.clone(), v.clone(), key.clone()))
            });
            out.edge_attr_changes.extend(edits);
            cancel::sort_by(&mut out.edge_attr_changes, |x, y| {
                (&*x.0, &*x.1, &*x.2).cmp(&(&*y.0, &*y.1, &*y.2))
            });
        }
        Ok(out)
    }

    /// Applies `changes`, and settles their conflicts as `options` tell. Whether there were any.
    pub(crate) fn apply_settled(
        &mut self,
        changes: &GraphDiff,
        theirs: Theirs<'_>,
        options: &mut MergeOptions<'_>,
    ) -> Result<bool> {
        match self.apply_elements(changes, options.nodes) {
            Err(Error::MergeConflict(conflicts)) if options.settles() => {
                let settled = self.settled(changes, conflicts, theirs, options)?;
                self.apply_elements(&settled, options.nodes)?;
                Ok(true)
            }
            applied => applied.map(|()| false),
        }
    }
}
