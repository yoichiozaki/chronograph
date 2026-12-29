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

/// What an iterator goes on with, None once it has ended.
type Rest<T> = Mutex<Option<T>>;

/// The next item of an iterator: what `step` finds, as `name` makes an object of it. An error ends the iterator, as it
/// ends a generator. It has lost what it was at, and whoever goes on would get the items behind the gap.
fn next<T: Send, F: Send, R>(
    py: Python<'_>,
    rest: &Rest<T>,
    step: impl FnOnce(&mut T) -> Result<Option<F>, Failure> + Send,
    name: impl FnOnce(F) -> PyResult<R>,
) -> PyResult<Option<R>> {
    let found = py
        .compute(|| lock(rest).as_mut().map_or(Ok(None), step))
        .and_then(|found| found?.map(name).transpose());
    if !matches!(found, Ok(Some(_))) {
        py.detach(|| *lock(rest) = None);
    }
    found
}

/// The nodes that a source leads to, and all of their predecessors on shortest paths.
#[pyclass(name = "_Shortest", module = "chronograph._native", frozen)]
pub(crate) struct Shortest {
    lists: Py<Lists>,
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
            predecessors: Arc::new(found),
        }))
    }

    /// The places of the nodes in the order in which they were found.
    fn places(&self) -> Vec<u32> {
        self.predecessors.nodes.clone()
    }

    /// Which one of them has a place, None if it was not found.
    fn number(&self, place: usize) -> Option<usize> {
        self.predecessors.place(place)
    }

    /// All shortest paths to one of them.
    fn paths(&self, py: Python<'_>, number: usize) -> Option<ShortestPaths> {
        let found = self.predecessors.clone();
        (number < found.nodes.len()).then(|| ShortestPaths {
            lists: self.lists.clone_ref(py),
            paths: Mutex::new(Some(ordered::ShortestPaths::new(found, number))),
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
    paths: Rest<ordered::ShortestPaths>,
}

#[pymethods]
impl ShortestPaths {
    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        let step = |paths: &mut ordered::ShortestPaths| Ok(paths.next());
        let names = self.lists.get().names(py);
        next(py, &self.paths, step, |path| names.list(&path))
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
    lists: Py<Lists>,
    source: usize,
    paths: Rest<ordered::SimplePaths>,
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
        let g = lists.get().each_edge().py()?;
        let paths = ordered::SimplePaths::new(g, source, &targets, cutoff).py()?;
        Ok(SimplePaths {
            lists,
            source,
            paths: Mutex::new(Some(paths)),
        })
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<(Bound<'py, PyList>, Vec<usize>)>> {
        let own = self.lists.get();
        let g = own.each_edge().py()?;
        let step = |paths: &mut ordered::SimplePaths| Ok(paths.next(g));
        next(py, &self.paths, step, |edges| {
            let mut path = vec![self.source as u32];
            for &k in &edges {
                let from = path[path.len() - 1] as usize;
                path.push(g.of(from)[k - g.entries(from).start]);
            }
            Ok((own.names(py).list(&path)?, edges))
        })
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
    paths: Rest<State>,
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
            paths: Mutex::new(Some(state)),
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
        let step = |state: &mut State| {
            let (out, inc) = (own.out(), own.inc());
            match (state, sides) {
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
                (State::Mixed(paths), Some((Slice::Sums(a), Slice::Sums(b)))) => {
                    paths.next_by_cost((out, a), (inc, b), python_sum)
                }
                _ => unreachable!("the state is of the type of the costs"),
            }
        };
        let names = own.names(py);
        next(py, &self.paths, step, |path| names.list(&path))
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
    cliques: Rest<ordered::Cliques>,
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
            cliques: Mutex::new(Some(found)),
        }))
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        let step = |cliques: &mut ordered::Cliques| Ok(cliques.next());
        let names = self.lists.get().names(py);
        next(py, &self.cliques, step, |clique| {
            let clique: Vec<u32> = clique.into_iter().map(|v| v as u32).collect();
            names.list(&clique)
        })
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
    cycles: Rest<Found>,
}

/// The short cycles, and the search for the others.
type Found = (std::vec::IntoIter<Vec<u32>>, ordered::SimpleCycles);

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
            cycles: Mutex::new(Some(cycles)),
        })
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        let step = |(short, more): &mut Found| {
            let cycle = short.next().map(Ok).or_else(|| more.next());
            Ok(cycle.transpose()?)
        };
        let names = self.lists.get().names(py);
        next(py, &self.cycles, step, |cycle| names.list(&cycle))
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
    sorts: Rest<ordered::TopologicalSorts>,
}

#[pymethods]
impl TopologicalSorts {
    #[new]
    fn new(lists: Py<Lists>) -> TopologicalSorts {
        let sorts = ordered::TopologicalSorts::new(lists.get().out());
        TopologicalSorts {
            lists,
            sorts: Mutex::new(Some(sorts)),
        }
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    /// One more order, or None in place of the last one if the graph has a cycle.
    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Option<Bound<'py, PyList>>>> {
        let own = self.lists.get();
        let step = |sorts: &mut ordered::TopologicalSorts| Ok(sorts.next(own.out()));
        next(py, &self.sorts, step, |sort| {
            let list = || own.names(py).list(&sort.items);
            sort.complete.then(list).transpose()
        })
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
