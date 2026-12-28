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

/// Those of several versions, borrowed.
pub(crate) type Borrowed<'a> = BTreeMap<&'a Arc<str>, &'a Arc<Attrs>>;

/// The record of a triple whose only annotation is this one. `None` for a copy of another one, which
/// is never the only one.
pub(crate) fn only(label: &str, attrs: &Arc<Attrs>) -> Option<Value> {
    let (_, copy, _) = parse_stable_label(label)?;
    (copy == 0).then(|| record(1, attrs.clone()))
}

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

    /// What else comes and goes where the record of the parallel edge is in conflict: annotations in
    /// triples. One that is in the record of the common version or of `theirs` is a part of the conflict.
    fn leave_conflict(&self, ours: &Held, sides: Sides, out: &mut Settled) {
        let ([old, new], [base, theirs]) = (sides.records, &sides.notes);
        let [was, is] = [&old, &new].map(|record| {
            let folded = self.folded(record.as_ref()).flatten();
            folded.map(|(label, _)| label)
        });
        let was = was.filter(|_| !sides.disputed);
        let gone = ours.loose().filter(|(label, _)| {
            let goes = base.contains_key(*label) && !theirs.contains_key(*label);
            goes && was.as_ref() != Some(*label)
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
        if sides.disputed && [&old, &ours.record, &new].iter().all(|r| r.is_some()) {
            // Whoever applies the change set must not take this for the record of a common version.
            let (u, v, key) = self.place.clone();
            out.replaced.insert(self.place.clone());
            out.edits.push((u, v, key, None, new));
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
    /// How loading keeps a statement with these annotations.
    fn loaded(asserted: bool, notes: Notes) -> Held {
        let mut copies: HashMap<String, usize> = HashMap::new();
        let mut numbered = Notes::new();
        for (label, attrs) in notes {
            let (key, ..) = parse_stable_label(&label).expect("the label of an annotation");
            let copy = copies.entry(key.to_string()).or_default();
            numbered.insert(stable_label(key, *copy, None).into(), attrs);
            *copy += 1;
        }
        let only = numbered.first_key_value().map(|(label, _)| label.clone());
        let folded = only.filter(|_| asserted && numbered.len() == 1);
        let record = asserted.then(|| match &folded {
            Some(label) => record(1, numbered[label].clone()),
            None => plain_record(),
        });
        Held {
            record,
            folded,
            notes: numbered,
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
    /// Whether there are several common versions, which conflict about the record. The one here is
    /// another one that is on neither side, then.
    pub(crate) disputed: bool,
}

/// Whether the merge of `ours` and `theirs` asserts a statement, and its annotations there. `None` for a
/// conflict. See the module documentation.
fn decide(sides: &Sides, ours: &Held) -> Option<(bool, Notes)> {
    let ([old, new], now) = (&sides.records, &ours.record);
    let ([base, theirs], ours) = (&sides.notes, &ours.notes);
    let keeps_one = |notes: &Notes| notes.keys().any(|label| base.contains_key(label));
    if old != now && now != new && new != old {
        let asserted = [old, now, new].iter().all(|record| record.is_some());
        if sides.disputed || !asserted || !(keeps_one(ours) || keeps_one(theirs)) {
            return None;
        }
    }
    let record = if now == old { new } else { now };
    let stay = ours
        .iter()
        .filter(|(label, _)| !base.contains_key(*label) || theirs.contains_key(*label));
    let come = theirs
        .iter()
        .filter(|(label, _)| !base.contains_key(*label));
    let notes = stay.chain(come);
    let notes = notes.map(|(label, attrs)| (label.clone(), attrs.clone()));
    Some((record.is_some(), notes.collect()))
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
    /// Whether a copy of an annotation has got the number of another one, which is gone.
    pub(crate) renumbered: bool,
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
            for (side, other) in [(0, 1), (1, 0)] {
                let whole = rows[r].iter().map(|&([_, v, key], records)| {
                    let record = records[side].as_ref()?;
                    records[other].is_none().then_some((&**v, &**key, record))
                });
                if let Some(whole) = whole.collect::<Option<Vec<_>>>()
                    && let Some(attrs) = statement.note(label, &whole)
                {
                    notes[side].insert(label.into(), attrs);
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
        let Some((asserted, notes)) = decide(&sides, &held) else {
            out.replaced.extend(places.into_iter().flatten());
            statement.leave_conflict(&held, sides, out);
            return None;
        };
        let decided: Vec<Arc<str>> = notes.keys().cloned().collect();
        let then = Held::loaded(asserted, notes);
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
        out.renumbered |= !then.notes.keys().eq(&decided);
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
