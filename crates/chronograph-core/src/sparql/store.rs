//! The data a query reads: terms as compact IDs, and quad matching over the RDF mapping of a
//! snapshot (or of a workspace, for updates).
//!
//! Terms that are nodes of the snapshot are identified by their node handle, so matching a
//! triple pattern reads the persistent adjacency directly: a bound subject is its outgoing
//! edges, a bound object its incoming edges, and both one parallel-edge lookup. Every other term
//! (predicates that are not nodes, computed values, constants that occur nowhere) gets an ID in
//! the query's own table. A term has exactly one ID, so comparing IDs is comparing terms.
//!
//! Patterns with only the predicate bound, the annotation triples that edge attributes stand for,
//! and labels for new blank nodes need an [`Index`]: one pass over the edges in node ID order,
//! kept with the snapshot after its first use (like the dense adjacency of the algorithm library).
//!
//! What is read must be RDF ([`crate::rdf::check`]): a scan ends with an error where it comes to an
//! edge that fits the pattern and is no triple, or to attributes that would fit it as an annotation and
//! are none. It does not care about the others.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Bound;
use std::sync::{Arc, OnceLock};

use crate::adjacency::{Bucket, Place};
use crate::attrs::{Attrs, Value};
use crate::cancel::{Ticker, poll_by, sort, sort_by};
use crate::error::{Error, Result};
use crate::graph::{EdgeAttrBucket, Graph, GraphState, Snapshot, edge_attrs_to};
use crate::multi::decode_record;
use crate::once::Once;
use crate::rdf::check::{Ends, Kind, NO_PREDICATE, check_edge, why_no_triple};
use crate::rdf::mapping::{
    attribute_triples, key_of, mark_blanks, reifier, split_key, with_predicate,
};
use crate::rdf::{Graphs, Iri, MAX_NESTING, Quad, RDF_REIFIES, Term, Triple};
use crate::symbols::{Handle, NamesView};
use crate::version::Lineage;

/// A term of one evaluation: a node handle, or an index into the query's term table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Tid(u64);

/// The ID of an unbound variable in a solution.
pub(crate) const UNBOUND: Tid = Tid(u64::MAX);

const EXTRA: u64 = 1 << 32;

impl Tid {
    #[inline]
    pub(crate) fn node(h: Handle) -> Tid {
        Tid(u64::from(h))
    }

    #[inline]
    pub(crate) fn handle(self) -> Option<Handle> {
        (self.0 < EXTRA).then_some(self.0 as Handle)
    }

    #[inline]
    pub(crate) fn is_bound(self) -> bool {
        self != UNBOUND
    }

    #[inline]
    fn extra(i: usize) -> Tid {
        Tid(EXTRA + i as u64)
    }

    #[inline]
    fn extra_index(self) -> usize {
        (self.0 - EXTRA) as usize
    }
}

/// The node ID of the triple term whose parts have these node IDs, `None` if RDF has no such term:
/// the subject is an IRI or a blank node, and the predicate an IRI.
pub(crate) fn triple_id([s, p, o]: [&str; 3]) -> Option<String> {
    let is_iri = |id: &str| !id.starts_with(['_', '"', '<']);
    if !(is_iri(s) || s.starts_with('_')) || !is_iri(p) {
        return None;
    }
    let mut id = String::with_capacity(s.len() + p.len() + o.len() + 14);
    id.push_str("<<(");
    for part in [s, p, o] {
        id.push(' ');
        if is_iri(part) {
            id.extend(["<", part, ">"]);
        } else {
            id.push_str(part);
        }
    }
    id.push_str(" )>>");
    Some(id)
}

/// [`triple_id`], but `LimitExceeded` for a term that would nest deeper than any can.
pub(super) fn checked_triple_id(parts: [&str; 3]) -> Result<Option<String>> {
    let id = triple_id(parts);
    if id.is_some() && nesting(parts[2]) >= MAX_NESTING {
        return Err(super::expr::too_deep());
    }
    Ok(id)
}

/// The node IDs of the parts of a triple term, given its own (known to be canonical); `None` for
/// any other term.
pub(crate) fn triple_parts(id: &str) -> Option<[&str; 3]> {
    // The predicate is the first IRI after the subject: no label has a `<`, no IRI a space or a `>`.
    let parts = id.strip_prefix("<<( ")?.strip_suffix(" )>>")?;
    let (s, rest) = parts.split_once(" <")?;
    let (p, o) = rest.split_once("> ")?;
    let node_id = |part: &'_ str| -> std::ops::Range<usize> {
        let iri = part.starts_with('<') && !part.starts_with("<<(");
        usize::from(iri)..part.len() - usize::from(iri)
    };
    Some([s.get(node_id(s))?, p, o.get(node_id(o))?])
}

/// How many levels of triple terms the term with this node ID has (as [`Term::nesting`]).
pub(crate) fn nesting(mut id: &str) -> usize {
    let mut levels = 0;
    while let Some([_, _, o]) = triple_parts(id) {
        levels += 1;
        id = o;
    }
    levels
}

/// The innermost object of a triple term, given its node ID, after the text that comes before it. Two triple
/// terms with the same text there have the same subjects and predicates. Another term is its own innermost
/// object, after nothing.
pub(crate) fn innermost(id: &str) -> (&str, &str) {
    let mut object = id;
    while let Some([_, _, o]) = triple_parts(object) {
        object = o;
    }
    let start = object.as_ptr() as usize - id.as_ptr() as usize;
    (&id[..start], object)
}

/// The node ID of a term in which the blank nodes have the labels that `new` gives them; `None` if it
/// gives none. Nothing asks whether the labels are valid ones.
pub(crate) fn with_labels(id: &str, new: &mut dyn FnMut(&str) -> Option<String>) -> Option<String> {
    if let Some(label) = id.strip_prefix("_:") {
        return new(label).map(|label| format!("_:{label}"));
    }
    let [s, p, o] = triple_parts(id)?;
    match (with_labels(s, new), with_labels(o, new)) {
        (None, None) => None,
        (a, b) => triple_id([a.as_deref().unwrap_or(s), p, b.as_deref().unwrap_or(o)]),
    }
}

/// Whether the blank node with this label is a new one of an update (see [`super::change::new_label`]).
pub(super) fn is_new(label: &str) -> bool {
    label.contains(' ')
}

/// Whether the node ID is that of a new blank node, or of a triple term with one in it.
fn has_new_blank(mut id: &str) -> bool {
    let new = |id: &str| id.strip_prefix("_:").is_some_and(is_new);
    while let Some([s, _, o]) = triple_parts(id) {
        if new(s) {
            return true;
        }
        id = o;
    }
    new(id)
}

/// The term with a node ID that an evaluation has. Its blank nodes may be new ones, which an update
/// labels in a way that no data can, or those of a shapes graph, which have such labels as well.
pub(super) fn term_of(id: &str) -> Result<Term> {
    if let Some(label) = id.strip_prefix("_:") {
        return Ok(Term::blank_unchecked(label.into()));
    }
    if let Some([s, p, o]) = triple_parts(id) {
        let p = Iri::unchecked(p.into());
        return Ok(Term::from(Triple::unchecked(term_of(s)?, p, term_of(o)?)));
    }
    Term::from_node_id(id).map_err(not_rdf)
}

fn not_rdf(e: Error) -> Error {
    Error::InvalidArgument(format!("the snapshot does not hold RDF: {e}"))
}

/// The content a store reads: the persistent state of a snapshot or a workspace.
#[derive(Clone)]
pub(crate) struct Source {
    pub(crate) state: GraphState,
    pub(crate) lineage: Arc<Lineage>,
    pub(crate) names: NamesView,
}

impl Source {
    pub(crate) fn of_snapshot(s: &Snapshot) -> Source {
        Source {
            state: s.state().clone(),
            lineage: s.inner.lineage.clone(),
            names: s.names(),
        }
    }

    pub(crate) fn of_graph(g: &Graph) -> Source {
        Source {
            state: g.state.clone(),
            lineage: g.lineage.clone(),
            names: g.names_view(),
        }
    }

    pub(crate) fn find(&self, id: &str) -> Option<Handle> {
        self.state.find(&self.lineage.symbols, id)
    }

    /// The record of a parallel edge, given the node IDs of its ends and its key.
    pub(crate) fn record(&self, s: &str, o: &str, key: &str) -> Option<&Value> {
        let edge = (self.find(s)?, self.find(o)?);
        self.state.edge_attr_map(edge)?.get(key)
    }

    /// The live nodes in node ID order.
    pub(super) fn sorted_nodes(&self) -> Vec<Handle> {
        let mut hs: Vec<Handle> = Vec::with_capacity(self.state.node_count());
        self.state.nodes.for_each(|h, _| hs.push(h as Handle));
        match self.state.ranks(&self.lineage.symbols, true) {
            Some(ranks) => sort_by(&mut hs, |&a, &b| ranks[a as usize].cmp(&ranks[b as usize])),
            None => sort_by(&mut hs, |&a, &b| self.names.get(a).cmp(self.names.get(b))),
        }
        hs
    }
}

/// The attributes of an edge as the triples of a reifier.
pub(crate) struct Annotation {
    /// The node ID of the reifier, or why there is none: the attributes are no annotation.
    pub(super) label: Result<Arc<str>>,
    graph: Option<Arc<str>>,
    /// The predicates and the node IDs of the objects of the reifier's triples, `rdf:reifies` first.
    /// Without a reifier they tell which patterns read the attributes, and an object can be missing.
    pub(super) quads: Vec<(Arc<str>, Option<Arc<str>>)>,
}

/// The annotation triples of a snapshot (edge attributes unfolded into blank reifiers, as
/// [`crate::rdf::serialize`] writes them), indexed by subject, predicate and object.
#[derive(Default)]
pub(crate) struct Annotations {
    pub(crate) items: Vec<Annotation>,
    by_label: HashMap<Arc<str>, usize>,
    /// The position in `lists` of the triples with a predicate, and of those with an object.
    by_pred: HashMap<Arc<str>, u32>,
    by_obj: HashMap<Arc<str>, u32>,
    /// Triples, as the positions of an item and of one of its quads.
    lists: Vec<Vec<(u32, u32)>>,
}

/// The ends of edges.
type Pairs = Vec<(Handle, Handle)>;

/// What a pass over all edges provides: edge keys with their `(subject, object)` lists in node
/// ID order, named graphs, and annotations.
pub(crate) struct Index {
    by_key: HashMap<Arc<str>, Arc<Pairs>>,
    /// Distinct edge keys, sorted.
    keys: Vec<Arc<str>>,
    /// The keys of each named graph (`None`: the default graph), sorted.
    keys_by_graph: HashMap<Option<Arc<str>>, Vec<Arc<str>>>,
    /// Node IDs of the named graphs, sorted.
    pub(crate) graphs: Arc<[Arc<str>]>,
    /// Labels of blank nodes that need not be nodes: inside triple terms, names of graphs, and
    /// the reifiers of the annotations.
    hidden: HashSet<Arc<str>>,
    pub(crate) annotations: Annotations,
    /// The nodes that have edges to others but can be no subjects, and those that are no terms.
    /// Mostly there are none.
    no_subjects: HashSet<Handle>,
    no_terms: HashSet<Handle>,
    /// The keys with an edge that is no triple because of its ends.
    no_triples: HashSet<Arc<str>>,
    /// See [`Index::shared_blanks`].
    shared: Once<HashMap<Arc<str>, Vec<usize>>>,
}

impl std::fmt::Debug for Index {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Index")
            .field("keys", &self.keys.len())
            .field("graphs", &self.graphs.len())
            .finish()
    }
}

/// Whether a record is a parallel edge of weight 1 without attributes, and its attributes
/// otherwise (`None` for records that are not parallel edges at all).
fn record_attrs(rec: &Value) -> Option<Arc<Attrs>> {
    decode_record(rec).map(|(_, a)| a)
}

impl Index {
    pub(crate) fn build(src: &Source) -> Index {
        let mut by_key: HashMap<Arc<str>, Pairs> = HashMap::new();
        let mut annotated: Vec<(Handle, Handle, Arc<str>, Arc<Attrs>)> = Vec::new();
        let mut hidden: HashSet<Arc<str>> = HashSet::new();
        let (mut no_subjects, mut no_terms) = (HashSet::new(), HashSet::new());
        let mut no_triples: HashSet<Arc<str>> = HashSet::new();
        let state = &src.state;
        let ticker = Ticker::new();
        let nodes = src.sorted_nodes();
        for &h in &nodes {
            ticker.tick();
            let id = src.names.get(h);
            let kind = match id.starts_with("<<(").then(|| Term::from_node_id(id)) {
                None => Kind::of(id),
                Some(Ok(t)) => {
                    mark_blanks(&t, &mut hidden);
                    Kind::Object
                }
                Some(Err(_)) => Kind::None,
            };
            if kind == Kind::None {
                no_terms.insert(h);
            }
            if kind != Kind::Resource && !state.out(h).is_empty() {
                no_subjects.insert(h);
            }
        }
        for h in nodes {
            for a in state.out(h) {
                ticker.tick();
                let Some(records) = state.edge_attr_map((h, a.node)) else {
                    continue;
                };
                let fits = !no_subjects.contains(&h) && !no_terms.contains(&a.node);
                for (key, rec) in records.iter() {
                    ticker.tick();
                    if !fits {
                        no_triples.insert(key.clone());
                    }
                    match by_key.get_mut(&**key) {
                        Some(list) => list.push((h, a.node)),
                        None => {
                            by_key.insert(key.clone(), vec![(h, a.node)]);
                        }
                    }
                    if let Some(attrs) = record_attrs(rec)
                        && !attrs.is_empty()
                    {
                        annotated.push((h, a.node, key.clone(), attrs));
                    }
                }
            }
        }
        let mut keys: Vec<Arc<str>> = by_key.keys().cloned().collect();
        sort(&mut keys);
        let mut keys_by_graph: HashMap<Option<Arc<str>>, Vec<Arc<str>>> = HashMap::new();
        for k in &keys {
            ticker.tick();
            let g = split_key(k).1.map(Arc::<str>::from);
            keys_by_graph.entry(g).or_default().push(k.clone());
        }
        let mut graphs: Vec<Arc<str>> = keys_by_graph.keys().flatten().cloned().collect();
        sort(&mut graphs);
        let blank = graphs.iter().filter_map(|g| g.strip_prefix("_:"));
        hidden.extend(blank.map(Arc::<str>::from));
        let annotations = build_annotations(src, annotated, &mut hidden);
        Index {
            by_key: by_key.into_iter().map(|(k, v)| (k, v.into())).collect(),
            keys,
            keys_by_graph,
            graphs: graphs.into(),
            hidden,
            annotations,
            no_subjects,
            no_terms,
            no_triples,
            shared: Once::default(),
        }
    }

    /// Whether the edges from `s` to `o` are triples if their keys are those of triples.
    fn fit(&self, s: Handle, o: Handle) -> bool {
        !self.no_subjects.contains(&s) && !self.no_terms.contains(&o)
    }

    /// The blank nodes (node IDs) that occur in more than one named graph, also inside triple
    /// terms, with the positions of these graphs in `graphs`; computed on first use.
    fn shared_blanks(&self, src: &Source) -> &HashMap<Arc<str>, Vec<usize>> {
        self.shared.get_or_init(|| {
            let ticker = Ticker::new();
            let mut graphs_of: HashMap<Arc<str>, Vec<usize>> = HashMap::new();
            for (i, g) in self.graphs.iter().enumerate() {
                let mut add = |blank: &str| match graphs_of.get_mut(blank) {
                    Some(list) if list.last() == Some(&i) => {}
                    Some(list) => list.push(i),
                    None => {
                        graphs_of.insert(blank.into(), vec![i]);
                    }
                };
                for key in self
                    .keys_by_graph
                    .get(&Some(g.clone()))
                    .into_iter()
                    .flatten()
                {
                    for &(s, o) in &*self.by_key[key] {
                        ticker.tick();
                        for id in [src.names.get(s), src.names.get(o)] {
                            if id.starts_with("_:") {
                                add(id);
                            } else if id.starts_with("<<(")
                                && let Ok(t) = Term::from_node_id(id)
                            {
                                each_blank(&t, &mut add);
                            }
                        }
                    }
                }
            }
            graphs_of.retain(|_, list| list.len() > 1);
            graphs_of
        })
    }
}

/// Calls `f` with the node ID of every blank node in `t`.
pub(super) fn each_blank(t: &Term, f: &mut dyn FnMut(&str)) {
    match t {
        Term::BlankNode(_) => f(&t.to_node_id()),
        Term::Triple(t) => {
            each_blank(t.subject(), f);
            each_blank(t.object(), f);
        }
        _ => {}
    }
}

/// The reifiers of the annotated edges, with the labels and triples that `rdf::serialize` writes.
fn build_annotations(
    src: &Source,
    annotated: Vec<(Handle, Handle, Arc<str>, Arc<Attrs>)>,
    hidden: &mut HashSet<Arc<str>>,
) -> Annotations {
    let mut out = Annotations::default();
    let ticker = Ticker::new();
    for (h, v, key, attrs) in annotated {
        ticker.tick_by(8);
        let a = annotation(
            src,
            src.names.get(h),
            src.names.get(v),
            &key,
            &attrs,
            hidden,
        );
        let i = out.items.len();
        if let Ok(label) = &a.label {
            hidden.insert(label["_:".len()..].into());
            out.by_label.insert(label.clone(), i);
        }
        for (j, (p, o)) in a.quads.iter().enumerate() {
            for (of, term) in [(&mut out.by_pred, Some(p)), (&mut out.by_obj, o.as_ref())] {
                let Some(term) = term else { continue };
                let list = *of.entry(term.clone()).or_insert(out.lists.len() as u32);
                if list as usize == out.lists.len() {
                    out.lists.push(Vec::new());
                }
                out.lists[list as usize].push((i as u32, j as u32));
            }
        }
        out.items.push(a);
    }
    out
}

/// What the attributes of the edge from `s` to `o` with this key are as an annotation.
pub(super) fn annotation(
    src: &Source,
    s: &str,
    o: &str,
    key: &str,
    attrs: &Attrs,
    hidden: &HashSet<Arc<str>>,
) -> Annotation {
    let (predicate, graph) = split_key(key);
    let term = |id: &str| Term::from_node_id(id).expect("a term of a triple");
    let quad = match why_no_triple(s, o, key) {
        None => Ok(Quad {
            subject: term(s),
            predicate: Iri::unchecked(predicate.into()),
            object: term(o),
            graph: graph.map(term),
        }),
        Some(why) => Err(why),
    };
    let taken = |label: &str| hidden.contains(label) || src.find(&format!("_:{label}")).is_some();
    let triples = quad.as_ref().map_err(String::clone);
    let triples = triples.and_then(|quad| reifier(quad, attrs, taken));
    let graph = graph.map(Arc::from);
    let object = |o: Term| Some(o.to_node_id().into());
    match triples {
        Ok((label, triples)) => Annotation {
            label: Ok(format!("_:{label}").into()),
            graph,
            quads: triples
                .into_iter()
                .map(|(p, o)| (p.as_arc().clone(), object(o)))
                .collect(),
        },
        Err(why) => {
            // The triple that they are about, if there is a term for it.
            let reified = quad.ok().and_then(|q| {
                let t = Triple::new(q.subject, q.predicate, q.object).ok()?;
                object(Term::from(t))
            });
            let mut quads = vec![(RDF_REIFIES.into(), reified)];
            quads.extend(attribute_triples(attrs).map(|(p, o)| (p.into(), o.and_then(object))));
            Annotation {
                label: Err(Error::InvalidArgument(format!(
                    "the attributes of the parallel edge ({s:?}, {o:?}, {key:?}) are read as an \
                     annotation, but {why}"
                ))),
                graph,
                quads,
            }
        }
    }
}

/// Which graph a pattern reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GraphSel {
    /// The store's default graph.
    Default,
    /// The merge of these graphs (`FROM` clauses, or the graphs of a validation). Its blank nodes are
    /// those of the graphs unless [`Store::merge`] says otherwise.
    Union(Graphs),
    /// One named graph, by node ID.
    Named(Arc<str>),
}

impl GraphSel {
    pub(crate) fn of(graphs: &Graphs) -> GraphSel {
        let mut names = graphs.iter();
        match (names.next(), names.next()) {
            (Some(one), None) => GraphSel::one(one),
            _ => GraphSel::Union(graphs.clone()),
        }
    }

    /// The graph with this name, `None` for the default graph.
    fn one(graph: Option<&str>) -> GraphSel {
        graph.map_or(GraphSel::Default, |g| GraphSel::Named(g.into()))
    }

    /// Whether these graphs have the triples of the edges with this graph in their key.
    pub(super) fn admits(&self, graph: Option<&str>) -> bool {
        match self {
            GraphSel::Default => graph.is_none(),
            GraphSel::Named(g) => graph == Some(g),
            GraphSel::Union(gs) => gs.contains(graph),
        }
    }

    fn is_union(&self) -> bool {
        matches!(self, GraphSel::Union(gs) if gs.len() > 1)
    }

    /// The keys of the edges that can be triples with the predicate `p` in these graphs, one for each
    /// graph, and none if `p` is no predicate.
    fn keys(&self, p: &str) -> Vec<Arc<str>> {
        let one = |graph| Vec::from_iter(key_of(p, graph).map(Arc::from));
        match self {
            GraphSel::Default => one(None),
            GraphSel::Named(g) => one(Some(g)),
            GraphSel::Union(gs) => gs.keys(p).map(Arc::from).collect(),
        }
    }
}

/// What an edge key says.
#[derive(Clone, Copy)]
struct KeyInfo {
    /// `UNBOUND` if it is no predicate.
    pred: Tid,
    /// Whether the triple is in a named graph.
    named: bool,
}

impl KeyInfo {
    /// The predicate of the key, or an error if it has none.
    #[inline]
    fn predicate(self, key: &str) -> Result<Tid> {
        if self.pred == UNBOUND {
            return Err(Error::InvalidArgument(format!(
                "a parallel edge with the key {key:?} is read as a triple, but {NO_PREDICATE}"
            )));
        }
        Ok(self.pred)
    }

    /// Whether the graphs `sel` have the triples of the edges with this key.
    #[inline]
    fn is_in(self, key: &str, sel: &GraphSel) -> bool {
        match sel {
            GraphSel::Default => !self.named,
            GraphSel::Named(_) => self.named && sel.admits(split_key(key).1),
            GraphSel::Union(_) => sel.admits(split_key(key).1),
        }
    }
}

/// The blank nodes that a merge of graphs keeps apart: "In an RDF merge, blank nodes in the
/// merged graph are not shared with blank nodes from the graphs being merged" (section 13.1).
/// Those that two graphs of the dataset have get a new label for each graph they come from; the
/// others keep theirs, because nothing can tell the difference.
struct Merge {
    /// For each graph, whether it is a named graph of the dataset too, and so shares every blank
    /// node.
    named: Vec<bool>,
    /// The other shared blank nodes (node IDs).
    shared: HashSet<Arc<str>>,
    /// The new blank nodes by the position of the graph and the node ID there.
    renamed: HashMap<(usize, String), Term>,
    /// The terms of the merge by the position of their graph and the term there, and back.
    merged: HashMap<(usize, Tid), Tid>,
    sources: HashMap<Tid, (usize, Tid)>,
}

/// The terms and data of one evaluation.
pub(crate) struct Store {
    pub(super) shapes: Option<Box<crate::shacl::QueriedShapes>>,
    pub(crate) src: Source,
    pub(super) standing: Option<Box<super::standing::Access>>,
    snapshot: Option<Snapshot>,
    local: OnceLock<Arc<Index>>,
    extra: Vec<Arc<str>>,
    extra_index: HashMap<Arc<str>, Tid>,
    keys: HashMap<Arc<str>, KeyInfo>,
    /// Some of `keys` by the address of a copy: most edges share a few copies, and an address is
    /// compared more quickly than a key. Only for the keys in `src`, which no other string replaces.
    recent: Vec<(usize, KeyInfo)>,
    /// Which edges can be triples, as long as there is no index that knows.
    ends: Ends,
    /// The merge that `GraphSel::Union` stands for, if it renames blank nodes.
    merge: Option<Merge>,
    /// Whether the annotations of triples are data as well.
    annotated: bool,
    /// The labels of blank nodes that come from outside (see [`Store::reserve`]).
    reserved: HashSet<Arc<str>>,
    /// Work counter: quads produced by pattern matching (for limits and stats).
    pub(crate) matched: u64,
    /// Work counter: pairs of solutions that joins and `MINUS` compared.
    pub(crate) compared: u64,
    /// Work counter: how often `=` or `IN` compared a value with another one or looked it up in a set of
    /// constants.
    pub(crate) equated: u64,
    /// What every step of the plan does, if someone wants to know.
    pub(super) trace: Option<Box<super::explain::Trace>>,
    ticker: Ticker,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("nodes", &self.src.state.node_count())
            .field("extra_terms", &self.extra.len())
            .finish()
    }
}

impl Store {
    pub(crate) fn of_snapshot(s: &Snapshot) -> Store {
        Store::new(Source::of_snapshot(s), Some(s.clone()))
    }

    /// The data of a snapshot that keeps nothing of what is computed here. An index that it has already
    /// is used.
    pub(super) fn apart(s: &Snapshot) -> Store {
        let store = Store::new(Source::of_snapshot(s), None);
        if let Some(index) = s.inner.sparql.get() {
            let _ = store.local.set(index.clone());
        }
        store
    }

    pub(crate) fn of_graph(g: &Graph) -> Store {
        Store::new(Source::of_graph(g), None)
    }

    fn new(src: Source, snapshot: Option<Snapshot>) -> Store {
        Store {
            shapes: None,
            src,
            standing: None,
            snapshot,
            local: OnceLock::new(),
            extra: Vec::new(),
            extra_index: HashMap::new(),
            keys: HashMap::new(),
            recent: Vec::new(),
            ends: Ends::default(),
            merge: None,
            annotated: true,
            reserved: HashSet::new(),
            matched: 0,
            compared: 0,
            equated: 0,
            trace: None,
            ticker: Ticker::new(),
        }
    }

    /// Stops the evaluation here if it is cancelled: once for each quad that is read and for each
    /// solution that an operator handles.
    #[inline]
    pub(super) fn tick(&self) {
        self.ticker.tick();
    }

    /// Makes the data the triples of the edges alone.
    pub(crate) fn leave_out_annotations(&mut self) {
        self.annotated = false;
    }

    /// The index of the data, built on first use (and kept with the snapshot).
    pub(crate) fn index(&self) -> Arc<Index> {
        match &self.snapshot {
            Some(s) => s
                .inner
                .sparql
                .get_or_init(|| Arc::new(Index::build(&self.src)))
                .clone(),
            None => self
                .local
                .get_or_init(|| Arc::new(Index::build(&self.src)))
                .clone(),
        }
    }

    /// The index, if something has built it.
    fn built(&self) -> Option<&Arc<Index>> {
        match &self.snapshot {
            Some(s) => s.inner.sparql.get(),
            None => self.local.get(),
        }
    }

    /// `InvalidArgument` unless the edge from `s` to `o` with this key, which is one of a triple, is a
    /// triple.
    #[inline]
    fn check(&mut self, [s, o]: [Handle; 2], key: &str) -> Result<()> {
        let fits = match self.built() {
            Some(index) => index.fit(s, o),
            None => self.ends.fit(&self.src.names, s, o),
        };
        if fits {
            return Ok(());
        }
        check_edge(self.src.names.get(s), self.src.names.get(o), key)
    }

    /// The node of a term. A node that is no term can have the ID of a new blank node, but is not it.
    fn node(&self, id: &str) -> Option<Handle> {
        self.src.find(id).filter(|_| !has_new_blank(id))
    }

    /// The ID of the term with node ID `id`.
    pub(crate) fn intern_id(&mut self, id: &str) -> Tid {
        if let Some(h) = self.node(id) {
            return Tid::node(h);
        }
        if let Some(t) = self.extra_index.get(id) {
            return *t;
        }
        let a: Arc<str> = id.into();
        let t = Tid::extra(self.extra.len());
        self.extra.push(a.clone());
        self.extra_index.insert(a, t);
        t
    }

    pub(crate) fn intern(&mut self, term: &Term) -> Tid {
        match term {
            Term::Iri(i) => self.intern_id(i.as_str()),
            other => self.intern_id(&other.to_node_id()),
        }
    }

    /// Keeps the labels of the blank nodes in a term that comes from outside, such as a parameter, for
    /// them. Inside a triple term nobody would find them until something takes it apart.
    pub(crate) fn reserve(&mut self, t: &Term) {
        mark_blanks(t, &mut self.reserved);
    }

    /// The ID of a term known not to be a node, if it already has one.
    fn lookup_extra(&self, id: &str) -> Option<Tid> {
        self.extra_index.get(id).copied()
    }

    /// The node ID of a term.
    pub(crate) fn id(&self, t: Tid) -> &str {
        match t.handle() {
            Some(h) => self.src.names.get(h),
            None => &self.extra[t.extra_index()],
        }
    }

    /// The node ID of a term as a shared string.
    pub(crate) fn id_arc(&self, t: Tid) -> Arc<str> {
        match t.handle() {
            Some(h) => self.src.names.arc(h),
            None => self.extra[t.extra_index()].clone(),
        }
    }

    /// The term (decoded from its node ID).
    pub(crate) fn term(&self, t: Tid) -> Result<Term> {
        let id = self.id(t);
        match t.handle() {
            Some(_) => Term::from_node_id(id).map_err(not_rdf),
            None => term_of(id),
        }
    }

    /// The parts of a triple term, `None` for any other term.
    pub(crate) fn parts(&mut self, t: Tid) -> Result<Option<[Tid; 3]>> {
        if !self.id(t).starts_with("<<(") {
            return Ok(None);
        }
        let id = self.id_arc(t);
        let parts = triple_parts(&id).expect("the canonical form of a triple term");
        Ok(Some(parts.map(|part| self.intern_id(part))))
    }

    /// The triple term with these parts; `None` if RDF has no such term or, for an `object` of a
    /// triple pattern, if no triple of the data has it as its object.
    pub(crate) fn triple(&mut self, parts: [Tid; 3], object: bool) -> Result<Option<Tid>> {
        let texts = parts.map(|t| self.id(t));
        if object && nesting(texts[2]) >= MAX_NESTING {
            return Ok(None); // no triple of any data has such an object
        }
        let Some(id) = checked_triple_id(texts)? else {
            return Ok(None);
        };
        if !object || self.standing.is_some() {
            return Ok(Some(self.intern_id(&id)));
        }
        if let Some(h) = self.node(&id) {
            return Ok(Some(Tid::node(h)));
        }
        // It may be that of an annotation. In a merge its blank nodes can have other labels than in
        // the data, so only a search for its triples tells.
        let index = self.index();
        let known = self.merge.is_some() || index.annotations.by_obj.contains_key(&*id);
        Ok(known.then(|| self.intern_id(&id)))
    }

    /// What the key of an edge says. It must be the one that the data holds, not a copy.
    #[inline]
    fn key_info(&mut self, key: &Arc<str>) -> KeyInfo {
        const PLACES: usize = 64;
        if self.recent.is_empty() {
            let nothing = KeyInfo {
                pred: UNBOUND,
                named: false,
            };
            self.recent = vec![(0, nothing); PLACES];
        }
        let address = key.as_ptr() as usize;
        let place = (address >> 4) % PLACES;
        let (seen, mut info) = self.recent[place];
        if seen != address {
            info = self.read_key(key);
            self.recent[place] = (address, info);
        }
        info
    }

    /// The first of the keys that has the predicate `p` in the graphs `sel`.
    #[inline]
    fn find_key<'r>(
        &mut self,
        mut keys: impl Iterator<Item = &'r Arc<str>>,
        sel: &GraphSel,
        p: Tid,
    ) -> Option<&'r Arc<str>> {
        keys.find(|key| {
            self.tick();
            let info = self.key_info(key);
            info.pred == p && info.is_in(key, sel)
        })
    }

    fn read_key(&mut self, key: &Arc<str>) -> KeyInfo {
        if let Some(k) = self.keys.get(&**key) {
            return *k;
        }
        let (pred, graph) = split_key(key);
        let info = KeyInfo {
            pred: if crate::rdf::iri::is_absolute(pred) {
                self.intern_id(pred)
            } else {
                UNBOUND
            },
            named: graph.is_some(),
        };
        self.keys.insert(key.clone(), info);
        info
    }

    /// The named graphs of the store, sorted by node ID.
    pub(crate) fn named_graphs(&self) -> Vec<Arc<str>> {
        self.graph_names().to_vec()
    }

    /// A graph suffix alone is not evidence of a triple. If none of the edges is RDF,
    /// report the first one, without making unrelated bad edges affect selective reads.
    pub(super) fn has_graph(&mut self, name: &Arc<str>) -> Result<bool> {
        if let Some(graph) = &self.shapes {
            return Ok(&graph.name == name);
        }
        let index = self.index();
        let Some(keys) = index.keys_by_graph.get(&Some(name.clone())) else {
            return Ok(false);
        };
        for key in keys {
            self.tick();
            if crate::rdf::iri::is_absolute(split_key(key).0) {
                for &(s, o) in index.by_key[key].iter() {
                    self.tick();
                    if index.fit(s, o) {
                        return Ok(true);
                    }
                }
            }
        }
        let (s, o) = index.by_key[&keys[0]][0];
        check_edge(self.src.names.get(s), self.src.names.get(o), &keys[0])?;
        Ok(true)
    }

    pub(super) fn graph_names(&self) -> Arc<[Arc<str>]> {
        if let Some(graph) = &self.shapes {
            return Arc::new([graph.name.clone()]);
        }
        match &self.standing {
            Some(access) => access.graphs(),
            None => self.index().graphs.clone(),
        }
    }

    /// The number of distinct neighbors of `t`, outgoing or incoming (0 for a term that is not
    /// a node): how many edges a triple pattern with `t` at that end reads.
    pub(crate) fn degree(&self, t: Tid, outgoing: bool) -> u64 {
        if let Some(access) = &self.standing {
            access.degree(self.id_arc(t), outgoing);
        }
        let source = self.merge.as_ref().and_then(|m| m.sources.get(&t));
        match source.map_or(t, |&(_, t)| t).handle() {
            Some(h) if outgoing => self.src.state.out(h).len() as u64,
            Some(h) => self.src.state.inc(h).len() as u64,
            None => 0,
        }
    }

    /// The number of triples with predicate `p` in the graphs `sel` (an upper bound: a merge may
    /// have some of them twice, and annotations are counted for all graphs). It comes from the
    /// index, whether that existed before or not.
    pub(crate) fn predicate_count(&self, p: Tid, sel: &GraphSel) -> u64 {
        if let Some(access) = &self.standing {
            return access.count(self.id_arc(p), sel);
        }
        let index = self.index();
        let pred = self.id(p);
        let count = |key: &Arc<str>| index.by_key.get(key).map_or(0, |pairs| pairs.len());
        let edges: usize = sel.keys(pred).iter().map(count).sum();
        let a = &index.annotations;
        let annotations = a
            .by_pred
            .get(pred)
            .map(|&list| a.lists[list as usize].len());
        (edges + annotations.unwrap_or(0)) as u64
    }

    /// The quads of the graphs `sel` that match the bound positions `[subject, predicate, object]`:
    /// edges, then annotation triples. In a merge of several graphs (`GraphSel::Union`) a triple
    /// is given once.
    pub(crate) fn scan(&self, pattern: [Option<Tid>; 3], sel: &GraphSel) -> Scan {
        let part = if let (Some(graph), GraphSel::Named(_)) = (&self.shapes, sel) {
            Part::Shapes(graph.range(pattern[0].map(|t| self.id(t))))
        } else if let Some(access) = &self.standing {
            Part::Standing(Box::new(
                access.scan(pattern.map(|t| t.map(|t| self.id_arc(t))), sel),
            ))
        } else {
            match (sel, &self.merge) {
                (GraphSel::Union(graphs), Some(_)) => Part::Merge(Box::new(Merged {
                    graphs: graphs.clone(),
                    graph: 0,
                    scan: None,
                    seen: HashSet::new(),
                })),
                _ => Part::Start,
            }
        };
        Scan {
            pattern,
            sel: sel.clone(),
            part,
            parallel: Parallel::default(),
        }
    }

    /// Makes `graphs` the graphs that `GraphSel::Union` merges, in a dataset with the named
    /// graphs `named`.
    pub(crate) fn merge(&mut self, graphs: &Graphs, named: &BTreeSet<Arc<str>>) {
        if self.standing.is_some() {
            // A merge that has to relabel blank nodes uses the ordinary evaluator.
            return;
        }
        let index = self.index();
        let names = named.iter().map(|g| &**g);
        let dataset: HashSet<&str> = graphs.iter().flatten().chain(names).collect();
        let shared = index.shared_blanks(&self.src).iter().filter(|(_, list)| {
            self.tick();
            let of_dataset = list
                .iter()
                .filter(|&&g| dataset.contains(&*index.graphs[g]));
            of_dataset.count() > 1
        });
        let shared: HashSet<Arc<str>> = shared.map(|(blank, _)| blank.clone()).collect();
        let is_named = |g: Option<&str>| g.is_some_and(|g| named.contains(g));
        let named: Vec<bool> = graphs.iter().map(is_named).collect();
        self.merge = (named.contains(&true) || !shared.is_empty()).then(|| Merge {
            named,
            shared,
            renamed: HashMap::new(),
            merged: HashMap::new(),
            sources: HashMap::new(),
        });
    }

    /// What the term `t` of the graph at position `i` is in the merge.
    fn merged_term(&mut self, t: Tid, i: usize) -> Result<Tid> {
        let id = self.id(t);
        if !(id.starts_with("_:") || id.starts_with("<<(")) {
            return Ok(t);
        }
        let merge = self.merge.as_ref().expect("a merge");
        if let Some(&m) = merge.merged.get(&(i, t)) {
            return Ok(m);
        }
        let term = self.term(t)?;
        let term = self.rename_blanks(&term, i);
        let m = self.intern(&term);
        let merge = self.merge.as_mut().expect("a merge");
        merge.merged.insert((i, t), m);
        if m != t {
            merge.sources.insert(m, (i, t));
        }
        Ok(m)
    }

    /// The term of the graph at position `i` that `t` is in the merge, if it can be one.
    fn source_term(&mut self, t: Tid, i: usize) -> Result<Option<Tid>> {
        let merge = self.merge.as_ref().expect("a merge");
        if let Some(&(graph, source)) = merge.sources.get(&t) {
            return Ok((graph == i).then_some(source));
        }
        let mut source = t;
        if self.id(t).starts_with("<<(") {
            // The query may have put it together from terms of the merge.
            let term = self.term(t)?;
            match self.restore_blanks(&term, i)? {
                Some(term) => source = self.intern(&term),
                None => return Ok(None),
            }
        }
        Ok((self.merged_term(source, i)? == t).then_some(source))
    }

    /// The inverse of [`Store::rename_blanks`]: `t` with the labels of the graph at position `i`,
    /// `None` if it has a renamed blank node of another graph.
    fn restore_blanks(&mut self, t: &Term, i: usize) -> Result<Option<Term>> {
        Ok(match t {
            Term::BlankNode(_) => {
                let id = self.intern(t);
                let merge = self.merge.as_ref().expect("a merge");
                match merge.sources.get(&id) {
                    Some(&(graph, _)) if graph != i => None,
                    Some(&(_, source)) => Some(self.term(source)?),
                    None => Some(t.clone()),
                }
            }
            Term::Triple(t) => {
                let s = self.restore_blanks(t.subject(), i)?;
                let o = self.restore_blanks(t.object(), i)?;
                let p = t.predicate().clone();
                s.zip(o)
                    .map(|(s, o)| Term::from(Triple::unchecked(s, p, o)))
            }
            _ => Some(t.clone()),
        })
    }

    /// `t` with the shared blank nodes of the graph at position `i` renamed: `_:b` to `_:b-2`
    /// for the second graph, and `x` appended while something else has that label.
    fn rename_blanks(&mut self, t: &Term, i: usize) -> Term {
        match t {
            Term::BlankNode(_) => {
                let key = (i, t.to_node_id());
                let merge = self.merge.as_ref().expect("a merge");
                if !merge.named[i] && !merge.shared.contains(&*key.1) {
                    return t.clone();
                }
                if let Some(new) = merge.renamed.get(&key) {
                    return new.clone();
                }
                let mut id = format!("{}-{}", key.1, i + 1);
                while self.uses_label(&id[2..]) {
                    id.push('x');
                }
                let ids = (self.intern_id(&id), self.intern(t));
                let new = Term::blank_unchecked(id[2..].into());
                let merge = self.merge.as_mut().expect("a merge");
                merge.renamed.insert(key, new.clone());
                merge.sources.insert(ids.0, (i, ids.1));
                new
            }
            Term::Triple(t) => Term::from(Triple::unchecked(
                self.rename_blanks(t.subject(), i),
                t.predicate().clone(),
                self.rename_blanks(t.object(), i),
            )),
            _ => t.clone(),
        }
    }

    /// The first part of a scan: the edges that can match.
    fn edges(&self, [s, p, o]: [Option<Tid>; 3], sel: &GraphSel) -> Part {
        let node = |t: Tid, out: bool| {
            let node = t.handle()?;
            let entry = self.src.state.entry(node)?;
            Some(Part::Node(Edges {
                node,
                records: out.then(|| self.src.state.edge_attr_bucket(node).cloned()),
                bucket: if out { &entry.out } else { &entry.inc }.clone(),
                place: Place::default(),
            }))
        };
        let part = match (s, o) {
            (Some(s), Some(o)) => match (s.handle(), o.handle()) {
                (Some(s), Some(o)) => Some(Part::Edge(s, o)),
                _ => None,
            },
            (Some(s), None) => node(s, true),
            (None, Some(o)) => node(o, false),
            (None, None) => Some(Part::Keys(Box::new(Keys::new(self, p, sel)))),
        };
        part.unwrap_or(Part::Edgeless)
    }

    /// The other part of a scan: the annotation triples that can match.
    fn annotation_triples(&self, [s, p, o]: [Option<Tid>; 3]) -> Part {
        // Reifiers are never nodes, and annotation objects are literals or triple terms.
        if !self.annotated || s.is_some_and(|s| s.handle().is_some()) {
            return Part::End;
        }
        if let Some(o) = o {
            let id = self.id(o);
            if !(id.starts_with('"') || id.starts_with("<<(")) {
                return Part::End;
            }
        }
        let index = self.index();
        let ann = &index.annotations;
        let list = |of: &HashMap<Arc<str>, u32>, t: Tid| {
            let list = of.get(self.id(t));
            list.map(|&list| Candidates::Listed { list, at: 0 })
        };
        let candidates = if let Some(s) = s {
            let i = ann.by_label.get(self.id(s));
            i.map(|&i| Candidates::Items {
                items: i..i + 1,
                quad: 0,
            })
        } else if let Some(o) = o {
            list(&ann.by_obj, o)
        } else if let Some(p) = p {
            list(&ann.by_pred, p)
        } else {
            Some(Candidates::Items {
                items: 0..ann.items.len(),
                quad: 0,
            })
        };
        match candidates {
            Some(candidates) => Part::Annotations(index, candidates),
            None => Part::End,
        }
    }

    /// The pairs of several lists, once each, in node ID order.
    fn merged_pairs(&self, lists: &[&Arc<Pairs>]) -> Pairs {
        let mut pairs: Pairs = lists.iter().flat_map(|list| list.iter().copied()).collect();
        poll_by(pairs.len());
        match self.src.state.ranks(&self.src.lineage.symbols, true) {
            Some(r) => {
                let ranks = |(a, b): (Handle, Handle)| (r[a as usize], r[b as usize]);
                sort_by(&mut pairs, |&x, &y| ranks(x).cmp(&ranks(y)));
            }
            None => {
                let ids = |(a, b)| (self.src.names.get(a), self.src.names.get(b));
                sort_by(&mut pairs, |&x, &y| ids(x).cmp(&ids(y)));
            }
        }
        pairs.dedup();
        pairs
    }

    /// The terms in node ID order.
    pub(crate) fn in_id_order(&self, terms: HashSet<Tid>) -> Vec<Tid> {
        let mut ids: Vec<(Arc<str>, Tid)> = terms
            .iter()
            .inspect(|_| self.tick())
            .map(|&t| (self.id_arc(t), t))
            .collect();
        sort(&mut ids);
        ids.into_iter().map(|(_, t)| t).collect()
    }

    /// Whether `t` is a subject or an object of a triple of the graphs `sel`.
    pub(crate) fn in_graph(&mut self, t: Tid, sel: &GraphSel) -> Result<bool> {
        for pattern in [[Some(t), None, None], [None, None, Some(t)]] {
            if self.scan(pattern, sel).next(self)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The ID of a term if the store or the query already knows it, without adding it.
    pub(crate) fn find_term(&self, id: &str) -> Option<Tid> {
        self.node(id)
            .map(Tid::node)
            .or_else(|| self.lookup_extra(id))
    }

    /// The annotation whose reifier has this label in queries. Only a pattern can have found it, so
    /// there is none if no index was built.
    fn annotation(&self, label: &str) -> Option<&Annotation> {
        let annotations = &self.built()?.annotations;
        let i = annotations.by_label.get(&*format!("_:{label}"))?;
        Some(&annotations.items[*i])
    }

    /// The triple that a reifier annotates which attributes stand for, by its label in queries.
    pub(crate) fn annotated(&self, label: &str) -> Result<Option<Quad>> {
        let Some(a) = self.annotation(label) else {
            return Ok(None);
        };
        let term = |id: &str| Term::from_node_id(id).map_err(not_rdf);
        let reified = a.quads[0].1.as_deref().map(term).transpose()?;
        let Some(Term::Triple(t)) = reified else {
            unreachable!("rdf:reifies relates an annotation to its triple");
        };
        Ok(Some(Quad {
            subject: t.subject().clone(),
            predicate: t.predicate().clone(),
            object: t.object().clone(),
            graph: a.graph.as_deref().map(term).transpose()?,
        }))
    }

    /// Whether a quad is one of an annotation, and `None` if its subject is no reifier that
    /// attributes stand for.
    pub(crate) fn has_annotation(&self, q: &Quad) -> Option<bool> {
        let Term::BlankNode(b) = &q.subject else {
            return None;
        };
        let a = self.annotation(b.label())?;
        let (o, graph) = (
            q.object.to_node_id(),
            q.graph.as_ref().map(Term::to_node_id),
        );
        let same = |(p, x): &(Arc<str>, Option<Arc<str>>)| {
            **p == *q.predicate.as_str() && x.as_deref() == Some(&*o)
        };
        Some(a.graph.as_deref() == graph.as_deref() && a.quads.iter().any(same))
    }

    /// Whether a blank node of the data (a node, inside a triple term or the name of a graph), of the
    /// query or of its parameters has this label.
    pub(crate) fn uses_label(&self, label: &str) -> bool {
        self.reserved.contains(label)
            || self.find_term(&format!("_:{label}")).is_some()
            || self.index().hidden.contains(label)
    }
}

/// The quads that match a pattern, read one after the other (see [`Store::scan`]). It holds no
/// borrow of the store, so whoever reads it can stop at any time or do something else in between.
pub(crate) struct Scan {
    /// The bound positions.
    pattern: [Option<Tid>; 3],
    sel: GraphSel,
    part: Part,
    parallel: Parallel,
}

/// The other matches among the parallel edges between the two nodes that a scan has come to. There can be
/// many, and one that is no triple, so nobody reads them all to find the first.
#[derive(Default)]
struct Parallel {
    /// Those that are read already, the next one at the end.
    more: Vec<[Tid; 3]>,
    rest: Option<Box<Rest>>,
}

/// Parallel edges that are not read yet.
struct Rest {
    ends: [Handle; 2],
    records: Arc<Attrs>,
    /// The first of them.
    key: Arc<str>,
    /// The predicate of the match before it.
    last: Tid,
}

/// Where a scan goes on.
enum Part {
    Shapes(std::ops::Range<usize>),
    /// At the beginning.
    Start,
    /// With one edge.
    Edge(Handle, Handle),
    /// With the other edges of a node.
    Node(Edges),
    /// With the other edges of some keys.
    Keys(Box<Keys>),
    /// After the edges.
    Edgeless,
    /// With the other annotation triples.
    Annotations(Arc<Index>, Candidates),
    /// With the other triples of a merge.
    Merge(Box<Merged>),
    Standing(Box<super::standing::Scan>),
    End,
}

/// The edges that leave a node, or those that arrive at it.
struct Edges {
    node: Handle,
    /// The records of the edges that leave it, `None` for those that arrive.
    records: Option<Option<EdgeAttrBucket>>,
    bucket: Bucket,
    place: Place,
}

/// The edges of some keys, from the index.
struct Keys {
    index: Arc<Index>,
    /// Those of one predicate one after the other, and the first one that is not read yet.
    keys: Vec<Arc<str>>,
    key: usize,
    /// The predicate, if the pattern has one.
    only: Option<Tid>,
    /// The edges that are being read, and their predicate. The first `triples` of them are triples.
    pairs: Arc<Pairs>,
    triples: usize,
    pair: usize,
    predicate: Tid,
}

/// Annotation triples that can match.
enum Candidates {
    /// All quads of these annotations, from a quad of the first one on.
    Items {
        items: std::ops::Range<usize>,
        quad: usize,
    },
    /// Those of a list of the index, from a position on.
    Listed { list: u32, at: usize },
}

/// A merge that renames blank nodes: graph by graph, each triple once.
struct Merged {
    graphs: Graphs,
    /// The graph that comes next.
    graph: usize,
    /// The triples of the graph before it.
    scan: Option<Scan>,
    seen: HashSet<[Tid; 3]>,
}

impl Scan {
    /// The next match, as `[subject, predicate, object]`.
    #[inline]
    pub(crate) fn next(&mut self, store: &mut Store) -> Result<Option<[Tid; 3]>> {
        store.tick();
        // The case that long scans are in. (Only the edges of nodes leave something in `parallel`.)
        if let Part::Keys(keys) = &mut self.part
            && let Some(quad) = keys.next_pair()
        {
            store.matched += 1;
            return Ok(Some(quad));
        }
        self.advance(store)
    }

    fn advance(&mut self, store: &mut Store) -> Result<Option<[Tid; 3]>> {
        if let Some(quad) = self.parallel.more.pop() {
            store.matched += 1;
            return Ok(Some(quad));
        }
        let (p, sel, parallel) = (self.pattern[1], &self.sel, &mut self.parallel);
        if let Some(rest) = parallel.rest.take()
            && let Some(quad) = parallel.go_on(*rest, sel, store)?
        {
            store.matched += 1;
            return Ok(Some(quad));
        }
        loop {
            store.tick();
            let found = match &mut self.part {
                Part::Shapes(range) => {
                    let Some(at) = range.next() else {
                        return Ok(None);
                    };
                    let triple = store.shapes.as_ref().expect("a shapes graph").triple(at);
                    if self
                        .pattern
                        .iter()
                        .zip(&triple)
                        .any(|(t, id)| t.is_some_and(|t| store.id(t) != &**id))
                    {
                        continue;
                    }
                    Some(triple.map(|id| store.intern_id(&id)))
                }
                Part::Node(edges) => match edges.bucket.next(&mut edges.place) {
                    Some(other) => match &edges.records {
                        Some(records) => {
                            let ends = [edges.node, other.node];
                            let records = records.as_ref().and_then(|r| edge_attrs_to(r, ends[1]));
                            parallel.first(ends, records, p, sel, store)?
                        }
                        None => {
                            let ends = [other.node, edges.node];
                            let records = store.src.state.edge_attr_map(ends.into()).cloned();
                            parallel.first(ends, records.as_ref(), p, sel, store)?
                        }
                    },
                    None => {
                        self.part = Part::Edgeless;
                        None
                    }
                },
                Part::Keys(keys) => match keys.next(store, sel)? {
                    None => {
                        self.part = Part::Edgeless;
                        None
                    }
                    found => found,
                },
                Part::Edge(s, o) => {
                    let ends = [*s, *o];
                    self.part = Part::Edgeless;
                    let records = store.src.state.edge_attr_map(ends.into()).cloned();
                    parallel.first(ends, records.as_ref(), p, sel, store)?
                }
                Part::Annotations(index, candidates) => {
                    let found = candidates.next(store, index, self.pattern, sel)?;
                    if found.is_none() {
                        self.part = Part::End;
                    }
                    found
                }
                Part::Merge(merged) => return merged.next(store, self.pattern),
                Part::Standing(scan) => return scan.next(store),
                Part::Start => {
                    self.part = store.edges(self.pattern, sel);
                    None
                }
                Part::Edgeless => {
                    self.part = store.annotation_triples(self.pattern);
                    None
                }
                Part::End => return Ok(None),
            };
            if found.is_some() {
                store.matched += 1;
                return Ok(found);
            }
        }
    }
}

impl Parallel {
    /// How many edges are read at once at first, and how many when that was not enough.
    const FEW: usize = 32;
    const MORE: usize = 256;

    /// The first triple with predicate `p` in the graphs `sel` among the edges `records` between `ends`.
    #[inline]
    fn first(
        &mut self,
        ends: [Handle; 2],
        records: Option<&Arc<Attrs>>,
        p: Option<Tid>,
        sel: &GraphSel,
        store: &mut Store,
    ) -> Result<Option<[Tid; 3]>> {
        let Some(records) = records else {
            return Ok(None);
        };
        let Some(p) = p else {
            return self.read(ends, records, records.keys(), UNBOUND, sel, store);
        };
        // There is no second one: a merge has one triple for the keys of all of its graphs.
        let key = if records.len() <= Parallel::FEW {
            store.find_key(records.keys(), sel, p)
        } else {
            let of_p = with_predicate(records, store.id(p));
            store.find_key(of_p.map(|(key, _)| key), sel, p)
        };
        let Some(key) = key else {
            return Ok(None);
        };
        store.check(ends, key)?;
        Ok(Some([Tid::node(ends[0]), p, Tid::node(ends[1])]))
    }

    /// The first triple among the edges that were left.
    fn go_on(&mut self, rest: Rest, sel: &GraphSel, store: &mut Store) -> Result<Option<[Tid; 3]>> {
        let Rest {
            ends,
            records,
            key,
            last,
        } = rest;
        let keys =
            (records.range::<str, _>((Bound::Included(&*key), Bound::Unbounded))).map(|r| r.0);
        self.read(ends, &records, keys, last, sel, store)
    }

    /// Reads the edges `keys` of `records` up to the first triple in the graphs `sel` whose predicate is not
    /// `last`, that of the match before them, and then some more. An edge that is no triple is an error if
    /// nothing was found before it. Otherwise it is left for the next time.
    fn read<'r>(
        &mut self,
        ends: [Handle; 2],
        records: &Arc<Attrs>,
        keys: impl Iterator<Item = &'r Arc<str>>,
        mut last: Tid,
        sel: &GraphSel,
        store: &mut Store,
    ) -> Result<Option<[Tid; 3]>> {
        let [s, o] = ends.map(Tid::node);
        let most = if last == UNBOUND {
            Parallel::FEW
        } else {
            Parallel::MORE
        };
        let mut found = None;
        for (n, key) in keys.enumerate() {
            store.tick();
            let info = store.key_info(key);
            let fits = info.is_in(key, sel);
            if found.is_some() && (n >= most || fits && info.pred == UNBOUND) {
                self.rest = Some(Box::new(Rest {
                    ends,
                    records: records.clone(),
                    key: key.clone(),
                    last,
                }));
                break;
            }
            if !fits {
                continue;
            }
            let pred = info.predicate(key)?;
            if pred == last {
                continue;
            }
            last = pred;
            if found.is_some() {
                self.more.push([s, pred, o]);
            } else {
                store.check(ends, key)?;
                found = Some([s, pred, o]);
            }
        }
        self.more.reverse();
        Ok(found)
    }
}

impl Keys {
    fn new(store: &Store, p: Option<Tid>, sel: &GraphSel) -> Keys {
        let index = store.index();
        let of_graph =
            |g: Option<Arc<str>>| index.keys_by_graph.get(&g).into_iter().flatten().cloned();
        let keys: Vec<Arc<str>> = match (p, sel) {
            (Some(p), _) => sel.keys(store.id(p)),
            (None, GraphSel::Default) => of_graph(None).collect(),
            (None, GraphSel::Named(g)) => of_graph(Some(g.clone())).collect(),
            (None, GraphSel::Union(gs)) => {
                let mut keys: Vec<Arc<str>> =
                    gs.iter().flat_map(|g| of_graph(g.map(Arc::from))).collect();
                keys.sort_unstable();
                keys.dedup();
                keys
            }
        };
        Keys {
            index,
            keys,
            key: 0,
            only: p,
            pairs: Arc::default(),
            triples: 0,
            pair: 0,
            predicate: UNBOUND,
        }
    }

    /// The next of the triples that are being read.
    #[inline]
    fn next_pair(&mut self) -> Option<[Tid; 3]> {
        if self.pair == self.triples {
            return None;
        }
        let (s, o) = self.pairs[self.pair];
        self.pair += 1;
        Some([Tid::node(s), self.predicate, Tid::node(o)])
    }

    fn next(&mut self, store: &mut Store, sel: &GraphSel) -> Result<Option<[Tid; 3]>> {
        loop {
            if let Some(quad) = self.next_pair() {
                return Ok(Some(quad));
            }
            if let Some(&(s, o)) = self.pairs.get(self.pair) {
                let records = store.src.state.edge_attr_map((s, o));
                let mut read = self.keys[..self.key].iter().rev();
                let key = read.find(|k| records.is_some_and(|r| r.contains_key(*k)));
                store.check([s, o], key.expect("an edge has its key"))?;
            }
            let Some(key) = self.keys.get(self.key) else {
                return Ok(None);
            };
            // The keys of one predicate: several in a merge, where a triple counts once.
            let predicate = split_key(key).0;
            let rest = &self.keys[self.key..];
            let same = rest
                .iter()
                .take_while(|k| sel.is_union() && split_key(k).0 == predicate);
            let keys = &rest[..same.count().max(1)];
            let lists = keys.iter().filter_map(|k| self.index.by_key.get(&**k));
            let mut lists: Vec<&Arc<Pairs>> = lists.collect();
            self.pairs = match lists.pop() {
                Some(only) if lists.is_empty() => only.clone(),
                Some(last) => {
                    lists.push(last);
                    Arc::new(store.merged_pairs(&lists))
                }
                None => Arc::default(),
            };
            self.predicate = match self.only {
                Some(predicate) => predicate,
                None => store.key_info(key).predicate(key)?,
            };
            let index = &self.index;
            self.triples = self.pairs.len();
            if keys.iter().any(|k| index.no_triples.contains(k)) {
                let mut pairs = self.pairs.iter();
                let first = pairs.position(|&(s, o)| !index.fit(s, o));
                self.triples = first.expect("an edge that is no triple");
            }
            self.pair = 0;
            self.key += keys.len();
        }
    }
}

impl Candidates {
    fn next(
        &mut self,
        store: &mut Store,
        index: &Index,
        [s, p, o]: [Option<Tid>; 3],
        sel: &GraphSel,
    ) -> Result<Option<[Tid; 3]>> {
        let ann = &index.annotations;
        loop {
            store.tick();
            let (i, j) = match self {
                Candidates::Items { items, quad } => {
                    let i = items.start;
                    if i == items.end {
                        return Ok(None);
                    }
                    if *quad == ann.items[i].quads.len() {
                        items.start += 1;
                        *quad = 0;
                        continue;
                    }
                    *quad += 1;
                    (i, *quad - 1)
                }
                Candidates::Listed { list, at } => {
                    let Some(&(i, j)) = ann.lists[*list as usize].get(*at) else {
                        return Ok(None);
                    };
                    *at += 1;
                    (i as usize, j as usize)
                }
            };
            let a = &ann.items[i];
            let (pred, obj) = &a.quads[j];
            let differs = |t: Option<Tid>, id: Option<&str>| {
                t.is_some_and(|t| id.is_none_or(|id| store.id(t) != id))
            };
            if !sel.admits(a.graph.as_deref())
                || differs(p, Some(pred))
                || differs(o, obj.as_deref())
            {
                continue;
            }
            let label = a.label.as_ref().map_err(Clone::clone)?;
            let obj = obj.as_ref().expect("an annotation has all its triples");
            let mut term = |t: Option<Tid>, id: &str| t.unwrap_or_else(|| store.intern_id(id));
            return Ok(Some([term(s, label), term(p, pred), term(o, obj)]));
        }
    }
}

impl Merged {
    fn next(&mut self, store: &mut Store, pattern: [Option<Tid>; 3]) -> Result<Option<[Tid; 3]>> {
        loop {
            if let Some(scan) = &mut self.scan {
                let i = self.graph - 1;
                while let Some([s, p, o]) = scan.next(store)? {
                    let t = [store.merged_term(s, i)?, p, store.merged_term(o, i)?];
                    if self.seen.insert(t) {
                        return Ok(Some(t));
                    }
                }
                self.scan = None;
            }
            let i = self.graph;
            let Some(g) = self.graphs.get(i) else {
                return Ok(None);
            };
            self.graph += 1;
            let mut source = |t: Option<Tid>| match t {
                Some(t) => store.source_term(t, i).map(|t| t.map(Some)),
                None => Ok(Some(None)),
            };
            if let (Some(s), Some(o)) = (source(pattern[0])?, source(pattern[2])?) {
                self.scan = Some(store.scan([s, pattern[1], o], &GraphSel::one(g)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A snapshot with parallel edges between two nodes.
    fn parallel(keys: &BTreeSet<String>) -> Snapshot {
        let mut g = Graph::new_multi(true);
        g.add_nodes(["urn:a", "urn:b"]).unwrap();
        for key in keys {
            g.add_parallel_edge("urn:a", "urn:b", Some(key), 1, Vec::<(&str, Value)>::new())
                .unwrap();
        }
        g.commit("")
    }

    /// The quads of a scan and whether it ended with an error, and how many keys it looked at for the
    /// first quad and for all of them.
    fn read(
        s: &Snapshot,
        [subject, p, o]: [Option<&str>; 3],
        sel: &GraphSel,
    ) -> (Vec<String>, bool, [usize; 2]) {
        let mut store = Store::of_snapshot(s);
        let pattern = [subject, p, o].map(|t| t.map(|t| store.intern_id(t)));
        let mut scan = store.scan(pattern, sel);
        let (mut quads, mut looked) = (Vec::new(), 0);
        let failed = loop {
            match scan.next(&mut store) {
                Ok(Some([_, p, _])) => quads.push(store.id(p).to_string()),
                Ok(None) => break false,
                Err(_) => break true,
            }
            if quads.len() == 1 {
                looked = store.keys.len();
            }
        };
        (quads, failed, [looked, store.keys.len()])
    }

    #[test]
    fn the_first_of_many_parallel_edges_costs_as_much_as_the_first_of_few() {
        let keys: BTreeSet<String> = (0..5_000).map(|i| format!("urn:p{i:04}")).collect();
        let s = parallel(&keys);
        let (a, b) = (Some("urn:a"), Some("urn:b"));
        for (s_o, name) in [([a, None], "out"), ([None, b], "in"), ([a, b], "both")] {
            let [subject, o] = s_o;
            let (quads, failed, looked) = read(&s, [subject, None, o], &GraphSel::Default);
            assert!(!failed && quads.iter().eq(&keys), "{name}");
            assert!(looked[0] < 50 && looked[1] == 5_000, "{name}: {looked:?}");
            // One predicate is looked up.
            let one = read(&s, [subject, Some("urn:p4711"), o], &GraphSel::Default);
            assert_eq!(one.0, ["urn:p4711"], "{name}");
            assert!(one.2[1] < 20, "{name}: {:?}", one.2);
        }
    }

    #[test]
    fn parallel_edges_are_read_like_a_list() {
        let mut state = 7u64;
        let mut below = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let graphs = [
            vec![None],
            vec![Some("urn:g")],
            vec![None, Some("urn:g")],
            vec![Some("urn:g"), Some("urn:h"), Some("_:x")],
        ];
        let mut failures = 0;
        for round in 0..400 {
            // Predicates in some of the graphs, and now and then a key that is none.
            let mut keys = BTreeSet::new();
            for i in 0..1 + below(150) {
                for graph in ["", " urn:g", " urn:h", " _:x"] {
                    if below(3) == 0 {
                        keys.insert(format!("urn:p{i:03}{graph}"));
                    }
                }
            }
            if below(2) == 0 {
                let odd = [
                    "urn:p05 bad",
                    "urn:p09 ",
                    "v",
                    "urn:p00{",
                    "urn:p05{",
                    "urn:p02{ urn:g",
                ];
                keys.insert(odd[below(6)].to_string());
            }
            let s = parallel(&keys);
            let sel = Graphs::union(graphs[below(4)].clone()).unwrap();
            let given = (below(3) == 0).then(|| format!("urn:p{:03}", below(150)));
            // The first edge of a predicate in one of the graphs is its triple.
            let (mut expected, mut fails): (Vec<&str>, bool) = (Vec::new(), false);
            for key in &keys {
                let (p, graph) = split_key(key);
                if !sel.contains(graph) || given.as_ref().is_some_and(|given| given != p) {
                    continue;
                }
                fails = p == "v" || p.ends_with('{');
                if fails {
                    break;
                }
                if expected.last() != Some(&p) {
                    expected.push(p);
                }
            }
            for (subject, o) in [("urn:a", ""), ("", "urn:b"), ("urn:a", "urn:b")] {
                let [subject, o] = [subject, o].map(|t| (!t.is_empty()).then_some(t));
                let pattern = [subject, given.as_deref(), o];
                let (quads, failed, _) = read(&s, pattern, &GraphSel::of(&sel));
                assert_eq!(
                    quads, expected,
                    "round {round}: {pattern:?} {sel:?} {keys:?}"
                );
                assert_eq!(failed, fails, "round {round}: {pattern:?} {sel:?} {keys:?}");
            }
            failures += usize::from(fails);
        }
        assert!(failures > 20, "{failures}");
    }
}
