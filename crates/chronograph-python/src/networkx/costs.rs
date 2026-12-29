//! What the edges of a graph cost.

use std::sync::OnceLock;

use chronograph_core as core;
use core::algorithms::CompressedAdjacency;
use core::algorithms::ordered::{Cost, Number, Total};
use pyo3::exceptions::PyNotImplementedError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFloat, PyInt, PyList};

use super::Lists;
use crate::cancel::Objects;
use crate::{cannot_pickle, type_name};

/// Floats represent every integer up to `2^53`.
const WHOLE_FLOATS: u64 = 1 << 53;

/// The costs of the edges of a graph for ``chronograph._networkx``: whole numbers, floats, or both, as they
/// are in Python.
#[pyclass(name = "_Costs", module = "chronograph._native", frozen)]
pub(crate) struct Costs {
    own: Own,
    /// Of parallel edges the least one.
    least: OnceLock<Column>,
    /// By place of the incoming entries.
    incoming: OnceLock<Column>,
}

enum Own {
    /// The weights of a version.
    Weights(CompressedAdjacency),
    /// By place of the (parallel) edges.
    Column(Column),
    /// By place of the outgoing entries, also for a multigraph.
    Entries(Column),
}

pub(super) enum Column {
    Unsigned(Vec<u64>),
    Signed(Vec<i64>),
    Real(Vec<f64>),
    Mixed(Vec<Number>),
    Sums(Vec<Total>),
}

#[derive(Clone, Copy)]
pub(super) enum Slice<'a> {
    Unsigned(&'a [u64]),
    Signed(&'a [i64]),
    Real(&'a [f64]),
    Mixed(&'a [Number]),
    Sums(&'a [Total]),
}

/// `$body` with the costs of a [`Slice`] as `$costs`, whatever their type is.
macro_rules! each_cost {
    ($slice:expr, $costs:ident => $body:expr) => {
        match $slice {
            $crate::networkx::costs::Slice::Unsigned($costs) => $body,
            $crate::networkx::costs::Slice::Signed($costs) => $body,
            $crate::networkx::costs::Slice::Real($costs) => $body,
            // (In these two, what is made a `Total` can be one.)
            #[allow(clippy::useless_conversion)]
            $crate::networkx::costs::Slice::Mixed($costs) => $body,
            #[allow(clippy::useless_conversion)]
            $crate::networkx::costs::Slice::Sums($costs) => $body,
        }
    };
}

/// The same for the costs of both directions, which have one type.
macro_rules! both_costs {
    ($sides:expr, ($out:ident, $inc:ident) => $body:expr) => {
        match $sides {
            (
                $crate::networkx::costs::Slice::Unsigned($out),
                $crate::networkx::costs::Slice::Unsigned($inc),
            ) => $body,
            (
                $crate::networkx::costs::Slice::Signed($out),
                $crate::networkx::costs::Slice::Signed($inc),
            ) => $body,
            (
                $crate::networkx::costs::Slice::Real($out),
                $crate::networkx::costs::Slice::Real($inc),
            ) => $body,
            #[allow(clippy::useless_conversion)]
            (
                $crate::networkx::costs::Slice::Mixed($out),
                $crate::networkx::costs::Slice::Mixed($inc),
            ) => $body,
            #[allow(clippy::useless_conversion)]
            (
                $crate::networkx::costs::Slice::Sums($out),
                $crate::networkx::costs::Slice::Sums($inc),
            ) => $body,
            _ => unreachable!("costs of both directions have one type"),
        }
    };
}

pub(super) use {both_costs, each_cost};

impl Column {
    fn slice(&self) -> Slice<'_> {
        match self {
            Column::Unsigned(costs) => Slice::Unsigned(costs),
            Column::Signed(costs) => Slice::Signed(costs),
            Column::Real(costs) => Slice::Real(costs),
            Column::Mixed(costs) => Slice::Mixed(costs),
            Column::Sums(costs) => Slice::Sums(costs),
        }
    }

    /// The costs at some places.
    fn at(costs: Slice<'_>, places: &[usize]) -> Column {
        fn pick<T: Copy>(costs: &[T], places: &[usize]) -> Vec<T> {
            places.iter().map(|&k| costs[k]).collect()
        }
        match costs {
            Slice::Unsigned(costs) => Column::Unsigned(pick(costs, places)),
            Slice::Signed(costs) => Column::Signed(pick(costs, places)),
            Slice::Real(costs) => Column::Real(pick(costs, places)),
            Slice::Mixed(costs) => Column::Mixed(pick(costs, places)),
            Slice::Sums(costs) => Column::Sums(pick(costs, places)),
        }
    }

    /// Of every group of costs the least one, and of several the first, as `min` of Python has it.
    fn least(&self, starts: &[usize]) -> Column {
        fn pick<C: Cost>(costs: &[C], starts: &[usize]) -> Vec<C> {
            let least = |group: &[C]| {
                let better = |a: C, b: C| if b.alone() < a.alone() { b } else { a };
                group.iter().copied().reduce(better)
            };
            let groups = starts.windows(2).map(|pair| &costs[pair[0]..pair[1]]);
            groups.filter_map(least).collect()
        }
        match self {
            Column::Unsigned(costs) => Column::Unsigned(pick(costs, starts)),
            Column::Signed(costs) => Column::Signed(pick(costs, starts)),
            Column::Real(costs) => Column::Real(pick(costs, starts)),
            Column::Mixed(costs) => Column::Mixed(pick(costs, starts)),
            Column::Sums(costs) => Column::Sums(pick(costs, starts)),
        }
    }
}

impl Costs {
    pub(super) fn new(column: Column) -> Costs {
        Costs {
            own: Own::Column(column),
            least: OnceLock::new(),
            incoming: OnceLock::new(),
        }
    }

    pub(super) fn of_entries(column: Column) -> Costs {
        Costs {
            own: Own::Entries(column),
            ..Costs::new(Column::Unsigned(Vec::new()))
        }
    }

    pub(super) fn of_version(rows: CompressedAdjacency) -> Costs {
        Costs {
            own: Own::Weights(rows),
            least: OnceLock::new(),
            incoming: OnceLock::new(),
        }
    }

    /// By place of the (parallel) edges.
    pub(super) fn edges(&self) -> Slice<'_> {
        match &self.own {
            Own::Weights(rows) => Slice::Unsigned(rows.out_weights()),
            Own::Column(column) | Own::Entries(column) => column.slice(),
        }
    }

    /// By place of the outgoing entries: of parallel edges the least cost.
    pub(super) fn out<'a>(&'a self, lists: &Lists) -> Slice<'a> {
        match (&self.own, lists.starts()) {
            (Own::Column(column), Some(starts)) => {
                self.least.get_or_init(|| column.least(starts)).slice()
            }
            _ => self.edges(),
        }
    }

    /// The same for the incoming entries.
    pub(super) fn inc<'a>(&'a self, lists: &Lists) -> core::Result<Slice<'a>> {
        if let Own::Weights(rows) = &self.own {
            return Ok(Slice::Unsigned(rows.in_weights()));
        }
        if !lists.directed {
            return Ok(self.out(lists));
        }
        let opposite = lists.opposite()?;
        let incoming = || Column::at(self.out(lists), opposite);
        Ok(self.incoming.get_or_init(incoming).slice())
    }

    pub(super) fn side<'a>(&'a self, lists: &Lists, reverse: bool) -> core::Result<Slice<'a>> {
        if reverse {
            self.inc(lists)
        } else {
            Ok(self.out(lists))
        }
    }
}

/// A number of Python as it was written down.
enum Written {
    Unsigned(u64),
    Negative(i64),
    Float(f64),
}

/// What a value means as a cost, or why it means nothing here.
fn written(value: &Bound<'_, PyAny>) -> Result<Written, String> {
    if value.is_exact_instance_of::<PyInt>() {
        return value
            .extract()
            .map(Written::Unsigned)
            .or_else(|_| value.extract().map(Written::Negative))
            .map_err(|_| "an integer of more than 64 bits".into());
    }
    match value.cast_exact::<PyFloat>().map(|x| x.value()) {
        Ok(x) if x.is_nan() => Err("nan".into()),
        Ok(x) => Ok(Written::Float(x)),
        Err(_) => Err(format!("a value of type {}", type_name(value))),
    }
}

/// The costs that are in a list of attributes of edges by the name `name`, and `default` where there is none.
pub(super) fn of_attributes(
    attributes: &Bound<'_, PyList>,
    name: &Bound<'_, PyAny>,
    default: &Bound<'_, PyAny>,
) -> PyResult<Costs> {
    let objects = Objects::default();
    let mut column = Vec::with_capacity(attributes.len());
    let refuse = |what| {
        let name = name.repr().map_or("?".into(), |name| name.to_string());
        PyNotImplementedError::new_err(format!("the edge attribute {name} holds {what}"))
    };
    for own in attributes.iter() {
        objects.next(attributes.py())?;
        let value = match own.cast_exact::<PyDict>() {
            Ok(own) => own.get_item(name)?,
            Err(_) => Some(own.call_method1("get", (name, default))?),
        };
        column.push(written(value.as_ref().unwrap_or(default)).map_err(refuse)?);
    }
    typed(column).map(Costs::new).map_err(refuse)
}

/// The same for the attributes of a version.
pub(super) fn of_values<'a>(
    values: impl Iterator<Item = Option<&'a core::Value>>,
    name: &str,
    default: &Bound<'_, PyAny>,
) -> PyResult<Costs> {
    let refuse =
        |what| PyNotImplementedError::new_err(format!("the edge attribute {name:?} holds {what}"));
    let mut column = Vec::with_capacity(values.size_hint().0);
    for value in values {
        column.push(match value {
            None => written(default).map_err(refuse)?,
            Some(&core::Value::Int(x)) => {
                u64::try_from(x).map_or(Written::Negative(x), Written::Unsigned)
            }
            Some(core::Value::Float(x)) if x.is_nan() => return Err(refuse("nan".into())),
            Some(&core::Value::Float(x)) => Written::Float(x),
            Some(other) => return Err(refuse(format!("{other}"))),
        });
    }
    typed(column).map(Costs::new).map_err(refuse)
}

/// The costs in the narrowest type that holds them as they are.
fn typed(column: Vec<Written>) -> Result<Column, String> {
    let (mut floats, mut negative, mut large) = (0, false, false);
    for cost in &column {
        match cost {
            Written::Unsigned(x) => large |= i64::try_from(*x).is_err(),
            Written::Negative(_) => negative = true,
            Written::Float(_) => floats += 1,
        }
    }
    if large && (negative || floats > 0) {
        return Err("integers of 64 bits beside other numbers".into());
    }
    let count = column.len();
    let column = column.into_iter();
    Ok(if floats == count && count > 0 {
        Column::Real(column.map(real).collect())
    } else if floats > 0 {
        Column::Mixed(column.map(mixed).collect())
    } else if negative {
        Column::Signed(column.map(signed).collect())
    } else {
        Column::Unsigned(column.map(unsigned).collect())
    })
}

fn real(cost: Written) -> f64 {
    match cost {
        Written::Unsigned(x) => x as f64,
        Written::Negative(x) => x as f64,
        Written::Float(x) => x,
    }
}

fn mixed(cost: Written) -> Number {
    match cost {
        Written::Float(x) => Number::Float(x),
        other => Number::Int(signed(other)),
    }
}

fn signed(cost: Written) -> i64 {
    match cost {
        Written::Unsigned(x) => x as i64,
        Written::Negative(x) => x,
        Written::Float(x) => x as i64,
    }
}

fn unsigned(cost: Written) -> u64 {
    match cost {
        Written::Unsigned(x) => x,
        Written::Negative(x) => x as u64,
        Written::Float(x) => x as u64,
    }
}

/// The weights of the entries of a graph as floats.
pub(super) enum Strengths<'a> {
    Ones,
    Whole(&'a [u64]),
    Floats(Vec<f64>),
}

impl<'a> Strengths<'a> {
    /// The costs of the entries of `lists`, 1 without any, and of parallel edges their sum. NotImplementedError
    /// for a whole number that a float does not hold as it is.
    pub(super) fn of(lists: &Lists, costs: Option<&'a Costs>) -> PyResult<Strengths<'a>> {
        let Some(costs) = costs else {
            return Ok(match lists.starts() {
                None => Strengths::Ones,
                Some(starts) => {
                    let counts = starts.windows(2).map(|pair| (pair[1] - pair[0]) as f64);
                    Strengths::Floats(counts.collect())
                }
            });
        };
        if !costs.exact() {
            return Err(PyNotImplementedError::new_err(
                "the function calculates with floats, which do not hold every weight beyond 2**53",
            ));
        }
        let floats: Vec<f64> = match (costs.edges(), lists.starts()) {
            (Slice::Unsigned(costs), None) => return Ok(Strengths::Whole(costs)),
            (costs, _) => {
                let float = |x: Total| x.as_f64();
                each_cost!(costs, costs => costs.iter().map(|c| float(c.alone().into())).collect())
            }
        };
        let sums = |starts: &[usize]| {
            let groups = starts.windows(2).map(|pair| &floats[pair[0]..pair[1]]);
            groups.map(|group| group.iter().sum()).collect()
        };
        Ok(Strengths::Floats(match lists.starts() {
            Some(starts) => sums(starts),
            None => floats,
        }))
    }

    #[inline]
    pub(super) fn at(&self, entry: usize) -> f64 {
        match self {
            Strengths::Ones => 1.0,
            Strengths::Whole(costs) => costs[entry] as f64,
            Strengths::Floats(costs) => costs[entry],
        }
    }
}

/// The weights of the entries of `lists` for a version: of parallel edges the least one, or their sum.
pub(super) fn weights(
    lists: &Lists,
    costs: Option<&Costs>,
    total: bool,
) -> PyResult<Option<Vec<u64>>> {
    let whole = |costs| match costs {
        Slice::Unsigned(costs) => Ok(costs),
        _ => Err(PyNotImplementedError::new_err(
            "the function takes whole numbers from 0 on as weights",
        )),
    };
    let sums = |costs: &dyn Fn(std::ops::Range<usize>) -> Option<u64>, starts: &[usize]| {
        let sum = starts.windows(2).map(|pair| costs(pair[0]..pair[1]));
        sum.collect::<Option<Vec<u64>>>().ok_or_else(|| {
            PyNotImplementedError::new_err(
                "the weights of parallel edges add up to more than 64 bits",
            )
        })
    };
    match (costs, lists.starts()) {
        (None, Some(starts)) if total => sums(&|own| Some(own.len() as u64), starts).map(Some),
        (None, _) => Ok(None),
        (Some(costs), Some(starts)) if total => {
            let costs = whole(costs.edges())?;
            let sum = |own| {
                let own: &[u64] = &costs[own];
                own.iter().try_fold(0u64, |sum, &x| sum.checked_add(x))
            };
            sums(&sum, starts).map(Some)
        }
        (Some(costs), _) => Ok(Some(whole(costs.out(lists))?.to_vec())),
    }
}

#[pymethods]
impl Costs {
    /// "unsigned", "signed", "float" or "mixed".
    #[getter]
    fn kind(&self) -> &'static str {
        match self.edges() {
            Slice::Unsigned(_) => "unsigned",
            Slice::Signed(_) => "signed",
            Slice::Real(_) => "float",
            Slice::Mixed(_) | Slice::Sums(_) => "mixed",
        }
    }

    /// Whether an edge costs less than 0.
    #[getter]
    fn negative(&self) -> bool {
        each_cost!(self.edges(), costs => core::algorithms::ordered::has_negative(costs))
    }

    /// Whether an edge costs 0.
    #[getter]
    fn zero(&self) -> bool {
        let nothing = |x: Total| x == Total::default();
        each_cost!(self.edges(), costs => costs.iter().any(|c| nothing(c.alone().into())))
    }

    /// Whether a float holds every cost as it is.
    #[getter]
    fn exact(&self) -> bool {
        let fits = |x: Total| match x {
            Total::Int(x) => x.unsigned_abs() <= u128::from(WHOLE_FLOATS),
            Total::Float(_) => true,
        };
        each_cost!(self.edges(), costs => costs.iter().all(|c| fits(c.alone().into())))
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }
}
