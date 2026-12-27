//! What in the data can make a query of a shape fail, whatever its solutions are: an edge that is no
//! triple ([`crate::rdf::check`]), and a triple term so deep that one around it is nested beyond the
//! limit.
//!
//! Whether a query comes to such an edge depends on more than the triples that its solutions need, which
//! [`Prebound::reads`] tells. A branch of a `UNION` is evaluated on its own, whatever the patterns after
//! it bind; the order of the patterns of a group follows from the numbers of neighbors, also over
//! predicates that nobody asks for; and an `ASK` stops at the first solution. So a version with a hazard
//! is always validated from scratch. A graph of RDF alone has none, but for terms near the limit of
//! nesting. Their number is counted once and then follows the changes.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::cancel::Ticker;
use crate::graph::Snapshot;
use crate::rdf::check::Ends;
use crate::rdf::{Graphs, MAX_NESTING, iri};
use crate::sparql::prebound::Prebound;
use crate::sparql::store::nesting;
use crate::symbols::{Handle, NamesView};

/// The hazards of the queries of a shapes graph.
#[derive(Clone, Debug)]
pub(crate) struct Hazards {
    /// The predicates of the triples that the queries may read (`None`: any).
    predicates: Option<BTreeSet<Arc<str>>>,
    /// The most levels of triple terms that a term can have without becoming too deep in a query.
    levels: usize,
    /// Whether a constant has more, so that a query can fail on any data.
    always: bool,
}

impl Hazards {
    pub(crate) fn new() -> Hazards {
        Hazards {
            predicates: Some(BTreeSet::new()),
            levels: usize::MAX,
            always: false,
        }
    }

    /// Adds those of `query` with these values for its parameters.
    pub(crate) fn add<'a>(&mut self, query: &Prebound, values: impl Iterator<Item = &'a Arc<str>>) {
        match (&mut self.predicates, &query.predicates) {
            (Some(all), Some(more)) => all.extend(more.iter().cloned()),
            (all, _) => *all = None,
        }
        if query.triple_terms > 0 {
            let levels = MAX_NESTING.saturating_sub(query.triple_terms);
            let deepest = values.map(|v| nesting(v)).max().unwrap_or(0);
            self.levels = self.levels.min(levels);
            self.always |= deepest.max(query.nesting) > levels;
        }
    }

    /// Why a version with `n` hazards is validated from scratch.
    pub(crate) fn reason(&self, n: u64) -> String {
        if self.always {
            return "a query can fail on any data: a constant in it is nested nearly as deep as a triple \
                    term may be"
                .into();
        }
        format!(
            "a query can fail wherever it is evaluated: {n} of the edges that it may read are no triples \
             or have a term nested nearly as deep as a triple term may be"
        )
    }

    /// Whether the parallel edge from `s` to `o` with this key is one.
    fn has(&self, version: &mut Version<'_>, s: Handle, o: Handle, key: &str) -> bool {
        let Some(p) = version.graphs.predicate_of(key) else {
            return false;
        };
        let read = self.predicates.as_ref().is_none_or(|all| all.contains(p));
        let (names, ends) = (&version.names, &mut version.ends);
        read && !(iri::is_absolute(p) && ends.fit(names, s, o))
            || self.levels < MAX_NESTING && nesting(names.get(o)) > self.levels
    }

    /// How many the edges from `s` to `o` have.
    fn between(&self, version: &mut Version<'_>, s: Handle, o: Handle) -> u64 {
        let state = version.snapshot.state();
        if !state.contains(s) || !state.contains(o) {
            return 0;
        }
        let records = state.edge_attr_map((s, o));
        let keys = records.into_iter().flat_map(|r| r.keys());
        keys.filter(|key| self.has(version, s, o, key)).count() as u64
    }

    /// How many the data graph has.
    pub(crate) fn count(&self, snapshot: &Snapshot, graphs: &Graphs) -> u64 {
        let ticker = Ticker::new();
        let mut version = Version::new(snapshot, graphs);
        let mut count = u64::from(self.always);
        let state = snapshot.state();
        state.nodes.for_each(|h, _| {
            for a in state.out(h as Handle) {
                ticker.tick();
                count += self.between(&mut version, h as Handle, a.node);
            }
        });
        count
    }

    /// How many `new` has, if `old` has `before` and the two differ between these nodes alone.
    pub(crate) fn follow(
        &self,
        before: u64,
        [old, new]: [&Snapshot; 2],
        changed: &BTreeSet<(Handle, Handle)>,
        graphs: &Graphs,
    ) -> u64 {
        let ticker = Ticker::new();
        let [mut was, mut is] = [old, new].map(|s| Version::new(s, graphs));
        changed.iter().fold(before, |count, &(s, o)| {
            ticker.tick();
            count + self.between(&mut is, s, o) - self.between(&mut was, s, o)
        })
    }
}

/// The edges of a version, and what is known of its nodes.
struct Version<'a> {
    snapshot: &'a Snapshot,
    names: NamesView,
    graphs: &'a Graphs,
    ends: Ends,
}

impl<'a> Version<'a> {
    fn new(snapshot: &'a Snapshot, graphs: &'a Graphs) -> Self {
        Version {
            snapshot,
            names: snapshot.names(),
            graphs,
            ends: Ends::default(),
        }
    }
}
