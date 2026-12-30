//! Bindings of durable repositories: ``Repository`` (commits stored under content-addressed IDs,
//! compare-and-swap refs, replication, garbage collection), its ``Transaction`` context manager,
//! ``CommitInfo``, ``GcReport``, ``VerifyReport`` and ``RepairReport`` records, and replication over HTTP (``RemoteRepository``,
//! ``RepositoryServer``). File-system and network work runs with the interpreter detached.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use chronograph_core as core;
use core::Remote;
use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::pyclass::{PyTraverseError, PyVisit};
use pyo3::types::{PyDict, PyList, PyString};

use crate::arg::{self, Items};
use crate::cancel::{self, Compute, Failure, list, program};
use crate::resolve::{self, Resolve};
use crate::{IntoPyResult, PyGraph, PySnapshot, cannot_pickle, exc, type_name};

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
    op: impl FnOnce(&(dyn Remote + Sync)) -> core::Result<T> + Send,
) -> PyResult<T> {
    if let Ok(local) = remote.cast::<PyRepository>() {
        let repo = &local.get().inner;
        py.compute(move || op(repo)).py()
    } else if let Ok(http) = remote.cast::<PyRemoteRepository>() {
        let repo = &http.get().inner;
        py.compute(move || op(repo)).py()
    } else {
        Err(PyTypeError::new_err(format!(
            "remote must be a Repository or a RemoteRepository, not {}",
            type_name(remote)
        )))
    }
}

/// One commit of a repository's history (see ``Repository.log``).
#[pyclass(name = "CommitInfo", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyCommitInfo {
    /// The commit ID.
    #[pyo3(get)]
    commit_id: String,
    /// The parent's commit ID (None for a root commit).
    #[pyo3(get)]
    parent: Option<String>,
    /// For a merge, the commit ID of the version it merged (``theirs`` of ``merge``). None for
    /// other commits, and for merges stored by builds that did not keep it.
    #[pyo3(get)]
    merged: Option<String>,
    /// The commit message.
    #[pyo3(get)]
    message: String,
    /// The commit timestamp, if any.
    #[pyo3(get)]
    timestamp: Option<i64>,
}

#[pymethods]
impl PyCommitInfo {
    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let message = PyString::new(py, &self.message).repr()?;
        let id = |id: &Option<String>| match id {
            Some(id) => format!("'{id}'"),
            None => "None".to_owned(),
        };
        Ok(format!(
            "CommitInfo(commit_id='{}', parent={}, merged={}, message={message}, timestamp={})",
            self.commit_id,
            id(&self.parent),
            id(&self.merged),
            self.timestamp.map_or("None".to_owned(), |t| t.to_string()),
        ))
    }
}

/// What ``Repository.gc`` has deleted and kept (or would, with ``dry_run``).
#[pyclass(name = "GcReport", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyGcReport {
    inner: core::GcReport,
}

#[pymethods]
impl PyGcReport {
    /// The number of commits that refs and ``keep_commits`` reach.
    #[getter]
    fn reachable(&self) -> usize {
        self.inner.reachable
    }

    /// The number of other commits kept: those younger than the minimum age, and their histories.
    #[getter]
    fn recent(&self) -> usize {
        self.inner.recent
    }

    /// The number of commits kept only because they are in packs with little garbage, which are not worth
    /// being written anew, and of those that they need. Always 0 with a minimum age of 0.
    #[getter]
    fn left_in_packs(&self) -> usize {
        self.inner.left_in_packs
    }

    /// The IDs of the commits deleted, sorted.
    #[getter]
    fn removed(&self) -> Vec<String> {
        self.inner.removed.iter().map(ToString::to_string).collect()
    }

    /// The size of the deleted commits on disk.
    #[getter]
    fn freed_bytes(&self) -> u64 {
        self.inner.freed_bytes
    }

    /// The number of temporary files deleted that interrupted writers had left behind.
    #[getter]
    fn temporary_files(&self) -> usize {
        self.inner.temporary_files
    }

    /// Whether this only says what would be deleted.
    #[getter]
    fn dry_run(&self) -> bool {
        self.inner.dry_run
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        let r = &self.inner;
        format!(
            "GcReport(reachable={}, recent={}, left_in_packs={}, removed=<{} commits>, freed_bytes={}, \
             temporary_files={}, dry_run={})",
            r.reachable,
            r.recent,
            r.left_in_packs,
            r.removed.len(),
            r.freed_bytes,
            r.temporary_files,
            if r.dry_run { "True" } else { "False" },
        )
    }
}

/// What ``Repository.pack`` has done.
#[pyclass(name = "PackReport", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyPackReport {
    inner: core::PackReport,
}

#[pymethods]
impl PyPackReport {
    /// The number of commits that had a file of their own and are in a pack now.
    #[getter]
    fn packed(&self) -> usize {
        self.inner.packed
    }

    /// The number of packs that were joined into the new one.
    #[getter]
    fn joined(&self) -> usize {
        self.inner.joined
    }

    /// The number of packs that there are now.
    #[getter]
    fn packs(&self) -> usize {
        self.inner.packs
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        let r = &self.inner;
        format!(
            "PackReport(packed={}, joined={}, packs={})",
            r.packed, r.joined, r.packs
        )
    }
}

/// What ``Repository.verify`` has found.
#[pyclass(name = "VerifyReport", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyVerifyReport {
    inner: core::VerifyReport,
}

#[pymethods]
impl PyVerifyReport {
    /// Whether nothing is missing or damaged.
    #[getter]
    fn ok(&self) -> bool {
        self.inner.is_ok()
    }

    /// The number of commits that are intact.
    #[getter]
    fn intact(&self) -> usize {
        self.inner.intact
    }

    /// The IDs of the commits that are not stored although a commit or a ref leads to them, sorted.
    #[getter]
    fn missing(&self) -> Vec<String> {
        self.inner.missing.iter().map(ToString::to_string).collect()
    }

    /// The IDs of the commits whose files are damaged, sorted, each with what is wrong with it.
    #[getter]
    fn damaged<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let damaged = self.inner.damaged.iter();
        cancel::dict(py, damaged.map(|(id, why)| (id.to_string(), why.as_str())))
    }

    /// The refs whose histories lead to missing or damaged commits, sorted, each with the IDs of those
    /// commits.
    #[getter]
    fn refs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let ids = |ids: &[core::CommitId]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
        let refs = self.inner.refs.iter();
        cancel::dict(py, refs.map(|(name, broken)| (name.as_str(), ids(broken))))
    }

    /// The damaged files from which no commit is lost, sorted, each with what is wrong with it: packs whose
    /// index is damaged, for example, and second copies of commits that are intact elsewhere. A name is
    /// relative to the directory of the repository and has ``/`` between its parts.
    #[getter]
    fn files<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let files = self.inner.files.iter();
        cancel::dict(py, files.map(|(name, why)| (name.as_str(), why.as_str())))
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        let r = &self.inner;
        format!(
            "VerifyReport(intact={}, missing=<{} commits>, damaged=<{} commits>, refs=<{} refs>, \
             files=<{} files>)",
            r.intact,
            r.missing.len(),
            r.damaged.len(),
            r.refs.len(),
            r.files.len(),
        )
    }
}

/// What ``Repository.repair`` has done.
#[pyclass(name = "RepairReport", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyRepairReport {
    inner: core::RepairReport,
}

#[pymethods]
impl PyRepairReport {
    /// The IDs of the commits whose files were put back or replaced, sorted.
    #[getter]
    fn mended(&self) -> Vec<String> {
        self.inner.mended.iter().map(ToString::to_string).collect()
    }

    /// The names of the files among ``VerifyReport.files`` that were replaced, sorted. A pack is replaced by
    /// one with another name.
    #[getter]
    fn files(&self) -> Vec<&str> {
        self.inner.files.iter().map(String::as_str).collect()
    }

    /// What ``Repository.verify`` finds now: the commits that the source does not have intact, either.
    #[getter]
    fn left(&self) -> PyVerifyReport {
        PyVerifyReport {
            inner: self.inner.left.clone(),
        }
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        format!(
            "RepairReport(mended=<{} commits>, files=<{} files>, left={})",
            self.inner.mended.len(),
            self.inner.files.len(),
            self.left().__repr__(),
        )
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
    /// commit, also when ``load`` still returns it from memory. The lookup runs with the
    /// interpreter detached.
    fn __contains__(&self, py: Python<'_>, commit_id: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Some(id) = commit_id_in(commit_id)? else {
            return Ok(false);
        };
        let repo = &self.inner;
        py.compute(move || repo.contains(id))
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
        Ok(with_remote(py, remote, move |r| repo.push(r, name))?.to_string())
    }

    /// Copies the commits of ``remote``'s ref ``name`` that this repository lacks, without
    /// moving any local ref; returns the remote commit ID (``load`` it to merge or rebase).
    fn fetch(&self, py: Python<'_>, remote: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
        let repo = &self.inner;
        Ok(with_remote(py, remote, move |r| repo.fetch(r, name))?.to_string())
    }

    /// ``fetch``, then fast-forwards the local ref to the remote commit (NotFastForwardError if
    /// the histories diverged). Returns the commit ID.
    fn pull(&self, py: Python<'_>, remote: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
        let repo = &self.inner;
        Ok(with_remote(py, remote, move |r| repo.pull(r, name))?.to_string())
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
        })?;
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
    /// host accepts local connections only; ``"0.0.0.0"`` or ``"::"`` accepts any. There is no
    /// TLS: across untrusted networks, put a TLS-terminating proxy or an SSH tunnel in front.
    /// Returns the running RepositoryServer (a context manager; ``stop()`` ends it).
    /// InvalidValueError for an empty host, RepositoryError if the address cannot be bound.
    #[pyo3(signature = (host = "127.0.0.1", port = 0, *, token = None, read_token = None))]
    fn serve(
        &self,
        py: Python<'_>,
        host: &str,
        #[pyo3(from_py_with = arg::port)] port: u16,
        token: Option<String>,
        read_token: Option<String>,
    ) -> PyResult<PyRepositoryServer> {
        cancel::check(py)?;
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
        let server = py
            .detach(move || {
                let repo = core::Repository::open(&path)?.with_lock_timeout(duration);
                core::RepositoryServer::start_with(repo, (host, port), options)
            })
            .py()?;
        let addr = server.local_addr();
        Ok(PyRepositoryServer {
            url: server.url(),
            address: (addr.ip().to_string(), addr.port()),
            server: Mutex::new(Some(server)),
        })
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
    #[pyo3(
        signature = (*, keep_commits = Items::LEFT_OUT, min_age_seconds = 3600.0, dry_run = false),
        text_signature = "(self, *, keep_commits=(), min_age_seconds=3600.0, dry_run=False)"
    )]
    fn gc(
        &self,
        py: Python<'_>,
        keep_commits: Items<'_>,
        #[pyo3(from_py_with = arg::min_age_seconds)] min_age_seconds: f64,
        dry_run: bool,
    ) -> PyResult<PyGcReport> {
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
        let inner = py.compute(move || repo.gc(&options)).py()?;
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
    /// (RepositoryLockedError after ``lock_timeout``). From the first pack on, versions before 0.5 refuse
    /// the repository.
    #[pyo3(
        signature = (*, min_age_seconds = 3600.0),
        text_signature = "(self, *, min_age_seconds=3600.0)"
    )]
    fn pack(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::min_age_seconds)] min_age_seconds: f64,
    ) -> PyResult<PyPackReport> {
        let min_age = seconds("min_age_seconds", min_age_seconds, false)?;
        let options = core::PackOptions::new().with_min_age(min_age);
        let repo = &self.inner;
        let inner = py.compute(move || repo.pack(&options)).py()?;
        Ok(PyPackReport { inner })
    }

    /// Reads every commit that a ref reaches, or ``commit_id`` if it is given, and checks it: its content
    /// against its ID, its format, and whether the commits that it builds on are stored. Changes nothing
    /// and returns a VerifyReport. ``store`` and the transfers stop at the first commit that is stored, so
    /// only this finds a file that the disk has lost or damaged further back.
    ///
    /// Nothing tells what a damaged commit builds on, so what only that leads to is not looked at: it is
    /// checked as soon as ``repair`` has mended the commit. A ``commit_id`` that is not stored is
    /// reported as missing. Other threads and processes can read and write meanwhile. SnapshotFormatError
    /// for a damaged ref, RepositoryError if a file cannot be read for a reason that says nothing about its
    /// content.
    ///
    /// ``progress`` is called with the number of commits looked at so far, after each of them; its exception
    /// ends the call.
    #[pyo3(signature = (*, commit_id = None, progress = None))]
    fn verify(
        &self,
        py: Python<'_>,
        commit_id: Option<&str>,
        progress: Option<Py<PyAny>>,
    ) -> PyResult<PyVerifyReport> {
        let (repo, id) = (&self.inner, parse_opt(commit_id)?);
        let progress = function("progress", progress.as_ref().map(|f| f.bind(py)))?;
        let tell = |looked: usize| match &progress {
            None => Ok(()),
            Some(f) => program(|py| f.bind(py).call1((looked,)).map(drop)),
        };
        let inner = py.compute(|| repo.verify_with(id, tell))??;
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
    fn repair(&self, py: Python<'_>, source: &Bound<'_, PyAny>) -> PyResult<PyRepairReport> {
        let repo = &self.inner;
        let inner = if let Ok(snapshot) = source.cast::<PySnapshot>() {
            let snapshot = snapshot.get().inner.clone();
            py.compute(move || repo.repair_from(&snapshot)).py()?
        } else if source.is_instance_of::<PyRepository>()
            || source.is_instance_of::<PyRemoteRepository>()
        {
            with_remote(py, source, move |r| repo.repair(r))?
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

/// A repository served by ``Repository.serve``, reached over HTTP:
/// ``RemoteRepository("http://host:port", token=...)``. Pass it to ``Repository.push``,
/// ``fetch``, ``pull`` and ``clone_from`` like a local Repository. ``url`` is
/// ``http://host[:port][/prefix]`` (port 80 by default, IPv6 hosts in brackets; no ``https``:
/// put a TLS-terminating proxy or an SSH tunnel in front of the server). ``token`` is sent with
/// every request; ``timeout`` (seconds) is how long a request waits for the server, all pauses
/// together (every KiB moved earns a second of it back, so large transfers may take longer, but
/// a server that sends a byte now and then cannot hold a client). Network
/// failures, a wrong token and unexpected replies raise RepositoryError; the errors the server
/// reports (NotFastForwardError, CommitNotFoundError, ...) are raised as such. Creating one
/// does not connect. Pickles with its URL, token and timeout; the token is in the pickle in plain
/// text, so keep it as secret as the token itself.
#[pyclass(name = "RemoteRepository", module = "chronograph", frozen, weakref)]
pub(crate) struct PyRemoteRepository {
    inner: core::RemoteRepository,
    token: Option<String>,
    timeout: f64,
}

#[pymethods]
impl PyRemoteRepository {
    #[new]
    #[pyo3(signature = (url, *, token = None, timeout = 30.0))]
    fn new(
        url: &str,
        token: Option<String>,
        #[pyo3(from_py_with = arg::timeout)] timeout: f64,
    ) -> PyResult<Self> {
        let duration = seconds("timeout", timeout, true)?;
        let mut inner = core::RemoteRepository::new(url)
            .py()?
            .with_timeout(duration);
        if let Some(t) = &token {
            inner = inner.with_token(t.clone()).py()?;
        }
        Ok(PyRemoteRepository {
            inner,
            token,
            timeout,
        })
    }

    /// The URL (without the token).
    #[getter]
    fn url(&self) -> String {
        self.inner.url()
    }

    /// Seconds a request waits for the server (see the class documentation).
    #[getter]
    fn timeout(&self) -> f64 {
        self.timeout
    }

    /// ``{ref name: commit ID}`` for every ref of the remote repository, sorted by name.
    fn refs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let remote = &self.inner;
        let refs = py.compute(move || remote.remote_refs()).py()?;
        let out = PyDict::new(py);
        for (name, id) in refs {
            out.set_item(name, id.to_string())?;
        }
        Ok(out)
    }

    /// The commit ID the remote ref ``name`` points to, None if there is no such ref.
    fn get_ref(&self, py: Python<'_>, name: &str) -> PyResult<Option<String>> {
        let remote = &self.inner;
        Ok(py
            .compute(move || remote.remote_ref(name))
            .py()?
            .map(|id| id.to_string()))
    }

    /// Whether commit ``commit_id`` (and therefore its whole history) is stored in the remote
    /// repository. The server looks at its disk for every question.
    fn __contains__(&self, py: Python<'_>, commit_id: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Some(id) = commit_id_in(commit_id)? else {
            return Ok(false);
        };
        let remote = &self.inner;
        Ok(py.compute(move || remote.remote_has(&[id])).py()? == [true])
    }

    fn __reduce__<'py>(&self, py: Python<'py>) -> PyResult<ReducedRemote<'py>> {
        let reopen = py
            .import("chronograph._native")?
            .getattr("_open_remote_repository")?;
        Ok((reopen, (self.inner.url(), self.token.clone(), self.timeout)))
    }

    fn __repr__(&self) -> String {
        format!("RemoteRepository({:?})", self.inner.url())
    }
}

/// `(reopen, (url, token, timeout))` for pickling.
type ReducedRemote<'py> = (Bound<'py, PyAny>, (String, Option<String>, f64));

/// Recreates a pickled RemoteRepository.
#[pyfunction]
pub(crate) fn _open_remote_repository(
    url: &str,
    token: Option<String>,
    #[pyo3(from_py_with = arg::timeout)] timeout: f64,
) -> PyResult<PyRemoteRepository> {
    PyRemoteRepository::new(url, token, timeout)
}

/// A running ``Repository.serve`` server. ``url`` is what clients pass to
/// ``RemoteRepository``; ``stop()``, leaving a ``with`` block, or garbage collection stops it
/// (requests in progress complete on their own threads), and ``drain()`` stops it and waits for
/// the requests in progress. ``wait()`` blocks until another thread stops it, so a program whose
/// only job is to serve can end with ``server.wait()`` (Ctrl+C interrupts it) followed by
/// ``server.drain()``.
#[pyclass(name = "RepositoryServer", module = "chronograph", frozen, weakref)]
pub(crate) struct PyRepositoryServer {
    server: Mutex<Option<core::RepositoryServer>>,
    url: String,
    address: (String, u16),
}

impl PyRepositoryServer {
    fn is_running(&self) -> bool {
        self.server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }
}

#[pymethods]
impl PyRepositoryServer {
    /// ``http://host:port`` of the server (the loopback address if it listens on every
    /// interface).
    #[getter]
    fn url(&self) -> &str {
        &self.url
    }

    /// The bound ``(host, port)``.
    #[getter]
    fn address(&self) -> (String, u16) {
        self.address.clone()
    }

    /// Whether the server is still accepting connections.
    #[getter]
    fn running(&self) -> bool {
        self.is_running()
    }

    /// Stops accepting connections (idempotent). Requests in progress complete on their own
    /// threads; see ``drain`` to wait for them.
    fn stop(&self, py: Python<'_>) {
        let server = self
            .server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(server) = server {
            py.detach(move || server.stop());
        }
    }

    /// Stops gracefully, for example before the process exits: stops accepting connections,
    /// refuses the requests that are not being executed yet (clients retry them; idle
    /// connections are closed and not waited for), and waits up to ``timeout`` seconds for the
    /// requests being executed to complete, with their replies, ref updates and lock files.
    /// Returns whether they all completed in time. A server stopped already (by ``stop()``,
    /// which does not wait) returns True at once. Ctrl+C ends the wait and leaves the server
    /// stopped.
    #[pyo3(signature = (timeout = 30.0))]
    fn drain(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::timeout)] timeout: f64,
    ) -> PyResult<bool> {
        let timeout = seconds("timeout", timeout, false)?;
        cancel::check(py)?;
        let server = self
            .server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        match server {
            Some(server) => py.compute(move || server.drain(timeout)),
            None => Ok(true),
        }
    }

    /// Blocks until the server is stopped (by another thread), or for at most ``timeout``
    /// seconds. Returns whether it stopped.
    #[pyo3(signature = (timeout = None))]
    fn wait(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::timeout)] timeout: Option<f64>,
    ) -> PyResult<bool> {
        // A deadline beyond what `Instant` can represent means no deadline.
        let deadline = match timeout {
            Some(t) => Instant::now().checked_add(seconds("timeout", t, false)?),
            None => None,
        };
        loop {
            cancel::check(py)?;
            if !self.is_running() {
                return Ok(true);
            }
            let pause = match deadline {
                Some(d) => {
                    let left = d.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Ok(false);
                    }
                    left.min(Duration::from_millis(50))
                }
                None => Duration::from_millis(50),
            };
            py.detach(move || std::thread::sleep(pause));
        }
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    #[pyo3(signature = (exc_type, exc_value, traceback))]
    fn __exit__(
        &self,
        py: Python<'_>,
        exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        traceback: &Bound<'_, PyAny>,
    ) -> bool {
        let _ = (exc_type, exc_value, traceback);
        self.stop(py);
        false
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __repr__(&self) -> String {
        let state = if self.is_running() {
            "running"
        } else {
            "stopped"
        };
        format!("RepositoryServer({:?}, {state})", self.url)
    }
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
            let answer = function.bind(py).call1((version,))?;
            match answer.extract::<bool>() {
                Ok(true) => Ok(()),
                Ok(false) => Err(exc::InvalidValueError::new_err((format!(
                    "the check refuses the version for ref {:?}",
                    self.name
                ),))),
                Err(_) if answer.is_none() => Ok(()),
                Err(_) => Err(PyTypeError::new_err(format!(
                    "the check must raise, or return a bool or None, not {}",
                    type_name(&answer)
                ))),
            }
        })
    }
}

enum TxState {
    Ready,
    Open {
        base: Option<core::Snapshot>,
        graph: Py<PyGraph>,
    },
    /// The block has ended, and its version is on the way to the ref.
    Publishing,
    /// After a normal exit: the published version, or the unchanged tip (`None` if the ref
    /// does not exist and the block changed nothing).
    Committed(Option<core::Snapshot>),
    /// After the block raised, or publishing failed.
    Aborted,
}

/// One change of a repository ref as a context manager (see ``Repository.transaction``).
#[pyclass(name = "Transaction", module = "chronograph", frozen, weakref)]
pub(crate) struct PyTransaction {
    repo: Py<PyRepository>,
    name: String,
    message: String,
    timestamp: Option<i64>,
    directed: Option<bool>,
    multigraph: Option<bool>,
    implied_nodes: bool,
    resolve: Resolve,
    times: core::Times,
    check: Check,
    /// Locked only to read or to replace it, never while other code runs: the check, a resolver and
    /// other threads may look at the transaction.
    state: Mutex<TxState>,
}

impl PyTransaction {
    fn state(&self) -> MutexGuard<'_, TxState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Begins the block with what `open` makes. There is one block, however many threads try.
    fn enter(
        &self,
        py: Python<'_>,
        open: impl FnOnce() -> PyResult<(Option<core::Snapshot>, Py<PyGraph>)>,
    ) -> PyResult<Py<PyGraph>> {
        let only_once = || PyRuntimeError::new_err("a Transaction can be entered only once");
        if !matches!(*self.state(), TxState::Ready) {
            return Err(only_once());
        }
        let (base, graph) = open()?;
        let entered = graph.clone_ref(py);
        let mut state = self.state();
        if !matches!(*state, TxState::Ready) {
            return Err(only_once());
        }
        *state = TxState::Open { base, graph };
        Ok(entered)
    }

    /// Ends the block: what it began with, and its graph.
    fn leave(&self) -> PyResult<(Option<core::Snapshot>, Py<PyGraph>)> {
        let mut state = self.state();
        match std::mem::replace(&mut *state, TxState::Publishing) {
            TxState::Open { base, graph } => Ok((base, graph)),
            other => {
                *state = other;
                Err(PyRuntimeError::new_err("the Transaction is not active"))
            }
        }
    }

    fn finish(&self, end: TxState) {
        *self.state() = end;
    }

    /// `InvalidArgument` if the tip is a graph of another kind than the one asked for.
    fn check_kind(&self, tip: &core::Snapshot) -> core::Result<()> {
        let kinds = [
            (
                self.directed,
                tip.is_directed(),
                ["an undirected graph", "a directed graph"],
            ),
            (
                self.multigraph,
                tip.is_multigraph(),
                ["a simple graph", "a multigraph"],
            ),
        ];
        for (asked, held, names) in kinds {
            if let Some(asked) = asked.filter(|asked| *asked != held) {
                return Err(core::Error::InvalidArgument(format!(
                    "ref {:?} holds {}, not {}",
                    self.name,
                    names[usize::from(held)],
                    names[usize::from(asked)]
                )));
            }
        }
        Ok(())
    }
}

#[pymethods]
impl PyTransaction {
    fn __enter__(&self, py: Python<'_>) -> PyResult<Py<PyGraph>> {
        self.enter(py, || {
            let base = self.repo.get().tip(py, &self.name)?;
            let graph = match &base {
                Some(tip) => {
                    self.check_kind(tip).py()?;
                    tip.branch()
                }
                None if self.multigraph == Some(true) => {
                    core::Graph::new_multi(self.directed.unwrap_or(true))
                }
                None => core::Graph::new(self.directed.unwrap_or(true)),
            };
            Ok((base, Py::new(py, PyGraph::wrap(graph))?))
        })
    }

    #[pyo3(signature = (exc_type, exc_value, traceback))]
    fn __exit__(
        &self,
        py: Python<'_>,
        exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let _ = (exc_value, traceback);
        let (base, graph) = self.leave()?;
        if !exc_type.is_none() {
            self.finish(TxState::Aborted);
            return Ok(false);
        }
        let repo = &self.repo.get().inner;
        let (name, message, timestamp) = (&self.name, &self.message, self.timestamp);
        let (resolve, check, times) = (&self.resolve, &self.check, self.times);
        let publish = |workspace: &mut core::Graph| {
            let multi = workspace.is_multigraph();
            resolve.run_with(py, self.implied_nodes, multi, move |options| {
                // A new ref whose block neither edited nor committed: nothing to publish.
                if base.is_none()
                    && workspace.parent_id().is_none()
                    && !workspace.has_uncommitted_edits()
                {
                    return Ok(None);
                }
                let publish = |next: &core::Snapshot| match &base {
                    Some(b) if b.version_id() == next.version_id() => Ok(next.clone()),
                    base => {
                        let base = base.as_ref().map(core::Snapshot::commit_id);
                        let options = options.with_times(times);
                        repo.publish_checked(name, next, base, options, |v| check.ask(v))
                    }
                };
                // If it is not published, the graph of the block has not been committed either.
                let published = match workspace.head() {
                    Some(head) => publish(&head)?,
                    None => workspace.commit_if(message, timestamp, times, publish)?,
                };
                Ok(Some(published))
            })
        };
        let published = graph.get().taken(py, publish);
        self.finish(match &published {
            Ok(version) => TxState::Committed(version.clone()),
            Err(_) => TxState::Aborted,
        });
        published.map(|_| false)
    }

    /// The published version after a successful ``with`` block. If the block neither edited nor
    /// committed, nothing is written, and this is the tip as it was, or None for a ref that does not
    /// exist. None before the end of the block, too, and if it raised.
    #[getter]
    fn snapshot(&self) -> Option<PySnapshot> {
        match &*self.state() {
            TxState::Committed(Some(s)) => Some(PySnapshot::from(s.clone())),
            _ => None,
        }
    }

    /// The ref this transaction changes.
    #[getter]
    fn name(&self) -> &str {
        &self.name
    }

    /// Without a ``__clear__``: a cycle through ``check`` or ``resolve`` is broken at the other objects
    /// in it.
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.repo)?;
        visit.call(&self.check.function)?;
        if let Resolve::Ask(function) = &self.resolve {
            visit.call(function)?;
        }
        match self.state.try_lock().as_deref() {
            Ok(TxState::Open { graph, .. }) => visit.call(graph),
            _ => Ok(()),
        }
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __repr__(&self) -> String {
        let state = match *self.state() {
            TxState::Ready => "ready",
            TxState::Open { .. } => "open",
            TxState::Publishing => "publishing",
            TxState::Committed(_) => "committed",
            TxState::Aborted => "aborted",
        };
        format!("Transaction(ref={:?}, state={state})", self.name)
    }
}
