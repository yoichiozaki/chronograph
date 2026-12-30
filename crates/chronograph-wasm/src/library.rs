//! The algorithm library over the protocol: `{"op": "run", "snapshot": h, "algorithm": name,
//! "args": {...}}`. Argument names and defaults follow the Python bindings. Results use plain
//! JSON: node maps become arrays of `[id, value]` pairs in ID order (so they keep the library's
//! deterministic order and convert directly to a JavaScript `Map`), edge maps arrays of
//! `[u, v, value]`, tuples arrays, and operators that build a graph return a new snapshot.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use chronograph_core::algorithms as alg;
use chronograph_core::{Error, PageRankOptions, Snapshot, Value};

use crate::args::Args;
use crate::convert::{ApiError, float, read_value, uint, value_json};
use crate::json::{Json, obj};

/// What an algorithm returns.
pub(crate) enum Output {
    Value(Json),
    Snapshot(Snapshot),
}

/// Conversion of algorithm results to JSON.
pub(crate) trait ToJson {
    fn to_json(&self) -> Json;
}

impl ToJson for f64 {
    fn to_json(&self) -> Json {
        float(*self)
    }
}

impl ToJson for bool {
    fn to_json(&self) -> Json {
        Json::Bool(*self)
    }
}

macro_rules! unsigned_to_json {
    ($($t:ty),*) => {$(
        impl ToJson for $t {
            fn to_json(&self) -> Json {
                uint(*self as u128)
            }
        }
    )*};
}
unsigned_to_json!(usize, u32, u64, u128);

impl ToJson for Arc<str> {
    fn to_json(&self) -> Json {
        Json::Str(self.to_string())
    }
}

impl ToJson for String {
    fn to_json(&self) -> Json {
        Json::Str(self.clone())
    }
}

impl ToJson for Value {
    fn to_json(&self) -> Json {
        value_json(self)
    }
}

impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> Json {
        Json::Arr(self.iter().map(ToJson::to_json).collect())
    }
}

impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Json {
        self.as_ref().map_or(Json::Null, ToJson::to_json)
    }
}

impl<A: ToJson, B: ToJson> ToJson for (A, B) {
    fn to_json(&self) -> Json {
        Json::Arr(vec![self.0.to_json(), self.1.to_json()])
    }
}

impl<A: ToJson, B: ToJson, C: ToJson> ToJson for (A, B, C) {
    fn to_json(&self) -> Json {
        Json::Arr(vec![self.0.to_json(), self.1.to_json(), self.2.to_json()])
    }
}

impl<T: ToJson> ToJson for BTreeMap<Arc<str>, T> {
    fn to_json(&self) -> Json {
        Json::Arr(
            self.iter()
                .map(|(k, v)| Json::Arr(vec![Json::Str(k.to_string()), v.to_json()]))
                .collect(),
        )
    }
}

impl<T: ToJson> ToJson for BTreeMap<(Arc<str>, Arc<str>), T> {
    fn to_json(&self) -> Json {
        Json::Arr(
            self.iter()
                .map(|((u, v), x)| {
                    Json::Arr(vec![
                        Json::Str(u.to_string()),
                        Json::Str(v.to_string()),
                        x.to_json(),
                    ])
                })
                .collect(),
        )
    }
}

/// Every algorithm `run` accepts, in the order of the documentation.
pub(crate) const NAMES: &[&str] = &[
    // Centrality and ranking
    "pagerank",
    "personalized_pagerank",
    "degree_centrality",
    "in_degree_centrality",
    "out_degree_centrality",
    "closeness_centrality",
    "harmonic_centrality",
    "betweenness_centrality",
    "edge_betweenness_centrality",
    "eigenvector_centrality",
    "katz_centrality",
    "hits",
    "laplacian_centrality",
    "voterank",
    // Components and structure
    "connected_components",
    "number_connected_components",
    "is_connected",
    "weakly_connected_components",
    "is_weakly_connected",
    "strongly_connected_components",
    "number_strongly_connected_components",
    "is_strongly_connected",
    "biconnected_components",
    "articulation_points",
    "bridges",
    "isolates",
    "dominator_tree",
    // Communities
    "label_propagation",
    "louvain_communities",
    "leiden_communities",
    "greedy_modularity_communities",
    "label_propagation_communities",
    "asyn_lpa_communities",
    "fast_label_propagation_communities",
    "k_clique_communities",
    "girvan_newman",
    "kernighan_lin_bisection",
    "modularity",
    // Clustering and cohesion
    "triangles",
    "clustering",
    "average_clustering",
    "transitivity",
    "square_clustering",
    "average_neighbor_degree",
    "core_number",
    "k_core",
    "k_truss",
    "truss_numbers",
    "onion_layers",
    "densest_subgraph",
    // Cliques, coloring, covers
    "find_cliques",
    "max_clique",
    "clique_number",
    "greedy_color",
    "chromatic_number",
    "maximal_independent_set",
    "maximum_independent_set",
    "minimum_vertex_cover",
    "dominating_set",
    // Paths and distances
    "shortest_path",
    "shortest_path_length",
    "single_source_shortest_path_length",
    "all_shortest_paths",
    "k_shortest_paths",
    "bidirectional_dijkstra",
    "voronoi_cells",
    "dijkstra_path",
    "dijkstra_path_length",
    "bellman_ford_path",
    "negative_edge_cycle",
    "eccentricity",
    "diameter",
    "radius",
    "center",
    "periphery",
    "barycenter",
    "average_shortest_path_length",
    "wiener_index",
    "global_efficiency",
    "effective_diameter",
    // Traversal
    "bfs",
    "dfs",
    "bfs_edges",
    "bfs_layers",
    "dfs_preorder_nodes",
    "descendants",
    "ancestors",
    "has_path",
    "random_walks",
    // Cycles and DAGs
    "find_cycle",
    "simple_cycles",
    "cycle_basis",
    "minimum_cycle_basis",
    "girth",
    "is_eulerian",
    "eulerian_circuit",
    "eulerian_path",
    "is_directed_acyclic_graph",
    "topological_sort",
    "topological_generations",
    "dag_longest_path",
    "dag_longest_path_length",
    // Flows and cuts
    "maximum_flow",
    "maximum_flow_value",
    "minimum_cut",
    "edge_connectivity",
    "node_connectivity",
    "minimum_edge_cut",
    "minimum_node_cut",
    "stoer_wagner",
    "multicommodity_flow",
    "min_cost_flow",
    // Trees, matching, tours
    "minimum_spanning_forest",
    "minimum_spanning_edges",
    "maximum_spanning_edges",
    "minimum_spanning_arborescence",
    "steiner_tree",
    "is_tree",
    "is_forest",
    "number_of_spanning_trees",
    "max_weight_matching",
    "min_weight_matching",
    "maximal_matching",
    "traveling_salesman_problem",
    "christofides",
    "greedy_tsp",
    "hamiltonian_path",
    // Spectral, statistics, similarity
    "algebraic_connectivity",
    "fiedler_vector",
    "laplacian_spectrum",
    "adjacency_spectrum",
    "spectral_ordering",
    "density",
    "degree_histogram",
    "degree_assortativity_coefficient",
    "overall_reciprocity",
    "is_regular",
    "is_planar",
    "triadic_census",
    "constraint",
    "common_neighbors",
    "jaccard_coefficient",
    "adamic_adar_index",
    "resource_allocation_index",
    "preferential_attachment",
    "weisfeiler_lehman_graph_hash",
    "is_isomorphic",
    // Time-respecting paths
    "earliest_arrival_times",
    "earliest_arrival_path",
    "shortest_temporal_distances",
    // Layouts
    "circular_layout",
    "shell_layout",
    "random_layout",
    "spring_layout",
    "kamada_kawai_layout",
    "spectral_layout",
    "spiral_layout",
    // Operators (return a new snapshot)
    "subgraph",
    "ego_graph",
    "complement",
    "reverse",
    "line_graph",
    "transitive_closure",
    "transitive_reduction",
];

fn json<T: ToJson>(x: T) -> Output {
    Output::Value(x.to_json())
}

/// The communities of a search that has ended, otherwise an error with those that it has so far.
fn communities(
    (found, ended): (Vec<Vec<Arc<str>>>, bool),
    max_moves: Option<u32>,
) -> Result<Output, ApiError> {
    match max_moves {
        Some(limit) if !ended => {
            let error = ApiError::from(Error::NoConvergence(limit));
            Err(error.with("best_communities", found.to_json()))
        }
        _ => Ok(json(found)),
    }
}

fn cut(value: u128, (left, right): alg::Halves) -> Output {
    Output::Value(obj([
        ("value", uint(value)),
        ("partition", (left, right).to_json()),
    ]))
}

/// `min_cost_flow`: `demand` maps nodes to integers, `capacity` lists `[u, v, capacity]`.
fn min_cost_flow(s: &Snapshot, a: &Args) -> Result<Json, ApiError> {
    let demand = a.integers("demand")?;
    let mut capacities = HashMap::new();
    for (u, v, value) in a.edge_numbers("capacity")? {
        // An entry that names no edge would be ignored, leaving that capacity unbounded.
        s.weight(u, v)?;
        let key = if !s.is_directed() && u > v {
            (v, u)
        } else {
            (u, v)
        };
        if capacities
            .insert(key, value)
            .is_some_and(|old| old != value)
        {
            let (u, v) = key;
            return Err(Error::InvalidArgument(format!(
                "conflicting capacities for edge ({u:?}, {v:?})"
            ))
            .into());
        }
    }
    let (cost, flows) = alg::min_cost_flow(s, &demand, &|u, v| capacities.get(&(u, v)).copied())?;
    Ok(obj([("cost", uint(cost)), ("flows", flows.to_json())]))
}

fn time(a: &Args, key: &str) -> Result<Option<Value>, ApiError> {
    a.opt(key).map(|j| read_value(j, &a.field(key))).transpose()
}

/// Runs algorithm `name` on `s` with `a`; `resolve` looks up snapshot handles for algorithms
/// that compare two graphs.
pub(crate) fn run(
    s: &Snapshot,
    name: &str,
    a: &Args,
    resolve: &dyn Fn(&str) -> Result<Snapshot, ApiError>,
) -> Result<Output, ApiError> {
    if !NAMES.contains(&name) {
        return Err(ApiError::request(format!(
            "unknown algorithm {name:?} (the \"version\" operation lists them)"
        )));
    }
    let weighted = |default: bool| a.bool_or("weighted", default);
    Ok(match name {
        "pagerank" => {
            let options = PageRankOptions::default()
                .with_damping(a.f64_or("damping", 0.85)?)
                .with_max_iterations(a.u32_or("max_iterations", 100)?)
                .with_tolerance(a.f64_or("tolerance", 1e-10)?);
            let pr = chronograph_core::pagerank(s, options)?;
            Output::Value(obj([
                ("scores", pr.scores().to_vec().to_json()),
                ("iterations", pr.iterations().to_json()),
                ("converged", Json::Bool(pr.converged())),
            ]))
        }
        "personalized_pagerank" => {
            let personalization = a.opt_weights("personalization")?;
            let (alpha, max_iter) = (a.f64_or("alpha", 0.85)?, a.u32_or("max_iter", 100)?);
            let (tol, weighted) = (a.f64_or("tol", 1e-6)?, weighted(false)?);
            let (nstart, dangling) = (a.opt_weights("nstart")?, a.opt_weights("dangling")?);
            json(alg::personalized_pagerank(
                s,
                personalization.as_deref(),
                alpha,
                max_iter,
                tol,
                nstart.as_deref(),
                dangling.as_deref(),
                weighted,
            )?)
        }
        "degree_centrality" => json(alg::degree_centrality(s)),
        "in_degree_centrality" => json(alg::in_degree_centrality(s)?),
        "out_degree_centrality" => json(alg::out_degree_centrality(s)?),
        "closeness_centrality" => json(alg::closeness_centrality(
            s,
            weighted(true)?,
            a.bool_or("wf_improved", true)?,
        )),
        "harmonic_centrality" => json(alg::harmonic_centrality(s, weighted(true)?)),
        "betweenness_centrality" => {
            let (weighted, normalized) = (weighted(true)?, a.bool_or("normalized", true)?);
            let endpoints = a.bool_or("endpoints", false)?;
            let (k, seed) = (a.opt_usize("k")?, a.u64_or("seed", 0)?);
            match k {
                None => json(alg::betweenness_centrality(
                    s, weighted, normalized, endpoints,
                )),
                // Estimated from k sampled sources, as in Python.
                Some(k) => json(alg::approximate_betweenness_centrality(
                    s, k, seed, weighted, normalized, endpoints,
                )?),
            }
        }
        "edge_betweenness_centrality" => json(alg::edge_betweenness_centrality(
            s,
            weighted(true)?,
            a.bool_or("normalized", true)?,
        )),
        "eigenvector_centrality" => json(alg::eigenvector_centrality(
            s,
            weighted(false)?,
            a.u32_or("max_iter", 100)?,
            a.f64_or("tol", 1e-6)?,
        )?),
        "katz_centrality" => json(alg::katz_centrality(
            s,
            a.f64_or("alpha", 0.1)?,
            a.f64_or("beta", 1.0)?,
            weighted(false)?,
            a.u32_or("max_iter", 1000)?,
            a.f64_or("tol", 1e-6)?,
            a.bool_or("normalized", true)?,
        )?),
        "hits" => {
            let (hubs, authorities) = alg::hits(
                s,
                weighted(false)?,
                a.u32_or("max_iter", 100)?,
                a.f64_or("tol", 1e-8)?,
                a.bool_or("normalized", true)?,
            )?;
            Output::Value(obj([
                ("hubs", hubs.to_json()),
                ("authorities", authorities.to_json()),
            ]))
        }
        "laplacian_centrality" => json(alg::laplacian_centrality(
            s,
            a.bool_or("normalized", true)?,
            weighted(false)?,
        )?),
        "voterank" => json(alg::voterank(s, a.opt_usize("number_of_nodes")?)),
        "connected_components" => json(alg::connected_components(s)?),
        "number_connected_components" => json(alg::number_connected_components(s)?),
        "is_connected" => json(alg::is_connected(s)?),
        "weakly_connected_components" => json(alg::weakly_connected_components(s)?),
        "is_weakly_connected" => json(alg::is_weakly_connected(s)?),
        "strongly_connected_components" => json(chronograph_core::strongly_connected_components(s)),
        "number_strongly_connected_components" => {
            json(alg::number_strongly_connected_components(s))
        }
        "is_strongly_connected" => json(alg::is_strongly_connected(s)?),
        "biconnected_components" => json(alg::biconnected_components(s)?),
        "articulation_points" => json(chronograph_core::articulation_points(s)?),
        "bridges" => json(chronograph_core::bridges(s)?),
        "isolates" => json(alg::isolates(s)),
        "dominator_tree" => json(chronograph_core::dominator_tree(s, a.str("root")?)?),
        "label_propagation" => {
            let lp = chronograph_core::label_propagation(s, a.u32_or("max_iterations", 10)?);
            Output::Value(obj([
                ("labels", lp.labels().to_vec().to_json()),
                ("communities", lp.communities().to_json()),
                ("iterations", lp.iterations().to_json()),
                ("converged", Json::Bool(lp.converged())),
            ]))
        }
        "louvain_communities" => {
            let max_moves = a.opt_u32("max_moves")?;
            communities(
                alg::louvain_communities_so_far(
                    s,
                    a.f64_or("resolution", 1.0)?,
                    a.f64_or("threshold", 1e-7)?,
                    a.u64_or("seed", 0)?,
                    weighted(false)?,
                    max_moves,
                )?,
                max_moves,
            )?
        }
        "leiden_communities" => {
            let max_moves = a.opt_u32("max_moves")?;
            communities(
                alg::leiden_communities_so_far(
                    s,
                    a.f64_or("resolution", 1.0)?,
                    a.str_or("metric", "cpm")?,
                    a.f64_or("theta", 0.01)?,
                    a.opt_usize("max_level")?,
                    a.u64_or("seed", 0)?,
                    weighted(false)?,
                    max_moves,
                )?,
                max_moves,
            )?
        }
        "greedy_modularity_communities" => json(alg::greedy_modularity_communities(
            s,
            a.f64_or("resolution", 1.0)?,
            a.usize_or("cutoff", 1)?,
            a.opt_usize("best_n")?,
            weighted(false)?,
        )?),
        "label_propagation_communities" => json(alg::label_propagation_communities(s)?),
        "asyn_lpa_communities" => json(alg::asyn_lpa_communities(
            s,
            a.u64_or("seed", 0)?,
            weighted(false)?,
        )?),
        "fast_label_propagation_communities" => json(alg::fast_label_propagation_communities(
            s,
            a.u64_or("seed", 0)?,
            weighted(false)?,
        )?),
        "k_clique_communities" => json(alg::k_clique_communities(s, a.usize("k")?)?),
        "girvan_newman" => json(alg::girvan_newman(
            s,
            a.usize_or("levels", usize::MAX)?,
            weighted(false)?,
        )?),
        "kernighan_lin_bisection" => {
            let side = a.opt_strings("side")?;
            json(alg::kernighan_lin_bisection(
                s,
                side.as_deref(),
                a.usize_or("max_iter", 10)?,
                a.u64_or("seed", 0)?,
                weighted(false)?,
            )?)
        }
        "modularity" => {
            let communities = a
                .opt_groups("communities")?
                .ok_or_else(|| ApiError::request("missing field request.args.communities"))?;
            json(alg::modularity(
                s,
                &communities,
                a.f64_or("resolution", 1.0)?,
                weighted(false)?,
            )?)
        }
        "triangles" => json(alg::triangles(s)?),
        "clustering" => json(alg::clustering(s, weighted(false)?)),
        "average_clustering" => json(alg::average_clustering(
            s,
            weighted(false)?,
            a.bool_or("count_zeros", true)?,
        )?),
        "transitivity" => json(alg::transitivity(s)?),
        "square_clustering" => json(alg::square_clustering(s)?),
        "average_neighbor_degree" => json(alg::average_neighbor_degree(
            s,
            a.str_or("source", "out")?,
            a.str_or("target", "out")?,
            weighted(false)?,
        )?),
        "core_number" => json(alg::core_number(s)?),
        "k_core" => json(alg::k_core(s, a.opt_usize("k")?)?),
        "k_truss" => json(alg::k_truss(s, a.usize("k")?)?),
        "truss_numbers" => json(alg::truss_numbers(s)?),
        "onion_layers" => json(alg::onion_layers(s)?),
        "densest_subgraph" => {
            let (density, nodes) = alg::densest_subgraph(s, a.usize_or("iterations", 1)?)?;
            Output::Value(obj([
                ("density", float(density)),
                ("nodes", nodes.to_json()),
            ]))
        }
        "find_cliques" => json(alg::find_cliques_with_limit(s, a.opt_usize("limit")?)?),
        "max_clique" => json(alg::max_clique(s)?),
        "clique_number" => json(alg::clique_number(s)?),
        "greedy_color" => json(alg::greedy_color(
            s,
            a.str_or("strategy", "largest_first")?,
            a.u64_or("seed", 0)?,
        )?),
        "chromatic_number" => json(alg::chromatic_number(s)?),
        "maximal_independent_set" => {
            let nodes = a.opt_strings("nodes")?.unwrap_or_default();
            json(alg::maximal_independent_set(
                s,
                &nodes,
                a.u64_or("seed", 0)?,
            )?)
        }
        "maximum_independent_set" => json(alg::maximum_independent_set(s)?),
        "minimum_vertex_cover" => json(alg::minimum_vertex_cover(s)?),
        "dominating_set" => json(alg::dominating_set(s, a.opt_str("start_with")?)?),
        "shortest_path" => json(alg::shortest_path(
            s,
            a.str("source")?,
            a.str("target")?,
            weighted(true)?,
        )?),
        "shortest_path_length" => json(alg::shortest_path_length(
            s,
            a.str("source")?,
            a.str("target")?,
            weighted(true)?,
        )?),
        "single_source_shortest_path_length" => json(alg::single_source_shortest_path_length(
            s,
            a.str("node")?,
            weighted(true)?,
            a.opt_u128("cutoff")?,
        )?),
        "all_shortest_paths" => json(alg::all_shortest_paths_with_limit(
            s,
            a.str("source")?,
            a.str("target")?,
            weighted(true)?,
            a.opt_usize("limit")?,
        )?),
        "k_shortest_paths" => json(alg::k_shortest_paths(
            s,
            a.str("source")?,
            a.str("target")?,
            a.usize("k")?,
            weighted(true)?,
        )?),
        "bidirectional_dijkstra" => {
            let found = alg::bidirectional_dijkstra(
                s,
                a.str("source")?,
                a.str("target")?,
                weighted(true)?,
            )?;
            Output::Value(found.map_or(Json::Null, |(length, path)| {
                obj([("length", uint(length)), ("path", path.to_json())])
            }))
        }
        "voronoi_cells" => {
            let centers = a.strings("centers")?;
            let (cells, unreachable) = alg::voronoi_cells(s, &centers, weighted(true)?)?;
            Output::Value(obj([
                ("cells", cells.to_json()),
                ("unreachable", unreachable.to_json()),
            ]))
        }
        "dijkstra_path" => json(alg::dijkstra_path(
            s,
            a.str("source")?,
            a.str("target")?,
            a.str_or("weight", "weight")?,
        )?),
        "dijkstra_path_length" => json(alg::dijkstra_path_length(
            s,
            a.str("source")?,
            a.str("target")?,
            a.str_or("weight", "weight")?,
        )?),
        "bellman_ford_path" => json(alg::bellman_ford_path(
            s,
            a.str("source")?,
            a.str("target")?,
            a.str_or("weight", "weight")?,
        )?),
        "negative_edge_cycle" => json(alg::negative_edge_cycle(s, a.str_or("weight", "weight")?)?),
        "eccentricity" => {
            let (v, all) = (a.opt_str("v")?, alg::eccentricity(s, weighted(true)?)?);
            match v {
                None => json(all),
                Some(v) => match all.get(v) {
                    Some(e) => json(*e),
                    None => return Err(chronograph_core::Error::NodeNotFound(v.into()).into()),
                },
            }
        }
        "diameter" => json(alg::diameter(s, weighted(true)?)?),
        "radius" => json(alg::radius(s, weighted(true)?)?),
        "center" => json(alg::center(s, weighted(true)?)?),
        "periphery" => json(alg::periphery(s, weighted(true)?)?),
        "barycenter" => json(alg::barycenter(s, weighted(true)?)?),
        "average_shortest_path_length" => {
            json(alg::average_shortest_path_length(s, weighted(true)?)?)
        }
        "wiener_index" => json(alg::wiener_index(s, weighted(true)?)?),
        "global_efficiency" => json(alg::global_efficiency(s)?),
        "effective_diameter" => json(alg::effective_diameter(
            s,
            a.f64_or("alpha", 0.9)?,
            a.bool_or("exact", false)?,
            a.u32_or("log2m", 10)?,
            a.u64_or("seed", 0)?,
        )?),
        "bfs" => json(chronograph_core::bfs(s, a.str("source")?)?),
        "dfs" => json(chronograph_core::dfs(s, a.str("source")?)?),
        "bfs_edges" => json(alg::bfs_edges(
            s,
            a.str("source")?,
            a.bool_or("reverse", false)?,
            a.opt_usize("depth_limit")?,
        )?),
        "bfs_layers" => json(alg::bfs_layers(s, &a.strings("sources")?)?),
        "dfs_preorder_nodes" => json(alg::dfs_preorder_nodes(
            s,
            a.opt_str("source")?,
            a.opt_usize("depth_limit")?,
        )?),
        "descendants" => json(alg::descendants(s, a.str("node")?)?),
        "ancestors" => json(alg::ancestors(s, a.str("node")?)?),
        "has_path" => json(alg::has_path(s, a.str("source")?, a.str("target")?)?),
        "random_walks" => {
            let start = a.opt_strings("start")?;
            json(alg::random_walks(
                s,
                a.usize("walk_length")?,
                a.usize_or("walks_per_node", 1)?,
                a.u64_or("seed", 0)?,
                weighted(false)?,
                start.as_deref(),
            )?)
        }
        "find_cycle" => json(alg::find_cycle(s, a.opt_str("source")?)?),
        "simple_cycles" => json(alg::simple_cycles(
            s,
            a.opt_usize("length_bound")?,
            a.opt_usize("limit")?,
        )?),
        "cycle_basis" => json(alg::cycle_basis(s, a.opt_str("root")?)?),
        "minimum_cycle_basis" => json(alg::minimum_cycle_basis(s, weighted(true)?)?),
        "girth" => json(alg::girth(s)?),
        "is_eulerian" => json(alg::is_eulerian(s)?),
        "eulerian_circuit" => json(alg::eulerian_circuit(s, a.opt_str("source")?)?),
        "eulerian_path" => json(alg::eulerian_path(s, a.opt_str("source")?)?),
        "is_directed_acyclic_graph" => json(alg::is_directed_acyclic_graph(s)),
        "topological_sort" => json(chronograph_core::topological_sort(s)?),
        "topological_generations" => json(alg::topological_generations(s)?),
        "dag_longest_path" => json(alg::dag_longest_path(s, weighted(true)?)?),
        "dag_longest_path_length" => json(alg::dag_longest_path_length(s, weighted(true)?)?),
        "maximum_flow" => {
            let (value, flows) = alg::maximum_flow(s, a.str("source")?, a.str("sink")?)?;
            Output::Value(obj([("value", uint(value)), ("flows", flows.to_json())]))
        }
        "maximum_flow_value" => json(alg::maximum_flow_value(
            s,
            a.str("source")?,
            a.str("sink")?,
        )?),
        "minimum_cut" => {
            let (value, halves) = alg::minimum_cut(s, a.str("source")?, a.str("sink")?)?;
            cut(value, halves)
        }
        "edge_connectivity" => json(alg::edge_connectivity(s, a.opt_str("s")?, a.opt_str("t")?)?),
        "node_connectivity" => json(alg::node_connectivity(s, a.opt_str("s")?, a.opt_str("t")?)?),
        "minimum_edge_cut" => json(alg::minimum_edge_cut(s, a.opt_str("s")?, a.opt_str("t")?)?),
        "minimum_node_cut" => json(alg::minimum_node_cut(s, a.opt_str("s")?, a.opt_str("t")?)?),
        "stoer_wagner" => {
            let (value, halves) = alg::stoer_wagner(s, weighted(true)?)?;
            cut(value, halves)
        }
        "multicommodity_flow" => Output::Value(crate::exact::multicommodity_flow(s, a)?),
        "min_cost_flow" => Output::Value(min_cost_flow(s, a)?),
        "minimum_spanning_forest" => json(chronograph_core::minimum_spanning_forest(s)?),
        "minimum_spanning_edges" => json(alg::minimum_spanning_edges(
            s,
            a.str_or("weight", "weight")?,
        )?),
        "maximum_spanning_edges" => json(alg::maximum_spanning_edges(
            s,
            a.str_or("weight", "weight")?,
        )?),
        "minimum_spanning_arborescence" => {
            json(alg::minimum_spanning_arborescence(s, a.opt_str("root")?)?)
        }
        "steiner_tree" => json(alg::steiner_tree(
            s,
            &a.strings("terminals")?,
            a.opt_str("method")?,
        )?),
        "is_tree" => json(alg::is_tree(s)?),
        "is_forest" => json(alg::is_forest(s)?),
        "number_of_spanning_trees" => json(alg::number_of_spanning_trees(
            s,
            a.opt_str("root")?,
            weighted(false)?,
        )?),
        "max_weight_matching" => json(alg::max_weight_matching(
            s,
            a.bool_or("maxcardinality", false)?,
            weighted(true)?,
        )?),
        "min_weight_matching" => json(alg::min_weight_matching(s, weighted(true)?)?),
        "maximal_matching" => json(alg::maximal_matching(s)?),
        "traveling_salesman_problem" => {
            let nodes = a.opt_strings("nodes")?;
            let method = match a.opt_str("method")? {
                Some(m) => alg::TspMethod::parse(m)?,
                None if s.is_directed() => alg::TspMethod::TwoOpt,
                None => alg::TspMethod::Christofides,
            };
            json(alg::traveling_salesman_problem(
                s,
                nodes.as_deref(),
                a.bool_or("cycle", true)?,
                method,
                weighted(true)?,
                a.u64_or("seed", 0)?,
            )?)
        }
        "christofides" => json(alg::christofides(s, weighted(true)?)?),
        "greedy_tsp" => json(alg::greedy_tsp(s, a.opt_str("source")?, weighted(true)?)?),
        "hamiltonian_path" => json(alg::hamiltonian_path(s)?),
        "algebraic_connectivity" => json(alg::algebraic_connectivity(
            s,
            weighted(false)?,
            a.bool_or("normalized", false)?,
        )?),
        "fiedler_vector" => json(alg::fiedler_vector(
            s,
            weighted(false)?,
            a.bool_or("normalized", false)?,
        )?),
        "laplacian_spectrum" => json(alg::laplacian_spectrum(
            s,
            weighted(false)?,
            a.bool_or("normalized", false)?,
        )?),
        "adjacency_spectrum" => json(alg::adjacency_spectrum(s, weighted(false)?)?),
        "spectral_ordering" => json(alg::spectral_ordering(
            s,
            weighted(false)?,
            a.bool_or("normalized", false)?,
        )?),
        "density" => json(alg::density(s)),
        "degree_histogram" => json(alg::degree_histogram(s)),
        "degree_assortativity_coefficient" => json(alg::degree_assortativity_coefficient(
            s,
            a.str_or("x", "out")?,
            a.str_or("y", "in")?,
            weighted(false)?,
        )?),
        "overall_reciprocity" => json(alg::overall_reciprocity(s)?),
        "is_regular" => json(alg::is_regular(s)?),
        "is_planar" => json(alg::is_planar(s)?),
        "triadic_census" => json(alg::triadic_census(s)?),
        "constraint" => {
            let nodes = a.opt_strings("nodes")?;
            json(alg::constraint(s, nodes.as_deref(), weighted(false)?)?)
        }
        "common_neighbors" => json(alg::common_neighbors(s, a.str("u")?, a.str("v")?)?),
        "jaccard_coefficient" => json(alg::jaccard_coefficient(
            s,
            a.opt_pairs("pairs")?.as_deref(),
        )?),
        "adamic_adar_index" => json(alg::adamic_adar_index(s, a.opt_pairs("pairs")?.as_deref())?),
        "resource_allocation_index" => json(alg::resource_allocation_index(
            s,
            a.opt_pairs("pairs")?.as_deref(),
        )?),
        "preferential_attachment" => json(alg::preferential_attachment(
            s,
            a.opt_pairs("pairs")?.as_deref(),
        )?),
        "weisfeiler_lehman_graph_hash" => {
            let labels: Option<HashMap<String, String>> =
                a.opt_labels("node_labels")?.map(|pairs| {
                    pairs
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect()
                });
            json(alg::weisfeiler_lehman_graph_hash(
                s,
                a.usize_or("iterations", 3)?,
                a.usize_or("digest_size", 16)?,
                weighted(false)?,
                labels.as_ref(),
            )?)
        }
        "is_isomorphic" => {
            let other = resolve("other")?;
            json(alg::is_isomorphic(s, &other, weighted(false)?)?)
        }
        "earliest_arrival_times" => {
            let start = time(a, "start")?
                .ok_or_else(|| ApiError::request("missing field request.args.start"))?;
            json(alg::earliest_arrival_times(
                s,
                a.str("source")?,
                &start,
                time(a, "end")?.as_ref(),
                a.str_or("time", "time")?,
                a.str_or("duration", "duration")?,
            )?)
        }
        "earliest_arrival_path" => {
            let start = time(a, "start")?
                .ok_or_else(|| ApiError::request("missing field request.args.start"))?;
            json(alg::earliest_arrival_path(
                s,
                a.str("source")?,
                a.str("target")?,
                &start,
                time(a, "end")?.as_ref(),
                a.str_or("time", "time")?,
                a.str_or("duration", "duration")?,
            )?)
        }
        "shortest_temporal_distances" => json(alg::shortest_temporal_distances(
            s,
            a.str("source")?,
            time(a, "start")?.as_ref(),
            time(a, "end")?.as_ref(),
            a.str_or("time", "time")?,
            a.str_or("duration", "duration")?,
            a.bool_or("hops", false)?,
        )?),
        "circular_layout" => json(alg::circular_layout(
            s,
            a.f64_or("scale", 1.0)?,
            a.point_or("center", (0.0, 0.0))?,
        )?),
        "shell_layout" => {
            let shells = a.opt_groups("nlist")?;
            json(alg::shell_layout(
                s,
                shells.as_deref(),
                a.f64_or("scale", 1.0)?,
                a.point_or("center", (0.0, 0.0))?,
                a.opt_f64("rotate")?,
            )?)
        }
        "random_layout" => json(alg::random_layout(
            s,
            a.point_or("center", (0.0, 0.0))?,
            a.u64_or("seed", 0)?,
        )?),
        "spring_layout" => json(alg::spring_layout(
            s,
            a.opt_f64("k")?,
            a.usize_or("iterations", 50)?,
            a.f64_or("threshold", 1e-4)?,
            weighted(false)?,
            a.f64_or("scale", 1.0)?,
            a.point_or("center", (0.0, 0.0))?,
            a.u64_or("seed", 0)?,
        )?),
        "kamada_kawai_layout" => json(alg::kamada_kawai_layout(
            s,
            a.usize_or("iterations", 300)?,
            weighted(true)?,
            a.f64_or("scale", 1.0)?,
            a.point_or("center", (0.0, 0.0))?,
        )?),
        "spectral_layout" => json(alg::spectral_layout(
            s,
            weighted(false)?,
            a.f64_or("scale", 1.0)?,
            a.point_or("center", (0.0, 0.0))?,
        )?),
        "spiral_layout" => json(alg::spiral_layout(
            s,
            a.f64_or("scale", 1.0)?,
            a.point_or("center", (0.0, 0.0))?,
            a.f64_or("resolution", 0.35)?,
            a.bool_or("equidistant", false)?,
        )?),
        "subgraph" => Output::Snapshot(alg::subgraph(s, &a.strings("nodes")?)?),
        "ego_graph" => Output::Snapshot(alg::ego_graph(
            s,
            a.str("n")?,
            a.u128_or("radius", 1)?,
            a.bool_or("center", true)?,
            a.bool_or("undirected", false)?,
            weighted(false)?,
        )?),
        "complement" => Output::Snapshot(alg::complement(s)?),
        "reverse" => Output::Snapshot(alg::reverse(s)?),
        "line_graph" => Output::Snapshot(alg::line_graph(s, a.str_or("separator", "|")?)?),
        "transitive_closure" => Output::Snapshot(alg::transitive_closure(
            s,
            a.nullable_bool("reflexive", false)?,
        )?),
        "transitive_reduction" => Output::Snapshot(alg::transitive_reduction(s)?),
        // `NAMES` was checked above; every name has an arm (see the tests).
        other => {
            return Err(ApiError::request(format!(
                "algorithm {other:?} is listed but not dispatched"
            )));
        }
    })
}

/// Every graph generator `generate` accepts.
pub(crate) const GENERATORS: &[&str] = &[
    "empty_graph",
    "complete_graph",
    "cycle_graph",
    "path_graph",
    "star_graph",
    "wheel_graph",
    "complete_bipartite_graph",
    "complete_multipartite_graph",
    "turan_graph",
    "circulant_graph",
    "grid_2d_graph",
    "hypercube_graph",
    "ladder_graph",
    "circular_ladder_graph",
    "barbell_graph",
    "lollipop_graph",
    "balanced_tree",
    "full_rary_tree",
    "binomial_tree",
    "karate_club_graph",
    "florentine_families_graph",
    "petersen_graph",
    "krackhardt_kite_graph",
    "caveman_graph",
    "connected_caveman_graph",
    "gnp_random_graph",
    "gnm_random_graph",
    "barabasi_albert_graph",
    "powerlaw_cluster_graph",
    "watts_strogatz_graph",
    "newman_watts_strogatz_graph",
    "random_regular_graph",
    "stochastic_block_model",
    "planted_partition_graph",
    "random_geometric_graph",
    "random_tournament",
    "random_labeled_tree",
    "havel_hakimi_graph",
];

/// Builds a graph with generator `name` (arguments and defaults as in the Python bindings).
pub(crate) fn generate(name: &str, a: &Args) -> Result<Snapshot, ApiError> {
    use alg::generators as g;
    if !GENERATORS.contains(&name) {
        return Err(ApiError::request(format!(
            "unknown generator {name:?} (the \"version\" operation lists them)"
        )));
    }
    let directed = |a: &Args| a.bool_or("directed", false);
    let seed = |a: &Args| a.u64_or("seed", 0);
    Ok(match name {
        "empty_graph" => g::empty_graph(a.usize("n")?, directed(a)?)?,
        "complete_graph" => g::complete_graph(a.usize("n")?, directed(a)?)?,
        "cycle_graph" => g::cycle_graph(a.usize("n")?, directed(a)?)?,
        "path_graph" => g::path_graph(a.usize("n")?, directed(a)?)?,
        "star_graph" => g::star_graph(a.usize("n")?)?,
        "wheel_graph" => g::wheel_graph(a.usize("n")?)?,
        "complete_bipartite_graph" => g::complete_bipartite_graph(a.usize("n1")?, a.usize("n2")?)?,
        "complete_multipartite_graph" => g::complete_multipartite_graph(&a.usizes("sizes")?)?,
        "turan_graph" => g::turan_graph(a.usize("n")?, a.usize("r")?)?,
        "circulant_graph" => {
            let n = a.usize("n")?;
            g::circulant_graph(n, &a.residues("offsets", n)?)?
        }
        "grid_2d_graph" => g::grid_2d_graph(a.usize("m")?, a.usize("n")?)?,
        "hypercube_graph" => g::hypercube_graph(a.usize("n")?)?,
        "ladder_graph" => g::ladder_graph(a.usize("n")?)?,
        "circular_ladder_graph" => g::circular_ladder_graph(a.usize("n")?)?,
        "barbell_graph" => g::barbell_graph(a.usize("m1")?, a.usize("m2")?)?,
        "lollipop_graph" => g::lollipop_graph(a.usize("m")?, a.usize("n")?)?,
        "balanced_tree" => g::balanced_tree(a.usize("r")?, a.usize("h")?)?,
        "full_rary_tree" => g::full_rary_tree(a.usize("r")?, a.usize("n")?)?,
        "binomial_tree" => g::binomial_tree(a.usize("n")?)?,
        "karate_club_graph" => g::karate_club_graph(a.bool_or("weighted", false)?)?,
        "florentine_families_graph" => g::florentine_families_graph()?,
        "petersen_graph" => g::petersen_graph()?,
        "krackhardt_kite_graph" => g::krackhardt_kite_graph()?,
        "caveman_graph" => g::caveman_graph(a.usize("l")?, a.usize("k")?)?,
        "connected_caveman_graph" => g::connected_caveman_graph(a.usize("l")?, a.usize("k")?)?,
        "gnp_random_graph" => {
            g::gnp_random_graph(a.usize("n")?, a.f64("p")?, seed(a)?, directed(a)?)?
        }
        "gnm_random_graph" => {
            g::gnm_random_graph(a.usize("n")?, a.usize("m")?, seed(a)?, directed(a)?)?
        }
        "barabasi_albert_graph" => {
            g::barabasi_albert_graph(a.usize("n")?, a.usize("m")?, seed(a)?)?
        }
        "powerlaw_cluster_graph" => {
            g::powerlaw_cluster_graph(a.usize("n")?, a.usize("m")?, a.f64("p")?, seed(a)?)?
        }
        "watts_strogatz_graph" => {
            g::watts_strogatz_graph(a.usize("n")?, a.usize("k")?, a.f64("p")?, seed(a)?)?
        }
        "newman_watts_strogatz_graph" => {
            g::newman_watts_strogatz_graph(a.usize("n")?, a.usize("k")?, a.f64("p")?, seed(a)?)?
        }
        "random_regular_graph" => g::random_regular_graph(a.usize("d")?, a.usize("n")?, seed(a)?)?,
        "stochastic_block_model" => {
            g::stochastic_block_model(&a.usizes("sizes")?, &a.matrix("p")?, seed(a)?, directed(a)?)?
        }
        "planted_partition_graph" => g::planted_partition_graph(
            a.usize("l")?,
            a.usize("k")?,
            a.f64("p_in")?,
            a.f64("p_out")?,
            seed(a)?,
        )?,
        "random_geometric_graph" => {
            g::random_geometric_graph(a.usize("n")?, a.f64("radius")?, seed(a)?)?
        }
        "random_tournament" => g::random_tournament(a.usize("n")?, seed(a)?)?,
        "random_labeled_tree" => g::random_labeled_tree(a.usize("n")?, seed(a)?)?,
        "havel_hakimi_graph" => g::havel_hakimi_graph(&a.usizes("degree_sequence")?)?,
        other => {
            return Err(ApiError::request(format!(
                "generator {other:?} is listed but not dispatched"
            )));
        }
    })
}
