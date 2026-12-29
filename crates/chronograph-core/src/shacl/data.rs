//! Triple access to the data graph of a validation: the triples of a snapshot's graphs, or what a
//! reasoner entails from them.

use std::cell::RefCell;
use std::sync::Arc;

use crate::attrs::Attrs;
use crate::cancel;
use crate::datalog::Facts;
use crate::error::Result;
use crate::graph::Snapshot;
use crate::ontology::{Reasoner, is_rdf};
use crate::rdf::Graphs;
use crate::rdf::check::{Ends, Refused};
use crate::rdf::iri;
use crate::sparql::prebound::Runner;
use crate::symbols::{Handle, NamesView};

/// A data graph. `work` counters count the adjacency entries or facts examined.
pub(crate) enum Data<'a> {
    /// The triples of graphs of a snapshot.
    Asserted(Asserted<'a>),
    /// The entailments of a reasoner.
    Entailed(Entailed<'a>),
}

/// Calls the method of the variant.
macro_rules! read {
    ($data:expr, $method:ident($($arg:expr),*)) => {
        match $data {
            Data::Asserted(d) => d.$method($($arg),*),
            Data::Entailed(d) => d.$method($($arg),*),
        }
    };
}

impl Data<'_> {
    /// The same data for SPARQL queries. Their engine reads snapshots, so entailments are written into
    /// one of its own first.
    pub(crate) fn runner(&self) -> Result<Runner> {
        match self {
            Data::Asserted(d) => Ok(Runner::new(d.snapshot, d.graphs)),
            Data::Entailed(d) => {
                let graphs = d.reasoner.graphs();
                let into = graphs.iter().next().flatten();
                let written = d.reasoner.materialize_into(into, "")?;
                Ok(Runner::new(&written, graphs))
            }
        }
    }

    /// `InvalidArgument` if an edge was read that is no triple ([`crate::rdf::check`]). (A reasoner has
    /// checked those that it reads.)
    pub(crate) fn check(&self) -> Result<()> {
        match self {
            Data::Asserted(d) => d.refused.borrow().check(),
            Data::Entailed(_) => Ok(()),
        }
    }

    /// The objects of the triples `(s, p, ?)`, sorted by node ID.
    pub(crate) fn objects(&self, s: &str, p: &str, work: &mut u64) -> Vec<Arc<str>> {
        self.objects_within(s, p, work, u64::MAX)
    }

    /// The subjects of the triples `(?, p, o)`, sorted by node ID.
    pub(crate) fn subjects(&self, o: &str, p: &str, work: &mut u64) -> Vec<Arc<str>> {
        self.subjects_within(o, p, work, u64::MAX)
    }

    /// [`Data::objects`], but only some of them if `work` passes `limit`: then the scan stops.
    pub(crate) fn objects_within(
        &self,
        s: &str,
        p: &str,
        work: &mut u64,
        limit: u64,
    ) -> Vec<Arc<str>> {
        read!(self, objects(s, p, work, limit))
    }

    /// [`Data::subjects`], but only some of them if `work` passes `limit`: then the scan stops.
    pub(crate) fn subjects_within(
        &self,
        o: &str,
        p: &str,
        work: &mut u64,
        limit: u64,
    ) -> Vec<Arc<str>> {
        read!(self, subjects(o, p, work, limit))
    }

    /// Whether some triple `(s, p, ?)` exists.
    pub(crate) fn has_object(&self, s: &str, p: &str, work: &mut u64) -> bool {
        !self.objects(s, p, work).is_empty()
    }

    /// Whether some triple `(?, p, o)` exists.
    pub(crate) fn has_subject(&self, o: &str, p: &str, work: &mut u64) -> bool {
        !self.subjects(o, p, work).is_empty()
    }

    /// Every triple `(s, ?p, ?o)` as `(p, o)`, sorted.
    pub(crate) fn out_triples(&self, s: &str, work: &mut u64) -> Vec<(Arc<str>, Arc<str>)> {
        read!(self, out_triples(s, work))
    }

    /// Every triple with predicate `p` as `(s, o)`, sorted.
    pub(crate) fn with_predicate(&self, p: &str, work: &mut u64) -> Vec<(Arc<str>, Arc<str>)> {
        read!(self, with_predicate(p, work))
    }
}

/// The RDF triples that a reasoner entails, read from the relation that holds them, so that a version
/// needs no index of its own here either.
///
/// Every node has the superclasses of its classes as types, because each profile has a rule for it
/// (`rdfs9`, `cax-sco`).
pub(crate) struct Entailed<'a> {
    reasoner: &'a Reasoner,
    facts: Facts<'a>,
}

/// The column orders in which the facts `(subject, predicate, object)` are scanned.
const SPO: [usize; 3] = [0, 1, 2];
const POS: [usize; 3] = [1, 2, 0];

impl<'a> Entailed<'a> {
    pub(crate) fn new(reasoner: &'a Reasoner) -> Self {
        let facts = reasoner.triple_facts();
        Entailed { reasoner, facts }
    }

    /// Calls `f` for every fact that begins with `prefix` in the column order `order`, with its other
    /// columns.
    fn scan(&self, order: &[usize], prefix: &[&str], work: &mut u64, f: impl FnMut(&[u32])) {
        self.scan_within(order, prefix, work, u64::MAX, f);
    }

    /// [`Entailed::scan`] until `work` passes `limit`.
    fn scan_within(
        &self,
        order: &[usize],
        prefix: &[&str],
        work: &mut u64,
        limit: u64,
        mut f: impl FnMut(&[u32]),
    ) {
        let ids: Option<Vec<u32>> = prefix.iter().map(|s| self.facts.id(s)).collect();
        if let Some(ids) = ids {
            self.facts.scan(order, &ids, |fact| {
                cancel::poll();
                *work += 1;
                f(&fact[ids.len()..]);
                *work <= limit
            });
        }
    }

    /// A value of a fact. The rules read node IDs and compute nothing.
    fn node(&self, id: u32) -> &'a Arc<str> {
        self.facts.string(id).expect("a node ID")
    }

    /// Whether the triple `(s, p, o)` exists.
    pub(crate) fn contains(&self, s: &str, p: &str, o: &str, work: &mut u64) -> bool {
        let mut found = false;
        self.scan(&SPO, &[s, p, o], work, |_| found = is_rdf(s, p));
        found
    }

    fn objects(&self, s: &str, p: &str, work: &mut u64, limit: u64) -> Vec<Arc<str>> {
        let mut out = Vec::new();
        if is_rdf(s, p) {
            let add = |o: &[u32]| out.push(self.node(o[0]).clone());
            self.scan_within(&SPO, &[s, p], work, limit, add);
        }
        out.sort_unstable();
        out
    }

    fn subjects(&self, o: &str, p: &str, work: &mut u64, limit: u64) -> Vec<Arc<str>> {
        let mut out = Vec::new();
        let add = |s: &[u32]| out.push(self.node(s[0]).clone());
        self.scan_within(&POS, &[p, o], work, limit, add);
        out.retain(|s| is_rdf(s, p));
        out.sort_unstable();
        out
    }

    fn out_triples(&self, s: &str, work: &mut u64) -> Vec<(Arc<str>, Arc<str>)> {
        let mut out = Vec::new();
        self.scan(&SPO, &[s], work, |po| {
            out.push((self.node(po[0]).clone(), self.node(po[1]).clone()));
        });
        out.retain(|(p, _)| is_rdf(s, p));
        out.sort_unstable();
        out
    }

    fn with_predicate(&self, p: &str, work: &mut u64) -> Vec<(Arc<str>, Arc<str>)> {
        let mut out = Vec::new();
        self.scan(&POS, &[p], work, |os| {
            out.push((self.node(os[1]).clone(), self.node(os[0]).clone()));
        });
        out.retain(|(s, _)| is_rdf(s, p));
        out.sort_unstable();
        out
    }
}

/// The triples of a selection of the graphs of the dataset that a snapshot holds, read straight from
/// the persistent adjacency, so every version is read without an index of its own.
pub(crate) struct Asserted<'a> {
    snapshot: &'a Snapshot,
    names: NamesView,
    graphs: &'a Graphs,
    ends: RefCell<Ends>,
    refused: RefCell<Refused>,
}

impl<'a> Asserted<'a> {
    pub(crate) fn new(snapshot: &'a Snapshot, graphs: &'a Graphs) -> Self {
        Asserted {
            snapshot,
            names: snapshot.names(),
            graphs,
            ends: RefCell::default(),
            refused: RefCell::default(),
        }
    }

    /// Whether the edge from `s` to `o` has a triple with the predicate `p`. One that fits and is no
    /// triple is left out, and [`Data::check`] tells.
    fn holds(&self, s: Handle, p: &str, o: Handle, records: Option<&Arc<Attrs>>) -> bool {
        let Some(records) = records.filter(|r| self.graphs.hold(r, p)) else {
            return false;
        };
        let fits = self.ends.borrow_mut().fit(&self.names, s, o);
        if !fits {
            let of_p = |key: &&Arc<str>| self.graphs.predicate_of(key) == Some(p);
            for key in records.keys().filter(of_p) {
                self.refused.borrow_mut().add(&self.names, s, o, key);
            }
        }
        fits
    }

    fn objects(&self, s: &str, p: &str, work: &mut u64, limit: u64) -> Vec<Arc<str>> {
        let Some(h) = self.snapshot.find(s) else {
            return Vec::new();
        };
        let state = self.snapshot.state();
        let mut out = Vec::new();
        for a in state.out(h) {
            cancel::poll();
            *work += 1;
            if *work > limit {
                break;
            }
            if self.holds(h, p, a.node, state.edge_attr_map((h, a.node))) {
                out.push(self.names.arc(a.node));
            }
        }
        out
    }

    fn subjects(&self, o: &str, p: &str, work: &mut u64, limit: u64) -> Vec<Arc<str>> {
        let Some(h) = self.snapshot.find(o) else {
            return Vec::new();
        };
        let state = self.snapshot.state();
        let mut out = Vec::new();
        for a in state.inc(h) {
            cancel::poll();
            *work += 1;
            if *work > limit {
                break;
            }
            if self.holds(a.node, p, h, state.edge_attr_map((a.node, h))) {
                out.push(self.names.arc(a.node));
            }
        }
        out
    }

    fn out_triples(&self, s: &str, work: &mut u64) -> Vec<(Arc<str>, Arc<str>)> {
        let Some(h) = self.snapshot.find(s) else {
            return Vec::new();
        };
        let state = self.snapshot.state();
        let mut out = Vec::new();
        for a in state.out(h) {
            cancel::poll();
            *work += 1;
            if let Some(records) = state.edge_attr_map((h, a.node)) {
                for key in records.keys() {
                    let Some(p) = self.graphs.predicate_of(key) else {
                        continue;
                    };
                    if iri::is_absolute(p) && self.ends.borrow_mut().fit(&self.names, h, a.node) {
                        out.push((Arc::from(p), self.names.arc(a.node)));
                    } else {
                        self.refused.borrow_mut().add(&self.names, h, a.node, key);
                    }
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// One pass over the whole graph.
    fn with_predicate(&self, p: &str, work: &mut u64) -> Vec<(Arc<str>, Arc<str>)> {
        let state = self.snapshot.state();
        let mut out = Vec::new();
        state.nodes.for_each(|h, _| {
            let h = h as Handle;
            for a in state.out(h) {
                cancel::poll();
                *work += 1;
                if self.holds(h, p, a.node, state.edge_attr_map((h, a.node))) {
                    out.push((self.names.arc(h), self.names.arc(a.node)));
                }
            }
        });
        cancel::stable_sort_by(&mut out, Ord::cmp);
        out
    }

    /// The predicates of the data graph's triples stored on the edge `(u, v)`, sorted.
    pub(crate) fn predicates_between(&self, u: Handle, v: Handle) -> Vec<Arc<str>> {
        let state = self.snapshot.state();
        if !state.contains(u) || !state.contains(v) {
            return Vec::new();
        }
        let Some(records) = state.edge_attr_map((u, v)) else {
            return Vec::new();
        };
        let mut out: Vec<Arc<str>> = records
            .keys()
            .filter_map(|k| self.graphs.predicate_of(k).map(Arc::from))
            .collect();
        out.sort();
        out.dedup();
        out
    }
}
