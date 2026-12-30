//! The argument ``resolve`` of the functions that bring changes together: what becomes of conflicts.

use chronograph_core as core;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyMapping, PyString};

use crate::attrs::{map_value, to_value};
use crate::cancel::{Compute, Failure, Objects, program};
use crate::diff::rule;
use crate::{IntoPyResult, check_weight, conflict_tuple, exc, quoted, type_name};

/// What the argument says.
pub(crate) enum Resolve {
    /// Every conflict in the same way, or not at all.
    Always(core::Resolution),
    /// As a function of the caller decides.
    Ask(Py<PyAny>),
}

/// The class ``chronograph._errors.Settled``, or the function ``_conflict`` there.
fn helper<'py>(py: Python<'py>, name: &'static str) -> PyResult<&'py Bound<'py, PyAny>> {
    static SETTLED: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    static CONFLICT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let cell = if name == "Settled" {
        &SETTLED
    } else {
        &CONFLICT
    };
    cell.import(py, "chronograph._errors", name)
}

fn side(name: &Bound<'_, PyString>, what: &str) -> PyResult<core::Resolution> {
    match name.to_str()? {
        "ours" => Ok(core::Resolution::Ours),
        "theirs" => Ok(core::Resolution::Theirs),
        other => Err(exc::InvalidValueError::new_err((format!(
            "{what}, not {}",
            quoted(other)
        ),))),
    }
}

/// The argument ``times`` of the functions that replay commits.
pub(crate) fn times(name: &str) -> PyResult<core::Times> {
    match name {
        "keep" => Ok(core::Times::Keep),
        "move" => Ok(core::Times::Move),
        other => Err(exc::InvalidValueError::new_err((format!(
            "times must be 'keep' or 'move', not {}",
            quoted(other)
        ),))),
    }
}

impl Resolve {
    pub(crate) fn read(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Resolve> {
        const EXPECTED: &str = "resolve must be 'ours', 'theirs' or a function";
        let Some(obj) = obj else {
            return Ok(Resolve::Always(core::Resolution::Unresolved));
        };
        if let Ok(name) = obj.cast::<PyString>() {
            return side(name, EXPECTED).map(Resolve::Always);
        }
        if !obj.is_callable() {
            let got = type_name(obj);
            return Err(PyTypeError::new_err(format!("{EXPECTED}, not {got}")));
        }
        Ok(Resolve::Ask(obj.clone().unbind()))
    }

    /// The options that say the same. An exception of the function goes to `raised`.
    fn options<'r>(
        &'r self,
        implied_nodes: bool,
        multigraph: bool,
        raised: &'r mut Option<PyErr>,
    ) -> core::MergeOptions<'r> {
        let options = core::MergeOptions::from(rule(implied_nodes));
        match self {
            Resolve::Always(resolution) => options.with_resolution(resolution.clone()),
            Resolve::Ask(function) => options.with_resolver(move |conflict| {
                program(|py| ask(function.bind(py), conflict, multigraph)).map_err(|failure| {
                    *raised = match failure {
                        Failure::Python(e) => Some(e),
                        Failure::Core(e) => return e,
                    };
                    core::Error::InvalidArgument("the function `resolve` has raised".into())
                })
            }),
        }
    }

    /// Runs the computation `f` with these options.
    pub(crate) fn run<T: Send>(
        &self,
        py: Python<'_>,
        implied_nodes: bool,
        multigraph: bool,
        f: impl FnOnce(core::MergeOptions<'_>) -> core::Result<T> + Send,
    ) -> PyResult<T> {
        let mut raised = None;
        let result = py.compute(|| f(self.options(implied_nodes, multigraph, &mut raised)))?;
        match raised {
            Some(e) => Err(e),
            None => result.py(),
        }
    }

    /// [`Resolve::run`] for a computation that calls other code of the program as well.
    pub(crate) fn run_with<T: Send>(
        &self,
        py: Python<'_>,
        implied_nodes: bool,
        multigraph: bool,
        f: impl FnOnce(core::MergeOptions<'_>) -> Result<T, Failure> + Send,
    ) -> PyResult<T> {
        let mut raised = None;
        let result = py.compute(|| f(self.options(implied_nodes, multigraph, &mut raised)))?;
        match raised {
            Some(e) => Err(e),
            None => Ok(result?),
        }
    }
}

/// What the function says about one conflict.
fn ask(
    function: &Bound<'_, PyAny>,
    conflict: &core::Conflict,
    multigraph: bool,
) -> PyResult<core::Resolution> {
    let py = function.py();
    let argument = helper(py, "_conflict")?.call1((conflict_tuple(conflict.clone()),))?;
    let answer = function.call1((argument,))?;
    if answer.is_none() {
        return Ok(core::Resolution::Unresolved);
    }
    const EXPECTED: &str =
        "the function must return 'ours', 'theirs', conflict.settle(...) or None";
    if let Ok(name) = answer.cast::<PyString>() {
        return side(name, EXPECTED);
    }
    if !answer.is_instance(helper(py, "Settled")?)? {
        let got = type_name(&answer);
        return Err(PyTypeError::new_err(format!("{EXPECTED}, not {got}")));
    }
    let value = answer.getattr("value")?;
    let value = Some(value).filter(|value| !value.is_none());
    if matches!(conflict, core::Conflict::Edge { .. }) {
        let weight = value.map(|value| check_weight(&value)).transpose()?;
        return Ok(core::Resolution::Weight(weight));
    }
    let value = value.map(|value| {
        let objects = Objects::default();
        if multigraph
            && matches!(conflict, core::Conflict::Attribute { v: Some(_), .. })
            && value.cast::<PyMapping>().is_ok()
        {
            map_value(&value, 0, &objects, true)
        } else {
            to_value(&value, 0, &objects)
        }
    });
    Ok(core::Resolution::Value(value.transpose()?))
}
