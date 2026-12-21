//! Bindings of durable repositories: ``Repository`` (commits stored under content-addressed IDs,
//! compare-and-swap refs, replication), its ``Transaction`` context manager and ``CommitInfo``
//! records. File-system work runs with the interpreter detached.

use std::path::PathBuf;
use std::time::Duration;

use chronograph_core as core;
use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};

use crate::{IntoPyResult, PyGraph, PySnapshot, to_py_err, type_name};

fn parse_id(id: &str) -> PyResult<core::CommitId> {
    id.parse().py()
}

fn parse_opt(id: Option<&str>) -> PyResult<Option<core::CommitId>> {
    id.map(parse_id).transpose()
}

fn lock_timeout(seconds: f64) -> PyResult<Duration> {
    Duration::try_from_secs_f64(seconds)
        .map_err(|_| {
            core::Error::InvalidArgument(format!(
                "lock_timeout must be a finite number of seconds >= 0, not {seconds}"
            ))
        })
        .py()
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
    /// The commit message.
    #[pyo3(get)]
    message: String,
    /// The commit timestamp, if any.
    #[pyo3(get)]
    timestamp: Option<i64>,
}

#[pymethods]
impl PyCommitInfo {
    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let message = PyString::new(py, &self.message).repr()?;
        Ok(format!(
            "CommitInfo(commit_id='{}', parent={}, message={message}, timestamp={})",
            self.commit_id,
            self.parent
                .as_ref()
                .map_or("None".to_owned(), |p| format!("'{p}'")),
            self.timestamp.map_or("None".to_owned(), |t| t.to_string()),
        ))
    }
}

/// A repository of version histories on disk. Commits are stored under content-addressed
/// commit IDs (``Snapshot.commit_id``: equal histories have equal IDs in every process) and
/// named refs are updated with compare-and-swap under lock files, so several threads and
/// processes can use one repository at the same time without losing updates.
/// ``Repository(path)`` opens an existing repository (RepositoryError if ``path`` is not one);
/// ``Repository.init(path)`` creates one. ``lock_timeout`` (seconds) bounds how long a ref
/// update waits for another writer (RepositoryLockedError). A handle remembers the versions it
/// stored or loaded, so versions it loads share lineages with them and can be diffed, merged
/// and rebased together. Repositories pickle by path.
#[pyclass(name = "Repository", module = "chronograph", frozen, weakref)]
pub(crate) struct PyRepository {
    inner: core::Repository,
    lock_timeout: f64,
}

impl PyRepository {
    fn open_at(py: Python<'_>, path: PathBuf, timeout: f64, create: bool) -> PyResult<Self> {
        let duration = lock_timeout(timeout)?;
        let inner = py
            .detach(move || {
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

    /// The tip of ref `name` (if any) and its commit ID.
    fn tip(&self, py: Python<'_>, name: &str) -> PyResult<Option<core::Snapshot>> {
        let repo = &self.inner;
        py.detach(|| repo.get_ref(name)?.map(|id| repo.load(id)).transpose())
            .py()
    }
}

/// Failure of an update function: chronograph's own or the Python function's exception.
enum UpdateFailure {
    Core(core::Error),
    Python(PyErr),
}

impl From<core::Error> for UpdateFailure {
    fn from(e: core::Error) -> Self {
        UpdateFailure::Core(e)
    }
}

#[pymethods]
impl PyRepository {
    #[new]
    #[pyo3(signature = (path, *, lock_timeout = 10.0))]
    fn new(py: Python<'_>, path: PathBuf, lock_timeout: f64) -> PyResult<Self> {
        PyRepository::open_at(py, path, lock_timeout, false)
    }

    /// Creates a repository at ``path`` (and missing parent directories), or opens the one
    /// there.
    #[staticmethod]
    #[pyo3(signature = (path, *, lock_timeout = 10.0))]
    fn init(py: Python<'_>, path: PathBuf, lock_timeout: f64) -> PyResult<Self> {
        PyRepository::open_at(py, path, lock_timeout, true)
    }

    /// The repository directory, as a ``pathlib.Path``.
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

    /// Whether commit ``commit_id`` (and therefore its whole history) is stored.
    fn __contains__(&self, commit_id: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(id) = commit_id.cast::<PyString>() else {
            return Ok(false);
        };
        Ok(match id.to_str()?.parse::<core::CommitId>() {
            Ok(id) => self.inner.contains(id),
            Err(_) => false,
        })
    }

    /// Stores every commit of ``snapshot``'s history that is not stored yet (ancestors first)
    /// and returns its commit ID. Does not move any ref (see ``publish``).
    fn store(&self, py: Python<'_>, snapshot: PyRef<'_, PySnapshot>) -> PyResult<String> {
        let (repo, snap) = (&self.inner, snapshot.inner.clone());
        Ok(py.detach(move || repo.store(&snap)).py()?.to_string())
    }

    /// The version ``commit_id`` as a Snapshot. Every commit object is verified against its ID
    /// (SnapshotFormatError for a corrupted repository); CommitNotFoundError if it is not
    /// stored.
    fn load(&self, py: Python<'_>, commit_id: &str) -> PyResult<PySnapshot> {
        let (repo, id) = (&self.inner, parse_id(commit_id)?);
        let inner = py.detach(move || repo.load(id)).py()?;
        Ok(PySnapshot { inner })
    }

    /// The commits of ``commit_id``'s history, oldest first.
    fn log(&self, py: Python<'_>, commit_id: &str) -> PyResult<Vec<PyCommitInfo>> {
        let (repo, id) = (&self.inner, parse_id(commit_id)?);
        let commits = py.detach(move || repo.log(id)).py()?;
        Ok(commits
            .into_iter()
            .map(|c| PyCommitInfo {
                commit_id: c.id.to_string(),
                parent: c.parent.map(|p| p.to_string()),
                message: c.message,
                timestamp: c.timestamp,
            })
            .collect())
    }

    /// Whether commit ``ancestor`` is ``descendant`` or one of its ancestors.
    fn is_ancestor(&self, py: Python<'_>, ancestor: &str, descendant: &str) -> PyResult<bool> {
        let (a, d) = (parse_id(ancestor)?, parse_id(descendant)?);
        let repo = &self.inner;
        py.detach(move || repo.is_ancestor(a, d)).py()
    }

    /// ``{ref name: commit ID}`` for every ref, sorted by name.
    fn refs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let repo = &self.inner;
        let refs = py.detach(move || repo.refs()).py()?;
        let out = PyDict::new(py);
        for (name, id) in refs {
            out.set_item(name, id.to_string())?;
        }
        Ok(out)
    }

    /// The commit ID ref ``name`` points to, None if there is no such ref. Ref names are
    /// ``/``-separated parts of letters, digits, ``-``, ``_`` and ``.``.
    fn get_ref(&self, py: Python<'_>, name: &str) -> PyResult<Option<String>> {
        let repo = &self.inner;
        Ok(py
            .detach(move || repo.get_ref(name))
            .py()?
            .map(|id| id.to_string()))
    }

    /// Compare-and-swap: points ref ``name`` at ``commit_id`` (None deletes the ref) if it
    /// currently points at ``expected`` (None: the ref must not exist); RefConflictError
    /// otherwise, and nothing changes. CommitNotFoundError if ``commit_id`` is not stored.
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
        py.detach(move || repo.update_ref(name, new, expected)).py()
    }

    /// The version ref ``name`` points to (RefNotFoundError if there is none).
    fn checkout(&self, py: Python<'_>, name: &str) -> PyResult<PySnapshot> {
        let repo = &self.inner;
        let inner = py.detach(move || repo.checkout(name)).py()?;
        Ok(PySnapshot { inner })
    }

    /// Stores ``snapshot`` and points ref ``name`` at it, provided the ref still points at
    /// ``base`` (the commit ID the snapshot was built from; None for a new ref). If another
    /// writer moved the ref meanwhile, the commits made on ``snapshot`` since its common
    /// ancestor with the new tip are replayed on that tip (see ``rebase``) and the update is
    /// retried, so no update is lost: concurrent changes combine like ``merge`` (identical
    /// changes agree, different changes to the same element raise ReplayConflictError). Use
    /// ``update`` for read-modify-write. Returns the published version.
    #[pyo3(signature = (name, snapshot, *, base))]
    fn publish(
        &self,
        py: Python<'_>,
        name: &str,
        snapshot: PyRef<'_, PySnapshot>,
        base: Option<&str>,
    ) -> PyResult<PySnapshot> {
        let (base, snap, repo) = (parse_opt(base)?, snapshot.inner.clone(), &self.inner);
        let inner = py.detach(move || repo.publish(name, &snap, base)).py()?;
        Ok(PySnapshot { inner })
    }

    /// Serializable read-modify-write of ref ``name``: ``edit(tip)`` receives the ref's tip
    /// (None if the ref does not exist) and returns the Snapshot to publish, built from that
    /// tip (for example ``tip.branch()``, edits and ``commit()``); returning ``tip`` itself
    /// writes nothing. If another writer moved the ref meanwhile, ``edit`` runs again on the new
    /// tip, so every update sees all earlier ones (counters and checks across the graph are
    /// safe). ``edit``'s exception aborts the update; InvalidValueError if the returned version
    /// does not descend from the tip. Returns the published version.
    fn update(&self, py: Python<'_>, name: &str, edit: Py<PyAny>) -> PyResult<PySnapshot> {
        let repo = &self.inner;
        let result = py.detach(|| {
            repo.update(name, |tip| {
                Python::attach(|py| {
                    let arg = tip.map(|t| PySnapshot { inner: t.clone() });
                    let out = edit.bind(py).call1((arg,)).map_err(UpdateFailure::Python)?;
                    match out.cast::<PySnapshot>() {
                        Ok(snap) => Ok(snap.get().inner.clone()),
                        Err(_) => Err(UpdateFailure::Python(PyTypeError::new_err(format!(
                            "the update function must return a Snapshot, not {}",
                            type_name(&out)
                        )))),
                    }
                })
            })
        });
        match result {
            Ok(inner) => Ok(PySnapshot { inner }),
            Err(UpdateFailure::Core(e)) => Err(to_py_err(e)),
            Err(UpdateFailure::Python(e)) => Err(e),
        }
    }

    /// A context manager for one change of ref ``name``: entering returns a Graph branched
    /// from the ref's tip (a new lineage if the ref does not exist; ``directed`` defaults to
    /// True for it, and must match the tip when given). On a normal exit the edits are
    /// committed with ``message`` and ``timestamp`` and published like ``publish`` (concurrent
    /// changes are combined, ReplayConflictError if they conflict); nothing is written if
    /// nothing changed, and nothing at all if the block raises. ``Transaction.snapshot`` is the
    /// published version afterwards.
    #[pyo3(signature = (name, *, message = "", timestamp = None, directed = None))]
    fn transaction(
        slf: &Bound<'_, Self>,
        name: String,
        message: &str,
        timestamp: Option<i64>,
        directed: Option<bool>,
    ) -> PyResult<PyTransaction> {
        Ok(PyTransaction {
            repo: slf.clone().unbind(),
            name,
            message: message.to_owned(),
            timestamp,
            directed,
            state: TxState::Ready,
        })
    }

    /// Sends ref ``name`` to ``remote``: copies the missing commits, then fast-forwards the
    /// remote ref. NotFastForwardError if the remote moved to a commit the local one does not
    /// descend from: fetch, merge the local work into the remote tip
    /// (``merge(remote_tip, local)``) or rebase it onto the tip, publish and push again.
    /// Returns the commit ID pushed.
    fn push(
        &self,
        py: Python<'_>,
        remote: PyRef<'_, PyRepository>,
        name: &str,
    ) -> PyResult<String> {
        let (repo, remote) = (&self.inner, &remote.inner);
        Ok(py.detach(move || repo.push(remote, name)).py()?.to_string())
    }

    /// Copies the commits of ``remote``'s ref ``name`` that this repository lacks, without
    /// moving any local ref; returns the remote commit ID (``load`` it to merge or rebase).
    fn fetch(
        &self,
        py: Python<'_>,
        remote: PyRef<'_, PyRepository>,
        name: &str,
    ) -> PyResult<String> {
        let (repo, remote) = (&self.inner, &remote.inner);
        Ok(py
            .detach(move || repo.fetch(remote, name))
            .py()?
            .to_string())
    }

    /// ``fetch``, then fast-forwards the local ref to the remote commit (NotFastForwardError if
    /// the histories diverged). Returns the commit ID.
    fn pull(
        &self,
        py: Python<'_>,
        remote: PyRef<'_, PyRepository>,
        name: &str,
    ) -> PyResult<String> {
        let (repo, remote) = (&self.inner, &remote.inner);
        Ok(py.detach(move || repo.pull(remote, name)).py()?.to_string())
    }

    /// Creates (or opens) a repository at ``path`` and copies every ref with its history into
    /// it (fast-forward only); returns it, with this handle's lock timeout.
    fn clone_to(&self, py: Python<'_>, path: PathBuf) -> PyResult<PyRepository> {
        let (repo, duration) = (&self.inner, lock_timeout(self.lock_timeout)?);
        let inner = py
            .detach(move || repo.clone_to(path))
            .py()?
            .with_lock_timeout(duration);
        Ok(PyRepository {
            inner,
            lock_timeout: self.lock_timeout,
        })
    }

    /// Forgets the versions this handle remembers (see the class documentation), releasing
    /// their memory. Later loads start new lineages.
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
    lock_timeout: f64,
) -> PyResult<PyRepository> {
    PyRepository::open_at(py, path, lock_timeout, false)
}

enum TxState {
    Ready,
    Open {
        base: Option<core::Snapshot>,
        graph: Py<PyGraph>,
    },
    Closed(Option<core::Snapshot>),
}

/// One change of a repository ref as a context manager (see ``Repository.transaction``).
#[pyclass(name = "Transaction", module = "chronograph")]
pub(crate) struct PyTransaction {
    repo: Py<PyRepository>,
    name: String,
    message: String,
    timestamp: Option<i64>,
    directed: Option<bool>,
    state: TxState,
}

#[pymethods]
impl PyTransaction {
    fn __enter__(&mut self, py: Python<'_>) -> PyResult<Py<PyGraph>> {
        if !matches!(self.state, TxState::Ready) {
            return Err(PyRuntimeError::new_err(
                "a Transaction can be entered only once",
            ));
        }
        let base = self.repo.get().tip(py, &self.name)?;
        let graph = match &base {
            Some(tip) => {
                if let Some(d) = self.directed
                    && d != tip.is_directed()
                {
                    return Err(to_py_err(core::Error::InvalidArgument(format!(
                        "ref {:?} holds {} graph, not {}",
                        self.name,
                        if tip.is_directed() {
                            "a directed"
                        } else {
                            "an undirected"
                        },
                        if d {
                            "a directed one"
                        } else {
                            "an undirected one"
                        },
                    ))));
                }
                tip.branch()
            }
            None => core::Graph::new(self.directed.unwrap_or(true)),
        };
        let graph = Py::new(py, PyGraph::wrap(graph))?;
        self.state = TxState::Open {
            base,
            graph: graph.clone_ref(py),
        };
        Ok(graph)
    }

    #[pyo3(signature = (exc_type, exc_value, traceback))]
    fn __exit__(
        &mut self,
        py: Python<'_>,
        exc_type: &Bound<'_, PyAny>,
        exc_value: &Bound<'_, PyAny>,
        traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let _ = (exc_value, traceback);
        let state = std::mem::replace(&mut self.state, TxState::Closed(None));
        let TxState::Open { base, graph } = state else {
            self.state = state;
            return Err(PyRuntimeError::new_err("the Transaction is not active"));
        };
        if !exc_type.is_none() {
            return Ok(false);
        }
        let repo = &self.repo.get().inner;
        let (name, message, timestamp) = (&self.name, &self.message, self.timestamp);
        let mut guard = graph.get().lock(py)?;
        let workspace: &mut core::Graph = &mut guard;
        let published = py
            .detach(move || -> core::Result<core::Snapshot> {
                let next = match workspace.head() {
                    Some(head) => head,
                    None => match timestamp {
                        Some(t) => workspace.commit_at(message, t)?,
                        None => workspace.commit(message),
                    },
                };
                match &base {
                    Some(b) if b.version_id() == next.version_id() => Ok(next),
                    _ => repo.publish(name, &next, base.as_ref().map(|b| b.commit_id())),
                }
            })
            .py()?;
        self.state = TxState::Closed(Some(published));
        Ok(false)
    }

    /// The published version after a successful ``with`` block (the unchanged tip if nothing
    /// changed), None before that or if the block raised.
    #[getter]
    fn snapshot(&self) -> Option<PySnapshot> {
        match &self.state {
            TxState::Closed(Some(s)) => Some(PySnapshot { inner: s.clone() }),
            _ => None,
        }
    }

    /// The ref this transaction changes.
    #[getter]
    fn name(&self) -> &str {
        &self.name
    }

    fn __repr__(&self) -> String {
        let state = match self.state {
            TxState::Ready => "ready",
            TxState::Open { .. } => "open",
            TxState::Closed(Some(_)) => "committed",
            TxState::Closed(None) => "aborted",
        };
        format!("Transaction(ref={:?}, state={state})", self.name)
    }
}
