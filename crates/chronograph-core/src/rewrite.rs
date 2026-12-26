//! Historical corrections without losing history: replaying commits on another base
//! ([`rebase`]), correcting an earlier version ([`amend`]) and undoing one commit ([`revert`]).
//!
//! Every function creates new commits and returns the new tip; the original versions stay as
//! they are, so the uncorrected history remains available (and diffable) next to the corrected
//! one. Replayed commits keep their messages, timestamps and merge records.

use std::sync::Arc;

use crate::diff::{GraphDiff, commit_diff};
use crate::error::{Error, Result};
use crate::graph::{Graph, Merging, Snapshot};
use crate::merge::merge_with;
use crate::version::{VersionId, VersionMeta, contained, line_beyond};

/// Replays the commits of `snapshot` that `onto` does not contain on top of `onto`, oldest first:
/// those after the lowest common ancestor of the two, without the ones that `onto` has got through a
/// merge. Each commit's own changes are applied with the three-way rule of
/// [`crate::Graph::apply_diff`] and committed with its original message and timestamp. A merge is
/// made again, with the version that the original merged: it brings what neither the original nor
/// the new history had of that version before ([`crate::merge()`]). A merge from a repository whose
/// content is not what a merge gives keeps its own changes, like any other commit.
///
/// Returns the new tip, or `onto` itself when there is nothing to replay. [`Error::ReplayConflict`]
/// names the first commit that does not apply; `InvalidArgument` if a replayed timestamp would be
/// earlier than the time of the version it now follows; `UnrelatedLineage` across lineages.
///
/// ```
/// use chronograph_core::{Graph, rebase};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b"])?;
/// let base = g.commit("base");
/// let mut fix = base.branch();
/// fix.add_edge("a", "b", 1)?;
/// let fixed = fix.commit("hotfix");
/// let mut feature = base.branch();
/// feature.add_node("c")?;
/// let feature = feature.commit("feature");
/// let moved = rebase(&feature, &fixed)?;
/// assert_eq!(moved.message(), "feature");
/// assert_eq!(moved.parent_id(), Some(fixed.version_id()));
/// assert!(moved.has_edge("a", "b") && moved.has_node("c"));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn rebase(snapshot: &Snapshot, onto: &Snapshot) -> Result<Snapshot> {
    if !snapshot.same_lineage(onto) {
        return Err(Error::UnrelatedLineage);
    }
    let path = line_beyond(&onto.inner.meta, &snapshot.inner.meta)?;
    replay(snapshot, &path, onto, |version| {
        Ok((snapshot.clone(), version.clone()))
    })
}

/// Replays `path`, commits of `snapshot`'s history in their order, on top of `onto` (see
/// [`rebase`]). `onto` may belong to another lineage of the same kind of graph, so `find` tells the
/// version of `onto`'s lineage that has the commit of a given one, and a snapshot to rebuild it from.
pub(crate) fn replay(
    snapshot: &Snapshot,
    path: &[&VersionMeta],
    onto: &Snapshot,
    find: impl Fn(&Arc<VersionMeta>) -> Result<(Snapshot, Arc<VersionMeta>)>,
) -> Result<Snapshot> {
    let mut tip = onto.clone();
    for meta in path {
        let replayed = match (&meta.parent, &meta.merged) {
            (Some(parent), Some(merged)) => {
                let (at, first) = find(parent)?;
                let (from, theirs) = find(merged)?;
                let theirs = from.rewind(&theirs);
                let is_merge = || merge_again(snapshot, meta, &at.rewind(&first), &theirs);
                if meta.explained || is_merge().is_some() {
                    // What it applies depends on what the new base has of the merged version.
                    merge_with(&tip, Some(&first), &theirs, |w| commit_like(w, meta))
                } else {
                    replay_commit(snapshot, meta, &tip, Some(&theirs))
                }
            }
            _ => replay_commit(snapshot, meta, &tip, None),
        };
        tip = replayed.map_err(|e| match e {
            Error::MergeConflict(conflicts) => Error::ReplayConflict {
                version: meta.id().to_string(),
                conflicts,
            },
            other => other,
        })?;
    }
    Ok(tip)
}

/// Makes the merge commit `meta` of `snapshot`'s lineage again as a merge of `merged` into `parent`,
/// if that changes the same. A repository can hold merges that somebody has made in another way.
pub(crate) fn merge_again(
    snapshot: &Snapshot,
    meta: &VersionMeta,
    parent: &Snapshot,
    merged: &Snapshot,
) -> Option<Snapshot> {
    let again = merge_with(parent, None, merged, |w| commit_like(w, meta)).ok()?;
    (commit_diff(&again, again.meta()) == commit_diff(snapshot, meta)).then_some(again)
}

/// Makes the changes of commit `meta` of `snapshot`'s lineage again on top of `onto`, with its
/// message and timestamp and with `merged`, a version that shares an ancestor with `onto`, as the
/// one it merged. If a merge of the two gives the same, it is that merge.
pub(crate) fn replay_commit(
    snapshot: &Snapshot,
    meta: &VersionMeta,
    onto: &Snapshot,
    merged: Option<&Snapshot>,
) -> Result<Snapshot> {
    // The changes name their nodes, so they apply in any lineage.
    let changes = commit_diff(snapshot, meta);
    let mut w = onto.branch();
    w.apply_diff(&changes)?;
    w.merging = merged.map(|merged| Merging {
        version: merged.inner.meta.clone(),
        explained: false,
    });
    let made = commit_like(&mut w, meta)?;
    let again = merged.and_then(|merged| merge_again(&made, made.meta(), onto, merged));
    Ok(again.unwrap_or(made))
}

/// Commits `w` with the message and the timestamp of `meta`.
pub(crate) fn commit_like(w: &mut Graph, meta: &VersionMeta) -> Result<Snapshot> {
    match meta.timestamp() {
        Some(t) => w.commit_at(&meta.message, t),
        None => Ok(w.commit(&meta.message)),
    }
}

/// Corrects version `version` of `snapshot`'s history (itself or an ancestor, the root
/// included): a new commit on top of it applies `changes` with the three-way rule, and the
/// commits after `version` up to `snapshot` are replayed on the correction ([`rebase`]). The
/// correction commit has `message` and takes the time of `version`. Returns the corrected tip;
/// the errors of [`Snapshot::ancestor`], [`crate::Graph::apply_diff`] and [`rebase`]. A failed
/// call leaves nothing in the lineage, new node IDs of `changes` included.
pub fn amend(
    snapshot: &Snapshot,
    version: VersionId,
    changes: &GraphDiff,
    message: &str,
) -> Result<Snapshot> {
    let base = snapshot.ancestor(version)?;
    // One transaction with the replay, which decides whether the correction's new IDs stay.
    base.branch().transaction(|w| {
        w.apply_diff(changes)?;
        rebase(snapshot, &w.commit(message))
    })
}

/// Undoes commit `version` with a new commit on top of `snapshot` that applies the inverse of
/// that commit's own changes, `diff(commit, parent)`, with the three-way rule, so later changes to
/// the same elements are conflicts ([`Error::MergeConflict`]). The commit is one that `snapshot`
/// contains: `snapshot` itself, an ancestor, or a commit that a merge brought in, that is a
/// version in the history of a version merged ([`crate::merge`]) into `snapshot` or one of its
/// ancestors, recursively. `UnrelatedLineage` for a version of another lineage,
/// [`Error::NotInHistory`] for one that `snapshot` does not contain (for example a sibling that
/// was never merged), `InvalidArgument` for the root, which has no earlier state to return to.
/// Finding the commit visits the versions `snapshot` contains that are newer than it, each once.
///
/// ```
/// use chronograph_core::{Graph, merge, revert};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b", "c"])?;
/// let base = g.commit("base");
/// let mut x = base.branch();
/// x.add_edge("a", "b", 1)?;
/// let ours = x.commit("ours");
/// let mut y = base.branch();
/// y.add_edge("b", "c", 1)?;
/// let theirs = y.commit("theirs");
/// let merged = merge(&ours, &theirs, "merge")?;
/// let undone = revert(&merged, theirs.version_id(), "undo theirs")?;
/// assert!(undone.has_edge("a", "b") && !undone.has_edge("b", "c"));
/// assert_eq!(undone.parent_id(), Some(merged.version_id()));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn revert(snapshot: &Snapshot, version: VersionId, message: &str) -> Result<Snapshot> {
    if version.lineage() != snapshot.meta().lineage_id {
        return Err(Error::UnrelatedLineage);
    }
    let meta = contained(snapshot.meta(), version).ok_or_else(|| Error::NotInHistory {
        version: version.to_string(),
        snapshot: snapshot.version_id().to_string(),
    })?;
    if meta.parent.is_none() {
        return Err(Error::InvalidArgument(format!(
            "version {version} is the root of its lineage; there is no earlier state to revert to"
        )));
    }
    let changes = commit_diff(snapshot, meta).inverse();
    let mut w = snapshot.branch();
    w.apply_diff(&changes)?;
    Ok(w.commit(message))
}
