//! Writing the change of an operation into the workspace.
//!
//! Most quads are one parallel edge each, and deleting or inserting one changes that edge only. Two
//! parts of the RDF mapping depend on more than one quad:
//!
//! * the label of a blank node is derived from its component: the quads it occurs in, and those
//!   of the blank nodes that these quads connect it to (`rdf::dataset::stable_labels`);
//! * whether the triples of a reifier become the attributes of an edge depends on all triples of
//!   the reifier, on the triple it annotates and on its other reifiers (`rdf::mapping::fold`).
//!
//! So [`change`] reads the components and annotations that the changed quads concern (a
//! [`Region`]), changes their quads, and labels and folds them with the code that loading a
//! document uses. The workspace then holds what loading the resulting dataset would give, and the
//! cost depends on the region, not on the size of the workspace. (Finding all quads of a blank node
//! takes an index, [`Places`], which the first such update of a workspace has to build.)
//!
//! A workspace can hold what RDF does not see: weights, attributes of nodes, nodes without triples,
//! edges whose key is no predicate. All of it stays as it is. No dataset gives such a component, so
//! its blank nodes keep the labels they have, and only new ones get one. A reifier with such data
//! stays a node.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use super::places::Places;
use super::store::{Source, Store, is_new};
use crate::attrs::{Attrs, Value};
use crate::cancel::{poll, poll_by, sort};
use crate::error::{Error, Result};
use crate::graph::Graph;
use crate::multi::{decode_record, record};
use crate::rdf::dataset::{
    Component, Labelled, components, parse_stable_label, quad_labels, stable_label,
};
use crate::rdf::mapping::{content_unless, edge_key, plain_record, reifier, split_key};
use crate::rdf::{Dataset, Iri, Quad, RDF_REIFIES, Term, Triple, default_work_limit, iri};
use crate::symbols::Handle;

/// A parallel edge: the node IDs of its subject and its object, and its key.
type Edge = (Arc<str>, Arc<str>, Arc<str>);

/// The parallel edges to write, with their records, or `None` for those to remove.
type Edits = Vec<(Edge, Option<Value>)>;

/// The label of a blank node that the workspace does not have yet. Labels of the data have no space, so
/// no term can be mistaken for it; [`change`] gives it one of theirs. A node that is no term can have any
/// ID, also this one, so nobody may look for a new blank node in the workspace (see [`is_new`]).
pub(super) fn new_label(kind: &str, n: u64) -> Arc<str> {
    format!("{kind} {n}").into()
}

/// Adds a document to the dataset that `g` holds: the RDF merge of the two, in which the blank nodes
/// of the document are new ones. All or nothing.
pub(crate) fn append(g: &mut Graph, document: &Dataset, work_limit: Option<u64>) -> Result<()> {
    let mut new = |label: &Arc<str>| Term::blank_unchecked(format!("new {label}").into());
    let quads = document.quads().iter().inspect(|_| poll());
    let quads = quads.map(|q| replace_blanks(q, &mut new));
    let quads: Vec<Quad> = quads.collect();
    g.transaction(|g| {
        let store = Store::of_graph(g);
        change(g, &store, &[], &quads, work_limit, &mut HashMap::new()).map(drop)
    })
}

/// Deletes quads from the dataset that `g` holds, then inserts quads, and says how many it deleted
/// and inserted that way. Neither list has duplicates. The quads were made with `store`, which reads
/// `g` as it still is: a blank node that `store` does not know is a new one. `work_limit` bounds the
/// labelling of the blank nodes concerned; without one it is the limit of loading the dataset.
pub(super) fn change(
    g: &mut Graph,
    store: &Store,
    deleted: &[Quad],
    inserted: &[Quad],
    work_limit: Option<u64>,
    parameters: &mut HashMap<Arc<str>, Arc<str>>,
) -> Result<(usize, usize)> {
    let mut counts = (0, 0);
    let kept: HashSet<&Quad> = inserted.iter().collect();
    let mut plain: Vec<(&Quad, bool, Edge)> = Vec::new();
    let mut concerned: Vec<(&Quad, bool)> = Vec::new();
    let deleted = deleted.iter().filter(|q| !kept.contains(q));
    let changes = deleted.map(|q| (q, false));
    for (q, there) in changes.chain(inserted.iter().map(|q| (q, true))) {
        poll_by(4);
        let mut labels = Vec::new();
        quad_labels(q, &mut labels);
        let new = labels.iter().any(|label| is_new(label));
        let edge = edge_of(q);
        let rec = if new {
            None
        } else {
            store.src.record(&edge.0, &edge.1, &edge.2)
        };
        let known = if new { None } else { store.has_annotation(q) };
        if known.unwrap_or(rec.is_some()) == there {
            continue;
        }
        if there {
            counts.1 += 1;
        } else {
            counts.0 += 1;
        }
        // Most quads are one parallel edge and nothing else depends on them: they have no blank
        // node, and nothing in the workspace annotates their triple.
        let attributes = rec.and_then(decode_record).map(|(_, attrs)| attrs);
        if labels.is_empty()
            && attributes.is_none_or(|attrs| attrs.is_empty())
            && store.src.find(&triple_term(q)).is_none()
        {
            plain.push((q, there, edge));
        } else {
            concerned.push((q, there));
        }
    }

    let mut edits = Edits::new();
    let mut places = None;
    if !concerned.is_empty() {
        let places = places.insert(Places::of(&store.src));
        let mut region = Region::new(store, places, work_limit);
        for (q, _) in &concerned {
            poll_by(4);
            region.concern(q)?;
        }
        region.read_blanks();
        // A new reifier may annotate one of the plain ones.
        let (inside, outside): (Vec<_>, Vec<_>) = plain
            .into_iter()
            .partition(|(q, ..)| region.annotated.contains(*q));
        concerned.extend(inside.into_iter().map(|(q, there, _)| (q, there)));
        plain = outside;
        edits = region.edits(concerned, parameters)?;
    }
    let plain = plain.into_iter();
    edits.extend(plain.map(|(_, there, edge)| (edge, there.then(plain_record))));
    write(g, edits)?;
    if let Some(mut places) = places {
        places.move_to(&Source::of_graph(g));
        g.state.places = Some(Arc::new(places));
    }
    Ok(counts)
}

fn graph_id(q: &Quad) -> Option<String> {
    q.graph.as_ref().map(Term::to_node_id)
}

/// The parallel edge that holds a quad.
fn edge_of(q: &Quad) -> Edge {
    let key = edge_key(q.predicate.as_str(), graph_id(q).as_deref());
    (
        q.subject.to_node_id().into(),
        q.object.to_node_id().into(),
        key.into(),
    )
}

/// The node ID of the triple term of a quad.
fn triple_term(q: &Quad) -> String {
    let (s, p, o) = (q.subject.clone(), q.predicate.clone(), q.object.clone());
    Term::from(Triple::unchecked(s, p, o)).to_node_id()
}

/// `q` with every blank node, also inside triple terms, replaced by what `f` makes of its label.
pub(super) fn replace_blanks(q: &Quad, f: &mut dyn FnMut(&Arc<str>) -> Term) -> Quad {
    let mut term = |t| map_blanks(t, f);
    Quad {
        subject: term(&q.subject),
        predicate: q.predicate.clone(),
        object: term(&q.object),
        graph: q.graph.as_ref().map(term),
    }
}

/// `t` with every blank node, also inside a triple term, replaced by what `f` makes of its label.
pub(super) fn map_blanks(t: &Term, f: &mut dyn FnMut(&Arc<str>) -> Term) -> Term {
    match t {
        Term::BlankNode(b) => f(b.label_arc()),
        Term::Triple(t) => Term::from(Triple::unchecked(
            map_blanks(t.subject(), f),
            t.predicate().clone(),
            map_blanks(t.object(), f),
        )),
        _ => t.clone(),
    }
}

/// A parallel edge of the workspace that is a triple.
struct Old {
    edge: Edge,
    quad: Quad,
    weight: u64,
    /// Why its attributes are no annotation, if they are none.
    foreign: Option<String>,
}

/// What decides about the labels and the annotations of changed quads: all quads of the blank nodes
/// it has, and all reifiers of the triples that one of them annotates.
struct Region<'a> {
    store: &'a Store,
    places: &'a Places,
    work_limit: Option<u64>,
    edges: Vec<Old>,
    /// Where in `edges` a parallel edge is that was read, or `None` if it is no triple.
    read: HashMap<(Handle, Handle, Arc<str>), Option<usize>>,
    terms: HashMap<Handle, Option<Term>>,
    /// The quads of `edges` that nobody took yet, with those that attributes stand for.
    quads: HashSet<Quad>,
    /// The labels of blank nodes of the workspace, and those whose quads are still to be read.
    blanks: HashSet<Arc<str>>,
    queue: Vec<Arc<str>>,
    /// Those of `blanks` with something that RDF does not see.
    carriers: HashSet<Arc<str>>,
    /// The triples that a reifier may annotate, asserted or not.
    annotated: HashSet<Quad>,
    /// The labels here of the reifiers that attributes stand for, by their labels in `store`.
    reifiers: HashMap<Arc<str>, Arc<str>>,
}

impl<'a> Region<'a> {
    fn new(store: &'a Store, places: &'a Places, work_limit: Option<u64>) -> Region<'a> {
        Region {
            store,
            places,
            work_limit,
            edges: Vec::new(),
            read: HashMap::new(),
            terms: HashMap::new(),
            quads: HashSet::new(),
            blanks: HashSet::new(),
            queue: Vec::new(),
            carriers: HashSet::new(),
            annotated: HashSet::new(),
            reifiers: HashMap::new(),
        }
    }

    /// Adds what a changed quad concerns.
    fn concern(&mut self, q: &Quad) -> Result<()> {
        let src = &self.store.src;
        let mut labels = Vec::new();
        quad_labels(q, &mut labels);
        for label in labels {
            if is_new(label) || self.reifiers.contains_key(label) {
                continue;
            }
            if let Some(q) = self.store.annotated(label)? {
                let (s, o, key) = edge_of(&q);
                self.annotate(q);
                let ends = src.find(&s).zip(src.find(&o));
                let i = ends.and_then(|(s, o)| *self.read.get(&(s, o, key))?);
                let own = reifier_label(i.expect("an annotated triple is asserted"));
                self.reifiers.insert(label.clone(), own);
            }
        }
        self.annotate(q.clone());
        self.follow(q);
        Ok(())
    }

    /// Adds a triple that a reifier may annotate: its parallel edge, if it is asserted, and the
    /// reifiers that the workspace has for it in this graph. (It has none for one with a new blank node.)
    fn annotate(&mut self, q: Quad) {
        let mut labels = Vec::new();
        quad_labels(&q, &mut labels);
        if labels.iter().any(|label| is_new(label)) {
            return;
        }
        let src = &self.store.src;
        let (term, key) = (
            triple_term(&q),
            edge_key(RDF_REIFIES, graph_id(&q).as_deref()),
        );
        let (s, o, own) = edge_of(&q);
        if !self.annotated.insert(q) {
            return;
        }
        if let (Some(s), Some(o)) = (src.find(&s), src.find(&o))
            && let Some(rec) = src.state.edge_attr_map((s, o)).and_then(|r| r.get(&*own))
        {
            self.read_edge(s, o, &own, rec);
        }
        let Some(t) = src.find(&term) else {
            return;
        };
        for a in src.state.inc(t) {
            poll();
            let records = src.state.edge_attr_map((a.node, t));
            if let Some(label) = src.names.get(a.node).strip_prefix("_:")
                && records.is_some_and(|r| r.contains_key(&*key))
            {
                self.reach(label);
            }
        }
    }

    /// Adds the blank nodes of a quad and the triple that it annotates.
    fn follow(&mut self, q: &Quad) {
        let mut labels = Vec::new();
        quad_labels(q, &mut labels);
        for label in labels {
            self.reach(label);
        }
        if let (Term::BlankNode(_), RDF_REIFIES, Term::Triple(t)) =
            (&q.subject, q.predicate.as_str(), &q.object)
        {
            self.annotate(Quad {
                subject: t.subject().clone(),
                predicate: t.predicate().clone(),
                object: t.object().clone(),
                graph: q.graph.clone(),
            });
        }
    }

    /// Adds a blank node, if the workspace has it.
    fn reach(&mut self, label: &str) {
        if !is_new(label) && !self.blanks.contains(label) && self.exists(label) {
            self.blanks.insert(label.into());
            self.queue.push(label.into());
        }
    }

    /// Whether the workspace has a blank node with this label.
    fn exists(&self, label: &str) -> bool {
        let src = &self.store.src;
        src.find(&format!("_:{label}")).is_some() || self.places.contains(src, label)
    }

    /// Reads all quads of the blank nodes that were reached, and of those they lead to.
    fn read_blanks(&mut self) {
        let (src, places) = (&self.store.src, self.places);
        while let Some(label) = self.queue.pop() {
            poll();
            let id = format!("_:{label}");
            let mut carries = false;
            for h in src.find(&id).into_iter().chain(places.terms(src, &label)) {
                let (out, inc) = (src.state.out(h), src.state.inc(h));
                carries |= src.state.node_attr_map(h).is_some();
                carries |= out.is_empty() && inc.is_empty();
                for a in out {
                    carries |= !self.read_edges(h, a.node, |_| true);
                }
                for a in inc {
                    carries |= !self.read_edges(a.node, h, |_| true);
                }
            }
            for (s, o) in places.edges(src, &label) {
                carries |= !self.read_edges(s, o, |key| split_key(key).1 == Some(&id));
            }
            if carries {
                self.carriers.insert(label);
            }
        }
    }

    /// Reads the parallel edges between two nodes whose keys `wanted` admits. `false` if one of
    /// them is no triple.
    fn read_edges(&mut self, s: Handle, o: Handle, wanted: impl Fn(&str) -> bool) -> bool {
        let records = self.store.src.state.edge_attr_map((s, o));
        let mut triples = true;
        for (key, rec) in records.into_iter().flat_map(|r| r.iter()) {
            if wanted(key) {
                triples &= self.read_edge(s, o, key, rec);
            }
        }
        triples
    }

    /// Reads a parallel edge, its annotation and what its quad leads to. `false` if it is no triple.
    fn read_edge(&mut self, s: Handle, o: Handle, key: &Arc<str>, rec: &Value) -> bool {
        poll_by(4);
        let id = (s, o, key.clone());
        if let Some(known) = self.read.get(&id) {
            return known.is_some();
        }
        let Some(quad) = self.quad(s, o, key) else {
            self.read.insert(id, None);
            return false;
        };
        let i = self.edges.len();
        self.read.insert(id, Some(i));
        let (weight, attrs) = decode_record(rec).expect("multigraph attributes are records");
        let mut foreign = None;
        if !attrs.is_empty() {
            match reifier(&quad, &attrs, |_| false) {
                Ok((_, triples)) => {
                    let subject = Term::blank_unchecked(reifier_label(i));
                    let quads = triples.into_iter().map(|(predicate, object)| Quad {
                        subject: subject.clone(),
                        predicate,
                        object,
                        graph: quad.graph.clone(),
                    });
                    self.quads.extend(quads);
                }
                Err(why) => foreign = Some(why),
            }
        }
        self.quads.insert(quad.clone());
        self.edges.push(Old {
            edge: edge_of(&quad),
            quad: quad.clone(),
            weight,
            foreign,
        });
        self.follow(&quad);
        true
    }

    /// The quad that a parallel edge holds, if it is one.
    fn quad(&mut self, s: Handle, o: Handle, key: &str) -> Option<Quad> {
        let (predicate, graph) = split_key(key);
        if !iri::is_absolute(predicate) {
            return None;
        }
        let graph = match graph {
            Some(id) => Some(Term::from_node_id(id).ok().filter(Term::is_resource)?),
            None => None,
        };
        let names = &self.store.src.names;
        let mut term = |h: Handle| -> Option<Term> {
            let known = self.terms.entry(h);
            known
                .or_insert_with(|| Term::from_node_id(names.get(h)).ok())
                .clone()
        };
        Some(Quad {
            subject: term(s).filter(Term::is_resource)?,
            predicate: Iri::unchecked(predicate.into()),
            object: term(o)?,
            graph,
        })
    }

    /// Changes quads of the region (`true`: the quad is added) and gives the parallel edges that
    /// differ then.
    fn edits(
        mut self,
        changes: Vec<(&Quad, bool)>,
        parameters: &mut HashMap<Arc<str>, Arc<str>>,
    ) -> Result<Edits> {
        let mut quads = std::mem::take(&mut self.quads);
        for (q, there) in changes {
            poll();
            let q = replace_blanks(q, &mut |label| {
                Term::blank_unchecked(self.reifiers.get(label).unwrap_or(label).clone())
            });
            if there {
                quads.insert(q);
            } else {
                let had = quads.remove(&q);
                debug_assert!(had, "the region has every quad it concerns: {q:?}");
            }
        }
        for e in &self.edges {
            if let Some(why) = &e.foreign
                && !quads.contains(&e.quad)
            {
                return Err(Error::InvalidArgument(format!(
                    "a deleted triple leaves its annotation behind as triples, but {why}"
                )));
            }
        }
        let names = self.labels(&mut quads, parameters)?;
        let kept: Vec<&Old> = self
            .edges
            .iter()
            .filter(|e| quads.contains(&e.quad))
            .collect();
        let mut quads: Vec<Quad> = quads
            .iter()
            .map(|q| {
                poll();
                replace_blanks(q, &mut |label| {
                    Term::blank_unchecked(names.get(label).unwrap_or(label).clone())
                })
            })
            .collect();
        sort(&mut quads);
        // Attributes have no room for what a reifier or its triples have beside RDF, nor for a second
        // annotation of the triple.
        let heavy = kept.iter().filter(|e| e.weight != 1);
        let foreign = kept.iter().filter(|e| e.foreign.is_some());
        let more = heavy.clone().chain(foreign.clone());
        let more: HashSet<&Term> = more.map(|e| &e.quad.subject).collect();
        let taken: HashSet<&Quad> = foreign.clone().map(|e| &e.quad).collect();
        let new = content_unless(&Labelled::as_they_are(&quads), |reifier, triple| {
            more.contains(reifier)
                || taken.contains(triple)
                || matches!(reifier, Term::BlankNode(b) if self.carriers.contains(b.label()))
        });

        // Triples with a weight or with other attributes have the labels they had.
        let weights: HashMap<&Edge, u64> = heavy.map(|e| (&e.edge, e.weight)).collect();
        let foreign: HashSet<&Edge> = foreign.map(|e| &e.edge).collect();
        let mut held: HashSet<Edge> = HashSet::new();
        let mut edits = Edits::new();
        for e in &new.edges {
            poll();
            let (s, o) = (&new.nodes[e.u as usize], &new.nodes[e.v as usize]);
            for (key, rec) in e.attrs.iter().flat_map(|records| records.iter()) {
                let old = self.store.src.record(s, o, key);
                let edge = (s.clone(), o.clone(), key.clone());
                let mut rec = rec.clone();
                if let Some(&weight) = weights.get(&edge) {
                    rec = record(weight, decode_record(&rec).expect("a record").1);
                }
                if old != Some(&rec) && !foreign.contains(&edge) {
                    edits.push((edge.clone(), Some(rec)));
                }
                held.insert(edge);
            }
        }
        let gone = self.edges.iter().filter(|e| !held.contains(&e.edge));
        edits.extend(gone.map(|e| (e.edge.clone(), None)));
        Ok(edits)
    }

    /// The labels that change: every blank node of `quads` gets the one that loading the dataset
    /// would give it, unless its component has something that RDF does not see. If numbers of copies
    /// of a component are free then, this adds the last copies to `quads`, which take them.
    fn labels(
        &mut self,
        quads: &mut HashSet<Quad>,
        parameters: &mut HashMap<Arc<str>, Arc<str>>,
    ) -> Result<HashMap<Arc<str>, Arc<str>>> {
        let fixed = self.fixed(quads);
        let mut free: HashSet<Arc<str>> = self
            .blanks
            .iter()
            .filter(|label| !fixed.contains(*label))
            .cloned()
            .collect();
        let mut families: BTreeMap<String, Family> = BTreeMap::new();
        for label in &free {
            if let Some((key, copy, _)) = parse_stable_label(label) {
                families.entry(key.into()).or_default().free.insert(copy);
            }
        }
        for c in self.components(quads, &fixed)? {
            let family = families.entry(c.key().into()).or_default();
            family.components.push(c);
        }
        for (key, family) in &mut families {
            poll();
            // A blank node that keeps its label keeps the number.
            family.free.retain(|&copy| {
                let members = self.places.members(key, copy);
                !members.is_empty() && members.iter().all(|label| free.contains(label))
            });
            family.copies = self.places.copies(key);
            family.rest = family.copies.clone();
            let there: usize = family.copies.iter().map(Range::len).sum();
            family.end = there - family.free.len() + family.components.len();
        }
        self.close(&mut families, &mut free, quads)?;

        let mut names = HashMap::new();
        for (key, family) in &families {
            poll();
            let mut numbers = family.numbers();
            for c in &family.components {
                poll_by(4);
                let label = |copy: usize, n: usize| -> Arc<str> {
                    stable_label(key, copy, end(c, n)).into()
                };
                let unused = |label: &Arc<str>| free.contains(label) || !self.exists(label);
                let copy = numbers
                    .find(|&copy| c.nodes.iter().all(|(_, n)| unused(&label(copy, *n))))
                    .expect("there is always another number");
                names.extend(
                    c.nodes
                        .iter()
                        .map(|(old, n)| (old.clone(), label(copy, *n))),
                );
            }
        }
        for (original, label) in parameters {
            let old = self.reifiers.get(label).unwrap_or(label);
            if let Some(new) = names.get(old) {
                *label = new.clone();
            } else if free.contains(old) {
                // Gone from the workspace: an equal copy can take its label, not its identity.
                *label = format!("parameter {original}").into();
            }
        }
        Ok(names)
    }

    /// Takes the copies of each family that have a number from `end` on out of the workspace, to give them
    /// one of those that are free before it. A copy that has to keep its label leaves one number less to
    /// fill, so another one may have to move instead. Each round reads as many more as had to stay so far:
    /// this takes few rounds, but reads all copies if all of them have to stay.
    fn close(
        &mut self,
        families: &mut BTreeMap<String, Family>,
        free: &mut HashSet<Arc<str>>,
        quads: &mut HashSet<Quad>,
    ) -> Result<()> {
        // What was read on the way, by the labels of the blank nodes.
        let mut read: Vec<Option<Component>> = Vec::new();
        let mut places: HashMap<Arc<str>, usize> = HashMap::new();
        loop {
            let mut last: Vec<(String, usize, Arc<str>)> = Vec::new();
            for (key, family) in &mut *families {
                let mut from = family.end;
                while let Some(copy) = family.last(from) {
                    poll();
                    let member = self.places.members(key, copy).swap_remove(0);
                    self.reach(&member);
                    last.push((key.clone(), copy, member));
                    from = family.end.saturating_sub(family.stay);
                }
            }
            if last.is_empty() {
                return Ok(());
            }
            self.read_blanks();
            let more = std::mem::take(&mut self.quads);
            for c in self.components(&more, &self.fixed(&more))? {
                places.extend(c.nodes.iter().map(|(label, _)| (label.clone(), read.len())));
                read.push(Some(c));
            }
            quads.extend(more);
            for (key, copy, member) in last {
                let family = families.get_mut(&key).expect("the family of a copy");
                if copy < family.end {
                    continue;
                }
                // A component that was edited by hand can have a label that is not its own.
                let c = places
                    .get(&member)
                    .and_then(|&i| read[i].take_if(|c| c.key() == key));
                if let Some(c) = c {
                    family.free.insert(copy);
                    free.extend(c.nodes.iter().map(|(label, _)| label.clone()));
                    family.components.push(c);
                } else {
                    family.stay += 1;
                    family.end -= 1;
                }
            }
        }
    }

    /// The blank nodes of the workspace that keep their labels: a blank node or a quad of their
    /// component has something that RDF does not see.
    fn fixed(&self, quads: &HashSet<Quad>) -> HashSet<Arc<str>> {
        let mut queue: Vec<&Arc<str>> = self.carriers.iter().collect();
        for e in &self.edges {
            if (e.weight != 1 || e.foreign.is_some()) && quads.contains(&e.quad) {
                quad_labels(&e.quad, &mut queue);
            }
        }
        let mut found: HashSet<&Arc<str>> = HashSet::new();
        if queue.is_empty() {
            return HashSet::new();
        }
        let mut occurrences: HashMap<&Arc<str>, Vec<&Quad>> = HashMap::new();
        for q in quads {
            poll();
            let mut labels = Vec::new();
            quad_labels(q, &mut labels);
            for label in labels {
                occurrences.entry(label).or_default().push(q);
            }
        }
        while let Some(label) = queue.pop() {
            poll();
            if found.insert(label) {
                for q in occurrences.remove(label).unwrap_or_default() {
                    quad_labels(q, &mut queue);
                }
            }
        }
        found.retain(|label| self.blanks.contains(*label));
        found.into_iter().cloned().collect()
    }

    /// The components of `quads`, for which the blank nodes `fixed` are constants.
    fn components(
        &self,
        quads: &HashSet<Quad>,
        fixed: &HashSet<Arc<str>>,
    ) -> Result<Vec<Component>> {
        let mut open: Vec<Quad> = Vec::new();
        for q in quads {
            poll();
            let mut labels = Vec::new();
            quad_labels(q, &mut labels);
            if labels.iter().any(|label| !fixed.contains(*label)) {
                open.push(replace_blanks(q, &mut |label| {
                    if fixed.contains(label) {
                        // No IRI starts like this.
                        Term::iri_unchecked(format!("_:{label}").into())
                    } else {
                        Term::blank_unchecked(label.clone())
                    }
                }));
            }
        }
        sort(&mut open);
        let open: Vec<&Quad> = open.iter().collect();
        match components(&open, self.work_limit) {
            // The limit of loading a dataset grows with all of its blank nodes.
            Err(Error::LimitExceeded(_)) if self.work_limit.is_none() => {
                components(&open, Some(default_work_limit(self.blank_nodes())))
            }
            done => done,
        }
    }

    /// How many blank nodes the dataset of the workspace has, those included that attributes stand
    /// for. Every place of one in a triple term or as the name of a graph counts as another one.
    fn blank_nodes(&self) -> usize {
        let src = &self.store.src;
        let mut n = self.places.len();
        src.state.nodes.for_each(|h, _| {
            n += usize::from(src.names.get(h as Handle).starts_with("_:"));
        });
        src.state.edge_attrs.for_each(|_, bucket| {
            for (_, records) in bucket.iter().flat_map(|b| b.iter()) {
                let attrs = records.values().filter_map(decode_record);
                n += attrs.filter(|(_, attrs)| !attrs.is_empty()).count();
            }
        });
        n
    }
}

/// The components of a region that have the same hash, and so labels that differ in the number of
/// the copy only.
#[derive(Default)]
struct Family {
    /// Numbers of copies that the workspace has and that lose their labels.
    free: BTreeSet<usize>,
    components: Vec<Component>,
    /// The numbers of all copies that the workspace has, and those that nobody looked at yet. A merge or
    /// an edit by hand can leave holes in them.
    copies: Vec<Range<usize>>,
    rest: Vec<Range<usize>>,
    /// Where the numbers end if no hole is left, except for the copies after it that have to stay.
    end: usize,
    /// How many of those there are.
    stay: usize,
}

impl Family {
    /// The last of the copies that nobody looked at yet, if its number is not less than `from`.
    fn last(&mut self, from: usize) -> Option<usize> {
        while let Some(run) = self.rest.last_mut() {
            if run.end <= from {
                return None;
            }
            match run.next_back() {
                Some(copy) if self.free.contains(&copy) => {}
                Some(copy) => return Some(copy),
                None => drop(self.rest.pop()),
            }
        }
        None
    }

    /// The numbers that no copy has or that are free, in ascending order.
    fn numbers(&self) -> impl Iterator<Item = usize> {
        let ends = self.copies.iter().map(|run| run.end);
        let starts = self.copies.iter().map(|run| run.start);
        let holes = std::iter::once(0)
            .chain(ends)
            .zip(starts.chain([usize::MAX]));
        let mut holes = holes.flat_map(|(from, to)| from..to).peekable();
        let mut free = self.free.iter().copied().peekable();
        std::iter::from_fn(move || match (free.peek(), holes.peek()) {
            (Some(a), Some(b)) if a < b => free.next(),
            _ => holes.next(),
        })
    }
}

/// What the label of the blank node with the canonical number `n` of a component ends with.
fn end(c: &Component, n: usize) -> Option<usize> {
    (c.nodes.len() > 1).then_some(n)
}

/// The label in a region of the reifier that the attributes of its edge number `i` stand for.
fn reifier_label(i: usize) -> Arc<str> {
    new_label("reifier", i as u64)
}

/// Writes parallel edges, and what follows from them: the edge between two nodes has the smallest
/// weight of its parallel edges, a node comes with its first triple, and it goes with its last one
/// unless it has attributes.
fn write(g: &mut Graph, edits: Edits) -> Result<()> {
    if edits.is_empty() {
        return Ok(());
    }
    // By pair of nodes, in the order of their first edits.
    let mut index: HashMap<(Arc<str>, Arc<str>), usize> = HashMap::new();
    type Records = BTreeMap<Arc<str>, Option<Value>>;
    let mut pairs: Vec<(Arc<str>, Arc<str>, Records)> = Vec::new();
    for ((s, o, key), rec) in edits {
        poll();
        let i = *index.entry((s.clone(), o.clone())).or_insert_with(|| {
            pairs.push((s, o, Records::new()));
            pairs.len() - 1
        });
        pairs[i].2.insert(key, rec);
    }
    let weight = |rec: &Value| decode_record(rec).expect("a record").0;
    let empty = Attrs::new();
    // New edges with the nodes at their ends, and which of these are new.
    let mut edges: Vec<(&str, &str, u64)> = Vec::new();
    let mut joined: HashSet<&str> = HashSet::new();
    let mut nodes: Vec<&str> = Vec::new();
    // Edges that go, and how many of them each node loses.
    let mut gone: Vec<(&str, &str)> = Vec::new();
    let mut lost: HashMap<&str, usize> = HashMap::new();
    // Changes of edges that stay, and all new records.
    let mut weights: Vec<(&str, &str, u64)> = Vec::new();
    let mut removed: Vec<(&str, &str, Arc<str>)> = Vec::new();
    let mut set: Vec<(&str, &str, Arc<str>, Value)> = Vec::new();
    for (s, o, records) in &pairs {
        poll_by(1 + records.len());
        let (s, o) = (&**s, &**o);
        let ends = g.find(s).zip(g.find(o));
        let old = ends.and_then(|e| g.state.edge_attr_map(e));
        let stay = old.map_or(&empty, |r| &**r).iter();
        let stay = stay.filter(|(key, _)| !records.contains_key(*key));
        let new = records.values().flatten();
        let least = stay.map(|(_, rec)| rec).chain(new).map(weight).min();
        match (old, least) {
            (None, None) => {}
            (Some(_), None) => {
                gone.push((s, o));
                for n in [s, o] {
                    *lost.entry(n).or_default() += 1;
                }
            }
            (None, Some(w)) => {
                let new = [s, o].into_iter().filter(|n| joined.insert(n));
                nodes.extend(new.filter(|n| !g.has_node(n)));
                edges.push((s, o, w));
            }
            (Some(old), Some(w)) => {
                if w != g.weight(s, o)? {
                    weights.push((s, o, w));
                }
                let without = records.iter().filter(|(_, rec)| rec.is_none());
                let without = without.filter(|(key, _)| old.contains_key(*key));
                removed.extend(without.map(|(key, _)| (s, o, key.clone())));
            }
        }
        for (key, rec) in records {
            set.extend(rec.iter().map(|rec| (s, o, key.clone(), rec.clone())));
        }
    }
    // Nodes without another edge go with those they lose.
    let last = |n: &str| {
        !joined.contains(n)
            && g.find(n).is_some_and(|h| {
                let degree = g.state.out(h).len() + g.state.inc(h).len();
                lost.get(n) == Some(&degree) && g.state.node_attr_map(h).is_none()
            })
    };
    let mut left: Vec<&str> = Vec::new();
    let mut leaving: HashSet<&str> = HashSet::new();
    for n in gone.iter().flat_map(|&(s, o)| [s, o]) {
        poll();
        if last(n) && leaving.insert(n) {
            left.push(n);
        }
    }
    gone.retain(|(s, o)| !leaving.contains(s) && !leaving.contains(o));
    g.unlocked(|g| {
        g.remove_nodes(left)?;
        g.remove_edges(gone)?;
        g.remove_edge_attrs(removed)?;
        g.set_weights(weights)?;
        g.add_nodes(nodes)?;
        g.add_edges(edges)?;
        g.set_edge_attrs(set)
    })
}
