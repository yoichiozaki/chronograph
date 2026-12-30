//! Bindings of the incremental Datalog engine: ``Datalog`` and ``datalog()``.

use chronograph_core as core;
use core::datalog::{Datalog, DatalogChanges, DatalogOptions, DatalogStats, StepKind, Term};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};

use crate::attrs::{to_value, value_to_py};
use crate::cancel::{Compute, Objects, sequence};
use crate::standing::{History, history, snapshots};
use crate::{IntoPyResult, PySnapshot, arg, cannot_pickle, exc, parse_policy};

pub(crate) fn datalog_stats<'py>(
    py: Python<'py>,
    s: &DatalogStats,
) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("mode", s.mode.as_str())?;
    d.set_item("reason", s.reason.as_deref())?;
    d.set_item("version_steps", s.version_steps)?;
    d.set_item("changed_facts", s.changed_facts)?;
    d.set_item("inserted_facts", s.inserted_facts)?;
    d.set_item("deleted_facts", s.deleted_facts)?;
    d.set_item("overdeleted_facts", s.overdeleted_facts)?;
    d.set_item("rederived_facts", s.rederived_facts)?;
    d.set_item("derivations", s.derivations)?;
    d.set_item("iterations", s.iterations)?;
    d.set_item("work", s.work)?;
    d.set_item("copied_blocks", s.copied_blocks)?;
    Ok(d)
}

fn term_to_py<'py>(py: Python<'py>, t: &Term) -> PyResult<Bound<'py, PyAny>> {
    Ok(match t {
        Term::Bool(b) => PyBool::new(py, *b).to_owned().into_any(),
        Term::Int(i) => i.into_pyobject(py)?.into_any(),
        Term::Float(x) => PyFloat::new(py, *x).into_any(),
        Term::Str(s) => PyString::new(py, s).into_any(),
        Term::List(items) => value_to_py(py, &core::Value::List(items.clone()))?,
        Term::Map(map) => value_to_py(py, &core::Value::Map(map.clone()))?,
    })
}

fn tuple_to_py<'py>(py: Python<'py>, t: &[Term]) -> PyResult<Bound<'py, PyTuple>> {
    let items = t
        .iter()
        .map(|x| term_to_py(py, x))
        .collect::<PyResult<Vec<_>>>()?;
    PyTuple::new(py, items)
}

fn facts_to_py<'py>(py: Python<'py>, facts: &[Vec<Term>]) -> PyResult<Bound<'py, PyList>> {
    let (list, objects) = (PyList::empty(py), Objects::default());
    for f in facts {
        objects.next(py)?;
        list.append(tuple_to_py(py, f)?)?;
    }
    Ok(list)
}

/// A value of a fact given from Python: an attribute value, or an `int` of up to 128 bits.
fn to_term(obj: &Bound<'_, PyAny>, objects: &Objects) -> PyResult<Term> {
    if obj.is_instance_of::<PyInt>() && !obj.is_instance_of::<PyBool>() {
        let int = arg::index(obj)?.extract::<i128>();
        return int.map(Term::Int).map_err(|_| {
            exc::LimitExceededError::new_err(("Datalog integers must fit in 128 bits",))
        });
    }
    Term::from_value(&to_value(obj, 0, objects)?)
        .ok_or_else(|| PyTypeError::new_err("facts do not contain None"))
}

fn to_fact(fact: &Bound<'_, PyAny>) -> PyResult<Vec<Term>> {
    let (mut out, objects) = (Vec::new(), Objects::default());
    for item in sequence(fact, "a fact is a sequence of values (a tuple)")? {
        out.push(to_term(&item?, &objects)?);
    }
    Ok(out)
}

/// A fact with None for any value.
fn to_pattern(pattern: &Bound<'_, PyAny>) -> PyResult<Vec<Option<Term>>> {
    let (mut out, objects) = (Vec::new(), Objects::default());
    for item in sequence(
        pattern,
        "a pattern is a sequence of values and None (a tuple)",
    )? {
        let item = item?;
        out.push(if item.is_none() {
            None
        } else {
            Some(to_term(&item, &objects)?)
        });
    }
    Ok(out)
}

/// Program errors are QuerySyntaxError with the position as a character index into the
/// program (like query errors), named as Datalog errors.
pub(crate) fn program_err(text: &str, e: core::Error) -> PyErr {
    crate::query::error_in("Datalog", text, e)
}

/// Immutable materialization of a Datalog program on one version (see datalog()).
#[pyclass(name = "Datalog", module = "chronograph", frozen, weakref)]
pub(crate) struct PyDatalog {
    inner: Datalog,
}

#[pymethods]
impl PyDatalog {
    /// Version this index describes.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    /// The snapshot this index describes.
    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot::from(self.inner.snapshot().clone())
    }

    /// The program's text.
    #[getter]
    fn program(&self) -> String {
        self.inner.program().to_string()
    }

    /// Derived facts held: the relations the program defines, plus one per aggregate group.
    #[getter]
    fn fact_count(&self) -> u64 {
        self.inner.fact_count()
    }

    /// "build", "incremental" or "rebuild".
    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    /// Update policy used by at(): "conservative" or "dynamic".
    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    /// Work counters of the operation that produced this index (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        datalog_stats(py, self.inner.stats())
    }

    /// {name: arity} of the relations the program defines, in name order.
    fn relations<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (name, arity) in self.inner.relations() {
            d.set_item(&*name, arity)?;
        }
        Ok(d)
    }

    /// The facts of a relation the program defines, as sorted tuples. With ``pattern``, a value for
    /// each column and None for any, only the facts that agree with it, in the same order: the facts
    /// that start with its leading values are read, and the values after the first None filter them.
    /// InvalidValueError for a relation the program does not define or a wrong number of columns.
    #[pyo3(signature = (name, pattern = None))]
    fn relation<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        pattern: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyList>> {
        let (me, name) = (self.inner.clone(), name.to_string());
        let pattern = pattern.map(to_pattern).transpose()?;
        let facts = py
            .compute(move || match pattern {
                Some(pattern) => me.relation_matching(&name, &pattern),
                None => me.relation(&name),
            })
            .py()?;
        facts_to_py(py, &facts)
    }

    /// The facts that appear (``added``) and disappear (``removed``) from this version to
    /// ``other``, relation by relation, as DatalogChanges. ``other`` must be a version of the same
    /// program (IndexMismatchError otherwise) in the same lineage (LineageError): a descendant, an
    /// ancestor or a sibling. The cost follows the facts that at() changed between the two.
    fn changes(&self, py: Python<'_>, other: PyRef<'_, PyDatalog>) -> PyResult<PyDatalogChanges> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let inner = py.compute(move || a.changes(&b)).py()?;
        Ok(PyDatalogChanges { inner })
    }

    /// The changes for each snapshot in ``versions``, starting here. Each snapshot must be the
    /// preceding one or a descendant of it.
    fn timeline(
        &self,
        py: Python<'_>,
        versions: &Bound<'_, PyAny>,
    ) -> PyResult<Vec<PyDatalogChanges>> {
        let (me, versions) = (self.inner.clone(), snapshots(versions)?);
        let line = py.compute(move || me.timeline(&versions)).py()?;
        Ok(line
            .into_iter()
            .map(|inner| PyDatalogChanges { inner })
            .collect())
    }

    /// Number of facts of a relation the program defines; with ``pattern``, of those that agree
    /// with it (see relation()).
    #[pyo3(signature = (name, pattern = None))]
    fn count(
        &self,
        py: Python<'_>,
        name: &str,
        pattern: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<usize> {
        let Some(pattern) = pattern else {
            return self.inner.count(name).py();
        };
        let (me, name, pattern) = (self.inner.clone(), name.to_string(), to_pattern(pattern)?);
        py.compute(move || me.count_matching(&name, &pattern)).py()
    }

    /// Whether the fact (a sequence of values) holds.
    fn contains(&self, name: &str, fact: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.inner.contains(name, &to_fact(fact)?).py()
    }

    /// A derivation of the fact, or None if it does not hold: a list of steps, the fact itself
    /// first, each a dict with "relation", "fact", "kind" ("snapshot", "fact" or "rule"),
    /// "clause" and "text" (the clause of a fact or rule, else None), "bindings" (the rule's
    /// named variables) and "premises" (indexes of the steps of the rule body's positive atoms, all
    /// larger than the step's own).
    fn explain<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        fact: &Bound<'_, PyAny>,
    ) -> PyResult<Option<Bound<'py, PyList>>> {
        let (me, name, fact) = (self.inner.clone(), name.to_string(), to_fact(fact)?);
        let Some(steps) = py.compute(move || me.explain(&name, &fact)).py()? else {
            return Ok(None);
        };
        let out = PyList::empty(py);
        for step in &steps {
            let d = PyDict::new(py);
            d.set_item("relation", &*step.relation)?;
            d.set_item("fact", tuple_to_py(py, &step.tuple)?)?;
            let bindings = PyDict::new(py);
            let (kind, clause, premises): (&str, Option<usize>, Vec<usize>) = match &step.kind {
                StepKind::Snapshot => ("snapshot", None, Vec::new()),
                StepKind::Fact { clause } => ("fact", Some(*clause), Vec::new()),
                StepKind::Rule {
                    clause,
                    bindings: b,
                    premises,
                } => {
                    for (k, v) in b {
                        bindings.set_item(&**k, term_to_py(py, v)?)?;
                    }
                    ("rule", Some(*clause), premises.clone())
                }
                _ => ("unknown", None, Vec::new()),
            };
            d.set_item("kind", kind)?;
            d.set_item("clause", clause)?;
            d.set_item("text", clause.and_then(|c| self.inner.clause(c)))?;
            d.set_item("bindings", bindings)?;
            d.set_item("premises", premises)?;
            out.append(d)?;
        }
        Ok(Some(out))
    }

    /// The same index with another update policy for future at() calls. O(1).
    fn with_policy(&self, policy: &str) -> PyResult<PyDatalog> {
        Ok(PyDatalog {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    /// Index for a descendant snapshot (or the same version): "conservative" handles
    /// insertions into programs without negation or aggregates incrementally and rebuilds
    /// otherwise; "dynamic" maintains every change (counting, delete-and-rederive, recomputed
    /// aggregate groups). Results always equal a fresh evaluation.
    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyDatalog> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PyDatalog { inner })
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
            "Datalog(version_id='{}', relations={}, facts={}, policy='{}', mode='{}')",
            self.inner.version_id(),
            self.inner.relations().len(),
            self.inner.fact_count(),
            self.inner.policy().as_str(),
            self.inner.mode().as_str()
        )
    }
}

/// The facts that appeared and disappeared between two versions of a program's materialization
/// (see Datalog.changes()). ``added`` and ``removed`` have an entry for every relation that the
/// program defines: {name: facts}, sorted like Datalog.relation() (a new dict on every access).
#[pyclass(name = "DatalogChanges", module = "chronograph", frozen, eq)]
#[derive(PartialEq)]
pub(crate) struct PyDatalogChanges {
    inner: DatalogChanges,
}

#[pymethods]
impl PyDatalogChanges {
    /// The version the changes lead to.
    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id.to_string()
    }

    /// The facts of the newer version that the older one lacks.
    #[getter]
    fn added<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (name, facts) in &self.inner.added {
            d.set_item(&**name, facts_to_py(py, facts)?)?;
        }
        Ok(d)
    }

    /// The facts of the older version that the newer one lacks.
    #[getter]
    fn removed<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (name, facts) in &self.inner.removed {
            d.set_item(&**name, facts_to_py(py, facts)?)?;
        }
        Ok(d)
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
        let [added, removed] = [&self.inner.added, &self.inner.removed]
            .map(|m| m.values().map(Vec::len).sum::<usize>());
        format!(
            "DatalogChanges(version_id='{}', added={added}, removed={removed})",
            self.inner.version_id
        )
    }
}

/// Evaluates a Datalog program on a snapshot and returns an index that follows versions with
/// at(). QuerySyntaxError (with .position) for a malformed, unsafe or unstratifiable program;
/// LimitExceededError when the evaluation would derive more than ``max_facts`` facts or spend
/// more than ``max_work`` work units.
#[pyfunction]
#[pyo3(signature = (snapshot, program, *, policy = "conservative", max_facts = 10_000_000, max_work = 1_000_000_000))]
pub(crate) fn datalog(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    program: &str,
    policy: &str,
    #[pyo3(from_py_with = arg::max_facts)] max_facts: u64,
    #[pyo3(from_py_with = arg::max_work)] max_work: u64,
) -> PyResult<PyDatalog> {
    let options = DatalogOptions::new()
        .with_policy(parse_policy(policy)?)
        .with_max_facts(max_facts)
        .with_max_work(max_work);
    let (snap, text) = (snapshot.inner.clone(), program.to_string());
    py.compute(move || Datalog::build_with(&snap, &text, options).map_err(|e| (text, e)))?
        .map(|inner| PyDatalog { inner })
        .map_err(|(text, e)| program_err(&text, e))
}

/// ``(rules, facts, work, rounds, text)`` of the plan of a program (see
/// ``chronograph.datalog_explain``), each rule as the arguments of ``chronograph.RulePlan``.
#[pyfunction]
#[pyo3(signature = (snapshot, program, run, max_facts, max_work))]
fn _datalog_explain<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    program: &str,
    run: bool,
    #[pyo3(from_py_with = arg::max_facts)] max_facts: u64,
    #[pyo3(from_py_with = arg::max_work)] max_work: u64,
) -> PyResult<Bound<'py, PyTuple>> {
    let options = DatalogOptions::new()
        .with_max_facts(max_facts)
        .with_max_work(max_work);
    let (snap, text) = (snapshot.inner.clone(), program.to_owned());
    let plan = py
        .compute(move || core::datalog_explain(&snap, &text, options, run))?
        .map_err(|e| program_err(program, e))?;
    let rule = |rule: &core::RulePlan| {
        (
            &rule.relation,
            rule.clause,
            &rule.text,
            rule.recursive,
            crate::query::steps(py, &rule.steps)?,
            rule.matches,
            rule.facts,
            rule.work,
            rule.rounds,
            rule.to_string(),
        )
            .into_pyobject(py)
    };
    let rules = plan.rules.iter().map(rule).collect::<PyResult<Vec<_>>>()?;
    let rules = PyTuple::new(py, rules)?;
    (rules, plan.facts, plan.work, plan.rounds, plan.to_string()).into_pyobject(py)
}

/// The versions in which each fact of ``relation`` held.
#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (snapshot, program, relation, pattern, policy, max_facts, max_work, since))]
fn _datalog_history<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    program: &str,
    relation: String,
    pattern: Option<&Bound<'py, PyAny>>,
    policy: &str,
    #[pyo3(from_py_with = arg::max_facts)] max_facts: u64,
    #[pyo3(from_py_with = arg::max_work)] max_work: u64,
    since: Option<&str>,
) -> PyResult<History<'py>> {
    let options = DatalogOptions::new()
        .with_policy(parse_policy(policy)?)
        .with_max_facts(max_facts)
        .with_max_work(max_work);
    let pattern = pattern.map(to_pattern).transpose()?;
    let since = since.map(str::parse::<core::VersionId>).transpose().py()?;
    let (snap, text) = (snapshot.inner.clone(), program.to_owned());
    let found = py
        .compute(move || {
            let pattern = pattern.as_deref();
            core::datalog_history_with(&snap, &text, &relation, pattern, options, since)
        })?
        .map_err(|e| program_err(program, e))?;
    history(py, found, |rows| facts_to_py(py, rows))
}

/// Adds the Datalog bindings to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyDatalog>()?;
    m.add_class::<PyDatalogChanges>()?;
    m.add_function(wrap_pyfunction!(datalog, m)?)?;
    m.add_function(wrap_pyfunction!(_datalog_explain, m)?)?;
    m.add_function(wrap_pyfunction!(_datalog_history, m)?)?;
    Ok(())
}
