//! The snapshot relations: the facts of a version, and how they change between two versions.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::attrs::{Attrs, Value};
use crate::diff::compose_all;
use crate::graph::Snapshot;
use crate::multi::decode_record;
use crate::rdf::Graphs;
use crate::symbols::{Handle, NamesView};
use crate::version::VersionMeta;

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
fn labels(attrs: &Attrs) -> Vec<Arc<str>> {
    let mut out = Vec::new();
    if let Some(Value::Str(s)) = attrs.get("label") {
        out.push(s.clone());
    }
    if let Some(Value::List(items)) = attrs.get("labels") {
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
        for l in labels(attrs) {
            out.push((
                Builtin::Label,
                vec![Cell::Node(h), Cell::Term(Term::Str(l))],
            ));
        }
    }
}

const EDGE_RELATIONS: [Builtin; 7] = [
    Builtin::Edge,
    Builtin::WEdge,
    Builtin::EAttr,
    Builtin::PEdge,
    Builtin::WPEdge,
    Builtin::Triple,
    Builtin::PAttr,
];

/// The facts about the edge with canonical key `(u, v)` (if present in `s`), in both
/// orientations for an undirected edge between two different nodes: `edge`, `eattr` and, for
/// multigraphs, `pedge`, `triple` and `pattr`.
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
    for h in s.sorted_handles(&names) {
        node_facts(s, h, used, &mut out);
        if used.any(&EDGE_RELATIONS) {
            for a in state.out(h).iter() {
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
    out.sort();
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
    nodes.sort_by(|a, b| names.get(*a).cmp(names.get(*b)));
    let mut edges: Vec<(Handle, Handle)> = edges.into_iter().collect();
    edges.sort_by(|a, b| (names.get(a.0), names.get(a.1)).cmp(&(names.get(b.0), names.get(b.1))));
    let (mut before, mut after) = (Vec::new(), Vec::new());
    for &h in &nodes {
        node_facts(old, h, used, &mut before);
        node_facts(new, h, used, &mut after);
    }
    for &k in &edges {
        edge_facts(old, &names, k, None, used, &mut before);
        edge_facts(new, &names, k, None, used, &mut after);
    }
    let (before, after) = (resolve(before, &names), resolve(after, &names));
    let deleted = before
        .iter()
        .filter(|f| after.binary_search(f).is_err())
        .cloned()
        .collect();
    let inserted = after
        .iter()
        .filter(|f| before.binary_search(f).is_err())
        .cloned()
        .collect();
    (deleted, inserted)
}

fn quoted(names: &NamesView, h: Handle) -> String {
    format!("{:?}", names.get(h))
}

/// The first change of commit `meta` that may delete a fact of a relation in `used`, described
/// for a rebuild reason. Errs on the side of reporting: a `label` attribute that changes may
/// delete a label that the `labels` list still provides.
pub(crate) fn first_deletion(
    meta: &VersionMeta,
    names: &NamesView,
    multi: bool,
    used: Used,
) -> Option<String> {
    let delta = &meta.delta;
    let version = meta.id();
    let node_rels = [Builtin::Node];
    if used.any(&node_rels) {
        for c in delta.nodes.iter() {
            if c.before && !c.after {
                return Some(format!(
                    "node {} removed in version {version} (facts of node/1 deleted)",
                    quoted(names, c.node)
                ));
            }
        }
    }
    for c in delta.edges.iter() {
        let Some(b) = c.before else { continue };
        let removed = c.after.is_none();
        let what = if removed && used.any(&[Builtin::Edge, Builtin::WEdge, Builtin::EAttr]) {
            Some("removed")
        } else if c.after != Some(b) && used.has(Builtin::WEdge) {
            Some("reweighted")
        } else {
            None
        };
        if let Some(what) = what {
            return Some(format!(
                "edge ({}, {}) {what} in version {version} (snapshot facts deleted)",
                quoted(names, c.u),
                quoted(names, c.v)
            ));
        }
    }
    for c in delta.node_attrs().iter() {
        let Some(b) = &c.before else { continue };
        let attr = used.has(Builtin::Attr);
        let label = used.has(Builtin::Label)
            && match &*c.key {
                "label" => matches!(b, Value::Str(_)) && c.after.as_ref() != Some(b),
                "labels" => match b {
                    Value::List(items) => items.iter().any(|item| {
                        matches!(item, Value::Str(_))
                            && !matches!(&c.after, Some(Value::List(new)) if new.contains(item))
                    }),
                    _ => false,
                },
                _ => false,
            };
        if attr || label {
            return Some(format!(
                "attribute {:?} of node {} changed in version {version} (snapshot facts deleted)",
                &*c.key,
                quoted(names, c.node)
            ));
        }
    }
    for c in delta.edge_attrs().iter() {
        let Some(b) = &c.before else { continue };
        let multi_deletes = multi
            && match (decode_record(b), c.after.as_ref().and_then(decode_record)) {
                (_, None) => {
                    used.any(&[Builtin::PEdge, Builtin::WPEdge, Builtin::PAttr])
                        || used.has(Builtin::Triple) && used.predicate(&c.key).is_some()
                }
                (Some((wb, ab)), Some((wa, aa))) => {
                    (wb != wa && used.has(Builtin::WPEdge))
                        || (used.has(Builtin::PAttr)
                            && ab.iter().any(|(k, v)| aa.get(k) != Some(v)))
                }
                (None, Some(_)) => true,
            };
        if multi_deletes || used.has(Builtin::EAttr) {
            return Some(format!(
                "attribute {:?} of edge ({}, {}) changed in version {version} (snapshot facts \
                 deleted)",
                &*c.key,
                quoted(names, c.u),
                quoted(names, c.v)
            ));
        }
    }
    None
}
