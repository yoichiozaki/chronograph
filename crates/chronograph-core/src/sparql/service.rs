//! `SERVICE` and `LOAD`: Chronograph opens no connection, so the caller answers them.
//!
//! A `SERVICE` is a step of its group, like the right side of a join. It gathers solutions in blocks of
//! [`BLOCK`] and asks once for all solutions of a block that name the same service and bind the same
//! variables: `VALUES` behind the pattern has their values, each combination once. So every answer
//! belongs to the solutions that agree with it, and joining the two here gives what the join of the whole
//! pattern would give. Which requests are made, and in which order, follows from the order of the
//! solutions, thus from the query and the data.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::sync::Arc;

use super::Boxed;
use super::algebra::{CExpr, PTerm, Slot};
use super::ast::{Group, Var};
use super::eval::{Eval, Row};
use super::results::Solutions;
use super::store::{Tid, UNBOUND};
use super::substitute::substituted;
use crate::cancel;
use crate::error::{Error, Result};
use crate::rdf::{self, Dataset, Format, Iri, Term};

type Ask = dyn Fn(&Iri, &str) -> Result<Solutions> + Send + Sync;
type Fetch = dyn Fn(&Iri) -> Result<Document> + Send + Sync;

/// Answers the `SERVICE` patterns of a query (see [`super::QueryOptions::service`]). Two of them are equal if
/// one is a clone of the other.
#[derive(Clone)]
pub struct Service(Arc<Ask>);

impl Service {
    /// `ask` gets the IRI of the service and the text of a `SELECT` query, and returns its solutions. A
    /// variable that they do not have counts as unbound, and one that was not asked for does not count.
    /// Its error ends the query, unless the pattern is `SILENT` and the error is not `Cancelled`.
    pub fn new(ask: impl Fn(&Iri, &str) -> Result<Solutions> + Send + Sync + 'static) -> Service {
        Service(Arc::new(ask))
    }
}

/// Fetches the documents of `LOAD` in an update (see [`super::UpdateOptions::load`]). Two of them are equal if
/// one is a clone of the other.
#[derive(Clone)]
pub struct Loader(Arc<Fetch>);

impl Loader {
    /// `fetch` gets the IRI of the document. Its error ends the update, unless the operation is `SILENT` and
    /// the error is not `Cancelled`.
    pub fn new(fetch: impl Fn(&Iri) -> Result<Document> + Send + Sync + 'static) -> Loader {
        Loader(Arc::new(fetch))
    }

    pub(super) fn fetch(&self, iri: &Iri) -> Result<Dataset> {
        let document = (self.0)(iri);
        cancel::poll();
        match document? {
            Document::Text(text, format) => rdf::parse_dataset(&text, format, Some(iri.as_str())),
            Document::Dataset(dataset) => Ok(dataset),
        }
    }
}

/// What a [`Loader`] returns.
#[derive(Clone, Debug)]
pub enum Document {
    /// A document in a format. Its relative IRIs are resolved against the IRI that it was loaded from.
    Text(String, Format),
    /// What was read already, for example with other options, or the dataset of a snapshot
    /// ([`crate::rdf::to_dataset`]). Its blank nodes are new ones in the workspace, too.
    Dataset(Dataset),
}

impl fmt::Debug for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Service(..)")
    }
}

impl fmt::Debug for Loader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Loader(..)")
    }
}

impl PartialEq for Service {
    fn eq(&self, other: &Service) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl PartialEq for Loader {
    fn eq(&self, other: &Loader) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Service {}
impl Eq for Loader {}

/// The most solutions that one request has values of.
const BLOCK: usize = 100;

/// A compiled `SERVICE` pattern.
#[derive(Clone, Debug)]
pub(crate) struct Call {
    pub(crate) service: PTerm,
    pub(crate) silent: bool,
    /// The variables that the pattern can bind.
    pub(crate) vars: Vec<(Var, Slot)>,
    prologue: String,
    /// The query for the pattern, without values.
    text: String,
    /// What a `SERVICE` inside `EXISTS` needs.
    pub(crate) inside: Option<Box<Inside>>,
    /// Whether it is all that an `OPTIONAL` has, and the filters of that.
    pub(crate) optional: bool,
    pub(crate) condition: Option<CExpr>,
}

/// The pattern of a `SERVICE` inside `EXISTS`, which replaces variables in it by their values.
#[derive(Clone, Debug)]
pub(crate) struct Inside {
    pub(crate) group: Group,
    /// All variables of the pattern, also those that it does not bind.
    pub(crate) names: Vec<(Var, Slot)>,
}

impl Call {
    pub(crate) fn new(
        service: PTerm,
        silent: bool,
        vars: Vec<(Var, Slot)>,
        prologue: &str,
        group: &str,
    ) -> Call {
        let text = select(prologue, vars.iter().map(|(v, _)| v), group);
        Call {
            service,
            silent,
            vars,
            prologue: prologue.into(),
            text,
            inside: None,
            optional: false,
            condition: None,
        }
    }
}

/// The query for a pattern.
fn select<'v>(prologue: &str, vars: impl Iterator<Item = &'v Var>, group: &str) -> String {
    let mut text = format!("{prologue}SELECT");
    let start = text.len();
    for v in vars {
        text.extend([" ?", v]);
    }
    if text.len() == start {
        text.push_str(" *");
    }
    text + " WHERE " + group
}

/// A request for solutions of a block: the variables with values, by their place in [`Call::vars`], and the
/// values, each combination once.
struct Request {
    service: Tid,
    bound: Vec<usize>,
    values: Vec<Vec<Tid>>,
    seen: HashSet<Vec<Tid>>,
}

/// The solutions of the elements before a `SERVICE`, block by block, and the answers to them.
pub(super) struct Calls<'q> {
    call: &'q Call,
    block: Vec<Row>,
    /// Which one of `answers` each solution of the block goes with, once the service was asked.
    asked: Vec<usize>,
    /// Values of [`Call::vars`].
    answers: Vec<Vec<Vec<Tid>>>,
    /// The solution whose turn it is, the answer that it meets next, and whether one has agreed with it.
    row: usize,
    next: usize,
    matched: bool,
}

impl<'q> Calls<'q> {
    pub(super) fn new(call: &'q Call) -> Calls<'q> {
        Calls {
            call,
            block: Vec::new(),
            asked: Vec::new(),
            answers: Vec::new(),
            row: 0,
            next: 0,
            matched: false,
        }
    }

    /// Adds a solution to the block; whether it is full.
    pub(super) fn gather(&mut self, row: Row) -> bool {
        self.block.push(row);
        self.block.len() == BLOCK
    }

    /// Whether there are solutions that no service was asked for.
    pub(super) fn waits(&self) -> bool {
        !self.block.is_empty() && self.asked.is_empty()
    }

    /// Asks for the solutions of the block.
    pub(super) fn ask(&mut self, ev: &mut Eval<'_>) -> Boxed<()> {
        let mut requests: Vec<Request> = Vec::new();
        let mut index: HashMap<(Tid, Vec<usize>), usize> = HashMap::new();
        let given = self.given(ev)?;
        let mut text = Cow::Borrowed(self.call.text.as_str());
        if let Some(inside) = &self.call.inside
            && !given.is_empty()
        {
            let names = inside.names.iter().map(|(v, _)| v);
            let group = substituted(&inside.group, &given, names);
            let vars = self.call.vars.iter().map(|(v, _)| v);
            let vars = vars.filter(|v| !given.contains_key(*v));
            text = select(&self.call.prologue, vars, &group).into();
        }
        for row in &self.block {
            let service = ev.resolve(row, self.call.service).unwrap_or(UNBOUND);
            let (mut bound, mut values) = (Vec::new(), Vec::new());
            for (i, (v, slot)) in self.call.vars.iter().enumerate() {
                if given.contains_key(v) {
                    continue;
                }
                let value = ev.lookup(row, *slot);
                // A blank node of ours means nothing elsewhere.
                if value.is_bound() && !ev.store.term(value)?.has_blank() {
                    bound.push(i);
                    values.push(value);
                }
            }
            let request = *index.entry((service, bound.clone())).or_insert_with(|| {
                requests.push(Request {
                    service,
                    bound,
                    values: Vec::new(),
                    seen: HashSet::new(),
                });
                requests.len() - 1
            });
            self.asked.push(request);
            let request = &mut requests[request];
            if request.seen.insert(values.clone()) {
                request.values.push(values);
            }
        }
        for request in &requests {
            self.answers.push(self.answer(request, &text, &given, ev)?);
        }
        Ok(())
    }

    /// The values that an enclosing `EXISTS` puts into the pattern. A blank node of ours means nothing
    /// elsewhere, so its variable stays.
    fn given(&self, ev: &Eval<'_>) -> Boxed<HashMap<Var, Term>> {
        let mut given = HashMap::new();
        for (v, slot) in self.call.inside.iter().flat_map(|inside| &inside.names) {
            let value = ev.substituted(*slot);
            if value.is_bound() {
                let term = ev.store.term(value)?;
                if !term.has_blank() {
                    given.insert(v.clone(), term);
                }
            }
        }
        Ok(given)
    }

    fn answer(
        &self,
        request: &Request,
        text: &str,
        given: &HashMap<Var, Term>,
        ev: &mut Eval<'_>,
    ) -> Boxed<Vec<Vec<Tid>>> {
        let vars = &self.call.vars;
        let solutions = match self.solutions(request, text, given, ev) {
            Ok(solutions) => solutions,
            Err(e) if self.call.silent && !matches!(*e, Error::Cancelled { .. }) => {
                return Ok(vec![vec![UNBOUND; vars.len()]]);
            }
            Err(e) => return Err(e),
        };
        ev.check_size(solutions.len() as u64)?;
        let place = |v: &Var| {
            let mut names = solutions.variables.iter();
            names.position(|name| **name == **v && !given.contains_key(v))
        };
        let places: Vec<Option<usize>> = vars.iter().map(|(v, _)| place(v)).collect();
        let mut blanks: HashMap<Arc<str>, Term> = HashMap::new();
        let mut answers = Vec::with_capacity(solutions.len());
        for row in &solutions.rows {
            ev.store.tick();
            let values = places.iter().map(|place| {
                let Some(term) = place.and_then(|i| row[i].as_ref()) else {
                    return UNBOUND;
                };
                let term = term.map_blanks(&mut |label| {
                    let new = || Term::blank_unchecked(ev.fresh_blank());
                    Some(blanks.entry(label.clone()).or_insert_with(new).clone())
                });
                ev.store.intern(&term)
            });
            answers.push(values.collect());
        }
        Ok(answers)
    }

    fn solutions(
        &self,
        request: &Request,
        text: &str,
        given: &HashMap<Var, Term>,
        ev: &mut Eval<'_>,
    ) -> Boxed<Solutions> {
        let name = request.service.is_bound();
        let name = name.then(|| ev.store.term(request.service)).transpose()?;
        let Some(Term::Iri(service)) = name else {
            let name = name.map_or("a variable without a value".into(), |t| t.to_string());
            return Err(Box::new(Error::InvalidArgument(format!(
                "a SERVICE is named by an IRI, not by {name}"
            ))));
        };
        let mut text = text.to_string();
        if !request.bound.is_empty() {
            text.push_str("\nVALUES (");
            for (i, &var) in request.bound.iter().enumerate() {
                let space = if i == 0 { "" } else { " " };
                let _ = write!(text, "{space}?{}", self.call.vars[var].0);
            }
            text.push_str(") {");
            for row in &request.values {
                text.push_str("\n  (");
                for (i, &value) in row.iter().enumerate() {
                    let space = if i == 0 { "" } else { " " };
                    let _ = write!(text, "{space}{}", ev.store.term(value)?);
                }
                text.push(')');
            }
            text.push_str("\n}");
        }
        let Some(Service(ask)) = &ev.settings.service else {
            unreachable!("only a query with a service has calls");
        };
        if let Some(trace) = &mut ev.store.trace {
            trace.count(self.call, 0, 1);
            let sent = request.bound.iter().map(|&i| self.call.vars[i].1);
            let names = self.call.inside.iter().flat_map(|inside| &inside.names);
            let replaced = names.filter(|(v, _)| given.contains_key(v));
            trace.asked(self.call, sent, replaced.map(|&(_, slot)| slot));
        }
        let solutions = ask(&service, &text);
        cancel::poll();
        Ok(solutions?)
    }

    /// Adds the next `want` solutions that the block leads to, or all that are left.
    pub(super) fn fill(&mut self, want: usize, out: &mut Vec<Row>, ev: &mut Eval<'_>) -> Boxed<()> {
        let end = out.len().saturating_add(want);
        while out.len() < end {
            let Some(row) = self.block.get_mut(self.row) else {
                *self = Calls::new(self.call);
                break;
            };
            ev.store.tick();
            let Some(answer) = self.answers[self.asked[self.row]].get(self.next) else {
                if self.call.optional && !self.matched {
                    out.push(std::mem::replace(row, Row::new(Vec::new())));
                }
                (self.row, self.next, self.matched) = (self.row + 1, 0, false);
                continue;
            };
            self.next += 1;
            let agrees = self
                .call
                .vars
                .iter()
                .zip(answer)
                .all(|(&(_, slot), &value)| {
                    let known = ev.lookup(row, slot);
                    known == value || !known.is_bound() || !value.is_bound()
                });
            if !agrees {
                continue;
            }
            let mut joined = row.renewed();
            for (&(_, slot), &value) in self.call.vars.iter().zip(answer) {
                if !ev.lookup(row, slot).is_bound() {
                    joined[slot] = value;
                }
            }
            if let Some(f) = &self.call.condition {
                let holds = ev.ebv_of(f, &mut joined)?;
                if let Some(trace) = &mut ev.store.trace {
                    trace.count(f, u64::from(holds), 0);
                }
                if !holds {
                    continue;
                }
            }
            self.matched = true;
            out.push(joined);
        }
        Ok(())
    }
}
