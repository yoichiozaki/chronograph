//! Annotations in the three-way rule, where nodes are implied by their edges
//! ([`crate::Nodes::Implied`]).
//!
//! A version keeps an annotation in one of two forms (see [`super::mapping`]). The only annotation of
//! a triple is in the record of its parallel edge. If there are several, or if the triple is not
//! asserted, each of them is a blank reifier with triples of its own. So a second annotation moves the
//! first one, and taking one of two moves the other one back. Edge by edge, that looks as if the
//! annotation that has moved had been removed in one place and added in another, and what the other
//! side has done with it would get lost.
//!
//! So an annotation is one element here, in whichever form a version has it:
//!
//! * One that a side has removed goes, and one that a side has added comes.
//! * What comes out has the form that loading the same triples gives.
//! * Whether it is a conflict depends on the record of the parallel edge, as for every attribute: it is
//!   one if the common version, `ours` and `theirs` have three different ones. The exception is a triple
//!   that all three assert, if a side still has an annotation of the common version. Then the
//!   sides have changed different annotations.
//! * The record is no element of its own. It follows from whether the triple is asserted and from its
//!   annotations, also in what a merge starts from if that is a merge of several common versions
//!   ([`merged`]). If these are in conflict about the record, it is a conflict unless both sides have
//!   the same one.
//!
//! That is the rule for single parallel edges as long as no reifier has triples of its own ([`settle`]
//! says only what differs from it). Everything else keeps to that rule: reifiers with an IRI, those that
//! other triples mention or that say more than literals, and annotations of triples with blank
//! nodes, whose labels depend on what is said about them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::dataset::{key_of_one, parse_stable_label, quad_has_blank, stable_label};
use super::iri;
use super::mapping::{annotation, edge_key, graph_name, plain_record, reifier_triples, split_key};
use super::term::{Iri, Quad, RDF_REIFIES, Term, Triple, write_iri};
use crate::attrs::{Attrs, Value};
use crate::cancel::{self, Ticker, poll};
use crate::diff::{EdgeAttrDiff, GraphDiff};
use crate::graph::{Graph, GraphState, Snapshot};
use crate::multi::{decode_record, projected_weights, record};
use crate::symbols::{Handle, NamesView, SymbolTable};

/// The node IDs of the ends of a parallel edge, and its key.
pub(crate) type Place = (Arc<str>, Arc<str>, Arc<str>);

/// A change of a parallel edge: its ends and its key, and its record before and after.
pub(crate) type Change<'c> = ([&'c Arc<str>; 3], [&'c Option<Value>; 2]);

/// Annotations of one triple, by the labels that their reifiers have in triples ([`stable_label`]).
/// A label describes what the annotation says, and copies have numbers.
pub(crate) type Notes = BTreeMap<Arc<str>, Arc<Attrs>>;

/// A triple in a graph whose annotations are elements of their own: it has no blank nodes.
pub(crate) struct Statement {
    quad: Quad,
    /// The parallel edge that asserts it.
    pub(crate) place: Place,
    /// The node ID of its triple term, and the key of the parallel edges that lead there from its
    /// reifiers.
    pub(crate) term: Arc<str>,
    pub(crate) reifies: Arc<str>,
}

impl Statement {
    /// The statement whose annotations a parallel edge concerns: the one that it reifies, or the one that
    /// it asserts, if `known` holds for the node ID of its triple term.
    pub(crate) fn of(
        [u, v, key]: [&str; 3],
        known: impl FnOnce(&str) -> bool,
    ) -> Option<Statement> {
        let (predicate, graph) = split_key(key);
        let blank = |id: &str| id.starts_with("_:");
        if is_reification(u, v, key) {
            let Term::Triple(t) = Term::from_node_id(v).ok()? else {
                return None;
            };
            let (s, p, o) = (t.subject(), t.predicate(), t.object());
            return Statement::new(s.clone(), p.clone(), o.clone(), graph);
        }
        let is_triple = !blank(u) && !blank(v) && iri::is_absolute(predicate);
        if !is_triple || !known(&term_of(u, predicate, v)) {
            return None;
        }
        let [s, o] = [u, v].map(|id| Term::from_node_id(id).ok());
        let p = Iri::unchecked(predicate.into());
        Statement::new(s.filter(Term::is_resource)?, p, o?, graph)
    }

    fn new(subject: Term, predicate: Iri, object: Term, graph: Option<&str>) -> Option<Statement> {
        let name = graph.map(graph_name).transpose().ok()?;
        let key = |predicate: &str| Arc::from(edge_key(predicate, graph));
        let term = Triple::unchecked(subject.clone(), predicate.clone(), object.clone());
        let statement = Statement {
            place: (
                subject.to_node_id().into(),
                object.to_node_id().into(),
                key(predicate.as_str()),
            ),
            term: Term::from(term).to_node_id().into(),
            reifies: key(RDF_REIFIES),
            quad: Quad {
                subject,
                predicate,
                object,
                graph: name,
            },
        };
        (!quad_has_blank(&statement.quad)).then_some(statement)
    }

    /// The quads of an annotation with these attributes; `None` if they are none.
    fn quads(&self, label: &Arc<str>, attrs: &Attrs) -> Option<Vec<Quad>> {
        let triples = reifier_triples(&self.quad, attrs).ok()?.into_iter();
        let quads = triples.map(|(predicate, object)| Quad {
            subject: Term::blank_unchecked(label.clone()),
            predicate,
            object,
            graph: self.quad.graph.clone(),
        });
        Some(quads.collect())
    }

    /// What the labels of annotations with these attributes begin with ([`stable_label`]).
    fn key(&self, attrs: &Attrs) -> Option<String> {
        let label: Arc<str> = "r".into();
        let quads = self.quads(&label, attrs)?;
        Some(key_of_one(label, &quads.iter().collect::<Vec<_>>()))
    }

    /// The annotation in the record of a parallel edge that asserts the statement, or that there is none.
    /// `None` if the edge is no triple, because of its weight or its attributes.
    pub(crate) fn folded(&self, record: Option<&Value>) -> Option<Option<(Arc<str>, Arc<Attrs>)>> {
        let Some(record) = record else {
            return Some(None);
        };
        let (1, attrs) = decode_record(record)? else {
            return None;
        };
        if attrs.is_empty() {
            return Some(None);
        }
        let label = stable_label(&self.key(&attrs)?, 0, None);
        Some(Some((label.into(), attrs)))
    }

    /// What the blank node with this label says, if it is an annotation of the statement and nothing
    /// else, with the label that loading gives it. `rows` are its parallel edges, at least one: objects,
    /// keys and records.
    fn note(&self, label: &str, rows: &[(&str, &str, &Value)]) -> Option<Arc<Attrs>> {
        let (key, _, None) = parse_stable_label(label)? else {
            return None;
        };
        let (plain, (_, graph)) = (plain_record(), split_key(&self.reifies));
        let subject = Term::blank_unchecked(label.into());
        let quads = rows.iter().map(|&(object, key, record)| {
            let (predicate, of) = split_key(key);
            let is_own = of == graph && *record == plain;
            Some(Quad {
                subject: subject.clone(),
                predicate: Iri::unchecked(is_own.then(|| predicate.into())?),
                object: Term::from_node_id(object).ok()?,
                graph: self.quad.graph.clone(),
            })
        });
        let (about, attrs) = annotation(&quads.collect::<Option<Vec<Quad>>>()?)?;
        let is_own = about == self.quad && self.key(&attrs)? == key;
        is_own.then(|| Arc::new(attrs))
    }

    /// The annotation that `rows` are, all changes of the edges of one blank node, if it is there on one
    /// side of the changes and not on the other one.
    fn whole(&self, rows: &[Change<'_>], side: usize) -> Option<(Arc<str>, Arc<Attrs>)> {
        let label = rows.first()?.0[0].strip_prefix("_:")?;
        let whole = rows.iter().map(|&([_, v, key], records)| {
            let record = records[side].as_ref()?;
            let is_whole = records[1 - side].is_none();
            is_whole.then_some((&**v, &**key, record))
        });
        let attrs = self.note(label, &whole.collect::<Option<Vec<_>>>()?)?;
        Some((label.into(), attrs))
    }

    /// What a commit has done with the statement: what it has changed of the record of the parallel edge,
    /// and of the edges of every blank node that it has made or no longer a reifier of the triple. `None`
    /// if the edge is no triple before or afterwards.
    pub(crate) fn step<'c>(
        &self,
        record: Option<[&Option<Value>; 2]>,
        reifiers: impl Iterator<Item = Vec<Change<'c>>>,
    ) -> Option<Step> {
        let [before, after] = &self.told(record, reifiers)?;
        let only = |of: &Notes, other: &Notes| -> Notes {
            let only = of.iter().filter(|(label, _)| !other.contains_key(*label));
            only.map(|(label, attrs)| (label.clone(), attrs.clone()))
                .collect()
        };
        let asserted = record.map(|records| records.map(|record| record.is_some()));
        Some(Step {
            asserted: asserted.filter(|[before, after]| before != after),
            gone: only(before, after),
            come: only(after, before),
        })
    }

    /// The annotations that a change set tells of, before and after it: for the arguments see
    /// [`Statement::step`].
    fn told<'c>(
        &self,
        record: Option<[&Option<Value>; 2]>,
        reifiers: impl Iterator<Item = Vec<Change<'c>>>,
    ) -> Option<[Notes; 2]> {
        let mut notes = [Notes::new(), Notes::new()];
        if let Some(records) = record {
            for (notes, record) in notes.iter_mut().zip(records) {
                notes.extend(self.folded(record.as_ref())?);
            }
        }
        for rows in reifiers {
            for (side, notes) in notes.iter_mut().enumerate() {
                notes.extend(self.whole(&rows, side));
            }
        }
        Some(notes)
    }

    /// What there is to do where the record of the parallel edge is in conflict: annotations in triples
    /// come and go. One that is in the record of the common version or of `theirs` is a part of the
    /// conflict. `listed` is what the change set says about the record.
    fn leave_conflict(
        &self,
        ours: &Held,
        sides: Sides,
        listed: Option<[&Option<Value>; 2]>,
        out: &mut Settled,
    ) {
        let ([mut old, new], [base, theirs]) = (sides.records, &sides.notes);
        let [was, is] = [&old, &new].map(|record| {
            let folded = self.folded(record.as_ref()).flatten();
            folded.map(|(label, _)| label)
        });
        let gone = ours.loose().filter(|(label, _)| {
            let goes = base.contains_key(*label) && !theirs.contains_key(*label);
            goes && (sides.disputed || was.as_ref() != Some(*label))
        });
        let come = theirs.iter().filter(|(label, _)| {
            let known = base.contains_key(*label) || ours.notes.contains_key(*label);
            !known && is.as_ref() != Some(*label)
        });
        let plain = || Some(plain_record());
        let notes = gone.map(|note| (note, [plain(), None]));
        for ((label, attrs), change) in notes.chain(come.map(|note| (note, [None, plain()]))) {
            out.edits
                .extend(self.edges(label, attrs).map(|(u, v, key)| {
                    let [before, after] = change.clone();
                    (u, v, key, before, after)
                }));
        }
        if sides.disputed && ours.record.is_some() && new.is_some() {
            // Whoever applies the change set must not take an annotation for one of a common version.
            let is_there = |label| ours.notes.contains_key(label) || theirs.contains_key(label);
            let mut gone = base.keys().filter(|label| !theirs.contains_key(*label));
            if was.as_ref().is_some_and(is_there) || gone.any(|label| ours.is_loose(label)) {
                old = None;
            }
        }
        if listed != Some([&old, &new]) {
            let (u, v, key) = self.place.clone();
            out.replaced.insert(self.place.clone());
            out.edits.push((u, v, key, old, new));
        }
    }

    /// The parallel edges of the reifier with this label.
    fn edges(&self, label: &Arc<str>, attrs: &Attrs) -> impl Iterator<Item = Place> {
        let graph = split_key(&self.reifies).1.map(str::to_string);
        let quads = self.quads(label, attrs).into_iter().flatten();
        quads.map(move |q| {
            let key = edge_key(q.predicate.as_str(), graph.as_deref());
            let (u, v) = (q.subject.to_node_id(), q.object.to_node_id());
            (u.into(), v.into(), key.into())
        })
    }

    /// What makes `version`, which keeps the statement like `held`, say this about it. `None` if one of the
    /// blank nodes that this takes is more than an annotation there.
    pub(crate) fn make(
        &self,
        version: &Reader<'_>,
        held: &Held,
        said: &Said,
    ) -> Option<Vec<EdgeAttrDiff>> {
        let then = said.loaded();
        let mut new = then.loose().filter(|(label, _)| !held.is_loose(label));
        if new.any(|(label, _)| version.find(&format!("_:{label}")).is_some()) {
            return None;
        }
        let mut edits = Vec::new();
        self.edits(held, &then, &mut edits);
        Some(edits)
    }

    /// The changes that lead from one way to keep the statement to another one.
    fn edits(&self, from: &Held, to: &Held, out: &mut Vec<EdgeAttrDiff>) {
        if from.record != to.record {
            let (u, v, key) = self.place.clone();
            out.push((u, v, key, from.record.clone(), to.record.clone()));
        }
        let plain = || Some(plain_record());
        for (held, other, change) in [(from, to, [plain(), None]), (to, from, [None, plain()])] {
            for (label, attrs) in held.loose().filter(|(label, _)| !other.is_loose(label)) {
                poll();
                let edges = self.edges(label, attrs);
                out.extend(edges.map(|(u, v, key)| {
                    let [before, after] = change.clone();
                    (u, v, key, before, after)
                }));
            }
        }
    }
}

/// Whether a parallel edge leads from a blank reifier to its triple.
pub(crate) fn is_reification(u: &str, v: &str, key: &str) -> bool {
    key.starts_with(RDF_REIFIES)
        && split_key(key).0 == RDF_REIFIES
        && u.starts_with("_:")
        && v.starts_with("<<(")
}

/// The node ID of the triple term with these node IDs and this predicate.
fn term_of(u: &str, predicate: &str, v: &str) -> String {
    let mut out = String::with_capacity(u.len() + predicate.len() + v.len() + 16);
    let term = |out: &mut String, id: &str| {
        // The others are in the form that they have in a triple.
        if id.starts_with(['"', '<']) {
            out.push_str(id);
        } else {
            write_iri(out, id);
        }
    };
    out.push_str("<<( ");
    term(&mut out, u);
    out.push(' ');
    write_iri(&mut out, predicate);
    out.push(' ');
    term(&mut out, v);
    out.push_str(" )>>");
    out
}

/// What a version says about a statement: whether it is asserted, and its annotations, wherever the
/// version keeps them.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Said {
    pub(crate) asserted: bool,
    pub(crate) notes: Notes,
}

/// What a merge starts from in a statement: what the common version says about it, or a merge of the
/// common versions, and whether these are in conflict about the parallel edge.
pub(crate) type Base = (Said, bool);

impl Said {
    /// The annotation in the parallel edge as loading has it, if there is one, if there is an edge.
    pub(crate) fn edge(&self) -> Option<Option<&Arc<str>>> {
        let only = self.notes.first_key_value().map(|(label, _)| label);
        self.asserted
            .then_some(only.filter(|_| self.notes.len() == 1))
    }

    /// Whether the parallel edge says everything.
    pub(crate) fn is_simple(&self) -> bool {
        self.notes.len() <= usize::from(self.asserted)
    }

    /// The same with the numbers that loading gives to annotations that are equal.
    fn numbered(self) -> Said {
        let mut copies: HashMap<String, usize> = HashMap::new();
        let mut notes = Notes::new();
        for (label, attrs) in self.notes {
            let says = says(&label);
            let copy = copies.entry(says.to_string()).or_default();
            notes.insert(stable_label(says, *copy, None).into(), attrs);
            *copy += 1;
        }
        Said { notes, ..self }
    }

    /// How loading keeps it.
    pub(crate) fn loaded(&self) -> Held {
        let said = self.clone().numbered();
        let folded = said.edge().flatten().cloned();
        let record = said.asserted.then(|| match &folded {
            Some(label) => record(1, said.notes[label].clone()),
            None => plain_record(),
        });
        Held {
            record,
            folded,
            notes: said.notes,
        }
    }

    /// The parts in which two versions differ.
    pub(crate) fn differing<'s>(&'s self, other: &'s Said) -> HashSet<Part<'s>> {
        let [mine, others] = [self, other].map(|said| said.notes.keys());
        let mine = mine.filter(|label| !other.notes.contains_key(*label));
        let others = others.filter(|label| !self.notes.contains_key(*label));
        let notes = mine.chain(others).map(|label| Part::Notes(says(label)));
        let asserted = (self.asserted != other.asserted).then_some(Part::Asserted);
        asserted.into_iter().chain(notes).collect()
    }

    /// Takes over some parts, each one from another version.
    pub(crate) fn take_over(&mut self, parts: &[(Part<'_>, &Said)]) {
        for (part, other) in parts {
            let Part::Notes(what) = part else {
                self.asserted = other.asserted;
                continue;
            };
            self.notes.retain(|label, _| says(label) != *what);
            let others = other.notes.iter().filter(|(label, _)| says(label) == *what);
            let others = others.map(|(label, attrs)| (label.clone(), attrs.clone()));
            self.notes.extend(others);
        }
    }
}

/// What a merge that is made again makes of a statement that it has put together from what its two sides say. Each
/// part comes out as it did if both sides have it like then. What neither of them has said is a change of the merge
/// itself, which it makes again. The first four are the versions of the merge, with `before` for the other side as a
/// whole. It is made on `tip` now, with what the merge brings that gives `now`, and `other` is the other side.
pub(crate) fn put_together(
    [ours, theirs, made, before]: [&Said; 4],
    [tip, now, other]: [&Said; 3],
) -> Said {
    let (moved, brought) = (tip.differing(ours), now.differing(tip));
    let others = [before, theirs].map(|seen| other.differing(seen));
    let holds = |part: &Part<'_>| {
        let is_seen = others.iter().any(|differing| !differing.contains(part));
        !moved.contains(part) && (is_seen || brought.contains(part))
    };
    let parts = now.differing(made).into_iter().filter(holds);
    let parts: Vec<_> = parts.map(|part| (part, made)).collect();
    let mut then = now.clone();
    then.take_over(&parts);

    let sides = [theirs, before].map(|side| made.differing(side));
    let mut own = made.differing(ours);
    own.retain(|part| sides.iter().all(|differing| differing.contains(part)));
    if own.contains(&Part::Asserted) {
        then.asserted = made.asserted;
    }
    let only = |of: &Notes, other: &Notes| -> Notes {
        let is_own = |label: &Arc<str>| {
            !other.contains_key(label) && own.contains(&Part::Notes(says(label)))
        };
        let only = of.iter().filter(|(label, _)| is_own(label));
        only.map(|(label, attrs)| (label.clone(), attrs.clone()))
            .collect()
    };
    let [gone, come] = [
        only(&ours.notes, &made.notes),
        only(&made.notes, &ours.notes),
    ];
    exchange(&mut then.notes, &gone, &come);
    then
}

/// One thing that a version says about a statement: whether it is asserted, or its annotations that say
/// the same ([`says`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Part<'s> {
    Asserted,
    Notes(&'s str),
}

/// The part of an annotation's label that describes what it says: the same for equal ones.
fn says(label: &str) -> &str {
    let (says, ..) = parse_stable_label(label).expect("the label of an annotation");
    says
}

/// What a commit has done with a statement.
pub(crate) struct Step {
    /// Whether it is asserted before and afterwards, if that is not the same.
    asserted: Option<[bool; 2]>,
    /// The annotations that go and those that come. One that only moves does neither.
    gone: Notes,
    come: Notes,
}

impl Step {
    /// The parts that it has changed.
    pub(crate) fn parts(&self) -> impl Iterator<Item = Part<'_>> {
        let asserted = self.asserted.iter().map(|_| Part::Asserted);
        let notes = self.gone.keys().chain(self.come.keys());
        asserted.chain(notes.map(|label| Part::Notes(says(label))))
    }

    /// Goes from what is said after the commit to what is said before it.
    pub(crate) fn undo(&self, said: &mut Said) {
        said.asserted = self.asserted.map_or(said.asserted, |[before, _]| before);
        exchange(&mut said.notes, &self.come, &self.gone);
    }

    /// The other way.
    pub(crate) fn redo(&self, said: &mut Said) {
        said.asserted = self.asserted.map_or(said.asserted, |[_, after]| after);
        exchange(&mut said.notes, &self.gone, &self.come);
    }
}

fn exchange(notes: &mut Notes, gone: &Notes, come: &Notes) {
    notes.retain(|label, _| !gone.contains_key(label));
    let come = come.iter();
    notes.extend(come.map(|(label, attrs)| (label.clone(), attrs.clone())));
}

/// How a version keeps a statement.
pub(crate) struct Held {
    /// The record of the parallel edge, if the statement is asserted.
    pub(crate) record: Option<Value>,
    /// The annotation in the record.
    folded: Option<Arc<str>>,
    /// All annotations.
    pub(crate) notes: Notes,
}

impl Held {
    pub(crate) fn said(&self) -> Said {
        Said {
            asserted: self.record.is_some(),
            notes: self.notes.clone(),
        }
    }

    /// The annotations that are reifiers in triples.
    fn loose(&self) -> impl Iterator<Item = (&Arc<str>, &Arc<Attrs>)> {
        let folded = self.folded.as_ref();
        self.notes
            .iter()
            .filter(move |(label, _)| folded != Some(*label))
    }

    fn is_loose(&self, label: &str) -> bool {
        self.notes.contains_key(label) && self.folded.as_deref() != Some(label)
    }
}

/// A version or a workspace, to read how it keeps statements.
pub(crate) struct Reader<'a> {
    state: &'a GraphState,
    symbols: &'a SymbolTable,
    names: NamesView,
}

impl<'a> Reader<'a> {
    pub(crate) fn of_snapshot(s: &'a Snapshot) -> Self {
        Reader {
            state: s.state(),
            symbols: &s.inner.lineage.symbols,
            names: s.names(),
        }
    }

    pub(crate) fn of_graph(g: &'a Graph) -> Self {
        Reader {
            state: &g.state,
            symbols: &g.lineage.symbols,
            names: g.names_view(),
        }
    }

    fn find(&self, id: &str) -> Option<Handle> {
        let node = self.symbols.lookup(id);
        node.filter(|&h| self.state.contains(h))
    }

    /// The parallel edges from `u` to `v`.
    fn records(&self, u: &str, v: &str) -> Option<&'a Arc<Attrs>> {
        self.state.edge_attr_map((self.find(u)?, self.find(v)?))
    }

    pub(crate) fn record(&self, [u, v, key]: [&str; 3]) -> Option<&'a Value> {
        self.records(u, v)?.get(key)
    }

    /// How it keeps a statement. `None` if the parallel edge is no triple.
    pub(crate) fn held(&self, statement: &Statement) -> Option<Held> {
        let (u, v, key) = &statement.place;
        let record = self.records(u, v).and_then(|records| records.get(key));
        let mut notes = Notes::new();
        if let Some(term) = self.find(&statement.term) {
            for a in self.state.inc(term) {
                poll();
                let records = self.state.edge_attr_map((a.node, term));
                if records.is_some_and(|r| r.contains_key(&statement.reifies)) {
                    notes.extend(self.note(a.node, statement));
                }
            }
        }
        let folded = statement.folded(record)?;
        let label = folded.as_ref().map(|(label, _)| label.clone());
        notes.extend(folded);
        Some(Held {
            record: record.cloned(),
            folded: label,
            notes,
        })
    }

    /// The annotation of a statement that the node `r` is, if it is one and nothing else.
    fn note(&self, r: Handle, statement: &Statement) -> Option<(Arc<str>, Arc<Attrs>)> {
        let label = self.names.get(r).strip_prefix("_:")?;
        if self.state.node_attr_map(r).is_some() || !self.state.inc(r).is_empty() {
            return None;
        }
        let mut rows = Vec::new();
        for a in self.state.out(r) {
            let records = self.state.edge_attr_map((r, a.node))?.iter();
            rows.extend(records.map(|(key, record)| (self.names.get(a.node), &**key, record)));
        }
        Some((label.into(), statement.note(label, &rows)?))
    }
}

/// What the common version (or that before a change) and `theirs` (or that after it) have of a
/// statement: the records of its parallel edge, and annotations. Those that both have and that are
/// missing here do not count.
pub(crate) struct Sides {
    pub(crate) records: [Option<Value>; 2],
    pub(crate) notes: [Notes; 2],
    /// Whether there are several common versions, which are in conflict about the record. The one here is
    /// another one from their history that is on neither side, then.
    pub(crate) disputed: bool,
}

/// What two versions say together that start from another one, element by element, and whether they are
/// in conflict about the parallel edge: see the module documentation. Both lists are in the order base,
/// `ours`, `theirs`, and `edges` are the values of the parallel edge.
fn three_way<E: PartialEq>(
    edges: [&Option<E>; 3],
    notes: [&Notes; 3],
    disputed: bool,
) -> (Said, bool) {
    let ([old, now, new], [base, ours, theirs]) = (edges, notes);
    let asserted = edges.iter().all(|edge| edge.is_some());
    let keeps_one = |notes: &Notes| notes.keys().any(|label| base.contains_key(label));
    let others = asserted && (keeps_one(ours) || keeps_one(theirs));
    let conflict = now != new && (disputed || (now != old && new != old && !others));
    let is_new = |label: &Arc<str>| !base.contains_key(label);
    let stay = ours
        .iter()
        .filter(|(label, _)| is_new(label) || theirs.contains_key(*label));
    let come = theirs.iter().filter(|(label, _)| is_new(label));
    let notes = stay.chain(come);
    let same = now.is_some() == old.is_some();
    let said = Said {
        asserted: if same { new } else { now }.is_some(),
        notes: notes
            .map(|(label, attrs)| (label.clone(), attrs.clone()))
            .collect(),
    };
    (said, conflict)
}

/// What a merge of several versions says about a statement. `bases` has what any two of them start from, by
/// their positions, if they do not say the same.
///
/// Of two versions that differ in an element, the one that has it like their base is out of date, and
/// the merge has what the others have. If these differ, nobody knows, and the merge has it. The versions
/// are in conflict if two of them are that are not out of date in what the parallel edge has.
pub(crate) fn merged(versions: &[Said], bases: &HashMap<(usize, usize), &Base>) -> Base {
    let both = |i: usize, j: usize| {
        let ((base, disputed), [ours, theirs]) = (bases[&(i, j)], [&versions[i], &versions[j]]);
        let edges = [base.edge(), ours.edge(), theirs.edge()];
        let edges = [&edges[0], &edges[1], &edges[2]];
        let notes = [&base.notes, &ours.notes, &theirs.notes];
        three_way(edges, notes, *disputed)
    };
    if let [version, _] = versions {
        if bases.is_empty() {
            return (version.clone(), false);
        }
        let (said, conflict) = both(0, 1);
        return (said.numbered(), conflict);
    }
    let n = versions.len();
    let base = |i: usize, j: usize| &bases[&(i.min(j), i.max(j))].0;
    let differ = |i: usize, j: usize| versions[i].edge() != versions[j].edge();
    let conflict = |i: usize, j: usize| differ(i, j) && both(i.min(j), i.max(j)).1;
    let is_current = |&i: &usize| {
        let old = |j| base(i, j).edge() == versions[i].edge();
        !(0..n).any(|j| differ(i, j) && !conflict(i, j) && old(j))
    };
    let current: Vec<usize> = (0..n).filter(is_current).collect();
    let mut pairs = current
        .iter()
        .flat_map(|&i| current.iter().map(move |&j| (i, j)));
    let disputed = current.is_empty() || pairs.any(|(i, j)| conflict(i, j));
    let mut all = versions.iter().chain(bases.values().map(|base| &base.0));
    if !disputed && all.all(Said::is_simple) {
        // The parallel edge says everything, so it is one element, like any other edge.
        return (versions[current[0]].clone(), false);
    }
    let has = |said: &Said, label: Option<&Arc<str>>| {
        label.map_or(said.asserted, |label| said.notes.contains_key(label))
    };
    let is_there = |label: Option<&Arc<str>>| {
        let is_current = |&i: &usize| {
            let mine = has(&versions[i], label);
            !(0..n).any(|j| mine != has(&versions[j], label) && has(base(i, j), label) == mine)
        };
        let mut current = (0..n).filter(is_current).peekable();
        let known = current.peek().is_some();
        !known || current.any(|i| has(&versions[i], label))
    };
    let notes = versions.iter().flat_map(|version| &version.notes);
    let notes = notes.filter(|(label, _)| is_there(Some(label)));
    let said = Said {
        asserted: is_there(None),
        notes: notes
            .map(|(label, attrs)| (label.clone(), attrs.clone()))
            .collect(),
    };
    (said.numbered(), disputed)
}

/// A statement that a change set concerns, and what the change set says about it, edge by edge.
struct Concerned<'c> {
    statement: Statement,
    /// The record of its parallel edge before and after.
    record: Option<[&'c Option<Value>; 2]>,
    /// The node IDs of the reifiers that it gets or loses.
    reifiers: BTreeSet<&'c str>,
    /// What is known of the two versions if the change set does not tell.
    sides: Option<Sides>,
}

/// What becomes of some statements, in place of what a change set says about them.
#[derive(Default)]
pub(crate) struct Settled {
    /// The changes of the change set that no longer count.
    replaced: HashSet<Place>,
    /// Those that count instead. They lead from the version or workspace that the change set is applied to.
    edits: Vec<EdgeAttrDiff>,
    /// The parallel edges that the rule for single ones would have made something else of.
    pub(crate) own: Vec<Place>,
}

/// What applying `changes` to `now` makes of statements and their annotations, where the rule for single
/// parallel edges makes something else of them. `None` if it does so nowhere.
///
/// For most statements, `changes` tell what the common version and `theirs` have, because they lead
/// from one to the other. For those in `known` they need not: a merge that decides element by
/// element has found out itself what the two have.
///
/// The work is that of reading the statements that the changes concern, with all their reifiers.
pub(crate) fn settle<'c>(
    changes: impl Iterator<Item = Change<'c>> + Clone,
    now: &Reader<'_>,
    known: Vec<(Statement, Sides)>,
) -> Option<Settled> {
    let ticker = Ticker::new();
    let known = known.into_iter().map(|(statement, sides)| {
        let concerned = Concerned {
            record: None,
            reifiers: BTreeSet::new(),
            sides: Some(sides),
            statement,
        };
        (concerned.statement.place.clone(), concerned)
    });
    let mut concerned: HashMap<Place, Concerned<'c>> = known.collect();
    let mut rows: HashMap<&'c str, Vec<Change<'c>>> = HashMap::new();
    for ([u, v, key], _) in changes.clone() {
        ticker.tick();
        let found = Statement::of([u, v, key], |term| now.find(term).is_some());
        let Some(statement) = found else { continue };
        let is_reifier = statement.term == *v;
        let place = statement.place.clone();
        let entry = concerned.entry(place).or_insert_with(|| Concerned {
            statement,
            record: None,
            reifiers: BTreeSet::new(),
            sides: None,
        });
        if is_reifier {
            entry.reifiers.insert(u);
            rows.entry(u).or_default();
        }
    }
    if concerned.is_empty() {
        return None;
    }
    for change @ ([u, v, key], record) in changes {
        ticker.tick();
        if let Some(rows) = rows.get_mut(&**u) {
            rows.push(change);
        }
        let place = (u.clone(), v.clone(), key.clone());
        if let Some(entry) = concerned.get_mut(&place)
            && entry.record.replace(record).is_some()
        {
            // The plan says what is wrong with a change set that names an attribute twice.
            return None;
        }
    }
    let mut settled = Settled::default();
    for (_, entry) in concerned {
        poll();
        entry.settle(now, &rows, &mut settled);
    }
    (!settled.replaced.is_empty() || !settled.edits.is_empty()).then_some(settled)
}

/// The parallel edge that asserts the triple that this one is about: which it asserts itself, or which its
/// blank node annotates. `None` if it is about none whose annotations are elements of their own.
pub(crate) fn triple_of(edge: [&str; 3]) -> Option<Place> {
    Statement::of(edge, |_| true).map(|statement| statement.place)
}

/// Whether two versions say the same about the triple of a parallel edge, or have the same edge if it is
/// about none.
pub(crate) fn says_the_same(edge: [&str; 3], a: &Reader<'_>, b: &Reader<'_>) -> bool {
    match made_equal(edge, a, b) {
        Some((_, edits)) => edits.is_empty(),
        None => a.record(edge) == b.record(edge),
    }
}

/// What makes `now` say about the triple of a parallel edge what `then` says: every parallel edge in which
/// one of the two keeps the triple and its annotations, and what changes of them. `None` if there is
/// nothing beside the parallel edge itself.
pub(crate) fn made_equal(
    edge: [&str; 3],
    now: &Reader<'_>,
    then: &Reader<'_>,
) -> Option<(Vec<Place>, Vec<EdgeAttrDiff>)> {
    let known = |term: &str| now.find(term).is_some() || then.find(term).is_some();
    let statement = Statement::of(edge, known)?;
    let (from, to) = (now.held(&statement)?, then.held(&statement)?);
    let mut places = vec![statement.place.clone()];
    for (label, attrs) in from.loose().chain(to.loose()) {
        places.extend(statement.edges(label, attrs));
    }
    let mut edits = Vec::new();
    statement.edits(&from, &to, &mut edits);
    Some((places, edits))
}

/// What is known of the side that changes come from.
pub(crate) enum Then<'a> {
    Version(Reader<'a>),
    Changes(ByTriple<'a>),
}

impl Then<'_> {
    /// [`made_equal`], as far as it is known.
    pub(crate) fn made_equal(
        &self,
        edge: [&str; 3],
        now: &Reader<'_>,
    ) -> Option<(Vec<Place>, Vec<EdgeAttrDiff>)> {
        match self {
            Then::Version(then) => made_equal(edge, now, then),
            Then::Changes(told) => told.made_equal(edge, now),
        }
    }
}

/// What a change set says about triples as a whole.
pub(crate) struct ByTriple<'c> {
    records: HashMap<[&'c str; 3], [&'c Option<Value>; 2]>,
    /// The changes of the edges of each blank node.
    rows: HashMap<&'c str, Vec<Change<'c>>>,
    /// The blank nodes that begin or cease to reify a triple term, by its node ID and the key of the edge.
    reifiers: HashMap<[&'c str; 2], BTreeSet<&'c str>>,
}

impl<'c> ByTriple<'c> {
    pub(crate) fn new(changes: &'c GraphDiff) -> Self {
        let ticker = Ticker::new();
        let mut out = ByTriple {
            records: HashMap::new(),
            rows: HashMap::new(),
            reifiers: HashMap::new(),
        };
        for (u, v, key, before, after) in &changes.edge_attr_changes {
            ticker.tick();
            if u.starts_with("_:") {
                let rows = out.rows.entry(u).or_default();
                rows.push(([u, v, key], [before, after]));
            }
            if is_reification(u, v, key) {
                out.reifiers.entry([v, key]).or_default().insert(u);
            }
            out.records.insert([u, v, key], [before, after]);
        }
        out
    }

    /// [`made_equal`], for what the change set tells of the triple: whether it is asserted then, and
    /// the annotations that come, go or move.
    fn made_equal(
        &self,
        edge: [&str; 3],
        now: &Reader<'_>,
    ) -> Option<(Vec<Place>, Vec<EdgeAttrDiff>)> {
        // The key of the edges from reifiers depends on the graph only.
        let graph = split_key(edge[2]).1;
        let reifies = edge_key(RDF_REIFIES, graph);
        let known =
            |term: &str| now.find(term).is_some() || self.reifiers.contains_key(&[term, &*reifies]);
        let statement = Statement::of(edge, known)?;
        let from = now.held(&statement)?;
        let (u, v, key) = &statement.place;
        let record = self.records.get(&[&**u, &**v, &**key]).copied();
        let reifiers = self.reifiers.get(&[&*statement.term, &*statement.reifies]);
        let rows = reifiers.into_iter().flatten().map(|r| self.rows[r].clone());
        let [before, after] = statement.told(record, rows)?;

        let mut said = from.said();
        if let Some([_, record]) = record {
            said.asserted = record.is_some();
        }
        exchange(&mut said.notes, &before, &after);
        let to = said.loaded();
        let is_new = |label: &Arc<str>| !from.is_loose(label);
        let mut new = to.loose().filter(|(label, _)| is_new(label));
        if new.any(|(label, _)| now.find(&format!("_:{label}")).is_some()) {
            return None; // that is more than an annotation here
        }
        let mut places = vec![statement.place.clone()];
        let told = before.iter().chain(&after);
        for (label, attrs) in from.loose().chain(to.loose()).chain(told) {
            places.extend(statement.edges(label, attrs));
        }
        let mut edits = Vec::new();
        statement.edits(&from, &to, &mut edits);
        Some((places, edits))
    }
}

impl<'c> Concerned<'c> {
    /// Adds what becomes of the statement to `out`, if the rule for single parallel edges makes
    /// something else of it. `rows` are the changes of its reifiers. `None` if this is not for here.
    fn settle(
        self,
        now: &Reader<'_>,
        rows: &HashMap<&'c str, Vec<Change<'c>>>,
        out: &mut Settled,
    ) -> Option<()> {
        let statement = &self.statement;
        let held = now.held(statement)?;
        // The annotations in triples that the change set takes and brings, and their edges.
        let (mut notes, mut places) = <([Notes; 2], [Vec<Place>; 2])>::default();
        for r in self.reifiers {
            let label = r.strip_prefix("_:")?;
            // A node that is more than that in the workspace is none.
            if !held.is_loose(label) && now.find(r).is_some() {
                continue;
            }
            for side in [0, 1] {
                if let Some((label, attrs)) = statement.whole(&rows[r], side) {
                    notes[side].insert(label, attrs);
                    let edges = rows[r].iter().map(|([u, v, key], _)| [u, v, key]);
                    let edges = edges.map(|edge| edge.map(|part| (*part).clone()).into());
                    places[side].extend(edges);
                }
            }
        }

        // What the rule for single parallel edges makes of it. For a record in conflict: nothing.
        let single = match self.record {
            Some([old, new]) => [old, new].contains(&&held.record).then_some(new),
            None => Some(&held.record),
        };
        let mut loose: BTreeSet<Arc<str>> = held.loose().map(|(label, _)| label.clone()).collect();
        loose.retain(|label| !notes[0].contains_key(label));
        loose.extend(notes[1].keys().cloned());

        let sides = match self.sides {
            Some(sides) => sides,
            None => {
                let records = self.record.unwrap_or([&held.record; 2]).map(Clone::clone);
                if self.record.is_some() {
                    for (notes, record) in notes.iter_mut().zip(&records) {
                        notes.extend(statement.folded(record.as_ref())?);
                    }
                }
                Sides {
                    records,
                    notes,
                    disputed: false,
                }
            }
        };
        let edges = [&sides.records[0], &held.record, &sides.records[1]];
        let notes = [&sides.notes[0], &held.notes, &sides.notes[1]];
        let (said, conflict) = three_way(edges, notes, sides.disputed);
        if conflict {
            out.replaced.extend(places.into_iter().flatten());
            statement.leave_conflict(&held, sides, self.record, out);
            return None;
        }
        let then = said.loaded();
        let mut own = Vec::new();
        if single != Some(&then.record) {
            own.push(statement.place.clone());
        }
        let after: BTreeSet<Arc<str>> = then.loose().map(|(label, _)| label.clone()).collect();
        for label in after.symmetric_difference(&loose) {
            let known = [&then.notes, &held.notes, &sides.notes[0], &sides.notes[1]];
            let attrs = known.iter().find_map(|notes| notes.get(label))?;
            own.extend(statement.edges(label, attrs));
        }
        if own.is_empty() {
            return None;
        }
        let is_new = |label: &Arc<str>| !held.is_loose(label);
        let mut new = then.loose().filter(|(label, _)| is_new(label));
        if new.any(|(label, _)| now.find(&format!("_:{label}")).is_some()) {
            return None;
        }
        out.replaced.insert(statement.place.clone());
        out.replaced.extend(places.into_iter().flatten());
        out.own.extend(own);
        statement.edits(&held, &then, &mut out.edits);
        Some(())
    }
}

impl Settled {
    /// Puts it into the change set, which is applied to `now`.
    pub(crate) fn put_into(self, changes: &mut GraphDiff, now: &Reader<'_>) {
        let Settled {
            replaced, edits, ..
        } = self;
        let ticker = Ticker::new();
        // The ends of these edges come with the edges that take their place, as far as they do.
        let ends = replaced.iter().flat_map(|(u, v, _)| [u, v]);
        let ends: HashSet<&Arc<str>> = ends.collect();
        changes.added_nodes.retain(|n| {
            ticker.tick();
            !ends.contains(n)
        });
        let edges = replaced.iter().map(|(u, v, _)| (u.clone(), v.clone()));
        let edges = edges.chain(edits.iter().map(|(u, v, ..)| (u.clone(), v.clone())));
        let pairs: HashSet<(Arc<str>, Arc<str>)> = edges.collect();
        let settled = |u: &Arc<str>, v: &Arc<str>| {
            ticker.tick();
            pairs.contains(&(u.clone(), v.clone()))
        };

        let records = &mut changes.edge_attr_changes;
        records.retain(|(u, v, key, ..)| {
            ticker.tick();
            !replaced.contains(&(u.clone(), v.clone(), key.clone()))
        });
        records.extend(edits);
        cancel::sort_by(records, |x, y| {
            (&*x.0, &*x.1, &*x.2).cmp(&(&*y.0, &*y.1, &*y.2))
        });

        changes.added_edges.retain(|(u, v, _)| !settled(u, v));
        changes.removed_edges.retain(|(u, v, _)| !settled(u, v));
        changes.weight_changes.retain(|(u, v, ..)| !settled(u, v));
        for pair in changes
            .edge_attr_changes
            .chunk_by(|x, y| (&x.0, &x.1) == (&y.0, &y.1))
        {
            let (u, v) = (&pair[0].0, &pair[0].1);
            if !settled(u, v) {
                continue;
            }
            let weight = |record: &Option<Value>| Some(decode_record(record.as_ref()?)?.0);
            let changed = pair
                .iter()
                .map(|(.., key, before, after)| (&**key, [weight(before), weight(after)]));
            let (u, v) = (u.clone(), v.clone());
            match projected_weights(now.records(&u, &v), &changed.collect()) {
                [None, Some(w)] => changes.added_edges.push((u, v, w)),
                [Some(w), None] => changes.removed_edges.push((u, v, w)),
                [Some(x), Some(y)] if x != y => changes.weight_changes.push((u, v, x, y)),
                _ => {}
            }
        }
        cancel::sort(&mut changes.added_edges);
        cancel::sort(&mut changes.removed_edges);
        cancel::sort(&mut changes.weight_changes);
    }
}
