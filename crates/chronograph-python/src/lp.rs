//! Bindings of exact linear programming and multicommodity flows (``linear_program``,
//! ``LinearProgram`` and ``multicommodity_flow`` in ``chronograph.algorithms``). Numbers cross as
//! Python ``int``, ``float`` (converted exactly) and ``fractions.Fraction`` on input and as
//! ``Fraction`` on output; integers of any size travel as bytes, so no digit limit applies.

use std::sync::{Arc, Mutex, MutexGuard};

use chronograph_core::algorithms::{
    Commodity, FlowObjective, MulticommodityFlow, MulticommodityStats,
    multicommodity_flow as solve_flow,
};
use chronograph_core::lp::{
    Goal, LinearProgram, LpBasis, LpOptions, LpSolution, LpStats, Relation,
};
use chronograph_core::{BigInt, Rational};
use pyo3::IntoPyObjectExt;
use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::sync::{MutexExt, PyOnceLock};
use pyo3::types::{PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyMapping, PyString, PyTuple};

use crate::attrs::entries_of;
use crate::cancel::{Compute, Objects, items};
use crate::{
    IntoPyResult, PySnapshot, arg, cannot_pickle, check_id, exc, py_bool, quoted, type_name,
};

/// The number that `obj`, which Python takes for an int, stores.
pub(crate) fn int_to_big(obj: &Bound<'_, PyAny>) -> PyResult<BigInt> {
    let int = arg::index(obj)?;
    if let Ok(v) = int.extract::<i64>() {
        return Ok(BigInt::from(v));
    }
    let negative = int.lt(0)?;
    let magnitude = int.call_method0("__abs__")?;
    let bits: u64 = magnitude.call_method0("bit_length")?.extract()?;
    let bytes = magnitude.call_method1("to_bytes", (bits.div_ceil(8), "little"))?;
    Ok(BigInt::from_le_bytes(
        negative,
        bytes.cast::<PyBytes>()?.as_bytes(),
    ))
}

fn big_to_int<'py>(py: Python<'py>, value: &BigInt) -> PyResult<Bound<'py, PyAny>> {
    if let Some(v) = value.to_i64() {
        return v.into_bound_py_any(py);
    }
    let (negative, bytes) = value.to_le_bytes();
    let int = py
        .get_type::<PyInt>()
        .call_method1("from_bytes", (PyBytes::new(py, &bytes), "little"))?;
    if negative { int.neg() } else { Ok(int) }
}

/// A number given as an ``int`` (not ``bool``) or what Python takes for one, a finite ``float`` (its exact
/// value) or a ``fractions.Fraction`` (any object with such a ``numerator`` and ``denominator``).
fn rational(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Rational> {
    if obj.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(format!(
            "{what} must be a number, not bool"
        )));
    }
    if obj.is_instance_of::<PyInt>() {
        return Ok(Rational::from_integer(int_to_big(obj)?));
    }
    if obj.is_instance_of::<PyFloat>() {
        let x: f64 = obj.extract()?;
        return Rational::from_f64(x).ok_or_else(|| {
            exc::InvalidValueError::new_err((format!("{what} must be finite, got {x}"),))
        });
    }
    let ratio = (
        obj.getattr_opt("numerator")?,
        obj.getattr_opt("denominator")?,
    );
    if let (Some(num), Some(den)) = ratio
        && arg::is_index(&num)?
        && arg::is_index(&den)?
    {
        return Rational::new(int_to_big(&num)?, int_to_big(&den)?).py();
    }
    if arg::is_index(obj)? {
        return Ok(Rational::from_integer(int_to_big(obj)?));
    }
    Err(PyTypeError::new_err(format!(
        "{what} must be an int, a float or a fractions.Fraction, not {}",
        type_name(obj)
    )))
}

fn optional_rational(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Option<Rational>> {
    if obj.is_none() {
        Ok(None)
    } else {
        rational(obj, what).map(Some)
    }
}

fn cost(obj: &Bound<'_, PyAny>) -> PyResult<Rational> {
    rational(obj, "cost")
}

fn lower_bound(obj: &Bound<'_, PyAny>) -> PyResult<Option<Rational>> {
    optional_rational(obj, "lower")
}

fn upper_bound(obj: &Bound<'_, PyAny>) -> PyResult<Option<Rational>> {
    optional_rational(obj, "upper")
}

fn right_hand_side(obj: &Bound<'_, PyAny>) -> PyResult<Rational> {
    rational(obj, "rhs")
}

/// Converts rationals with one lookup of ``fractions.Fraction``.
struct Fractions<'py> {
    py: Python<'py>,
    class: Bound<'py, PyAny>,
    /// Most numbers of a sparse solution are this one.
    zero: Bound<'py, PyAny>,
}

impl<'py> Fractions<'py> {
    fn new(py: Python<'py>) -> PyResult<Self> {
        let class = py.import("fractions")?.getattr("Fraction")?;
        let zero = class.call0()?;
        Ok(Fractions { py, class, zero })
    }

    fn one(&self, r: &Rational) -> PyResult<Bound<'py, PyAny>> {
        if r.is_zero() {
            return Ok(self.zero.clone());
        }
        let num = big_to_int(self.py, r.numer())?;
        if r.is_integer() {
            return self.class.call1((num,));
        }
        self.class.call1((num, big_to_int(self.py, r.denom())?))
    }

    fn optional(&self, r: Option<&Rational>) -> PyResult<Option<Bound<'py, PyAny>>> {
        r.map(|r| self.one(r)).transpose()
    }

    fn tuple(&self, values: &[Rational]) -> PyResult<Py<PyTuple>> {
        let objects = Objects::default();
        let items = values
            .iter()
            .map(|v| {
                objects.next(self.py)?;
                self.one(v)
            })
            .collect::<PyResult<Vec<_>>>()?;
        Ok(PyTuple::new(self.py, items)?.unbind())
    }

    fn edges(
        &self,
        edges: &[(std::sync::Arc<str>, std::sync::Arc<str>, Rational)],
    ) -> PyResult<Bound<'py, PyDict>> {
        let (d, objects) = (PyDict::new(self.py), Objects::default());
        for (u, v, x) in edges {
            objects.next(self.py)?;
            d.set_item((&**u, &**v), self.one(x)?)?;
        }
        Ok(d)
    }
}

/// A ``Fraction`` (or None) in a repr: its value while that is short, otherwise its size. Exact
/// results can have thousands of digits, which nobody reads and Python may refuse to write.
fn shown(py: Python<'_>, value: Option<&Py<PyAny>>) -> PyResult<String> {
    const LONGEST: u64 = 256;
    let Some(value) = value.map(|v| v.bind(py)) else {
        return Ok("None".into());
    };
    let bits = |part: &str| -> PyResult<u64> {
        value.getattr(part)?.call_method0("bit_length")?.extract()
    };
    let (numerator, denominator) = (bits("numerator")?, bits("denominator")?);
    Ok(if numerator.max(denominator) <= LONGEST {
        value.str()?.to_string()
    } else if denominator == 1 {
        format!("<an integer of {numerator} bits>")
    } else {
        format!("<a fraction of {numerator} by {denominator} bits>")
    })
}

/// The iterator of an iterable argument. Convert each item before asking for the next one: a
/// generator may yield one list or dict again and again, with other contents.
fn iterate<'py>(
    obj: &Bound<'py, PyAny>,
    what: &str,
) -> PyResult<impl Iterator<Item = PyResult<Bound<'py, PyAny>>> + use<'py>> {
    if obj.is_instance_of::<PyString>() {
        return Err(PyTypeError::new_err(format!(
            "{what} must be an iterable, not a str"
        )));
    }
    items(obj)
}

fn read_relation(obj: &Bound<'_, PyAny>, row: usize) -> PyResult<Relation> {
    let text = obj.cast::<PyString>().map_err(|_| {
        PyTypeError::new_err(format!(
            "constraint {row}: the relation must be a str, not {}",
            type_name(obj)
        ))
    })?;
    match text.to_str()? {
        "<=" => Ok(Relation::LessEqual),
        "==" => Ok(Relation::Equal),
        ">=" => Ok(Relation::GreaterEqual),
        other => Err(exc::InvalidValueError::new_err((format!(
            "constraint {row}: the relation must be '<=', '==' or '>=', not {}",
            quoted(other)
        ),))),
    }
}

/// The bound pair ``(lower, upper)`` (``None`` for no bound).
fn bound_pair(
    obj: &Bound<'_, PyAny>,
    what: &str,
) -> PyResult<(Option<Rational>, Option<Rational>)> {
    let pair = obj.is_instance_of::<PyTuple>() || obj.is_instance_of::<PyList>();
    if !pair || obj.len()? != 2 {
        return Err(PyTypeError::new_err(format!(
            "{what} must be a (lower, upper) pair, got {}",
            type_name(obj)
        )));
    }
    Ok((
        optional_rational(&obj.get_item(0)?, &format!("{what} lower bound"))?,
        optional_rational(&obj.get_item(1)?, &format!("{what} upper bound"))?,
    ))
}

fn is_pair_of_numbers(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    let pair = obj.is_instance_of::<PyTuple>() || obj.is_instance_of::<PyList>();
    if !pair || obj.len()? != 2 {
        return Ok(false);
    }
    for i in 0..2 {
        let item = obj.get_item(i)?;
        if item.is_instance_of::<PyTuple>() || item.is_instance_of::<PyList>() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn lp_stats<'py>(py: Python<'py>, s: &LpStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("float_pivots", s.float_pivots)?;
    d.set_item("exact_pivots", s.exact_pivots)?;
    d.set_item("bland_pivots", s.bland_pivots)?;
    d.set_item("factorizations", s.factorizations)?;
    d.set_item("basis_repairs", s.basis_repairs)?;
    Ok(d)
}

/// A basis of a linear program: the state of every variable and of every constraint, one letter each.
/// ``B`` is basic, ``L`` at the lower bound, ``U`` at the upper bound (a constraint: at its right-hand
/// side, the lower bound of ``>=`` and the upper bound of ``<=``) and ``F`` a free variable held at
/// zero. ``LinearProgramResult.basis`` is the one a solve ended with, and ``LinearProgram.solve`` and
/// ``linear_program`` start from one. It holds no numbers, only where to start: the answer is checked
/// against the program all the same. Immutable, hashable and picklable.
#[pyclass(
    name = "LinearProgramBasis",
    module = "chronograph.algorithms",
    frozen,
    eq,
    hash
)]
#[derive(PartialEq, Eq, Hash)]
pub(crate) struct PyLinearProgramBasis {
    inner: LpBasis,
}

#[pymethods]
impl PyLinearProgramBasis {
    #[new]
    fn new(variables: &str, constraints: &str) -> PyResult<Self> {
        let inner = LpBasis::from_codes(variables, constraints).py()?;
        Ok(PyLinearProgramBasis { inner })
    }

    /// The states of the variables, one letter each.
    #[getter]
    fn variables(&self) -> String {
        self.inner.codes().0
    }

    /// The states of the constraints, one letter each.
    #[getter]
    fn constraints(&self) -> String {
        self.inner.codes().1
    }

    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> (Bound<'py, pyo3::types::PyType>, (String, String)) {
        (slf.get_type(), slf.get().inner.codes())
    }

    fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __deepcopy__<'a>(slf: PyRef<'a, Self>, _memo: &Bound<'_, PyAny>) -> PyRef<'a, Self> {
        slf
    }

    fn __repr__(&self) -> String {
        const LONGEST: usize = 60;
        let (variables, constraints) = self.inner.codes();
        if variables.len() + constraints.len() > LONGEST {
            return format!(
                "<LinearProgramBasis of {} variables and {} constraints>",
                variables.len(),
                constraints.len()
            );
        }
        format!("LinearProgramBasis('{variables}', '{constraints}')")
    }
}

/// A vector of a result as ``Fraction``s, which are made when somebody asks for it: often only the
/// objective of a scenario counts, and to make thousands of them takes as long as a solve from a good
/// basis.
struct Converted(PyOnceLock<Py<PyTuple>>);

impl Converted {
    const fn new() -> Self {
        Converted(PyOnceLock::new())
    }

    fn list<'py>(&self, py: Python<'py>, values: &[Rational]) -> PyResult<Bound<'py, PyList>> {
        let made = self
            .0
            .get_or_try_init(py, || Fractions::new(py)?.tuple(values))?;
        Ok(made.bind(py).to_list())
    }
}

/// The exact result of linear_program() and LinearProgram.solve() and its checked certificate.
/// Immutable: the lists it returns are new on every access.
#[pyclass(
    name = "LinearProgramResult",
    module = "chronograph.algorithms",
    frozen
)]
pub(crate) struct PyLinearProgramResult {
    solution: LpSolution,
    objective: Option<Py<PyAny>>,
    basis: Py<PyLinearProgramBasis>,
    x: Converted,
    duals: Converted,
    reduced_costs: Converted,
    ray: Converted,
}

#[pymethods]
impl PyLinearProgramResult {
    /// "optimal", "infeasible" or "unbounded".
    #[getter]
    fn status(&self) -> &'static str {
        self.solution.status().as_str()
    }

    /// The optimal objective value (a Fraction), or None unless optimal.
    #[getter]
    fn objective(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.objective.as_ref().map(|o| o.clone_ref(py))
    }

    /// Variable values (Fractions): an optimal solution, or for an unbounded program a feasible
    /// point the ray starts from; empty if infeasible.
    #[getter]
    fn x<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.x.list(py, self.solution.values())
    }

    /// Per constraint: the dual values (shadow prices) if optimal, the Farkas multipliers if
    /// infeasible, empty if unbounded.
    #[getter]
    fn duals<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.duals.list(py, self.solution.duals())
    }

    /// Per variable, if optimal: cost minus the duals' combination of its column.
    #[getter]
    fn reduced_costs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.reduced_costs.list(py, self.solution.reduced_costs())
    }

    /// If unbounded: a direction along which x stays feasible and the objective improves.
    #[getter]
    fn ray<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.ray.list(py, self.solution.ray())
    }

    /// The basis that the solve ended with, whatever the status: a start for solving the program
    /// again after a change.
    #[getter]
    fn basis<'py>(&self, py: Python<'py>) -> Bound<'py, PyLinearProgramBasis> {
        self.basis.bind(py).clone()
    }

    /// Work counters (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        lp_stats(py, &self.solution.stats())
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

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "LinearProgramResult(status='{}', objective={})",
            self.status(),
            shown(py, self.objective.as_ref())?
        ))
    }
}

fn lp_result(py: Python<'_>, solution: LpSolution) -> PyResult<PyLinearProgramResult> {
    let objective = Fractions::new(py)?.optional(solution.objective())?;
    let inner = solution.basis().clone();
    Ok(PyLinearProgramResult {
        objective: objective.map(Bound::unbind),
        basis: Py::new(py, PyLinearProgramBasis { inner })?,
        solution,
        x: Converted::new(),
        duals: Converted::new(),
        reduced_costs: Converted::new(),
        ray: Converted::new(),
    })
}

/// The coefficients of constraint `i`: a sequence with one entry per variable, whose length comes with
/// them for [`check_length`], or a mapping `{index: value}`.
#[allow(clippy::type_complexity)]
fn read_coefficients(
    coefs: &Bound<'_, PyAny>,
    i: usize,
) -> PyResult<(Vec<(usize, Rational)>, Option<usize>)> {
    let mut read: Vec<(usize, Rational)> = Vec::new();
    if coefs.cast::<PyMapping>().is_ok() {
        let objects = Objects::default();
        let mut entries = entries_of(coefs, "sparse coefficients must be a mapping")?;
        while let Some(entry) = objects.read(coefs.py(), &mut entries)? {
            let (key, value) = entry?;
            if key.is_instance_of::<PyBool>() || !arg::is_index(&key)? {
                return Err(PyTypeError::new_err(format!(
                    "constraint {i}: the index of a variable must be an int, not {}",
                    type_name(&key)
                )));
            }
            let index = arg::index(&key)?;
            let j: usize = index.extract().map_err(|_| {
                // Not every int has a decimal form: Python limits the digits.
                let shown = index
                    .extract::<i64>()
                    .map_or_else(|_| "index beyond 64 bits".to_owned(), |k| k.to_string());
                exc::InvalidValueError::new_err((format!(
                    "constraint {i}: unknown variable {shown}"
                ),))
            })?;
            read.push((j, rational(&value, &format!("constraint {i} coefficient"))?));
        }
        return Ok((read, None));
    }
    let mut len = 0;
    for v in iterate(coefs, &format!("constraint {i} coefficients"))? {
        let a = rational(&v?, &format!("constraint {i} coefficient"))?;
        if !a.is_zero() {
            read.push((len, a));
        }
        len += 1;
    }
    Ok((read, Some(len)))
}

/// Refuses a sequence of `len` coefficients for constraint `i` of a program with `n` variables unless
/// each of them has one.
fn check_length(len: Option<usize>, i: usize, n: usize) -> PyResult<()> {
    match len {
        Some(len) if len != n => Err(exc::InvalidValueError::new_err((format!(
            "constraint {i}: {len} coefficients for {n} variables"
        ),))),
        _ => Ok(()),
    }
}

/// The program that the arguments of ``linear_program`` and ``LinearProgram`` describe.
fn read_program(
    objective: &Bound<'_, PyAny>,
    constraints: Option<&Bound<'_, PyAny>>,
    bounds: Option<&Bound<'_, PyAny>>,
    maximize: bool,
) -> PyResult<LinearProgram> {
    let costs: Vec<Rational> = iterate(objective, "objective")?
        .enumerate()
        .map(|(j, c)| rational(&c?, &format!("objective[{j}]")))
        .collect::<PyResult<_>>()?;
    let n = costs.len();
    let pairs: Vec<(Option<Rational>, Option<Rational>)> = match bounds {
        None => vec![(Some(Rational::zero()), None); n],
        Some(b) if b.is_none() => vec![(Some(Rational::zero()), None); n],
        Some(b) if is_pair_of_numbers(b)? => vec![bound_pair(b, "bounds")?; n],
        Some(b) => {
            let pairs: Vec<_> = iterate(b, "bounds")?
                .enumerate()
                .map(|(j, p)| bound_pair(&p?, &format!("bounds[{j}]")))
                .collect::<PyResult<_>>()?;
            if pairs.len() != n {
                return Err(exc::InvalidValueError::new_err((format!(
                    "bounds must give one pair per variable ({n}), got {}",
                    pairs.len()
                ),)));
            }
            pairs
        }
    };
    let mut lp = LinearProgram::new(if maximize {
        Goal::Maximize
    } else {
        Goal::Minimize
    });
    for (c, (l, u)) in costs.into_iter().zip(pairs) {
        lp.add_variable(c, l, u).py()?;
    }
    let rows = constraints
        .filter(|c| !c.is_none())
        .map(|c| iterate(c, "constraints"))
        .transpose()?;
    for (i, row) in rows.into_iter().flatten().enumerate() {
        let row = row?;
        let triple = row.is_instance_of::<PyTuple>() || row.is_instance_of::<PyList>();
        if !triple || row.len()? != 3 {
            return Err(PyTypeError::new_err(format!(
                "constraint {i} must be a (coefficients, relation, rhs) triple, got {}",
                type_name(&row)
            )));
        }
        let (entries, len) = read_coefficients(&row.get_item(0)?, i)?;
        check_length(len, i, n)?;
        let relation = read_relation(&row.get_item(1)?, i)?;
        let rhs = rational(
            &row.get_item(2)?,
            &format!("constraint {i} right-hand side"),
        )?;
        lp.add_constraint(entries, relation, rhs).py()?;
    }
    Ok(lp)
}

/// Solves `lp`, from `basis` if there is one, with the interpreter detached.
fn solve(
    py: Python<'_>,
    lp: Arc<LinearProgram>,
    basis: Option<PyRef<'_, PyLinearProgramBasis>>,
    float_guidance: bool,
) -> PyResult<PyLinearProgramResult> {
    let options = LpOptions::new().with_float_guidance(float_guidance);
    let basis = basis.map(|b| b.inner.clone());
    let solution = py
        .compute(move || match basis {
            Some(basis) => lp.solve_from(&basis, options),
            None => lp.solve_with(options),
        })
        .py()?;
    lp_result(py, solution)
}

/// Solves a linear program exactly and returns its answer with a certificate checked in
/// rational arithmetic: minimize (or with ``maximize=True`` maximize) ``objective · x``
/// subject to ``constraints``, each a ``(coefficients, relation, rhs)`` triple whose
/// coefficients are a sequence with one entry per variable or a mapping ``{index: value}`` and
/// whose relation is "<=", "==" or ">=", and to ``bounds``: one ``(lower, upper)`` pair for
/// every variable or a list of pairs (None for no bound; default ``(0, None)``, as in SciPy's
/// ``linprog``). Numbers are ints, finite floats (taken exactly) or Fractions. ``basis``, the
/// basis of the result of a similar program, is where the solver starts; use a LinearProgram to
/// solve one program again and again.
#[pyfunction]
#[pyo3(signature = (objective, constraints = None, *, bounds = None, maximize = false, float_guidance = true, basis = None))]
pub(crate) fn linear_program(
    py: Python<'_>,
    objective: &Bound<'_, PyAny>,
    constraints: Option<&Bound<'_, PyAny>>,
    bounds: Option<&Bound<'_, PyAny>>,
    maximize: bool,
    float_guidance: bool,
    basis: Option<PyRef<'_, PyLinearProgramBasis>>,
) -> PyResult<PyLinearProgramResult> {
    let lp = read_program(objective, constraints, bounds, maximize)?;
    solve(py, Arc::new(lp), basis, float_guidance)
}

/// A linear program to change and solve again: the arguments are those of ``linear_program``, which
/// solves a program once. ``set_cost``, ``set_bounds`` and ``set_rhs`` change numbers of it,
/// ``add_variable`` and ``add_constraint`` extend it, and ``solve`` solves it as it is then, from the
/// basis of an earlier result if one is given, which usually takes a few pivots after a small change.
/// Variables and constraints are numbered from 0 in the order in which they were given. Calls on one program from several threads
/// are serialized; a solve works on the program as it was when it was called.
#[pyclass(
    name = "LinearProgram",
    module = "chronograph.algorithms",
    frozen,
    weakref
)]
pub(crate) struct PyLinearProgram {
    /// Locked only while Rust code runs. A solve keeps the program it started with: a change made
    /// meanwhile goes to a copy.
    inner: Mutex<Arc<LinearProgram>>,
}

impl PyLinearProgram {
    fn lock(&self, py: Python<'_>) -> PyResult<MutexGuard<'_, Arc<LinearProgram>>> {
        self.inner.lock_py_attached(py).map_err(|_| {
            PyRuntimeError::new_err("this LinearProgram is unusable: an earlier operation panicked")
        })
    }

    /// The program as it is now.
    fn current(&self, py: Python<'_>) -> PyResult<Arc<LinearProgram>> {
        Ok(Arc::clone(&*self.lock(py)?))
    }

    fn change<T>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&mut LinearProgram) -> PyResult<T>,
    ) -> PyResult<T> {
        f(Arc::make_mut(&mut *self.lock(py)?))
    }
}

fn no_variable(lp: &LinearProgram, j: usize) -> PyResult<()> {
    let there = lp.variable_count();
    if j < there {
        return Ok(());
    }
    Err(exc::InvalidValueError::new_err((format!(
        "unknown variable {j} (there are {there})"
    ),)))
}

#[pymethods]
impl PyLinearProgram {
    #[new]
    #[pyo3(signature = (objective, constraints = None, *, bounds = None, maximize = false))]
    fn new(
        objective: &Bound<'_, PyAny>,
        constraints: Option<&Bound<'_, PyAny>>,
        bounds: Option<&Bound<'_, PyAny>>,
        maximize: bool,
    ) -> PyResult<Self> {
        let lp = read_program(objective, constraints, bounds, maximize)?;
        Ok(PyLinearProgram {
            inner: Mutex::new(Arc::new(lp)),
        })
    }

    /// Whether the objective is maximized.
    #[getter]
    fn maximize(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self.lock(py)?.goal() == Goal::Maximize)
    }

    /// Number of variables.
    #[getter]
    fn variable_count(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(self.lock(py)?.variable_count())
    }

    /// Number of constraints.
    #[getter]
    fn constraint_count(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(self.lock(py)?.constraint_count())
    }

    /// The objective coefficient of a variable.
    fn cost<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = arg::variable)] variable: usize,
    ) -> PyResult<Bound<'py, PyAny>> {
        let lp = self.current(py)?;
        no_variable(&lp, variable)?;
        Fractions::new(py)?.one(lp.cost(variable))
    }

    /// The bounds ``(lower, upper)`` of a variable, None for no bound.
    #[allow(clippy::type_complexity)]
    fn bounds<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = arg::variable)] variable: usize,
    ) -> PyResult<(Option<Bound<'py, PyAny>>, Option<Bound<'py, PyAny>>)> {
        let lp = self.current(py)?;
        no_variable(&lp, variable)?;
        let (lower, upper) = lp.bounds(variable);
        let f = Fractions::new(py)?;
        Ok((f.optional(lower)?, f.optional(upper)?))
    }

    /// A constraint as ``(coefficients, relation, rhs)``, with the coefficients that are not zero by
    /// variable.
    #[allow(clippy::type_complexity)]
    fn constraint<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = arg::constraint)] constraint: usize,
    ) -> PyResult<(Bound<'py, PyDict>, &'static str, Bound<'py, PyAny>)> {
        let lp = self.current(py)?;
        let there = lp.constraint_count();
        if constraint >= there {
            return Err(exc::InvalidValueError::new_err((format!(
                "unknown constraint {constraint} (there are {there})"
            ),)));
        }
        let (coefs, relation, rhs) = lp.constraint(constraint);
        let f = Fractions::new(py)?;
        let (row, objects) = (PyDict::new(py), Objects::default());
        for (j, a) in coefs {
            objects.next(py)?;
            row.set_item(j, f.one(a)?)?;
        }
        Ok((row, relation.as_str(), f.one(rhs)?))
    }

    /// Adds a variable with the objective coefficient ``cost`` and the bounds ``lower`` and ``upper``
    /// (None for no bound); returns its position.
    #[pyo3(
        signature = (cost, lower = Some(Rational::zero()), upper = None),
        text_signature = "($self, cost, lower=0, upper=None)"
    )]
    fn add_variable(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = cost)] cost: Rational,
        #[pyo3(from_py_with = lower_bound)] lower: Option<Rational>,
        #[pyo3(from_py_with = upper_bound)] upper: Option<Rational>,
    ) -> PyResult<usize> {
        self.change(py, |lp| lp.add_variable(cost, lower, upper).py())
    }

    /// Adds the constraint ``coefficients · x  relation  rhs``, given as in the list of constraints of
    /// ``linear_program``; returns its position.
    fn add_constraint(
        &self,
        py: Python<'_>,
        coefficients: &Bound<'_, PyAny>,
        relation: &Bound<'_, PyAny>,
        rhs: &Bound<'_, PyAny>,
    ) -> PyResult<usize> {
        let i = self.constraint_count(py)?;
        let (entries, len) = read_coefficients(coefficients, i)?;
        let relation = read_relation(relation, i)?;
        let rhs = right_hand_side(rhs)?;
        self.change(py, |lp| {
            // The numbers came from Python code, and the program can have grown meanwhile.
            check_length(len, lp.constraint_count(), lp.variable_count())?;
            lp.add_constraint(entries, relation, rhs).py()
        })
    }

    /// Changes the objective coefficient of a variable.
    fn set_cost(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::variable)] variable: usize,
        #[pyo3(from_py_with = cost)] cost: Rational,
    ) -> PyResult<()> {
        self.change(py, |lp| lp.set_cost(variable, cost).py())
    }

    /// Changes both bounds of a variable (None for no bound).
    fn set_bounds(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::variable)] variable: usize,
        #[pyo3(from_py_with = lower_bound)] lower: Option<Rational>,
        #[pyo3(from_py_with = upper_bound)] upper: Option<Rational>,
    ) -> PyResult<()> {
        self.change(py, |lp| lp.set_bounds(variable, lower, upper).py())
    }

    /// Changes the right-hand side of a constraint.
    fn set_rhs(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = arg::constraint)] constraint: usize,
        #[pyo3(from_py_with = right_hand_side)] rhs: Rational,
    ) -> PyResult<()> {
        self.change(py, |lp| lp.set_rhs(constraint, rhs).py())
    }

    /// Solves the program as it is now, exactly; the result is that of ``linear_program``. ``basis``,
    /// the basis of an earlier result, is where the solver starts: the nearer it is to an optimal one,
    /// the fewer pivots it takes. It may be from before variables and constraints were added, and
    /// parts of it that do not fit are repaired; one with more variables or constraints than the
    /// program has is an InvalidValueError. The status and the optimal value never depend on it; where
    /// several solutions are optimal, ``x`` and the duals can.
    #[pyo3(signature = (*, basis = None, float_guidance = true))]
    fn solve(
        &self,
        py: Python<'_>,
        basis: Option<PyRef<'_, PyLinearProgramBasis>>,
        float_guidance: bool,
    ) -> PyResult<PyLinearProgramResult> {
        solve(py, self.current(py)?, basis, float_guidance)
    }

    /// An independent program with the same contents, in constant time: what they share is copied when
    /// one of them changes.
    fn copy(&self, py: Python<'_>) -> PyResult<Self> {
        Ok(PyLinearProgram {
            inner: Mutex::new(self.current(py)?),
        })
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __copy__(&self, py: Python<'_>) -> PyResult<Self> {
        self.copy(py)
    }

    fn __deepcopy__(&self, py: Python<'_>, _memo: &Bound<'_, PyAny>) -> PyResult<Self> {
        self.copy(py)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let lp = self.current(py)?;
        Ok(format!(
            "LinearProgram(maximize={}, variables={}, constraints={})",
            py_bool(lp.goal() == Goal::Maximize),
            lp.variable_count(),
            lp.constraint_count()
        ))
    }
}

fn flow_stats<'py>(py: Python<'py>, s: &MulticommodityStats) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("rounds", s.rounds)?;
    d.set_item("exact_rounds", s.exact_rounds)?;
    d.set_item("columns", s.columns)?;
    d.set_item("rows", s.rows)?;
    d.set_item("float_pivots", s.float_pivots)?;
    d.set_item("exact_pivots", s.exact_pivots)?;
    Ok(d)
}

/// The exact result of multicommodity_flow() and its checked certificate. Immutable: the lists
/// and dicts it returns are new on every access.
#[pyclass(
    name = "MulticommodityFlowResult",
    module = "chronograph.algorithms",
    frozen
)]
pub(crate) struct PyMulticommodityFlowResult {
    objective: &'static str,
    status: &'static str,
    value: Option<Py<PyAny>>,
    routed: Py<PyTuple>,
    flows: Vec<Py<PyDict>>,
    lengths: Py<PyDict>,
    potentials: Py<PyTuple>,
    bound: Py<PyAny>,
    stats: MulticommodityStats,
}

#[pymethods]
impl PyMulticommodityFlowResult {
    /// "max_total", "max_concurrent" or "min_cost".
    #[getter]
    fn objective(&self) -> &'static str {
        self.objective
    }

    /// "optimal", or "infeasible" for a min_cost problem whose demands cannot all be routed.
    #[getter]
    fn status(&self) -> &'static str {
        self.status
    }

    /// The total flow, the concurrent fraction λ or the total cost (a Fraction); None if
    /// infeasible.
    #[getter]
    fn value(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.value.as_ref().map(|v| v.clone_ref(py))
    }

    /// Flow routed per commodity (Fractions), in input order.
    #[getter]
    fn routed<'py>(&self, py: Python<'py>) -> Bound<'py, PyList> {
        self.routed.bind(py).to_list()
    }

    /// Per commodity: {(u, v): flow} for the edges it uses, in the direction it runs.
    #[getter]
    fn flows<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(py);
        for edges in &self.flows {
            list.append(edges.bind(py).copy()?)?;
        }
        Ok(list)
    }

    /// The certificate's positive edge lengths, {(u, v): length} (u <= v if undirected).
    #[getter]
    fn lengths<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        self.lengths.bind(py).copy()
    }

    /// The certificate's potential per commodity (Fractions), in input order.
    #[getter]
    fn potentials<'py>(&self, py: Python<'py>) -> Bound<'py, PyList> {
        self.potentials.bind(py).to_list()
    }

    /// The dual bound the certificate proves; equal to value when optimal.
    #[getter]
    fn bound(&self, py: Python<'_>) -> Py<PyAny> {
        self.bound.clone_ref(py)
    }

    /// Work counters (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        flow_stats(py, &self.stats)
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

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "MulticommodityFlowResult(objective='{}', status='{}', value={})",
            self.objective,
            self.status,
            shown(py, self.value.as_ref())?
        ))
    }
}

fn flow_result(py: Python<'_>, r: &MulticommodityFlow) -> PyResult<PyMulticommodityFlowResult> {
    let f = Fractions::new(py)?;
    let flows = r
        .flows()
        .iter()
        .map(|edges| f.edges(edges).map(Bound::unbind))
        .collect::<PyResult<_>>()?;
    Ok(PyMulticommodityFlowResult {
        objective: r.objective().as_str(),
        status: r.status().as_str(),
        value: r.value().map(|v| f.one(v).map(Bound::unbind)).transpose()?,
        routed: f.tuple(r.routed())?,
        flows,
        lengths: f.edges(r.lengths())?.unbind(),
        potentials: f.tuple(r.potentials())?,
        bound: f.one(r.bound())?.unbind(),
        stats: r.stats(),
    })
}

/// Exact multicommodity flow on ``snapshot``: edge weights are capacities shared by every
/// commodity (an undirected edge's by both directions). ``commodities`` lists
/// ``(source, sink)`` or ``(source, sink, demand)`` tuples. ``objective``: "max_total" (the
/// largest total flow, each commodity at most its demand if given), "max_concurrent" (the
/// largest λ such that λ times every demand is routable at once) or "min_cost" (every demand
/// routed at the least cost, unit costs from the edge attribute ``cost``, 0 where absent).
/// Column generation on the exact LP solver; the result carries a certificate checked in
/// rational arithmetic.
#[pyfunction]
#[pyo3(signature = (snapshot, commodities, *, objective = "max_total", cost = "cost"))]
pub(crate) fn multicommodity_flow(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    commodities: &Bound<'_, PyAny>,
    objective: &str,
    cost: &str,
) -> PyResult<PyMulticommodityFlowResult> {
    let objective = match objective {
        "max_total" => FlowObjective::MaxTotal,
        "max_concurrent" => FlowObjective::MaxConcurrent,
        "min_cost" => FlowObjective::MinCost(cost.to_owned()),
        other => {
            return Err(exc::InvalidValueError::new_err((format!(
                "objective must be 'max_total', 'max_concurrent' or 'min_cost', not {}",
                quoted(other)
            ),)));
        }
    };
    let mut list = Vec::new();
    for (k, item) in iterate(commodities, "commodities")?.enumerate() {
        let item = item?;
        let tuple = item.is_instance_of::<PyTuple>() || item.is_instance_of::<PyList>();
        let len = if tuple { item.len()? } else { 0 };
        if !(len == 2 || len == 3) {
            return Err(PyTypeError::new_err(format!(
                "commodity {k} must be a (source, sink) or (source, sink, demand) tuple, got {}",
                type_name(&item)
            )));
        }
        let demand = if len == 3 {
            optional_rational(&item.get_item(2)?, &format!("commodity {k} demand"))?
        } else {
            None
        };
        list.push(Commodity::new(
            check_id(&item.get_item(0)?, "source")?,
            check_id(&item.get_item(1)?, "sink")?,
            demand,
        ));
    }
    let snap = snapshot.inner.clone();
    let result = py
        .compute(move || solve_flow(&snap, &list, objective))
        .py()?;
    flow_result(py, &result)
}

/// Exact arithmetic for tests against Python's ``int`` and ``Fraction`` (not public API):
/// ``op`` is "add", "sub", "mul", "div", "cmp", "float", "str" or "parse" on rationals, or
/// "divmod" (truncated) and "gcd" on integers.
#[pyfunction]
#[pyo3(signature = (op, a, b = None))]
pub(crate) fn _exact_arithmetic<'py>(
    py: Python<'py>,
    op: &str,
    a: &Bound<'py, PyAny>,
    b: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let f = Fractions::new(py)?;
    let second = || -> PyResult<Rational> {
        rational(
            b.ok_or_else(|| PyTypeError::new_err("missing operand b"))?,
            "b",
        )
    };
    let integer = |obj: &Bound<'py, PyAny>| -> PyResult<BigInt> {
        if obj.is_instance_of::<PyBool>() || !obj.is_instance_of::<PyInt>() {
            return Err(PyTypeError::new_err("integer operands must be ints"));
        }
        int_to_big(obj)
    };
    match op {
        "add" | "sub" | "mul" | "div" | "cmp" => {
            let (x, y) = (rational(a, "a")?, second()?);
            match op {
                "add" => f.one(&(&x + &y)),
                "sub" => f.one(&(&x - &y)),
                "mul" => f.one(&(&x * &y)),
                "div" => match x.checked_div(&y) {
                    Some(q) => f.one(&q),
                    None => Err(exc::InvalidValueError::new_err(("division by zero",))),
                },
                _ => (x.cmp(&y) as i8).into_bound_py_any(py),
            }
        }
        "float" => rational(a, "a")?.to_f64().into_bound_py_any(py),
        "str" => rational(a, "a")?.to_string().into_bound_py_any(py),
        "parse" => {
            let text: String = a.extract()?;
            f.one(&text.parse::<Rational>().py()?)
        }
        "divmod" => {
            let (x, y) = (
                integer(a)?,
                integer(b.ok_or_else(|| PyTypeError::new_err("missing b"))?)?,
            );
            let (q, r) = x
                .div_rem(&y)
                .ok_or_else(|| exc::InvalidValueError::new_err(("division by zero",)))?;
            PyTuple::new(py, [big_to_int(py, &q)?, big_to_int(py, &r)?])?.into_bound_py_any(py)
        }
        "gcd" => {
            let (x, y) = (
                integer(a)?,
                integer(b.ok_or_else(|| PyTypeError::new_err("missing b"))?)?,
            );
            big_to_int(py, &x.gcd(&y))
        }
        other => Err(exc::InvalidValueError::new_err((format!(
            "unknown operation {}",
            quoted(other)
        ),))),
    }
}

/// Adds the LP and multicommodity-flow bindings to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyLinearProgram>()?;
    m.add_class::<PyLinearProgramBasis>()?;
    m.add_class::<PyLinearProgramResult>()?;
    m.add_class::<PyMulticommodityFlowResult>()?;
    m.add_function(wrap_pyfunction!(linear_program, m)?)?;
    m.add_function(wrap_pyfunction!(multicommodity_flow, m)?)?;
    m.add_function(wrap_pyfunction!(_exact_arithmetic, m)?)?;
    Ok(())
}
