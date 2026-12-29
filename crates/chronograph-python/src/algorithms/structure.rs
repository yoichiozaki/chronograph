//! Bindings of clustering, link prediction, statistics, DAGs, cycles, trees, matchings,
//! bipartite graphs, cliques, coloring, covers, cohesive subgraphs, flows and cuts.

use std::collections::HashMap;

use chronograph_core as core;
use core::algorithms as alg;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyInt, PyMapping, PyString};

use super::{
    Out, ToPy, edge_mapping, ids, node_mapping, one_or_many, opt_id, pair_refs, pairs, refs,
    snapshot_result,
};
use crate::cancel::{Compute, dict};
use crate::{IntoPyResult, PySnapshot, arg, check_id, exc};

macro_rules! plain {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g)).py()?.to_py(py)
        }
    };
}

macro_rules! infallible {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g))?.to_py(py)
        }
    };
}

macro_rules! with_nodes {
    ($(#[$doc:meta])* $name:ident, $arg:literal) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            nodes: &Bound<'_, PyAny>,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let v = ids(nodes, $arg)?;
            py.compute(move || alg::$name(&g, &refs(&v))).py()?.to_py(py)
        }
    };
}

macro_rules! weighted {
    ($(#[$doc:meta])* $name:ident, $default:tt) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, *, weighted = $default))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            weighted: bool,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g, weighted)).py()?.to_py(py)
        }
    };
}

macro_rules! optional_k {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, k = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            #[pyo3(from_py_with = arg::k)] k: Option<usize>,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            py.compute(move || alg::$name(&g, k)).py()?.to_py(py)
        }
    };
}

macro_rules! optional_node {
    ($(#[$doc:meta])* $name:ident, $arg:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, $arg = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            $arg: Option<&Bound<'_, PyAny>>,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let v = opt_id($arg, stringify!($arg))?;
            py.compute(move || alg::$name(&g, v.as_deref())).py()?.to_py(py)
        }
    };
}

/// A matching given as (u, v) pairs or as a mapping {u: v} (both orientations collapse).
fn matching_pairs(obj: &Bound<'_, PyAny>) -> PyResult<Vec<(String, String)>> {
    if obj.cast::<PyMapping>().is_ok() {
        let mut seen = std::collections::BTreeSet::new();
        for (a, b) in node_mapping(obj, "matching", |_, v| check_id(&v, "v"))? {
            seen.insert(if a <= b { (a, b) } else { (b, a) });
        }
        return Ok(seen.into_iter().collect());
    }
    pairs(obj)
}

// ---------------------------------------------------------------------------------------------
// Clustering

/// ``{node: number of triangles}`` of an undirected graph (self-loops ignored).
#[pyfunction]
#[pyo3(name = "triangles")]
fn static_triangles<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::triangles(&g)).py()?.to_py(py)
}

/// Local clustering coefficient of every node (Onnela weighted variant when ``weighted``;
/// Fagiolo's for directed graphs).
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = false))]
fn clustering<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>, weighted: bool) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::clustering(&g, weighted))?.to_py(py)
}

/// Mean clustering coefficient (over nodes with nonzero coefficient unless ``count_zeros``).
#[pyfunction]
#[pyo3(signature = (snapshot, *, weighted = false, count_zeros = true))]
fn average_clustering(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    weighted: bool,
    count_zeros: bool,
) -> PyResult<f64> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::average_clustering(&g, weighted, count_zeros))
        .py()
}

plain!(
    /// Three times the number of triangles over the number of connected triples.
    transitivity
);
plain!(
    /// Square clustering coefficient of every node.
    square_clustering
);
plain!(
    /// ``{node: {k: number of incident edges in k triangles}}``.
    generalized_degree
);
plain!(
    /// Unnormalized rich-club coefficient ``{k: phi(k)}``.
    rich_club_coefficient
);

/// Mean degree of each node's neighbors.
#[pyfunction]
#[pyo3(signature = (snapshot, *, source = "out", target = "out", weighted = false))]
fn average_neighbor_degree<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &str,
    target: &str,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, t) = (source.to_owned(), target.to_owned());
    py.compute(move || alg::average_neighbor_degree(&g, &s, &t, weighted))
        .py()?
        .to_py(py)
}

/// Average degree connectivity ``{k: mean neighbor degree of degree-k nodes}``.
#[pyfunction]
#[pyo3(signature = (snapshot, *, source = "in+out", target = "in+out", weighted = false))]
fn average_degree_connectivity<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &str,
    target: &str,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, t) = (source.to_owned(), target.to_owned());
    py.compute(move || alg::average_degree_connectivity(&g, &s, &t, weighted))
        .py()?
        .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Link prediction and similarity

/// Common neighbors of ``u`` and ``v``, sorted.
#[pyfunction]
fn common_neighbors<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    u: &Bound<'_, PyAny>,
    v: &Bound<'_, PyAny>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (a, b) = (check_id(u, "u")?, check_id(v, "v")?);
    py.compute(move || alg::common_neighbors(&g, &a, &b))
        .py()?
        .to_py(py)
}

macro_rules! pair_scores {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, pairs = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            pairs: Option<&Bound<'_, PyAny>>,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let p = pairs.map(self::pairs).transpose()?;
            py.compute(move || {
                let r = p.as_deref().map(pair_refs);
                alg::$name(&g, r.as_deref())
            })
            .py()?
            .to_py(py)
        }
    };
}

pair_scores!(
    /// ``[(u, v, score)]``: Jaccard coefficient of the pairs (default: all non-adjacent pairs).
    jaccard_coefficient
);
pair_scores!(
    /// ``[(u, v, score)]``: Adamic-Adar index. A pair ``(u, u)`` raises ``InvalidValueError`` if ``u`` has a
    /// neighbor of degree 1.
    adamic_adar_index
);
pair_scores!(
    /// ``[(u, v, score)]``: resource allocation index.
    resource_allocation_index
);
pair_scores!(
    /// ``[(u, v, score)]``: preferential attachment score.
    preferential_attachment
);

/// ``[(u, v, score)]``: common-neighbor and centrality based score (CCPA).
#[pyfunction]
#[pyo3(signature = (snapshot, pairs = None, *, alpha = 0.8))]
fn common_neighbor_centrality<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    pairs: Option<&Bound<'_, PyAny>>,
    #[pyo3(from_py_with = arg::alpha)] alpha: f64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let p = pairs.map(self::pairs).transpose()?;
    py.compute(move || {
        let r = p.as_deref().map(pair_refs);
        alg::common_neighbor_centrality(&g, r.as_deref(), alpha)
    })
    .py()?
    .to_py(py)
}

/// SimRank similarity: ``{u: {v: s}}``, ``{v: s}`` for a ``source``, ``{u: s}`` (the column
/// of ``target``) for a ``target`` alone, or a float for a ``source`` and ``target``.
#[pyfunction]
#[pyo3(signature = (snapshot, source = None, target = None, *, importance_factor = 0.9, max_iterations = 1000, tolerance = 1e-4, weighted = false))]
#[allow(clippy::too_many_arguments)]
fn simrank_similarity<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: Option<&Bound<'_, PyAny>>,
    target: Option<&Bound<'_, PyAny>>,
    #[pyo3(from_py_with = arg::importance_factor)] importance_factor: f64,
    #[pyo3(from_py_with = arg::max_iterations)] max_iterations: u32,
    #[pyo3(from_py_with = arg::tolerance)] tolerance: f64,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, t) = (opt_id(source, "source")?, opt_id(target, "target")?);
    let one = (s.is_some(), t.is_some());
    let found = py
        .compute(move || {
            alg::simrank_similarity_of(
                &g,
                s.as_deref(),
                t.as_deref(),
                importance_factor,
                max_iterations,
                tolerance,
                weighted,
            )
        })
        .py()?;
    match one {
        (false, false) => found.to_py(py),
        (true, false) => found.into_values().next().to_py(py),
        (true, true) => found
            .into_values()
            .flat_map(|row| row.into_values())
            .next()
            .to_py(py),
        (false, true) => {
            let column = |(u, row): (_, alg::NodeMap<f64>)| Some((u, row.into_values().next()?));
            let column: alg::NodeMap<f64> = found.into_iter().filter_map(column).collect();
            column.to_py(py)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Statistics

infallible!(
    /// Edge density.
    density
);
infallible!(
    /// ``histogram[d]`` = number of nodes of degree d.
    degree_histogram
);

/// Degree assortativity coefficient: the Pearson correlation of the degrees at the two ends of
/// every edge, from their exact differences; NaN if undefined.
#[pyfunction]
#[pyo3(signature = (snapshot, *, x = "out", y = "in", weighted = false))]
fn degree_assortativity_coefficient(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    x: &str,
    y: &str,
    weighted: bool,
) -> PyResult<f64> {
    let g = snapshot.inner.clone();
    let (a, b) = (x.to_owned(), y.to_owned());
    py.compute(move || alg::degree_assortativity_coefficient(&g, &a, &b, weighted))
        .py()
}

/// `NodeNotFound` for the smallest key of `values` that is no node of `g`.
fn known<T>(g: &core::Snapshot, values: &HashMap<String, T>) -> core::Result<()> {
    let unknown = values.keys().filter(|id| {
        core::cancel::poll();
        !g.has_node(id)
    });
    match unknown.min() {
        Some(id) => Err(core::Error::NodeNotFound(id.clone())),
        None => Ok(()),
    }
}

/// Numeric assortativity: the Pearson correlation of the ``values`` (a mapping from node to
/// number) at the two ends of every edge; NaN if undefined. Edges at a node without a value do not
/// count. For plain integers the differences are taken exactly; other mappings are read as floats.
#[pyfunction]
fn numeric_assortativity_coefficient(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    values: &Bound<'_, PyAny>,
) -> PyResult<f64> {
    enum Measurement {
        Integer(core::BigInt),
        Float(f64),
    }
    let items = node_mapping(values, "values", |_, v| {
        if v.is_exact_instance_of::<PyInt>() {
            crate::lp::int_to_big(&v).map(Measurement::Integer)
        } else {
            arg::read(&v, &"a value in values").map(Measurement::Float)
        }
    })?;
    let mut integers = HashMap::new();
    let mut map = HashMap::new();
    for (id, value) in items {
        match value {
            Measurement::Integer(x) => {
                integers.insert(id, x);
            }
            Measurement::Float(x) => {
                map.insert(id, x);
            }
        }
    }
    let g = snapshot.inner.clone();
    if map.is_empty() {
        return py
            .compute(move || {
                known(&g, &integers)?;
                Ok(alg::integer_assortativity_coefficient(&g, &integers))
            })
            .py();
    }
    for (id, x) in integers {
        let value = x.to_f64();
        if !value.is_finite() {
            return Err(exc::LimitExceededError::new_err((
                "a value in values must be in the range of a float",
            )));
        }
        map.insert(id, value);
    }
    py.compute(move || {
        known(&g, &map)?;
        Ok(alg::numeric_assortativity_coefficient(&g, |id| {
            map.get(id).copied()
        }))
    })
    .py()
}

/// Attribute assortativity of the categorical node ``labels`` (a mapping from node to any
/// hashable label). Edges at a node without a label do not count.
#[pyfunction]
fn attribute_assortativity_coefficient(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    labels: &Bound<'_, PyAny>,
) -> PyResult<f64> {
    let categories = PyDict::new(py);
    let map = node_mapping(labels, "labels", |_, v| {
        let next = categories.len();
        let id = match categories.get_item(&v)? {
            Some(c) => c.extract::<usize>()?,
            None => {
                categories.set_item(&v, next)?;
                next
            }
        };
        Ok(id)
    })?;
    let map: HashMap<String, usize> = map.into_iter().collect();
    let g = snapshot.inner.clone();
    py.compute(move || {
        known(&g, &map)?;
        let label = |id: &str| map.get(id).copied();
        Ok(alg::attribute_assortativity_coefficient(&g, label))
    })
    .py()
}

plain!(
    /// Fraction of arcs whose reverse arc exists (directed graphs).
    overall_reciprocity
);

/// Reciprocity: overall without ``nodes``, of one node for a str, or ``{node: value}`` (None
/// for nodes without edges) for an iterable. Directed graphs.
#[pyfunction]
#[pyo3(signature = (snapshot, nodes = None))]
fn reciprocity<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    nodes: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let Some(nodes) = nodes else {
        return py
            .compute(move || alg::overall_reciprocity(&g))
            .py()?
            .to_py(py);
    };
    let single = nodes.is_instance_of::<PyString>();
    let wanted = one_or_many(nodes, "nodes")?;
    let all = py.compute(move || alg::reciprocity(&g)).py()?;
    let mut out: alg::NodeMap<Option<f64>> = alg::NodeMap::new();
    for id in &wanted {
        match all.get_key_value(id.as_str()) {
            Some((k, v)) => {
                out.insert(k.clone(), *v);
            }
            None => return Err(crate::exc::NodeNotFoundError::new_err((id.clone(),))),
        }
    }
    if single {
        return out.into_values().next().flatten().to_py(py);
    }
    out.to_py(py)
}

plain!(
    /// Whether every node has the same degree.
    is_regular
);

/// Whether every node of an undirected graph has degree ``k``.
#[pyfunction]
fn is_k_regular(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::k)] k: usize,
) -> PyResult<bool> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::is_k_regular(&g, k)).py()
}

infallible!(
    /// Whether every pair of distinct nodes is adjacent.
    is_complete
);
infallible!(
    /// Whether the graph has no edges.
    is_empty
);
infallible!(
    /// Number of self-loops.
    number_of_selfloops
);
infallible!(
    /// Nodes with a self-loop, sorted.
    nodes_with_selfloops
);
plain!(
    /// Pairs of distinct non-adjacent nodes. LimitExceededError if there is no memory for so many.
    non_edges
);

// ---------------------------------------------------------------------------------------------
// DAGs

infallible!(
    /// Whether the graph is directed and acyclic.
    is_directed_acyclic_graph
);
plain!(
    /// Topological generations of a DAG, each sorted.
    topological_generations
);

/// Every topological order in lexicographic order (at most ``limit``).
#[pyfunction]
#[pyo3(signature = (snapshot, limit = None))]
fn all_topological_sorts<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::limit)] limit: Option<usize>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::all_topological_sorts(&g, limit))
        .py()?
        .to_py(py)
}

weighted!(
    /// One longest path of a DAG.
    dag_longest_path,
    true
);
weighted!(
    /// Length of the longest path of a DAG.
    dag_longest_path_length,
    true
);

/// Transitive closure as a new snapshot (``reflexive``: True, False or None).
#[pyfunction]
#[pyo3(signature = (snapshot, reflexive = Some(false)), text_signature = "(snapshot, reflexive=False)")]
fn transitive_closure(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    reflexive: Option<bool>,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    Ok(snapshot_result(
        py.compute(move || alg::transitive_closure(&g, reflexive))
            .py()?,
    ))
}

/// Transitive reduction of a DAG as a new snapshot.
#[pyfunction]
fn transitive_reduction(py: Python<'_>, snapshot: PyRef<'_, PySnapshot>) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    Ok(snapshot_result(
        py.compute(move || alg::transitive_reduction(&g)).py()?,
    ))
}

/// A lowest common ancestor of ``u`` and ``v`` in a DAG, None if they have none.
#[pyfunction]
fn lowest_common_ancestor<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    u: &Bound<'_, PyAny>,
    v: &Bound<'_, PyAny>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (a, b) = (check_id(u, "u")?, check_id(v, "v")?);
    py.compute(move || alg::lowest_common_ancestor(&g, &a, &b))
        .py()?
        .to_py(py)
}

/// ``{(u, v): lca}`` for the pairs that have a common ancestor.
#[pyfunction]
fn all_pairs_lowest_common_ancestor<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    pairs: &Bound<'_, PyAny>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let p = self::pairs(pairs)?;
    let found = py
        .compute(move || alg::all_pairs_lowest_common_ancestor(&g, &pair_refs(&p)))
        .py()?;
    let d = dict(py, found.iter().map(|((u, v), w)| ((&**u, &**v), &**w)))?;
    Ok(d.into_any())
}

/// Whether ``z`` d-separates ``x`` from ``y`` (each a node or an iterable of nodes).
#[pyfunction]
fn is_d_separator(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    x: &Bound<'_, PyAny>,
    y: &Bound<'_, PyAny>,
    z: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let g = snapshot.inner.clone();
    let (a, b, c) = (
        one_or_many(x, "x")?,
        one_or_many(y, "y")?,
        one_or_many(z, "z")?,
    );
    py.compute(move || alg::is_d_separator(&g, &refs(&a), &refs(&b), &refs(&c)))
        .py()
}

/// A minimal d-separator of ``x`` and ``y`` (sorted), None if none exists.
#[pyfunction]
#[pyo3(signature = (snapshot, x, y, *, included = None, restricted = None))]
fn find_minimal_d_separator<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    x: &Bound<'_, PyAny>,
    y: &Bound<'_, PyAny>,
    included: Option<&Bound<'_, PyAny>>,
    restricted: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (a, b) = (one_or_many(x, "x")?, one_or_many(y, "y")?);
    let inc = included
        .map(|v| one_or_many(v, "included"))
        .transpose()?
        .unwrap_or_default();
    let res = restricted
        .map(|v| one_or_many(v, "restricted"))
        .transpose()?;
    py.compute(move || {
        let r = res.as_deref().map(refs);
        alg::find_minimal_d_separator(&g, &refs(&a), &refs(&b), &refs(&inc), r.as_deref())
    })
    .py()?
    .to_py(py)
}

/// Whether ``z`` is a minimal d-separator of ``x`` and ``y``.
#[pyfunction]
#[pyo3(signature = (snapshot, x, y, z, *, included = None, restricted = None))]
fn is_minimal_d_separator(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    x: &Bound<'_, PyAny>,
    y: &Bound<'_, PyAny>,
    z: &Bound<'_, PyAny>,
    included: Option<&Bound<'_, PyAny>>,
    restricted: Option<&Bound<'_, PyAny>>,
) -> PyResult<bool> {
    let g = snapshot.inner.clone();
    let (a, b, c) = (
        one_or_many(x, "x")?,
        one_or_many(y, "y")?,
        one_or_many(z, "z")?,
    );
    let inc = included
        .map(|v| one_or_many(v, "included"))
        .transpose()?
        .unwrap_or_default();
    let res = restricted
        .map(|v| one_or_many(v, "restricted"))
        .transpose()?;
    py.compute(move || {
        let r = res.as_deref().map(refs);
        alg::is_minimal_d_separator(
            &g,
            &refs(&a),
            &refs(&b),
            &refs(&c),
            &refs(&inc),
            r.as_deref(),
        )
    })
    .py()
}

// ---------------------------------------------------------------------------------------------
// Cycles, Euler, simple paths

optional_node!(
    /// One cycle as a list of edges, None if acyclic.
    find_cycle,
    source
);

/// Every simple cycle, starting at its smallest node, sorted.
#[pyfunction]
#[pyo3(signature = (snapshot, *, length_bound = None, limit = None))]
fn simple_cycles<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::length_bound)] length_bound: Option<usize>,
    #[pyo3(from_py_with = arg::limit)] limit: Option<usize>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::simple_cycles(&g, length_bound, limit))?
        .to_py(py)
}

optional_node!(
    /// A cycle basis (Paton) of an undirected graph.
    cycle_basis,
    root
);
weighted!(
    /// A minimum-weight cycle basis of an undirected graph.
    minimum_cycle_basis,
    true
);
plain!(
    /// Length of a shortest cycle, None if acyclic (undirected graphs).
    girth
);
plain!(
    /// Whether the graph has an Eulerian circuit.
    is_eulerian
);
plain!(
    /// Whether the graph has an Eulerian path but no circuit.
    is_semieulerian
);
optional_node!(
    /// Whether the graph has an Eulerian path (from ``source`` if given).
    has_eulerian_path,
    source
);
optional_node!(
    /// An Eulerian circuit as edges in traversal order.
    eulerian_circuit,
    source
);
optional_node!(
    /// An Eulerian path as edges in traversal order.
    eulerian_path,
    source
);

/// Simple paths from ``source`` to ``target`` (a node or an iterable of nodes) with at most
/// ``cutoff`` edges, in depth-first order, stopping after ``limit`` paths (default: all).
#[pyfunction]
#[pyo3(signature = (snapshot, source, target, *, cutoff = None, limit = None))]
fn all_simple_paths<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    source: &Bound<'_, PyAny>,
    target: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = arg::cutoff)] cutoff: Option<usize>,
    #[pyo3(from_py_with = arg::limit)] limit: Option<usize>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (s, t) = (check_id(source, "source")?, one_or_many(target, "target")?);
    py.compute(move || alg::all_simple_paths_with_limit(&g, &s, &refs(&t), cutoff, limit))
        .py()?
        .to_py(py)
}

/// Whether ``nodes`` is a simple path of the graph.
#[pyfunction]
fn is_simple_path(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    nodes: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let g = snapshot.inner.clone();
    let v = ids(nodes, "nodes")?;
    py.compute(move || alg::is_simple_path(&g, &refs(&v)))
}

// ---------------------------------------------------------------------------------------------
// Trees

plain!(
    /// Whether the graph is a tree.
    is_tree
);
plain!(
    /// Whether every component is a tree.
    is_forest
);
plain!(
    /// Whether a directed graph is an arborescence.
    is_arborescence
);
plain!(
    /// Whether a directed graph is a branching.
    is_branching
);
plain!(
    /// Maximum spanning forest as ``(u, v, weight)``, sorted.
    maximum_spanning_forest
);

/// Number of spanning trees (Kirchhoff; arborescences rooted at ``root`` if directed), with
/// ``weighted`` the sum of their weight products: the exact number, rounded to a float once.
/// LimitExceededError if it is not a float.
#[pyfunction]
#[pyo3(signature = (snapshot, *, root = None, weighted = false))]
fn number_of_spanning_trees(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    root: Option<&Bound<'_, PyAny>>,
    weighted: bool,
) -> PyResult<f64> {
    let g = snapshot.inner.clone();
    let r = opt_id(root, "root")?;
    py.compute(move || alg::number_of_spanning_trees(&g, r.as_deref(), weighted))
        .py()
}

macro_rules! rooted {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, *, root = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            root: Option<&Bound<'_, PyAny>>,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let r = opt_id(root, "root")?;
            py.compute(move || alg::$name(&g, r.as_deref())).py()?.to_py(py)
        }
    };
}

rooted!(
    /// Minimum-weight spanning arborescence (Chu-Liu/Edmonds), over every root or from ``root``
    /// (NotConnectedError if it does not reach every node).
    minimum_spanning_arborescence
);
rooted!(
    /// Maximum-weight spanning arborescence, over every root or from ``root``
    /// (NotConnectedError if it does not reach every node).
    maximum_spanning_arborescence
);
rooted!(
    /// Maximum-weight branching (Edmonds), with ``root`` one in which no edge enters that node.
    maximum_branching
);

/// Approximate Steiner tree connecting ``terminals`` (``method``: "mehlhorn" or "kou").
#[pyfunction]
#[pyo3(signature = (snapshot, terminals, *, method = "mehlhorn"))]
fn steiner_tree<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    terminals: &Bound<'_, PyAny>,
    method: &str,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let (t, m) = (ids(terminals, "terminals")?, method.to_owned());
    py.compute(move || alg::steiner_tree(&g, &refs(&t), Some(&m)))
        .py()?
        .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Matching

/// Maximum-weight matching (blossom algorithm) as sorted edges.
#[pyfunction]
#[pyo3(signature = (snapshot, *, maxcardinality = false, weighted = true))]
fn max_weight_matching<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    maxcardinality: bool,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::max_weight_matching(&g, maxcardinality, weighted))
        .py()?
        .to_py(py)
}

weighted!(
    /// Minimum-weight matching among the maximum-cardinality matchings.
    min_weight_matching,
    true
);
plain!(
    /// Greedy maximal matching.
    maximal_matching
);
plain!(
    /// Minimum edge cover.
    min_edge_cover
);

macro_rules! matching_check {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name(py: Python<'_>, snapshot: PyRef<'_, PySnapshot>, matching: &Bound<'_, PyAny>) -> PyResult<bool> {
            let g = snapshot.inner.clone();
            let m = matching_pairs(matching)?;
            py.compute(move || alg::$name(&g, &pair_refs(&m))).py()
        }
    };
}

matching_check!(
    /// Whether ``matching`` (pairs or a mapping) is a matching of the graph.
    is_matching
);
matching_check!(
    /// Whether ``matching`` is a maximal matching.
    is_maximal_matching
);
matching_check!(
    /// Whether ``matching`` is a perfect matching.
    is_perfect_matching
);

// ---------------------------------------------------------------------------------------------
// Bipartite graphs

infallible!(
    /// Whether the graph is bipartite.
    is_bipartite
);
plain!(
    /// A two-coloring ``{node: 0 or 1}``.
    bipartite_color
);
with_nodes!(
    /// Whether ``nodes`` is one side of a bipartition.
    is_bipartite_node_set,
    "nodes"
);

macro_rules! with_top {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, top_nodes = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            top_nodes: Option<&Bound<'_, PyAny>>,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let top = top_nodes.map(|t| ids(t, "top_nodes")).transpose()?;
            py.compute(move || {
                let t = top.as_deref().map(refs);
                alg::$name(&g, t.as_deref())
            })
            .py()?
            .to_py(py)
        }
    };
}

with_top!(
    /// The two sides ``(top, bottom)`` of a bipartite graph.
    bipartite_sets
);
with_top!(
    /// Maximum-cardinality bipartite matching (Hopcroft-Karp) as ``(top, bottom)`` pairs. The smallest node
    /// of each component is on top unless ``top_nodes`` says otherwise.
    hopcroft_karp_matching
);

/// Minimum vertex cover of a bipartite graph from a maximum ``matching`` (Konig).
#[pyfunction]
#[pyo3(signature = (snapshot, matching, top_nodes = None))]
fn bipartite_vertex_cover<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    matching: &Bound<'_, PyAny>,
    top_nodes: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let m = matching_pairs(matching)?;
    let top = top_nodes.map(|t| ids(t, "top_nodes")).transpose()?;
    py.compute(move || {
        let t = top.as_deref().map(refs);
        alg::bipartite_vertex_cover(&g, &pair_refs(&m), t.as_deref())
    })
    .py()?
    .to_py(py)
}

/// ``(total weight, pairs)`` of a minimum-weight full bipartite matching.
#[pyfunction]
#[pyo3(signature = (snapshot, top_nodes = None, *, weighted = true))]
fn minimum_weight_full_matching<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    top_nodes: Option<&Bound<'_, PyAny>>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let top = top_nodes.map(|t| ids(t, "top_nodes")).transpose()?;
    py.compute(move || {
        let t = top.as_deref().map(refs);
        alg::minimum_weight_full_matching(&g, t.as_deref(), weighted)
    })
    .py()?
    .to_py(py)
}

/// Projection onto ``nodes`` as a new snapshot (shared-neighbor counts as weights when
/// ``weighted``).
#[pyfunction]
#[pyo3(signature = (snapshot, nodes, *, weighted = false))]
fn bipartite_projected_graph(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    nodes: &Bound<'_, PyAny>,
    weighted: bool,
) -> PyResult<PySnapshot> {
    let g = snapshot.inner.clone();
    let v = ids(nodes, "nodes")?;
    Ok(snapshot_result(
        py.compute(move || alg::bipartite_projected_graph(&g, &refs(&v), weighted))
            .py()?,
    ))
}

with_nodes!(
    /// Density of a bipartite graph with one side ``nodes``.
    bipartite_density,
    "nodes"
);

// ---------------------------------------------------------------------------------------------
// Cliques, coloring, covers

/// Maximal cliques in lexicographic order (at most ``limit``).
#[pyfunction]
#[pyo3(signature = (snapshot, limit = None))]
fn find_cliques<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::limit)] limit: Option<usize>,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::find_cliques_with_limit(&g, limit))
        .py()?
        .to_py(py)
}

plain!(
    /// One maximum clique, sorted.
    max_clique
);
plain!(
    /// Size of the largest clique.
    clique_number
);
plain!(
    /// ``{node: size of the largest maximal clique containing it}``.
    node_clique_number
);

/// Greedy coloring ``{node: color}`` with a NetworkX strategy.
#[pyfunction]
#[pyo3(signature = (snapshot, strategy = "largest_first", *, seed = 0))]
fn greedy_color<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    strategy: &str,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let s = strategy.to_owned();
    py.compute(move || alg::greedy_color(&g, &s, seed))
        .py()?
        .to_py(py)
}

/// Whether ``coloring`` (a mapping from node to color) is proper. Self-loops are ignored, where
/// ``chromatic_polynomial`` counts no coloring of a graph with one.
#[pyfunction]
fn is_proper_coloring(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    coloring: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let items = node_mapping(coloring, "coloring", |_, v| arg::read(&v, &"a color"))?;
    let g = snapshot.inner.clone();
    py.compute(move || {
        let refs: Vec<(&str, usize)> = items.iter().map(|(a, c)| (a.as_str(), *c)).collect();
        alg::is_proper_coloring(&g, &refs)
    })
    .py()
}

plain!(
    /// Exact chromatic number (DSatur branch and bound; self-loops are ignored).
    chromatic_number
);
plain!(
    /// An optimal coloring ``{node: color}`` (self-loops are ignored).
    optimal_coloring
);

/// A maximal independent set extending ``nodes``, completed in a random order from ``seed``.
#[pyfunction]
#[pyo3(signature = (snapshot, nodes = None, *, seed = 0))]
fn maximal_independent_set<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    nodes: Option<&Bound<'_, PyAny>>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let v = nodes
        .map(|n| ids(n, "nodes"))
        .transpose()?
        .unwrap_or_default();
    py.compute(move || alg::maximal_independent_set(&g, &refs(&v), seed))
        .py()?
        .to_py(py)
}

plain!(
    /// A maximum independent set (exact).
    maximum_independent_set
);
plain!(
    /// A minimum vertex cover (exact).
    minimum_vertex_cover
);
plain!(
    /// A 2-approximate vertex cover (local ratio).
    approximate_vertex_cover
);
with_nodes!(
    /// Whether ``nodes`` covers every edge.
    is_vertex_cover,
    "nodes"
);
with_nodes!(
    /// Whether no two of ``nodes`` are adjacent.
    is_independent_set,
    "nodes"
);
optional_node!(
    /// A dominating set built greedily from ``start_with``.
    dominating_set,
    start_with
);
with_nodes!(
    /// Whether ``nodes`` dominates the graph.
    is_dominating_set,
    "nodes"
);
plain!(
    /// A small dominating set by the greedy set-cover heuristic.
    approximate_dominating_set
);

// ---------------------------------------------------------------------------------------------
// Cohesive subgraphs

plain!(
    /// ``{node: core number}``.
    core_number
);
optional_k!(
    /// Nodes of the k-core (default: the innermost).
    k_core
);
optional_k!(
    /// Nodes of the k-shell.
    k_shell
);
optional_k!(
    /// Nodes of the k-crust.
    k_crust
);
optional_k!(
    /// Nodes of the k-corona.
    k_corona
);
plain!(
    /// ``{node: onion layer}``.
    onion_layers
);
plain!(
    /// ``{(u, v): trussness}`` of every edge.
    truss_numbers
);

/// Edges of the k-truss, sorted. ``InvalidValueError`` if ``k < 2``.
#[pyfunction]
fn k_truss<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::k)] k: usize,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::k_truss(&g, k)).py()?.to_py(py)
}

/// ``(density, nodes)`` of a dense subgraph (Charikar peeling; Greedy++ with more
/// ``iterations``).
#[pyfunction]
#[pyo3(signature = (snapshot, *, iterations = 1))]
fn densest_subgraph<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::iterations)] iterations: usize,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    py.compute(move || alg::densest_subgraph(&g, iterations))
        .py()?
        .to_py(py)
}

// ---------------------------------------------------------------------------------------------
// Flows and cuts

macro_rules! source_sink {
    ($(#[$doc:meta])* $name:ident, $core:ident) => {
        $(#[$doc])*
        #[pyfunction]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            source: &Bound<'_, PyAny>,
            sink: &Bound<'_, PyAny>,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let (s, t) = (check_id(source, "source")?, check_id(sink, "sink")?);
            py.compute(move || alg::$core(&g, &s, &t)).py()?.to_py(py)
        }
    };
}

source_sink!(
    /// ``(value, [(u, v, flow)])`` of a maximum flow with weights as capacities.
    maximum_flow,
    maximum_flow
);
source_sink!(
    /// ``(value, [(u, v, flow)], (source side, sink side))``: the results of maximum_flow and
    /// minimum_cut from one computation.
    maximum_flow_minimum_cut,
    maximum_flow_minimum_cut
);
source_sink!(
    /// Value of a maximum flow.
    maximum_flow_value,
    maximum_flow_value
);
source_sink!(
    /// ``(value, (source side, sink side))`` of a minimum cut.
    minimum_cut,
    minimum_cut
);
source_sink!(
    /// Capacity of a minimum cut (equal to the maximum flow value).
    minimum_cut_value,
    maximum_flow_value
);

macro_rules! optional_pair {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, s = None, t = None))]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            s: Option<&Bound<'_, PyAny>>,
            t: Option<&Bound<'_, PyAny>>,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let (a, b) = (opt_id(s, "s")?, opt_id(t, "t")?);
            py.compute(move || alg::$name(&g, a.as_deref(), b.as_deref()))
                .py()?
                .to_py(py)
        }
    };
}

optional_pair!(
    /// Edge connectivity between ``s`` and ``t``, or of the whole graph.
    edge_connectivity
);
optional_pair!(
    /// Node connectivity between ``s`` and ``t``, or of the whole graph.
    node_connectivity
);
optional_pair!(
    /// A minimum edge cut, sorted.
    minimum_edge_cut
);
optional_pair!(
    /// A minimum node cut, sorted.
    minimum_node_cut
);

weighted!(
    /// ``(cut weight, (side, other side))`` of a global minimum cut (Stoer-Wagner).
    stoer_wagner,
    true
);
plain!(
    /// Gomory-Hu cut tree as ``(u, v, cut)`` edges.
    gomory_hu_tree
);

/// ``(cost, [(u, v, flow)])`` of a minimum-cost flow meeting ``demand`` (negative = supply);
/// weights are unit costs, ``capacity`` maps edges to capacities (default unbounded). A
/// capacity key must name an edge (in either orientation if undirected).
#[pyfunction]
#[pyo3(signature = (snapshot, demand, capacity = None))]
fn min_cost_flow<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    demand: &Bound<'_, PyAny>,
    capacity: Option<&Bound<'_, PyAny>>,
) -> Out<'py> {
    let need = node_mapping(demand, "demand", |_, v| arg::read(&v, &"a demand"))?;
    let entries: Vec<((String, String), u128)> = capacity
        .map(|c| edge_mapping(c, "capacity", |v| arg::read(&v, &"a capacity")))
        .transpose()?
        .unwrap_or_default();
    let g = snapshot.inner.clone();
    let directed = g.is_directed();
    py.compute(move || {
        // A key that names no edge would be ignored, leaving that capacity unbounded.
        let mut caps = HashMap::new();
        for ((u, v), value) in entries {
            g.weight(&u, &v)?;
            let key = if !directed && u > v { (v, u) } else { (u, v) };
            if let Some(old) = caps.insert(key.clone(), value)
                && !directed
                && old != value
            {
                let (u, v) = key;
                return Err(core::Error::InvalidArgument(format!(
                    "conflicting capacities for edge ({u:?}, {v:?})"
                )));
            }
        }
        let refs: Vec<(&str, i128)> = need.iter().map(|(a, d)| (a.as_str(), *d)).collect();
        let lookup = |u: &str, v: &str| caps.get(&(u.to_owned(), v.to_owned())).copied();
        alg::min_cost_flow(&g, &refs, &lookup)
    })
    .py()?
    .to_py(py)
}

macro_rules! cut_measure {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, S, T = None, *, weighted = false))]
        #[allow(non_snake_case)]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            S: &Bound<'_, PyAny>,
            T: Option<&Bound<'_, PyAny>>,
            weighted: bool,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let s = ids(S, "S")?;
            let t = T.map(|t| ids(t, "T")).transpose()?;
            py.compute(move || {
                let tr = t.as_deref().map(refs);
                alg::$name(&g, &refs(&s), tr.as_deref(), weighted)
            })
            .py()?
            .to_py(py)
        }
    };
}

cut_measure!(
    /// Weight of the cut between ``S`` and ``T`` (default: the rest).
    cut_size
);
cut_measure!(
    /// ``cut * (1 / vol(S) + 1 / vol(T))``.
    normalized_cut_size
);
cut_measure!(
    /// ``cut / min(vol(S), vol(T))``.
    conductance
);
cut_measure!(
    /// ``cut / min(|S|, |T|)``.
    edge_expansion
);
cut_measure!(
    /// ``cut / (2 m)``.
    mixing_expansion
);

/// Sum of the (out-)degrees of ``S``.
#[pyfunction]
#[pyo3(signature = (snapshot, S, *, weighted = false))]
#[allow(non_snake_case)]
fn volume<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    S: &Bound<'_, PyAny>,
    weighted: bool,
) -> Out<'py> {
    let g = snapshot.inner.clone();
    let s = ids(S, "S")?;
    py.compute(move || alg::volume(&g, &refs(&s), weighted))
        .py()?
        .to_py(py)
}

macro_rules! set_measure {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[allow(non_snake_case)]
        fn $name<'py>(py: Python<'py>, snapshot: PyRef<'_, PySnapshot>, S: &Bound<'_, PyAny>) -> Out<'py> {
            let g = snapshot.inner.clone();
            let s = ids(S, "S")?;
            py.compute(move || alg::$name(&g, &refs(&s))).py()?.to_py(py)
        }
    };
}

set_measure!(
    /// Neighborhood size of ``S`` over ``|S|``.
    node_expansion
);
set_measure!(
    /// Node boundary size of ``S`` over ``|S|``.
    boundary_expansion
);

macro_rules! boundary {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[pyfunction]
        #[pyo3(signature = (snapshot, S, T = None))]
        #[allow(non_snake_case)]
        fn $name<'py>(
            py: Python<'py>,
            snapshot: PyRef<'_, PySnapshot>,
            S: &Bound<'_, PyAny>,
            T: Option<&Bound<'_, PyAny>>,
        ) -> Out<'py> {
            let g = snapshot.inner.clone();
            let s = ids(S, "S")?;
            let t = T.map(|t| ids(t, "T")).transpose()?;
            py.compute(move || {
                let tr = t.as_deref().map(refs);
                alg::$name(&g, &refs(&s), tr.as_deref())
            })
            .py()?
            .to_py(py)
        }
    };
}

boundary!(
    /// Edges leaving ``S`` (into ``T`` if given), sorted.
    edge_boundary
);
boundary!(
    /// Nodes outside ``S`` adjacent from it (within ``T`` if given), sorted.
    node_boundary
);

/// Registers the functions of this module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($f:ident),* $(,)?) => {$(m.add_function(wrap_pyfunction!($f, m)?)?;)*};
    }
    m.add("_static_triangles", wrap_pyfunction!(static_triangles, m)?)?;
    add!(
        clustering,
        average_clustering,
        transitivity,
        square_clustering,
        generalized_degree,
        rich_club_coefficient,
        average_neighbor_degree,
        average_degree_connectivity,
        common_neighbors,
        jaccard_coefficient,
        adamic_adar_index,
        resource_allocation_index,
        preferential_attachment,
        common_neighbor_centrality,
        simrank_similarity,
        density,
        degree_histogram,
        degree_assortativity_coefficient,
        numeric_assortativity_coefficient,
        attribute_assortativity_coefficient,
        overall_reciprocity,
        reciprocity,
        is_regular,
        is_k_regular,
        is_complete,
        is_empty,
        number_of_selfloops,
        nodes_with_selfloops,
        non_edges,
        is_directed_acyclic_graph,
        topological_generations,
        all_topological_sorts,
        dag_longest_path,
        dag_longest_path_length,
        transitive_closure,
        transitive_reduction,
        lowest_common_ancestor,
        all_pairs_lowest_common_ancestor,
        is_d_separator,
        find_minimal_d_separator,
        is_minimal_d_separator,
        find_cycle,
        simple_cycles,
        cycle_basis,
        minimum_cycle_basis,
        girth,
        is_eulerian,
        is_semieulerian,
        has_eulerian_path,
        eulerian_circuit,
        eulerian_path,
        all_simple_paths,
        is_simple_path,
        is_tree,
        is_forest,
        is_arborescence,
        is_branching,
        maximum_spanning_forest,
        number_of_spanning_trees,
        minimum_spanning_arborescence,
        maximum_spanning_arborescence,
        maximum_branching,
        steiner_tree,
        max_weight_matching,
        min_weight_matching,
        maximal_matching,
        min_edge_cover,
        is_matching,
        is_maximal_matching,
        is_perfect_matching,
        is_bipartite,
        bipartite_color,
        is_bipartite_node_set,
        bipartite_sets,
        hopcroft_karp_matching,
        bipartite_vertex_cover,
        minimum_weight_full_matching,
        bipartite_projected_graph,
        bipartite_density,
        find_cliques,
        max_clique,
        clique_number,
        node_clique_number,
        greedy_color,
        is_proper_coloring,
        chromatic_number,
        optimal_coloring,
        maximal_independent_set,
        maximum_independent_set,
        minimum_vertex_cover,
        approximate_vertex_cover,
        is_vertex_cover,
        is_independent_set,
        dominating_set,
        is_dominating_set,
        approximate_dominating_set,
        core_number,
        k_core,
        k_shell,
        k_crust,
        k_corona,
        onion_layers,
        truss_numbers,
        k_truss,
        densest_subgraph,
        maximum_flow,
        maximum_flow_minimum_cut,
        maximum_flow_value,
        minimum_cut,
        minimum_cut_value,
        edge_connectivity,
        node_connectivity,
        minimum_edge_cut,
        minimum_node_cut,
        stoer_wagner,
        gomory_hu_tree,
        min_cost_flow,
        cut_size,
        normalized_cut_size,
        conductance,
        edge_expansion,
        mixing_expansion,
        volume,
        node_expansion,
        boundary_expansion,
        edge_boundary,
        node_boundary,
    );
    Ok(())
}
