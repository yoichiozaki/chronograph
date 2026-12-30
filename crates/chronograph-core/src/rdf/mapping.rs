//! The mapping between RDF datasets and snapshots.
//!
//! A snapshot that holds RDF is a directed multigraph: every term that is a subject or an object
//! is a node (its node ID, see [`super::term`]), and every triple is one parallel edge from the
//! subject to the object whose key is the predicate IRI (default graph) or the predicate IRI, a
//! space and the graph name's node ID (named graphs), with weight 1. Literal-valued annotations
//! on a blank reifier become the parallel edge's attributes.

use std::collections::{BTreeMap, HashMap, HashSet, btree_map};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::{Bound, Range};
use std::sync::{Arc, OnceLock};

use super::check::Kind;
use super::dataset::Labelled;
use super::iri;
use super::term::{Iri, Literal, MAX_NESTING, Quad, RDF_REIFIES, Term, Triple, write_node_id};
use super::xsd;
use super::{ATTRIBUTE_NAMESPACE, GraphSelection};
use crate::algorithms::frozen::{HandleIndex, NONE};
use crate::attrs::{Attrs, Value};
use crate::bulk::{Content, Edge, text_order};
use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::{Graph, GraphState, Snapshot};
use crate::multi::{decode_record, record};
use crate::sha256::{Sha256, hex};
use crate::symbols::{Handle, Name, NamesView};
use crate::version::descendant_path;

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

/// The key of the edges that can be triples with this predicate in this graph (`None`: the default graph).
/// `None` if there is no such key: a predicate is an IRI, and a graph name an IRI or a blank node.
///
/// Whoever looks for edges by a predicate or a graph that comes from elsewhere asks here, because the text
/// of any other term can be the key of an edge that is no triple.
pub(crate) fn key_of(predicate: &str, graph: Option<&str>) -> Option<String> {
    let is_key = iri::is_absolute(predicate) && graph.is_none_or(is_graph_name);
    is_key.then(|| edge_key(predicate, graph))
}

/// Whether a graph can have the name with this node ID.
pub(crate) fn is_graph_name(id: &str) -> bool {
    Kind::of(id) == Kind::Resource
}

/// The predicate and the graph name's node ID of an edge key.
pub(crate) fn split_key(key: &str) -> (&str, Option<&str>) {
    match key.find(' ') {
        Some(i) => (&key[..i], Some(&key[i + 1..])),
        None => (key, None),
    }
}

/// The parallel edges between two nodes whose keys have the predicate `p`. A key is its predicate, alone
/// or with a space and a graph, so they stand together. (Keys that go on with a control character stand
/// there as well.)
pub(crate) fn with_predicate<'r, V>(
    records: &'r BTreeMap<Arc<str>, V>,
    p: &str,
) -> btree_map::Range<'r, Arc<str>, V> {
    let after = format!("{p}!");
    records.range::<str, _>((Bound::Included(p), Bound::Excluded(&*after)))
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
pub(crate) fn annotation(rows: &[Quad]) -> Option<(Quad, Attrs)> {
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
    t.for_each_blank(&mut |label| {
        out.insert(label.clone());
    });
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
pub(crate) fn snapshot_quads(snapshot: &Snapshot, selection: GraphSelection) -> Result<Vec<Quad>> {
    require_rdf_graph(snapshot.is_directed(), snapshot.is_multigraph())?;
    unfold_quads(snapshot.state(), &snapshot.names(), selection)
}

/// The error of [`snapshot_quads`] for the whole dataset, if there is one, without making the quads.
/// If `since` is an earlier version that holds RDF, this looks at what has changed since then.
pub(crate) fn check_snapshot(snapshot: &Snapshot, since: Option<&Snapshot>) -> Result<()> {
    require_rdf_graph(snapshot.is_directed(), snapshot.is_multigraph())?;
    let (state, names) = (snapshot.state(), &snapshot.names());
    let path = since.and_then(|s| descendant_path(s.meta(), snapshot.meta()));
    let mut nodes: Vec<Handle> = Vec::new();
    let mut edges: Vec<(Handle, Handle, Arc<str>)> = Vec::new();
    if let Some(path) = &path {
        for delta in path.iter().map(|meta| &meta.delta) {
            cancel::poll();
            nodes.extend(delta.nodes.iter().map(|c| c.node));
            nodes.extend(delta.node_attrs().iter().map(|c| c.node));
            // A node can lose its last triple, or become a subject.
            nodes.extend(delta.edges.iter().flat_map(|c| [c.u, c.v]));
            for c in delta.edge_attrs() {
                cancel::poll_by(4);
                nodes.extend([c.u, c.v]);
                edges.push((c.u, c.v, c.key.clone()));
            }
        }
        nodes.sort_unstable();
        nodes.dedup();
        nodes.retain(|&h| state.contains(h));
        edges.retain(|e| state.contains(e.0) && state.contains(e.1));
    } else {
        nodes.reserve(state.node_count());
        state.nodes.for_each(|h, _| nodes.push(h as Handle));
    }
    cancel::sort_by(&mut nodes, |&a, &b| names.get(a).cmp(names.get(b)));
    for &h in &nodes {
        cancel::poll_by(4);
        let id = names.get(h);
        let kind = Kind::of(id);
        if kind == Kind::None {
            node_term(id)?;
        }
        check_node(state, h, id, kind == Kind::Resource)?;
    }
    let mut annotated: Vec<(Handle, Handle, Arc<str>)> = Vec::new();
    let mut look = |u: Handle, v: Handle, key: &Arc<str>, record: &Value| {
        cancel::poll_by(4);
        let (s, o) = (names.get(u), names.get(v));
        let (attrs, _, graph) = split_edge(s, o, key, record)?;
        if let Some(g) = graph.filter(|g| Kind::of(g) != Kind::Resource) {
            edge_graph(s, o, key, g)?;
        }
        if !attrs.is_empty() {
            annotated.push((u, v, key.clone()));
        }
        Ok::<_, Error>(())
    };
    if path.is_some() {
        cancel::sort_by(&mut edges, |a, b| {
            let of = |e: &(Handle, Handle, Arc<str>)| (names.get(e.0), names.get(e.1));
            of(a).cmp(&of(b)).then_with(|| a.2.cmp(&b.2))
        });
        edges.dedup();
        for (u, v, key) in &edges {
            let records = state.edge_attr_map((*u, *v));
            if let Some(record) = records.and_then(|r| r.get(key)) {
                look(*u, *v, key, record)?;
            }
        }
    } else {
        for &h in &nodes {
            for a in state.out(h) {
                for (key, record) in state
                    .edge_attr_map((h, a.node))
                    .iter()
                    .flat_map(|r| r.iter())
                {
                    look(h, a.node, key, record)?;
                }
            }
        }
    }
    for (u, v, key) in annotated {
        cancel::poll_by(16);
        let (s, o) = (names.get(u), names.get(v));
        let records = state.edge_attr_map((u, v)).expect("seen above");
        let (attrs, predicate, graph) = split_edge(s, o, &key, &records[&key])?;
        let quad = Quad {
            subject: node_term(s)?,
            predicate: Iri::unchecked(predicate.into()),
            object: node_term(o)?,
            graph: graph.map(|g| edge_graph(s, o, &key, g)).transpose()?,
        };
        reifier_triples(&quad, &attrs).map_err(invalid)?;
    }
    Ok(())
}

fn node_term(id: &str) -> Result<Term> {
    Term::from_node_id(id).map_err(|e| {
        invalid(format!(
            "node {id:?} is not an RDF term, so this graph cannot be written as RDF: {e}"
        ))
    })
}

/// An error unless the node can be one of an RDF graph, where its ID is a term and `resource` says
/// whether that can be a subject.
fn check_node(state: &GraphState, h: Handle, id: &str, resource: bool) -> Result<()> {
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
    if !state.out(h).is_empty() && !resource {
        return Err(invalid(format!(
            "node {id:?} has outgoing edges, but only IRIs and blank nodes can be subjects"
        )));
    }
    Ok(())
}

/// The attributes, the predicate and the name of the graph of the parallel edge from `u` to `v`, the
/// name as it is in the key (see [`edge_graph`]).
#[allow(clippy::type_complexity)]
fn split_edge<'a>(
    u: &str,
    v: &str,
    key: &'a str,
    record: &Value,
) -> Result<(Arc<Attrs>, &'a str, Option<&'a str>)> {
    let Some((weight, attrs)) = decode_record(record) else {
        return Err(invalid(format!(
            "edge ({u:?}, {v:?}) has an invalid record {key:?}"
        )));
    };
    if weight != 1 {
        return Err(invalid(format!(
            "parallel edge ({u:?}, {v:?}, {key:?}) has weight {weight}; RDF triples are edges of \
             weight 1"
        )));
    }
    let (predicate, graph) = split_key(key);
    if !iri::is_absolute(predicate) {
        return Err(invalid(format!(
            "parallel edge ({u:?}, {v:?}) has key {key:?}, which is not a predicate IRI \
             (optionally followed by a space and a graph name)"
        )));
    }
    Ok((attrs, predicate, graph))
}

fn edge_graph(u: &str, v: &str, key: &str, graph: &str) -> Result<Term> {
    graph_name(graph).map_err(|_| {
        invalid(format!(
            "parallel edge ({u:?}, {v:?}) has key {key:?}, whose graph name {graph:?} is not an \
             IRI or a blank node"
        ))
    })
}

/// The inverse of parsing, with annotations unfolded into blank reifiers. Merging
/// graphs can introduce duplicates; `Dataset::from_quads` removes them.
fn unfold_quads(
    state: &GraphState,
    names: &NamesView,
    selection: GraphSelection,
) -> Result<Vec<Quad>> {
    let mut terms: HashMap<Handle, Term> = HashMap::with_capacity(state.node_count());
    let mut handles: Vec<Handle> = Vec::with_capacity(state.node_count());
    state.nodes.for_each(|h, _| handles.push(h as Handle));
    cancel::sort_by(&mut handles, |&a, &b| names.get(a).cmp(names.get(b)));
    let mut labels: HashSet<Arc<str>> = HashSet::new();
    for &h in &handles {
        cancel::poll_by(4);
        let id = names.get(h);
        let term = node_term(id)?;
        check_node(state, h, id, term.is_resource())?;
        mark_blanks(&term, &mut labels);
        terms.insert(h, term);
    }
    let whole = matches!(selection, GraphSelection::Dataset);
    let mut quads: Vec<Quad> = if matches!(selection, GraphSelection::Selected(_)) {
        Vec::new()
    } else {
        Vec::with_capacity(state.edge_count)
    };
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
                let (attrs, predicate, graph) = split_edge(u, v, key, rec)?;
                let graph = match graph {
                    None => None,
                    Some(g) => Some(match graphs.get(g) {
                        Some(t) => t.clone(),
                        None => {
                            let t = edge_graph(u, v, key, g)?;
                            mark_blanks(&t, &mut labels);
                            graphs.insert(g.to_string(), t.clone());
                            t
                        }
                    }),
                };
                let selected = selection.contains(graph.as_ref());
                if !selected && attrs.is_empty() {
                    continue;
                }
                let mut quad = Quad {
                    subject: terms[&h].clone(),
                    predicate: Iri::unchecked(predicate.into()),
                    object: terms[&a.node].clone(),
                    graph,
                };
                // Reifier labels depend on the original graph name and all occupied labels.
                if !attrs.is_empty() {
                    annotated.push((quad.clone(), attrs));
                }
                if selected {
                    if !whole {
                        quad.graph = None;
                    }
                    quads.push(quad);
                }
            }
        }
    }
    for (quad, attrs) in annotated {
        cancel::poll_by(16);
        let (label, triples) =
            reifier(&quad, &attrs, |label| labels.contains(label)).map_err(invalid)?;
        labels.insert(label.clone());
        if !selection.contains(quad.graph()) {
            continue;
        }
        let subject = Term::blank_unchecked(label);
        quads.extend(triples.into_iter().map(|(predicate, object)| Quad {
            subject: subject.clone(),
            predicate,
            object,
            graph: if whole { quad.graph.clone() } else { None },
        }));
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

/// Whether attributes can be an annotation.
pub(crate) fn is_annotation(attrs: &Attrs) -> bool {
    let mut attrs = attrs.iter();
    attrs.all(|(key, value)| key_to_iri(key).is_ok() && value_to_literal(value).is_ok())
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
    let triples = reifier_triples(quad, attrs)?;
    let mut h = Sha256::new();
    h.update(quad.to_nquads().as_bytes());
    let base = format!("r{}", &hex(&h.finish())[..32]);
    let mut label = base.clone();
    let mut n = 0;
    while taken(&label) {
        n += 1;
        label = format!("{base}x{n}");
    }
    Ok((label.into(), triples))
}

/// The predicates and objects of the triples that the attributes of a triple's edge stand for,
/// `rdf:reifies` first. An error if they are no annotation.
pub(crate) fn reifier_triples(
    quad: &Quad,
    attrs: &Attrs,
) -> std::result::Result<Vec<(Iri, Term)>, String> {
    static REIFIES: OnceLock<Arc<str>> = OnceLock::new();
    let shown = || quad.to_nquads().trim_end().to_string();
    if quad.object.nesting() >= MAX_NESTING {
        return Err(format!(
            "a triple whose object nests {MAX_NESTING} levels deep cannot have an annotation, \
             because the triple term of its reifier would be deeper: {}",
            shown()
        ));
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
        let property =
            key_to_iri(key).map_err(|why| format!("parallel edge {}: {why}", shown()))?;
        let literal = value_to_literal(value).map_err(|why| {
            format!(
                "attribute {key:?} = {value:?} of {} cannot be written as an RDF annotation: {why}",
                shown()
            )
        })?;
        triples.push((Iri::unchecked(property.into()), Term::Literal(literal)));
    }
    Ok(triples)
}
