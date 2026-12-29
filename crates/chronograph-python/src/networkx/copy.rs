//! The NetworkX graph that a version keeps for the functions of NetworkX that the backend lacks.

use std::sync::{Arc, PoisonError};

use chronograph_core as core;
use core::algorithms::compressed_adjacency;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};

use super::Parallel;
use super::convert::read_dict;
use crate::attrs::attrs_to_dict;
use crate::cancel::Objects;
use crate::{IntoPyResult, PySnapshot};

type Dict<'py> = Bound<'py, PyDict>;

/// The object that ``_keep_networkx_graph`` has kept for a version, None if there is none.
#[pyfunction]
fn _kept_networkx_graph(py: Python<'_>, snapshot: PyRef<'_, PySnapshot>) -> Option<Py<PyAny>> {
    let kept = snapshot.inner.attachment().lock();
    let kept = kept.unwrap_or_else(PoisonError::into_inner);
    let graph = kept.as_ref()?.downcast_ref::<Py<PyAny>>()?;
    Some(graph.clone_ref(py))
}

/// Keeps an object for a version until the version is gone.
#[pyfunction]
fn _keep_networkx_graph(snapshot: PyRef<'_, PySnapshot>, graph: Py<PyAny>) {
    let kept = snapshot.inner.attachment().lock();
    let before = kept
        .unwrap_or_else(PoisonError::into_inner)
        .replace(Arc::new(graph));
    // Only now, when the lock is free: the end of an object can run any code.
    drop(before);
}

/// Whether a NetworkX graph still is what ``to_networkx`` makes of a version: the same nodes, edges and attributes
/// in the same order. ``nodes``, ``adj`` and, if it is directed, ``pred`` are its dicts.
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
    let no_attrs = core::Attrs::new();
    let same = |weight: Option<u64>, attrs: &core::Attrs, data: &Bound<'_, PyAny>| {
        let expected = attrs_to_dict(py, attrs)?;
        if let Some(weight) = weight {
            expected.set_item(intern!(py, "weight"), weight)?;
        }
        expected.eq(data)
    };

    let Some(data) = in_order(nodes, ids.iter())? else {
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
        if !same(None, own, data)? {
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
    let Some(lists) = in_order(adj, ids.iter())? else {
        return Ok(false);
    };
    for (u, list) in lists.iter().enumerate() {
        let neighbors = out.of(u).iter().map(|&v| &ids[v as usize]);
        let Some(edges) = in_order_of(list, neighbors)? else {
            return Ok(false);
        };
        for ((edge, k), &v) in edges.iter().zip(out.entries(u)).zip(out.of(u)) {
            objects.next(py)?;
            let v = v as usize;
            let equal = if let Some(Parallel { starts, records }) = &parallel {
                let own = &records[starts[k]..starts[k + 1]];
                let Some(data) = in_order_of(edge, own.iter().map(|edge| &edge.key))? else {
                    return Ok(false);
                };
                let mut equal = true;
                for (own, data) in own.iter().zip(data) {
                    equal &= same(Some(own.weight), &own.attrs, &data)?;
                }
                equal
            } else {
                same(Some(rows.out_weights()[k]), attrs_of(u, v), edge)?
            };
            if !equal {
                return Ok(false);
            }
        }
    }
    let Some(pred) = pred else {
        return Ok(!version.is_directed());
    };
    let Some(lists) = in_order(pred, ids.iter())? else {
        return Ok(false);
    };
    for (v, list) in lists.iter().enumerate() {
        objects.next(py)?;
        let neighbors = inc.of(v).iter().map(|&u| &ids[u as usize]);
        if in_order_of(list, neighbors)?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// [`in_order`] for an object that is one of its dicts.
fn in_order_of<'a, 'py>(
    dict: &Bound<'py, PyAny>,
    keys: impl ExactSizeIterator<Item = &'a Arc<str>>,
) -> PyResult<Option<Vec<Bound<'py, PyAny>>>> {
    match dict.cast_exact::<PyDict>() {
        Ok(dict) => in_order(dict, keys),
        Err(_) => Ok(None),
    }
}

/// The values of a dict if its keys are `keys` in this order.
fn in_order<'a, 'py>(
    dict: &Dict<'py>,
    keys: impl ExactSizeIterator<Item = &'a Arc<str>>,
) -> PyResult<Option<Vec<Bound<'py, PyAny>>>> {
    let mut entries = Vec::new();
    read_dict(dict, &mut entries)?;
    if entries.len() != keys.len() {
        return Ok(None);
    }
    for ((name, _), key) in entries.iter().zip(keys) {
        match name.cast_exact::<PyString>().map(|name| name.to_str()) {
            Ok(Ok(name)) if *name == **key => {}
            _ => return Ok(None),
        }
    }
    Ok(Some(entries.into_iter().map(|entry| entry.1).collect()))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(_kept_networkx_graph, m)?)?;
    m.add_function(wrap_pyfunction!(_keep_networkx_graph, m)?)?;
    m.add_function(wrap_pyfunction!(_is_networkx_graph_of, m)?)
}
