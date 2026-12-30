//! Bindings of durable repositories: ``Repository`` (commits stored under content-addressed IDs,
//! compare-and-swap refs, replication, garbage collection), its ``Transaction`` context manager,
//! ``CommitInfo``, ``GcReport``, ``VerifyReport`` and ``RepairReport`` records, and replication over
//! HTTP (``RemoteRepository``, ``RepositoryServer``). File-system and network work runs with the
//! interpreter detached.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chronograph_core as core;
use core::Remote;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};

use crate::arg::{self, Items};
use crate::attrs::{entries_of, key_of};
use crate::cancel::{self, Compute, Failure, list, program};
use crate::resolve::{self, Resolve};
use crate::{IntoPyResult, PySnapshot, exc, type_name};

mod remote;
mod reports;
mod server;
mod tls;
mod transaction;

pub(crate) use remote::{_open_remote_repository, PyRemoteRepository};
pub(crate) use reports::{PyCommitInfo, PyGcReport, PyPackReport, PyRepairReport, PyVerifyReport};
use server::CheckLink;
pub(crate) use server::{PyPush, PyRepositoryServer, end_servers};
pub(crate) use transaction::PyTransaction;
use transaction::TxState;

fn parse_id(id: &str) -> PyResult<core::CommitId> {
    id.parse::<core::CommitId>().py()
}

fn parse_opt(id: Option<&str>) -> PyResult<Option<core::CommitId>> {
    id.map(parse_id).transpose()
}

/// A finite number of seconds >= 0 (> 0 if `positive`).
pub(crate) fn seconds(what: &str, seconds: f64, positive: bool) -> PyResult<Duration> {
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|d| !(positive && d.is_zero()))
        .ok_or_else(|| {
            core::Error::InvalidArgument(format!(
                "{what} must be a finite number of seconds {} 0 and < 2**64, not {seconds:?}",
                if positive { ">" } else { ">=" }
            ))
        })
        .py()
}

fn lock_timeout(value: f64) -> PyResult<Duration> {
    seconds("lock_timeout", value, false)
}

/// Runs `op` with the interpreter detached on the repository ``remote`` stands for: a
/// ``Repository`` or a ``RemoteRepository``.
fn with_remote<T: Send>(
    py: Python<'_>,
    remote: &Bound<'_, PyAny>,
    op: impl FnOnce(&(dyn Remote + Sync)) -> T + Send,
) -> PyResult<T> {
    if let Ok(local) = remote.cast::<PyRepository>() {
        let repo = &local.get().inner;
        py.compute(move || op(repo))
    } else if let Ok(http) = remote.cast::<PyRemoteRepository>() {
        let repo = &http.get().inner;
        py.compute(move || op(repo))
    } else {
        Err(PyTypeError::new_err(format!(
            "remote must be a Repository or a RemoteRepository, not {}",
            type_name(remote)
        )))
    }
}

/// A repository of version histories on disk. Commits are stored under content-addressed
/// commit IDs (``Snapshot.commit_id``: equal histories have equal IDs in every process) and
/// named refs are updated with compare-and-swap under lock files, so several threads and
/// processes can use one repository at the same time without losing updates.
/// ``Repository(path)`` opens an existing repository (RepositoryError if ``path`` is not one);
/// ``Repository.init(path)`` creates one. ``lock_timeout`` (seconds) bounds how long a ref
/// update waits for another writer (RepositoryLockedError). A handle remembers the versions it
/// stored or loaded and keeps one lineage per history, so versions it loads share a lineage and
/// can be diffed, merged and rebased together (a snapshot built independently with equal
/// commits is stored as given, but loads return the remembered lineage). Repositories pickle
/// by path.
#[pyclass(name = "Repository", module = "chronograph", frozen, weakref)]
pub(crate) struct PyRepository {
    inner: core::Repository,
    lock_timeout: f64,
}

impl PyRepository {
    fn open_at(py: Python<'_>, path: PathBuf, timeout: f64, create: bool) -> PyResult<Self> {
        let duration = lock_timeout(timeout)?;
        let inner = py
            .compute(move || {
                if create {
                    core::Repository::init(path)
                } else {
                    core::Repository::open(path)
                }
            })
            .py()?
            .with_lock_timeout(duration);
        Ok(PyRepository {
            inner,
            lock_timeout: timeout,
        })
    }

    /// The version that ref `name` points to, if there is such a ref.
    fn tip(&self, py: Python<'_>, name: &str) -> PyResult<Option<core::Snapshot>> {
        let repo = &self.inner;
        py.compute(|| match repo.checkout(name) {
            Err(core::Error::RefNotFound(_)) => Ok(None),
            tip => tip.map(Some),
        })
        .py()
    }
}

#[pymethods]
impl PyRepository {
    #[new]
    #[pyo3(signature = (path, *, lock_timeout = 10.0))]
    fn new(
        py: Python<'_>,
        path: PathBuf,
        #[pyo3(from_py_with = arg::lock_timeout)] lock_timeout: f64,
    ) -> PyResult<Self> {
        PyRepository::open_at(py, path, lock_timeout, false)
    }

    /// Creates a repository at ``path`` (and missing parent directories), or opens the one
    /// there.
    #[staticmethod]
    #[pyo3(signature = (path, *, lock_timeout = 10.0))]
    fn init(
        py: Python<'_>,
        path: PathBuf,
        #[pyo3(from_py_with = arg::lock_timeout)] lock_timeout: f64,
    ) -> PyResult<Self> {
        PyRepository::open_at(py, path, lock_timeout, true)
    }

    /// The repository directory, as an absolute ``pathlib.Path`` (a relative path is resolved
    /// against the working directory when the handle is created).
    #[getter]
    fn path<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        py.import("pathlib")?
            .getattr("Path")?
            .call1((self.inner.path(),))
    }

    /// Seconds a ref update waits for another writer's lock before RepositoryLockedError.
    #[getter]
    fn lock_timeout(&self) -> f64 {
        self.lock_timeout
    }

    /// Whether commit ``commit_id`` (and therefore its whole history) is stored. This looks at the
    /// disk, not at what the handle remembers: False once ``gc``, in any process, has deleted the
    /// commit, also when ``load`` still returns it from memory. ``RepositoryError``, as from ``load``, if a
    /// pack that may hold the commit cannot be read. The lookup runs with the
    /// interpreter detached.
    fn __contains__(&self, py: Python<'_>, commit_id: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Some(id) = commit_id_in(commit_id)? else {
            return Ok(false);
        };
        let repo = &self.inner;
        py.compute(move || repo.try_contains(id)).py()
    }

    /// Stores the commits of ``snapshot``'s history that are not stored yet, with those of the
    /// versions merged into it, and returns its commit ID. What a stored commit builds on is taken to
    /// be stored, too: ``repair`` puts back what the disk has lost there. Does not move any ref (see
    /// ``publish``): until one reaches the commit, ``gc`` keeps it for its minimum age, counted
    /// from now.
    fn store(&self, py: Python<'_>, snapshot: PyRef<'_, PySnapshot>) -> PyResult<String> {
        let (repo, snap) = (&self.inner, snapshot.inner.clone());
        Ok(py.compute(move || repo.store(&snap)).py()?.to_string())
    }

    /// The version ``commit_id`` as a Snapshot. Every commit object read is verified against its
    /// ID (SnapshotFormatError for a corrupted repository); CommitNotFoundError if it is not
    /// stored. Versions this handle remembers (stored or loaded through it) come from memory,
    /// and a history is read only back to the newest remembered version: to check what is on
    /// disk, load through a fresh handle or after ``forget()``. A merge knows what it merged:
    /// to undo a commit that came in with it, load that commit through the same handle and pass
    /// its ``version_id`` to ``revert``.
    fn load(&self, py: Python<'_>, commit_id: &str) -> PyResult<PySnapshot> {
        let (repo, id) = (&self.inner, parse_id(commit_id)?);
        let inner = py.compute(move || repo.load(id)).py()?;
        Ok(PySnapshot::from(inner))
    }

    /// The commits of ``commit_id``'s history, oldest first: every commit once and after those it
    /// builds on. For a merge that is the history of its parent, then what the merge brought in,
    /// then the merge. With a nonnegative ``limit``, reads and checks only up to that many
    /// commits, newest first: nearest by number of links, parent before the version merged.
    /// With ``after``, resume that newest-first order after the given commit, even without a
    /// limit. Reads headers through ``after``; raises ``InvalidValueError`` if it is not in the history.
    #[pyo3(signature = (commit_id, *, limit = None, after = None))]
    fn log<'py>(
        &self,
        py: Python<'py>,
        commit_id: &str,
        #[pyo3(from_py_with = arg::limit)] limit: Option<usize>,
        after: Option<&str>,
    ) -> PyResult<Bound<'py, PyList>> {
        let (repo, id) = (&self.inner, parse_id(commit_id)?);
        let after = parse_opt(after)?;
        let commits = py
            .compute(move || match (limit, after) {
                (None, None) => repo.log(id),
                _ => repo.log_page(id, limit.unwrap_or(usize::MAX), after),
            })
            .py()?;
        let info = |c: core::CommitInfo| PyCommitInfo {
            commit_id: c.id.to_string(),
            parent: c.parent.map(|p| p.to_string()),
            merged: c.merged.map(|m| m.to_string()),
            message: c.message,
            timestamp: c.timestamp,
        };
        list(py, commits.into_iter().map(info))
    }

    /// Whether the history of commit ``descendant`` holds commit ``ancestor``: whether they are
    /// the same, or parents and merged versions lead from one to the other. A merge therefore
    /// holds what it merged (``Snapshot.is_ancestor_of`` knows only the parents).
    fn is_ancestor(&self, py: Python<'_>, ancestor: &str, descendant: &str) -> PyResult<bool> {
        let (a, d) = (parse_id(ancestor)?, parse_id(descendant)?);
        let repo = &self.inner;
        py.compute(move || repo.is_ancestor(a, d)).py()
    }

    /// ``{ref name: commit ID}`` for every ref, sorted by name.
    fn refs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let repo = &self.inner;
        let refs = py.compute(move || repo.refs()).py()?;
        let out = PyDict::new(py);
        for (name, id) in refs {
            out.set_item(name, id.to_string())?;
        }
        Ok(out)
    }

    /// The commit ID ref ``name`` points to, None if there is no such ref. Ref names are
    /// ``/``-separated parts of letters, digits, ``-``, ``_`` and ``.``, compared exactly on every
    /// file system (``MAIN`` is not ``main``).
    fn get_ref(&self, py: Python<'_>, name: &str) -> PyResult<Option<String>> {
        let repo = &self.inner;
        Ok(py
            .compute(move || repo.get_ref(name))
            .py()?
            .map(|id| id.to_string()))
    }

    /// Compare-and-swap: points ref ``name`` at ``commit_id`` (None deletes the ref) if it
    /// currently points at ``expected`` (None: the ref must not exist); RefConflictError
    /// otherwise, and nothing changes. CommitNotFoundError if ``commit_id`` is not stored. A ref
    /// cannot be created beside one whose name differs only in letter case, which many file
    /// systems would keep in the same file (InvalidValueError), nor above or below another one
    /// (``a`` and ``a/b``: RepositoryError). RepositoryLockedError if somebody holds the lock file
    /// of the ref for longer than ``lock_timeout``, or that of a ref which cannot exist beside a
    /// new one. If a RepositoryError says that a directory could not be synced, the ref has moved, but may
    /// be back after a crash: look at it with ``get_ref``.
    #[pyo3(signature = (name, commit_id, *, expected))]
    fn update_ref(
        &self,
        py: Python<'_>,
        name: &str,
        commit_id: Option<&str>,
        expected: Option<&str>,
    ) -> PyResult<()> {
        let (new, expected) = (parse_opt(commit_id)?, parse_opt(expected)?);
        let repo = &self.inner;
        py.compute(move || repo.update_ref(name, new, expected))
            .py()
    }

    /// The version ref ``name`` points to (RefNotFoundError if there is none).
    fn checkout(&self, py: Python<'_>, name: &str) -> PyResult<PySnapshot> {
        let repo = &self.inner;
        let inner = py.compute(move || repo.checkout(name)).py()?;
        Ok(PySnapshot::from(inner))
    }

    /// Stores ``snapshot`` and points ref ``name`` at it, provided the ref still points at
    /// ``base`` (the commit ID the snapshot was built from; None for a new ref). If another
    /// writer moved the ref meanwhile, the commits that ``snapshot`` adds to ``base`` are
    /// replayed on the new tip (see ``rebase``) and the update is retried, so no update is lost:
    /// concurrent changes combine like ``merge`` (identical changes agree, different changes to
    /// the same element raise ReplayConflictError). Commits the tip already has, also through a
    /// merge, are recognized by their IDs and not replayed, a merge is made again, and a snapshot
    /// that has merged the tip is published as it is. If the ref was deleted meanwhile, RefConflictError
    /// (``actual`` is None) and it stays deleted: publish with ``base=None`` to create it again.
    /// LineageError if ``snapshot`` shares no commit with the tip, also if the tip is ``base``: use
    /// ``update_ref`` to put another history in the place of the published one.
    /// After an exception the ref is as it was (but see ``update_ref`` about a RepositoryError), and
    /// commits that were stored before stay until ``gc``.
    /// Use ``update`` for read-modify-write. ``implied_nodes=True`` lets nodes follow from their edges
    /// in a replay (see ``Graph.apply_diff``). Always pass it for RDF: then two writers conflict only
    /// if they have changed the same triple in different ways. Returns the published version.
    ///
    /// ``resolve`` settles the conflicts of a replay as in ``merge``: ``"ours"`` is what the ref holds
    /// by then (the first writer wins), and ``"theirs"`` the commit of ``snapshot`` that is replayed (the
    /// last writer wins). If yet another writer moves the ref during the replay, that starts again on the
    /// newest tip, and a function is called again, also for conflicts that it has seen.
    ///
    /// ``times`` says what becomes of a commit whose timestamp is earlier than the time of the version it
    /// follows after a replay, as happens to writers who record when they have made a commit. With
    /// ``"keep"`` that is a TimeOrderError, which names the commit. With ``"move"`` the commit gets the
    /// time of that version; one that is late enough keeps its own. A time then means: not published
    /// before this moment.
    ///
    /// ``check`` is called with every version before the ref moves to it: with ``snapshot`` itself, and
    /// whenever another writer was faster, with what comes out of the replay. If it raises, or returns
    /// False (InvalidValueError), the ref stays as it is. So a rule about the whole graph holds for
    /// every version that the ref gets like this, also where two changes keep it one by one and break
    /// it together. The commits that a version brings along are not checked one by one.
    #[pyo3(signature = (name, snapshot, *, base, implied_nodes = false, resolve = None, check = None, times = "keep"))]
    #[allow(clippy::too_many_arguments)]
    fn publish(
        &self,
        py: Python<'_>,
        name: &str,
        snapshot: PyRef<'_, PySnapshot>,
        base: Option<&str>,
        implied_nodes: bool,
        resolve: Option<&Bound<'_, PyAny>>,
        check: Option<Py<PyAny>>,
        times: &str,
    ) -> PyResult<PySnapshot> {
        let times = resolve::times(times)?;
        let (base, snap, repo) = (parse_opt(base)?, snapshot.inner.clone(), &self.inner);
        let check = Check::read(py, name, check)?;
        let multi = snap.is_multigraph();
        let inner = Resolve::read(resolve)?.run_with(py, implied_nodes, multi, move |options| {
            let options = options.with_times(times);
            repo.publish_checked(name, &snap, base, options, |version| check.ask(version))
        })?;
        Ok(PySnapshot::from(inner))
    }

    /// Serializable read-modify-write of ref ``name``: ``edit(tip)`` receives the ref's tip
    /// (None if the ref does not exist) and returns the Snapshot to publish, built from that
    /// tip (for example ``tip.branch()``, edits and ``commit()``); returning ``tip`` itself
    /// writes nothing. If another writer moved the ref meanwhile, ``edit`` runs again on the new
    /// tip, so every update sees all earlier ones (counters and checks across the graph are
    /// safe). ``edit``'s exception aborts the update; InvalidValueError if the returned version
    /// neither descends from the tip nor has merged it (LineageError if they share no commit). Returns the
    /// published version.
    fn update(&self, py: Python<'_>, name: &str, edit: Py<PyAny>) -> PyResult<PySnapshot> {
        let repo = &self.inner;
        let edit = |tip: Option<&core::Snapshot>| {
            program(|py| {
                let arg = tip.map(|t| PySnapshot::from(t.clone()));
                let out = edit.bind(py).call1((arg,))?;
                match out.cast::<PySnapshot>() {
                    Ok(snap) => Ok(snap.get().inner.clone()),
                    Err(_) => Err(PyTypeError::new_err(format!(
                        "the update function must return a Snapshot, not {}",
                        type_name(&out)
                    ))),
                }
            })
        };
        let inner = py.compute(|| repo.update(name, edit))??;
        Ok(PySnapshot::from(inner))
    }

    /// A context manager for one change of ref ``name``: entering returns a Graph branched
    /// from the ref's tip. If the ref does not exist, it is a new graph, directed unless ``directed``
    /// is False and a multigraph if ``multigraph`` is True (as for RDF); otherwise the two must match
    /// the tip when they are given. On a normal exit the edits are
    /// committed with ``message`` and ``timestamp`` and published like ``publish`` (concurrent
    /// changes are combined, ReplayConflictError if they conflict). Nothing is written if the block
    /// raises or neither edits the graph nor commits it; an edit counts although it changes nothing
    /// (``Graph.uncommitted``). ``Transaction.snapshot`` is the published version afterwards.
    /// ``implied_nodes``, ``resolve``, ``check`` and ``times`` are those of ``publish``; the first one is
    /// always True for RDF. ``times="move"`` holds for ``timestamp``, too, if the tip has a later time.
    #[pyo3(signature = (
        name, *, message = "", timestamp = None, directed = None, multigraph = None,
        implied_nodes = false, resolve = None, check = None, times = "keep"
    ))]
    #[allow(clippy::too_many_arguments)]
    fn transaction(
        slf: &Bound<'_, Self>,
        name: String,
        message: &str,
        #[pyo3(from_py_with = arg::timestamp)] timestamp: Option<i64>,
        directed: Option<bool>,
        multigraph: Option<bool>,
        implied_nodes: bool,
        resolve: Option<&Bound<'_, PyAny>>,
        check: Option<Py<PyAny>>,
        times: &str,
    ) -> PyResult<PyTransaction> {
        Ok(PyTransaction {
            repo: slf.clone().unbind(),
            check: Check::read(slf.py(), &name, check)?,
            name,
            message: message.to_owned(),
            timestamp,
            directed,
            multigraph,
            implied_nodes,
            resolve: Resolve::read(resolve)?,
            times: resolve::times(times)?,
            state: Mutex::new(TxState::Ready),
        })
    }

    /// Sends ref ``name`` to ``remote`` (a Repository, or a RemoteRepository reached over HTTP):
    /// copies the missing commits, then fast-forwards the remote ref. NotFastForwardError if the
    /// remote moved to a commit that the history of the local one does not hold: fetch, merge the
    /// two or rebase the local work onto the remote tip, publish and push again. Indexes of the
    /// remote tip can follow to ``merge(remote_tip, local)``, which is its child, but not to
    /// ``merge(local, remote_tip)``. Returns the commit ID pushed. Like every transfer, this copies
    /// nothing that a stored commit builds on (see ``repair`` for what a disk has lost).
    fn push(&self, py: Python<'_>, remote: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
        let repo = &self.inner;
        Ok(with_remote(py, remote, move |r| repo.push(r, name))?
            .py()?
            .to_string())
    }

    /// Copies the commits of ``remote``'s ref ``name`` that this repository lacks, without
    /// moving any local ref; returns the remote commit ID (``load`` it to merge or rebase).
    fn fetch(&self, py: Python<'_>, remote: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
        let repo = &self.inner;
        Ok(with_remote(py, remote, move |r| repo.fetch(r, name))?
            .py()?
            .to_string())
    }

    /// ``fetch``, then fast-forwards the local ref to the remote commit (NotFastForwardError if
    /// the histories diverged). Returns the commit ID.
    fn pull(&self, py: Python<'_>, remote: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
        let repo = &self.inner;
        Ok(with_remote(py, remote, move |r| repo.pull(r, name))?
            .py()?
            .to_string())
    }

    /// Creates (or opens) a repository at ``path`` and copies every ref with its history into
    /// it (fast-forward only); returns it, with this handle's lock timeout, which already
    /// applies to the ref updates of the copy. In a repository that exists, every move is checked
    /// before the first one is made: a ref that diverged there (NotFastForwardError) leaves all
    /// refs where they were. The moves are atomic one by one, not together.
    fn clone_to(&self, py: Python<'_>, path: PathBuf) -> PyResult<PyRepository> {
        let repo = &self.inner;
        let inner = py.compute(move || repo.clone_to(path)).py()?;
        Ok(PyRepository {
            inner,
            lock_timeout: self.lock_timeout,
        })
    }

    /// Creates (or opens) a repository at ``path`` and copies every ref of ``remote`` (a
    /// Repository or a RemoteRepository) with its history into it (fast-forward only; see
    /// ``clone_to`` for what a failure leaves in a repository that exists).
    /// Lists remote refs before creating the destination. ``lock_timeout`` applies to the
    /// ref updates of the copy and to the returned handle.
    #[staticmethod]
    #[pyo3(signature = (remote, path, *, lock_timeout = 10.0))]
    fn clone_from(
        py: Python<'_>,
        remote: &Bound<'_, PyAny>,
        path: PathBuf,
        #[pyo3(from_py_with = arg::lock_timeout)] lock_timeout: f64,
    ) -> PyResult<PyRepository> {
        let duration = self::lock_timeout(lock_timeout)?;
        let inner = with_remote(py, remote, move |r| {
            core::Repository::clone_from_with_lock_timeout(r, path, Some(duration))
        })?
        .py()?;
        Ok(PyRepository {
            inner,
            lock_timeout,
        })
    }

    /// Serves this repository over HTTP on ``host``:``port`` (port 0 picks a free port) from
    /// background threads, so that other processes and machines can ``push``, ``fetch``,
    /// ``pull`` and ``clone_from`` it through ``RemoteRepository(server.url, token=token)``.
    /// With ``token``, every request must carry it (visible ASCII without spaces); without one,
    /// whoever can connect can read and write. ``read_token`` is a second token that allows
    /// reading only (a ``push`` with it raises RepositoryError); given alone, nobody can write.
    /// ``GET /healthz`` answers without a token whether the server is ready. The default
    /// host accepts local connections only; ``"0.0.0.0"`` or ``"::"`` accepts any. The server itself
    /// has no TLS: across untrusted networks, put a proxy that terminates TLS in front, which clients
    /// reach by its https:// URL, or use an SSH tunnel.
    ///
    /// ``tokens`` maps names to further tokens that allow reading and writing, one for each user: a
    /// client sends only its token, and the check gets the name. All tokens have to be different.
    ///
    /// ``check(push)`` is asked before a client moves a ref. The Push has the ``name`` of the ref, the
    /// Snapshot that it holds (``held``, or None), the one that it would get (``pushed``), and the name
    /// of who pushes (``user``: None without a token from ``tokens``). The push is accepted if the check
    /// returns None or True. If it raises a ValueError or a ChronographError, the ref stays
    /// and the client gets a PushRejectedError with the text; False does the same without a
    /// reason. Every other exception, and RepositoryError, CommitNotFoundError, RefNotFoundError,
    /// SnapshotFormatError, LimitExceededError and ComputationCancelledError, which say nothing
    /// about the graph, stop the push, too, but their text stays on the server
    /// (``sys.unraisablehook`` gets them). No lock is held
    /// meanwhile, and the check runs in several threads at once; it is asked again if the ref has
    /// moved by then. The client's ``timeout`` has to be longer than the check: a client that gives
    /// up does not stop it, and the ref still moves if it accepts. Only what comes through the
    /// server is checked: other handles of this repository have the files.
    ///
    /// Returns the running RepositoryServer (a context manager; ``stop()`` ends it).
    /// InvalidValueError for an empty host, for tokens or names that are not allowed, and for empty
    /// ``tokens`` without another token (everybody could write); RepositoryError if the address cannot
    /// be bound.
    #[pyo3(signature = (host = "127.0.0.1", port = 0, *, token = None, read_token = None, tokens = None, check = None))]
    #[allow(clippy::too_many_arguments)]
    fn serve(
        &self,
        py: Python<'_>,
        host: &str,
        #[pyo3(from_py_with = arg::port)] port: u16,
        token: Option<String>,
        read_token: Option<String>,
        tokens: Option<&Bound<'_, PyAny>>,
        check: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyRepositoryServer>> {
        cancel::check(py)?;
        let check = function("check", check)?;
        if host.is_empty() {
            return Err(core::Error::InvalidArgument(
                "host must not be empty".into(),
            ))
            .py();
        }
        let path = self.inner.path().to_path_buf();
        let duration = lock_timeout(self.lock_timeout)?;
        let mut options = core::ServerOptions::new();
        options.token = token;
        options.read_token = read_token;
        if let Some(tokens) = tokens {
            let tokens = named_tokens(tokens)?;
            if tokens.is_empty() && options.token.is_none() && options.read_token.is_none() {
                return Err(core::Error::InvalidArgument(
                    "tokens must not be empty without another token: everybody could write".into(),
                ))
                .py();
            }
            for (name, token) in tokens {
                options = options.with_user(name, token);
            }
        }
        let check = match check {
            Some(check) => {
                let (check, link) = CheckLink::new(py, check)?;
                let asked = Arc::clone(&link);
                options = options.with_check(move |push| asked.ask(push));
                Some((check, link))
            }
            None => None,
        };
        let server = py
            .detach(move || {
                let repo = core::Repository::open(&path)?.with_lock_timeout(duration);
                core::RepositoryServer::start_with(repo, (host, port), options)
            })
            .py()?;
        let checks = check.is_some();
        let server = Bound::new(py, PyRepositoryServer::new(server, check))?;
        if checks {
            server::remember(&server)?;
        }
        Ok(server.unbind())
    }

    /// Deletes the stored commits that no ref reaches, and the temporary files that interrupted
    /// writers left behind. Nothing else ever deletes a commit, so those of deleted refs, of lost
    /// races (``publish``) and of shortened histories (``compact_ref``) take up space until this
    /// runs.
    ///
    /// The histories of all refs and of ``keep_commits`` (an iterable of commit IDs) stay, and so
    /// does every commit younger than ``min_age_seconds``, with its history: the age counts from
    /// when the commit was last stored or fetched, or from when a ref let go of it. The minimum age
    /// protects commits that are held by their IDs alone, for example between ``store`` and
    /// ``update_ref``. ``dry_run`` changes nothing and reports what would be deleted. (Another handle
    /// that remembers a deleted commit still loads it from memory, until ``forget()``.)
    ///
    /// Other threads and processes can read and write meanwhile, whatever the minimum age: a
    /// commit that a ref reaches is never missing. Every commit that stays is read and checked; if
    /// one is damaged (SnapshotFormatError) or missing (CommitNotFoundError), nothing is deleted.
    /// An interrupted collection leaves a complete repository, and the next one finishes the
    /// work. Only one runs at a time (RepositoryLockedError after ``lock_timeout``).
    /// ``verify(unreachable=True)`` names every damaged commit, also those that no ref reaches.
    ///
    /// ``progress`` is called with the number of commits read so far, before each of them: those that stay.
    /// Its exception ends the call.
    #[pyo3(
        signature = (*, keep_commits = Items::LEFT_OUT, min_age_seconds = 3600.0, dry_run = false, progress = None),
        text_signature = "(self, *, keep_commits=(), min_age_seconds=3600.0, dry_run=False, progress=None)"
    )]
    fn gc(
        &self,
        py: Python<'_>,
        keep_commits: Items<'_>,
        #[pyo3(from_py_with = arg::min_age_seconds)] min_age_seconds: f64,
        dry_run: bool,
        progress: Option<Bound<'_, PyAny>>,
    ) -> PyResult<PyGcReport> {
        let tell = telling(progress.as_ref())?;
        let mut keep = Vec::new();
        if let Some(ids) = keep_commits.given() {
            // One ID would be taken apart, and an empty text or a missing ref would keep nothing.
            for id in cancel::sequence(ids, "keep_commits must be an iterable of commit IDs")? {
                keep.push(parse_id(&id?.extract::<String>()?)?);
            }
        }
        let options = core::GcOptions::new()
            .with_keep(keep)
            .with_min_age(seconds("min_age_seconds", min_age_seconds, false)?)
            .with_dry_run(dry_run);
        let repo = &self.inner;
        let inner = py.compute(move || repo.gc_with(&options, tell))??;
        Ok(PyGcReport { inner })
    }

    /// Moves the commits that have files of their own into a pack, and joins packs so that their number
    /// stays small. Nothing else changes, neither a commit ID nor what any other method returns, except that
    /// reading, copying and collecting a long history take much less time. ``store`` and the transfers write
    /// packs themselves when they store many commits at once, so this is for histories that grow by a few
    /// commits at a time: call it now and then, like ``gc``. Returns a PackReport.
    ///
    /// Commits younger than ``min_age_seconds`` keep their files; the age is that of ``gc``, and a commit
    /// keeps it in a pack. A damaged file stays, too, for ``repair``.
    ///
    /// Other threads and processes can read and write meanwhile. If this fails or is interrupted,
    /// everything is still there. It waits for a ``gc`` or a ``repair``, and they for it
    /// (RepositoryLockedError after ``lock_timeout``). A file that cannot be deleted stays until the next
    /// run (``PackReport.left``). From the first pack on, versions before 0.5 refuse the repository.
    ///
    /// ``progress`` is called with the number of commits written into a new pack so far, after each of them;
    /// its exception ends the call.
    #[pyo3(
        signature = (*, min_age_seconds = 3600.0, progress = None),
        text_signature = "(self, *, min_age_seconds=3600.0, progress=None)"
    )]
    fn pack(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::min_age_seconds)] min_age_seconds: f64,
        progress: Option<Bound<'_, PyAny>>,
    ) -> PyResult<PyPackReport> {
        let tell = telling(progress.as_ref())?;
        let min_age = seconds("min_age_seconds", min_age_seconds, false)?;
        let options = core::PackOptions::new().with_min_age(min_age);
        let repo = &self.inner;
        let inner = py.compute(move || repo.pack_with(&options, tell))??;
        Ok(PyPackReport { inner })
    }

    /// Reads every commit that a ref reaches, or ``commit_id`` if it is given, and checks it: its content
    /// against its ID, its format, and whether the commits that it builds on are stored. Changes nothing
    /// and returns a VerifyReport. ``store`` and the transfers stop at the first commit that is stored, so
    /// only this finds a file that the disk has lost or damaged further back.
    ///
    /// Nothing tells what a damaged commit builds on, so what only that leads to is not looked at: it is
    /// checked as soon as ``repair`` has mended the commit. A ``commit_id`` that is not stored is
    /// reported as missing. A ref that is damaged itself is in ``VerifyReport.damaged_refs``. Other threads and
    /// processes can read and write meanwhile. RepositoryError if a file cannot be read for a reason that says
    /// nothing about its content.
    ///
    /// With ``unreachable``, every commit that is stored is read, also those that no ref reaches: ``gc`` keeps
    /// the young ones among them and fails if one is damaged. Not together with ``commit_id``.
    ///
    /// ``progress`` is called with the number of commits looked at so far, after each of them; its exception
    /// ends the call.
    #[pyo3(signature = (*, commit_id = None, unreachable = false, progress = None))]
    fn verify(
        &self,
        py: Python<'_>,
        commit_id: Option<&str>,
        unreachable: bool,
        progress: Option<Bound<'_, PyAny>>,
    ) -> PyResult<PyVerifyReport> {
        let (repo, id) = (&self.inner, parse_opt(commit_id)?);
        let tell = telling(progress.as_ref())?;
        if unreachable && id.is_some() {
            let both = "commit_id and unreachable exclude each other";
            return Err(core::Error::InvalidArgument(both.into())).py();
        }
        let inner = py.compute(move || match unreachable {
            true => repo.verify_all_with(tell),
            false => repo.verify_with(id, tell),
        })??;
        Ok(PyVerifyReport { inner })
    }

    /// Puts back the commits that ``verify`` finds missing or damaged on the histories of the refs, as far
    /// as ``source`` has them: a Repository, a RemoteRepository or a Snapshot, which has its own history.
    /// Each is checked before it is written, and then what it builds on is checked and mended, too. A
    /// damaged file is replaced in one step and never deleted before the good one is there. ``source`` may be damaged
    /// itself, in other places. No ref moves. Returns a RepairReport: ``mended``, and in ``left`` what is
    /// still missing or damaged.
    ///
    /// Other threads and processes can read and write meanwhile, but a repair and a ``gc`` wait for each
    /// other (RepositoryLockedError after ``lock_timeout``). A repair that is stopped has mended a part, and
    /// the next one does the rest.
    ///
    /// ``progress`` is called with the number of commits looked at so far, after each of them, those that
    /// were put back included; its exception ends the call.
    #[pyo3(signature = (source, *, progress = None))]
    fn repair(
        &self,
        py: Python<'_>,
        source: &Bound<'_, PyAny>,
        progress: Option<Bound<'_, PyAny>>,
    ) -> PyResult<PyRepairReport> {
        let repo = &self.inner;
        let tell = telling(progress.as_ref())?;
        let inner = if let Ok(snapshot) = source.cast::<PySnapshot>() {
            let snapshot = snapshot.get().inner.clone();
            py.compute(move || repo.repair_from_with(&snapshot, tell))??
        } else if source.is_instance_of::<PyRepository>()
            || source.is_instance_of::<PyRemoteRepository>()
        {
            with_remote(py, source, move |r| repo.repair_with(r, tell))??
        } else {
            return Err(PyTypeError::new_err(format!(
                "source must be a Repository, a RemoteRepository or a Snapshot, not {}",
                type_name(source)
            )));
        };
        Ok(PyRepairReport { inner })
    }

    /// Shortens the history of ref ``name``: drops the versions before its last ``keep_last``
    /// commits. The version they led to becomes the root of a new history
    /// (``Snapshot.without_history``), on which those commits are made again with their changes,
    /// messages and timestamps. Returns the new tip, or the tip itself if there is nothing to
    /// drop; RefNotFoundError if there is no such ref.
    ///
    /// A commit ID stands for a whole history, so the new commits have new IDs. The old ones stay
    /// stored until ``gc`` deletes them, unless another ref reaches them. For everybody who works
    /// on the old history this is another one: publishing changes that are based on it raises
    /// LineageError, and a copy of the repository has to delete its ref before it can pull this
    /// one. A concurrent writer's commits are not lost: if the ref moves meanwhile, this starts
    /// again.
    ///
    /// The last commits are counted from parent to parent. Branches that began after the new root
    /// and were merged since are made again with them. A branch that began earlier belongs to the
    /// old history: the commit that merged it keeps its changes and becomes an ordinary one.
    /// LimitExceededError for a ``keep_last`` below 0 or above the native size range.
    #[pyo3(signature = (name, *, keep_last = 0))]
    fn compact_ref(
        &self,
        py: Python<'_>,
        name: &str,
        #[pyo3(from_py_with = arg::keep_last)] keep_last: usize,
    ) -> PyResult<PySnapshot> {
        let repo = &self.inner;
        let inner = py.compute(move || repo.compact_ref(name, keep_last)).py()?;
        Ok(PySnapshot::from(inner))
    }

    /// Forgets the versions this handle remembers (see the class documentation), releasing
    /// their memory. Later loads start new lineages; what a load returns that was running
    /// meanwhile need not belong together with either.
    fn forget(&self) {
        self.inner.forget();
    }

    fn __reduce__<'py>(&self, py: Python<'py>) -> PyResult<Reduced<'py>> {
        let reopen = py
            .import("chronograph._native")?
            .getattr("_open_repository")?;
        Ok((reopen, (self.path(py)?, self.lock_timeout)))
    }

    fn __repr__(&self) -> String {
        format!("Repository({:?})", self.inner.path().display().to_string())
    }
}

/// `(reopen, (path, lock_timeout))` for pickling.
type Reduced<'py> = (Bound<'py, PyAny>, (Bound<'py, PyAny>, f64));

/// Reopens a pickled Repository.
#[pyfunction]
pub(crate) fn _open_repository(
    py: Python<'_>,
    path: PathBuf,
    #[pyo3(from_py_with = arg::lock_timeout)] lock_timeout: f64,
) -> PyResult<PyRepository> {
    PyRepository::open_at(py, path, lock_timeout, false)
}

/// The commit ID that `key in repository` asks for; `None` for what is no commit ID.
fn commit_id_in(key: &Bound<'_, PyAny>) -> PyResult<Option<core::CommitId>> {
    let Ok(id) = key.cast::<PyString>() else {
        return Ok(None);
    };
    Ok(id.to_str()?.parse().ok())
}

/// The argument `name`, which must be a function if it is given.
fn function(name: &str, value: Option<&Bound<'_, PyAny>>) -> PyResult<Option<Py<PyAny>>> {
    match value {
        Some(value) if !value.is_callable() => Err(PyTypeError::new_err(format!(
            "{name} must be a function, not {}",
            type_name(value)
        ))),
        value => Ok(value.map(|value| value.clone().unbind())),
    }
}

/// The argument ``progress``: a function that takes a number of commits, whose exception ends the call.
fn telling(
    progress: Option<&Bound<'_, PyAny>>,
) -> PyResult<impl FnMut(usize) -> Result<(), Failure> + Send + use<>> {
    let progress = function("progress", progress)?;
    Ok(move |commits: usize| match &progress {
        None => Ok(()),
        Some(f) => program(|py| f.bind(py).call1((commits,)).map(drop)),
    })
}

/// The argument ``tokens`` of ``serve``. No error shows a token.
fn named_tokens(tokens: &Bound<'_, PyAny>) -> PyResult<BTreeMap<String, String>> {
    let mut named = BTreeMap::new();
    for entry in entries_of(tokens, "tokens must be a mapping of names to tokens")? {
        let (name, token) = entry?;
        let name = key_of(&name, "the names in tokens")?;
        let token = key_of(&token, "the values in tokens")?;
        // (Different keys can have the same characters.)
        if named.insert(name.clone(), token).is_some() {
            return Err(core::Error::InvalidArgument(format!(
                "the name {name:?} occurs twice in tokens"
            )))
            .py();
        }
    }
    Ok(named)
}

/// The argument ``check`` of a function that publishes: a function that sees each version before the ref
/// moves to it.
struct Check {
    function: Option<Py<PyAny>>,
    name: String,
}

impl Check {
    fn read(py: Python<'_>, name: &str, function: Option<Py<PyAny>>) -> PyResult<Check> {
        Ok(Check {
            function: self::function("check", function.as_ref().map(|f| f.bind(py)))?,
            name: name.to_owned(),
        })
    }

    fn ask(&self, version: &core::Snapshot) -> Result<(), Failure> {
        let Some(function) = &self.function else {
            return Ok(());
        };
        program(|py| {
            let version = PySnapshot::from(version.clone());
            if accepts(function.bind(py), version)? {
                return Ok(());
            }
            Err(exc::InvalidValueError::new_err((format!(
                "the check refuses the version for ref {:?}",
                self.name
            ),)))
        })
    }
}

/// Whether `check` accepts `argument`: it returns None or True, or False if not. The exception is its own, or
/// says that its answer is none of these.
fn accepts<'py>(check: &Bound<'py, PyAny>, argument: impl IntoPyObject<'py>) -> PyResult<bool> {
    let answer = check.call1((argument,))?;
    if answer.is_none() {
        return Ok(true);
    }
    answer.extract::<bool>().map_err(|_| {
        PyTypeError::new_err(format!(
            "the check must raise, or return a bool or None, not {}",
            type_name(&answer)
        ))
    })
}
