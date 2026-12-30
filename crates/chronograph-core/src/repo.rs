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
//! <repository>/CHRONOGRAPH-REPOSITORY   marker with the repository format: 2 once there are packs
//! <repository>/objects/ab/cdef…         commit objects, named by their ID, immutable
//! <repository>/packs/<random>.pack      many commit objects in one file, immutable
//! <repository>/refs/<name>              the commit ID a ref points to, in hex
//! <repository>/refs/<name>.lock         held while the ref is updated
//! <repository>/objects/ab/cdef….trash   an object that a garbage collection may delete
//! <repository>/packs/<random>.pack.trash   a pack that a garbage collection may delete
//! <repository>/gc.lock                  held by a garbage collection, a repair, or who packs
//! ```
//!
//! Files are written to a temporary file, synced and renamed into place (on POSIX their directory
//! is synced as well, and so is the parent of every directory created), and an object is written
//! after those it links to, which are durable by then, so the presence of an object implies that
//! its whole history is present. A ref changes only through a compare-and-swap under its lock file,
//! so concurrent writers in different processes never lose an update: [`Repository::publish`]
//! replays its commits on the new tip ([`crate::rebase`]) when another writer got there first.
//! Whoever stores many commits at once writes a pack instead of thousands of files, and
//! [`Repository::pack`] moves old commits into packs, so that long histories are read and copied quickly.
//! Reading needs no lock. Only [`Repository::gc`] deletes objects, those that no ref reaches; readers
//! and writers can go on meanwhile. What a disk has lost or changed is found by [`Repository::verify`]
//! and put back by [`Repository::repair`].

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::cancel::Aside;
use crate::error::{Error, Result};
#[cfg(doc)]
use crate::graph::Snapshot;

mod copies;
mod files;
mod gc;
mod object;
mod objects;
mod pack;
mod packing;
mod publish;
mod refs;
#[cfg(test)]
mod tests;
mod transfer;
mod verify;

pub(crate) use files::name_below;
use files::{absolute, create_dirs, reading, write_atomic};
pub use gc::{GcOptions, GcReport};
pub use object::{CommitId, Links};
pub(crate) use object::{MERGE_FORMAT, sha256};
pub use objects::CommitInfo;
use objects::Remembered;
use pack::Packs;
pub use packing::{PackOptions, PackReport};
pub(crate) use refs::{check_ref_name, refusal};
pub use transfer::Remote;
pub(crate) use transfer::{BATCH_BYTES, MAX_BATCH, history_holds};
pub use verify::{RepairReport, VerifyReport};

const MARKER: &str = "CHRONOGRAPH-REPOSITORY";
const MARKER_TEXT: &str = "chronograph repository, format 1\n";
/// What the marker says once there are packs, which versions before 0.5 do not know.
const PACKS_TEXT: &str = "chronograph repository, format 2\n";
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
    packs: Packs,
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
            // If only the marker was lost, versions that do not know packs must keep their hands off.
            let packs = fs::read_dir(root.join("packs"));
            let text = match packs.is_ok_and(|mut packs| packs.next().is_some()) {
                true => PACKS_TEXT,
                false => MARKER_TEXT,
            };
            write_atomic(&marker, text.as_bytes(), true, || Ok(()), || Ok(()))?;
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
            packs: Packs::default(),
        };
        repo.check()?;
        Ok(repo)
    }

    /// Checks that the directory is there and holds a repository of a format this version reads.
    pub(crate) fn check(&self) -> Result<()> {
        let marker = self.root.join(MARKER);
        match reading(&marker, || fs::read_to_string(&marker)) {
            Ok(text) if [MARKER_TEXT, PACKS_TEXT].contains(&&*text) => Ok(()),
            Ok(_) => Err(Error::Io {
                path: marker.display().to_string(),
                message: "unsupported repository format".into(),
                raw_os_error: None,
            }),
            Err(e) => Err(Error::Io {
                path: match marker.is_dir() {
                    true => marker.display().to_string(),
                    false => self.root.display().to_string(),
                },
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
}
