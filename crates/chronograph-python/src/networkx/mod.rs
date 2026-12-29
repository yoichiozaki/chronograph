//! What `chronograph._networkx`, the backend of NetworkX, does natively.
//!
//! [`Lists`] holds the neighbor lists of a NetworkX graph, or reads those of a version, and
//! [`Costs`](costs::Costs) what its edges cost. On them run the searches of
//! `chronograph_core::algorithms::ordered`, which choose as NetworkX does. These methods take nodes as
//! places in the order of the graph, and their results name them as Python has them.

use std::sync::{Arc, OnceLock};

use chronograph_core as core;
use core::algorithms::CompressedAdjacency;
use core::algorithms::ordered::{NeighborLists, Neighbors, Total};
use pyo3::IntoPyObjectExt;
use pyo3::PyTypeInfo;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySet, PyString, PyTuple};

use crate::cancel::Objects;

mod convert;
mod copy;
mod costs;
mod edges;
mod lazy;
mod library;
mod methods;

/// The neighbor lists of a graph for ``chronograph._networkx``.
#[pyclass(name = "_Lists", module = "chronograph._native", frozen)]
pub(crate) struct Lists {
    #[pyo3(get)]
    directed: bool,
    #[pyo3(get)]
    multigraph: bool,
    /// The nodes of a NetworkX graph. A version has its IDs.
    labels: Option<Py<PyList>>,
    sides: Sides,
    parallel: Option<Parallel>,
    opposite: OnceLock<Vec<usize>>,
    loops: OnceLock<usize>,
    spread: OnceLock<NeighborLists>,
}

/// The parallel edges of a multigraph.
struct Parallel {
    /// Where those of every outgoing entry begin among all of them.
    starts: Vec<usize>,
    /// What a version knows of them, by place.
    records: Vec<core::ParallelEdge>,
}

enum Sides {
    Networkx {
        out: NeighborLists,
        /// Of a directed graph.
        inc: Option<NeighborLists>,
    },
    Version(CompressedAdjacency),
}

impl Lists {
    fn out(&self) -> Neighbors<'_> {
        match &self.sides {
            Sides::Networkx { out, .. } => out.view(),
            Sides::Version(rows) => rows.out_view(),
        }
    }

    fn inc(&self) -> Neighbors<'_> {
        match &self.sides {
            Sides::Networkx { out, inc } => inc.as_ref().unwrap_or(out).view(),
            Sides::Version(rows) => rows.in_view(),
        }
    }

    fn side(&self, reverse: bool) -> Neighbors<'_> {
        if reverse { self.inc() } else { self.out() }
    }

    /// The incoming lists of a directed graph.
    fn incoming(&self) -> Option<Neighbors<'_>> {
        self.directed.then(|| self.inc())
    }

    /// Where the parallel edges of every entry begin, for a multigraph.
    fn starts(&self) -> Option<&[usize]> {
        self.parallel.as_ref().map(|p| p.starts.as_slice())
    }

    /// How many parallel edges an outgoing entry stands for.
    fn parallel_at(&self, entry: usize) -> usize {
        self.starts()
            .map_or(1, |starts| starts[entry + 1] - starts[entry])
    }

    /// The outgoing lists with an entry for every parallel edge.
    fn each_edge(&self) -> core::Result<Neighbors<'_>> {
        let g = self.out();
        let Some(starts) = self.starts() else {
            return Ok(g);
        };
        if let Some(known) = self.spread.get() {
            return Ok(known.view());
        }
        let (mut offsets, mut to) = (vec![0], Vec::with_capacity(starts[starts.len() - 1]));
        for v in 0..g.node_count() {
            for (&w, k) in g.of(v).iter().zip(g.entries(v)) {
                to.extend(std::iter::repeat_n(w, self.parallel_at(k)));
            }
            offsets.push(to.len());
        }
        let made = NeighborLists::new(offsets, to)?;
        Ok(self.spread.get_or_init(|| made).view())
    }

    /// For every incoming entry the outgoing one of the same edge.
    fn opposite(&self) -> core::Result<&[usize]> {
        if let Some(known) = self.opposite.get() {
            return Ok(known);
        }
        let found = self.inc().opposites(self.out())?;
        Ok(self.opposite.get_or_init(|| found))
    }

    fn names<'a, 'py>(&'a self, py: Python<'py>) -> Names<'a, 'py> {
        let known = match (&self.labels, &self.sides) {
            (Some(labels), _) => Known::Labels(labels.bind(py)),
            (None, Sides::Version(rows)) => Known::Ids(rows.ids()),
            (None, Sides::Networkx { .. }) => Known::Ids(&[]),
        };
        Names {
            py,
            known,
            objects: Objects::default(),
        }
    }
}

enum Known<'a, 'py> {
    Labels(&'a Bound<'py, PyList>),
    Ids(&'a [Arc<str>]),
}

/// Makes the Python objects of results that name nodes, with a look for signals and tokens now and then.
struct Names<'a, 'py> {
    py: Python<'py>,
    known: Known<'a, 'py>,
    objects: Objects,
}

impl<'py> Names<'_, 'py> {
    fn one(&self, v: u32) -> PyResult<Bound<'py, PyAny>> {
        self.objects.next(self.py)?;
        match self.known {
            Known::Labels(labels) => labels.get_item(v as usize),
            Known::Ids(ids) => Ok(PyString::new(self.py, &ids[v as usize]).into_any()),
        }
    }

    fn list<'a>(&self, nodes: impl IntoIterator<Item = &'a u32>) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(self.py);
        for &v in nodes {
            list.append(self.one(v)?)?;
        }
        Ok(list)
    }

    fn set(&self, nodes: &[u32]) -> PyResult<Bound<'py, PySet>> {
        let set = PySet::empty(self.py)?;
        for &v in nodes {
            set.add(self.one(v)?)?;
        }
        Ok(set)
    }

    fn pair(&self, (u, v): (u32, u32)) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(self.py, [self.one(u)?, self.one(v)?])
    }

    /// A list of what `make` makes of each item.
    fn each<T: Copy, P: PyTypeInfo>(
        &self,
        items: &[T],
        make: impl Fn(&Self, T) -> PyResult<Bound<'py, P>>,
    ) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(self.py);
        for &item in items {
            list.append(make(self, item)?)?;
        }
        Ok(list)
    }

    fn lists(&self, parts: &[Vec<u32>]) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(self.py);
        for part in parts {
            list.append(self.list(part)?)?;
        }
        Ok(list)
    }

    fn sets(&self, parts: &[Vec<u32>]) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(self.py);
        for part in parts {
            list.append(self.set(part)?)?;
        }
        Ok(list)
    }

    /// A dict of nodes and what `make` makes of each value.
    fn dict<T, P: PyTypeInfo>(
        &self,
        items: impl IntoIterator<Item = (u32, T)>,
        make: impl Fn(&Self, T) -> PyResult<Bound<'py, P>>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let dict = PyDict::new(self.py);
        for (v, value) in items {
            dict.set_item(self.one(v)?, make(self, value)?)?;
        }
        Ok(dict)
    }

    /// A dict of nodes and their distances.
    fn distances<S: Into<Total>>(
        &self,
        items: impl IntoIterator<Item = (u32, S)>,
    ) -> PyResult<Bound<'py, PyDict>> {
        self.dict(items, |names, x| number(names.py, x.into()))
    }
}

/// A sum of costs as Python has it.
fn number(py: Python<'_>, x: Total) -> PyResult<Bound<'_, PyAny>> {
    match x {
        Total::Float(x) => x.into_bound_py_any(py),
        Total::Int(x) => match i64::try_from(x) {
            Ok(x) => x.into_bound_py_any(py),
            Err(_) => x.into_bound_py_any(py),
        },
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Lists>()?;
    m.add_class::<costs::Attribute>()?;
    m.add_class::<costs::Costs>()?;
    m.add_class::<lazy::Shortest>()?;
    m.add_class::<lazy::ShortestPaths>()?;
    m.add_class::<lazy::SimplePaths>()?;
    m.add_class::<lazy::CheapestPaths>()?;
    m.add_class::<lazy::Cliques>()?;
    m.add_class::<lazy::Cycles>()?;
    m.add_class::<lazy::TopologicalSorts>()?;
    library::register(m)?;
    copy::register(m)
}
