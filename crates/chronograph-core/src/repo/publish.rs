use std::collections::HashSet;
use std::sync::Arc;

use super::{CommitId, Repository, object::known_id, objects::Bases};
use crate::cancel::poll;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::merge::Nodes;
use crate::resolve::MergeOptions;
use crate::rewrite::{copy_commit, replay};
use crate::version::{VersionMeta, contained_until, lowest_common_ancestor};

/// How often [`Repository::publish`] retries after losing a race before giving up.
pub(super) const PUBLISH_ATTEMPTS: usize = 1000;

/// The newest one of `a` and its ancestors whose commit the history of `b` holds, versions that
/// were merged included; both histories must be identified. Commits are compared by their IDs,
/// because one commit can have several versions: in several lineages, and in one lineage if the
/// same change was committed twice. Visits what `b`'s history holds beyond the result, each
/// version once, and the ancestors of `a` down to where the merged branches among it began.
fn newest_held<'a>(a: &'a VersionMeta, b: &VersionMeta) -> Option<&'a VersionMeta> {
    // `a` and its ancestors, as far as they were looked at.
    let mut line = vec![a];
    let mut newest: Option<&VersionMeta> = None;
    let mut visited = HashSet::new();
    let mut branches = vec![b];
    while let Some(tip) = branches.pop() {
        let mut next = Some(tip);
        while let Some(version) = next
            && visited.insert(version.seq)
        {
            poll();
            // Equal commits have equally many ancestors.
            if let Some(back) = a.depth.checked_sub(version.depth) {
                let back = back as usize;
                while line.len() <= back {
                    let parent = line[line.len() - 1].parent.as_deref();
                    line.push(parent.expect("a version has as many ancestors as its depth"));
                }
                if known_id(line[back]) == known_id(version) {
                    if back == 0 {
                        return Some(a);
                    }
                    // What comes before it on the line is in its history, and nothing in its
                    // history comes after it.
                    if newest.is_none_or(|other| other.depth < version.depth) {
                        newest = Some(line[back]);
                    }
                    break;
                }
            }
            branches.extend(version.merged.as_deref());
            next = version.parent.as_deref();
        }
    }
    newest
}

impl Repository {
    /// Stores `snapshot` and points ref `name` at it, provided the ref still points at `base`
    /// (the commit the snapshot was built from; `None` for a new ref). If another writer moved
    /// the ref in the meantime, the writer's own commits are replayed on the new tip with the
    /// three-way rule of [`crate::rebase`] and the update is retried, so no update is ever lost.
    /// Its own commits are those after `base` on the line of parents that leads to `snapshot`, as
    /// far as the tip's history does not hold them; if `snapshot` does not descend from `base` (a
    /// merge into another branch, say), those after the newest one that the tip's history holds.
    /// A merge among them is made again and still records what it merged. If `snapshot` holds the tip
    /// already, because its writer has merged it, there is nothing to replay. Commits are compared by their
    /// IDs, so it does not matter which in-memory version of a commit `snapshot` was built from.
    /// Returns the published version (`snapshot` itself, or its replay on the version of the tip
    /// that this handle loads).
    ///
    /// [`Error::ReplayConflict`] if a commit does not apply on the new tip; `UnrelatedLineage` if
    /// the tip's history holds no commit of `snapshot`'s, also when nobody has moved the ref: what was
    /// published is replaced by another history only with [`Repository::update_ref`]. `RefConflict` with
    /// `expected: base` and `actual: None` if the ref no longer exists, because there is no tip to replay
    /// on and creating the ref again would undo its deletion (publish with `base` `None` to do that).
    /// After an error the ref is as it was, with the exception that [`Repository::update_ref`] names, and
    /// commits that were stored before stay until [`Repository::gc`].
    ///
    /// For versions that hold RDF, use [`Repository::publish_with`] and [`Nodes::Implied`].
    pub fn publish(
        &self,
        name: &str,
        snapshot: &Snapshot,
        base: Option<CommitId>,
    ) -> Result<Snapshot> {
        self.publish_with(name, snapshot, base, Nodes::Explicit)
    }

    /// [`Repository::publish`], and `nodes` tells whether nodes are implied by their edges when the
    /// commits are replayed ([`crate::rebase_with`]). Always say so for versions that hold RDF: then
    /// two writers conflict only if they have changed the same triple in different ways.
    ///
    /// The options can also settle conflicts ([`MergeOptions`]): `ours` is what the ref holds by then,
    /// `theirs` the commit of `snapshot` that is replayed. If yet another writer moves the ref during the
    /// replay, that starts again on the newest tip, and a function is asked again.
    ///
    /// Without [`crate::Times::Move`], a commit of `snapshot` with a timestamp earlier than the time of the
    /// version it would follow after a replay ends the call with [`Error::TimeOrder`]. That happens to
    /// writers who record when they have made a commit and are not alone.
    pub fn publish_with<'r>(
        &self,
        name: &str,
        snapshot: &Snapshot,
        base: Option<CommitId>,
        options: impl Into<MergeOptions<'r>>,
    ) -> Result<Snapshot> {
        self.publish_checked(name, snapshot, base, options, |_| Ok(()))
    }

    /// [`Repository::publish_with`], where `check` sees every version before the ref moves to it:
    /// `snapshot` itself, and whenever another writer was faster, what comes out of the replay. Its error
    /// ends the call, and the ref stays. So a rule about the whole graph holds for every version that the
    /// ref gets like this, also where two changes keep it one by one and break it together. The commits
    /// that a version brings along are not checked one by one.
    ///
    /// ```
    /// use chronograph_core::{Error, Graph, Nodes, Repository, Snapshot, topological_sort};
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-chk-{}", std::process::id()));
    /// let repo = Repository::init(&dir)?;
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b"])?;
    /// let start = repo.publish("main", &g.commit("start"), None)?;
    /// let base = Some(start.commit_id());
    /// let publish = |u, v| {
    ///     let mut w = start.branch();
    ///     w.add_edge(u, v, 1)?;
    ///     let acyclic = |version: &Snapshot| topological_sort(version).map(drop);
    ///     repo.publish_checked("main", &w.commit("a dependency"), base, Nodes::Explicit, acyclic)
    /// };
    /// publish("a", "b")?;
    /// assert!(matches!(publish("b", "a"), Err(Error::NotAcyclic { .. }))); // valid by itself
    /// assert_eq!(repo.checkout("main")?.edge_count(), 1);
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), Error>(())
    /// ```
    pub fn publish_checked<'r, E, F>(
        &self,
        name: &str,
        snapshot: &Snapshot,
        base: Option<CommitId>,
        options: impl Into<MergeOptions<'r>>,
        mut check: F,
    ) -> std::result::Result<Snapshot, E>
    where
        E: From<Error>,
        F: FnMut(&Snapshot) -> std::result::Result<(), E>,
    {
        if let Some(base) = base {
            self.check_related(snapshot, base)?;
        }
        let mut options = options.into();
        let mut snap = snapshot.clone();
        let mut checked: Option<Snapshot> = None;
        let mut expected = base;
        again(is_faster, || {
            if !checked.as_ref().is_some_and(|c| c.same_version(&snap)) {
                check(&snap)?;
                checked = Some(snap.clone());
            }
            let id = self.store(&snap)?;
            snap.keep_names();
            #[cfg(test)]
            super::tests::step("publish: stored");
            match self.update_ref(name, Some(id), expected) {
                Err(e @ Error::RefConflict { .. }) => {
                    let tip = self.tip(name)?;
                    // Every attempt starts from `snapshot`: the last replay holds commits of a
                    // tip that its writer may have withdrawn since.
                    snap = match &tip {
                        Some((_, tip)) => match self.replay_on(tip, snapshot, base, &mut options) {
                            // Something that `snapshot` merged is gone: stored again above.
                            Err(e @ Error::CommitNotFound(_)) => return Ok(Err(e)),
                            replayed => replayed?,
                        },
                        None if base.is_none() => snapshot.clone(),
                        None => {
                            return Err(Error::RefConflict {
                                name: name.into(),
                                expected: base.map(|c| c.to_string()),
                                actual: None,
                            }
                            .into());
                        }
                    };
                    expected = tip.map(|(id, _)| id);
                    Ok(Err(e))
                }
                moved => Ok(moved.map(|()| snap.clone())),
            }
        })
    }

    /// `UnrelatedLineage` if `snapshot` has no commit in common with `base`, which it is to replace.
    fn check_related(&self, snapshot: &Snapshot, base: CommitId) -> Result<()> {
        snapshot.commit_id();
        let mine = &snapshot.inner.meta;
        // As a rule it was built from `base`, a few commits ago.
        let mut line = std::iter::successors(Some(mine), |version| version.parent.as_ref());
        if line.any(|version| known_id(version) == base) {
            return Ok(());
        }
        match self.version(base) {
            Ok((_, base)) => match newest_held(mine, &base) {
                Some(_) => Ok(()),
                None => Err(Error::UnrelatedLineage),
            },
            // No ref points at it. Then `snapshot` goes on the tip, or nowhere.
            Err(Error::CommitNotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The commits that `snapshot` adds to `theirs`, the tip of a ref as this handle loads it, on
    /// top of it (see [`Repository::publish`]). Until [`Snapshot::keep_names`], their new IDs live only as
    /// long as they do.
    fn replay_on(
        &self,
        theirs: &Snapshot,
        snapshot: &Snapshot,
        base: Option<CommitId>,
        options: &mut MergeOptions<'_>,
    ) -> Result<Snapshot> {
        let (mine, tip) = (&snapshot.inner.meta, theirs.meta());
        let shared = newest_held(mine, tip).ok_or(Error::UnrelatedLineage)?;
        let mut own = Vec::new();
        let mut cur = mine;
        while !std::ptr::eq(&**cur, shared) && base != Some(known_id(cur)) {
            own.push(cur);
            let parent = cur.parent.as_ref();
            cur = parent.expect("the shared commit is an ancestor");
        }
        // A `base` after the shared commit was withdrawn from the ref by others, and stays so.
        let withdrawn = !std::ptr::eq(&**cur, shared);
        if !withdrawn && newest_held(tip, mine).is_some_and(|held| std::ptr::eq(held, tip)) {
            return Ok(snapshot.clone());
        }
        own.reverse();
        // `snapshot` may belong to another lineage: merges are made with the versions of `theirs`.
        replay(snapshot, &own, &theirs.tentatively(), options, |version| {
            let id = known_id(version);
            let (snapshot, version) = self.version(id)?;
            match lowest_common_ancestor(tip, &version) {
                Some(_) => Ok((snapshot, version)),
                // This handle has forgotten its versions meanwhile. The caller starts again.
                None => Err(Error::CommitNotFound(id.to_string())),
            }
        })
    }

    /// Serializable read-modify-write of ref `name`. `edit` receives the ref's tip (`None` if
    /// the ref does not exist) and returns the version to publish, built from that tip (for
    /// example `tip.branch()`, edits and a commit); returning the tip itself writes nothing. The
    /// ref moves only if it still points at the tip `edit` saw; otherwise `edit` runs again on
    /// the new tip (up to 1000 times). Unlike [`Repository::publish`], which combines concurrent
    /// changes with the three-way rule, every update sees the result of all earlier ones, so
    /// read-modify-write (counters, checks across the whole graph) is safe. An error from
    /// `edit` aborts the update; `InvalidArgument` if the returned version neither descends from
    /// the tip nor has merged it, and `UnrelatedLineage` if the two have no commit in common.
    ///
    /// ```
    /// use chronograph_core::{Error, Graph, Repository};
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-upd-{}", std::process::id()));
    /// let repo = Repository::init(&dir)?;
    /// for _ in 0..3 {
    ///     repo.update("counter", |tip| {
    ///         let mut g = tip.map_or_else(Graph::directed, |t| t.branch());
    ///         let n = g.node_count();
    ///         g.add_node(&format!("n{n}"))?;
    ///         Ok::<_, Error>(g.commit("increment"))
    ///     })?;
    /// }
    /// assert_eq!(repo.checkout("counter")?.node_count(), 3);
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), Error>(())
    /// ```
    pub fn update<E, F>(&self, name: &str, mut edit: F) -> std::result::Result<Snapshot, E>
    where
        E: From<Error>,
        F: FnMut(Option<&Snapshot>) -> std::result::Result<Snapshot, E>,
    {
        again(is_faster, || {
            let (tip_id, tip) = self.tip(name)?.unzip();
            let next = edit(tip.as_ref())?;
            if let Some(tip) = &tip {
                let (new, old) = (next.commit_id(), tip.commit_id());
                if new == old {
                    return Ok(Ok(next));
                }
                let held = newest_held(tip.meta(), next.meta()).ok_or(Error::UnrelatedLineage)?;
                if known_id(held) != old {
                    return Err(Error::InvalidArgument(format!(
                        "the updated version of ref {name:?} must descend from the tip it was \
                         given"
                    ))
                    .into());
                }
            }
            let id = self.store(&next)?;
            let moved = self.update_ref(name, Some(id), tip_id);
            Ok(moved.map(|()| next))
        })
    }

    /// Shortens the history of ref `name`: the versions before the last `keep_last` commits are
    /// dropped, and the version they led to becomes the root of a new history
    /// ([`Snapshot::without_history`]), on which the last commits are made again with their
    /// changes, messages and timestamps. Returns the new tip, or the tip itself if there is
    /// nothing before those commits. `RefNotFound` if there is no such ref.
    ///
    /// The last commits are counted from parent to parent. Branches that began after the new root
    /// and were merged since are made again, too, and [`crate::revert`] can still undo their
    /// commits. A branch that began earlier belongs to the old history: the commit that merged it
    /// keeps its changes and becomes an ordinary one.
    ///
    /// A commit ID stands for a whole history, so the new commits have **new IDs**, although
    /// their contents are those of the old ones. The old commits stay stored until
    /// [`Repository::gc`] removes them, unless another ref reaches them. For everybody who works
    /// on the old history this is another one: a publish based on it fails with
    /// `UnrelatedLineage`, and a copy of the repository cannot pull the ref (`NotFastForward`)
    /// before its own is deleted. (Only if the new root has the content, message and timestamp of the
    /// old one, both are the same commit. Then the histories belong together, and a publish is
    /// replayed as always.) Like [`Repository::update`], this starts again if another
    /// writer moves the ref meanwhile.
    ///
    /// ```
    /// use chronograph_core::{Error, GcOptions, Graph, Repository};
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-cmp-{}", std::process::id()));
    /// let repo = Repository::init(&dir)?;
    /// for day in 0..30 {
    ///     repo.update("main", |tip| {
    ///         let mut g = tip.map_or_else(Graph::directed, |t| t.branch());
    ///         g.add_node(&format!("day {day}"))?;
    ///         Ok::<_, Error>(g.commit(&format!("day {day}")))
    ///     })?;
    /// }
    /// let tip = repo.compact_ref("main", 6)?;                       // a root and six commits
    /// assert_eq!((tip.node_count(), repo.log(tip.commit_id())?.len()), (30, 7));
    /// let report = repo.gc(&GcOptions::new().with_min_age(std::time::Duration::ZERO))?;
    /// assert_eq!((report.reachable, report.removed.len()), (7, 30));
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), Error>(())
    /// ```
    pub fn compact_ref(&self, name: &str, keep_last: usize) -> Result<Snapshot> {
        again(is_faster, || {
            let (tip_id, tip) = self
                .tip(name)?
                .ok_or_else(|| Error::RefNotFound(name.into()))?;
            let mut cut = &tip.inner.meta;
            let mut left = keep_last;
            while left > 0
                && let Some(parent) = &cut.parent
            {
                cut = parent;
                left -= 1;
            }
            if cut.parent.is_none() {
                return Ok(Ok(tip));
            }
            let next = shortened(&tip, cut)?;
            let id = self.store(&next)?;
            let moved = self.update_ref(name, Some(id), Some(tip_id));
            Ok(moved.map(|()| next))
        })
    }
}

/// Whether an update of a ref failed because another writer was faster: it has moved the ref, or a
/// garbage collection without a minimum age has removed what was just stored.
fn is_faster(e: &Error) -> bool {
    matches!(e, Error::RefConflict { .. } | Error::CommitNotFound(_))
}

/// Makes `attempt` up to 1000 times, again after every error inside of `Ok` that `starts_again` accepts.
/// All other errors end it.
pub(super) fn again<T, E: From<Error>>(
    starts_again: impl Fn(&Error) -> bool,
    mut attempt: impl FnMut() -> std::result::Result<Result<T>, E>,
) -> std::result::Result<T, E> {
    let mut attempts = 1;
    loop {
        match attempt()? {
            Err(e) if attempts < PUBLISH_ATTEMPTS && starts_again(&e) => attempts += 1,
            made => return made.map_err(E::from),
        }
    }
}

/// `tip` as the last version of a history that begins at `cut`, one of its ancestors (see
/// [`Repository::compact_ref`]).
fn shortened(tip: &Snapshot, cut: &Arc<VersionMeta>) -> Result<Snapshot> {
    // The versions that descend from `cut`, each after those it links to.
    let mut within = HashSet::from([cut.seq]);
    let mut later = contained_until(&tip.inner.meta, |version| version.seq <= cut.seq);
    later.reverse();
    later.retain(|version| {
        let descends = version.parent.as_ref().map(|p| within.contains(&p.seq));
        descends == Some(true) && within.insert(version.seq)
    });
    let links = |version: &VersionMeta| {
        let of = |link: &Option<Arc<VersionMeta>>| {
            let seq = link.as_ref().map(|v| v.seq);
            seq.filter(|seq| within.contains(seq))
        };
        [of(&version.parent), of(&version.merged)]
    };
    let mut bases = Bases::new(later.iter().flat_map(|v| links(v)).flatten());
    let mut last = tip.rewind(cut).without_history();
    bases.add(cut.seq, &last);
    for version in later {
        let [parent, merged] = links(version).map(|link| link.map(|seq| bases.take(seq)));
        let on = parent.expect("a version that descends from `cut` has a parent that does");
        // The content stays, although a merge can have another base in the new history. Then it is a
        // commit with these changes that records the merge (see `VersionMeta::explained`).
        last = copy_commit(tip, version, &on, merged.as_ref())?;
        bases.add(version.seq, &last);
    }
    Ok(last)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{TempDir, interleaved};
    use super::*;
    use crate::graph::Graph;

    /// Points `main` at `to`, whatever it holds.
    fn point_main(repo: &Repository, to: Option<CommitId>) {
        let from = repo.get_ref("main").unwrap();
        repo.update_ref("main", to, from).unwrap();
    }

    /// Publishes `snapshot` to `main`, which another writer points at the next of `moves` right
    /// before every attempt.
    fn publish_while(
        repo: &Repository,
        snapshot: &Snapshot,
        base: Option<&Snapshot>,
        moves: &[Option<&Snapshot>],
    ) -> Result<Snapshot> {
        let other = Repository::open(repo.path()).unwrap();
        let mut moves = moves
            .iter()
            .map(|to| to.map(Snapshot::commit_id))
            .collect::<Vec<_>>()
            .into_iter();
        interleaved(
            move |at| {
                if at == "publish: stored"
                    && let Some(to) = moves.next()
                {
                    point_main(&other, to);
                }
            },
            || repo.publish("main", snapshot, base.map(Snapshot::commit_id)),
        )
    }

    /// A replay that nobody gets takes back the names that it was the first to use, in the lineage that
    /// the handle loads. Whoever holds on to a refused version can still use it.
    #[test]
    fn a_failed_publish_takes_back_the_ids_of_its_first_commits() {
        let tmp = TempDir::new("refused");
        let service = Repository::init(tmp.0.join("r")).unwrap();
        let mut g = Graph::directed();
        g.add_nodes(["a", "b"]).unwrap();
        g.add_edge("a", "b", 1).unwrap();
        let start = service.publish("main", &g.commit("start"), None).unwrap();
        g = start.branch();
        g.set_weight("a", "b", 2).unwrap();
        let base = Some(start.commit_id());
        service.publish("main", &g.commit("slower"), base).unwrap();
        // Through another handle, so in a lineage of its own.
        let made = |weight: Option<u64>| {
            let other = Repository::open(service.path()).unwrap();
            let mut g = other.load(start.commit_id()).unwrap().branch();
            g.add_node("new").unwrap();
            g.commit("new");
            match weight {
                Some(weight) => g.set_weight("a", "b", weight).unwrap(),
                None => g.add_node("last").unwrap(),
            }
            g.commit("last")
        };
        let tip = || service.checkout("main").unwrap();
        let known = |name: &str| tip().inner.lineage.symbols.lookup(name).is_some();

        let failed = service.publish("main", &made(Some(3)), base);
        assert!(
            matches!(failed, Err(Error::ReplayConflict { .. })),
            "{failed:?}"
        );
        assert!(!known("new"));

        let mut held = Vec::new();
        let refused = service.publish_checked("main", &made(None), base, Nodes::Explicit, |v| {
            held.push(v.clone());
            match v.parent_id() {
                Some(_) if v.weight("a", "b")? == 2 => Err(Error::InvalidArgument("no".into())),
                _ => Ok(()),
            }
        });
        assert!(
            matches!(refused, Err(Error::InvalidArgument(_))),
            "{refused:?}"
        );
        let refused = held.pop().unwrap();
        assert!(refused.inner.lineage.symbols.lookup("new").is_some());
        let names = ["a", "b", "last", "new"];
        let alone = refused.without_history();
        let before = refused.parent().unwrap();
        let mut g = refused.branch();
        drop((refused, held));
        assert!(names.iter().all(|n| alone.has_node(n)) && before.has_node("new"));
        drop((alone, before));
        g.add_node("later").unwrap();
        let later = g.commit("later");
        drop(g);
        assert!(names.iter().all(|n| later.has_node(n)));
        drop(later);
        assert!(!known("new") && !known("last") && !known("later"));

        // The same without a refusal stays.
        let published = service.publish("main", &made(None), base).unwrap();
        drop(published);
        assert!(known("new") && known("last"));
        assert_eq!(tip().node_count(), 4);
    }

    #[test]
    fn a_publish_that_loses_races_adds_its_own_commits_only() {
        let tmp = TempDir::new("own-commits");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let add = |to: &Snapshot, node: &str| {
            let mut w = to.branch();
            w.add_node(node).unwrap();
            w.commit(node)
        };
        let root = Graph::directed().commit("root");
        let base = add(&root, "base");
        let mine = add(&base, "mine");
        let theirs = add(&base, "theirs");
        let later = add(&theirs, "later");
        repo.store(&later).unwrap();
        let published = |start: Option<&Snapshot>, moves: &[Option<&Snapshot>]| {
            point_main(&repo, start.map(Snapshot::commit_id));
            let out = publish_while(&repo, &mine, start, moves)?;
            assert_eq!(repo.get_ref("main").unwrap(), Some(out.commit_id()));
            let log = Repository::open(repo.path())?.log(out.commit_id())?;
            Ok::<_, Error>(log.into_iter().map(|c| c.message).collect::<Vec<_>>())
        };
        // Two races lost to commits that stay.
        assert_eq!(
            published(Some(&base), &[Some(&theirs), Some(&later)]).unwrap(),
            ["root", "base", "theirs", "later", "mine"]
        );
        // The commit that won the first race is withdrawn before the second: it stays withdrawn.
        assert_eq!(
            published(Some(&base), &[Some(&theirs), Some(&base)]).unwrap(),
            ["root", "base", "mine"]
        );
        // The base itself is withdrawn.
        assert_eq!(
            published(Some(&base), &[Some(&root)]).unwrap(),
            ["root", "mine"]
        );
        // A deleted ref stays deleted, whichever race the deletion wins.
        for moves in [&[None][..], &[Some(&theirs), None]] {
            match published(Some(&base), moves) {
                Err(Error::RefConflict {
                    name,
                    expected,
                    actual: None,
                }) => assert_eq!(
                    (name.as_str(), expected),
                    ("main", Some(base.commit_id().to_string()))
                ),
                other => panic!("{other:?}"),
            }
            assert_eq!(repo.get_ref("main").unwrap(), None);
        }
        // A publish that creates the ref does so after another writer's was deleted, without
        // the commits of the deleted one.
        assert_eq!(
            published(None, &[Some(&theirs), None]).unwrap(),
            ["root", "base", "mine"]
        );
    }
}
