//! Bindings of `chronograph_core::algorithms::generators`, re-exported by
//! `chronograph.generators`. Every generator returns a new root snapshot.

use chronograph_core as core;
use core::algorithms::generators as make;
use pyo3::prelude::*;
use pyo3::types::PyTuple;

use super::{Out, ToPy, snapshot_result};
use crate::cancel::{Compute, items, sequence};
use crate::{IntoPyResult, PySnapshot, arg};

macro_rules! sized {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (n, *, directed = false))]
        fn $name(
            py: Python<'_>,
            #[pyo3(from_py_with = arg::n)] n: usize,
            directed: bool,
        ) -> PyResult<PySnapshot> {
            Ok(snapshot_result(py.compute(move || make::$name(n, directed)).py()?))
        }
    };
}

macro_rules! fixed {
    ($(#[$doc:meta])* $name:ident ($($arg:ident: $t:ty),*)) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name(
            py: Python<'_>,
            $(#[pyo3(from_py_with = arg::$arg)] $arg: $t),*
        ) -> PyResult<PySnapshot> {
            Ok(snapshot_result(py.compute(move || make::$name($($arg),*)).py()?))
        }
    };
}

sized!(
    /// ``n`` nodes without edges.
    empty_graph
);
sized!(
    /// The complete graph on ``n`` nodes.
    complete_graph
);
sized!(
    /// The cycle on ``n`` nodes.
    cycle_graph
);
sized!(
    /// The path on ``n`` nodes.
    path_graph
);
fixed!(
    /// A star: center ``"0"`` joined to ``n`` leaves.
    star_graph(n: usize)
);
fixed!(
    /// A wheel: hub ``"0"`` joined to a cycle of ``n - 1`` nodes.
    wheel_graph(n: usize)
);
fixed!(
    /// The complete bipartite graph ``K(n1, n2)``.
    complete_bipartite_graph(n1: usize, n2: usize)
);
fixed!(
    /// The Turán graph ``T(n, r)``.
    turan_graph(n: usize, r: usize)
);
fixed!(
    /// The ``m x n`` grid with nodes ``"i,j"``.
    grid_2d_graph(m: usize, n: usize)
);
fixed!(
    /// The ``n``-dimensional hypercube with bit-string nodes.
    hypercube_graph(n: usize)
);
fixed!(
    /// The ladder with ``n`` rungs.
    ladder_graph(n: usize)
);
fixed!(
    /// The circular ladder with ``n`` rungs.
    circular_ladder_graph(n: usize)
);
fixed!(
    /// Two complete graphs of ``m1`` nodes joined by a path of ``m2`` nodes.
    barbell_graph(m1: usize, m2: usize)
);
fixed!(
    /// A complete graph of ``m`` nodes joined to a path of ``n`` nodes.
    lollipop_graph(m: usize, n: usize)
);
fixed!(
    /// The full ``r``-ary tree of height ``h``.
    balanced_tree(r: usize, h: usize)
);
fixed!(
    /// The full ``r``-ary tree on ``n`` nodes.
    full_rary_tree(r: usize, n: usize)
);
fixed!(
    /// The binomial tree of order ``n``.
    binomial_tree(n: usize)
);
fixed!(
    /// Padgett's Florentine families marriage network.
    florentine_families_graph()
);
fixed!(
    /// The Petersen graph.
    petersen_graph()
);
fixed!(
    /// Krackhardt's kite.
    krackhardt_kite_graph()
);
fixed!(
    /// ``l`` disjoint cliques of ``k`` nodes.
    caveman_graph(l: usize, k: usize)
);
fixed!(
    /// The connected caveman graph of ``l`` cliques of ``k`` nodes.
    connected_caveman_graph(l: usize, k: usize)
);

/// The complete multipartite graph with parts of the given sizes.
#[pyfunction]
#[pyo3(signature = (*sizes))]
fn complete_multipartite_graph(py: Python<'_>, sizes: &Bound<'_, PyTuple>) -> PyResult<PySnapshot> {
    let sizes: Vec<usize> = arg::sizes(sizes)?;
    Ok(snapshot_result(
        py.compute(move || make::complete_multipartite_graph(&sizes))
            .py()?,
    ))
}

/// The items of a Python iterable, consumed once, each converted by `f`; an exception raised
/// by the iterable propagates.
fn collect<'py, T>(
    iter: impl Iterator<Item = PyResult<Bound<'py, PyAny>>>,
    f: impl Fn(&Bound<'py, PyAny>) -> PyResult<T>,
) -> PyResult<Vec<T>> {
    iter.map(|item| f(&item?)).collect()
}

/// The circulant graph joining ``i`` to ``i +- o (mod n)`` for every offset ``o``, which may be
/// negative.
#[pyfunction]
fn circulant_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    offsets: &Bound<'_, PyAny>,
) -> PyResult<PySnapshot> {
    // The remainder of Python has the sign of `n`.
    let offsets: Vec<usize> = collect(items(offsets)?, |x| {
        arg::to_int(x, &"an item of offsets", "an int")?
            .rem(n.max(1))?
            .extract()
    })?;
    Ok(snapshot_result(
        py.compute(move || make::circulant_graph(n, &offsets))
            .py()?,
    ))
}

/// Zachary's karate club (with Zachary's interaction counts as weights if ``weighted``).
#[pyfunction]
#[pyo3(signature = (*, weighted = false))]
fn karate_club_graph(py: Python<'_>, weighted: bool) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::karate_club_graph(weighted)).py()?,
    ))
}

/// The members of Mr. Hi's faction in the karate club, sorted.
#[pyfunction]
fn karate_club_mr_hi(py: Python<'_>) -> Out<'_> {
    make::karate_club_mr_hi().to_py(py)
}

/// Erdos-Renyi ``G(n, p)``.
#[pyfunction]
#[pyo3(signature = (n, p, *, seed = 0, directed = false))]
fn gnp_random_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::p)] p: f64,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    directed: bool,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::gnp_random_graph(n, p, seed, directed))
            .py()?,
    ))
}

/// A uniform random graph with ``n`` nodes and ``m`` edges.
#[pyfunction]
#[pyo3(signature = (n, m, *, seed = 0, directed = false))]
fn gnm_random_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::m)] m: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    directed: bool,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::gnm_random_graph(n, m, seed, directed))
            .py()?,
    ))
}

/// Barabasi-Albert preferential attachment.
#[pyfunction]
#[pyo3(signature = (n, m, *, seed = 0))]
fn barabasi_albert_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::m)] m: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::barabasi_albert_graph(n, m, seed))
            .py()?,
    ))
}

/// Holme-Kim powerlaw cluster graph: each new node gets ``m`` edges by preferential attachment,
/// those after the first closing a triangle with probability ``p``.
#[pyfunction]
#[pyo3(signature = (n, m, p, *, seed = 0))]
fn powerlaw_cluster_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::m)] m: usize,
    #[pyo3(from_py_with = arg::p)] p: f64,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::powerlaw_cluster_graph(n, m, p, seed))
            .py()?,
    ))
}

/// Watts-Strogatz small world.
#[pyfunction]
#[pyo3(signature = (n, k, p, *, seed = 0))]
fn watts_strogatz_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::k)] k: usize,
    #[pyo3(from_py_with = arg::p)] p: f64,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::watts_strogatz_graph(n, k, p, seed))
            .py()?,
    ))
}

/// Newman-Watts-Strogatz small world.
#[pyfunction]
#[pyo3(signature = (n, k, p, *, seed = 0))]
fn newman_watts_strogatz_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::k)] k: usize,
    #[pyo3(from_py_with = arg::p)] p: f64,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::newman_watts_strogatz_graph(n, k, p, seed))
            .py()?,
    ))
}

/// A random ``d``-regular graph on ``n`` nodes, all of them (almost exactly) equally likely.
#[pyfunction]
#[pyo3(signature = (d, n, *, seed = 0))]
fn random_regular_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::d)] d: usize,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::random_regular_graph(d, n, seed))
            .py()?,
    ))
}

/// Stochastic block model with block ``sizes`` and edge probabilities ``p``.
#[pyfunction]
#[pyo3(signature = (sizes, p, *, seed = 0, directed = false))]
fn stochastic_block_model(
    py: Python<'_>,
    sizes: &Bound<'_, PyAny>,
    p: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    directed: bool,
) -> PyResult<PySnapshot> {
    let sizes: Vec<usize> = collect(sequence(sizes, "an ordered iterable of sizes")?, |x| {
        arg::read(x, &"an item of sizes")
    })?;
    let p: Vec<Vec<f64>> = collect(sequence(p, "an ordered iterable of rows")?, |row| {
        collect(
            sequence(row, "an ordered iterable of probabilities")?,
            |x| arg::read(x, &"a probability in p"),
        )
    })?;
    Ok(snapshot_result(
        py.compute(move || make::stochastic_block_model(&sizes, &p, seed, directed))
            .py()?,
    ))
}

/// Planted partition: ``l`` groups of ``k`` nodes.
#[pyfunction]
#[pyo3(signature = (l, k, p_in, p_out, *, seed = 0))]
fn planted_partition_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::l)] l: usize,
    #[pyo3(from_py_with = arg::k)] k: usize,
    #[pyo3(from_py_with = arg::p_in)] p_in: f64,
    #[pyo3(from_py_with = arg::p_out)] p_out: f64,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::planted_partition_graph(l, k, p_in, p_out, seed))
            .py()?,
    ))
}

/// Random geometric graph in the unit square.
#[pyfunction]
#[pyo3(signature = (n, radius, *, seed = 0))]
fn random_geometric_graph(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::radius)] radius: f64,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::random_geometric_graph(n, radius, seed))
            .py()?,
    ))
}

/// A random tournament on ``n`` nodes.
#[pyfunction]
#[pyo3(signature = (n, *, seed = 0))]
fn random_tournament(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::random_tournament(n, seed)).py()?,
    ))
}

/// A uniformly random labeled tree (random Prufer sequence).
#[pyfunction]
#[pyo3(signature = (n, *, seed = 0))]
fn random_labeled_tree(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::n)] n: usize,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> PyResult<PySnapshot> {
    Ok(snapshot_result(
        py.compute(move || make::random_labeled_tree(n, seed))
            .py()?,
    ))
}

/// Degrees from a Python iterable; `None` if some int among them is no degree of any graph
/// (negative, or beyond the largest graph).
fn degrees(obj: &Bound<'_, PyAny>) -> PyResult<Option<Vec<usize>>> {
    let degrees = collect(sequence(obj, "an ordered iterable of degrees")?, |x| {
        arg::int::<usize>(x, &"a degree")
    })?;
    Ok(degrees.into_iter().collect())
}

/// A graph with the given degree sequence (Havel-Hakimi).
#[pyfunction]
fn havel_hakimi_graph(py: Python<'_>, degree_sequence: &Bound<'_, PyAny>) -> PyResult<PySnapshot> {
    let degrees = degrees(degree_sequence)?
        .ok_or_else(|| core::Error::InvalidArgument("the degree sequence is not graphical".into()));
    let degrees = degrees.py()?;
    Ok(snapshot_result(
        py.compute(move || make::havel_hakimi_graph(&degrees))
            .py()?,
    ))
}

/// Whether a degree sequence is realizable by a simple graph (Erdos-Gallai).
#[pyfunction]
fn is_graphical(py: Python<'_>, sequence: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(match degrees(sequence)? {
        Some(d) => py.compute(move || make::is_graphical(&d))?,
        None => false,
    })
}

/// Registers the functions of this module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($f:ident),* $(,)?) => {$(m.add_function(wrap_pyfunction!($f, m)?)?;)*};
    }
    add!(
        empty_graph,
        complete_graph,
        cycle_graph,
        path_graph,
        star_graph,
        wheel_graph,
        complete_bipartite_graph,
        complete_multipartite_graph,
        turan_graph,
        circulant_graph,
        grid_2d_graph,
        hypercube_graph,
        ladder_graph,
        circular_ladder_graph,
        barbell_graph,
        lollipop_graph,
        balanced_tree,
        full_rary_tree,
        binomial_tree,
        karate_club_graph,
        karate_club_mr_hi,
        florentine_families_graph,
        petersen_graph,
        krackhardt_kite_graph,
        caveman_graph,
        connected_caveman_graph,
        gnp_random_graph,
        gnm_random_graph,
        barabasi_albert_graph,
        powerlaw_cluster_graph,
        watts_strogatz_graph,
        newman_watts_strogatz_graph,
        random_regular_graph,
        stochastic_block_model,
        planted_partition_graph,
        random_geometric_graph,
        random_labeled_tree,
        random_tournament,
        havel_hakimi_graph,
        is_graphical,
    );
    Ok(())
}
