//! The mapping between RDF datasets and snapshots.
//!
//! A snapshot that holds RDF is a directed multigraph: every term that is a subject or an object
//! is a node (its node ID, see [`super::term`]), and every triple is one parallel edge from the
//! subject to the object whose key is the predicate IRI (default graph) or the predicate IRI, a
//! space and the graph name's node ID (named graphs), with weight 1. Literal-valued annotations
//! on a blank reifier become the parallel edge's attributes.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use super::ATTRIBUTE_NAMESPACE;
use super::dataset::{Labelled, for_each_blank_in_id, labels_apart};
use super::iri;
use super::term::{Iri, Literal, MAX_NESTING, Quad, RDF_REIFIES, Term, Triple, write_node_id};
use super::xsd;
use crate::algorithms::frozen::{HandleIndex, NONE};
use crate::attrs::{Attrs, Value};
use crate::bulk::{Content, Edge, text_order};
use crate::cancel;
use crate::diff::{Composed, compose_all};
use crate::error::{Error, Result};
use crate::graph::{Graph, GraphState, Snapshot};
use crate::multi::{decode_record, record};
use crate::sha256::{Sha256, hex};
use crate::symbols::{Handle, Name, NamesView};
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

/// The annotations of a dataset that become attributes. Positions are those of
/// [`Labelled::position`].
#[derive(Default)]
struct Folds {
    /// The quads that the attributes stand for, in order.
    removed: Vec<usize>,
    /// The quads with attributes, in order.
    annotated: Vec<(usize, Arc<Attrs>)>,
}

/// Folds annotations into attributes, except for those with `keep(reifier, triple it annotates)`,
/// whose triples stay triples.
///
/// A blank node `r` is folded into the attributes of the triple `s p o` of graph `g` when: `r`
/// occurs only as a subject, in `g` only (never as an object, inside a triple term or as a graph
/// name); exactly one of its triples is `r rdf:reifies <<( s p o )>>`; `s p o` is asserted in
/// `g`; every other triple of `r` has a literal object and a predicate used once; there is at
/// least one such triple; and no other blank node satisfies all this for the same triple. The
/// attributes are the literal values (see [`literal_to_value`]) keyed by
/// [`iri_to_key`] of the predicates.
fn fold(quads: &Labelled<'_>, keep: impl Fn(&Term, &Quad) -> bool) -> Folds {
    let mut elsewhere: HashSet<Arc<str>> = HashSet::new();
    for q in &quads.blank {
        cancel::poll();
        mark_blanks(&q.object, &mut elsewhere);
        if let Some(g) = &q.graph {
            mark_blanks(g, &mut elsewhere);
        }
    }
    // The quads of a subject follow each other.
    let mut candidates: HashMap<usize, Vec<(Range<usize>, Attrs, bool)>> = HashMap::new();
    let mut next = quads.ground.len();
    for rows in quads.blank.chunk_by(|a, b| a.subject == b.subject) {
        cancel::poll_by(1 + rows.len());
        let at = next..next + rows.len();
        next = at.end;
        if let Term::BlankNode(b) = &rows[0].subject
            && !elsewhere.contains(b.label_arc())
            && let Some((asserted, attrs)) = annotation(rows)
            && let Some(annotated) = quads.position(&asserted)
        {
            let kept = keep(&rows[0].subject, &asserted);
            candidates
                .entry(annotated)
                .or_default()
                .push((at, attrs, kept));
        }
    }
    let mut folds = Folds::default();
    for (annotated, mut list) in candidates {
        if list.len() == 1
            && let Some((rows, attrs, false)) = list.pop()
        {
            folds.removed.extend(rows);
            folds.annotated.push((annotated, Arc::new(attrs)));
        }
    }
    folds.removed.sort_unstable();
    folds.annotated.sort_unstable_by_key(|a| a.0);
    folds
}

/// The triple that `rows`, all the quads of one subject, annotate with attributes and nothing else.
fn annotation(rows: &[Quad]) -> Option<(Quad, Attrs)> {
    let graph = &rows[0].graph;
    let mut target: Option<&Triple> = None;
    let mut attrs = Attrs::new();
    for q in rows {
        if q.graph != *graph {
            return None;
        }
        match (&q.object, q.predicate.as_str() == RDF_REIFIES) {
            (Term::Triple(t), true) if target.is_none() => target = Some(t),
            (Term::Literal(l), false) => {
                let key: Arc<str> = iri_to_key(q.predicate.as_str()).into();
                if attrs.insert(key, literal_to_value(l)).is_some() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    let t = target.filter(|_| !attrs.is_empty())?;
    let asserted = Quad {
        subject: t.subject().clone(),
        predicate: t.predicate().clone(),
        object: t.object().clone(),
        graph: graph.clone(),
    };
    Some((asserted, attrs))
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
        cancel::poll();
        add(names.get(h), &|c| c.nodes.get(&h).is_none_or(|(b, _)| *b));
        for a in state.out(h) {
            cancel::poll();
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

/// The record of a parallel edge of weight 1 without attributes, shared by all of them.
pub(crate) fn plain_record() -> Value {
    static PLAIN: OnceLock<Value> = OnceLock::new();
    PLAIN
        .get_or_init(|| record(1, Arc::new(Attrs::new())))
        .clone()
}

/// Numbers for strings, in the order in which they come first.
#[derive(Default)]
struct Numbers {
    of: HashMap<Arc<str>, u32>,
    names: Vec<Arc<str>>,
    /// Numbers by the address of the text, for strings that outlive the numbering. The parsers
    /// make one string of all mentions of an IRI, which then need not be hashed again and again.
    at: HashMap<usize, u32, BuildHasherDefault<AddressHasher>>,
}

/// Spreads addresses, which are no secret and nothing an input can choose.
#[derive(Default)]
struct AddressHasher(u64);

impl Hasher for AddressHasher {
    fn write(&mut self, _: &[u8]) {
        unreachable!("only addresses are hashed")
    }

    fn write_usize(&mut self, address: usize) {
        self.0 = (address as u64 >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }

    fn finish(&self) -> u64 {
        self.0 ^ self.0 >> 32
    }
}

impl Numbers {
    fn number(&mut self, name: &impl Name) -> u32 {
        if let Some(&n) = self.of.get(name.as_ref()) {
            return n;
        }
        let n = self.names.len() as u32;
        self.names.push(name.share());
        self.of.insert(self.names[n as usize].clone(), n);
        n
    }

    /// The number of a string that is not dropped before the numbering ends.
    fn number_shared(&mut self, name: &Arc<str>) -> u32 {
        let address = Arc::as_ptr(name).cast::<u8>() as usize;
        if let Some(&n) = self.at.get(&address) {
            return n;
        }
        let n = self.number(name);
        self.at.insert(address, n);
        n
    }
}

/// What a snapshot of `quads` holds: a node for every subject and object, and an edge for every pair
/// of them with a triple, whose attributes are the parallel-edge records by edge key.
pub(crate) fn content(quads: &Labelled<'_>) -> Content {
    content_unless(quads, |_, _| false)
}

/// [`content`], but the triples of a reifier stay triples if `keep(reifier, triple it annotates)`.
pub(crate) fn content_unless(quads: &Labelled<'_>, keep: impl Fn(&Term, &Quad) -> bool) -> Content {
    let folds = fold(quads, keep);
    let mut removed = folds.removed.into_iter().peekable();
    let mut annotated = folds.annotated.into_iter().peekable();
    // The records of parallel edges with attributes, after the plain one.
    let mut records = vec![plain_record()];
    let (mut ids, mut keys) = (Numbers::default(), Numbers::default());
    // Mostly at least two triples per node: then the table need not grow and hash everything again.
    ids.of.reserve(quads.ground.len() / 2);
    let mut text = String::new();
    let mut node = |t: &Term, text: &mut String| match t {
        Term::Iri(i) => ids.number_shared(i.as_arc()),
        _ => {
            text.clear();
            write_node_id(text, t);
            ids.number(&text.as_str())
        }
    };
    // Subject, object, key and record, all by number: sorting them takes no strings.
    let mut rows: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(quads.ground.len());
    let mut subject: Option<(&Term, u32)> = None;
    for (i, q) in quads.iter().enumerate() {
        cancel::poll();
        if removed.next_if_eq(&i).is_some() {
            continue;
        }
        let s = match subject {
            Some((term, s)) if *term == q.subject => s,
            _ => node(&q.subject, &mut text),
        };
        subject = Some((&q.subject, s));
        let o = node(&q.object, &mut text);
        let key = match &q.graph {
            None => keys.number_shared(q.predicate.as_arc()),
            Some(g) => {
                text.clear();
                text.push_str(q.predicate.as_str());
                text.push(' ');
                write_node_id(&mut text, g);
                keys.number(&text.as_str())
            }
        };
        let mut r = 0;
        if let Some((_, attrs)) = annotated.next_if(|a| a.0 == i) {
            r = records.len() as u32;
            records.push(record(1, attrs));
        }
        rows.push((s, o, key, r));
    }
    // Number the nodes again in the order of their IDs.
    let Numbers { mut of, names, .. } = ids;
    let order = text_order(&names);
    let mut place = vec![0u32; names.len()];
    for (i, &n) in order.iter().enumerate() {
        place[n as usize] = i as u32;
    }
    for row in &mut rows {
        (row.0, row.1) = (place[row.0 as usize], place[row.1 as usize]);
    }
    for n in of.values_mut() {
        *n = place[*n as usize];
    }
    cancel::sort(&mut rows);
    // Most pairs have one triple without annotation. Those with the same key share one map.
    let mut plain: Vec<Option<Arc<Attrs>>> = vec![None; keys.names.len()];
    let entry = |row: &(u32, u32, u32, u32)| {
        let (key, record) = (&keys.names[row.2 as usize], &records[row.3 as usize]);
        (key.clone(), record.clone())
    };
    let edges = rows.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)).map(|pair| {
        cancel::poll_by(pair.len());
        let attrs = match pair {
            [row] if row.3 == 0 => plain[row.2 as usize]
                .get_or_insert_with(|| Arc::new(Attrs::from([entry(row)])))
                .clone(),
            _ => Arc::new(pair.iter().map(entry).collect()),
        };
        Edge {
            u: pair[0].0,
            v: pair[0].1,
            weight: 1,
            attrs: Some(attrs),
        }
    });
    Content {
        edges: edges.collect(),
        nodes: order.iter().map(|&n| names[n as usize].clone()).collect(),
        node_attrs: Vec::new(),
        positions: Some(of),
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
///
/// Nodes, the neighbors of a node and the records of an edge are in the order of their IDs and keys
/// on both sides, so walking along both finds the differences.
pub(crate) fn replace_content(g: &mut Graph, target: &Content) -> Result<()> {
    require_rdf_graph(g.is_directed(), g.is_multigraph())?;
    let names = g.names_view();
    let state = g.state.clone();
    let mut current: Vec<Handle> = state.nodes.iter().map(|(h, _)| h as Handle).collect();
    match state.ranks(&g.lineage.symbols, true) {
        Some(ranks) => cancel::sort_by(&mut current, |&a, &b| {
            ranks[a as usize].cmp(&ranks[b as usize])
        }),
        None => cancel::sort_by(&mut current, |&a, &b| names.get(a).cmp(names.get(b))),
    }
    // The position in the target of every current node.
    let mut place = vec![NONE; current.len()];
    let mut handles = vec![Handle::MAX; target.nodes.len()];
    let mut removed_nodes: Vec<&str> = Vec::new();
    let mut added_nodes: Vec<u32> = Vec::new();
    let mut rest = (0..).zip(&target.nodes).peekable();
    for (place, &h) in place.iter_mut().zip(&current) {
        cancel::poll();
        let id = names.get(h);
        while let Some((i, _)) = rest.next_if(|n| **n.1 < *id) {
            added_nodes.push(i);
        }
        match rest.next_if(|n| **n.1 == *id) {
            Some((i, _)) => (*place, handles[i as usize]) = (i, h),
            None => removed_nodes.push(id),
        }
    }
    added_nodes.extend(rest.map(|n| n.0));

    let index = HandleIndex::new(&current, state.edge_count, state.bound);
    let mut node_attrs: Vec<(&str, Arc<str>)> = Vec::new();
    let mut removed_pairs: Vec<(&str, &str)> = Vec::new();
    let mut removed_records: Vec<(&str, &str, Arc<str>)> = Vec::new();
    let mut reweighed: Vec<(&str, &str, u64)> = Vec::new();
    let mut set_records: Vec<(&str, &str, Arc<str>, Value)> = Vec::new();
    let mut added_edges: Vec<&Edge> = Vec::new();
    let mut rest = target.edges.iter().peekable();
    for (&u, &h) in place.iter().zip(&current) {
        // The edges of a removed node go with it.
        if u == NONE {
            continue;
        }
        cancel::poll();
        let id = names.get(h);
        if let Some(attrs) = state.node_attr_map(h) {
            node_attrs.extend(attrs.keys().map(|k| (id, k.clone())));
        }
        for a in state.out(h) {
            cancel::poll();
            let v = place[index.get(a.node) as usize];
            if v == NONE {
                continue;
            }
            while let Some(e) = rest.next_if(|e| (e.u, e.v) < (u, v)) {
                added_edges.push(e);
            }
            let kept = rest.next_if(|e| (e.u, e.v) == (u, v));
            let (u, v) = (id, names.get(a.node));
            let Some(e) = kept else {
                removed_pairs.push((u, v));
                continue;
            };
            if a.weight() != 1 {
                reweighed.push((u, v, 1));
            }
            let records = e.attrs.as_ref().expect("every edge has records");
            let have = state
                .edge_attr_map((h, a.node))
                .expect("every edge has records");
            if Arc::ptr_eq(have, records) {
                continue;
            }
            for k in have.keys() {
                if !records.contains_key(k) {
                    removed_records.push((u, v, k.clone()));
                }
            }
            for (k, r) in records.iter() {
                if have.get(k) != Some(r) {
                    set_records.push((u, v, k.clone(), r.clone()));
                }
            }
        }
    }
    added_edges.extend(rest);
    g.unlocked(|g| {
        g.remove_nodes(removed_nodes.iter().copied())?;
        g.remove_node_attrs(node_attrs)?;
        g.remove_edges(removed_pairs)?;
        g.remove_edge_attrs(removed_records)?;
        let ids: Vec<&str> = added_nodes
            .iter()
            .map(|&i| &*target.nodes[i as usize])
            .collect();
        g.add_nodes(&ids)?;
        for (&i, h) in added_nodes.iter().zip(g.lineage.symbols.lookup_many(&ids)) {
            handles[i as usize] = h.expect("just added");
        }
        g.add_pairs(added_edges.iter().map(|e| {
            let records = e.attrs.clone().expect("every edge has records");
            let ends = (handles[e.u as usize], handles[e.v as usize]);
            (ends, e.weight, records)
        }));
        g.set_weights(reweighed)?;
        g.set_edge_attrs(set_records)
    })
}

/// The quads of the dataset a snapshot holds (see [`unfold_quads`]).
pub(crate) fn snapshot_quads(snapshot: &Snapshot) -> Result<Vec<Quad>> {
    require_rdf_graph(snapshot.is_directed(), snapshot.is_multigraph())?;
    unfold_quads(snapshot.state(), &snapshot.names())
}

/// The quads of the dataset a directed multigraph holds, in no particular order (without
/// duplicates): the inverse of parsing, with annotations unfolded into blank reifiers.
fn unfold_quads(state: &GraphState, names: &NamesView) -> Result<Vec<Quad>> {
    let mut terms: HashMap<Handle, Term> = HashMap::with_capacity(state.node_count());
    let mut handles: Vec<Handle> = Vec::with_capacity(state.node_count());
    state.nodes.for_each(|h, _| handles.push(h as Handle));
    cancel::sort_by(&mut handles, |&a, &b| names.get(a).cmp(names.get(b)));
    let mut labels: HashSet<Arc<str>> = HashSet::new();
    for &h in &handles {
        cancel::poll_by(4);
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
                cancel::poll_by(4);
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
        cancel::poll_by(16);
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

/// The predicates and objects of the triples that attributes would be if they were an annotation.
/// `None` stands for a value that no literal can be.
pub(crate) fn attribute_triples(attrs: &Attrs) -> impl Iterator<Item = (String, Option<Term>)> {
    attrs.iter().map(|(key, value)| {
        let predicate = key_to_iri(key).unwrap_or_else(|_| key.to_string());
        (predicate, value_to_literal(value).ok().map(Term::Literal))
    })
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
