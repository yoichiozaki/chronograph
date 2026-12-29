//! Durable repositories: version histories stored on disk under content-addressed commit IDs,
//! named refs updated with compare-and-swap (safe for concurrent processes), replication
//! between repositories, and garbage collection.
//!
//! # Commit IDs
//!
//! [`Snapshot::commit_id`] is the SHA-256 of the commit's canonical *object*:
//!
//! ```text
//! magic      8 bytes   "CHRCOMIT"
//! format     u16       1 for roots and changes, 2 for merges
//! kind       u8        0 root, 1 change, 2 merge
//! parent     32 bytes  the parent's commit ID (changes and merges)
//! merged     32 bytes  the commit ID of the version that was merged (merges only)
//! message    varint byte length, UTF-8
//! timestamp  u8 0 (none) or 1 followed by a zigzag varint
//! payload    root: varint length + the snapshot encoding of the root version (`to_bytes`);
//!            otherwise: the commit's change set relative to its parent (`GraphDiff`, lists in
//!            diff order, names as varint-length UTF-8, weights as varints, attribute values as
//!            in the snapshot format preceded by a presence byte)
//! ```
//!
//! An object names the commits that its commit builds on by their IDs, so a commit ID identifies
//! the whole history: equal histories (root content, messages, timestamps, changes and merges)
//! have equal IDs in every process, and any difference anywhere changes them.
//!
//! The **history** of a commit, wherever a repository speaks of one, is everything that these
//! links lead to: the commit, the history of its parent and, for a merge ([`crate::merge`]), the
//! history of the version it merged. In memory, [`Snapshot::history`] and all that moves along a
//! line of versions follow the parents alone.
//!
//! # Layout
//!
//! ```text
//! <repository>/CHRONOGRAPH-REPOSITORY   marker with the repository format
//! <repository>/objects/ab/cdef…         commit objects, named by their ID, immutable
//! <repository>/refs/<name>              the commit ID a ref points to, in hex
//! <repository>/refs/<name>.lock         held while the ref is updated
//! <repository>/objects/ab/cdef….trash   an object that a garbage collection may delete
//! <repository>/gc.lock                  held by a garbage collection
//! ```
//!
//! Files are written to a temporary file, synced and renamed into place (on POSIX their directory
//! is synced as well, and so is the parent of every directory created), and an object is written
//! after those it links to, which are durable by then, so the presence of an object implies that
//! its whole history is present. A ref changes only through a compare-and-swap under its lock file,
//! so concurrent writers in different processes never lose an update: [`Repository::publish`]
//! replays its commits on the new tip ([`crate::rebase`]) when another writer got there first.
//! Reading needs no lock. Only [`Repository::gc`] deletes objects, those that no ref reaches; readers
//! and writers can go on meanwhile.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::cancel::{Aside, poll};
use crate::codec::invalid;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

mod files;
mod gc;
mod object;
mod objects;
mod publish;
mod refs;

pub(crate) use files::name_below;
use files::{
    LockFile, absolute, create_dirs, deleting, entries_in, io_error, no_directory, parent_dir,
    retrying, sync_dir, write_atomic,
};
pub use gc::{GcOptions, GcReport};
#[cfg(test)]
use object::encode_object;
pub use object::{CommitId, Links};
pub(crate) use object::{MERGE_FORMAT, sha256};
use object::{links_in, read_header, verify_object};
pub use objects::CommitInfo;
use objects::{Remembered, cyclic, oldest_first};
use publish::{PUBLISH_ATTEMPTS, again};
use refs::check_new_refs;
pub(crate) use refs::{check_ref_name, refusal};

const MARKER: &str = "CHRONOGRAPH-REPOSITORY";
const MARKER_TEXT: &str = "chronograph repository, format 1\n";
/// How often other work starts again because a garbage collection got in between.
const COLLECTED_ATTEMPTS: usize = 100;

/// A repository of version histories on disk (see the module documentation). `Send + Sync`;
/// several handles, threads and processes may use one repository at the same time.
///
/// A handle remembers the versions it stored or loaded and keeps one lineage per history: every
/// version it loads that shares a stored commit with them belongs to the lineage remembered
/// first, so the versions it loads can be diffed, merged and rebased with each other and with
/// the snapshots of that lineage. A snapshot of an independently built lineage with equal
/// commits is stored as given, but its commits load on the remembered lineage. What reaches a ref
/// is compared by commit ID ([`Repository::publish`], [`Repository::update`]), so there such a
/// snapshot is as good as a loaded one.
///
/// ```
/// use chronograph_core::{Graph, Repository};
///
/// let dir = std::env::temp_dir().join(format!("chronograph-doc-{}", std::process::id()));
/// let repo = Repository::init(&dir)?;
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b"])?;
/// let v1 = g.commit("nodes");
/// let id = repo.publish("main", &v1, None)?.commit_id();
/// let other = Repository::open(&dir)?;            // for example in another process
/// let loaded = other.checkout("main")?;
/// assert_eq!((loaded.commit_id(), loaded.message()), (id, "nodes"));
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub struct Repository {
    root: PathBuf,
    /// Where the `refs` directory really is, if known (see [`Repository::is_told`]).
    real_refs: PathBuf,
    lock_timeout: Duration,
    /// Remembered versions, one per commit (see [`Repository::remember`]). With a commit, its
    /// whole history is remembered.
    loaded: Mutex<HashMap<CommitId, Remembered>>,
}

impl fmt::Debug for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repository")
            .field("path", &self.root)
            .finish()
    }
}

impl Repository {
    /// Creates a repository at `path` (and missing parent directories), or opens the one there.
    /// A relative `path` is resolved against the current directory now (see
    /// [`Repository::path`]).
    pub fn init(path: impl AsRef<Path>) -> Result<Repository> {
        // What a stopped copy leaves behind is a repository.
        let _finish = Aside::new();
        let root = absolute(path.as_ref())?;
        for dir in [root.join("objects"), root.join("refs")] {
            create_dirs(&dir)?;
        }
        let marker = root.join(MARKER);
        if !marker.exists() {
            write_atomic(&marker, MARKER_TEXT.as_bytes(), true, || Ok(()), || Ok(()))?;
        }
        Repository::open(root)
    }

    /// Opens an existing repository; `Io` if `path` is not one. A relative `path` is resolved
    /// against the current directory now (see [`Repository::path`]).
    pub fn open(path: impl AsRef<Path>) -> Result<Repository> {
        let root = absolute(path.as_ref())?;
        let repo = Repository {
            real_refs: fs::canonicalize(root.join("refs")).unwrap_or_default(),
            root,
            lock_timeout: Duration::from_secs(10),
            loaded: Mutex::new(HashMap::new()),
        };
        repo.check()?;
        Ok(repo)
    }

    /// Checks that the directory is there and holds a repository of a format this version reads.
    pub(crate) fn check(&self) -> Result<()> {
        let marker = self.root.join(MARKER);
        match fs::read_to_string(&marker) {
            Ok(text) if text == MARKER_TEXT => Ok(()),
            Ok(_) => Err(Error::Io {
                path: marker.display().to_string(),
                message: "unsupported repository format".into(),
                raw_os_error: None,
            }),
            Err(e) => Err(Error::Io {
                path: self.root.display().to_string(),
                message: format!("not a chronograph repository ({e})"),
                raw_os_error: e.raw_os_error(),
            }),
        }
    }

    /// How long ref updates wait for another writer's lock before failing with `Locked`
    /// (default 10 seconds).
    pub fn with_lock_timeout(mut self, timeout: Duration) -> Self {
        self.lock_timeout = timeout;
        self
    }

    /// The repository directory, always absolute: a relative path given to [`Repository::init`]
    /// or [`Repository::open`] is resolved against the current directory when the handle is
    /// created, so a later change of the working directory does not move the handle.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// The commit ref `name` holds, after checking that moving the ref to `id` is a fast-forward:
    /// `NotFastForward` if the history of `id` does not hold that commit.
    fn check_fast_forward(&self, name: &str, id: CommitId) -> Result<Option<CommitId>> {
        let current = self.get_ref(name)?;
        if let Some(c) = current
            && c != id
            && !self.is_ancestor(c, id)?
        {
            return Err(Error::NotFastForward {
                name: name.into(),
                current: c.to_string(),
                new: id.to_string(),
            });
        }
        Ok(current)
    }

    /// Moves ref `name` of `repo` to `id` if that is a fast-forward (the ref is absent, or the
    /// history of `id` holds its commit). If another writer moves the ref meanwhile, the check is
    /// repeated against the new tip, so concurrent pushes see `NotFastForward`, never a conflict.
    pub(crate) fn fast_forward(repo: &Repository, name: &str, id: CommitId) -> Result<CommitId> {
        // Whoever sends a commit that has gone since has to send it again.
        let has_moved = |e: &Error| matches!(e, Error::RefConflict { .. });
        again(has_moved, || {
            let current = repo.check_fast_forward(name, id)?;
            if current == Some(id) {
                return Ok(Ok(id));
            }
            let moved = repo.update_ref(name, Some(id), current);
            Ok(moved.map(|()| id))
        })
    }

    /// Sends ref `name` to `remote` (another repository, or one served over HTTP: see
    /// [`crate::RemoteRepository`]): copies the missing commits, then fast-forwards the remote
    /// ref. `NotFastForward` if the remote moved to a commit that the history of the local one
    /// does not hold: fetch, then either merge the two or rebase the local work onto the remote
    /// tip, publish the result and push again. Of the two merges, `merge(&remote_tip, &local, ..)`
    /// is a child of the remote tip, so indexes of that version can follow; the other one is
    /// accepted, too. Returns the commit pushed.
    pub fn push<R: Remote + ?Sized>(&self, remote: &R, name: &str) -> Result<CommitId> {
        let id = self
            .get_ref(name)?
            .ok_or_else(|| Error::RefNotFound(name.into()))?;
        copying(self, remote, id, false, || {
            remote.remote_fast_forward(name, id)
        })
    }

    /// Copies the commits of `remote`'s ref `name` that this repository lacks, without moving
    /// any local ref; returns the remote commit.
    pub fn fetch<R: Remote + ?Sized>(&self, remote: &R, name: &str) -> Result<CommitId> {
        let id = remote
            .remote_ref(name)?
            .ok_or_else(|| Error::RefNotFound(name.into()))?;
        self.receive(remote, id)?;
        Ok(id)
    }

    /// Copies commit `id` with its history from `remote`. If it is here already, perhaps for long
    /// and without a ref that reaches it, it counts as stored now.
    fn receive<R: Remote + ?Sized>(&self, remote: &R, id: CommitId) -> Result<()> {
        copying(remote, self, id, false, || match self.touch(id) {
            Ok(false) => Err(self.not_stored(id)),
            touched => touched.map(drop),
        })
    }

    /// [`Repository::fetch`], then fast-forwards the local ref to the remote commit
    /// (`NotFastForward` if the histories diverged: load the fetched commit, merge the local
    /// work into it or rebase onto it, and publish).
    pub fn pull<R: Remote + ?Sized>(&self, remote: &R, name: &str) -> Result<CommitId> {
        let id = self.fetch(remote, name)?;
        copying(remote, self, id, true, || {
            Repository::fast_forward(self, name, id)
        })
    }

    /// Creates (or opens) the repository at `path` and copies every ref with its history into
    /// it, fast-forward only (see [`Repository::copy_refs_from`] for what a failure leaves in a
    /// repository that exists). The new handle has this handle's lock timeout, which already
    /// applies to the ref updates of the copy.
    pub fn clone_to(&self, path: impl AsRef<Path>) -> Result<Repository> {
        let dest = Repository::init(path)?.with_lock_timeout(self.lock_timeout);
        dest.copy_refs_from(self)?;
        Ok(dest)
    }

    /// Creates (or opens) the repository at `path` and copies every ref of `remote` with its
    /// history into it, fast-forward only (see [`Repository::copy_refs_from`] for what a failure
    /// leaves in a repository that exists) — for example from a [`crate::RemoteRepository`].
    /// The ref updates use the default lock timeout; to choose another, open the destination
    /// with [`Repository::with_lock_timeout`] and call [`Repository::copy_refs_from`].
    pub fn clone_from<R: Remote + ?Sized>(
        remote: &R,
        path: impl AsRef<Path>,
    ) -> Result<Repository> {
        let dest = Repository::init(path)?;
        dest.copy_refs_from(remote)?;
        Ok(dest)
    }

    /// Copies every ref of `remote` with its history into this repository, fast-forward only,
    /// with this handle's lock timeout for the ref updates. [`Repository::clone_from`] is
    /// [`Repository::init`] followed by this.
    ///
    /// All commits are copied first and every move is checked before the first one is made, so
    /// a ref that diverged here (`NotFastForward`), or one that cannot be created beside the
    /// refs that exist, leaves every ref where it was. The moves themselves are atomic one by
    /// one, not together: if another writer gets in between, or the copy is cancelled or its
    /// process ends, some refs may have moved. Every ref then still holds a whole history, and
    /// calling this again continues.
    pub fn copy_refs_from<R: Remote + ?Sized>(&self, remote: &R) -> Result<()> {
        let refs = remote.remote_refs()?;
        for &(_, id) in &refs {
            self.receive(remote, id)?;
        }
        let mut new = Vec::new();
        for (name, id) in &refs {
            let check = || self.check_fast_forward(name, *id);
            if copying(remote, self, *id, true, check)?.is_none() {
                match self.check_new_ref(name) {
                    // No ref is there yet; the move waits for whoever holds the lock.
                    Err(Error::Locked(_)) => {}
                    checked => checked?,
                }
                new.push(name.as_str());
            }
        }
        check_new_refs(&new)?;
        for (name, id) in &refs {
            copying(remote, self, *id, true, || {
                Repository::fast_forward(self, name, *id)
            })?;
        }
        Ok(())
    }
}

/// Commit IDs per request of the replication protocol (pages of histories, presence checks, reads).
pub(crate) const MAX_BATCH: usize = 4096;
/// Object bytes per batch: a batch read stops once its objects reach it (the last one may pass
/// it), and an upload stays within it, framing included, unless a single object is larger.
pub(crate) const BATCH_BYTES: usize = 64 << 20;
/// Size of the first page of a history [`transfer`] asks for; later pages double up to
/// [`MAX_BATCH`].
const FIRST_PAGE: usize = 16;
/// Commits that one [`transfer`] copies at most. It has to list them all before it can copy the
/// oldest, so without a limit a remote that never ends its listing would fill the memory.
const MAX_TRANSFER: usize = 1 << 24;
/// The pages of one [`transfer`] list at most this many times as many commits. After a merge, a
/// page can show again what was on an earlier one, but a remote may not go on with that for ever.
const MAX_REPETITION: usize = 4;

/// Runs `work`, which needs commit `id` of `from` in `to`: copies it there first, unless it has been
/// (`copied`), and again whenever a garbage collection of `to` has deleted a part of its history.
fn copying<A: Remote + ?Sized, B: Remote + ?Sized, T>(
    from: &A,
    to: &B,
    id: CommitId,
    mut copied: bool,
    work: impl Fn() -> Result<T>,
) -> Result<T> {
    let mut last = Error::CommitNotFound(id.to_string());
    for _ in 0..COLLECTED_ATTEMPTS {
        if !copied && !transfer(from, to, id)? {
            continue;
        }
        match work() {
            Err(e @ Error::CommitNotFound(_)) => (last, copied) = (e, false),
            other => return other,
        }
    }
    Err(last)
}

/// What [`transfer`] knows about a commit.
#[derive(PartialEq)]
enum Found {
    /// A commit that is missing links to it.
    Linked,
    /// `to` lacks it, and it has these links.
    Missing(Links),
    /// `to` stores it, and so its history.
    Stored,
}

/// Copies the commits of `id`'s history that `to` lacks from `from`, each after those it links to,
/// so that `to` never holds a commit without its history. Finds them by listing `from`'s history
/// in pages of growing size and asking `to` which it stores (not going past those it has: their
/// histories are there too), then copies them in batches. Every object is checked against its ID
/// and against the history listed. `LimitExceeded` if more than [`MAX_TRANSFER`] are missing.
/// Returns `false` if a garbage collection of `to` has deleted meanwhile what they build on.
fn transfer<A: Remote + ?Sized, B: Remote + ?Sized>(
    from: &A,
    to: &B,
    id: CommitId,
) -> Result<bool> {
    transfer_at_most(MAX_TRANSFER, from, to, id)
}

fn transfer_at_most<A: Remote + ?Sized, B: Remote + ?Sized>(
    limit: usize,
    from: &A,
    to: &B,
    id: CommitId,
) -> Result<bool> {
    let bad = |why: String| invalid(format!("the history of {id} was listed incorrectly: {why}"));
    let mut found = HashMap::from([(id, Found::Linked)]);
    let mut missing = 0;
    // The commits that are linked to and were on no page yet, among others.
    let mut open = VecDeque::from([id]);
    let mut page = FIRST_PAGE;
    let mut listed = 0;
    loop {
        let mut starts = Vec::new();
        while starts.len() < page
            && let Some(c) = open.pop_front()
        {
            if found.get(&c) == Some(&Found::Linked) {
                starts.push(c);
            }
        }
        if starts.is_empty() {
            break;
        }
        let commits = match starts[..] {
            [start] => from.remote_chain(start, page)?,
            _ => from.remote_chains(&starts, page)?,
        };
        let links = check_page(&starts, page, &commits).map_err(bad)?;
        listed += commits.len();
        let unknown = |c: &CommitId| matches!(found.get(c), None | Some(Found::Linked));
        let new: Vec<CommitId> = commits.iter().map(|&(c, _)| c).filter(unknown).collect();
        let present = to.remote_has(&new)?;
        if present.len() != new.len() {
            return Err(invalid(
                "the presence check answered for the wrong number of commits",
            ));
        }
        let present = new.into_iter().zip(present);
        let stored: HashSet<CommitId> = present.filter(|p| p.1).map(|p| p.0).collect();
        let mut next = VecDeque::from(starts);
        while let Some(c) = next.pop_front() {
            poll();
            match links.get(&c) {
                _ if !matches!(found.get(&c), None | Some(Found::Linked)) => {}
                _ if stored.contains(&c) => {
                    found.insert(c, Found::Stored);
                }
                Some(&links) => {
                    found.insert(c, Found::Missing(links));
                    missing += 1;
                    next.extend(links.iter());
                }
                // On another page.
                None => {
                    if found.insert(c, Found::Linked).is_none() {
                        open.push_back(c);
                    }
                }
            }
        }
        if missing > limit {
            return Err(Error::LimitExceeded(format!(
                "more than {limit} commits of the history of {id} are missing, the most that one \
                 transfer copies"
            )));
        }
        if listed / MAX_REPETITION > limit {
            return Err(Error::LimitExceeded(format!(
                "the pages that list the history of {id} repeat its commits too often"
            )));
        }
        page = (page * 2).min(MAX_BATCH);
    }
    let links = |c| match found.get(&c) {
        Some(&Found::Missing(links)) => Ok(Some(links)),
        _ => Ok(None),
    };
    // A commit's ID covers those it links to, so nobody can make one that leads back to itself.
    let circle = |c| bad(format!("commit {c} comes twice on one line of descent"));
    let missing = oldest_first(&[id], links, circle)?;
    let mut done = 0;
    while done < missing.len() {
        let wanted = &missing[done..missing.len().min(done + MAX_BATCH)];
        let objects = from.remote_read(wanted)?;
        if objects.is_empty() || objects.len() > wanted.len() {
            return Err(invalid("a batch read returned the wrong number of objects"));
        }
        let mut batch = Vec::with_capacity(objects.len());
        for (bytes, &c) in objects.into_iter().zip(wanted) {
            poll();
            let links = verify_object(c, &bytes)?;
            if found.get(&c) != Some(&Found::Missing(links)) {
                return Err(invalid(format!(
                    "commit {c} does not continue the history listed"
                )));
            }
            batch.push((c, bytes));
        }
        match to.remote_write(&batch) {
            Err(Error::CommitNotFound(_)) => return Ok(false),
            written => written?,
        }
        done += batch.len();
    }
    Ok(true)
}

/// After a lost push reply, follow both kinds of links from the tip reported by the retry.
pub(crate) fn history_holds(remote: &impl Remote, tip: CommitId, wanted: CommitId) -> Result<bool> {
    let mut open = vec![tip];
    let mut seen = HashSet::new();
    let mut limit = FIRST_PAGE;
    let mut listed = 0;
    while let Some(start) = open.pop() {
        if seen.contains(&start) {
            continue;
        }
        let commits = remote.remote_chain(start, limit)?;
        let page = check_page(&[start], limit, &commits).map_err(invalid)?;
        listed += commits.len();
        if listed > MAX_TRANSFER {
            return Err(Error::LimitExceeded(format!(
                "too many commits in the history of {tip}"
            )));
        }
        for (id, links) in commits {
            if id == wanted || links.iter().any(|c| c == wanted) {
                return Ok(true);
            }
            if seen.insert(id) {
                open.extend(links.iter().filter(|c| !page.contains_key(c)));
            }
        }
        limit = (limit * 2).min(MAX_BATCH);
    }
    Ok(false)
}

/// A page of the histories of `ids` (see [`Remote::remote_chains`]). `links` reads the links of a
/// commit.
fn page_of(
    ids: &[CommitId],
    limit: usize,
    mut links: impl FnMut(CommitId) -> Result<Links>,
) -> Result<Vec<(CommitId, Links)>> {
    let mut page = Vec::new();
    let mut linked = HashSet::new();
    let mut next: VecDeque<CommitId> = ids.iter().copied().collect();
    next.retain(|&c| linked.insert(c));
    let mut twice = false;
    while page.len() < limit
        && let Some(c) = next.pop_front()
    {
        let links = links(c)?;
        for link in links.iter() {
            if linked.insert(link) {
                next.push_back(link);
            } else {
                twice = true;
            }
        }
        page.push((c, links));
    }
    if twice {
        // After a merge, two ways may lead to one commit; round in circles they may not.
        let links: HashMap<CommitId, Links> = page.iter().copied().collect();
        oldest_first(ids, |c| Ok(links.get(&c).copied()), cyclic)?;
    }
    Ok(page)
}

/// The links of the commits on a page that begins with `starts` (see [`Remote::remote_chains`]), or
/// what is wrong with it.
fn check_page(
    starts: &[CommitId],
    limit: usize,
    commits: &[(CommitId, Links)],
) -> std::result::Result<HashMap<CommitId, Links>, String> {
    let first = commits.iter().take(starts.len()).map(|(c, _)| c);
    if !first.eq(starts) || commits.len() > limit {
        return Err("another page than the one asked for".into());
    }
    let mut page = HashMap::with_capacity(commits.len());
    let mut linked: HashSet<CommitId> = starts.iter().copied().collect();
    for &(c, links) in commits {
        if !linked.contains(&c) {
            return Err(format!("nothing leads to commit {c}"));
        }
        if page.insert(c, links).is_some() {
            return Err(format!("commit {c} comes twice"));
        }
        linked.extend(links.iter());
    }
    // Only the page on which a history ends is not full. That is where its root is, and nothing on
    // it leads elsewhere.
    let ends = linked.len() == page.len() && commits.iter().any(|(_, l)| l.parent.is_none());
    if commits.len() < limit && !ends {
        return Err("a page that ends early".into());
    }
    Ok(page)
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Repository {}
    impl Sealed for crate::remote::RemoteRepository {}
}

/// The other side of [`Repository::push`], [`Repository::fetch`], [`Repository::pull`] and
/// [`Repository::clone_from`]: another [`Repository`] or a [`crate::RemoteRepository`] reached
/// over HTTP. Sealed: the methods are the replication protocol, not an extension point.
pub trait Remote: sealed::Sealed {
    /// A page of the history of `id`: up to `limit` commits, the nearest ones first, each once and
    /// with its links.
    #[doc(hidden)]
    fn remote_chain(&self, id: CommitId, limit: usize) -> Result<Vec<(CommitId, Links)>> {
        self.remote_chains(&[id], limit)
    }
    /// A page of the histories of `ids` together, which come first.
    #[doc(hidden)]
    fn remote_chains(&self, ids: &[CommitId], limit: usize) -> Result<Vec<(CommitId, Links)>>;
    /// For each of `ids`, whether it is stored.
    #[doc(hidden)]
    fn remote_has(&self, ids: &[CommitId]) -> Result<Vec<bool>>;
    /// The objects of `ids`, in order: all of them, or a nonempty prefix when they exceed the
    /// batch size.
    #[doc(hidden)]
    fn remote_read(&self, ids: &[CommitId]) -> Result<Vec<Vec<u8>>>;
    /// Stores `objects` in order; what each one links to is stored or earlier in the list.
    #[doc(hidden)]
    fn remote_write(&self, objects: &[(CommitId, Vec<u8>)]) -> Result<()>;
    #[doc(hidden)]
    fn remote_ref(&self, name: &str) -> Result<Option<CommitId>>;
    #[doc(hidden)]
    fn remote_refs(&self) -> Result<Vec<(String, CommitId)>>;
    #[doc(hidden)]
    fn remote_fast_forward(&self, name: &str, id: CommitId) -> Result<CommitId>;
}

impl Repository {
    /// `id` and up to `limit - 1` of its ancestors, from parent to parent, and the parent of the
    /// last one listed (`None` once the root is listed), for clients that do not know merges.
    pub(crate) fn ancestors(
        &self,
        id: CommitId,
        limit: usize,
    ) -> Result<(Vec<CommitId>, Option<CommitId>)> {
        let mut chain = Vec::new();
        let mut listed = HashSet::new();
        let mut cur = Some(id);
        while let Some(c) = cur {
            if !listed.insert(c) {
                return Err(cyclic(c));
            }
            if chain.len() == limit.max(1) {
                break;
            }
            cur = self.links_of(c)?.parent;
            chain.push(c);
        }
        Ok((chain, cur))
    }
}

impl Remote for Repository {
    fn remote_chains(&self, ids: &[CommitId], limit: usize) -> Result<Vec<(CommitId, Links)>> {
        page_of(ids, limit, |c| self.links_of(c))
    }

    fn remote_has(&self, ids: &[CommitId]) -> Result<Vec<bool>> {
        Ok(ids.iter().map(|&id| self.contains(id)).collect())
    }

    fn remote_read(&self, ids: &[CommitId]) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        let mut size = 0;
        for &id in ids {
            if !out.is_empty() && size >= BATCH_BYTES {
                break;
            }
            let bytes = self.object_bytes(id)?;
            size += bytes.len();
            out.push(bytes);
        }
        Ok(out)
    }

    fn remote_write(&self, objects: &[(CommitId, Vec<u8>)]) -> Result<()> {
        for (id, bytes) in objects {
            self.receive_object(*id, bytes)?;
        }
        Ok(())
    }

    fn remote_ref(&self, name: &str) -> Result<Option<CommitId>> {
        self.get_ref(name)
    }

    fn remote_refs(&self) -> Result<Vec<(String, CommitId)>> {
        self.refs()
    }

    fn remote_fast_forward(&self, name: &str, id: CommitId) -> Result<CommitId> {
        Repository::fast_forward(self, name, id)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io;
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::graph::Graph;

    /// File-system steps of repository operations on this thread, recorded while traced.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) enum Event {
        Created(PathBuf),
        Renamed(PathBuf),
        Removed(PathBuf),
        Synced(PathBuf),
    }

    thread_local! {
        static EVENTS: RefCell<Option<Vec<Event>>> = const { RefCell::new(None) };
        static FAIL_SYNC: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        pub(super) static FORCED_TEMP: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        static ON_STEP: RefCell<Option<Hook>> = const { RefCell::new(None) };
        pub(super) static LOOKS: Cell<bool> = const { Cell::new(false) };
    }

    type Hook = Box<dyn FnMut(&str)>;

    /// Runs what a test interleaves with the operation of this thread at step `at`.
    pub(super) fn step(at: &str) {
        // Taken out meanwhile: the operations it performs are not interleaved themselves.
        if let Some(mut hook) = ON_STEP.with(|h| h.borrow_mut().take()) {
            hook(at);
            ON_STEP.with(|h| *h.borrow_mut() = Some(hook));
        }
    }

    /// A step of a look at refs ([`Repository::look_up`]). Every operation takes many of them, so
    /// only the test of these looks gets to see them.
    pub(super) fn look(at: &str) {
        if LOOKS.get() {
            step(at);
        }
    }

    /// Runs `f` and calls `hook` at every step of the operations it performs on this thread.
    pub(super) fn interleaved<T>(hook: impl FnMut(&str) + 'static, f: impl FnOnce() -> T) -> T {
        ON_STEP.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        let out = f();
        ON_STEP.with(|h| *h.borrow_mut() = None);
        out
    }

    /// The name the next temporary file must try first, if a test chose one.
    pub(super) fn forced_temp_name() -> Option<PathBuf> {
        FORCED_TEMP.with(|names| names.borrow_mut().pop())
    }

    pub(super) fn observe(event: Event) {
        EVENTS.with(|events| {
            if let Some(log) = events.borrow_mut().as_mut() {
                log.push(event);
            }
        });
    }

    /// Records a directory sync, or fails it if the test asked for that.
    pub(super) fn observe_sync(dir: &Path) -> io::Result<()> {
        if FAIL_SYNC.with(|f| f.borrow().as_deref() == Some(dir)) {
            return Err(io::Error::other("injected sync failure"));
        }
        observe(Event::Synced(dir.to_path_buf()));
        Ok(())
    }

    /// Runs `f` and returns its result with the steps it took.
    pub(super) fn traced<T>(f: impl FnOnce() -> T) -> (T, Vec<Event>) {
        EVENTS.with(|events| *events.borrow_mut() = Some(Vec::new()));
        let out = f();
        let events = EVENTS.with(|events| events.borrow_mut().take());
        (out, events.unwrap_or_default())
    }

    /// Runs `f` with every sync of `dir` failing.
    pub(super) fn failing_sync<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
        FAIL_SYNC.with(|fail| *fail.borrow_mut() = Some(dir.to_path_buf()));
        let out = f();
        FAIL_SYNC.with(|fail| *fail.borrow_mut() = None);
        out
    }

    pub(super) struct TempDir(pub(super) PathBuf);

    impl TempDir {
        pub(super) fn new(tag: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!(
                "chronograph-repo-unit-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A root and a child commit whose objects land in different fan-out directories.
    pub(super) fn two_commits() -> (Snapshot, Snapshot) {
        for k in 0.. {
            let mut g = Graph::directed();
            g.add_node("a").unwrap();
            let root = g.commit(&format!("root {k}"));
            g.add_node("b").unwrap();
            let child = g.commit("child");
            if root.commit_id().to_string()[..2] != child.commit_id().to_string()[..2] {
                return (root, child);
            }
        }
        unreachable!()
    }

    type Page = Vec<(CommitId, Links)>;

    /// A source that lists histories and has no objects.
    struct Listing<F> {
        page: F,
        asked: std::sync::atomic::AtomicUsize,
    }

    impl<F: Fn(&[CommitId], usize) -> Result<Page>> Listing<F> {
        fn new(page: F) -> Self {
            let asked = Default::default();
            Listing { page, asked }
        }

        /// What comes of copying the history of `id` to an empty repository, and how many pages
        /// were asked for.
        fn copy(&self, limit: usize, id: CommitId) -> (Error, usize) {
            let tmp = TempDir::new("listing");
            let repo = Repository::init(tmp.0.join("r")).unwrap();
            let error = transfer_at_most(limit, self, &repo, id).unwrap_err();
            (error, self.asked.swap(0, Ordering::Relaxed))
        }
    }

    impl<F> sealed::Sealed for Listing<F> {}

    impl<F: Fn(&[CommitId], usize) -> Result<Page>> Remote for Listing<F> {
        fn remote_chains(&self, ids: &[CommitId], limit: usize) -> Result<Page> {
            self.asked.fetch_add(1, Ordering::Relaxed);
            (self.page)(ids, limit)
        }

        fn remote_has(&self, _: &[CommitId]) -> Result<Vec<bool>> {
            unreachable!()
        }

        fn remote_read(&self, _: &[CommitId]) -> Result<Vec<Vec<u8>>> {
            Err(invalid("listed"))
        }

        fn remote_write(&self, _: &[(CommitId, Vec<u8>)]) -> Result<()> {
            unreachable!()
        }

        fn remote_ref(&self, _: &str) -> Result<Option<CommitId>> {
            unreachable!()
        }

        fn remote_refs(&self) -> Result<Vec<(String, CommitId)>> {
            unreachable!()
        }

        fn remote_fast_forward(&self, _: &str, _: CommitId) -> Result<CommitId> {
            unreachable!()
        }
    }

    /// A made-up commit ID.
    pub(super) fn commit(k: u64) -> CommitId {
        CommitId(sha256(&k.to_le_bytes()))
    }

    pub(super) fn links(parent: Option<CommitId>, merged: Option<CommitId>) -> Links {
        Links { parent, merged }
    }

    /// With merges, too, a transfer takes about as many pages as there are commits for: a page
    /// follows both links, and the next one goes on wherever it ended.
    #[test]
    fn a_history_with_merges_is_listed_in_few_pages() {
        // Every third commit is a merge with the one before it, of a branch of two commits that
        // began at one of the last ten merges. In the second history the branch is the parent.
        let n = 30_000;
        let history = |c: u64, swapped: bool| match c % 3 {
            _ if c == 0 => links(None, None),
            0 if swapped => links(Some(commit(c - 1)), Some(commit(c - 3))),
            0 => links(Some(commit(c - 3)), Some(commit(c - 1))),
            1 => links(Some(commit(3 * (c / 3).saturating_sub(c * 7 % 10))), None),
            _ => links(Some(commit(c - 1)), None),
        };
        let numbers: HashMap<CommitId, u64> = (0..=n).map(|k| (commit(k), k)).collect();
        for swapped in [false, true] {
            let read = |c: CommitId| Ok(history(numbers[&c], swapped));
            let source = Listing::new(|ids: &[CommitId], limit| page_of(ids, limit, read));
            let (error, pages) = source.copy(MAX_TRANSFER, commit(n));
            assert_eq!(error, invalid("listed"));
            // A line of as many commits takes 9 pages for the first 8,176 and 6 for the rest.
            assert!((15..=17).contains(&pages), "{pages}");
        }
    }

    #[test]
    fn a_listing_that_goes_on_repeating_itself_is_given_up() {
        // Commits with even numbers are on a line, and every other one links to the first of them.
        // A page begins with what was asked for, and is filled with that line from its beginning.
        let next = |k: u64| links(Some(commit(k + 2)), (k % 2 == 1).then(|| commit(0)));
        let numbers: HashMap<CommitId, u64> = (0..12_000).map(|k| (commit(k), k)).collect();
        let source = Listing::new(|ids: &[CommitId], limit| {
            let asked = ids.iter().map(|c| numbers[c]);
            let line = (0..).step_by(2).filter(|&k| !ids.contains(&commit(k)));
            let page = asked.chain(line).take(limit);
            Ok(page.map(|k| (commit(k), next(k))).collect())
        });
        let (error, pages) = source.copy(10_000, commit(1));
        assert!(
            matches!(&error, Error::LimitExceeded(m) if m.contains("too often")),
            "{error:?}"
        );
        // Nine pages of up to 4096 commits, and then as many of 4096 as make 40,000 in all.
        assert_eq!(pages, 9 + 8);
    }

    #[test]
    fn a_listing_without_an_end_is_given_up() {
        let tmp = TempDir::new("endless");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        // Every page lists commits that were not listed before.
        let source = Listing::new(|ids: &[CommitId], limit| {
            let line = std::iter::successors(Some(ids[0]), |c| Some(CommitId(sha256(&c.0))));
            let line: Vec<CommitId> = line.take(limit + 1).collect();
            let page = line.windows(2).map(|w| (w[0], links(Some(w[1]), None)));
            Ok(page.collect())
        });
        let (error, pages) = source.copy(10_000, CommitId([7; 32]));
        assert!(
            matches!(&error, Error::LimitExceeded(m) if m.contains("10000 commits")),
            "{error:?}"
        );
        // Pages of 16, 32, ... 4096 commits: ten of them hold 12,272.
        assert_eq!(pages, 10);
        // A history of exactly the limit is copied.
        let mut tip = Graph::directed().commit("0");
        for k in 1..40 {
            tip = tip.branch().commit(&k.to_string());
        }
        let from = Repository::init(tmp.0.join("from")).unwrap();
        let id = from.store(&tip).unwrap();
        assert!(matches!(
            transfer_at_most(39, &from, &repo, id),
            Err(Error::LimitExceeded(_))
        ));
        assert!(!repo.contains(id));
        transfer_at_most(40, &from, &repo, id).unwrap();
        assert_eq!(repo.log(id).unwrap().len(), 40);
    }
}
