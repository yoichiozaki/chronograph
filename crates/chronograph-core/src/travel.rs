//! Time travel: caller-supplied commit timestamps and ancestor versions rebuilt on demand.
//!
//! A snapshot keeps the deltas of its history but not the graphs of its ancestors. Every delta
//! records the state before and after each change, so any ancestor can be rebuilt exactly by
//! undoing the commits after it, newest first. Each undone commit sorts its changes and rebuilds
//! every adjacency and edge-attribute bucket they touch once, so the cost is `O(k log k)` for `k`
//! changes plus the sizes of the touched buckets. The result is the ancestor version itself
//! (same version ID, same lineage), so it diffs, merges, branches and moves indexes like any
//! snapshot of that version.

use std::sync::Arc;

use crate::cancel::poll;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::version::{VersionId, VersionMeta, nearest};

impl Snapshot {
    /// The caller-supplied timestamp of this commit (see [`crate::Graph::commit_at`]), `None`
    /// if it was committed without one.
    pub fn timestamp(&self) -> Option<i64> {
        self.inner.meta.timestamp()
    }

    /// The parent version, rebuilt by undoing this commit (`O(k log k)` for its `k` changes,
    /// plus the sizes of the buckets they touch), or `None` for a root.
    ///
    /// ```
    /// use chronograph_core::Graph;
    ///
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b"])?;
    /// let v1 = g.commit("nodes");
    /// g.add_edge("a", "b", 3)?;
    /// let v2 = g.commit("edge");
    /// let back = v2.parent().unwrap();
    /// assert!(back.same_version(&v1) && back.edge_count() == 0);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn parent(&self) -> Option<Snapshot> {
        self.inner.meta.parent.as_ref().map(|p| self.rewind(p))
    }

    /// The version `version` of this snapshot's history (this version or an ancestor), rebuilt
    /// by undoing the commits after it: `O(depth)` to find it plus the cost of undoing each
    /// commit (see [`Snapshot::parent`]).
    /// `UnrelatedLineage` for a version of another lineage, `NotDescendant` for one of this
    /// lineage that is not on this history (for example a sibling).
    pub fn ancestor(&self, version: VersionId) -> Result<Snapshot> {
        let meta = self.find_version(version)?;
        Ok(self.rewind(meta))
    }

    /// The metadata of version `version` of this history (see [`Snapshot::ancestor`] for the
    /// errors).
    pub(crate) fn find_version(&self, version: VersionId) -> Result<&Arc<VersionMeta>> {
        if version.lineage() != self.inner.meta.lineage_id {
            return Err(Error::UnrelatedLineage);
        }
        let mut cur = &self.inner.meta;
        loop {
            poll();
            if cur.id() == version {
                return Ok(cur);
            }
            match &cur.parent {
                Some(parent) => cur = parent,
                None => {
                    return Err(Error::NotDescendant {
                        from: version.to_string(),
                        to: self.version_id().to_string(),
                    });
                }
            }
        }
    }

    /// The newest version of this history whose time is at most `time`, rebuilt like
    /// [`Snapshot::ancestor`]; `None` if every version on it is later. The time of a commit is
    /// its timestamp or, without one, the time of its nearest timestamped ancestor; versions
    /// without any timestamp on their history count as earlier than every time. Times never
    /// decrease along history ([`crate::Graph::commit_at`]), so this is the state "as of"
    /// `time`.
    ///
    /// ```
    /// use chronograph_core::Graph;
    ///
    /// let mut g = Graph::undirected();
    /// g.add_nodes(["a", "b"])?;
    /// g.commit_at("opened", 100)?;
    /// g.add_edge("a", "b", 1)?;
    /// let now = g.commit_at("linked", 200)?;
    /// assert_eq!(now.as_of(150).unwrap().edge_count(), 0);
    /// assert_eq!(now.as_of(200).unwrap().edge_count(), 1);
    /// assert!(now.as_of(99).is_none());
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn as_of(&self, time: i64) -> Option<Snapshot> {
        let mut cur: &Arc<VersionMeta> = &self.inner.meta;
        loop {
            poll();
            if cur.time().is_none_or(|t| t <= time) {
                return Some(self.rewind(cur));
            }
            cur = cur.parent.as_ref()?;
        }
    }

    /// The versions from the root to this one as `(version_id, timestamp, message)`, oldest
    /// first (`None` for commits without a timestamp). `O(depth)`.
    pub fn timeline(&self) -> Vec<(VersionId, Option<i64>, &str)> {
        let mut out = Vec::with_capacity(self.inner.meta.depth as usize + 1);
        let mut cur = Some(&*self.inner.meta);
        while let Some(meta) = cur {
            poll();
            out.push((meta.id(), meta.timestamp(), &*meta.message));
            cur = meta.parent.as_deref();
        }
        out.reverse();
        out
    }
}

/// Versions that were rebuilt from others, the last one of each line of parents. The next one to be
/// rebuilt is often near one of them: the merges of a branch follow its commits, and what they have
/// merged is a line, too, or began at one of these commits.
#[derive(Default)]
pub(crate) struct Rewound(Vec<Snapshot>);

impl Rewound {
    /// The lines that are kept.
    const LINES: usize = 8;

    /// Rebuilds `version`, which shares an ancestor with `snapshot`, from the nearest one.
    pub(crate) fn version(&mut self, snapshot: &Snapshot, version: &Arc<VersionMeta>) -> Snapshot {
        let kept = self.0.iter().map(Snapshot::meta);
        let from: Vec<_> = kept.chain([snapshot.meta()]).collect();
        let (near, passed) = nearest(&from, version);
        let made = self.0.get(near).unwrap_or(snapshot).rewind(version);
        // Whether the way does not lead back and forth again.
        let is_on_line = |from: &Snapshot| from.depth().abs_diff(version.depth) == passed;
        if self.0.get(near).is_some_and(is_on_line) {
            self.0.remove(near);
        }
        self.0.truncate(Self::LINES - 1);
        self.0.insert(0, made.clone());
        made
    }
}
