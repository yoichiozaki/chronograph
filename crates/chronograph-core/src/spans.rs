//! The rows that a query has had along a history, and when: [`along`], of which
//! [`crate::query_history`] and [`crate::sparql::query_history`] are made.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use crate::attrs::Value;
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::sssp::UpdateMode;
use crate::version::{VersionId, VersionMeta};

/// Versions that are rebuilt at once, at least.
const STRETCH: usize = 64;

/// Keep just the current index between targets, not a version of it per feed.
pub(crate) fn timeline<I: Clone, C>(
    index: &I,
    versions: &[Snapshot],
    at: fn(&I, &Snapshot) -> Result<I>,
    changes: fn(&I, &I) -> Result<C>,
) -> Result<Vec<C>> {
    let mut current = index.clone();
    let mut feeds = Vec::with_capacity(versions.len());
    for version in versions {
        let context = |error| match error {
            Error::NotDescendant { .. } => error,
            _ => Error::AtVersion {
                version: version.version_id(),
                source: Box::new(error),
            },
        };
        let next = at(&current, version).map_err(context)?;
        feeds.push(changes(&current, &next).map_err(context)?);
        current = next;
    }
    Ok(feeds)
}

/// A row of a query and the versions of a history that have it: those from `since` on, up to the one
/// before `until`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowSpan<R = Vec<Value>> {
    /// The values, in the order of the columns.
    pub row: R,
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
    /// Work units, as the `work` of the stats of a standing query counts them.
    pub work: u64,
}

/// What a query has returned in the versions of a history ([`crate::query_history`],
/// [`crate::sparql::query_history`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryHistory<R = Vec<Value>> {
    /// The names of the columns.
    pub columns: Vec<String>,
    /// The rows with their versions, in the order in which they came. Those that came with one version
    /// are in the order of a change feed.
    pub spans: Vec<RowSpan<R>>,
    /// How this came about.
    pub stats: HistoryStats,
}

/// A query that moves from version to version.
pub(crate) trait Follow: Sized {
    type Row;
    type Key: Eq + Hash;

    /// What two rows have in common exactly if they are equal.
    fn key(row: &Self::Row) -> Self::Key;

    fn columns(&self) -> Vec<String>;

    /// All rows of the result, in the order of a change feed.
    fn rows(&self) -> Vec<Self::Row>;

    /// The query on the next version.
    fn next(&self, version: &Snapshot) -> Result<Moved<Self>>;

    /// How this version was obtained, why it was evaluated from scratch, and the work.
    fn effort(&self) -> (UpdateMode, Option<&String>, u64);
}

/// A query on another version, with the rows that came and those that went.
pub(crate) struct Moved<Q: Follow> {
    pub(crate) query: Q,
    pub(crate) added: Vec<Q::Row>,
    pub(crate) removed: Vec<Q::Row>,
}

/// The rows that the query that `build` makes has had in the versions from `since` (the beginning of the
/// history if it is `None`) to `snapshot`, along the line of parents.
pub(crate) fn along<Q: Follow>(
    snapshot: &Snapshot,
    since: Option<VersionId>,
    build: impl FnOnce(&Snapshot) -> Result<Q>,
) -> Result<QueryHistory<Q::Row>> {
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
    let mut spans = Spans::<Q> {
        all: Vec::new(),
        open: HashMap::new(),
        stats: HistoryStats::default(),
    };
    let (mut build, mut query) = (Some(build), None::<Q>);
    for versions in line.chunks(stretch) {
        let mut version = ends.pop().expect("one for each stretch");
        let mut rebuilt = Vec::with_capacity(versions.len());
        for meta in versions.iter().rev() {
            version = version.rewind(meta);
            rebuilt.push(version.clone());
        }
        while let Some(version) = rebuilt.pop() {
            let moved = match &query {
                Some(query) => query.next(&version)?,
                None => {
                    let first = build.take().expect("the first version")(&version)?;
                    Moved {
                        added: first.rows(),
                        removed: Vec::new(),
                        query: first,
                    }
                }
            };
            query = Some(spans.go_on(moved, &version));
        }
    }
    Ok(QueryHistory {
        columns: query.map(|q| q.columns()).unwrap_or_default(),
        spans: spans.all,
        stats: spans.stats,
    })
}

/// The spans up to some version.
struct Spans<Q: Follow> {
    all: Vec<RowSpan<Q::Row>>,
    /// Those that have not ended, by their row: the latest one last.
    open: HashMap<Q::Key, Vec<usize>>,
    stats: HistoryStats,
}

impl<Q: Follow> Spans<Q> {
    /// The rows that come and go with the next version. Returns the query on it.
    fn go_on(&mut self, moved: Moved<Q>, version: &Snapshot) -> Q {
        let time = version.inner.meta.time();
        let ((mode, reason, work), stats) = (moved.query.effort(), &mut self.stats);
        stats.versions += 1;
        stats.work += work;
        match mode {
            UpdateMode::Incremental => stats.incremental += 1,
            _ => stats.evaluated += 1,
        }
        if stats.reason.is_none() {
            stats.reason = reason.cloned();
        }
        let ticker = Ticker::new();
        for row in moved.removed {
            ticker.tick();
            let open = self.open.get_mut(&Q::key(&row));
            let span = open.and_then(Vec::pop).expect("a row that goes was there");
            self.all[span].until = Some(version.version_id());
            self.all[span].until_time = time;
        }
        for row in moved.added {
            ticker.tick();
            let open = self.open.entry(Q::key(&row)).or_default();
            open.push(self.all.len());
            self.all.push(RowSpan {
                row,
                since: version.version_id(),
                until: None,
                since_time: time,
                until_time: None,
            });
        }
        moved.query
    }
}
