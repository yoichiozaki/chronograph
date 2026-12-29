//! Reading the graphs of NetworkX, and the parallel edges of versions.

use std::cell::RefCell;
use std::sync::OnceLock;

use chronograph_core as core;
use core::algorithms::CompressedAdjacency;
use core::algorithms::ordered::{NeighborLists, Neighbors};
use pyo3::exceptions::PyNotImplementedError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use super::{Lists, Parallel, Sides};
use crate::IntoPyResult;
use crate::cancel::{Objects, entries};

type Any<'py> = Bound<'py, PyAny>;

/// The lists of a NetworkX graph, and by place of its (parallel) edges their attributes and keys.
pub(super) type Read<'py> = (
    Lists,
    Option<Bound<'py, PyList>>,
    Option<Bound<'py, PyList>>,
);

/// Reads the adjacency `adj` of a NetworkX graph and, if it is directed, its `pred`. `nodes` lists the nodes,
/// and `places` says where each is there. With `data`, the attributes of the edges are kept.
pub(super) fn networkx<'py>(
    nodes: &Bound<'py, PyList>,
    places: &Bound<'py, PyDict>,
    adj: &Any<'py>,
    pred: Option<&Any<'py>>,
    multigraph: bool,
    data: bool,
) -> PyResult<Read<'py>> {
    let py = nodes.py();
    let mut edges = Edges {
        starts: vec![0],
        keys: Vec::new(),
        data: data.then(Vec::new),
    };
    let mut pairs = Vec::new();
    let out = lists(nodes.len(), places, adj, |attributes| {
        if multigraph {
            read(attributes, &mut pairs)?;
            for (key, attributes) in pairs.drain(..) {
                edges.keys.push(key);
                edges.data.extend_one(attributes);
            }
            edges.starts.push(edges.keys.len());
        } else {
            edges.data.extend_one(attributes.clone());
        }
        Ok(())
    })?;
    let inc = pred.map(|pred| lists(nodes.len(), places, pred, |_| Ok(())));
    let list = |items: Vec<Any<'py>>| PyList::new(py, items);
    let lists = Lists {
        directed: inc.is_some(),
        multigraph,
        labels: Some(nodes.clone().unbind()),
        sides: Sides::Networkx {
            out,
            inc: inc.transpose()?,
        },
        parallel: multigraph.then(|| Parallel {
            starts: std::mem::take(&mut edges.starts),
            records: Vec::new(),
        }),
        opposite: OnceLock::new(),
        loops: OnceLock::new(),
        spread: OnceLock::new(),
    };
    check_ends(&lists, &edges)?;
    let keys = multigraph.then(|| list(edges.keys)).transpose()?;
    Ok((lists, edges.data.map(list).transpose()?, keys))
}

/// Refuses an undirected graph in which an edge is not the same at both ends. In the view of a directed graph
/// without its directions, two edges between two nodes become one with the attributes of the one or the other.
fn check_ends(lists: &Lists, edges: &Edges<'_>) -> PyResult<()> {
    if lists.directed {
        return Ok(());
    }
    let opposite = lists.opposite();
    let opposite = opposite.map_err(|_| refuse("lists an edge at only one of its ends"))?;
    for (k, &other) in opposite.iter().enumerate().filter(|&(k, &other)| k < other) {
        let (own, other) = (lists.slots(k), lists.slots(other));
        let same = own.len() == other.len()
            && own.zip(other).all(|(a, b)| {
                let data = edges.data.as_ref();
                data.is_none_or(|data| data[a].is(&data[b]))
                    && (!lists.multigraph || edges.keys[a].is(&edges.keys[b]))
            });
        if !same {
            return Err(refuse("has an edge that differs at its two ends"));
        }
    }
    Ok(())
}

/// What is known of (parallel) edges, by place.
struct Edges<'py> {
    starts: Vec<usize>,
    keys: Vec<Any<'py>>,
    data: Option<Vec<Any<'py>>>,
}

trait ExtendOne<T> {
    fn extend_one(&mut self, item: T);
}

impl<T> ExtendOne<T> for Option<Vec<T>> {
    fn extend_one(&mut self, item: T) {
        if let Some(items) = self {
            items.push(item);
        }
    }
}

/// The neighbor lists in a mapping of nodes to mappings of neighbors. `edge` gets what each neighbor is mapped to.
fn lists<'py>(
    count: usize,
    places: &Bound<'py, PyDict>,
    adjacency: &Any<'py>,
    mut edge: impl FnMut(&Any<'py>) -> PyResult<()>,
) -> PyResult<NeighborLists> {
    let objects = Objects::default();
    let place = |node: &Any<'py>| -> PyResult<u32> {
        match places.get_item(node)? {
            Some(place) => place.extract(),
            None => Err(refuse("names a neighbor that is none of its nodes")),
        }
    };
    let mut rows: Vec<Option<Any<'py>>> = vec![None; count];
    let mut pairs = Vec::new();
    read(adjacency, &mut pairs)?;
    for (node, row) in pairs.drain(..) {
        objects.next(places.py())?;
        if let Some(own) = rows.get_mut(place(&node)? as usize) {
            *own = Some(row);
        }
    }
    let mut offsets = Vec::with_capacity(count + 1);
    offsets.push(0);
    let mut targets = Vec::new();
    for row in rows {
        let row = row.ok_or_else(|| refuse("has no adjacency for one of its nodes"))?;
        read(&row, &mut pairs)?;
        for (node, attributes) in pairs.drain(..) {
            objects.next(places.py())?;
            targets.push(place(&node)?);
            edge(&attributes)?;
        }
        offsets.push(targets.len());
    }
    NeighborLists::new(offsets, targets).py()
}

/// The entries of a mapping as they are now: Python code that runs in between cannot change what follows.
fn read<'py>(mapping: &Any<'py>, pairs: &mut Vec<(Any<'py>, Any<'py>)>) -> PyResult<()> {
    pairs.clear();
    if let Ok(dict) = mapping.cast_exact::<PyDict>() {
        return read_dict(dict, pairs);
    }
    let entries = entries(mapping)?.ok_or_else(|| refuse("holds something else than mappings"))?;
    for entry in entries {
        pairs.push(entry?);
    }
    Ok(())
}

/// Adds the entries of a dict to `pairs`. No other thread changes it meanwhile.
pub(super) fn read_dict<'py>(
    dict: &Bound<'py, PyDict>,
    pairs: &mut Vec<(Any<'py>, Any<'py>)>,
) -> PyResult<()> {
    pairs.reserve(dict.len());
    let pairs = RefCell::new(pairs);
    dict.locked_for_each(|key, value| {
        pairs.borrow_mut().push((key, value));
        Ok(())
    })
}

fn refuse(what: &str) -> PyErr {
    PyNotImplementedError::new_err(format!("the graph {what}"))
}

impl Parallel {
    /// The parallel edges of a version, for which `rows` has the pairs of nodes.
    pub(super) fn of(
        version: &core::Snapshot,
        rows: &CompressedAdjacency,
    ) -> core::Result<Parallel> {
        let g = rows.out_view();
        let edges = version.parallel_edges()?;
        // Those of a pair come together, and the pairs in the order of the entries: of an undirected
        // graph, of those that lead to a node that does not come before.
        let mut groups = Vec::with_capacity(g.entry_count());
        let mut at = 0;
        for group in edges.chunk_by(|a, b| (&a.u, &a.v) == (&b.u, &b.v)) {
            groups.push(at..at + group.len());
            at += group.len();
        }
        let mut groups = groups.into_iter();
        let mut of_entry = vec![0..0; g.entry_count()];
        let opposite = if version.is_directed() {
            None
        } else {
            Some(g.opposites(g)?)
        };
        for u in 0..g.node_count() {
            for (&v, k) in g.of(u).iter().zip(g.entries(u)) {
                if let Some(opposite) = &opposite
                    && (v as usize) < u
                {
                    of_entry[k] = of_entry[opposite[k]].clone();
                } else {
                    of_entry[k] = groups.next().unwrap_or(0..0);
                }
            }
        }
        let mut starts = Vec::with_capacity(of_entry.len() + 1);
        let mut records = Vec::with_capacity(edges.len());
        for own in of_entry {
            starts.push(records.len());
            records.extend_from_slice(&edges[own]);
        }
        starts.push(records.len());
        Ok(Parallel { starts, records })
    }
}

/// The edges of a graph in the order of NetworkX as places among the entries of its lists: all of a directed
/// one, and of an undirected one those that lead to a node that does not come before.
pub(super) fn edges(g: Neighbors<'_>, directed: bool) -> Vec<(u32, u32, usize)> {
    let mut edges = Vec::with_capacity(g.entry_count());
    for u in 0..g.node_count() {
        let entries = g.of(u).iter().zip(g.entries(u));
        let own = entries.filter(|&(&v, _)| directed || v as usize >= u);
        edges.extend(own.map(|(&v, k)| (u as u32, v, k)));
    }
    edges
}
