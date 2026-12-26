//! The mapping between RDF datasets and snapshots.
//!
//! A snapshot that holds RDF is a directed multigraph: every term that is a subject or an object
//! is a node (its node ID, see [`super::term`]), and every triple is one parallel edge from the
//! subject to the object whose key is the predicate IRI (default graph) or the predicate IRI, a
//! space and the graph name's node ID (named graphs), with weight 1. Literal-valued annotations
//! on a blank reifier become the parallel edge's attributes.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use super::ATTRIBUTE_NAMESPACE;
use super::dataset::{for_each_blank_in_id, labels_apart};
use super::iri;
use super::lex::Interner;
use super::term::{Iri, Literal, MAX_NESTING, Quad, RDF_REIFIES, Term, Triple};
use super::xsd;
use crate::attrs::{Attrs, Value};
use crate::diff::{Composed, compose_all};
use crate::error::{Error, Result};
use crate::graph::{Graph, GraphState, Snapshot};
use crate::multi::{decode_record, record};
use crate::sha256::{Sha256, hex};
use crate::symbols::{Handle, NamesView};
use crate::version::path_from_lca;

fn invalid(msg: String) -> Error {
    Error::InvalidArgument(msg)
}

/// The edge key of a triple: the predicate, and for a named graph a space and the graph's node
/// ID. Predicates are absolute IRIs, which contain no space, so the key splits unambiguously.
pub(crate) fn edge_key(predicate: &str, graph: Option<&str>) -> String {
    match graph {
        None => predicate.to_string(),
        Some(g) => format!("{predicate} {g}"),
    }
}

/// The predicate and the graph name's node ID of an edge key.
pub(crate) fn split_key(key: &str) -> (&str, Option<&str>) {
    match key.find(' ') {
        Some(i) => (&key[..i], Some(&key[i + 1..])),
        None => (key, None),
    }
}

/// The graph name a node ID denotes: `InvalidArgument` unless it is an IRI or a blank node, since
/// no other term names a graph.
pub(crate) fn graph_name(id: &str) -> Result<Term> {
    Term::from_node_id(id)
        .ok()
        .filter(Term::is_resource)
        .ok_or_else(|| {
            invalid(format!(
                "a graph name must be an IRI or a blank node, not {id:?}"
            ))
        })
}

/// The attribute key of an annotation property.
pub(crate) fn iri_to_key(property: &str) -> String {
    if let Some(rest) = property.strip_prefix(ATTRIBUTE_NAMESPACE)
        && let Some(k) = iri::decode_key(rest)
        && !iri::is_absolute(&k)
    {
        return k;
    }
    property.to_string()
}

/// The annotation property of an attribute key: the key itself if it is an absolute IRI,
/// otherwise the key percent-encoded in [`ATTRIBUTE_NAMESPACE`]. Keys that [`fold`] would not
/// read back are rejected.
fn key_to_iri(key: &str) -> std::result::Result<String, String> {
    if key == RDF_REIFIES {
        return Err(format!(
            "attribute key {key:?} is reserved: rdf:reifies links the reifier of an annotation to \
             its triple; add a reifier of your own with its triples instead of the attribute"
        ));
    }
    if iri::is_absolute(key) {
        let short = key
            .strip_prefix(ATTRIBUTE_NAMESPACE)
            .and_then(iri::decode_key);
        if let Some(k) = short
            && !iri::is_absolute(&k)
        {
            return Err(format!(
                "attribute key {key:?} is the annotation property of the key {k:?}; use {k:?}"
            ));
        }
        return Ok(key.to_string());
    }
    Ok(format!("{ATTRIBUTE_NAMESPACE}{}", iri::encode_key(key)))
}

fn value_object(entries: &[(&str, &str)]) -> Value {
    let mut map = Attrs::new();
    for (k, v) in entries {
        map.insert((*k).into(), Value::Str((*v).into()));
    }
    Value::Map(Arc::new(map))
}

/// The attribute value of a literal: `str`, `bool` (`true`/`false`), `int` (canonical 64-bit
/// `xsd:integer`) and `float` (canonical `xsd:double`) natively, every other literal as a value
/// object `{"@value": lexical, "@type": datatype}` or `{"@value", "@language"[, "@direction"]}`.
pub(crate) fn literal_to_value(l: &Literal) -> Value {
    let lex = l.lexical();
    if let Some(lang) = l.language() {
        return match l.direction() {
            Some(d) => value_object(&[
                ("@value", lex),
                ("@language", lang),
                ("@direction", d.as_str()),
            ]),
            None => value_object(&[("@value", lex), ("@language", lang)]),
        };
    }
    match l.datatype() {
        xsd::STRING => return Value::Str(lex.into()),
        xsd::BOOLEAN if lex == "true" || lex == "false" => return Value::Bool(lex == "true"),
        xsd::INTEGER => {
            if let Ok(i) = lex.parse::<i64>()
                && i.to_string() == lex
            {
                return Value::Int(i);
            }
        }
        xsd::DOUBLE => {
            if let Some(Ok(xsd::Value::Double(x))) = xsd::parse(lex, xsd::DOUBLE)
                && xsd::double_canonical(x) == lex
            {
                return Value::Float(x);
            }
        }
        _ => {}
    }
    value_object(&[("@value", lex), ("@type", l.datatype())])
}

fn str_of<'v>(map: &'v Attrs, key: &str) -> Option<&'v str> {
    match map.get(key) {
        Some(Value::Str(s)) => Some(s),
        _ => None,
    }
}

/// The literal of an attribute value, the inverse of [`literal_to_value`]; values that would
/// not read back as themselves are rejected.
fn value_to_literal(v: &Value) -> std::result::Result<Literal, String> {
    let lit = match v {
        Value::Str(s) => Literal::string(s),
        Value::Bool(b) => {
            Literal::unchecked(b.to_string().into(), Some(xsd::BOOLEAN.into()), None, None)
        }
        Value::Int(i) => {
            Literal::unchecked(i.to_string().into(), Some(xsd::INTEGER.into()), None, None)
        }
        Value::Float(x) => {
            if x.is_nan() && x.to_bits() != f64::NAN.to_bits() {
                return Err(
                    "a NaN with a payload has no xsd:double literal (xsd:double has one NaN)"
                        .into(),
                );
            }
            Literal::unchecked(
                xsd::double_canonical(*x).into(),
                Some(xsd::DOUBLE.into()),
                None,
                None,
            )
        }
        Value::Map(m) => {
            let lexical = str_of(m, "@value").ok_or(
                "only literal value objects {\"@value\": ..., \"@type\" or \"@language\": ...} map to literals",
            )?;
            let lit = if let Some(dt) = str_of(m, "@type") {
                Literal::typed(lexical, dt).map_err(|e| e.to_string())?
            } else if let Some(lang) = str_of(m, "@language") {
                match m.get("@direction") {
                    None => Literal::lang(lexical, lang),
                    Some(Value::Str(d)) => match super::term::BaseDirection::parse(d) {
                        Some(d) => Literal::dir_lang(lexical, lang, d),
                        None => {
                            return Err(format!(
                                "\"@direction\" must be \"ltr\" or \"rtl\", not {d:?}"
                            ));
                        }
                    },
                    Some(_) => return Err("\"@direction\" must be a string".into()),
                }
                .map_err(|e| e.to_string())?
            } else {
                return Err("a value object needs \"@type\" or \"@language\"".into());
            };
            if literal_to_value(&lit) != *v {
                return Err(format!(
                    "this value object is not in normal form; its literal {} is stored as {:?}",
                    Term::Literal(lit.clone()),
                    literal_to_value(&lit)
                ));
            }
            lit
        }
        Value::List(_) => return Err("lists have no literal form".into()),
        Value::Null => return Err("null has no literal form".into()),
    };
    Ok(lit)
}

/// The quads of a dataset with the annotations folded into attributes.
pub(crate) type Folded = Vec<(Quad, Option<Arc<Attrs>>)>;

/// Folds annotations into attributes. `quads` is sorted and without duplicates.
///
/// A blank node `r` is folded into the attributes of the triple `s p o` of graph `g` when: `r`
/// occurs only as a subject, in `g` only (never as an object, inside a triple term or as a graph
/// name); exactly one of its triples is `r rdf:reifies <<( s p o )>>`; `s p o` is asserted in
/// `g`; every other triple of `r` has a literal object and a predicate used once; there is at
/// least one such triple; and no other blank node satisfies all this for the same triple. The
/// attributes are the literal values (see [`literal_to_value`]) keyed by
/// [`iri_to_key`] of the predicates.
pub(crate) fn fold(quads: Vec<Quad>) -> Folded {
    fold_unless(quads, |_, _| false)
}

/// [`fold`], but the triples of a reifier stay triples if `keep(reifier, triple it annotates)`.
pub(crate) fn fold_unless(quads: Vec<Quad>, keep: impl Fn(&Term, &Quad) -> bool) -> Folded {
    let mut elsewhere: HashSet<Arc<str>> = HashSet::new();
    let mut as_subject: HashMap<Arc<str>, Vec<usize>> = HashMap::new();
    for (i, q) in quads.iter().enumerate() {
        if let Term::BlankNode(b) = &q.subject {
            as_subject.entry(b.label_arc().clone()).or_default().push(i);
        }
        mark_blanks(&q.object, &mut elsewhere);
        if let Some(g) = &q.graph {
            mark_blanks(g, &mut elsewhere);
        }
    }
    let reifies = |q: &Quad| q.predicate.as_str() == RDF_REIFIES;
    let mut candidates: HashMap<usize, Vec<(Vec<usize>, Attrs)>> = HashMap::new();
    for (label, rows) in &as_subject {
        if elsewhere.contains(label) {
            continue;
        }
        let graph = &quads[rows[0]].graph;
        if rows.iter().any(|&i| quads[i].graph != *graph) {
            continue;
        }
        let mut target: Option<&Triple> = None;
        let mut attrs = Attrs::new();
        let mut ok = true;
        for &i in rows {
            let q = &quads[i];
            match (&q.object, reifies(q)) {
                (Term::Triple(t), true) if target.is_none() => target = Some(t),
                (Term::Literal(l), false) => {
                    let key: Arc<str> = iri_to_key(q.predicate.as_str()).into();
                    if attrs.insert(key, literal_to_value(l)).is_some() {
                        ok = false;
                    }
                }
                _ => ok = false,
            }
            if !ok {
                break;
            }
        }
        let Some(t) = target else { continue };
        if !ok || attrs.is_empty() {
            continue;
        }
        let asserted = Quad {
            subject: t.subject().clone(),
            predicate: t.predicate().clone(),
            object: t.object().clone(),
            graph: graph.clone(),
        };
        if let Ok(at) = quads.binary_search(&asserted) {
            candidates
                .entry(at)
                .or_default()
                .push((rows.clone(), attrs));
        }
    }
    let mut removed = vec![false; quads.len()];
    let mut annotations: HashMap<usize, Arc<Attrs>> = HashMap::new();
    for (at, mut list) in candidates {
        if list.len() == 1 {
            let (rows, attrs) = list.pop().expect("one candidate");
            if keep(&quads[rows[0]].subject, &quads[at]) {
                continue;
            }
            for r in rows {
                removed[r] = true;
            }
            annotations.insert(at, Arc::new(attrs));
        }
    }
    quads
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !removed[*i])
        .map(|(i, q)| {
            let attrs = annotations.remove(&i);
            (q, attrs)
        })
        .collect()
}

/// Adds the labels of the blank nodes in `t`, also of those inside triple terms.
pub(crate) fn mark_blanks(t: &Term, out: &mut HashSet<Arc<str>>) {
    match t {
        Term::BlankNode(b) => {
            out.insert(b.label_arc().clone());
        }
        Term::Triple(tr) => {
            mark_blanks(tr.subject(), out);
            mark_blanks(tr.object(), out);
        }
        _ => {}
    }
}

/// The labels of the blank nodes of a snapshot that holds RDF: nodes, parts of triple terms and
/// graph names. Given the changes since an earlier version, those that the earlier version has
/// too come second, apart from the others.
fn blank_labels(
    snapshot: &Snapshot,
    since: Option<&Composed>,
) -> (BTreeSet<Arc<str>>, BTreeSet<Arc<str>>) {
    let names = snapshot.names();
    let state = snapshot.state();
    let (mut labels, mut older) = (BTreeSet::new(), BTreeSet::new());
    let mut add = |id: &str, old: &dyn Fn(&Composed) -> bool| {
        for_each_blank_in_id(id, &mut |label| {
            if since.is_some_and(old) {
                older.insert(label.clone());
            }
            labels.insert(label.clone());
        });
    };
    state.nodes.for_each(|h, _| {
        let h = h as Handle;
        add(names.get(h), &|c| c.nodes.get(&h).is_none_or(|(b, _)| *b));
        for a in state.out(h) {
            for key in state
                .edge_attr_map((h, a.node))
                .into_iter()
                .flat_map(|r| r.keys())
            {
                if let (_, Some(graph)) = split_key(key) {
                    let edge = ((h, a.node), key.clone());
                    add(graph, &|c| {
                        c.edge_attrs.get(&edge).is_none_or(|(b, _)| b.is_some())
                    });
                }
            }
        }
    });
    labels.retain(|l| !older.contains(l));
    (labels, older)
}

/// New labels for the blank nodes of `b` that must not become blank nodes of `a` when the
/// quads of `b` are added to `a` (the RDF merge): those that have the label of one of `a`, unless
/// both snapshots have it from their last common version.
pub(crate) fn standardize_apart(a: &Snapshot, b: &Snapshot) -> HashMap<Arc<str>, Arc<str>> {
    let since = if a.same_lineage(b) {
        let path = path_from_lca(a.meta(), b.meta());
        path.ok().map(|path| compose_all(&path))
    } else {
        None
    };
    let (labels, shared) = blank_labels(b, since.as_ref());
    if labels.is_empty() {
        return HashMap::new();
    }
    let mut taken = blank_labels(a, None).0;
    taken.extend(shared);
    labels_apart(&labels, &taken)
}

/// The parallel edges from one subject to one object: `(subject, object, [(key, record)])`.
pub(crate) type EdgeRecords = (Arc<str>, Arc<str>, Vec<(Arc<str>, Value)>);

/// What a snapshot holding RDF contains: its nodes and, per `(subject, object)` pair, the
/// parallel-edge records keyed by edge key.
pub(crate) struct Content {
    pub(crate) nodes: Vec<Arc<str>>,
    pub(crate) edges: Vec<EdgeRecords>,
}

/// The record of a parallel edge of weight 1 without attributes, shared by all of them.
pub(crate) fn plain_record() -> Value {
    static PLAIN: OnceLock<Value> = OnceLock::new();
    PLAIN
        .get_or_init(|| record(1, Arc::new(Attrs::new())))
        .clone()
}

pub(crate) fn content(folded: Folded) -> Content {
    let mut ids = Interner::default();
    let node_id = |t: &Term, ids: &mut Interner| -> Arc<str> {
        match t {
            Term::Iri(i) => i.as_arc().clone(),
            _ => ids.intern(&t.to_node_id()),
        }
    };
    // Nodes get dense numbers first; edges are then sorted by number pairs, not by strings.
    let mut number: HashMap<Arc<str>, u32> = HashMap::new();
    let mut nodes: Vec<Arc<str>> = Vec::new();
    let mut numbered = |id: Arc<str>| -> u32 {
        *number.entry(id).or_insert_with_key(|id| {
            nodes.push(id.clone());
            (nodes.len() - 1) as u32
        })
    };
    let mut rows: Vec<(u32, u32, Arc<str>, Value)> = Vec::with_capacity(folded.len());
    for (q, attrs) in folded {
        let s = numbered(node_id(&q.subject, &mut ids));
        let o = numbered(node_id(&q.object, &mut ids));
        let key: Arc<str> = match &q.graph {
            None => q.predicate.as_arc().clone(),
            Some(g) => {
                let g = node_id(g, &mut ids);
                ids.intern(&edge_key(q.predicate.as_str(), Some(&g)))
            }
        };
        let rec = match attrs {
            Some(a) if !a.is_empty() => record(1, a),
            _ => plain_record(),
        };
        rows.push((s, o, key, rec));
    }
    drop(number);
    // Renumber in node ID order, so that the edge order is the order of the IDs.
    let mut order: Vec<u32> = (0..nodes.len() as u32).collect();
    order.sort_unstable_by(|&a, &b| nodes[a as usize].cmp(&nodes[b as usize]));
    let mut rank = vec![0u32; nodes.len()];
    for (r, &i) in order.iter().enumerate() {
        rank[i as usize] = r as u32;
    }
    let sorted_nodes: Vec<Arc<str>> = order.iter().map(|&i| nodes[i as usize].clone()).collect();
    for row in &mut rows {
        row.0 = rank[row.0 as usize];
        row.1 = rank[row.1 as usize];
    }
    rows.sort_unstable_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    let mut edges: Vec<EdgeRecords> = Vec::new();
    let mut last = None;
    for (s, o, key, rec) in rows {
        if last == Some((s, o)) {
            edges.last_mut().expect("an edge").2.push((key, rec));
        } else {
            let (u, v) = (
                sorted_nodes[s as usize].clone(),
                sorted_nodes[o as usize].clone(),
            );
            edges.push((u, v, vec![(key, rec)]));
            last = Some((s, o));
        }
    }
    Content {
        nodes: sorted_nodes,
        edges,
    }
}

pub(crate) fn require_rdf_graph(directed: bool, multi: bool) -> Result<()> {
    if !directed {
        return Err(Error::RequiresDirected);
    }
    if !multi {
        return Err(Error::RequiresMultigraph);
    }
    Ok(())
}

/// Replaces the working state of `g` (a directed multigraph) with `target`, applying only the
/// differences: nodes, parallel edges and attributes that stay the same are not touched, so the
/// next commit's change set is exactly the triple-level change. All or nothing.
pub(crate) fn replace_content(g: &mut Graph, target: &Content) -> Result<()> {
    require_rdf_graph(g.is_directed(), g.is_multigraph())?;
    let names = g.names_view();
    let state = g.state.clone();
    // Current nodes, sorted by ID.
    let mut current: Vec<(&str, Handle)> = Vec::with_capacity(state.node_count());
    state
        .nodes
        .for_each(|h, _| current.push((names.get(h as Handle), h as Handle)));
    current.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let target_nodes: HashSet<&str> = target.nodes.iter().map(|n| &**n).collect();
    let current_nodes: HashSet<&str> = current.iter().map(|c| c.0).collect();
    let removed_nodes: Vec<&str> = current
        .iter()
        .map(|c| c.0)
        .filter(|n| !target_nodes.contains(n))
        .collect();
    let added_nodes: Vec<&str> = target
        .nodes
        .iter()
        .map(|n| &**n)
        .filter(|n| !current_nodes.contains(n))
        .collect();
    let mut node_attrs: Vec<(&str, Arc<str>)> = Vec::new();
    // Current edges between kept nodes: (u, v) → records.
    let mut current_edges: HashMap<(&str, &str), (u64, Arc<Attrs>)> = HashMap::new();
    for &(id, h) in &current {
        if !target_nodes.contains(id) {
            continue;
        }
        if let Some(attrs) = state.node_attr_map(h) {
            node_attrs.extend(attrs.keys().map(|k| (id, k.clone())));
        }
        for a in state.out(h) {
            let v = names.get(a.node);
            if target_nodes.contains(v) {
                let records = state
                    .edge_attr_map((h, a.node))
                    .cloned()
                    .unwrap_or_default();
                current_edges.insert((id, v), (a.weight(), records));
            }
        }
    }
    let mut removed_pairs: Vec<(&str, &str)> = Vec::new();
    let mut removed_records: Vec<(&str, &str, Arc<str>)> = Vec::new();
    let mut added_pairs: Vec<(&str, &str, u64)> = Vec::new();
    let mut reweighed: Vec<(&str, &str, u64)> = Vec::new();
    let mut set_records: Vec<(&str, &str, Arc<str>, Value)> = Vec::new();
    let mut kept_pairs: HashSet<(&str, &str)> = HashSet::with_capacity(target.edges.len());
    for (u, v, records) in &target.edges {
        let pair = (&**u, &**v);
        kept_pairs.insert(pair);
        match current_edges.get(&pair) {
            None => {
                added_pairs.push((u, v, 1));
                set_records.extend(
                    records
                        .iter()
                        .map(|(k, r)| (&**u, &**v, k.clone(), r.clone())),
                );
            }
            Some((weight, have)) => {
                let want: HashMap<&str, &Value> = records.iter().map(|(k, r)| (&**k, r)).collect();
                for k in have.keys() {
                    if !want.contains_key(&**k) {
                        removed_records.push((u, v, k.clone()));
                    }
                }
                for (k, r) in records {
                    if have.get(&**k) != Some(r) {
                        set_records.push((u, v, k.clone(), r.clone()));
                    }
                }
                if *weight != 1 {
                    reweighed.push((u, v, 1));
                }
            }
        }
    }
    for pair in current_edges.keys() {
        if !kept_pairs.contains(pair) {
            removed_pairs.push(*pair);
        }
    }
    removed_pairs.sort_unstable();
    removed_records.sort_unstable();
    g.unlocked(|g| {
        g.remove_nodes(removed_nodes.iter().copied())?;
        g.remove_node_attrs(node_attrs.iter().map(|(n, k)| (*n, k.clone())))?;
        g.remove_edges(removed_pairs.iter().copied())?;
        g.remove_edge_attrs(removed_records.iter().map(|(u, v, k)| (*u, *v, k.clone())))?;
        g.add_nodes(added_nodes.iter().copied())?;
        g.add_edges(added_pairs.iter().copied())?;
        g.set_weights(reweighed.iter().copied())?;
        g.set_edge_attrs(set_records)
    })
}

/// The quads of the dataset a snapshot holds (see [`unfold_quads`]).
pub(crate) fn snapshot_quads(snapshot: &Snapshot) -> Result<Vec<Quad>> {
    require_rdf_graph(snapshot.is_directed(), snapshot.is_multigraph())?;
    unfold_quads(snapshot.state(), &snapshot.names())
}

/// The quads of the dataset the working state of a workspace holds (see [`unfold_quads`]).
pub(crate) fn workspace_quads(g: &Graph) -> Result<Vec<Quad>> {
    require_rdf_graph(g.is_directed(), g.is_multigraph())?;
    unfold_quads(&g.state, &g.names_view())
}

/// The quads of the dataset a directed multigraph holds, in no particular order (without
/// duplicates): the inverse of parsing, with annotations unfolded into blank reifiers.
fn unfold_quads(state: &GraphState, names: &NamesView) -> Result<Vec<Quad>> {
    let mut terms: HashMap<Handle, Term> = HashMap::with_capacity(state.node_count());
    let mut handles: Vec<Handle> = Vec::with_capacity(state.node_count());
    state.nodes.for_each(|h, _| handles.push(h as Handle));
    handles.sort_unstable_by(|&a, &b| names.get(a).cmp(names.get(b)));
    let mut labels: HashSet<Arc<str>> = HashSet::new();
    for &h in &handles {
        let id = names.get(h);
        let term = Term::from_node_id(id).map_err(|e| {
            invalid(format!(
                "node {id:?} is not an RDF term, so this graph cannot be written as RDF: {e}"
            ))
        })?;
        if state.node_attr_map(h).is_some() {
            return Err(invalid(format!(
                "node {id:?} has attributes; RDF has no place for node attributes (store them as \
                 triples instead)"
            )));
        }
        if state.out(h).is_empty() && state.inc(h).is_empty() {
            return Err(invalid(format!(
                "node {id:?} has no triples; an RDF graph cannot hold an isolated node"
            )));
        }
        if !state.out(h).is_empty() && !term.is_resource() {
            return Err(invalid(format!(
                "node {id:?} has outgoing edges, but only IRIs and blank nodes can be subjects"
            )));
        }
        mark_blanks(&term, &mut labels);
        terms.insert(h, term);
    }
    let mut quads: Vec<Quad> = Vec::with_capacity(state.edge_count);
    let mut annotated: Vec<(Quad, Arc<Attrs>)> = Vec::new();
    let mut graphs: HashMap<String, Term> = HashMap::new();
    for &h in &handles {
        for a in state.out(h) {
            let (u, v) = (names.get(h), names.get(a.node));
            let records = state
                .edge_attr_map((h, a.node))
                .cloned()
                .unwrap_or_default();
            for (key, rec) in records.iter() {
                let Some((weight, attrs)) = decode_record(rec) else {
                    return Err(invalid(format!(
                        "edge ({u:?}, {v:?}) has an invalid record {key:?}"
                    )));
                };
                if weight != 1 {
                    return Err(invalid(format!(
                        "parallel edge ({u:?}, {v:?}, {key:?}) has weight {weight}; RDF triples \
                         are edges of weight 1"
                    )));
                }
                let (predicate, graph) = split_key(key);
                if !iri::is_absolute(predicate) {
                    return Err(invalid(format!(
                        "parallel edge ({u:?}, {v:?}) has key {key:?}, which is not a predicate \
                         IRI (optionally followed by a space and a graph name)"
                    )));
                }
                let graph = match graph {
                    None => None,
                    Some(g) => Some(match graphs.get(g) {
                        Some(t) => t.clone(),
                        None => {
                            let t = graph_name(g).map_err(|_| {
                                invalid(format!(
                                    "parallel edge ({u:?}, {v:?}) has key {key:?}, whose graph \
                                     name {g:?} is not an IRI or a blank node"
                                ))
                            })?;
                            mark_blanks(&t, &mut labels);
                            graphs.insert(g.to_string(), t.clone());
                            t
                        }
                    }),
                };
                let quad = Quad {
                    subject: terms[&h].clone(),
                    predicate: Iri::unchecked(predicate.into()),
                    object: terms[&a.node].clone(),
                    graph,
                };
                if !attrs.is_empty() {
                    annotated.push((quad.clone(), attrs));
                }
                quads.push(quad);
            }
        }
    }
    for (quad, attrs) in annotated {
        let (label, triples) =
            reifier(&quad, &attrs, |label| labels.contains(label)).map_err(invalid)?;
        let subject = Term::blank_unchecked(label.clone());
        quads.extend(triples.into_iter().map(|(predicate, object)| Quad {
            subject: subject.clone(),
            predicate,
            object,
            graph: quad.graph.clone(),
        }));
        labels.insert(label);
    }
    Ok(quads)
}

/// The label of a reifier, and the predicates and objects of its triples, `rdf:reifies` first.
pub(crate) type Reifier = (Arc<str>, Vec<(Iri, Term)>);

/// The blank node that the attributes of a triple's edge stand for. Its label is `r` and 32
/// hexadecimal digits of the SHA-256 of the triple's N-Quads line, with `x` and a number if
/// `taken` holds for it, which must know every blank node of the data.
pub(crate) fn reifier(
    quad: &Quad,
    attrs: &Attrs,
    taken: impl Fn(&str) -> bool,
) -> std::result::Result<Reifier, String> {
    static REIFIES: OnceLock<Arc<str>> = OnceLock::new();
    let line = quad.to_nquads();
    let shown = line.trim_end();
    if quad.object.nesting() >= MAX_NESTING {
        return Err(format!(
            "a triple whose object nests {MAX_NESTING} levels deep cannot have an annotation, \
             because the triple term of its reifier would be deeper: {shown}"
        ));
    }
    let mut h = Sha256::new();
    h.update(line.as_bytes());
    let base = format!("r{}", &hex(&h.finish())[..32]);
    let mut label = base.clone();
    let mut n = 0;
    while taken(&label) {
        n += 1;
        label = format!("{base}x{n}");
    }
    let mut triples: Vec<(Iri, Term)> = Vec::with_capacity(attrs.len() + 1);
    triples.push((
        Iri::unchecked(REIFIES.get_or_init(|| RDF_REIFIES.into()).clone()),
        Term::from(Triple::unchecked(
            quad.subject.clone(),
            quad.predicate.clone(),
            quad.object.clone(),
        )),
    ));
    for (key, value) in attrs.iter() {
        let property = key_to_iri(key).map_err(|why| format!("parallel edge {shown}: {why}"))?;
        let literal = value_to_literal(value).map_err(|why| {
            format!(
                "attribute {key:?} = {value:?} of {shown} cannot be written as an RDF annotation: \
                 {why}"
            )
        })?;
        triples.push((Iri::unchecked(property.into()), Term::Literal(literal)));
    }
    Ok((label.into(), triples))
}
