//! # Chronograph core
//!
//! Versioned graph computation: build a weighted graph, commit immutable [`Snapshot`]s,
//! branch cheaply, compare versions with [`diff`], and keep shortest-path
//! ([`ShortestPaths`]) and connectivity ([`Components`]) indexes up to date incrementally.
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
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod algo;
mod codec;
mod connectivity;
mod diff;
mod error;
mod extension;
mod graph;
mod pvec;
mod sssp;
mod structure;
mod symbols;
mod version;

pub use algo::{bfs, dfs, shortest_path};
pub use codec::FORMAT_VERSION as SNAPSHOT_FORMAT_VERSION;
pub use connectivity::{Components, ConnectivityOptions, ConnectivityStats, connectivity};
pub use diff::{GraphDiff, common_ancestor, diff};
pub use error::{Error, ErrorKind, Result};
pub use extension::{
    CommitChanges, DeltaPath, EdgeChange, IncrementalAlgorithm, Index, NodeChange, Updated,
};
pub use graph::{Graph, SharingReport, Snapshot, StorageStats};
pub use sssp::{
    Direction, DistanceChange, ShortestPaths, SsspOptions, SsspStats, UpdateMode, UpdatePolicy,
    sssp,
};
pub use structure::{
    WeightedEdge, minimum_spanning_forest, strongly_connected_components, topological_sort,
};
pub use version::VersionId;

/// Crate version, shared with the Python package.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests;
