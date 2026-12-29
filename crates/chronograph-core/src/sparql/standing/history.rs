//! What a SPARQL query has returned along a history: [`query_history`].

use super::{StandingQuery, difference};
use crate::rdf::Term;
use crate::spans::{Follow, Moved, QueryHistory, along};
use crate::sparql::QueryOptions;
use crate::{Result, Snapshot, UpdateMode, UpdatePolicy, VersionId};

type Row = Vec<Option<Term>>;

/// The solutions that a SELECT has had in the versions from `since` (the beginning of the history if it is
/// `None`) to `snapshot`, along the line of parents, each with the versions in which it came and went.
///
/// That is what running [`query`](crate::sparql::query()) on every one of these versions gives, as
/// [`crate::query_history`] describes it for the other query language. For an ASK, the spans have no
/// columns and say when the answer was true. `text` and `options` are those of
/// [`standing_query`](crate::sparql::standing_query()), and one such query with the dynamic policy moves
/// along the history.
///
/// ```
/// use chronograph_core::{Graph, sparql};
///
/// let mut graph = Graph::new_multi(true);
/// for (time, update) in [
///     (2023, "INSERT DATA { <urn:ann> <urn:boss> <urn:ben> }"),
///     (2025, "DELETE DATA { <urn:ann> <urn:boss> <urn:ben> }"),
/// ] {
///     sparql::update(&mut graph, update, &Default::default())?;
///     graph.commit_at(update, time)?;
/// }
/// let now = graph.commit("now");
/// let past = sparql::query_history(&now, "SELECT ?b { <urn:ann> <urn:boss> ?b }", &Default::default(), None)?;
/// assert_eq!((past.spans[0].since_time, past.spans[0].until_time), (Some(2023), Some(2025)));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn query_history(
    snapshot: &Snapshot,
    text: &str,
    options: &QueryOptions,
    since: Option<VersionId>,
) -> Result<QueryHistory<Row>> {
    along(snapshot, since, |first| {
        StandingQuery::build_with(first, text, options, UpdatePolicy::Dynamic)
    })
}

impl Follow for StandingQuery {
    type Row = Row;
    type Key = Row;

    fn key(row: &Row) -> Row {
        row.clone()
    }

    fn columns(&self) -> Vec<String> {
        self.variables()
    }

    fn rows(&self) -> Vec<Row> {
        let version = &self.version;
        let rows = difference(std::iter::empty(), version.answer.values(&version.query));
        version.query.solutions(rows.added.into_iter()).rows
    }

    fn next(&self, version: &Snapshot) -> Result<Moved<Self>> {
        let next = self.at(version)?;
        let changes = self.changes(&next)?;
        Ok(Moved {
            query: next,
            added: changes.added.rows,
            removed: changes.removed.rows,
        })
    }

    fn effort(&self) -> (UpdateMode, Option<&String>, u64) {
        let stats = self.stats();
        (stats.mode, stats.reason.as_ref(), stats.work)
    }
}
