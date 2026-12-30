//! The rows that a query has had along a history, and when: [`along`], of which
//! [`crate::query_history`] and [`crate::sparql::query_history`] are made.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use crate::attrs::Value;
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::sssp::UpdateMode;
use crate::version::{VersionId, VersionMeta};

/// Versions that are rebuilt at once, at least.
const STRETCH: usize = 64;

/// Puts the version at which an index could not go on around its error. `NotDescendant` names it itself.
fn at_version(version: &Snapshot) -> impl Fn(Error) -> Error {
    let version = version.version_id();
    move |error| match error {
        Error::NotDescendant { .. } => error,
        _ => Error::AtVersion {
            version,
            source: Box::new(error),
        },
    }
}

/// The rows that came, and those that went.
pub(crate) type Moved<R> = (Vec<R>, Vec<R>);

/// The multiset difference from `old` to `new`: the rows that only `new` has and those that only `old`
/// has, each in the order of `compare`, for which exactly the rows that are the same are equal.
pub(crate) fn difference<R>(
    mut old: Vec<R>,
    mut new: Vec<R>,
    compare: impl Fn(&R, &R) -> Ordering,
) -> Moved<R> {
    cancel::stable_sort_by(&mut old, &compare);
    cancel::stable_sort_by(&mut new, &compare);
    let (mut old, mut new) = (old.into_iter().peekable(), new.into_iter().peekable());
    let (mut added, mut removed) = (Vec::new(), Vec::new());
    let ticker = Ticker::new();
    loop {
        ticker.tick();
        let order = match (old.peek(), new.peek()) {
            (Some(x), Some(y)) => compare(x, y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => return (added, removed),
        };
        match order {
            Ordering::Less => removed.extend(old.next()),
            Ordering::Greater => added.extend(new.next()),
            Ordering::Equal => drop((old.next(), new.next())),
        }
    }
}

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
        cancel::poll();
        let context = at_version(version);
        let next = at(&current, version).map_err(&context)?;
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

    fn columns(&self) -> Vec<String>;

    /// All rows of the result, in the order of a change feed.
    fn rows(&self) -> Vec<Self::Row>;

    /// The query on the next version.
    fn at(&self, version: &Snapshot) -> Result<Self>;

    /// The rows that came with `next` and those that went, in the order of a change feed.
    fn changes(&self, next: &Self) -> Result<Moved<Self::Row>>;

    /// How this version was obtained, why it was evaluated from scratch, and the work.
    fn effort(&self) -> (UpdateMode, Option<&String>, u64);
}

/// The rows that the query that `build` makes has had in the versions from `since` (the beginning of the
/// history if it is `None`) to `snapshot`, along the line of parents. An error names the version that the
/// query could not be moved to. On the first one it is as `build` gives it: about the text, for example.
/// Two rows have the same `key` exactly if they are equal: a clone of the row, unless it has no such equality.
pub(crate) fn along<Q: Follow, K: Eq + Hash>(
    snapshot: &Snapshot,
    since: Option<VersionId>,
    key: impl Fn(&Q::Row) -> K,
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
    let mut spans = Spans {
        key,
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
            let (next, (added, removed)) = match &query {
                Some(query) => {
                    let context = at_version(&version);
                    let next = query.at(&version).map_err(&context)?;
                    let changes = query.changes(&next).map_err(context)?;
                    (next, changes)
                }
                None => {
                    let first = build.take().expect("the first version")(&version)?;
                    let rows = first.rows();
                    (first, (rows, Vec::new()))
                }
            };
            spans.go_on(&next, added, removed, &version);
            query = Some(next);
        }
    }
    Ok(QueryHistory {
        columns: query.map(|q| q.columns()).unwrap_or_default(),
        spans: spans.all,
        stats: spans.stats,
    })
}

/// The spans up to some version.
struct Spans<R, K, F> {
    key: F,
    all: Vec<RowSpan<R>>,
    /// Those that have not ended, by their row: the latest one last.
    open: HashMap<K, Vec<usize>>,
    stats: HistoryStats,
}

impl<R, K: Eq + Hash, F: Fn(&R) -> K> Spans<R, K, F> {
    /// The rows that come and go with the next version, on which `query` is.
    fn go_on(
        &mut self,
        query: &impl Follow<Row = R>,
        added: Vec<R>,
        removed: Vec<R>,
        version: &Snapshot,
    ) {
        let time = version.inner.meta.time();
        let ((mode, reason, work), stats) = (query.effort(), &mut self.stats);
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
        for row in removed {
            ticker.tick();
            let open = self.open.get_mut(&(self.key)(&row));
            let span = open.and_then(Vec::pop).expect("a row that goes was there");
            self.all[span].until = Some(version.version_id());
            self.all[span].until_time = time;
        }
        for row in added {
            ticker.tick();
            let open = self.open.entry((self.key)(&row)).or_default();
            open.push(self.all.len());
            self.all.push(RowSpan {
                row,
                since: version.version_id(),
                until: None,
                since_time: time,
                until_time: None,
            });
        }
    }
}
