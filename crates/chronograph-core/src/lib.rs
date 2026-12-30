//! # Chronograph core
//!
//! Versioned graph computation: build a weighted graph, commit immutable [`Snapshot`]s,
//! branch cheaply, compare versions with [`diff`], combine branches with [`merge()`], and keep
//! shortest-path ([`ShortestPaths`]) and connectivity ([`Components`]) indexes up to date
//! incrementally.
//!
//! * **Versions**: [`Graph`] is a mutable workspace; [`Graph::commit`] freezes it into an
//!   immutable [`Snapshot`] that shares all storage (`O(1)`), after normalizing the `p` keys
//!   touched since the last commit into its sorted delta (`O(p log p)`). Any snapshot can be
//!   branched in `O(1)`. Lineage queries: [`Snapshot::history`], [`Snapshot::is_ancestor_of`],
//!   [`common_ancestor`].
//! * **Changes**: [`diff`] (net structural difference of any two versions),
//!   [`Graph::apply_diff`] (replay a change set with three-way conflict detection), [`merge()`],
//!   [`merge_changes`] (what a merge would change), and [`Nodes`] for graphs whose nodes are implied
//!   by their edges, like those that hold RDF.
//! * **Incremental indexes**: [`ShortestPaths`] (single source, or single target with
//!   [`Direction::Reverse`]) and [`Components`] (undirected or weak connectivity) move to
//!   descendant versions with `at()`. [`UpdatePolicy::Conservative`] (default) repairs
//!   insertions and cost decreases incrementally and rebuilds otherwise;
//!   [`UpdatePolicy::Dynamic`] repairs removals and cost increases too. Every result records
//!   how it was produced ([`UpdateMode`], stats with work counters and rebuild reasons).
//! * **Algorithms** on snapshots: [`bfs`], [`dfs`], [`shortest_path`],
//!   [`strongly_connected_components`], [`topological_sort`], [`minimum_spanning_forest`].
//! * **Persistence**: [`Snapshot::to_bytes`] / [`Snapshot::from_bytes`], a canonical,
//!   checksummed binary format ([`SNAPSHOT_FORMAT_VERSION`]).
//! * **Extensions**: [`IncrementalAlgorithm`] and [`Index`] let user code maintain its own
//!   per-version state from commit deltas.
//!
//! Every fallible operation returns [`Error`] and leaves all graphs, snapshots and indexes
//! unchanged on failure. Snapshots and indexes are immutable, `Send + Sync`, and cheap to clone.
//!
//! ```
//! use chronograph_core::{Graph, ShortestPaths, UpdateMode};
//!
//! let mut g = Graph::directed();
//! for n in ["Tokyo", "Nagoya", "Osaka", "Fukuoka"] {
//!     g.add_node(n)?;
//! }
//! g.add_edge("Tokyo", "Nagoya", 3)?;
//! g.add_edge("Nagoya", "Osaka", 2)?;
//! g.add_edge("Tokyo", "Osaka", 9)?;
//! g.add_edge("Osaka", "Fukuoka", 4)?;
//! let base = g.commit("baseline");
//! let paths = ShortestPaths::build(&base, "Tokyo")?;
//!
//! let mut express = base.branch();
//! express.add_edge("Tokyo", "Fukuoka", 6)?;
//! let fast = paths.at(&express.commit("new link"))?;
//!
//! assert_eq!(paths.distance_to("Fukuoka")?, Some(9));
//! assert_eq!(fast.distance_to("Fukuoka")?, Some(6));
//! assert_eq!(fast.mode(), UpdateMode::Incremental);
//! # Ok::<(), chronograph_core::Error>(())
//! ```
//!
//! Semantics, complexity and correctness arguments are documented in the repository's
//! `docs/semantics.md` and `docs/algorithms.md`.
#![doc(
    html_logo_url = "https://yoichiozaki.github.io/chronograph/assets/icon.svg",
    html_favicon_url = "https://yoichiozaki.github.io/chronograph/assets/icon.svg"
)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod adjacency;
mod algo;
pub mod algorithms;
mod analytics;
mod attrs;
mod bigint;
mod bulk;
pub mod cancel;
mod codec;
mod connectivity;
mod cores;
pub mod datalog;
mod decided;
mod diff;
mod dominators;
mod dsu;
mod error;
mod extension;
mod flow;
mod fnv;
mod graph;
pub mod incremental;
mod lookup;
pub mod lp;
mod merge;
mod merge_base;
mod msf;
pub mod multi;
mod once;
pub mod ontology;
mod order;
mod plan;
mod pmap;
mod pvec;
pub mod query;
mod rational;
pub mod rdf;
pub mod regex;
mod remote;
mod repo;
mod resolve;
mod rewrite;
mod savepoint;
mod sha256;
mod sha512;
pub mod shacl;
mod slots;
mod spans;
pub mod sparql;
mod sssp;
mod strong;
mod structure;
mod symbols;
mod travel;
mod triangles;
mod version;

pub use algo::{bfs, dfs, shortest_path};
pub use analytics::{LabelPropagation, PageRank, PageRankOptions, label_propagation, pagerank};
pub use attrs::{Attrs, MAX_VALUE_DEPTH, Value};
pub use bigint::BigInt;
pub use codec::FORMAT_VERSION as SNAPSHOT_FORMAT_VERSION;
pub use connectivity::{Components, ConnectivityOptions, ConnectivityStats, connectivity};
pub use cores::{CoreNumbers, CoreStats, core_numbers};
pub use datalog::{
    Datalog, DatalogChanges, DatalogOptions, DatalogPlan, DatalogStats, RulePlan, datalog,
    datalog_explain, datalog_history, datalog_history_with,
};
pub use diff::{
    EdgeAttrDiff, GraphDiff, NodeAttrDiff, ValueChange, common_ancestor, diff, diff_by_content,
    diff_since_common_ancestor,
};
pub use dominators::{DominatorStats, Dominators, dominators};
pub use error::{AttrTarget, Error, ErrorKind, Result};
pub use extension::{
    AttrChange, CommitChanges, DeltaPath, EdgeChange, IncrementalAlgorithm, Index, NodeChange,
    Updated,
};
pub use flow::{FlowStats, MaxFlow, max_flow};
pub use graph::{AttributedEdge, Graph, SharingReport, Snapshot, StorageFootprint, StorageStats};
pub use incremental::{LocalIndex, LocalStats, PageRankIndex, PageRankStats};
pub use merge::{
    Conflict, Nodes, merge, merge_at, merge_bases, merge_changes, merge_changes_with, merge_with,
};
pub use msf::{ForestChange, SpanningForest, SpanningForestStats, spanning_forest};
pub use multi::{ParallelEdge, ParallelState};
pub use plan::{PlanStep, QueryPlan};
pub use query::{
    ExecuteResult, QueryOptions, QueryResult, UpdateCounters, execute, execute_with, query,
    query_with,
};
pub use query::{HistoryStats, QueryHistory, RowSpan, query_history, query_history_with};
pub use query::{QueryChanges, StandingOptions, StandingQuery, StandingStats, standing_query};
pub use rational::Rational;
pub use remote::{
    Connection, Connector, Push, RemoteRepository, RepositoryServer, ServerOptions, TcpConnector,
};
pub use repo::{
    CommitId, CommitInfo, GcOptions, GcReport, PackOptions, PackReport, Remote, RepairReport,
    Repository, VerifyReport,
};
pub use resolve::{MergeOptions, Resolution, Times};
pub use rewrite::{amend, amend_with, rebase, rebase_with, revert, revert_with};
#[doc(hidden)]
pub use savepoint::Savepoint;
pub use sssp::{
    Direction, DistanceChange, ShortestPaths, SsspOptions, SsspStats, UpdateMode, UpdatePolicy,
    sssp,
};
pub use strong::{StrongComponents, StrongStats, strong_components};
pub use structure::{
    WeightedEdge, articulation_points, bridges, dominator_tree, minimum_spanning_forest,
    strongly_connected_components, topological_sort,
};
pub use triangles::{TriangleStats, Triangles, triangles};
pub use version::VersionId;

/// Crate version, shared with the Python package.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The example of the crate's README, run as a documentation test.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[cfg(test)]
mod tests;
