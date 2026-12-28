//! The rows that a query has had along a history, and when: [`query_history`].

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::{StandingOptions, StandingQuery, normal_rows, state};
use crate::attrs::Value;
use crate::cancel::Ticker;
use crate::codec::put_value;
use crate::error::Result;
use crate::graph::Snapshot;
use crate::sssp::{UpdateMode, UpdatePolicy};
use crate::version::{VersionId, VersionMeta};

/// Versions that are rebuilt at once, at least.
const STRETCH: usize = 64;

/// A row of a query and the versions of a history that have it: those from `since` on, up to the one
/// before `until`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowSpan {
    /// The values, in the order of the columns.
    pub row: Vec<Value>,
    /// The version with which the row came. For the first version that was looked at, it may have been
    /// there before.
    pub since: VersionId,
    /// The version with which it went, or `None` if the last version still has it.
    pub until: Option<VersionId>,
    /// The time of `since`: its timestamp, or that of its nearest ancestor with one.
    pub since_time: Option<i64>,
    /// The time of `until`.
    pub until_time: Option<i64>,
}

/// How a [`QueryHistory`] came about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct HistoryStats {
    /// Versions of the history that were looked at.
    pub versions: u64,
    /// Those to which the result was moved by what had changed.
    pub incremental: u64,
    /// Those for which the query was evaluated from scratch, the first one included.
    pub evaluated: u64,
    /// The reason of the first of these evaluations after the first version, if there was one.
    pub reason: Option<String>,
    /// Work units, as [`super::StandingStats::work`] counts them.
    pub work: u64,
}

/// What a query has returned in the versions of a history ([`query_history`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryHistory {
    /// Column names.
    pub columns: Vec<String>,
    /// The rows with their versions, in the order in which they came. Those that came with one version
    /// are in the order of [`super::QueryChanges`].
    pub spans: Vec<RowSpan>,
    /// How this came about.
    pub stats: HistoryStats,
}

/// The rows that the query `text` has had in the versions from `since` (the beginning of the history
/// if it is `None`) to `snapshot`, along the line of parents, each with the versions in which it came
/// and went.
///
/// That is what running [`super::query`] on every one of these versions gives. A row that goes and comes
/// back has a span for each time. If a result has a row several times, the second one is there as long
/// as there are at least two, and so on. The order of a result does not matter, and with `SKIP` and
/// `LIMIT` the rows are those of the page.
///
/// One [`StandingQuery`] with the dynamic policy moves along the history. So the cost follows what the
/// commits have changed, and not the number of versions times the size of the graph, unless the query
/// is one that has to be evaluated on every version ([`HistoryStats::evaluated`] counts them).
///
/// An error of the query in one of the versions ends the call. For `since`: `UnrelatedLineage` for a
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
    let ticker = Ticker::new();
    let first = since.map(|v| snapshot.find_version(v)).transpose()?;
    let parents = std::iter::successors(Some(&snapshot.inner.meta), |v| v.parent.as_ref());
    let mut line: Vec<&Arc<VersionMeta>> = Vec::new();
    for version in parents {
        ticker.tick();
        line.push(version);
        if first.is_some_and(|first| Arc::ptr_eq(first, version)) {
            break;
        }
    }
    line.reverse();

    // The versions are rebuilt from the last one back, and the query goes forward. So the last version
    // of each stretch is kept, and then those of one stretch at a time: not all of them at once.
    let stretch = line.len().isqrt().max(STRETCH);
    let mut ends = Vec::new();
    let mut version = snapshot.clone();
    for versions in line.chunks(stretch).rev() {
        version = version.rewind(versions[versions.len() - 1]);
        ends.push(version.clone());
    }
    let mut spans = Spans::default();
    let mut standing: Option<StandingQuery> = None;
    for versions in line.chunks(stretch) {
        let mut version = ends.pop().expect("one for each stretch");
        let mut rebuilt = Vec::with_capacity(versions.len());
        for meta in versions.iter().rev() {
            version = version.rewind(meta);
            rebuilt.push(version.clone());
        }
        while let Some(version) = rebuilt.pop() {
            standing = Some(spans.go_on(standing, &version, text, params)?);
        }
    }
    let columns = standing.map(|q| q.columns().to_vec()).unwrap_or_default();
    Ok(QueryHistory {
        columns,
        spans: spans.all,
        stats: spans.stats,
    })
}

/// The spans up to some version.
#[derive(Default)]
struct Spans {
    all: Vec<RowSpan>,
    /// Those that have not ended, by their row: the latest one last.
    open: HashMap<Vec<u8>, Vec<usize>>,
    stats: HistoryStats,
}

impl Spans {
    /// The query on the next version, whose rows come and go here.
    fn go_on(
        &mut self,
        standing: Option<StandingQuery>,
        version: &Snapshot,
        text: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<StandingQuery> {
        let time = version.inner.meta.time();
        let (next, added, removed) = match standing {
            None => {
                let options = StandingOptions::new().with_policy(UpdatePolicy::Dynamic);
                let first = StandingQuery::build_with(version, text, params, options)?;
                let names = version.names();
                let (rows, _) = state::difference(&[], &normal_rows(&first.inner.data, &names));
                let rows = rows.iter();
                let rows = rows.map(|row| row.iter().map(|v| state::output(v, &names)).collect());
                let rows: Vec<Vec<Value>> = rows.collect();
                (first, rows, Vec::new())
            }
            Some(before) => {
                let next = before.at(version)?;
                let changes = before.changes(&next)?;
                (next, changes.added, changes.removed)
            }
        };
        let stats = &mut self.stats;
        stats.versions += 1;
        stats.work += next.stats().work;
        match next.mode() {
            UpdateMode::Incremental => stats.incremental += 1,
            _ => stats.evaluated += 1,
        }
        if stats.reason.is_none() {
            stats.reason.clone_from(&next.stats().reason);
        }
        for row in removed {
            let open = self.open.get_mut(&encoded(&row));
            let span = open.and_then(Vec::pop).expect("a row that goes was there");
            self.all[span].until = Some(version.version_id());
            self.all[span].until_time = time;
        }
        for row in added {
            let open = self.open.entry(encoded(&row)).or_default();
            open.push(self.all.len());
            self.all.push(RowSpan {
                row,
                since: version.version_id(),
                until: None,
                since_time: time,
                until_time: None,
            });
        }
        Ok(next)
    }
}

/// The row as a key: equal exactly for rows whose values are, bit by bit.
fn encoded(row: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in row {
        put_value(&mut out, value);
    }
    out
}
