//! Bindings of exact linear programming and multicommodity flows (``linear_program``,
//! ``LinearProgram`` and ``multicommodity_flow`` in ``chronograph.algorithms``). Numbers cross as
//! Python ``int``, ``float`` (converted exactly) and ``fractions.Fraction`` on input and as
//! ``Fraction`` on output; integers of any size travel as bytes, so no digit limit applies.

use std::collections::HashMap;
use std::fmt::{self, Display};
use std::sync::{Arc, Mutex, MutexGuard};

use chronograph_core::algorithms::{
    Commodity, FlowObjective, FlowOptions, FlowParts, MulticommodityFlow, MulticommodityStats,
    RationalEdge, multicommodity_flow_from, multicommodity_flow_with as solve_flow,
};
use chronograph_core::lp::{
    Goal, LinearProgram, LpBasis, LpNode, LpOptions, LpParts, LpSolution, LpStats, LpStatus,
    LpUnfinished, Relation,
};
use chronograph_core::{BigInt, Rational};
use pyo3::IntoPyObjectExt;
use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::sync::{MutexExt, PyOnceLock};
use pyo3::types::{PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyMapping, PyString, PyTuple};

use crate::attrs::entries_of;
use crate::cancel::{Compute, Objects, sequence};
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
/// value) or a ``fractions.Fraction`` (any object with such a ``numerator`` and ``denominator``). ``what``
/// is written for an error only, because there can be millions of numbers.
fn rational(obj: &Bound<'_, PyAny>, what: impl Display) -> PyResult<Rational> {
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

fn optional_rational(obj: &Bound<'_, PyAny>, what: impl Display) -> PyResult<Option<Rational>> {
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

/// A variable or a constraint as a caller gives it. A name means something only for one program, so it
/// is looked up where the program at hand cannot change any more.
enum Key {
    Position(usize),
    Name(String),
}

impl Key {
    fn read(
        obj: &Bound<'_, PyAny>,
        what: impl Display,
        position: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<usize>,
    ) -> PyResult<Self> {
        if obj.is_instance_of::<PyString>() {
            return check_id(obj, what).map(Key::Name);
        }
        if obj.is_instance_of::<PyBool>() || !arg::is_index(obj)? {
            return Err(PyTypeError::new_err(format!(
                "{what} must be an int or a str, not {}",
                type_name(obj)
            )));
        }
        position(obj).map(Key::Position)
    }

    /// The position of the variable that this is in `lp`; `place` stands before the message.
    fn variable(&self, lp: &LinearProgram, place: &str) -> PyResult<usize> {
        let found = match self {
            Key::Position(j) => Some(*j).filter(|j| *j < lp.variable_count()),
            Key::Name(name) => lp.variable_named(name),
        };
        found.ok_or_else(|| self.unknown(&format!("{place}unknown variable"), lp.variable_count()))
    }

    /// The position of the constraint that this is in `lp`.
    fn constraint(&self, lp: &LinearProgram) -> PyResult<usize> {
        let found = match self {
            Key::Position(i) => Some(*i).filter(|i| *i < lp.constraint_count()),
            Key::Name(name) => lp.constraint_named(name),
        };
        found.ok_or_else(|| self.unknown("unknown constraint", lp.constraint_count()))
    }

    fn unknown(&self, what: &str, there: usize) -> PyErr {
        exc::InvalidValueError::new_err((match self {
            Key::Position(i) => format!("{what} {i} (there are {there})"),
            Key::Name(name) => format!("{what} {}", quoted(name)),
        },))
    }
}

/// How an error writes a variable: by its name, or else by its position.
struct Shown<'a>(usize, Option<&'a str>);

impl Display for Shown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.1 {
            Some(name) => f.write_str(&quoted(name)),
            None => write!(f, "{}", self.0),
        }
    }
}

fn variable_key(obj: &Bound<'_, PyAny>) -> PyResult<Key> {
    Key::read(obj, "variable", arg::variable)
}

fn constraint_key(obj: &Bound<'_, PyAny>) -> PyResult<Key> {
    Key::read(obj, "constraint", arg::constraint)
}

fn optional_name(obj: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if obj.is_none() {
        Ok(None)
    } else {
        check_id(obj, "name").map(Some)
    }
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

/// The numbers of a result in its pickle: per number the sign, and the numerator and the denominator as
/// bytes after their length. Python would write the digits of a ``Fraction``, and refuses to write or
/// read very many.
fn numbers_to_bytes<'a>(
    py: Python<'_>,
    values: impl IntoIterator<Item = &'a Rational>,
) -> Bound<'_, PyBytes> {
    let mut out = Vec::new();
    for value in values {
        let (negative, numerator) = value.numer().to_le_bytes();
        let (_, denominator) = value.denom().to_le_bytes();
        out.push(u8::from(negative));
        for part in [numerator, denominator] {
            out.extend((part.len() as u64).to_le_bytes());
            out.extend(part);
        }
    }
    PyBytes::new(py, &out)
}

fn numbers_from_bytes(mut data: &[u8]) -> PyResult<Vec<Rational>> {
    fn split<'a>(data: &mut &'a [u8], len: usize) -> PyResult<&'a [u8]> {
        data.split_off(..len).ok_or_else(damaged)
    }
    let mut out = Vec::new();
    while !data.is_empty() {
        let negative = split(&mut data, 1)?[0] != 0;
        let mut part = |negative| {
            let len = split(&mut data, 8)?.try_into().map_err(|_| damaged())?;
            let len = usize::try_from(u64::from_le_bytes(len)).map_err(|_| damaged())?;
            Ok::<_, PyErr>(BigInt::from_le_bytes(negative, split(&mut data, len)?))
        };
        out.push(Rational::new(part(negative)?, part(false)?).py()?);
    }
    Ok(out)
}

fn damaged() -> PyErr {
    exc::InvalidValueError::new_err(("this is not a saved result",))
}

/// The number of a result that can be missing.
fn number_from_bytes(data: &[u8]) -> PyResult<Option<Rational>> {
    let mut numbers = numbers_from_bytes(data)?;
    if numbers.len() > 1 {
        return Err(damaged());
    }
    Ok(numbers.pop())
}

fn status_from_str(status: &str) -> PyResult<LpStatus> {
    [LpStatus::Optimal, LpStatus::Infeasible, LpStatus::Unbounded]
        .into_iter()
        .find(|s| s.as_str() == status)
        .ok_or_else(damaged)
}

/// A counter of `stats`, 0 if it is from a version that did not have it.
fn counter(stats: &Bound<'_, PyDict>, name: &str) -> PyResult<u64> {
    stats.get_item(name)?.map_or(Ok(0), |n| n.extract())
}

/// Edges with their numbers in a pickle.
type SavedEdges<'py> = (Vec<(String, String)>, Bound<'py, PyBytes>);

fn edges_to_saved<'py>(py: Python<'py>, edges: &[RationalEdge]) -> SavedEdges<'py> {
    let names = edges.iter().map(|(u, v, _)| (u.to_string(), v.to_string()));
    let numbers = numbers_to_bytes(py, edges.iter().map(|(_, _, x)| x));
    (names.collect(), numbers)
}

fn edges_from_saved((names, numbers): SavedEdges<'_>) -> PyResult<Vec<RationalEdge>> {
    let numbers = numbers_from_bytes(numbers.as_bytes())?;
    if numbers.len() != names.len() {
        return Err(damaged());
    }
    let edges = names.into_iter().zip(numbers);
    Ok(edges.map(|((u, v), x)| (u.into(), v.into(), x)).collect())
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
    sequence(obj, &format!("{what} must be a sequence"))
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
    what: impl Display,
) -> PyResult<(Option<Rational>, Option<Rational>)> {
    let pair = obj.is_instance_of::<PyTuple>() || obj.is_instance_of::<PyList>();
    if !pair || obj.len()? != 2 {
        return Err(PyTypeError::new_err(format!(
            "{what} must be a (lower, upper) pair, got {}",
            type_name(obj)
        )));
    }
    Ok((
        optional_rational(&obj.get_item(0)?, format_args!("{what} lower bound"))?,
        optional_rational(&obj.get_item(1)?, format_args!("{what} upper bound"))?,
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
    d.set_item("refinements", s.refinements)?;
    d.set_item("exact_solves", s.exact_solves)?;
    d.set_item("nodes", s.nodes)?;
    Ok(d)
}

/// The arguments of the ``ConvergenceError`` of an integer program: message, limit, the objective and
/// the values of the best answer so far, and the bound.
pub(crate) struct Unfinished(pub(crate) String, pub(crate) Box<LpUnfinished>);

impl<'py> IntoPyObject<'py> for Unfinished {
    type Target = PyTuple;
    type Output = Bound<'py, PyTuple>;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> PyResult<Self::Output> {
        let (f, so_far) = (Fractions::new(py)?, self.1);
        let (objective, values) = so_far.best.unzip();
        let values = values.map(|values| f.tuple(&values)).transpose()?;
        let best = (f.optional(objective.as_ref())?, values);
        let bound = f.optional(so_far.bound.as_ref())?;
        (self.0, so_far.limit, best.0, best.1, bound).into_pyobject(py)
    }
}

/// The nodes of a tree in a pickle: the kind, the variable and the children of a branch or the
/// constraints of the multipliers, and the numbers (the place of a branch, or a bound and the
/// multipliers).
type SavedTree<'py> = Vec<(String, Vec<usize>, Bound<'py, PyBytes>)>;

fn tree_to_saved<'py>(py: Python<'py>, tree: &[LpNode]) -> SavedTree<'py> {
    let node = |node: &LpNode| match node {
        LpNode::Branch {
            variable,
            at,
            children: [low, high],
        } => {
            let at = Rational::from_integer(at.clone());
            let places = vec![*variable, *low, *high];
            ("branch".into(), places, numbers_to_bytes(py, [&at]))
        }
        LpNode::Bound { bound, duals } => {
            let numbers = [bound].into_iter().chain(duals.iter().map(|(_, y)| y));
            let places = duals.iter().map(|(i, _)| *i).collect();
            ("bound".into(), places, numbers_to_bytes(py, numbers))
        }
        LpNode::Infeasible { duals } => {
            let places = duals.iter().map(|(i, _)| *i).collect();
            let numbers = numbers_to_bytes(py, duals.iter().map(|(_, y)| y));
            ("infeasible".into(), places, numbers)
        }
    };
    tree.iter().map(node).collect()
}

fn tree_from_saved(tree: SavedTree<'_>) -> PyResult<Vec<LpNode>> {
    let node = |(kind, places, numbers): (String, Vec<usize>, Bound<'_, PyBytes>)| {
        let mut numbers = numbers_from_bytes(numbers.as_bytes())?;
        if kind == "branch" {
            return match (&places[..], &numbers[..]) {
                (&[variable, low, high], [at]) if at.is_integer() => Ok(LpNode::Branch {
                    variable,
                    at: at.numer().clone(),
                    children: [low, high],
                }),
                _ => Err(damaged()),
            };
        }
        let bound = match &*kind {
            "bound" if !numbers.is_empty() => Some(numbers.remove(0)),
            "infeasible" => None,
            _ => return Err(damaged()),
        };
        if places.len() != numbers.len() {
            return Err(damaged());
        }
        let duals = places.into_iter().zip(numbers).collect();
        Ok(match bound {
            Some(bound) => LpNode::Bound { bound, duals },
            None => LpNode::Infeasible { duals },
        })
    };
    tree.into_iter().map(node).collect()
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

/// The names of the variables and of the constraints, None for what has none.
type SavedNames = (Vec<Option<String>>, Vec<Option<String>>);

/// What a result knows of its program: the program as it was solved, or the names in it if the result
/// was saved.
enum Source {
    Program(Arc<LinearProgram>),
    Names(SavedNames),
}

impl Source {
    fn variable_name(&self, j: usize) -> Option<&str> {
        match self {
            Source::Program(lp) => lp.variable_name(j),
            Source::Names((variables, _)) => variables.get(j)?.as_deref(),
        }
    }

    fn constraint_name(&self, i: usize) -> Option<&str> {
        match self {
            Source::Program(lp) => lp.constraint_name(i),
            Source::Names((_, constraints)) => constraints.get(i)?.as_deref(),
        }
    }

    fn saved(&self) -> SavedNames {
        match self {
            Source::Program(lp) => (variable_names(lp), constraint_names(lp)),
            Source::Names(names) => names.clone(),
        }
    }
}

fn variable_names(lp: &LinearProgram) -> Vec<Option<String>> {
    let name = |j| lp.variable_name(j).map(str::to_owned);
    (0..lp.variable_count()).map(name).collect()
}

fn constraint_names(lp: &LinearProgram) -> Vec<Option<String>> {
    let name = |i| lp.constraint_name(i).map(str::to_owned);
    (0..lp.constraint_count()).map(name).collect()
}

/// The entries of `values` that have a name, by name.
fn named<'a, 'py>(
    values: Bound<'py, PyList>,
    name: impl Fn(usize) -> Option<&'a str>,
) -> PyResult<Bound<'py, PyDict>> {
    let py = values.py();
    let (d, objects) = (PyDict::new(py), Objects::default());
    for (i, value) in values.iter().enumerate() {
        objects.next(py)?;
        if let Some(name) = name(i) {
            d.set_item(name, value)?;
        }
    }
    Ok(d)
}

/// The two ends of a range, None where there is none.
type Ends<'py> = (Option<Bound<'py, PyAny>>, Option<Bound<'py, PyAny>>);

impl PyLinearProgramResult {
    /// The program to compute ranges with: `program`, or else the one that was solved.
    fn program(
        &self,
        py: Python<'_>,
        program: Option<PyRef<'_, PyLinearProgram>>,
    ) -> PyResult<Arc<LinearProgram>> {
        match (program, &self.source) {
            (Some(program), _) => program.current(py),
            (None, Source::Program(lp)) => Ok(Arc::clone(lp)),
            (None, Source::Names(_)) => Err(exc::InvalidValueError::new_err((
                "a saved result does not hold its program: give it as program",
            ))),
        }
    }
}

/// The exact result of linear_program() and LinearProgram.solve() and its checked certificate.
/// Immutable and picklable: the lists it returns are new on every access.
#[pyclass(
    name = "LinearProgramResult",
    module = "chronograph.algorithms",
    frozen
)]
pub(crate) struct PyLinearProgramResult {
    solution: LpSolution,
    source: Source,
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
    /// infeasible, empty if unbounded or if the program has integer variables: then ``tree`` has them.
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
    /// again after a change. For a program with integer variables that of its relaxation, which leaves
    /// out that they are integers.
    #[getter]
    fn basis<'py>(&self, py: Python<'py>) -> Bound<'py, PyLinearProgramBasis> {
        self.basis.bind(py).clone()
    }

    /// Work counters (a new dict on every access).
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        lp_stats(py, &self.solution.stats())
    }

    /// The proof of the answer to a program with integer variables, None for one without them and for an
    /// unbounded one: a list of nodes, new on every access. The first one stands for all points. A node
    /// ``{"kind": "branch", "variable": j, "at": k, "children": [a, b]}`` divides its points into those
    /// with ``x[j] <= k``, the node ``a``, and those with ``x[j] >= k + 1``, the node ``b``. A leaf is
    /// ``{"kind": "bound", "bound": z, "duals": {i: y}}``, where no point is better than ``z``, or
    /// ``{"kind": "infeasible", "duals": {i: y}}``, where there is none; ``duals`` has the multipliers
    /// that show it, by the position of the constraint, without those that are zero.
    #[getter]
    fn tree<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        let Some(tree) = self.solution.tree() else {
            return Ok(None);
        };
        let (f, list, objects) = (Fractions::new(py)?, PyList::empty(py), Objects::default());
        let multipliers = |duals: &[(usize, Rational)]| {
            let d = PyDict::new(py);
            for (i, y) in duals {
                objects.next(py)?;
                d.set_item(i, f.one(y)?)?;
            }
            Ok::<_, PyErr>(d)
        };
        for node in tree {
            objects.next(py)?;
            let d = PyDict::new(py);
            match node {
                LpNode::Branch {
                    variable,
                    at,
                    children,
                } => {
                    d.set_item("kind", "branch")?;
                    d.set_item("variable", variable)?;
                    d.set_item("at", big_to_int(py, at)?)?;
                    d.set_item("children", PyList::new(py, children)?)?;
                }
                LpNode::Bound { bound, duals } => {
                    d.set_item("kind", "bound")?;
                    d.set_item("bound", f.one(bound)?)?;
                    d.set_item("duals", multipliers(duals)?)?;
                }
                LpNode::Infeasible { duals } => {
                    d.set_item("kind", "infeasible")?;
                    d.set_item("duals", multipliers(duals)?)?;
                }
            }
            list.append(d)?;
        }
        Ok(Some(list))
    }

    /// Whether this is the answer of ``program``, which may be another one than was solved: True, or an
    /// InvalidValueError that names the first condition of its certificate that fails. The check is in
    /// rational arithmetic and needs no solver. A result that fails for a changed program can still have
    /// the right value: then only its certificate does not prove that.
    fn verify(&self, py: Python<'_>, program: PyRef<'_, PyLinearProgram>) -> PyResult<bool> {
        let lp = program.current(py)?;
        let solution = &self.solution;
        py.compute(|| solution.verify(&lp)).py()?;
        Ok(true)
    }

    /// The values by name: a dict with ``x``, ``duals``, ``reduced_costs`` and ``ray``, each a dict from
    /// the names of the variables, or for ``duals`` of the constraints, to what the list of the same name
    /// has at their positions. What has no name is left out, and a dict is empty where its list is.
    fn by_name<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let variable = |j| self.source.variable_name(j);
        let d = PyDict::new(py);
        d.set_item("x", named(self.x(py)?, variable)?)?;
        let constraint = |i| self.source.constraint_name(i);
        d.set_item("duals", named(self.duals(py)?, constraint)?)?;
        d.set_item("reduced_costs", named(self.reduced_costs(py)?, variable)?)?;
        d.set_item("ray", named(self.ray(py)?, variable)?)?;
        Ok(d)
    }

    /// The lowest and the highest right-hand side of ``constraint`` for which the basis of this result
    /// stays optimal, None where there is no end. In between, the duals stay as they are, so the
    /// objective moves by the dual of the constraint for each unit. Every other number of the program
    /// keeps its value. The range belongs to the basis: where several are optimal, another one can have
    /// another range, and that of a degenerate basis can be a single point. Computed on every call.
    /// ``program`` is the one that the result is for, by default as it was when it was solved; a result
    /// that was saved needs it. An InvalidValueError if the result is not optimal, or its basis not for
    /// ``program``, and for a program with integer variables, whose optimum belongs to no basis.
    #[pyo3(signature = (constraint, program = None))]
    fn rhs_range<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = constraint_key)] constraint: Key,
        program: Option<PyRef<'_, PyLinearProgram>>,
    ) -> PyResult<Ends<'py>> {
        let lp = self.program(py, program)?;
        let i = constraint.constraint(&lp)?;
        let solution = &self.solution;
        let (lower, upper) = py.compute(|| solution.rhs_range(&lp, i)).py()?;
        let f = Fractions::new(py)?;
        Ok((f.optional(lower.as_ref())?, f.optional(upper.as_ref())?))
    }

    /// The lowest and the highest cost of ``variable`` for which the basis of this result stays optimal,
    /// None where there is no end. In between, ``x`` stays as it is, so the objective moves by the value
    /// of the variable for each unit. Otherwise like ``rhs_range``.
    #[pyo3(signature = (variable, program = None))]
    fn cost_range<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = variable_key)] variable: Key,
        program: Option<PyRef<'_, PyLinearProgram>>,
    ) -> PyResult<Ends<'py>> {
        let lp = self.program(py, program)?;
        let j = variable.variable(&lp, "")?;
        let solution = &self.solution;
        let (lower, upper) = py.compute(|| solution.cost_range(&lp, j)).py()?;
        let f = Fractions::new(py)?;
        Ok((f.optional(lower.as_ref())?, f.optional(upper.as_ref())?))
    }

    #[allow(clippy::type_complexity)]
    fn __reduce__<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<(
        Bound<'py, PyAny>,
        (
            &'static str,
            Bound<'py, PyBytes>,
            [Bound<'py, PyBytes>; 4],
            Bound<'py, PyLinearProgramBasis>,
            Bound<'py, PyDict>,
            SavedNames,
            Option<SavedTree<'py>>,
        ),
    )> {
        let restore = py
            .import("chronograph._native")?
            .getattr("_linear_program_result")?;
        let s = &self.solution;
        let vectors = [s.values(), s.duals(), s.reduced_costs(), s.ray()];
        let saved = (
            s.status().as_str(),
            numbers_to_bytes(py, s.objective()),
            vectors.map(|v| numbers_to_bytes(py, v)),
            self.basis(py),
            self.stats(py)?,
            self.source.saved(),
            s.tree().map(|tree| tree_to_saved(py, tree)),
        );
        Ok((restore, saved))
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

fn lp_result(
    py: Python<'_>,
    solution: LpSolution,
    source: Source,
) -> PyResult<PyLinearProgramResult> {
    let objective = Fractions::new(py)?.optional(solution.objective())?;
    let inner = solution.basis().clone();
    Ok(PyLinearProgramResult {
        objective: objective.map(Bound::unbind),
        basis: Py::new(py, PyLinearProgramBasis { inner })?,
        solution,
        source,
        x: Converted::new(),
        duals: Converted::new(),
        reduced_costs: Converted::new(),
        ray: Converted::new(),
    })
}

/// A LinearProgramResult from its pickle (not public API). Version 0.5 wrote no names
/// and had no integer variables.
#[pyfunction]
#[pyo3(signature = (status, objective, vectors, basis, stats, names = None, tree = None))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn _linear_program_result(
    py: Python<'_>,
    status: &str,
    objective: &[u8],
    vectors: [Bound<'_, PyBytes>; 4],
    basis: PyRef<'_, PyLinearProgramBasis>,
    stats: &Bound<'_, PyDict>,
    names: Option<SavedNames>,
    tree: Option<SavedTree<'_>>,
) -> PyResult<PyLinearProgramResult> {
    let [values, duals, reduced_costs, ray] = vectors.map(|v| numbers_from_bytes(v.as_bytes()));
    let parts = LpParts {
        status: status_from_str(status)?,
        objective: number_from_bytes(objective)?,
        values: values?,
        duals: duals?,
        reduced_costs: reduced_costs?,
        ray: ray?,
        basis: basis.inner.clone(),
        stats: LpStats {
            float_pivots: counter(stats, "float_pivots")?,
            exact_pivots: counter(stats, "exact_pivots")?,
            bland_pivots: counter(stats, "bland_pivots")?,
            factorizations: counter(stats, "factorizations")?,
            basis_repairs: counter(stats, "basis_repairs")?,
            refinements: counter(stats, "refinements")?,
            exact_solves: counter(stats, "exact_solves")?,
            nodes: counter(stats, "nodes")?,
        },
        tree: tree.map(tree_from_saved).transpose()?,
    };
    let solution = LpSolution::from_parts(parts).py()?;
    lp_result(py, solution, Source::Names(names.unwrap_or_default()))
}

/// A variable as a key of a mapping, where a number that no variable can have is an unknown one.
fn key_of_mapping(key: &Bound<'_, PyAny>, place: impl Display) -> PyResult<Key> {
    Key::read(key, format_args!("{place}: a variable"), |key| {
        let index = arg::index(key)?;
        index.extract().map_err(|_| {
            // Not every int has a decimal form: Python limits the digits.
            let shown = index
                .extract::<i64>()
                .map_or_else(|_| "index beyond 64 bits".to_owned(), |k| k.to_string());
            exc::InvalidValueError::new_err((format!("{place}: unknown variable {shown}"),))
        })
    })
}

/// The coefficients of constraint `i`: a sequence with one entry per variable, whose length comes with
/// them for [`check_length`], or a mapping from positions or names to values.
#[allow(clippy::type_complexity)]
fn read_coefficients(
    coefs: &Bound<'_, PyAny>,
    i: usize,
) -> PyResult<(Vec<(Key, Rational)>, Option<usize>)> {
    let mut read: Vec<(Key, Rational)> = Vec::new();
    if coefs.cast::<PyMapping>().is_ok() {
        let objects = Objects::default();
        let mut entries = entries_of(coefs, "sparse coefficients must be a mapping")?;
        while let Some(entry) = objects.read(coefs.py(), &mut entries)? {
            let (key, value) = entry?;
            let key = key_of_mapping(&key, format_args!("constraint {i}"))?;
            read.push((
                key,
                rational(&value, format_args!("constraint {i} coefficient"))?,
            ));
        }
        return Ok((read, None));
    }
    let mut len = 0;
    for v in iterate(coefs, &format!("constraint {i} coefficients"))? {
        let a = rational(&v?, format_args!("constraint {i} coefficient"))?;
        if !a.is_zero() {
            read.push((Key::Position(len), a));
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

/// The variables of constraint `i` in the program that gets it.
fn positions(
    lp: &LinearProgram,
    i: usize,
    entries: Vec<(Key, Rational)>,
) -> PyResult<Vec<(usize, Rational)>> {
    let place = format!("constraint {i}: ");
    entries
        .into_iter()
        .map(|(key, a)| Ok((key.variable(lp, &place)?, a)))
        .collect()
}

fn add_constraint(
    lp: &mut LinearProgram,
    name: Option<&str>,
    (entries, len): (Vec<(Key, Rational)>, Option<usize>),
    relation: Relation,
    rhs: Rational,
) -> PyResult<usize> {
    let i = lp.constraint_count();
    check_length(len, i, lp.variable_count())?;
    let entries = positions(lp, i, entries)?;
    match name {
        Some(name) => lp.add_named_constraint(name, entries, relation, rhs),
        None => lp.add_constraint(entries, relation, rhs),
    }
    .py()
}

fn add_variable(
    lp: &mut LinearProgram,
    name: Option<&str>,
    cost: Rational,
    (lower, upper): Pair,
) -> PyResult<usize> {
    match name {
        Some(name) => lp.add_named_variable(name, cost, lower, upper),
        None => lp.add_variable(cost, lower, upper),
    }
    .py()
}

/// Calls `each` with the items of the sequence `obj`, or with the values of a mapping and their names.
fn with_names<'py>(
    obj: &Bound<'py, PyAny>,
    what: &str,
    mut each: impl FnMut(Option<String>, Bound<'py, PyAny>) -> PyResult<()>,
) -> PyResult<()> {
    if obj.cast::<PyMapping>().is_err() {
        return iterate(obj, what)?.try_for_each(|item| each(None, item?));
    }
    let objects = Objects::default();
    let mut entries = entries_of(obj, "names must be the keys of a mapping")?;
    while let Some(entry) = objects.read(obj.py(), &mut entries)? {
        let (name, value) = entry?;
        each(
            Some(check_id(&name, format_args!("a name in {what}"))?),
            value,
        )?;
    }
    Ok(())
}

type Pair = (Option<Rational>, Option<Rational>);

/// The bounds of the variables with these names: those of `bounds`, and else `(0, None)`.
fn read_bounds(bounds: Option<&Bound<'_, PyAny>>, names: &[Option<String>]) -> PyResult<Vec<Pair>> {
    let n = names.len();
    let default = (Some(Rational::zero()), None);
    let Some(bounds) = bounds.filter(|b| !b.is_none()) else {
        return Ok(vec![default; n]);
    };
    if is_pair_of_numbers(bounds)? {
        return Ok(vec![bound_pair(bounds, "bounds")?; n]);
    }
    if bounds.cast::<PyMapping>().is_err() {
        let pairs: Vec<_> = iterate(bounds, "bounds")?
            .enumerate()
            .map(|(j, p)| bound_pair(&p?, format_args!("bounds[{j}]")))
            .collect::<PyResult<_>>()?;
        if pairs.len() != n {
            return Err(exc::InvalidValueError::new_err((format!(
                "bounds must give one pair per variable ({n}), got {}",
                pairs.len()
            ),)));
        }
        return Ok(pairs);
    }
    let positions: HashMap<&str, usize> = names
        .iter()
        .enumerate()
        .filter_map(|(j, name)| Some((name.as_deref()?, j)))
        .collect();
    let mut pairs: Vec<Option<Pair>> = vec![None; n];
    let objects = Objects::default();
    let mut entries = entries_of(bounds, "bounds must be a mapping")?;
    while let Some(entry) = objects.read(bounds.py(), &mut entries)? {
        let (key, pair) = entry?;
        let key = key_of_mapping(&key, "bounds")?;
        let j = match &key {
            Key::Position(j) => Some(*j),
            Key::Name(name) => positions.get(&**name).copied(),
        };
        let shown = match &key {
            Key::Position(j) => Shown(*j, None),
            Key::Name(name) => Shown(0, Some(name)),
        };
        let pair = bound_pair(&pair, format_args!("bounds[{shown}]"))?;
        let place = j.and_then(|j| pairs.get_mut(j));
        let place = place.ok_or_else(|| key.unknown("bounds: unknown variable", n))?;
        if place.replace(pair).is_some() {
            return Err(exc::InvalidValueError::new_err((format!(
                "bounds: variable {shown} appears more than once"
            ),)));
        }
    }
    let pairs = pairs.into_iter();
    Ok(pairs
        .map(|pair| pair.unwrap_or_else(|| default.clone()))
        .collect())
}

/// The program that the arguments of ``linear_program`` and ``LinearProgram`` describe.
fn read_program(
    objective: &Bound<'_, PyAny>,
    constraints: Option<&Bound<'_, PyAny>>,
    bounds: Option<&Bound<'_, PyAny>>,
    integers: Option<&Bound<'_, PyAny>>,
    maximize: bool,
) -> PyResult<LinearProgram> {
    let (mut names, mut costs) = (Vec::new(), Vec::new());
    with_names(objective, "objective", |name, c| {
        let shown = Shown(names.len(), name.as_deref());
        costs.push(rational(&c, format_args!("objective[{shown}]"))?);
        names.push(name);
        Ok(())
    })?;
    let pairs = read_bounds(bounds, &names)?;
    let mut lp = LinearProgram::new(if maximize {
        Goal::Maximize
    } else {
        Goal::Minimize
    });
    for ((name, cost), pair) in names.iter().zip(costs).zip(pairs) {
        add_variable(&mut lp, name.as_deref(), cost, pair)?;
    }
    if let Some(integers) = integers.filter(|v| !v.is_none()) {
        for variable in iterate(integers, "integers")? {
            let j = key_of_mapping(&variable?, "integers")?.variable(&lp, "integers: ")?;
            lp.set_integer(j, true).py()?;
        }
    }
    let Some(constraints) = constraints.filter(|c| !c.is_none()) else {
        return Ok(lp);
    };
    with_names(constraints, "constraints", |name, row| {
        let i = lp.constraint_count();
        let triple = row.is_instance_of::<PyTuple>() || row.is_instance_of::<PyList>();
        if !triple || row.len()? != 3 {
            return Err(PyTypeError::new_err(format!(
                "constraint {i} must be a (coefficients, relation, rhs) triple, got {}",
                type_name(&row)
            )));
        }
        let coefficients = read_coefficients(&row.get_item(0)?, i)?;
        check_length(coefficients.1, i, lp.variable_count())?;
        let relation = read_relation(&row.get_item(1)?, i)?;
        let rhs = rational(
            &row.get_item(2)?,
            format_args!("constraint {i} right-hand side"),
        )?;
        add_constraint(&mut lp, name.as_deref(), coefficients, relation, rhs).map(drop)
    })?;
    Ok(lp)
}

/// Solves `lp`, from `basis` if there is one, with the interpreter detached.
fn solve(
    py: Python<'_>,
    lp: Arc<LinearProgram>,
    basis: Option<PyRef<'_, PyLinearProgramBasis>>,
    float_guidance: bool,
    max_pivots: Option<u32>,
    max_nodes: Option<u32>,
) -> PyResult<PyLinearProgramResult> {
    let options = LpOptions::new()
        .with_float_guidance(float_guidance)
        .with_max_pivots(max_pivots)
        .with_max_nodes(max_nodes);
    let basis = basis.map(|b| b.inner.clone());
    let solution = py
        .compute(|| match basis {
            Some(basis) => lp.solve_from(&basis, options),
            None => lp.solve_with(options),
        })
        .py()?;
    lp_result(py, solution, Source::Program(lp))
}

/// Solves a linear program exactly and returns its answer with a certificate checked in
/// rational arithmetic: minimize (or with ``maximize=True`` maximize) ``objective · x``
/// subject to ``constraints``, each a ``(coefficients, relation, rhs)`` triple whose
/// coefficients are a sequence with one entry per variable or a mapping ``{index: value}`` and
/// whose relation is "<=", "==" or ">=", and to ``bounds``: one ``(lower, upper)`` pair for
/// every variable or a list of pairs (None for no bound; default ``(0, None)``, as in SciPy's
/// ``linprog``). Variables and constraints get names if ``objective`` is a mapping
/// ``{name: cost}`` and ``constraints`` one from names to triples. Coefficients can then have names as
/// their keys, and ``bounds`` can be a mapping from names or positions to pairs, with the default for
/// the others; the result has its values by name (``by_name``). Numbers are ints, finite floats (taken exactly) or Fractions. ``basis``, the
/// basis of the result of a similar program, is where the solver starts; use a LinearProgram to
/// solve one program again and again. A solve that needs more than ``max_pivots`` pivots of the
/// simplex method is a ConvergenceError (None: no limit).
///
/// ``integers`` lists the variables, by position or name, that have to be integers. The search divides
/// the points into parts and solves the program of each (branch and bound); ``tree`` of the result is
/// its proof. That can take very long: ``max_nodes`` limits the number of the parts, and ``max_pivots``
/// the pivots of all of them. The ConvergenceError then has the best answer so far and the bound that is
/// proved (``best_objective``, ``best_x`` and ``bound``).
#[pyfunction]
#[pyo3(signature = (objective, constraints = None, *, bounds = None, integers = None, maximize = false, float_guidance = true, basis = None, max_pivots = None, max_nodes = None))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn linear_program(
    py: Python<'_>,
    objective: &Bound<'_, PyAny>,
    constraints: Option<&Bound<'_, PyAny>>,
    bounds: Option<&Bound<'_, PyAny>>,
    integers: Option<&Bound<'_, PyAny>>,
    maximize: bool,
    float_guidance: bool,
    basis: Option<PyRef<'_, PyLinearProgramBasis>>,
    #[pyo3(from_py_with = arg::max_pivots)] max_pivots: Option<u32>,
    #[pyo3(from_py_with = arg::max_nodes)] max_nodes: Option<u32>,
) -> PyResult<PyLinearProgramResult> {
    let lp = read_program(objective, constraints, bounds, integers, maximize)?;
    let lp = Arc::new(lp);
    solve(py, lp, basis, float_guidance, max_pivots, max_nodes)
}

/// A linear program to change and solve again: the arguments are those of ``linear_program``, which
/// solves a program once. ``set_cost``, ``set_bounds`` and ``set_rhs`` change numbers of it,
/// ``set_integer`` which variables have to be integers,
/// ``add_variable`` and ``add_constraint`` extend it, and ``solve`` solves it as it is then, from the
/// basis of an earlier result if one is given, which usually takes a few pivots after a small change.
/// Variables and constraints are numbered from 0 in the order in which they were given. Those that have
/// a name can be given by it instead, wherever a variable or a constraint is asked for. Calls on one
/// program from several threads are serialized; a solve works on the program as it was when it was called.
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

#[pymethods]
impl PyLinearProgram {
    #[new]
    #[pyo3(signature = (objective, constraints = None, *, bounds = None, integers = None, maximize = false))]
    fn new(
        objective: &Bound<'_, PyAny>,
        constraints: Option<&Bound<'_, PyAny>>,
        bounds: Option<&Bound<'_, PyAny>>,
        integers: Option<&Bound<'_, PyAny>>,
        maximize: bool,
    ) -> PyResult<Self> {
        let lp = read_program(objective, constraints, bounds, integers, maximize)?;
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

    /// The names of the variables by position, None for one without a name.
    #[getter]
    fn variable_names(&self, py: Python<'_>) -> PyResult<Vec<Option<String>>> {
        Ok(variable_names(&*self.current(py)?))
    }

    /// The names of the constraints by position, None for one without a name.
    #[getter]
    fn constraint_names(&self, py: Python<'_>) -> PyResult<Vec<Option<String>>> {
        Ok(constraint_names(&*self.current(py)?))
    }

    /// The objective coefficient of a variable.
    fn cost<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = variable_key)] variable: Key,
    ) -> PyResult<Bound<'py, PyAny>> {
        let lp = self.current(py)?;
        let j = variable.variable(&lp, "")?;
        Fractions::new(py)?.one(lp.cost(j))
    }

    /// The bounds ``(lower, upper)`` of a variable, None for no bound.
    #[allow(clippy::type_complexity)]
    fn bounds<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = variable_key)] variable: Key,
    ) -> PyResult<(Option<Bound<'py, PyAny>>, Option<Bound<'py, PyAny>>)> {
        let lp = self.current(py)?;
        let (lower, upper) = lp.bounds(variable.variable(&lp, "")?);
        let f = Fractions::new(py)?;
        Ok((f.optional(lower)?, f.optional(upper)?))
    }

    /// Whether a variable has to be an integer.
    fn is_integer(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = variable_key)] variable: Key,
    ) -> PyResult<bool> {
        let lp = self.current(py)?;
        Ok(lp.is_integer(variable.variable(&lp, "")?))
    }

    /// A constraint as ``(coefficients, relation, rhs)``, with the coefficients that are not zero by
    /// the position of the variable.
    #[allow(clippy::type_complexity)]
    fn constraint<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = constraint_key)] constraint: Key,
    ) -> PyResult<(Bound<'py, PyDict>, &'static str, Bound<'py, PyAny>)> {
        let lp = self.current(py)?;
        let (coefs, relation, rhs) = lp.constraint(constraint.constraint(&lp)?);
        let f = Fractions::new(py)?;
        let (row, objects) = (PyDict::new(py), Objects::default());
        for (j, a) in coefs {
            objects.next(py)?;
            row.set_item(j, f.one(a)?)?;
        }
        Ok((row, relation.as_str(), f.one(rhs)?))
    }

    /// Adds a variable with the objective coefficient ``cost`` and the bounds ``lower`` and ``upper``
    /// (None for no bound); returns its position. ``name`` stands for this variable from then on; one
    /// that another variable has is an InvalidValueError. With ``integer=True`` it has to be an integer.
    #[pyo3(
        signature = (cost, lower = Some(Rational::zero()), upper = None, name = None, integer = false),
        text_signature = "($self, cost, lower=0, upper=None, name=None, integer=False)"
    )]
    fn add_variable(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = cost)] cost: Rational,
        #[pyo3(from_py_with = lower_bound)] lower: Option<Rational>,
        #[pyo3(from_py_with = upper_bound)] upper: Option<Rational>,
        #[pyo3(from_py_with = optional_name)] name: Option<String>,
        integer: bool,
    ) -> PyResult<usize> {
        self.change(py, |lp| {
            let j = add_variable(lp, name.as_deref(), cost, (lower, upper))?;
            lp.set_integer(j, integer).py()?;
            Ok(j)
        })
    }

    /// Adds the constraint ``coefficients · x  relation  rhs``, given as in the list of constraints of
    /// ``linear_program``; returns its position. ``name`` stands for this constraint from then on; one
    /// that another constraint has is an InvalidValueError.
    #[pyo3(signature = (coefficients, relation, rhs, name = None))]
    fn add_constraint(
        &self,
        py: Python<'_>,
        coefficients: &Bound<'_, PyAny>,
        relation: &Bound<'_, PyAny>,
        rhs: &Bound<'_, PyAny>,
        #[pyo3(from_py_with = optional_name)] name: Option<String>,
    ) -> PyResult<usize> {
        let i = self.constraint_count(py)?;
        let coefficients = read_coefficients(coefficients, i)?;
        let relation = read_relation(relation, i)?;
        let rhs = right_hand_side(rhs)?;
        // The numbers came from Python code, and the program can have grown meanwhile.
        self.change(py, |lp| {
            add_constraint(lp, name.as_deref(), coefficients, relation, rhs)
        })
    }

    /// Changes the objective coefficient of a variable.
    fn set_cost(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = variable_key)] variable: Key,
        #[pyo3(from_py_with = cost)] cost: Rational,
    ) -> PyResult<()> {
        self.change(py, |lp| {
            let at = variable.variable(lp, "")?;
            lp.set_cost(at, cost).py()
        })
    }

    /// Changes both bounds of a variable (None for no bound).
    fn set_bounds(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = variable_key)] variable: Key,
        #[pyo3(from_py_with = lower_bound)] lower: Option<Rational>,
        #[pyo3(from_py_with = upper_bound)] upper: Option<Rational>,
    ) -> PyResult<()> {
        self.change(py, |lp| {
            let at = variable.variable(lp, "")?;
            lp.set_bounds(at, lower, upper).py()
        })
    }

    /// Changes whether a variable has to be an integer.
    fn set_integer(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = variable_key)] variable: Key,
        integer: bool,
    ) -> PyResult<()> {
        self.change(py, |lp| {
            let at = variable.variable(lp, "")?;
            lp.set_integer(at, integer).py()
        })
    }

    /// Changes the right-hand side of a constraint.
    fn set_rhs(
        &self,
        py: Python<'_>,
        #[pyo3(from_py_with = constraint_key)] constraint: Key,
        #[pyo3(from_py_with = right_hand_side)] rhs: Rational,
    ) -> PyResult<()> {
        self.change(py, |lp| {
            let at = constraint.constraint(lp)?;
            lp.set_rhs(at, rhs).py()
        })
    }

    /// Solves the program as it is now, exactly; the result is that of ``linear_program``. ``basis``,
    /// the basis of an earlier result, is where the solver starts: the nearer it is to an optimal one,
    /// the fewer pivots it takes. It may be from before variables and constraints were added, and
    /// parts of it that do not fit are repaired; one with more variables or constraints than the
    /// program has is an InvalidValueError. The status and the optimal value never depend on it; where
    /// several solutions are optimal, ``x`` and the duals can. A solve that needs more than
    /// ``max_pivots`` pivots is a ConvergenceError (None: no limit), and so is one of a program with
    /// integer variables that needs more than ``max_nodes`` parts.
    #[pyo3(signature = (*, basis = None, float_guidance = true, max_pivots = None, max_nodes = None))]
    fn solve(
        &self,
        py: Python<'_>,
        basis: Option<PyRef<'_, PyLinearProgramBasis>>,
        float_guidance: bool,
        #[pyo3(from_py_with = arg::max_pivots)] max_pivots: Option<u32>,
        #[pyo3(from_py_with = arg::max_nodes)] max_nodes: Option<u32>,
    ) -> PyResult<PyLinearProgramResult> {
        let lp = self.current(py)?;
        solve(py, lp, basis, float_guidance, max_pivots, max_nodes)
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
    d.set_item("start_columns", s.start_columns)?;
    d.set_item("rows", s.rows)?;
    d.set_item("float_pivots", s.float_pivots)?;
    d.set_item("exact_pivots", s.exact_pivots)?;
    d.set_item("refinements", s.refinements)?;
    d.set_item("exact_solves", s.exact_solves)?;
    Ok(d)
}

/// The exact result of multicommodity_flow() and its checked certificate. Immutable and picklable: the
/// lists and dicts it returns are new on every access.
#[pyclass(
    name = "MulticommodityFlowResult",
    module = "chronograph.algorithms",
    frozen
)]
pub(crate) struct PyMulticommodityFlowResult {
    inner: MulticommodityFlow,
    value: Option<Py<PyAny>>,
    routed: Py<PyTuple>,
    flows: Vec<Py<PyDict>>,
    lengths: Py<PyDict>,
    potentials: Py<PyTuple>,
    bound: Py<PyAny>,
}

#[pymethods]
impl PyMulticommodityFlowResult {
    /// "max_total", "max_concurrent" or "min_cost".
    #[getter]
    fn objective(&self) -> &'static str {
        self.inner.objective().as_str()
    }

    /// "optimal", or "infeasible" for a min_cost problem whose demands cannot all be routed.
    #[getter]
    fn status(&self) -> &'static str {
        self.inner.status().as_str()
    }

    /// The total flow, the concurrent fraction λ or the total cost (a Fraction); None if
    /// infeasible.
    #[getter]
    fn value(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.value.as_ref().map(|v| v.clone_ref(py))
    }

    /// Flow routed per commodity (Fractions), in input order. For "max_concurrent" at least ``value``
    /// times its demand: a commodity can get more where that costs the others nothing.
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
        flow_stats(py, &self.inner.stats())
    }

    /// Whether this is the answer for ``commodities`` on ``snapshot``, which may be another version than
    /// was solved: True, or an InvalidValueError that names the first condition that fails. The flows
    /// come first, so an error about a potential, a length or the bound means that they are possible
    /// there but not proved to be the best. The check is in rational arithmetic and needs no solver. A
    /// source or sink that the version does not have is a NodeNotFoundError.
    fn verify(
        &self,
        py: Python<'_>,
        snapshot: PyRef<'_, PySnapshot>,
        commodities: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let list = read_commodities(commodities)?;
        let snap = snapshot.inner.clone();
        let flow = &self.inner;
        py.compute(move || flow.verify(&snap, &list)).py()?;
        Ok(true)
    }

    #[allow(clippy::type_complexity)]
    fn __reduce__<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<(
        Bound<'py, PyAny>,
        (
            (&'static str, Option<&str>),
            &'static str,
            [Bound<'py, PyBytes>; 4],
            Vec<SavedEdges<'py>>,
            SavedEdges<'py>,
            Bound<'py, PyDict>,
        ),
    )> {
        let restore = py
            .import("chronograph._native")?
            .getattr("_multicommodity_flow_result")?;
        let f = &self.inner;
        let cost = match f.objective() {
            FlowObjective::MinCost(attribute) => Some(attribute.as_str()),
            _ => None,
        };
        let numbers = [
            numbers_to_bytes(py, f.value()),
            numbers_to_bytes(py, f.routed()),
            numbers_to_bytes(py, f.potentials()),
            numbers_to_bytes(py, [f.bound()]),
        ];
        let flows = f.flows().iter().map(|edges| edges_to_saved(py, edges));
        let saved = (
            (f.objective().as_str(), cost),
            f.status().as_str(),
            numbers,
            flows.collect(),
            edges_to_saved(py, f.lengths()),
            self.stats(py)?,
        );
        Ok((restore, saved))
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
            self.objective(),
            self.status(),
            shown(py, self.value.as_ref())?
        ))
    }
}

fn flow_result(py: Python<'_>, r: MulticommodityFlow) -> PyResult<PyMulticommodityFlowResult> {
    let f = Fractions::new(py)?;
    let flows = r
        .flows()
        .iter()
        .map(|edges| f.edges(edges).map(Bound::unbind))
        .collect::<PyResult<_>>()?;
    Ok(PyMulticommodityFlowResult {
        value: r.value().map(|v| f.one(v).map(Bound::unbind)).transpose()?,
        routed: f.tuple(r.routed())?,
        flows,
        lengths: f.edges(r.lengths())?.unbind(),
        potentials: f.tuple(r.potentials())?,
        bound: f.one(r.bound())?.unbind(),
        inner: r,
    })
}

/// A MulticommodityFlowResult from its pickle (not public API).
#[pyfunction]
pub(crate) fn _multicommodity_flow_result(
    py: Python<'_>,
    objective: (String, Option<String>),
    status: &str,
    numbers: [Bound<'_, PyBytes>; 4],
    flows: Vec<SavedEdges<'_>>,
    lengths: SavedEdges<'_>,
    stats: &Bound<'_, PyDict>,
) -> PyResult<PyMulticommodityFlowResult> {
    let [value, routed, potentials, bound] = &numbers;
    let parts = FlowParts {
        objective: flow_objective(&objective.0, objective.1.as_deref().unwrap_or_default())?,
        status: status_from_str(status)?,
        value: number_from_bytes(value.as_bytes())?,
        routed: numbers_from_bytes(routed.as_bytes())?,
        flows: flows
            .into_iter()
            .map(edges_from_saved)
            .collect::<PyResult<_>>()?,
        lengths: edges_from_saved(lengths)?,
        potentials: numbers_from_bytes(potentials.as_bytes())?,
        bound: number_from_bytes(bound.as_bytes())?.ok_or_else(damaged)?,
        stats: MulticommodityStats {
            rounds: counter(stats, "rounds")?,
            exact_rounds: counter(stats, "exact_rounds")?,
            columns: counter(stats, "columns")?,
            start_columns: counter(stats, "start_columns")?,
            rows: counter(stats, "rows")?,
            float_pivots: counter(stats, "float_pivots")?,
            exact_pivots: counter(stats, "exact_pivots")?,
            refinements: counter(stats, "refinements")?,
            exact_solves: counter(stats, "exact_solves")?,
        },
    };
    flow_result(py, MulticommodityFlow::from_parts(parts))
}

fn flow_objective(objective: &str, cost: &str) -> PyResult<FlowObjective> {
    match objective {
        "max_total" => Ok(FlowObjective::MaxTotal),
        "max_concurrent" => Ok(FlowObjective::MaxConcurrent),
        "min_cost" => Ok(FlowObjective::MinCost(cost.to_owned())),
        other => Err(exc::InvalidValueError::new_err((format!(
            "objective must be 'max_total', 'max_concurrent' or 'min_cost', not {}",
            quoted(other)
        ),))),
    }
}

fn read_commodities(commodities: &Bound<'_, PyAny>) -> PyResult<Vec<Commodity>> {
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
            optional_rational(&item.get_item(2)?, format_args!("commodity {k} demand"))?
        } else {
            None
        };
        list.push(Commodity::new(
            check_id(&item.get_item(0)?, "source")?,
            check_id(&item.get_item(1)?, "sink")?,
            demand,
        ));
    }
    Ok(list)
}

/// Exact multicommodity flow on ``snapshot``: edge weights are capacities shared by every
/// commodity (an undirected edge's by both directions). ``commodities`` lists
/// ``(source, sink)`` or ``(source, sink, demand)`` tuples. ``objective``: "max_total" (the
/// largest total flow, each commodity at most its demand if given), "max_concurrent" (the
/// largest λ such that λ times every demand is routable at once) or "min_cost" (every demand
/// routed at the least cost, unit costs from the edge attribute ``cost``, 0 where absent).
/// Column generation on the exact LP solver; the result carries a certificate checked in
/// rational arithmetic. A call that needs more than ``max_pivots`` pivots of the simplex method, all
/// rounds together, is a ConvergenceError (None: no limit). ``start``, the result for a similar
/// problem, such as the version before a road was closed, is where the search starts: with the paths of
/// its flows that ``snapshot`` still has. One that does not fit costs time only. The status and the
/// value never depend on it; where several flows are optimal, which one comes out can.
#[pyfunction]
#[pyo3(signature = (snapshot, commodities, *, objective = "max_total", cost = "cost", max_pivots = None, start = None))]
pub(crate) fn multicommodity_flow(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    commodities: &Bound<'_, PyAny>,
    objective: &str,
    cost: &str,
    #[pyo3(from_py_with = arg::max_pivots)] max_pivots: Option<u32>,
    start: Option<PyRef<'_, PyMulticommodityFlowResult>>,
) -> PyResult<PyMulticommodityFlowResult> {
    let objective = flow_objective(objective, cost)?;
    let list = read_commodities(commodities)?;
    let options = FlowOptions::new().with_max_pivots(max_pivots);
    let snap = snapshot.inner.clone();
    let start = start.as_ref().map(|start| &start.inner);
    let result = py
        .compute(move || match start {
            Some(start) => multicommodity_flow_from(&snap, &list, objective, start, options),
            None => solve_flow(&snap, &list, objective, options),
        })
        .py()?;
    flow_result(py, result)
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
    m.add_function(wrap_pyfunction!(_linear_program_result, m)?)?;
    m.add_function(wrap_pyfunction!(_multicommodity_flow_result, m)?)?;
    m.add_function(wrap_pyfunction!(_exact_arithmetic, m)?)?;
    Ok(())
}
