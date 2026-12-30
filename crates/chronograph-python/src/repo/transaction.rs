//! ``Transaction``: a block that edits what a ref holds.

use std::sync::{Mutex, MutexGuard, PoisonError};

use chronograph_core as core;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::pyclass::{PyTraverseError, PyVisit};

use super::{Check, PyRepository};
use crate::resolve::Resolve;
use crate::{IntoPyResult, PyGraph, PySnapshot, cannot_pickle};

pub(super) enum TxState {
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
    pub(super) repo: Py<PyRepository>,
    pub(super) name: String,
    pub(super) message: String,
    pub(super) timestamp: Option<i64>,
    pub(super) directed: Option<bool>,
    pub(super) multigraph: Option<bool>,
    pub(super) implied_nodes: bool,
    pub(super) resolve: Resolve,
    pub(super) times: core::Times,
    pub(super) check: Check,
    /// Locked only to read or to replace it, never while other code runs: the check, a resolver and
    /// other threads may look at the transaction.
    pub(super) state: Mutex<TxState>,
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
