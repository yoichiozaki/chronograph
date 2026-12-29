//! What the backend keeps with a version, such as its NetworkX graph for the functions that the backend lacks.

use chronograph_core as core;
use core::algorithms::compressed_adjacency;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString};

use super::Parallel;
use super::convert::read_dict;
use crate::cancel::Objects;
use crate::{IntoPyResult, PySnapshot};

type Any<'py> = Bound<'py, PyAny>;
type Dict<'py> = Bound<'py, PyDict>;

/// The dict in which the backend keeps what it makes of a version, for as long as this object of it is there.
#[pyfunction]
fn _kept<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Dict<'py> {
    // (It is made beforehand, because then any code can run, while others wait here.)
    let empty = PyDict::new(py).unbind();
    snapshot.kept.get_or_init(|| empty).bind(py).clone()
}

/// Whether a NetworkX graph still is what ``to_networkx`` makes of a version: the same nodes, edges and attributes in
/// the same order, and of the same types. ``nodes``, ``adj`` and, if it is directed, ``pred`` are its dicts.
#[pyfunction]
#[pyo3(signature = (snapshot, nodes, adj, pred = None))]
fn _is_networkx_graph_of(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    nodes: &Dict<'_>,
    adj: &Dict<'_>,
    pred: Option<&Dict<'_>>,
) -> PyResult<bool> {
    let (version, objects) = (&snapshot.inner, Objects::default());
    let rows = compressed_adjacency(version);
    let (ids, out, inc) = (rows.ids(), rows.out_view(), rows.in_view());
    let id = |v: &u32| &*ids[*v as usize];
    let no_attrs = core::Attrs::new();
    let same = |attrs: &core::Attrs, weight: Option<u64>, data: &Any<'_>| -> PyResult<bool> {
        // The weight comes behind the attributes.
        let names = attrs.keys().map(|name| &**name);
        let Some(values) = in_order(data, names.chain(weight.map(|_| "weight")))? else {
            return Ok(false);
        };
        let mut values = values.iter();
        for (value, found) in attrs.values().zip(values.by_ref()) {
            if !is_value(value, found, &objects)? {
                return Ok(false);
            }
        }
        Ok(values.next().is_none_or(|last| {
            let last = last.cast_exact::<PyInt>();
            last.is_ok_and(|last| last.extract().ok() == weight)
        }))
    };

    let Some(data) = in_order(nodes, ids.iter().map(|id| &**id))? else {
        return Ok(false);
    };
    let attributed = if version.has_attributes() {
        version.nodes_with_attrs()
    } else {
        Vec::new()
    };
    for (v, data) in data.iter().enumerate() {
        objects.next(py)?;
        let own = attributed.get(v).map_or(&no_attrs, |own| &*own.1);
        if !same(own, None, data)? {
            return Ok(false);
        }
    }

    let parallel = version
        .is_multigraph()
        .then(|| Parallel::of(version, &rows));
    let parallel = parallel.transpose().py()?;
    let attrs = if parallel.is_none() && version.has_attributes() {
        version.edges_with_attrs()
    } else {
        Vec::new()
    };
    let attrs_of = |u: usize, v: usize| {
        let (u, v) = if version.is_directed() || u <= v {
            (u, v)
        } else {
            (v, u)
        };
        let place = attrs.binary_search_by(|(a, b, ..)| (a, b).cmp(&(&ids[u], &ids[v])));
        place.map_or(&no_attrs, |place| &*attrs[place].3)
    };
    let Some(lists) = in_order(adj, ids.iter().map(|id| &**id))? else {
        return Ok(false);
    };
    for (u, list) in lists.iter().enumerate() {
        let Some(edges) = in_order(list, out.of(u).iter().map(id))? else {
            return Ok(false);
        };
        for ((edge, k), &v) in edges.iter().zip(out.entries(u)).zip(out.of(u)) {
            objects.next(py)?;
            let v = v as usize;
            let equal = if let Some(Parallel { starts, records }) = &parallel {
                let own = &records[starts[k]..starts[k + 1]];
                let Some(data) = in_order(edge, own.iter().map(|edge| &*edge.key))? else {
                    return Ok(false);
                };
                let mut equal = true;
                for (own, data) in own.iter().zip(data) {
                    equal &= same(&own.attrs, Some(own.weight), &data)?;
                }
                equal
            } else {
                same(attrs_of(u, v), Some(rows.out_weights()[k]), edge)?
            };
            if !equal {
                return Ok(false);
            }
        }
    }
    let Some(pred) = pred else {
        return Ok(!version.is_directed());
    };
    let Some(lists) = in_order(pred, ids.iter().map(|id| &**id))? else {
        return Ok(false);
    };
    for (v, list) in lists.iter().enumerate() {
        objects.next(py)?;
        if in_order(list, inc.of(v).iter().map(id))?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The values of a dict if its keys are `keys` in this order; None for another object, too.
fn in_order<'a, 'py>(
    dict: &Any<'py>,
    keys: impl IntoIterator<Item = &'a str>,
) -> PyResult<Option<Vec<Any<'py>>>> {
    let Ok(dict) = dict.cast_exact::<PyDict>() else {
        return Ok(None);
    };
    let mut entries = Vec::new();
    read_dict(dict, &mut entries)?;
    let mut keys = keys.into_iter();
    let is_next = |(name, _): &(Any<'_>, Any<'_>)| {
        let name = name.cast_exact::<PyString>().map(|name| name.to_str());
        keys.next()
            .is_some_and(|key| matches!(name, Ok(Ok(name)) if name == key))
    };
    if !entries.iter().all(is_next) || keys.next().is_some() {
        return Ok(None);
    }
    Ok(Some(entries.into_iter().map(|entry| entry.1).collect()))
}

/// Whether an object is what Python gets for an attribute value: `1` is neither `1.0` nor `True`.
fn is_value(value: &core::Value, object: &Any<'_>, objects: &Objects) -> PyResult<bool> {
    objects.next(object.py())?;
    let each = |(value, object): (&core::Value, Any<'_>)| is_value(value, &object, objects);
    Ok(match value {
        core::Value::Null => object.is_none(),
        core::Value::Bool(x) => {
            let object = object.cast_exact::<PyBool>();
            object.is_ok_and(|object| object.is_true() == *x)
        }
        core::Value::Int(x) => {
            let object = object.cast_exact::<PyInt>();
            object.is_ok_and(|object| object.extract().is_ok_and(|y: i64| y == *x))
        }
        core::Value::Float(x) => {
            let object = object.cast_exact::<PyFloat>();
            let same = |y: f64| x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan());
            object.is_ok_and(|object| same(object.value()))
        }
        core::Value::Str(x) => {
            let object = object.cast_exact::<PyString>();
            object.is_ok_and(|object| object.to_str().is_ok_and(|y| *y == **x))
        }
        core::Value::List(items) => match object.cast_exact::<PyList>() {
            Ok(list) if list.len() == items.len() => all(items.iter().zip(list.iter()).map(each))?,
            _ => false,
        },
        core::Value::Map(map) => match in_order(object, map.keys().map(|key| &**key))? {
            Some(values) => all(map.values().zip(values).map(each))?,
            None => false,
        },
    })
}

fn all(mut answers: impl Iterator<Item = PyResult<bool>>) -> PyResult<bool> {
    // (The first `false` or the first error.)
    let end = answers.find(|answer| !matches!(answer, Ok(true)));
    end.unwrap_or(Ok(true))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(_kept, m)?)?;
    m.add_function(wrap_pyfunction!(_is_networkx_graph_of, m)?)
}
