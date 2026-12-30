//! The rows that a query has had along a history, and when: [`query_history`].

use std::collections::BTreeMap;

use super::{QueryOptions, StandingOptions, StandingQuery, normal_rows, state};
use crate::attrs::Value;
use crate::codec::put_value;
use crate::error::Result;
use crate::graph::Snapshot;
use crate::spans::{Follow, QueryHistory, along};
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::version::VersionId;

/// The rows that the query `text` has had in the versions from `since` (the beginning of the history
/// if it is `None`) to `snapshot`, along the line of parents, each with the versions in which it came
/// and went.
///
/// That is what running [`query`](crate::query::query()) on every one of these versions gives. A row that
/// goes and comes back has a span for each time. If a result has a row several times, the second one is
/// there as long as there are at least two, and so on. The order of a result does not matter, and with
/// `SKIP` and `LIMIT` the rows are those of the page.
///
/// One [`StandingQuery`] with the dynamic policy moves along the history. So the cost follows what the
/// commits have changed, and not the number of versions times the size of the graph, unless the query
/// is one that has to be evaluated on every version that has changed in what it reads ([`crate::HistoryStats::evaluated`] counts them).
///
/// An error of the query in one of the versions ends the call, and names that version unless it is the
/// first one. For `since`: `UnrelatedLineage` for a
/// version of another lineage, `NotDescendant` for one that is not in the history of `snapshot`.
///
/// ```
/// use std::collections::BTreeMap;
/// use chronograph_core::Graph;
/// use chronograph_core::query::query_history;
///
/// let mut g = Graph::directed();
/// g.add_nodes(["ann", "ben", "cleo"])?;
/// g.add_edge("ann", "ben", 1)?;
/// g.commit_at("ann reports to ben", 2024)?;
/// g.remove_edge("ann", "ben")?;
/// g.add_edge("ann", "cleo", 1)?;
/// let now = g.commit_at("and then to cleo", 2026)?;
///
/// let bosses = query_history(&now, "MATCH (a)-->(b) RETURN b", &BTreeMap::new(), None)?;
/// let years: Vec<_> = bosses.spans.iter().map(|s| (s.since_time, s.until_time)).collect();
/// assert_eq!(years, [(Some(2024), Some(2026)), (Some(2026), None)]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn query_history(
    snapshot: &Snapshot,
    text: &str,
    params: &BTreeMap<String, Value>,
    since: Option<VersionId>,
) -> Result<QueryHistory> {
    query_history_with(snapshot, text, params, since, &QueryOptions::default())
}

/// [`query_history`] with query options applied independently to each version. Those on
/// which a step has more complete rows than [`QueryOptions::max_rows`] are evaluated from scratch.
/// An error in any one of them ends the call.
pub fn query_history_with(
    snapshot: &Snapshot,
    text: &str,
    params: &BTreeMap<String, Value>,
    since: Option<VersionId>,
    options: &QueryOptions,
) -> Result<QueryHistory> {
    let options = StandingOptions::new()
        .with_policy(UpdatePolicy::Dynamic)
        .with_max_rows(options.max_rows);
    along(snapshot, since, key, |first| {
        StandingQuery::build_with(first, text, params, options)
    })
}

/// The values bit by bit, so that `-0.0` is not `0.0`, and NaN is like itself.
fn key(row: &Vec<Value>) -> Vec<u8> {
    let mut out = Vec::new();
    for value in row {
        put_value(&mut out, value);
    }
    out
}

impl Follow for StandingQuery {
    type Row = Vec<Value>;

    fn columns(&self) -> Vec<String> {
        self.columns().to_vec()
    }

    fn rows(&self) -> Vec<Vec<Value>> {
        let names = self.snapshot().names();
        let (rows, _) = state::difference(Vec::new(), normal_rows(&self.inner.data, &names));
        let values = |row: &super::Values| row.iter().map(|v| state::output(v, &names)).collect();
        rows.iter().map(values).collect()
    }

    fn at(&self, version: &Snapshot) -> Result<Self> {
        self.at(version)
    }

    fn changes(&self, next: &Self) -> Result<(Vec<Self::Row>, Vec<Self::Row>)> {
        self.changes(next).map(|c| (c.added, c.removed))
    }

    fn effort(&self) -> (UpdateMode, Option<&String>, u64) {
        let stats = self.stats();
        (stats.mode, stats.reason.as_ref(), stats.work)
    }
}
