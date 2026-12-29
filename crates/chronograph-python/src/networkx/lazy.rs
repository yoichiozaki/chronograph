//! Iterators over paths that are found one at a time: there can be more of them than anybody waits for.

use std::sync::{Arc, Mutex, MutexGuard};

use chronograph_core as core;
use core::algorithms::ordered;
use pyo3::gc::{PyTraverseError, PyVisit};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};

use super::costs::{Costs, each_cost};
use super::{Lists, number};
use crate::cancel::{Compute, Failure, program};
use crate::{IntoPyResult, cannot_pickle};

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// The nodes that a source leads to, and all of their predecessors on shortest paths.
#[pyclass(name = "_Shortest", module = "chronograph._native", frozen)]
pub(crate) struct Shortest {
    lists: Py<Lists>,
    source: u32,
    predecessors: Arc<ordered::Predecessors>,
}

#[pymethods]
impl Shortest {
    /// By ``costs`` or, without them, by the number of edges; None if there is a cycle of negative cost.
    #[staticmethod]
    #[pyo3(signature = (lists, costs, source, *, bellman_ford = false))]
    fn of(
        py: Python<'_>,
        lists: Py<Lists>,
        costs: Option<PyRef<'_, Costs>>,
        source: u32,
        bellman_ford: bool,
    ) -> PyResult<Option<Shortest>> {
        let own = lists.get();
        let costs = costs.as_deref().map(|costs| costs.out(own));
        let (g, start) = (own.out(), source as usize);
        let found = py
            .compute(|| {
                let Some(costs) = costs else {
                    let (found, _) = ordered::bfs_all_predecessors(g, start, None)?;
                    return core::Result::Ok(Some(found));
                };
                each_cost!(costs, costs => if bellman_ford {
                    let found = ordered::bellman_ford(g, costs, &[source], false)?;
                    Ok(found.negative_cycle.is_none().then_some(found.predecessors))
                } else {
                    Ok(Some(ordered::dijkstra_all_predecessors(g, costs, start, None)?.0))
                })
            })
            .py()?;
        Ok(found.map(|found| Shortest {
            lists,
            source,
            predecessors: Arc::new(found),
        }))
    }

    /// The places of the nodes in the order in which they were found.
    fn places(&self) -> Vec<u32> {
        self.predecessors.nodes.clone()
    }

    /// All shortest paths to the node at a place, None if there is none.
    fn paths(&self, py: Python<'_>, place: usize) -> Option<ShortestPaths> {
        let found = self.predecessors.clone();
        let paths = ordered::ShortestPaths::new(found, &[self.source], place)?;
        Some(ShortestPaths {
            lists: self.lists.clone_ref(py),
            paths: Mutex::new(paths),
        })
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.lists)
    }
}

/// The shortest paths from a source to a node, one at a time.
#[pyclass(name = "_ShortestPaths", module = "chronograph._native", frozen)]
pub(crate) struct ShortestPaths {
    lists: Py<Lists>,
    paths: Mutex<ordered::ShortestPaths>,
}

#[pymethods]
impl ShortestPaths {
    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        let path = py.compute(|| lock(&self.paths).next())?;
        let names = self.lists.get().names(py);
        path.map(|path| names.list(&path)).transpose()
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.lists)
    }
}

/// All simple paths from a node to any of some others. A path is the places of its nodes, and those of its
/// (parallel) edges.
#[pyclass(name = "_SimplePaths", module = "chronograph._native", frozen)]
pub(crate) struct SimplePaths {
    /// Of a multigraph with an entry for every parallel edge, else those of the graph.
    lists: Py<Lists>,
    parallel: Option<ordered::NeighborLists>,
    source: usize,
    paths: Mutex<ordered::SimplePaths>,
}

#[pymethods]
impl SimplePaths {
    #[new]
    #[pyo3(signature = (lists, source, targets, cutoff = None))]
    fn new(
        lists: Py<Lists>,
        source: usize,
        targets: Vec<u32>,
        cutoff: Option<usize>,
    ) -> PyResult<SimplePaths> {
        let own = lists.get();
        let g = own.out();
        let paths = ordered::SimplePaths::new(g, source, &targets, cutoff).py()?;
        let parallel = own.starts().map(|starts| {
            let (mut offsets, mut to) = (vec![0], Vec::new());
            for v in 0..g.node_count() {
                for (&w, k) in g.of(v).iter().zip(g.entries(v)) {
                    to.extend(std::iter::repeat_n(w, starts[k + 1] - starts[k]));
                }
                offsets.push(to.len());
            }
            ordered::NeighborLists::new(offsets, to)
        });
        Ok(SimplePaths {
            parallel: parallel.transpose().py()?,
            lists,
            source,
            paths: Mutex::new(paths),
        })
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<(Bound<'py, PyList>, Vec<usize>)>> {
        let own = self.lists.get();
        let g = self
            .parallel
            .as_ref()
            .map_or(own.out(), |lists| lists.view());
        let Some(edges) = py.compute(|| lock(&self.paths).next(g))? else {
            return Ok(None);
        };
        let mut path = vec![self.source as u32];
        for &k in &edges {
            let from = path[path.len() - 1] as usize;
            path.push(g.of(from)[k - g.entries(from).start]);
        }
        Ok(Some((own.names(py).list(&path)?, edges)))
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.lists)
    }
}

/// The simple paths between two nodes, the shortest first.
#[pyclass(name = "_CheapestPaths", module = "chronograph._native", frozen)]
pub(crate) struct CheapestPaths {
    lists: Py<Lists>,
    costs: Option<Py<Costs>>,
    paths: Mutex<State>,
}

enum State {
    Hops(ordered::CheapestPaths<u64>),
    Whole(ordered::CheapestPaths<i128>),
    Real(ordered::CheapestPaths<f64>),
    Mixed(ordered::CheapestPaths<ordered::Total>),
}

#[pymethods]
impl CheapestPaths {
    #[new]
    #[pyo3(signature = (lists, costs, source, target))]
    fn new(
        py: Python<'_>,
        lists: Py<Lists>,
        costs: Option<Py<Costs>>,
        source: usize,
        target: usize,
    ) -> PyResult<CheapestPaths> {
        use super::costs::Slice;
        let own = lists.get();
        let (g, directed) = (own.out(), own.directed);
        let state = match costs.as_ref().map(|costs| costs.bind(py).get().out(own)) {
            None => State::Hops(ordered::CheapestPaths::new(g, directed, source, target).py()?),
            Some(Slice::Unsigned(_) | Slice::Signed(_)) => {
                State::Whole(ordered::CheapestPaths::new(g, directed, source, target).py()?)
            }
            Some(Slice::Real(_)) => {
                State::Real(ordered::CheapestPaths::new(g, directed, source, target).py()?)
            }
            Some(Slice::Mixed(_) | Slice::Sums(_)) => {
                State::Mixed(ordered::CheapestPaths::new(g, directed, source, target).py()?)
            }
        };
        Ok(CheapestPaths {
            lists,
            costs,
            paths: Mutex::new(state),
        })
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        use super::costs::Slice;
        let own = self.lists.get();
        let costs = self.costs.as_ref().map(|costs| costs.get());
        let sides = match costs {
            None => None,
            Some(costs) => Some((costs.out(own), costs.inc(own).py()?)),
        };
        let path = py.compute(|| {
            let (out, inc) = (own.out(), own.inc());
            match (&mut *lock(&self.paths), sides) {
                (State::Hops(paths), _) => Ok(paths.next_by_hops(out, inc)?),
                (State::Whole(paths), Some((Slice::Unsigned(a), Slice::Unsigned(b)))) => paths
                    .next_by_cost((out, a), (inc, b), |costs| {
                        Ok::<_, Failure>(costs.iter().map(|&c| i128::from(c)).sum())
                    }),
                (State::Whole(paths), Some((Slice::Signed(a), Slice::Signed(b)))) => paths
                    .next_by_cost((out, a), (inc, b), |costs| {
                        Ok::<_, Failure>(costs.iter().map(|&c| i128::from(c)).sum())
                    }),
                (State::Real(paths), Some((Slice::Real(a), Slice::Real(b)))) => {
                    paths.next_by_cost((out, a), (inc, b), |costs| {
                        let sum = python_sum(costs)?;
                        Ok(sum.as_f64())
                    })
                }
                (State::Mixed(paths), Some((Slice::Mixed(a), Slice::Mixed(b)))) => {
                    paths.next_by_cost((out, a), (inc, b), python_sum)
                }
                _ => Ok(None),
            }
        })?;
        let names = own.names(py);
        path?.map(|path| names.list(&path)).transpose()
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.lists)
    }
}

/// The maximal cliques of an undirected graph, one at a time.
#[pyclass(name = "_Cliques", module = "chronograph._native", frozen)]
pub(crate) struct Cliques {
    lists: Py<Lists>,
    cliques: Mutex<ordered::Cliques>,
}

#[pymethods]
impl Cliques {
    /// All of them, or those that contain the nodes at some places; None if these are no clique.
    #[staticmethod]
    #[pyo3(signature = (lists, nodes = None))]
    fn of(py: Python<'_>, lists: Py<Lists>, nodes: Option<Vec<usize>>) -> PyResult<Option<Self>> {
        let own = lists.get();
        let nodes = nodes.unwrap_or_default();
        own.out().check(nodes.iter().copied()).py()?;
        let found = py.compute(|| ordered::CliqueSearch::new(own.out()).with(&nodes))?;
        Ok(found.map(|found| Cliques {
            lists,
            cliques: Mutex::new(found),
        }))
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        let Some(clique) = py.compute(|| lock(&self.cliques).next())? else {
            return Ok(None);
        };
        let clique: Vec<u32> = clique.into_iter().map(|v| v as u32).collect();
        self.lists.get().names(py).list(&clique).map(Some)
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.lists)
    }
}

/// The simple cycles of a graph, one at a time: self-loops first, then pairs of nodes with parallel edges, if the graph
/// is undirected.
#[pyclass(name = "_Cycles", module = "chronograph._native", frozen)]
pub(crate) struct Cycles {
    lists: Py<Lists>,
    cycles: Mutex<(std::vec::IntoIter<Vec<u32>>, ordered::SimpleCycles)>,
}

#[pymethods]
impl Cycles {
    /// Those with at most ``limit`` nodes.
    #[new]
    #[pyo3(signature = (lists, limit = None))]
    fn new(py: Python<'_>, lists: Py<Lists>, limit: Option<usize>) -> PyResult<Cycles> {
        let own = lists.get();
        let cycles = py
            .compute(|| {
                let g = own.out();
                let mut short = Vec::new();
                if limit != Some(0) {
                    let loops = (0..g.node_count()).filter(|&v| g.of(v).contains(&(v as u32)));
                    short.extend(loops.map(|v| vec![v as u32]));
                }
                let starts = own.starts().filter(|_| !own.directed);
                if let Some(starts) = starts.filter(|_| limit.is_none_or(|limit| limit > 1)) {
                    for u in 0..g.node_count() {
                        let entries = g.of(u).iter().zip(g.entries(u));
                        let own = entries
                            .filter(|&(&v, k)| (v as usize) < u && starts[k + 1] - starts[k] > 1);
                        short.extend(own.map(|(&v, _)| vec![u as u32, v]));
                    }
                }
                let more = ordered::SimpleCycles::new(g, own.directed, limit)?;
                core::Result::Ok((short.into_iter(), more))
            })
            .py()?;
        Ok(Cycles {
            lists,
            cycles: Mutex::new(cycles),
        })
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        let cycle = py.compute(|| {
            let (short, more) = &mut *lock(&self.cycles);
            short.next().map(Ok).or_else(|| more.next())
        })?;
        let names = self.lists.get().names(py);
        cycle.map(|cycle| names.list(&cycle.py()?)).transpose()
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.lists)
    }
}

/// The topological orders of a directed graph, one at a time.
#[pyclass(name = "_TopologicalSorts", module = "chronograph._native", frozen)]
pub(crate) struct TopologicalSorts {
    lists: Py<Lists>,
    sorts: Mutex<ordered::TopologicalSorts>,
}

#[pymethods]
impl TopologicalSorts {
    #[new]
    fn new(lists: Py<Lists>) -> TopologicalSorts {
        let sorts = ordered::TopologicalSorts::new(lists.get().out());
        TopologicalSorts {
            lists,
            sorts: Mutex::new(sorts),
        }
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    /// One more order, or None in place of the last one if the graph has a cycle.
    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Option<Bound<'py, PyList>>>> {
        let own = self.lists.get();
        let Some(sort) = py.compute(|| lock(&self.sorts).next(own.out()))? else {
            return Ok(None);
        };
        if !sort.complete {
            return Ok(Some(None));
        }
        own.names(py).list(&sort.items).map(|list| Some(Some(list)))
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.lists)
    }
}

/// What the function `sum` of Python makes of costs: how it rounds depends on its version, and which of two paths
/// comes first can depend on that.
fn python_sum<C: ordered::Cost + Into<ordered::Total>>(
    costs: &[C],
) -> Result<ordered::Total, Failure> {
    program(|py| {
        let list = PyList::empty(py);
        for &cost in costs {
            list.append(number(py, cost.into())?)?;
        }
        let sum = py.import("builtins")?.getattr("sum")?;
        super::methods::total(&sum.call1(PyTuple::new(py, [list])?)?)
    })
}
