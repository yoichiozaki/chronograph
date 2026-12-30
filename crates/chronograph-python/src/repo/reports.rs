//! What the operations of a ``Repository`` report.

use chronograph_core as core;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};

use crate::{cancel, cannot_pickle};

/// The methods of a class for a report, with those that all of them share: a report never changes, so a copy
/// is the report itself, and it cannot be pickled.
macro_rules! record {
    (impl $class:ident { $($methods:tt)* }) => {
        #[pymethods]
        impl $class {
            $($methods)*

            fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
                Err(cannot_pickle(slf))
            }

            fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
                slf
            }

            fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
                slf
            }
        }
    };
}

/// One commit of a repository's history (see ``Repository.log``).
#[pyclass(name = "CommitInfo", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyCommitInfo {
    /// The commit ID.
    #[pyo3(get)]
    pub(super) commit_id: String,
    /// The parent's commit ID (None for a root commit).
    #[pyo3(get)]
    pub(super) parent: Option<String>,
    /// For a merge, the commit ID of the version it merged (``theirs`` of ``merge``). None for
    /// other commits, and for merges stored by builds that did not keep it.
    #[pyo3(get)]
    pub(super) merged: Option<String>,
    /// The commit message.
    #[pyo3(get)]
    pub(super) message: String,
    /// The commit timestamp, if any.
    #[pyo3(get)]
    pub(super) timestamp: Option<i64>,
}

record! {
    impl PyCommitInfo {
        fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
            let message = crate::repr_of(&PyString::new(py, &self.message))?;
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
}

/// What ``Repository.gc`` has deleted and kept (or would, with ``dry_run``).
#[pyclass(name = "GcReport", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyGcReport {
    pub(super) inner: core::GcReport,
}

record! {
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
        fn removed<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
            cancel::list(py, self.inner.removed.iter().map(ToString::to_string))
        }

        /// The size of the deleted commits on disk.
        #[getter]
        fn freed_bytes(&self) -> u64 {
            self.inner.freed_bytes
        }

        /// The number of commits that have files of their own now. If there are many, ``Repository.pack`` makes
        /// everything faster.
        #[getter]
        fn loose(&self) -> usize {
            self.inner.loose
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

        fn __repr__(&self) -> String {
            let r = &self.inner;
            format!(
                "GcReport(reachable={}, recent={}, left_in_packs={}, removed=<{} commits>, freed_bytes={}, loose={}, \
                 temporary_files={}, dry_run={})",
                r.reachable,
                r.recent,
                r.left_in_packs,
                r.removed.len(),
                r.freed_bytes,
                r.loose,
                r.temporary_files,
                if r.dry_run { "True" } else { "False" },
            )
        }
    }
}

/// What ``Repository.pack`` has done.
#[pyclass(name = "PackReport", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyPackReport {
    pub(super) inner: core::PackReport,
}

record! {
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

        /// The number of files that could not be deleted although all that they hold is in packs, because
        /// somebody has them open, for example. The next run tries that again.
        #[getter]
        fn left(&self) -> usize {
            self.inner.left
        }

        fn __repr__(&self) -> String {
            let r = &self.inner;
            format!(
                "PackReport(packed={}, joined={}, packs={}, left={})",
                r.packed, r.joined, r.packs, r.left
            )
        }
    }
}

/// What ``Repository.verify`` has found.
#[pyclass(name = "VerifyReport", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyVerifyReport {
    pub(super) inner: core::VerifyReport,
}

record! {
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
        fn missing<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
            cancel::list(py, self.inner.missing.iter().map(ToString::to_string))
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

        /// The refs that are damaged themselves, sorted, each with what is wrong with it. Which commits they have
        /// reached is not known.
        #[getter]
        fn damaged_refs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
            let refs = self.inner.damaged_refs.iter();
            cancel::dict(py, refs.map(|(name, why)| (name.as_str(), why.as_str())))
        }

        /// The damaged files from which no commit is lost, sorted, each with what is wrong with it: packs whose
        /// index is damaged, for example, and second copies of commits that are intact elsewhere. A name is
        /// relative to the directory of the repository and has ``/`` between its parts.
        #[getter]
        fn files<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
            let files = self.inner.files.iter();
            cancel::dict(py, files.map(|(name, why)| (name.as_str(), why.as_str())))
        }

        fn __repr__(&self) -> String {
            let r = &self.inner;
            format!(
                "VerifyReport(intact={}, missing=<{} commits>, damaged=<{} commits>, refs=<{} refs>, \
                 damaged_refs=<{} refs>, files=<{} files>)",
                r.intact,
                r.missing.len(),
                r.damaged.len(),
                r.refs.len(),
                r.damaged_refs.len(),
                r.files.len(),
            )
        }
    }
}

/// What ``Repository.repair`` has done.
#[pyclass(name = "RepairReport", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyRepairReport {
    pub(super) inner: core::RepairReport,
}

record! {
    impl PyRepairReport {
        /// The IDs of the commits whose files were put back or replaced, sorted.
        #[getter]
        fn mended<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
            cancel::list(py, self.inner.mended.iter().map(ToString::to_string))
        }

        /// The names of the files among ``VerifyReport.files`` that were replaced, sorted. A pack is replaced by
        /// one with another name.
        #[getter]
        fn files<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
            cancel::list(py, self.inner.files.iter().map(String::as_str))
        }

        /// What ``Repository.verify`` finds now: the commits that the source does not have intact, either.
        #[getter]
        fn left(&self) -> PyVerifyReport {
            PyVerifyReport {
                inner: self.inner.left.clone(),
            }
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
}
