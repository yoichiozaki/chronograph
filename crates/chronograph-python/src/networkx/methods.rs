//! The methods of [`Lists`].

use std::sync::{Arc, OnceLock};

use chronograph_core as core;
use core::algorithms::compressed_adjacency;
use core::algorithms::ordered::{
    self as ordered, Along, BfsLabel, Counted, DfsLabel, Distances, NO_NODE, NeighborLists,
    Predecessors, Relaxed, Rounds, ShortestPaths, Surfer, Total, to_snapshot,
};
use pyo3::exceptions::PyNotImplementedError;
use pyo3::gc::{PyTraverseError, PyVisit};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFloat, PyList, PySet, PyString, PyTuple};

use super::convert::{self, Read};
use super::costs::{self, Attribute, Column, Costs, Slice, Strengths, both_costs, each_cost};
use super::edges::Goal;
use super::{Lists, Names, Parallel, Sides, number};
use crate::cancel::{Compute, program};
use crate::{IntoPyResult, PySnapshot, arg, cannot_pickle, type_name};

type Any<'py> = Bound<'py, PyAny>;
type Dict<'py> = Bound<'py, PyDict>;
type List<'py> = Bound<'py, PyList>;

/// A number of Python that is compared with sums of costs: NotImplementedError for another object.
pub(super) fn total(value: &Any<'_>) -> PyResult<Total> {
    if let Ok(x) = value.cast::<PyFloat>() {
        return Ok(Total::Float(x.value()));
    }
    // (This takes what stands for an int, too, such as the integers of NumPy.)
    if arg::is_index(value)?
        && let Ok(x) = arg::index(value)?.extract()
    {
        return Ok(Total::Int(x));
    }
    Err(PyNotImplementedError::new_err(format!(
        "a distance must be an int of at most 128 bits or a float, not {}",
        type_name(value)
    )))
}

/// A limit in the type of the sums that are compared with it: the greatest value that is not beyond it.
trait Limit: Sized {
    fn limit(limit: Total) -> Option<Self>;
}

impl Limit for i128 {
    fn limit(limit: Total) -> Option<i128> {
        match limit {
            Total::Int(x) => Some(x),
            Total::Float(x) if x.is_nan() => None,
            // (A float beyond all integers becomes the last one.)
            Total::Float(x) => Some(x.floor() as i128),
        }
    }
}

impl Limit for f64 {
    fn limit(limit: Total) -> Option<f64> {
        match limit {
            Total::Float(x) if x.is_nan() => None,
            Total::Float(x) => Some(x),
            Total::Int(x) => {
                let near = x as f64;
                let beyond = Total::Float(near) > Total::Int(x);
                Some(if beyond { near.next_down() } else { near })
            }
        }
    }
}

impl Limit for Total {
    fn limit(limit: Total) -> Option<Total> {
        (limit.partial_cmp(&limit).is_some()).then_some(limit)
    }
}

/// Distances and predecessors without the type of the costs.
fn plain<S: Into<Total>>(found: Distances<S>) -> Distances<Total> {
    let totals = found.distances.into_iter().map(Into::into);
    // NetworkX begins with the integer 0, whatever the costs are.
    let distances = found.previous.iter().zip(totals);
    let distances = distances.map(|(&v, x)| if v == NO_NODE { Total::Int(0) } else { x });
    Distances {
        distances: distances.collect(),
        nodes: found.nodes,
        previous: found.previous,
    }
}

impl<'py> Names<'_, 'py> {
    /// The path to every node, in the order of `nodes`, where `previous` has the place of the one before it, or none.
    /// With `reverse`, the paths from the nodes.
    fn paths(&self, nodes: &[u32], previous: &[u32], reverse: bool) -> PyResult<Dict<'py>> {
        let dict = PyDict::new(self.py);
        let mut made: Vec<List<'py>> = Vec::with_capacity(nodes.len());
        for (&v, &before) in nodes.iter().zip(previous) {
            let name = self.one(v)?;
            let own = PyList::new(self.py, [&name])?;
            let path = match made.get(before as usize) {
                None => own,
                Some(before) => {
                    let (a, b) = if reverse {
                        (&own, before)
                    } else {
                        (before, &own)
                    };
                    a.as_sequence().concat(b.as_sequence())?.cast_into()?
                }
            };
            made.push(path.clone());
            dict.set_item(name, path)?;
        }
        Ok(dict)
    }

    /// A dict of nodes and all of their predecessors.
    fn predecessors(&self, found: &Predecessors) -> PyResult<Dict<'py>> {
        let nodes = found.nodes.iter().copied().zip(0..);
        self.dict(nodes, |names, place| {
            names.list(&found.of(place).collect::<Vec<_>>())
        })
    }
}

impl Lists {
    fn dijkstra(
        &self,
        py: Python<'_>,
        costs: &Costs,
        sources: &[u32],
        cutoff: Option<&Any<'_>>,
        target: Option<usize>,
        reverse: bool,
    ) -> PyResult<Distances<Total>> {
        let cutoff = cutoff.map(total).transpose()?;
        py.compute(|| {
            let g = self.side(reverse);
            each_cost!(costs.side(self, reverse)?, costs => {
                let cutoff = cutoff.and_then(Limit::limit);
                ordered::dijkstra(g, costs, sources, cutoff, target).map(plain)
            })
        })
        .py()
    }
}

/// The nodes that a search with [`ordered::bellman_ford`] has reached, without the type of the costs.
fn plain_relaxed<S: Into<Total>>(found: Relaxed<S>) -> Relaxed<Total> {
    let sources = found.predecessors.sources;
    let totals = found.distances.into_iter().map(Into::into).enumerate();
    // A source keeps the integer 0 of NetworkX unless there is a shorter way.
    let distances = totals.map(|(i, x)| match x {
        Total::Float(0.0) if i < sources => Total::Int(0),
        x => x,
    });
    Relaxed {
        distances: distances.collect(),
        predecessors: found.predecessors,
        negative_cycle: found.negative_cycle,
    }
}

/// The path that NetworkX makes of all the predecessors of the node at the place `target`: the first one that a
/// depth-first search finds along them.
fn first_path(found: &Arc<Predecessors>, target: usize) -> Option<Vec<u32>> {
    let mut path = vec![found.nodes[target]];
    let mut at = target;
    while at >= found.sources {
        at = *found.lists[at].first()? as usize;
        path.push(found.nodes[at]);
        if path.len() > found.nodes.len() {
            // The first predecessors go around in a circle of edges of cost 0.
            return ShortestPaths::new(found.clone(), target).next();
        }
    }
    path.reverse();
    Some(path)
}

#[pymethods]
impl Lists {
    /// The lists of a NetworkX graph from its adjacency and, if it is directed, its predecessors. ``nodes`` lists
    /// the nodes, and ``places`` says where each is there. Also returns the attributes of the edges with
    /// ``data``, and the keys of a multigraph, by place.
    #[staticmethod]
    #[pyo3(signature = (nodes, places, adj, pred = None, *, multigraph = false, data = false))]
    fn of_networkx<'py>(
        nodes: &List<'py>,
        places: &Dict<'py>,
        adj: &Any<'py>,
        pred: Option<&Any<'py>>,
        multigraph: bool,
        data: bool,
    ) -> PyResult<Read<'py>> {
        convert::networkx(nodes, places, adj, pred, multigraph, data)
    }

    /// The lists of a version.
    #[staticmethod]
    fn of_version(py: Python<'_>, snapshot: PyRef<'_, PySnapshot>) -> PyResult<Lists> {
        let version = snapshot.inner.clone();
        py.compute(move || {
            let rows = compressed_adjacency(&version);
            let multigraph = version.is_multigraph();
            let parallel = multigraph.then(|| Parallel::of(&version, &rows));
            Ok(Lists {
                directed: version.is_directed(),
                multigraph,
                labels: None,
                sides: Sides::Version(rows),
                parallel: parallel.transpose()?,
                opposite: OnceLock::new(),
                loops: OnceLock::new(),
                spread: OnceLock::new(),
            })
        })
        .py()
    }

    fn __len__(&self) -> usize {
        self.out().node_count()
    }

    /// How many neighbors all nodes have together.
    #[getter]
    fn entry_count(&self) -> usize {
        self.out().entry_count()
    }

    /// How many (parallel) edges all nodes have together.
    #[getter]
    fn slot_count(&self) -> usize {
        let last = self.starts().and_then(|starts| starts.last().copied());
        last.unwrap_or(self.entry_count())
    }

    /// How many (parallel) self-loops there are.
    #[getter]
    fn loop_count(&self, py: Python<'_>) -> PyResult<usize> {
        if let Some(&known) = self.loops.get() {
            return Ok(known);
        }
        let out = self.out();
        let loops = |v: usize| {
            let own = out.entries(v).zip(out.of(v));
            own.filter(move |&(_, &w)| w as usize == v)
                .map(|(k, _)| self.parallel_at(k))
        };
        let count = py.look_up(out.entry_count(), || {
            (0..out.node_count()).flat_map(loops).sum()
        })?;
        Ok(*self.loops.get_or_init(|| count))
    }

    /// The place of a node of a version, None for any other object.
    fn place(&self, node: &Any<'_>) -> Option<usize> {
        let (Sides::Version(rows), Ok(id)) = (&self.sides, node.cast::<PyString>()) else {
            return None;
        };
        // (Text with half a surrogate pair is no ID.)
        id.to_str().ok().and_then(|id| rows.node_index(id))
    }

    /// The nodes at some places.
    fn nodes<'py>(&self, py: Python<'py>, places: Vec<u32>) -> PyResult<List<'py>> {
        let nodes = places.iter().map(|&v| v as usize);
        self.out().check(nodes).py()?;
        self.names(py).list(&places)
    }

    /// The neighbors of the node at a place.
    #[pyo3(signature = (place, reverse = false))]
    fn neighbors<'py>(&self, py: Python<'py>, place: usize, reverse: bool) -> PyResult<List<'py>> {
        self.out().check([place]).py()?;
        self.names(py).list(self.side(reverse).of(place))
    }

    /// The places of the neighbors of the node at a place.
    #[pyo3(signature = (place, reverse = false))]
    fn neighbor_places(&self, place: usize, reverse: bool) -> PyResult<Vec<u32>> {
        self.out().check([place]).py()?;
        Ok(self.side(reverse).of(place).to_vec())
    }

    /// The neighbors of the node at a place, each as many times as there are parallel edges.
    fn parallel_neighbors<'py>(&self, py: Python<'py>, place: usize) -> PyResult<List<'py>> {
        let g = self.out();
        g.check([place]).py()?;
        let (names, list) = (self.names(py), PyList::empty(py));
        for (&v, k) in g.of(place).iter().zip(g.entries(place)) {
            for _ in 0..self.starts().map_or(1, |s| s[k + 1] - s[k]) {
                list.append(names.one(v)?)?;
            }
        }
        Ok(list)
    }

    /// Whether an edge leads from the node at one place to that at another.
    fn has_edge(&self, u: usize, v: usize) -> PyResult<bool> {
        self.out().check([u, v]).py()?;
        let (out, inc) = (self.out().of(u), self.inc().of(v));
        Ok(if out.len() <= inc.len() {
            out.contains(&(v as u32))
        } else {
            inc.contains(&(u as u32))
        })
    }

    /// The edges in the order of NetworkX as ``(u, v, place)`` with the places of the nodes and that of the
    /// (first parallel) edge among the attributes, and how many parallel ones there are.
    fn edges(&self) -> Vec<(u32, u32, usize, usize)> {
        let edges = convert::edges(self.out(), self.directed).into_iter();
        let own = |k: usize| self.starts().map_or(k..k + 1, |s| s[k]..s[k + 1]);
        edges
            .map(|(u, v, k)| (u, v, own(k).start, own(k).len()))
            .collect()
    }

    /// A version with these edges. Its IDs are the places of the nodes, written with as many zeros in front
    /// that they are in the same order. Its weights are ``costs``, or 1 without them, for parallel edges
    /// the least one or, with ``total``, their sum. NotImplementedError unless they are whole numbers from
    /// 0 to ``2**64 - 1``. With ``order``, the IDs are the places of the nodes there.
    #[pyo3(signature = (costs = None, *, total = false, order = None))]
    fn version(
        &self,
        py: Python<'_>,
        costs: Option<PyRef<'_, Costs>>,
        total: bool,
        order: Option<Vec<u32>>,
    ) -> PyResult<PySnapshot> {
        let mut weights = costs::weights(self, costs.as_deref(), total)?;
        let inner = py
            .compute(|| {
                let Some(order) = order else {
                    return to_snapshot(self.out(), self.directed, weights.as_deref());
                };
                let (lists, places) = self.arranged(&order)?;
                if let Some(weights) = &mut weights {
                    *weights = places.iter().map(|&k| weights[k]).collect();
                }
                to_snapshot(lists.view(), self.directed, weights.as_deref())
            })
            .py()?;
        Ok(PySnapshot::from(inner))
    }

    /// What is by a name in the attributes of the edges of a NetworkX graph.
    fn attribute(&self, attributes: &List<'_>, name: &Any<'_>) -> PyResult<Attribute> {
        if attributes.len() != self.slot_count() {
            return Err(PyNotImplementedError::new_err("the graph has changed"));
        }
        Attribute::of_dicts(attributes, name)
    }

    /// An attribute that no edge has.
    fn no_attribute(&self) -> Attribute {
        Attribute::of_none(self.slot_count())
    }

    /// Whether these are the lists of a graph with the same (parallel) edges at the same places.
    fn same_edges(&self, other: PyRef<'_, Lists>) -> bool {
        let (a, b) = (self.out(), other.out());
        a.node_count() == b.node_count()
            && (0..a.node_count()).all(|v| a.of(v) == b.of(v))
            && self.starts() == other.starts()
    }

    /// The keys of the parallel edges of a version by place.
    fn version_keys<'py>(&self, py: Python<'py>) -> PyResult<List<'py>> {
        let records = self.parallel.iter().flat_map(|parallel| &parallel.records);
        let list = PyList::empty(py);
        for edge in records {
            list.append(PyString::new(py, &edge.key))?;
        }
        Ok(list)
    }

    /// The weights of a version.
    fn version_weights(&self) -> PyResult<Costs> {
        let Sides::Version(rows) = &self.sides else {
            return Err(PyNotImplementedError::new_err(
                "these are no lists of a version",
            ));
        };
        Ok(match &self.parallel {
            None => Costs::of_version(rows.clone()),
            Some(edges) => {
                let weights = edges.records.iter().map(|edge| edge.weight).collect();
                Costs::new(Column::Unsigned(weights))
            }
        })
    }

    /// What is by a name in the attributes of the edges of a version.
    fn version_attribute(
        &self,
        py: Python<'_>,
        snapshot: PyRef<'_, PySnapshot>,
        name: &str,
    ) -> PyResult<Attribute> {
        let version = &snapshot.inner;
        if let Some(edges) = &self.parallel {
            let values = edges.records.iter().map(|edge| edge.attrs.get(name));
            return Attribute::of_values(py, values, name);
        }
        let edges = py.compute(|| version.edges_with_attrs())?;
        let places = convert::edges(self.out(), self.directed);
        let mut values = vec![None; self.entry_count()];
        for ((.., place), (.., attrs)) in places.iter().zip(&edges) {
            values[*place] = attrs.get(name);
        }
        if !self.directed {
            let opposite = self.opposite().py()?;
            for (u, v, place) in places {
                if u != v {
                    values[opposite[place]] = values[place];
                }
            }
        }
        Attribute::of_values(py, values.into_iter(), name)
    }

    // --- searches ---------------------------------------------------------------------------------

    /// Tree edges of a breadth-first search.
    #[pyo3(signature = (source, depth_limit = None, *, reverse = false))]
    fn bfs_edges<'py>(
        &self,
        py: Python<'py>,
        source: usize,
        depth_limit: Option<usize>,
        reverse: bool,
    ) -> PyResult<List<'py>> {
        let edges = py
            .compute(|| ordered::bfs_edges(self.side(reverse), source, depth_limit))
            .py()?;
        self.names(py).each(&edges, Names::pair)
    }

    /// The layers of a breadth-first search.
    fn bfs_layers<'py>(&self, py: Python<'py>, sources: Vec<u32>) -> PyResult<List<'py>> {
        let layers = py
            .compute(|| ordered::bfs_layers(self.out(), &sources))
            .py()?;
        self.names(py).lists(&layers)
    }

    /// Every edge that a breadth-first search comes by, with "tree", "level", "forward" or "reverse".
    fn bfs_labeled_edges<'py>(&self, py: Python<'py>, sources: Vec<u32>) -> PyResult<List<'py>> {
        let edges = py
            .compute(|| ordered::bfs_labeled_edges(self.out(), self.directed, &sources))
            .py()?;
        self.names(py).each(&edges, |names, (u, v, label)| {
            let label = match label {
                BfsLabel::Tree => intern!(py, "tree"),
                BfsLabel::Level => intern!(py, "level"),
                BfsLabel::Forward => intern!(py, "forward"),
                BfsLabel::Reverse => intern!(py, "reverse"),
            };
            PyTuple::new(py, [&names.one(u)?, &names.one(v)?, label.as_any()])
        })
    }

    /// The nodes that a node leads to, nearest first, with their numbers of hops.
    #[pyo3(signature = (source, cutoff = None, *, reverse = false))]
    fn hops<'py>(
        &self,
        py: Python<'py>,
        source: usize,
        cutoff: Option<usize>,
        reverse: bool,
    ) -> PyResult<Dict<'py>> {
        let found = py
            .compute(|| ordered::hops(self.side(reverse), source, cutoff))
            .py()?;
        self.names(py)
            .dict(found, |_, hops| Ok(hops.into_pyobject(py)?))
    }

    /// A path with the fewest edges from a node to each one that it leads to (with ``reverse``, to the node
    /// from each one that leads to it).
    #[pyo3(signature = (source, cutoff = None, *, reverse = false))]
    fn hop_paths<'py>(
        &self,
        py: Python<'py>,
        source: usize,
        cutoff: Option<usize>,
        reverse: bool,
    ) -> PyResult<Dict<'py>> {
        let edges = py
            .compute(|| ordered::bfs_edges(self.side(reverse), source, cutoff))
            .py()?;
        // The parents come in the order in which they were children.
        let (mut nodes, mut previous, mut at) = (vec![source as u32], vec![NO_NODE], 0);
        for (u, v) in edges {
            while nodes[at] != u {
                at += 1;
            }
            nodes.push(v);
            previous.push(at as u32);
        }
        self.names(py).paths(&nodes, &previous, reverse)
    }

    /// A path with the fewest edges, None if there is none.
    fn hop_path<'py>(
        &self,
        py: Python<'py>,
        source: usize,
        target: usize,
    ) -> PyResult<Option<List<'py>>> {
        let path = py
            .compute(|| ordered::bidirectional_path(self.out(), self.inc(), source, target))
            .py()?;
        path.map(|path| self.names(py).list(&path)).transpose()
    }

    /// For every node that a node leads to its predecessors on paths with the fewest edges, and its number of
    /// hops.
    #[pyo3(signature = (source, cutoff = None))]
    fn hop_predecessors<'py>(
        &self,
        py: Python<'py>,
        source: usize,
        cutoff: Option<usize>,
    ) -> PyResult<(Dict<'py>, Dict<'py>)> {
        let (found, hops) = py
            .compute(|| ordered::bfs_all_predecessors(self.out(), source, cutoff))
            .py()?;
        let names = self.names(py);
        let hops = found.nodes.iter().copied().zip(hops);
        Ok((
            names.predecessors(&found)?,
            names.dict(hops, |_, hops| Ok(hops.into_pyobject(py)?))?,
        ))
    }

    /// Tree edges of a depth-first search.
    #[pyo3(signature = (source = None, depth_limit = None))]
    fn dfs_edges<'py>(
        &self,
        py: Python<'py>,
        source: Option<usize>,
        depth_limit: Option<usize>,
    ) -> PyResult<List<'py>> {
        let edges = py
            .compute(|| ordered::dfs_edges(self.out(), source, depth_limit))
            .py()?;
        self.names(py).each(&edges, Names::pair)
    }

    /// Every step of a depth-first search, with "forward", "nontree", "reverse" or "reverse-depth_limit".
    #[pyo3(signature = (source = None, depth_limit = None))]
    fn dfs_labeled_edges<'py>(
        &self,
        py: Python<'py>,
        source: Option<usize>,
        depth_limit: Option<usize>,
    ) -> PyResult<List<'py>> {
        let steps = py
            .compute(|| ordered::dfs_labeled_edges(self.out(), source, depth_limit))
            .py()?;
        self.names(py).each(&steps, |names, (u, v, label)| {
            let label = match label {
                DfsLabel::Forward => intern!(py, "forward"),
                DfsLabel::Nontree => intern!(py, "nontree"),
                DfsLabel::Reverse => intern!(py, "reverse"),
                DfsLabel::ReverseDepthLimit => intern!(py, "reverse-depth_limit"),
            };
            PyTuple::new(py, [&names.one(u)?, &names.one(v)?, label.as_any()])
        })
    }

    /// The nodes as a depth-first search finds them or, with ``post``, is done with them.
    #[pyo3(signature = (source = None, depth_limit = None, *, post = false))]
    fn dfs_nodes<'py>(
        &self,
        py: Python<'py>,
        source: Option<usize>,
        depth_limit: Option<usize>,
        post: bool,
    ) -> PyResult<List<'py>> {
        let search = if post {
            ordered::dfs_postorder
        } else {
            ordered::dfs_preorder
        };
        let nodes = py
            .compute(|| search(self.out(), source, depth_limit))
            .py()?;
        self.names(py).list(&nodes)
    }

    /// The (weakly) connected components.
    fn components<'py>(&self, py: Python<'py>) -> PyResult<List<'py>> {
        let parts = py.compute(|| ordered::connected_components(self.out(), self.incoming()))?;
        self.names(py).sets(&parts)
    }

    /// How many (weakly) connected components there are.
    fn component_count(&self, py: Python<'_>) -> PyResult<usize> {
        py.compute(|| ordered::connected_components(self.out(), self.incoming()).len())
    }

    /// The (weakly) connected component of a node.
    fn component<'py>(&self, py: Python<'py>, place: usize) -> PyResult<Bound<'py, PySet>> {
        let part = py
            .compute(|| ordered::component_of(self.out(), self.incoming(), place))
            .py()?;
        self.names(py).set(&part)
    }

    /// How many nodes the (weakly) connected component of a node has.
    fn component_size(&self, py: Python<'_>, place: usize) -> PyResult<usize> {
        let part = py.compute(|| ordered::component_of(self.out(), self.incoming(), place));
        Ok(part.py()?.len())
    }

    /// The strongly connected components as the places of their nodes.
    fn strong_components(&self, py: Python<'_>) -> PyResult<Vec<Vec<u32>>> {
        py.compute(|| ordered::strongly_connected_components(self.out()))
    }

    /// The same in the order of Kosaraju's method.
    fn kosaraju_components(&self, py: Python<'_>) -> PyResult<Vec<Vec<u32>>> {
        py.compute(|| ordered::kosaraju_components(self.out(), self.inc()))
            .py()
    }

    /// The edges of every biconnected component.
    fn biconnected_edges<'py>(&self, py: Python<'py>) -> PyResult<List<'py>> {
        let parts = py.compute(|| ordered::biconnected_component_edges(self.out()))?;
        let (names, list) = (self.names(py), PyList::empty(py));
        for part in &parts {
            list.append(names.each(part, Names::pair)?)?;
        }
        Ok(list)
    }

    /// The nodes that disconnect their component when they are removed.
    fn articulation_points<'py>(&self, py: Python<'py>) -> PyResult<List<'py>> {
        let nodes = py.compute(|| ordered::articulation_points(self.out()))?;
        self.names(py).list(&nodes)
    }

    /// The edges that disconnect their ends when they are removed.
    fn bridges<'py>(&self, py: Python<'py>) -> PyResult<List<'py>> {
        let edges = py.compute(|| {
            let mut bridges = ordered::bridges(self.out());
            if self.multigraph {
                // Both have the same order.
                let mut edges = convert::edges(self.out(), self.directed).into_iter();
                bridges.retain(|&(u, v)| {
                    let own = edges.find(|&(a, b, _)| (a, b) == (u, v));
                    own.is_some_and(|(_, _, k)| self.parallel_at(k) == 1)
                });
            }
            bridges
        })?;
        self.names(py).each(&edges, Names::pair)
    }

    /// A side, 1 or 0, for every node such that each edge joins both, None if there are none.
    fn two_sides<'py>(&self, py: Python<'py>) -> PyResult<Option<Dict<'py>>> {
        let sides = py.compute(|| ordered::two_sides(self.out(), self.incoming()))?;
        let names = self.names(py);
        let dict = sides.map(|sides| names.dict(sides, |_, side| Ok(side.into_pyobject(py)?)));
        dict.transpose()
    }

    /// The edges that a search for a maximal matching takes.
    fn maximal_matching<'py>(&self, py: Python<'py>) -> PyResult<List<'py>> {
        let edges = py.compute(|| ordered::maximal_matching(self.out()))?;
        self.names(py).each(&edges, Names::pair)
    }

    /// Cycles from which all others follow, for each component from ``root`` or its last node.
    #[pyo3(signature = (root = None))]
    fn cycle_basis<'py>(&self, py: Python<'py>, root: Option<usize>) -> PyResult<List<'py>> {
        let cycles = py.compute(|| ordered::cycle_basis(self.out(), root)).py()?;
        self.names(py).lists(&cycles)
    }

    /// The edges that a search from ``nodes`` follows ("dfs" or "bfs"), or those of the first cycle that it finds
    /// ("cycle"; None without one): along the edges that leave a node ("out"), that enter it ("in") or "both". With
    /// ``labeled``, each says whether it was followed "forward" or in "reverse". ``keys`` has those of a multigraph.
    #[pyo3(signature = (goal, nodes, along, keys = None, *, labeled = false))]
    fn follow<'py>(
        &self,
        py: Python<'py>,
        goal: &str,
        nodes: Vec<u32>,
        along: &str,
        keys: Option<&List<'py>>,
        labeled: bool,
    ) -> PyResult<Option<List<'py>>> {
        let goal = match goal {
            "dfs" => Goal::DepthFirst,
            "bfs" => Goal::BreadthFirst,
            _ => Goal::Cycle,
        };
        let along = match along {
            "in" => Along::In,
            "both" => Along::Both,
            _ => Along::Out,
        };
        let Some(edges) = self.followed(py, goal, &nodes, along)? else {
            return Ok(None);
        };
        let edges = self
            .names(py)
            .each(&edges, |names, (u, v, place, against)| {
                let label = if against {
                    intern!(py, "reverse")
                } else {
                    intern!(py, "forward")
                };
                let ends = if against { (v, u) } else { (u, v) };
                let label = labeled.then_some(label.as_any());
                names.edge(ends, keys.map(|keys| (keys, place)), label)
            });
        edges.map(Some)
    }

    /// The steps of the walk that NetworkX makes from a node along all edges of a copy of the graph, whose edges are
    /// turned around if it is directed: the node behind each, the node before it, and its key with ``keys``.
    #[pyo3(signature = (source, keys = None))]
    fn euler_walk<'py>(
        &self,
        py: Python<'py>,
        source: usize,
        keys: Option<&List<'py>>,
    ) -> PyResult<List<'py>> {
        let steps = self.walked(py, source)?;
        self.names(py).each(&steps, |names, (u, v, place)| {
            names.edge((u, v), keys.map(|keys| (keys, place)), None)
        })
    }

    /// For every node the size of the largest clique that contains it, and the number of maximal ones that do.
    fn clique_sizes(&self, py: Python<'_>) -> PyResult<(Vec<usize>, Vec<usize>)> {
        py.compute(|| {
            let n = self.out().node_count();
            let (mut largest, mut count) = (vec![0; n], vec![0; n]);
            for clique in ordered::CliqueSearch::new(self.out()).all() {
                for &v in &clique {
                    largest[v] = largest[v].max(clique.len());
                    count[v] += 1;
                }
            }
            (largest, count)
        })
    }

    /// The nodes that an election by votes picks, at most ``count``, in their order.
    fn voterank<'py>(&self, py: Python<'py>, count: usize) -> PyResult<List<'py>> {
        let parallel = |k: usize| self.parallel_at(k);
        let nodes = py.compute(|| ordered::voterank(self.out(), self.directed, parallel, count))?;
        self.names(py).list(&nodes)
    }

    /// The size of the largest clique that contains the node at each of some places.
    fn largest_cliques(&self, py: Python<'_>, places: Vec<usize>) -> PyResult<Vec<usize>> {
        self.out().check(places.iter().copied()).py()?;
        py.compute(|| {
            let search = ordered::CliqueSearch::new(self.out());
            let largest = |&v: &usize| {
                let own = search.with(&[v]).into_iter().flatten();
                own.map(|clique| clique.len()).max().unwrap_or(0)
            };
            places.iter().map(largest).collect()
        })
    }

    /// The topological generations, and whether all nodes are in them.
    fn topological_generations(&self, py: Python<'_>) -> PyResult<(Vec<Vec<u32>>, bool)> {
        let sorted = py.compute(|| ordered::topological_generations(self.out()))?;
        Ok((sorted.items, sorted.complete))
    }

    /// The places of the nodes in topological order, of the lowest rank first, and whether they are all.
    fn topological_order(&self, py: Python<'_>, ranks: Vec<u32>) -> PyResult<(Vec<u32>, bool)> {
        let sorted = py
            .compute(|| ordered::ranked_topological_sort(self.out(), &ranks))
            .py()?;
        Ok((sorted.items, sorted.complete))
    }

    /// The places of the longest path between the nodes in a topological order; None if it is none.
    fn longest_path(
        &self,
        py: Python<'_>,
        costs: PyRef<'_, Costs>,
        order: Vec<u32>,
    ) -> PyResult<Option<Vec<u32>>> {
        let costs = &*costs;
        py.compute(|| {
            each_cost!(costs.inc(self)?, costs => ordered::longest_path(self.inc(), costs, &order))
        })
        .py()
    }

    /// The greatest common divisor of the lengths of the cycles of a strongly connected graph.
    fn period(&self, py: Python<'_>) -> PyResult<u32> {
        py.compute(|| ordered::period(self.out())).py()
    }

    // --- shortest paths ---------------------------------------------------------------------------

    /// The nodes with their distances from the nearest of the sources, nearest first.
    #[pyo3(signature = (costs, sources, cutoff = None, *, reverse = false))]
    fn distances<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        sources: Vec<u32>,
        cutoff: Option<&Any<'py>>,
        reverse: bool,
    ) -> PyResult<Dict<'py>> {
        let found = self.dijkstra(py, &costs, &sources, cutoff, None, reverse)?;
        let items = found.nodes.into_iter().zip(found.distances);
        self.names(py).distances(items)
    }

    /// The same with a shortest path to every node (with ``reverse``, from every node).
    #[pyo3(signature = (costs, sources, cutoff = None, *, reverse = false))]
    fn distances_and_paths<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        sources: Vec<u32>,
        cutoff: Option<&Any<'py>>,
        reverse: bool,
    ) -> PyResult<(Dict<'py>, Dict<'py>)> {
        let found = self.dijkstra(py, &costs, &sources, cutoff, None, reverse)?;
        let names = self.names(py);
        let paths = names.paths(&found.nodes, &found.previous, reverse)?;
        let items = found.nodes.into_iter().zip(found.distances);
        Ok((names.distances(items)?, paths))
    }

    /// The distance of a node from the nearest of the sources and a shortest path, None if there is none.
    #[pyo3(signature = (costs, sources, target, cutoff = None))]
    fn nearest<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        sources: Vec<u32>,
        target: usize,
        cutoff: Option<&Any<'py>>,
    ) -> PyResult<Option<(Any<'py>, List<'py>)>> {
        let found = self.dijkstra(py, &costs, &sources, cutoff, Some(target), false)?;
        let (Some(distance), Some(path)) = (found.distance(target), found.path(target)) else {
            return Ok(None);
        };
        Ok(Some((number(py, distance)?, self.names(py).list(&path)?)))
    }

    /// For every node that a node leads to its predecessors on shortest paths, and the distances.
    #[pyo3(signature = (costs, source, cutoff = None))]
    fn cost_predecessors<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        source: usize,
        cutoff: Option<&Any<'py>>,
    ) -> PyResult<(Dict<'py>, Dict<'py>)> {
        let (cutoff, costs) = (cutoff.map(total).transpose()?, &*costs);
        let (found, distances) = py
            .compute(|| {
                each_cost!(costs.out(self), costs => {
                    let cutoff = cutoff.and_then(Limit::limit);
                    let all = ordered::dijkstra_all_predecessors(self.out(), costs, source, cutoff);
                    all.map(|(found, distances)| {
                        let total = |(v, x)| {
                            let x: Total = if v as usize == source { Total::Int(0) } else { Total::from(x) };
                            (v, x)
                        };
                        (found, distances.into_iter().map(total).collect::<Vec<_>>())
                    })
                })
            })
            .py()?;
        let names = self.names(py);
        Ok((names.predecessors(&found)?, names.distances(distances)?))
    }

    /// The length of a shortest path between two nodes and the path, None if there is none.
    fn cost_path<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        source: usize,
        target: usize,
    ) -> PyResult<Option<(Any<'py>, List<'py>)>> {
        let costs = &*costs;
        let found = py
            .compute(|| {
                both_costs!((costs.out(self), costs.inc(self)?), (out, inc) => {
                    let (out, inc) = ((self.out(), out), (self.inc(), inc));
                    let found = ordered::bidirectional_dijkstra(out, inc, source, target)?;
                    core::Result::Ok(found.map(|(cost, path)| (Total::from(cost), path)))
                })
            })
            .py()?;
        let Some((cost, path)) = found else {
            return Ok(None);
        };
        let cost = if path.len() == 1 { Total::Int(0) } else { cost };
        Ok(Some((number(py, cost)?, self.names(py).list(&path)?)))
    }

    /// The nodes that the sources lead to with all of their predecessors on shortest paths, and their
    /// distances, whatever the sign of the costs; and None, or a node on or behind a cycle of negative cost.
    /// With ``early``, signs of one end the search.
    #[pyo3(signature = (costs, sources, *, early = true, reverse = false))]
    fn bellman_ford<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        sources: Vec<u32>,
        early: bool,
        reverse: bool,
    ) -> PyResult<(Dict<'py>, Dict<'py>, Option<Any<'py>>)> {
        let found = self.relaxed(py, &costs, &sources, early, reverse)?;
        let names = self.names(py);
        let nodes = found.predecessors.nodes.iter().copied();
        Ok((
            names.predecessors(&found.predecessors)?,
            names.distances(nodes.zip(found.distances))?,
            found.negative_cycle.map(|v| names.one(v)).transpose()?,
        ))
    }

    /// The distances and paths that ``bellman_ford`` makes for one source: to all nodes, or to one of
    /// them, for which both dicts have an entry if there is a path. None if there is a cycle of negative cost.
    #[pyo3(signature = (costs, source, target = None, *, reverse = false))]
    fn bellman_ford_paths<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        source: u32,
        target: Option<usize>,
        reverse: bool,
    ) -> PyResult<Option<(Dict<'py>, Dict<'py>)>> {
        let found = self.relaxed(py, &costs, &[source], true, reverse)?;
        if found.negative_cycle.is_some() {
            return Ok(None);
        }
        let (names, paths) = (self.names(py), PyDict::new(py));
        let predecessors = Arc::new(found.predecessors);
        let mut distances = Vec::new();
        for (place, (&v, x)) in predecessors.nodes.iter().zip(found.distances).enumerate() {
            if target.is_none_or(|target| target == v as usize) {
                distances.push((v, x));
                if let Some(path) = first_path(&predecessors, place) {
                    paths.set_item(names.one(v)?, names.list(&path)?)?;
                }
            }
        }
        Ok(Some((names.distances(distances)?, paths)))
    }

    /// Whether a self-loop costs less than 0.
    fn has_negative_loop(&self, costs: PyRef<'_, Costs>) -> bool {
        self.negative_loop(&costs)
    }

    /// Whether the graph has a cycle of negative cost: whether the method of Bellman, Ford and Moore finds one
    /// from a new node that leads to every other one.
    #[pyo3(signature = (costs, *, early = true))]
    fn has_negative_cycle(
        &self,
        py: Python<'_>,
        costs: PyRef<'_, Costs>,
        early: bool,
    ) -> PyResult<bool> {
        if self.negative_loop(&costs) {
            return Ok(true);
        }
        let costs = costs.out(self);
        py.compute(|| {
            let g = self.out();
            let hub = g.node_count();
            let mut offsets = Vec::with_capacity(hub + 2);
            offsets.push(0);
            offsets.extend((0..hub).map(|v| g.entries(v).end));
            offsets.push(g.entry_count() + hub);
            let mut targets = Vec::with_capacity(g.entry_count() + hub);
            targets.extend((0..hub).flat_map(|v| g.of(v)));
            targets.extend(0..hub as u32);
            let lists = NeighborLists::new(offsets, targets)?;
            each_cost!(costs, costs => {
                let costs = costs.iter().map(|&c| Total::from(c));
                let costs: Vec<Total> = costs.chain((0..hub).map(|_| Total::Int(1))).collect();
                let found = ordered::bellman_ford(lists.view(), &costs, &[hub as u32], early)?;
                Ok(found.negative_cycle.is_some())
            })
        })
        .py()
    }

    /// The costs with which the shortest paths are the same and that are not negative, None if there is a cycle of
    /// negative cost.
    fn reweighed(&self, py: Python<'_>, costs: PyRef<'_, Costs>) -> PyResult<Option<Costs>> {
        let sources: Vec<u32> = (0..self.out().node_count() as u32).collect();
        let costs = &*costs;
        let found = py.compute(|| {
            each_cost!(costs.out(self), costs => {
                let all = ordered::bellman_ford(self.out(), costs, &sources, true)?;
                if all.negative_cycle.is_some() {
                    return core::Result::Ok(None);
                }
                ordered::reweigh(self.out(), costs, &all.distances).map(Some)
            })
        });
        Ok(found
            .py()?
            .map(|costs| Costs::of_entries(Column::Sums(costs))))
    }

    /// A shortest path that the A* method finds, None if there is none. ``heuristic(node)`` says how far it still
    /// is.
    #[pyo3(signature = (costs, source, target, heuristic = None, cutoff = None))]
    fn astar<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        source: usize,
        target: usize,
        heuristic: Option<&Any<'py>>,
        cutoff: Option<&Any<'py>>,
    ) -> PyResult<Option<List<'py>>> {
        let cutoff = cutoff.map(total).transpose()?;
        let ends = (source, target);
        let costs = costs.out(self);
        let path = if let Some(heuristic) = heuristic {
            let names = self.names(py);
            let ask = |v: usize| program(|_| total(&heuristic.call1((names.one(v as u32)?,))?));
            py.compute_attached(
                || each_cost!(costs, costs => ordered::astar(self.out(), costs, ends, cutoff, ask)),
            )?
            .map_err(PyErr::from)?
        } else {
            py.compute(|| {
                each_cost!(costs, costs => {
                    let zero = |_| core::Result::Ok(Total::default());
                    ordered::astar(self.out(), costs, ends, cutoff, zero)
                })
            })
            .py()?
        };
        path.map(|path| self.names(py).list(&path)).transpose()
    }

    /// The costs of the edges between the nodes at some places, one after the other.
    fn costs_along<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        path: Vec<u32>,
    ) -> PyResult<Option<List<'py>>> {
        let found = each_cost!(costs.out(self), costs => {
            let along = ordered::costs_along(self.out(), costs, &path).py()?;
            along.map(|along| along.into_iter().map(Total::from).collect::<Vec<Total>>())
        });
        let list = |costs: Vec<Total>| {
            let list = PyList::empty(py);
            for cost in costs {
                list.append(number(py, cost)?)?;
            }
            Ok(list)
        };
        found.map(list).transpose()
    }

    /// The predecessors and the distances of the method of Floyd and Warshall as dicts by node (of a node without a
    /// path, the distance is infinite), None if there is a cycle of negative cost. ``make`` makes the dict for the
    /// distances from a node.
    fn floyd_warshall<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        make: &Any<'py>,
    ) -> PyResult<Option<(Dict<'py>, Dict<'py>)>> {
        let costs = &*costs;
        let found = py
            .compute(|| {
                each_cost!(costs.out(self), costs => {
                    let found = ordered::floyd_warshall(self.out(), costs)?;
                    core::Result::Ok(found.map(|found| {
                        let total = |x: Option<_>| x.map(Total::from);
                        let distances: Vec<_> = found.distances.into_iter().map(total).collect();
                        (distances, found.previous, found.found)
                    }))
                })
            })
            .py()?;
        let Some((distances, previous, found)) = found else {
            return Ok(None);
        };
        let names = self.names(py);
        let n = self.out().node_count();
        let (outer, all) = (PyDict::new(py), PyDict::new(py));
        for (u, found) in found.iter().enumerate() {
            let row = u * n..(u + 1) * n;
            if !found.is_empty() {
                let last = &previous[row.clone()];
                let own = found.iter().map(|&v| (v, last[v as usize]));
                outer.set_item(
                    names.one(u as u32)?,
                    names.dict(own, |names, v| names.one(v))?,
                )?;
            }
            // The order of the keys is that in which NetworkX comes by the pairs first.
            let mut seen = vec![false; n];
            let neighbors = self.out().of(u).iter().copied();
            let order = neighbors.chain([u as u32]).chain(0..n as u32);
            let order = order.filter(|&v| !std::mem::replace(&mut seen[v as usize], true));
            let far = Total::Float(f64::INFINITY);
            let distance = |v: u32| match distances[row.clone()][v as usize] {
                _ if v as usize == u => Total::Int(0),
                known => known.unwrap_or(far),
            };
            let own = make.call0()?;
            for v in order {
                own.set_item(names.one(v)?, number(py, distance(v))?)?;
            }
            all.set_item(names.one(u as u32)?, own)?;
        }
        Ok(Some((outer, all)))
    }

    // --- measures ---------------------------------------------------------------------------------

    /// For every node the sum of its costs, or the number of its (parallel) edges: "in", "out" or "both".
    #[pyo3(signature = (costs = None, direction = "both"))]
    fn degrees<'py>(
        &self,
        py: Python<'py>,
        costs: Option<PyRef<'_, Costs>>,
        direction: &str,
    ) -> PyResult<List<'py>> {
        let costs = costs.as_deref().map(Costs::edges);
        let sums = py.compute(|| self.degree_sums(costs, direction))?;
        let list = PyList::empty(py);
        for sum in sums {
            list.append(number(py, sum)?)?;
        }
        Ok(list)
    }

    /// All costs by place of the (parallel) edges.
    fn costs_of<'py>(&self, py: Python<'py>, costs: PyRef<'_, Costs>) -> PyResult<List<'py>> {
        let list = PyList::empty(py);
        each_cost!(costs.edges(), costs => {
            for &cost in costs {
                list.append(number(py, cost.into())?)?;
            }
        });
        Ok(list)
    }

    /// For every one of ``count`` groups the sum of the costs of the edges between its nodes, or their number.
    /// ``groups`` has the number of the group of every node.
    fn inner_costs<'py>(
        &self,
        py: Python<'py>,
        costs: Option<PyRef<'_, Costs>>,
        groups: Vec<u32>,
        count: usize,
    ) -> PyResult<List<'py>> {
        let costs = costs.as_deref().map(Costs::edges);
        let mut sums = vec![Total::default(); count];
        for (u, v, k) in convert::edges(self.out(), self.directed) {
            let own = groups.get(u as usize);
            let (Some(&own), true) = (own, own == groups.get(v as usize)) else {
                continue;
            };
            if let Some(sum) = sums.get_mut(own as usize) {
                *sum = *sum + self.cost_of(costs, k);
            }
        }
        let list = PyList::empty(py);
        for sum in sums {
            list.append(number(py, sum)?)?;
        }
        Ok(list)
    }

    /// For every node the sum of the degrees of its neighbors, each times the cost of the edge (1 without costs):
    /// the neighbors that it leads to ("out"), that lead to it ("in") or both ("both"), and their degrees in
    /// the direction ``target``. A neighbor counts once for parallel edges.
    fn neighbor_degrees<'py>(
        &self,
        py: Python<'py>,
        costs: Option<PyRef<'_, Costs>>,
        source: &str,
        target: &str,
    ) -> PyResult<List<'py>> {
        let degrees = self.degree_sums(None, target);
        let mut sums = vec![Total::default(); degrees.len()];
        let mut add = |g: ordered::Neighbors<'_>, costs: Option<Slice<'_>>| {
            for (v, sum) in sums.iter_mut().enumerate() {
                for (&w, k) in g.of(v).iter().zip(g.entries(v)) {
                    let degree = degrees[w as usize];
                    *sum = *sum
                        + match costs {
                            None => degree,
                            Some(costs) => {
                                each_cost!(costs, costs => times(costs[k].into(), degree))
                            }
                        };
                }
            }
        };
        if !self.directed || source != "in" {
            add(self.out(), costs.as_deref().map(|costs| costs.out(self)));
        }
        if self.directed && source != "out" {
            let costs = costs.as_deref().map(|costs| costs.inc(self)).transpose();
            add(self.inc(), costs.py()?);
        }
        let list = PyList::empty(py);
        for sum in sums {
            list.append(number(py, sum)?)?;
        }
        Ok(list)
    }

    /// The shares of shortest paths from ``sources`` to all nodes or to ``targets`` that go through each node,
    /// with ``endpoints`` also those that end there, or with ``edges`` along each edge (see ``edges()``).
    #[pyo3(signature = (costs, sources, targets = None, *, endpoints = false, edges = false))]
    fn betweenness(
        &self,
        py: Python<'_>,
        costs: Option<PyRef<'_, Costs>>,
        sources: Vec<u32>,
        targets: Option<Vec<u32>>,
        endpoints: bool,
        edges: bool,
    ) -> PyResult<Vec<f64>> {
        let costs = costs.as_deref().map(|costs| costs.out(self));
        let counted = match (edges, endpoints) {
            (true, _) => Counted::Entries,
            (false, true) => Counted::NodesAndEnds,
            (false, false) => Counted::Nodes,
        };
        let sums = py
            .compute(|| {
                let (g, targets) = (self.out(), targets.as_deref());
                match costs {
                    None => ordered::betweenness::<u64>(g, None, &sources, targets, counted),
                    Some(costs) => each_cost!(costs, costs => {
                        ordered::betweenness(g, Some(costs), &sources, targets, counted)
                    }),
                }
            })
            .py()?;
        if !edges {
            return Ok(sums);
        }
        // An undirected edge has an entry at both ends.
        let opposite = if self.directed {
            None
        } else {
            Some(self.opposite().py()?)
        };
        let places = convert::edges(self.out(), self.directed).into_iter();
        let sum = |(u, v, k): (u32, u32, usize)| match opposite {
            Some(opposite) if u != v => sums[k] + sums[opposite[k]],
            _ => sums[k],
        };
        Ok(places.map(sum).collect())
    }

    /// For every source how many nodes it leads to, itself among them, and the sum of their distances, that
    /// of the inverse distances (without those of 0), and the greatest distance.
    #[pyo3(signature = (costs, sources, *, reverse = false))]
    fn reach<'py>(
        &self,
        py: Python<'py>,
        costs: Option<PyRef<'_, Costs>>,
        sources: Vec<u32>,
        reverse: bool,
    ) -> PyResult<Vec<(usize, Any<'py>, f64, Any<'py>)>> {
        let costs = costs.as_deref();
        let found = py
            .compute(|| {
                let g = self.side(reverse);
                let Some(costs) = costs else {
                    let found = ordered::reach_by_hops(g, &sources)?.into_iter();
                    let whole = |x: u64| Total::Int(x.into());
                    let total = found
                        .map(|r| (r.nodes, whole(r.sum), r.inverse_sum, whole(r.greatest)));
                    return core::Result::Ok(total.collect::<Vec<_>>());
                };
                each_cost!(costs.side(self, reverse)?, costs => {
                    let found = ordered::reach_by_cost(g, costs, &sources)?.into_iter();
                    let total = found
                        .map(|r| (r.nodes, Total::from(r.sum), r.inverse_sum, Total::from(r.greatest)));
                    Ok(total.collect())
                })
            })
            .py()?;
        // NetworkX has the integer 0 where all distances are 0: that of the source itself comes first.
        let whole = |x| {
            if x == Total::default() {
                Total::default()
            } else {
                x
            }
        };
        let object = |(nodes, sum, inverse, greatest)| {
            Ok((
                nodes,
                number(py, sum)?,
                inverse,
                number(py, whole(greatest))?,
            ))
        };
        found.into_iter().map(object).collect()
    }

    /// For every node that the sources lead to the nearest one of them, the nearest nodes first.
    fn origins<'py>(
        &self,
        py: Python<'py>,
        costs: PyRef<'_, Costs>,
        sources: Vec<u32>,
    ) -> PyResult<Dict<'py>> {
        let found = self.dijkstra(py, &costs, &sources, None, None, false)?;
        let mut origins: Vec<(u32, u32)> = Vec::with_capacity(found.nodes.len());
        for (&v, &before) in found.nodes.iter().zip(&found.previous) {
            // (A node comes after the one before it on its path.)
            let origin = origins.get(before as usize).map_or(v, |own| own.1);
            origins.push((v, origin));
        }
        self.names(py).dict(origins, |names, v| names.one(v))
    }

    /// The sum of the costs (without them, the number) of the edges that ``edge_boundary`` gives for the nodes
    /// ``first`` and, if there are any, ``second``: those with exactly one end among ``first``, or those with
    /// one end there and the other among ``second``. Only edges that lead from ``first`` count.
    #[pyo3(signature = (costs, first, second = None))]
    fn boundary<'py>(
        &self,
        py: Python<'py>,
        costs: Option<PyRef<'_, Costs>>,
        first: Vec<u32>,
        second: Option<Vec<u32>>,
    ) -> PyResult<Any<'py>> {
        let g = self.out();
        let nodes = first.iter().chain(second.iter().flatten());
        g.check(nodes.map(|&v| v as usize)).py()?;
        let marked = |nodes: &[u32]| {
            let mut marked = vec![false; g.node_count()];
            nodes.iter().for_each(|&v| marked[v as usize] = true);
            marked
        };
        let own = marked(&first);
        let other = second.as_deref().map(marked);
        let mut seen = vec![false; g.node_count()];
        let costs = costs.as_deref().map(Costs::edges);
        let mut sum = Total::default();
        for &u in &first {
            // An undirected edge counts once, with the first of its ends.
            for (&v, k) in g.of(u as usize).iter().zip(g.entries(u as usize)) {
                let v = v as usize;
                let counts = match &other {
                    None => !own[v],
                    Some(other) => other[v] || (own[v] && other[u as usize]),
                };
                if !counts || (!self.directed && seen[v]) {
                    continue;
                }
                sum = sum + self.cost_of(costs, k);
            }
            seen[u as usize] = true;
        }
        number(py, sum)
    }

    /// The chance to be at each node of somebody who follows edges or jumps (see ``PageRank``), None if it does not
    /// settle in ``rounds`` rounds. Values are by place.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parameters of the function of NetworkX"
    )]
    fn pagerank(
        &self,
        py: Python<'_>,
        costs: Option<PyRef<'_, Costs>>,
        alpha: f64,
        start: Vec<f64>,
        jump: Vec<f64>,
        dangling: Vec<f64>,
        rounds: usize,
        change: f64,
    ) -> PyResult<Option<Vec<f64>>> {
        let weights = Strengths::of(self, costs.as_deref())?;
        py.compute(|| {
            let surfer = Surfer {
                alpha,
                start: &start,
                jump: &jump,
                dangling: &dangling,
            };
            let rounds = Rounds {
                most: rounds,
                change,
            };
            ordered::pagerank(self.out(), |k| weights.at(k), surfer, rounds)
        })
        .py()
    }

    /// The eigenvector centrality by place, None if it does not settle.
    fn eigenvector_centrality(
        &self,
        py: Python<'_>,
        costs: Option<PyRef<'_, Costs>>,
        start: Vec<f64>,
        rounds: usize,
        change: f64,
    ) -> PyResult<Option<Vec<f64>>> {
        let weights = Strengths::of(self, costs.as_deref())?;
        py.compute(|| {
            let rounds = Rounds {
                most: rounds,
                change,
            };
            ordered::eigenvector_centrality(self.out(), |k| weights.at(k), &start, rounds)
        })
        .py()
    }

    /// The centrality of Katz by place, not scaled, None if it does not settle.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parameters of the function of NetworkX"
    )]
    fn katz_centrality(
        &self,
        py: Python<'_>,
        costs: Option<PyRef<'_, Costs>>,
        alpha: f64,
        base: Vec<f64>,
        start: Vec<f64>,
        rounds: usize,
        change: f64,
    ) -> PyResult<Option<Vec<f64>>> {
        let weights = Strengths::of(self, costs.as_deref())?;
        py.compute(|| {
            let rounds = Rounds {
                most: rounds,
                change,
            };
            ordered::katz_centrality(self.out(), |k| weights.at(k), alpha, &base, &start, rounds)
        })
        .py()
    }

    /// The hubs, whose greatest is 1, and the authorities, not scaled, by place; None if they do not settle.
    fn hubs_and_authorities(
        &self,
        py: Python<'_>,
        costs: Option<PyRef<'_, Costs>>,
        start: Vec<f64>,
        rounds: usize,
        change: f64,
    ) -> PyResult<Option<(Vec<f64>, Vec<f64>)>> {
        let weights = Strengths::of(self, costs.as_deref())?;
        py.compute(|| {
            let rounds = Rounds {
                most: rounds,
                change,
            };
            ordered::hubs_and_authorities(self.out(), |k| weights.at(k), &start, rounds)
        })
        .py()
    }

    /// The places of the edges (see ``edges()``; every parallel edge has one) that Kruskal's method chooses.
    #[pyo3(signature = (costs, *, maximum = false))]
    fn kruskal(
        &self,
        py: Python<'_>,
        costs: PyRef<'_, Costs>,
        maximum: bool,
    ) -> PyResult<Vec<(u32, u32, usize)>> {
        let (nodes, costs) = (self.out().node_count(), costs.edges());
        let edges = convert::edges(self.out(), self.directed).into_iter();
        let own = |k: usize| self.starts().map_or(k..k + 1, |s| s[k]..s[k + 1]);
        let edges: Vec<(u32, u32, usize)> = edges
            .flat_map(|(u, v, k)| own(k).map(move |place| (u, v, place)))
            .collect();
        let ends: Vec<(u32, u32)> = edges.iter().map(|e| (e.0, e.1)).collect();
        let chosen = py
            .compute(|| {
                each_cost!(costs, costs => {
                    let own: Vec<_> = edges.iter().map(|e| costs[e.2]).collect();
                    ordered::kruskal(nodes, &ends, &own, maximum)
                })
            })
            .py()?;
        Ok(chosen.into_iter().map(|i| edges[i]).collect())
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.labels)
    }
}

/// The product of two numbers as Python has it.
fn times(a: Total, b: Total) -> Total {
    match (a, b) {
        (Total::Int(a), Total::Int(b)) => Total::Int(a * b),
        (a, b) => Total::Float(a.as_f64() * b.as_f64()),
    }
}

impl Lists {
    /// The sum of the costs of the parallel edges of an entry, or their number.
    fn cost_of(&self, costs: Option<Slice<'_>>, entry: usize) -> Total {
        let own = self
            .starts()
            .map_or(entry..entry + 1, |s| s[entry]..s[entry + 1]);
        match costs {
            None => Total::Int(own.len() as i128),
            Some(costs) => each_cost!(costs, costs => {
                let own = costs[own].iter().map(|&c| Total::from(c));
                own.fold(Total::default(), |a, b| a + b)
            }),
        }
    }

    /// For every node the sum of its costs, or the number of its edges, in a direction.
    fn degree_sums(&self, costs: Option<Slice<'_>>, direction: &str) -> Vec<Total> {
        let mut sums = vec![Total::default(); self.out().node_count()];
        for (u, v, k) in convert::edges(self.out(), self.directed) {
            let cost = self.cost_of(costs, k);
            if !self.directed || direction != "in" {
                sums[u as usize] = sums[u as usize] + cost;
            }
            if !self.directed || direction != "out" {
                sums[v as usize] = sums[v as usize] + cost;
            }
        }
        sums
    }

    /// The lists of the nodes in another order, in which a node has the number of its place there, and where
    /// their entries are in these lists.
    fn arranged(&self, order: &[u32]) -> core::Result<(NeighborLists, Vec<usize>)> {
        let g = self.out();
        let mut rank = vec![NO_NODE; g.node_count()];
        for (i, &v) in order.iter().enumerate() {
            g.check([v as usize])?;
            rank[v as usize] = i as u32;
        }
        let (mut offsets, mut targets, mut places) = (vec![0], Vec::new(), Vec::new());
        for &v in order {
            targets.extend(g.of(v as usize).iter().map(|&w| rank[w as usize]));
            places.extend(g.entries(v as usize));
            offsets.push(targets.len());
        }
        Ok((NeighborLists::new(offsets, targets)?, places))
    }

    fn negative_loop(&self, costs: &Costs) -> bool {
        let g = self.out();
        each_cost!(costs.out(self), costs => {
            let mut loops = (0..g.node_count()).flat_map(|v| {
                let entries = g.of(v).iter().zip(g.entries(v));
                entries.filter(move |&(&w, _)| w as usize == v).map(|(_, k)| k)
            });
            loops.any(|k| ordered::has_negative(&costs[k..=k]))
        })
    }

    fn relaxed(
        &self,
        py: Python<'_>,
        costs: &Costs,
        sources: &[u32],
        early: bool,
        reverse: bool,
    ) -> PyResult<Relaxed<Total>> {
        py.compute(|| {
            each_cost!(costs.side(self, reverse)?, costs => {
                let found = ordered::bellman_ford(self.side(reverse), costs, sources, early)?;
                core::Result::Ok(plain_relaxed(found))
            })
        })
        .py()
    }
}
