//! The snapshot relations: the facts of a version, and how they change between two versions.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::attrs::{Attrs, Value};
use crate::cancel::{self, Ticker};
use crate::diff::compose_all;
use crate::graph::Snapshot;
use crate::multi::decode_record;
use crate::rdf::Graphs;
use crate::rdf::mapping::split_key;
use crate::symbols::{Handle, NamesView};
use crate::version::{EdgeAttrChange, VersionMeta};

use super::compile::Builtin;
use super::term::Term;

/// One value of a snapshot fact: a node (by handle, so that loaders can cache its ID) or a term.
#[derive(Clone)]
pub(crate) enum Cell {
    Node(Handle),
    Term(Term),
}

/// A snapshot fact under construction.
pub(crate) type Fact = (Builtin, Vec<Cell>);

/// Which snapshot relations a program reads, and of which graphs `triple/3` holds the triples
/// (see [`Program::graphs`](super::compile::Program::graphs)).
#[derive(Clone, Copy, Default)]
pub(crate) struct Used<'g> {
    bits: u16,
    graphs: Option<&'g Graphs>,
}

impl<'g> Used<'g> {
    pub(crate) fn new(
        builtins: impl IntoIterator<Item = Builtin>,
        graphs: Option<&'g Graphs>,
    ) -> Self {
        let mut bits = 0u16;
        for b in builtins {
            bits |= 1 << b as u16;
        }
        Used { bits, graphs }
    }

    pub(crate) fn has(self, b: Builtin) -> bool {
        self.bits & (1 << b as u16) != 0
    }

    fn any(self, bs: &[Builtin]) -> bool {
        bs.iter().any(|b| self.has(*b))
    }

    /// The predicate that `triple/3` gives the parallel edge with this key, if it holds it.
    fn predicate(self, key: &Arc<str>) -> Option<Arc<str>> {
        match self.graphs {
            None => Some(key.clone()),
            Some(graphs) => match graphs.predicate_of(key)? {
                p if p.len() == key.len() => Some(key.clone()),
                p => Some(p.into()),
            },
        }
    }
}

/// The labels of a node: its `label` attribute if it is a string, and the string elements of
/// its `labels` attribute if it is a list (the convention of the query language).
fn labels(label: Option<&Value>, list: Option<&Value>) -> Vec<Arc<str>> {
    let mut out = Vec::new();
    if let Some(Value::Str(s)) = label {
        out.push(s.clone());
    }
    if let Some(Value::List(items)) = list {
        for item in items.iter() {
            if let Value::Str(s) = item
                && !out.contains(s)
            {
                out.push(s.clone());
            }
        }
    }
    out
}

/// The facts about node `h` (if present in `s`): `node`, `attr` and `label`.
pub(crate) fn node_facts(s: &Snapshot, h: Handle, used: Used, out: &mut Vec<Fact>) {
    let state = s.state();
    if !state.contains(h) {
        return;
    }
    if used.has(Builtin::Node) {
        out.push((Builtin::Node, vec![Cell::Node(h)]));
    }
    if !used.any(&[Builtin::Attr, Builtin::Label]) {
        return;
    }
    let Some(attrs) = state.node_attr_map(h) else {
        return;
    };
    if used.has(Builtin::Attr) {
        for (k, v) in attrs.iter() {
            if let Some(t) = Term::from_value(v) {
                out.push((
                    Builtin::Attr,
                    vec![
                        Cell::Node(h),
                        Cell::Term(Term::Str(k.clone())),
                        Cell::Term(t),
                    ],
                ));
            }
        }
    }
    if used.has(Builtin::Label) {
        for l in labels(attrs.get("label"), attrs.get("labels")) {
            out.push((
                Builtin::Label,
                vec![Cell::Node(h), Cell::Term(Term::Str(l))],
            ));
        }
    }
}

const EDGE_RELATIONS: [Builtin; 8] = [
    Builtin::Edge,
    Builtin::WEdge,
    Builtin::EAttr,
    Builtin::PEdge,
    Builtin::WPEdge,
    Builtin::Triple,
    Builtin::Quad,
    Builtin::PAttr,
];

/// The facts about the edge with canonical key `(u, v)` (if present in `s`), in both
/// orientations for an undirected edge between two different nodes: `edge`, `eattr` and, for
/// multigraphs, `pedge`, `triple`, `quad` and `pattr`.
pub(crate) fn edge_facts(
    s: &Snapshot,
    names: &NamesView,
    (u, v): (Handle, Handle),
    weight: Option<u64>,
    used: Used,
    out: &mut Vec<Fact>,
) {
    if !used.any(&EDGE_RELATIONS) {
        return;
    }
    let state = s.state();
    let Some(w) = weight.or_else(|| state.edge_weight(u, v, names)) else {
        return;
    };
    let attrs = state.edge_attr_map((u, v));
    let multi = s.is_multigraph();
    let orientations: &[(Handle, Handle)] = if !s.is_directed() && u != v {
        &[(u, v), (v, u)]
    } else {
        &[(u, v)]
    };
    let records: Vec<(Arc<str>, u64, Arc<Attrs>)> = match (multi, attrs) {
        (true, Some(attrs)) if used.any(&EDGE_RELATIONS[3..]) => attrs
            .iter()
            .filter_map(|(k, rec)| decode_record(rec).map(|(w, a)| (k.clone(), w, a)))
            .collect(),
        _ => Vec::new(),
    };
    for &(a, b) in orientations {
        let (na, nb) = (Cell::Node(a), Cell::Node(b));
        if used.has(Builtin::Edge) {
            out.push((Builtin::Edge, vec![na.clone(), nb.clone()]));
        }
        if used.has(Builtin::WEdge) {
            out.push((
                Builtin::WEdge,
                vec![na.clone(), nb.clone(), Cell::Term(Term::from(w))],
            ));
        }
        if used.has(Builtin::EAttr)
            && let Some(attrs) = attrs
        {
            for (k, val) in attrs.iter() {
                if let Some(t) = Term::from_value(val) {
                    out.push((
                        Builtin::EAttr,
                        vec![
                            na.clone(),
                            nb.clone(),
                            Cell::Term(Term::Str(k.clone())),
                            Cell::Term(t),
                        ],
                    ));
                }
            }
        }
        for (key, pw, pattrs) in &records {
            let k = Cell::Term(Term::Str(key.clone()));
            if used.has(Builtin::PEdge) {
                out.push((Builtin::PEdge, vec![na.clone(), nb.clone(), k.clone()]));
            }
            if used.has(Builtin::WPEdge) {
                out.push((
                    Builtin::WPEdge,
                    vec![
                        na.clone(),
                        nb.clone(),
                        k.clone(),
                        Cell::Term(Term::from(*pw)),
                    ],
                ));
            }
            if used.has(Builtin::Triple)
                && let Some(p) = used.predicate(key)
            {
                let p = Cell::Term(Term::Str(p));
                out.push((Builtin::Triple, vec![na.clone(), p, nb.clone()]));
            }
            if used.has(Builtin::Quad) {
                // No graph has an empty name, so `""` is the default graph. A key without a graph name
                // is a predicate as a whole; so no two keys make the same fact.
                let (p, g) = match split_key(key) {
                    (p, Some(g)) if !g.is_empty() => (Cell::Term(Term::from(p)), g),
                    _ => (k.clone(), ""),
                };
                let g = Cell::Term(Term::from(g));
                out.push((Builtin::Quad, vec![na.clone(), p, nb.clone(), g]));
            }
            if used.has(Builtin::PAttr) {
                for (ak, av) in pattrs.iter() {
                    if let Some(t) = Term::from_value(av) {
                        out.push((
                            Builtin::PAttr,
                            vec![
                                na.clone(),
                                nb.clone(),
                                k.clone(),
                                Cell::Term(Term::Str(ak.clone())),
                                Cell::Term(t),
                            ],
                        ));
                    }
                }
            }
        }
    }
}

/// Every snapshot fact of `s` in the relations `used`, node by node in ID order (each node's
/// facts, then those of the edges whose canonical key starts with it, neighbours in ID order).
pub(crate) fn all_facts(s: &Snapshot, used: Used, f: &mut dyn FnMut(&mut Vec<Fact>)) {
    let names = s.names();
    let state = s.state();
    let mut out = Vec::new();
    let ticker = Ticker::new();
    for h in s.sorted_handles(&names) {
        ticker.tick();
        node_facts(s, h, used, &mut out);
        if used.any(&EDGE_RELATIONS) {
            for a in state.out(h).iter() {
                ticker.tick();
                if s.edge_key(h, a.node) == (h, a.node) {
                    edge_facts(s, &names, (h, a.node), Some(a.weight()), used, &mut out);
                }
            }
        }
        f(&mut out);
        out.clear();
    }
}

/// A fact with its values resolved to terms (for diffs between versions).
pub(crate) type TermFact = (Builtin, Vec<Term>);

fn resolve(facts: Vec<Fact>, names: &NamesView) -> Vec<TermFact> {
    let mut out: Vec<TermFact> = facts
        .into_iter()
        .map(|(b, cells)| {
            let terms = cells
                .into_iter()
                .map(|c| match c {
                    Cell::Node(h) => Term::Str(names.arc(h)),
                    Cell::Term(t) => t,
                })
                .collect();
            (b, terms)
        })
        .collect();
    cancel::stable_sort_by(&mut out, Ord::cmp);
    out.dedup();
    out
}

/// The net changes of the snapshot facts from `old` to `new` (a descendant; `path` lists the
/// commits between them): `(fact, inserted)` pairs, deletions first, each sorted. Only nodes and
/// edges the commits touched are compared, so the cost follows the changes.
pub(crate) fn changes(
    old: &Snapshot,
    new: &Snapshot,
    path: &[&VersionMeta],
    used: Used,
) -> (Vec<TermFact>, Vec<TermFact>) {
    let names = new.names();
    let composed = compose_all(path);
    let mut nodes: BTreeSet<Handle> = BTreeSet::new();
    let mut edges: BTreeSet<(Handle, Handle)> = BTreeSet::new();
    for (h, (b, a)) in &composed.nodes {
        if b != a {
            nodes.insert(*h);
        }
    }
    for ((h, _), (b, a)) in &composed.node_attrs {
        if b != a {
            nodes.insert(*h);
        }
    }
    for (k, (b, a)) in &composed.edges {
        if b != a {
            edges.insert(*k);
        }
    }
    for ((k, _), (b, a)) in &composed.edge_attrs {
        if b != a {
            edges.insert(*k);
        }
    }
    // Visit the elements in ID order, so that the values are interned in an order that does not
    // depend on the handles other branches of the lineage assigned.
    let mut nodes: Vec<Handle> = nodes.into_iter().collect();
    cancel::sort_by(&mut nodes, |a, b| names.get(*a).cmp(names.get(*b)));
    let mut edges: Vec<(Handle, Handle)> = edges.into_iter().collect();
    let ids = |edge: &(Handle, Handle)| (names.get(edge.0), names.get(edge.1));
    cancel::sort_by(&mut edges, |a, b| ids(a).cmp(&ids(b)));
    let (mut before, mut after) = (Vec::new(), Vec::new());
    for &h in &nodes {
        cancel::poll();
        node_facts(old, h, used, &mut before);
        node_facts(new, h, used, &mut after);
    }
    for &k in &edges {
        cancel::poll();
        edge_facts(old, &names, k, None, used, &mut before);
        edge_facts(new, &names, k, None, used, &mut after);
    }
    let (before, after) = (resolve(before, &names), resolve(after, &names));
    let deleted = before
        .iter()
        .inspect(|_| cancel::poll())
        .filter(|f| after.binary_search(f).is_err())
        .cloned()
        .collect();
    let inserted = after
        .iter()
        .inspect(|_| cancel::poll())
        .filter(|f| before.binary_search(f).is_err())
        .cloned()
        .collect();
    (deleted, inserted)
}

fn quoted(names: &NamesView, h: Handle) -> String {
    format!("{:?}", names.get(h))
}

/// Whether turning the record `before` of the parallel edge `key` into `after` deletes a fact.
fn record_loses(key: &Arc<str>, before: &Value, after: Option<&Value>, used: Used) -> bool {
    let Some((weight, attrs)) = decode_record(before) else {
        return false;
    };
    match after.and_then(decode_record) {
        None => {
            used.any(&[Builtin::PEdge, Builtin::WPEdge, Builtin::Quad])
                || (used.has(Builtin::Triple) && used.predicate(key).is_some())
                || (used.has(Builtin::PAttr) && !attrs.is_empty())
        }
        Some((w, kept)) => {
            (used.has(Builtin::WPEdge) && w != weight)
                || (used.has(Builtin::PAttr) && attrs.iter().any(|(k, v)| kept.get(k) != Some(v)))
        }
    }
}

/// The `label` and `labels` attributes of the nodes whose labels the commits of a path changed so
/// far, starting from version `old`.
struct Labels<'a> {
    old: &'a Snapshot,
    now: HashMap<Handle, [Option<Value>; 2]>,
}

impl Labels<'_> {
    /// Follows a commit; returns the first label that a node had before it and lacks after it.
    fn follow(&mut self, meta: &VersionMeta) -> Option<(Handle, Arc<str>)> {
        let mut before: BTreeMap<Handle, Vec<Arc<str>>> = BTreeMap::new();
        for c in meta.delta.node_attrs() {
            let slot = match &*c.key {
                "label" => 0,
                "labels" => 1,
                _ => continue,
            };
            let now = self.now.entry(c.node).or_insert_with(|| {
                let attrs = self.old.state().node_attr_map(c.node);
                ["label", "labels"].map(|k| attrs.and_then(|a| a.get(k)).cloned())
            });
            before
                .entry(c.node)
                .or_insert_with(|| labels(now[0].as_ref(), now[1].as_ref()));
            now[slot] = c.after.clone();
        }
        before.into_iter().find_map(|(h, before)| {
            let now = &self.now[&h];
            let after = labels(now[0].as_ref(), now[1].as_ref());
            before
                .into_iter()
                .find(|l| !after.contains(l))
                .map(|l| (h, l))
        })
    }
}

/// The first commit on `path` (from `old` to `new`) that deletes a fact of a relation in `used`,
/// described for a rebuild reason. Exact, commit by commit: a fact that a later commit brings back
/// was deleted, and an attribute or an edge without a fact in these relations was not one.
pub(crate) fn first_deletion(
    old: &Snapshot,
    new: &Snapshot,
    path: &[&VersionMeta],
    used: Used,
) -> Option<String> {
    let names = new.names();
    let multi = new.is_multigraph();
    let mut labels = Labels {
        old,
        now: HashMap::new(),
    };
    path.iter().find_map(|meta| {
        let what = deletion(meta, &names, multi, used, &mut labels)?;
        let version = meta.id();
        Some(format!(
            "{what} in version {version} (snapshot facts deleted)"
        ))
    })
}

/// The first change of commit `meta` that deletes a fact of a relation in `used`.
fn deletion(
    meta: &VersionMeta,
    names: &NamesView,
    multi: bool,
    used: Used,
    labels: &mut Labels<'_>,
) -> Option<String> {
    let delta = &meta.delta;
    if used.has(Builtin::Node)
        && let Some(c) = delta.nodes.iter().find(|c| c.before && !c.after)
    {
        return Some(format!("node {} removed", quoted(names, c.node)));
    }
    for c in delta.edges.iter() {
        let Some(before) = c.before else { continue };
        let what = match c.after {
            None if used.any(&[Builtin::Edge, Builtin::WEdge]) => "removed",
            Some(after) if after != before && used.has(Builtin::WEdge) => "reweighted",
            _ => continue,
        };
        return Some(format!(
            "edge ({}, {}) {what}",
            quoted(names, c.u),
            quoted(names, c.v)
        ));
    }
    if used.has(Builtin::Attr)
        && let Some(c) = delta.node_attrs().iter().find(|c| c.before.is_some())
    {
        return Some(format!(
            "attribute {:?} of node {} changed",
            &*c.key,
            quoted(names, c.node)
        ));
    }
    if used.has(Builtin::Label)
        && let Some((node, label)) = labels.follow(meta)
    {
        return Some(format!(
            "label {:?} of node {} removed",
            &*label,
            quoted(names, node)
        ));
    }
    let loses = |c: &&EdgeAttrChange| {
        c.before.as_ref().is_some_and(|before| {
            used.has(Builtin::EAttr)
                || (multi && record_loses(&c.key, before, c.after.as_ref(), used))
        })
    };
    delta.edge_attrs().iter().find(loses).map(|c| {
        format!(
            "attribute {:?} of edge ({}, {}) changed",
            &*c.key,
            quoted(names, c.u),
            quoted(names, c.v)
        )
    })
}
