//! Public extension surface for user-defined incremental algorithms.
//!
//! Implement [`IncrementalAlgorithm`] and wrap it in an [`Index`]. The library validates
//! lineage and ancestry (same rules as the built-in indexes) and hands your algorithm a
//! consistent [`DeltaPath`] describing the normalized changes between the index version and
//! the target. Algorithms only see immutable [`Snapshot`]s and owned change records; they
//! never touch storage internals. No dynamic dispatch is involved: `Index<A>` is generic.
//!
//! ```
//! use chronograph_core::{DeltaPath, Graph, Index, IncrementalAlgorithm, Result, Snapshot, Updated, UpdateMode};
//!
//! /// Counts edges whose weight is zero.
//! struct ZeroWeightEdges;
//!
//! impl IncrementalAlgorithm for ZeroWeightEdges {
//!     type State = usize;
//!     fn build(&self, view: &Snapshot) -> Result<usize> {
//!         Ok(view.edges().iter().filter(|e| e.2 == 0).count())
//!     }
//!     fn advance(&self, prev: &usize, delta: &DeltaPath<'_>, _target: &Snapshot) -> Result<Updated<usize>> {
//!         let mut n = *prev as i64;
//!         for e in delta.net_edges() {
//!             n -= (e.before == Some(0)) as i64;
//!             n += (e.after == Some(0)) as i64;
//!         }
//!         Ok(Updated::incremental(n as usize))
//!     }
//! }
//!
//! let mut g = Graph::undirected();
//! g.add_nodes(["a", "b", "c"])?;
//! g.add_edge("a", "b", 0)?;
//! let v1 = g.commit("v1");
//! let idx = Index::build(ZeroWeightEdges, &v1)?;
//! g.add_edge("b", "c", 0)?;
//! g.set_weight("a", "b", 4)?;
//! let v2 = idx.at(&g.commit("v2"))?;
//! assert_eq!((*idx.state(), *v2.state()), (1, 1));
//! assert_eq!(v2.mode(), UpdateMode::Incremental);
//! # Ok::<(), chronograph_core::Error>(())
//! ```

use std::fmt;
use std::sync::Arc;

use crate::attrs::Value;
use crate::cancel;
use crate::diff::{EdgeAttrSide, EdgeSide, NodeAttrSide, NodeSide, compose, compose_attrs};
use crate::error::Result;
use crate::graph::Snapshot;
use crate::once::Once;
use crate::sssp::UpdateMode;
use crate::symbols::NamesView;
use crate::version::{VersionId, VersionMeta};

/// A node membership change: `before`/`after` tell whether the node is present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeChange<'a> {
    /// External node ID.
    pub id: &'a str,
    /// Present before the change.
    pub before: bool,
    /// Present after the change.
    pub after: bool,
}

/// An edge change: `None` means absent. Undirected edges appear once with an arbitrary but
/// fixed endpoint order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgeChange<'a> {
    /// Tail (or one endpoint if undirected).
    pub u: &'a str,
    /// Head (or the other endpoint if undirected).
    pub v: &'a str,
    /// Weight before the change.
    pub before: Option<u64>,
    /// Weight after the change.
    pub after: Option<u64>,
}

/// An attribute change of a node (`v` is `None`) or an edge: `None` values mean not set.
/// Undirected edges appear once with an arbitrary but fixed endpoint order, except in
/// [`CommitChanges::attrs`], which lists them with the smaller ID first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttrChange<'a> {
    /// The node, or the tail (one endpoint if undirected) of the edge.
    pub u: &'a str,
    /// The head (or other endpoint) for an edge attribute, `None` for a node attribute.
    pub v: Option<&'a str>,
    /// Attribute key.
    pub key: Arc<str>,
    /// Value before the change.
    pub before: Option<Value>,
    /// Value after the change.
    pub after: Option<Value>,
}

/// Normalized changes of one commit.
#[derive(Clone, Copy)]
pub struct CommitChanges<'a> {
    meta: &'a VersionMeta,
    names: &'a NamesView,
    directed: bool,
}

impl fmt::Debug for CommitChanges<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitChanges")
            .field("version_id", &self.version_id())
            .field("nodes", &self.meta.delta.nodes.len())
            .field("edges", &self.meta.delta.edges.len())
            .finish()
    }
}

impl<'a> CommitChanges<'a> {
    /// Version produced by this commit.
    pub fn version_id(&self) -> VersionId {
        self.meta.id()
    }

    /// Commit message.
    pub fn message(&self) -> &'a str {
        &self.meta.message
    }

    /// The timestamp that was given for this commit (as [`Snapshot::timestamp`]), `None` without
    /// one.
    pub fn timestamp(&self) -> Option<i64> {
        self.meta.timestamp()
    }

    /// The time of this commit, by which [`Snapshot::as_of`] finds it: its timestamp or, without
    /// one, that of its nearest ancestor with a timestamp, which may lie before the version of the
    /// index. `None` if there is no such ancestor. The time is inherited if this is `Some` while
    /// [`CommitChanges::timestamp`] is `None`. It never decreases from one step to the next.
    pub fn time(&self) -> Option<i64> {
        self.meta.time()
    }

    /// Node membership changes (net effect of the commit), in unspecified order.
    pub fn nodes(&self) -> impl Iterator<Item = NodeChange<'a>> + 'a {
        let names = self.names;
        self.meta.delta.nodes.iter().map(move |c| NodeChange {
            id: names.get(c.node),
            before: c.before,
            after: c.after,
        })
    }

    /// Edge changes (net effect of the commit), in unspecified order.
    pub fn edges(&self) -> impl Iterator<Item = EdgeChange<'a>> + 'a {
        let names = self.names;
        self.meta.delta.edges.iter().map(move |c| EdgeChange {
            u: names.get(c.u),
            v: names.get(c.v),
            before: c.before,
            after: c.after,
        })
    }

    /// Attribute changes (net effect of the commit): node attributes first (`v` is `None`),
    /// sorted by node ID and key, then edge attributes, sorted by `(u, v)` and key, with IDs in
    /// UTF-8 byte order and undirected edges listed with `u <= v`. So the sequence depends only
    /// on the changes, not on the order in which IDs were first used. `O(k log k)` for `k`
    /// changes.
    pub fn attrs(&self) -> impl Iterator<Item = AttrChange<'a>> + 'a {
        let (names, directed) = (self.names, self.directed);
        let delta = &self.meta.delta;
        let mut nodes: Vec<AttrChange<'a>> = delta
            .node_attrs()
            .iter()
            .inspect(|_| cancel::poll())
            .map(|c| AttrChange {
                u: names.get(c.node),
                v: None,
                key: c.key.clone(),
                before: c.before.clone(),
                after: c.after.clone(),
            })
            .collect();
        cancel::sort_by(&mut nodes, |x, y| (x.u, &x.key).cmp(&(y.u, &y.key)));
        let mut edges: Vec<AttrChange<'a>> = delta
            .edge_attrs()
            .iter()
            .inspect(|_| cancel::poll())
            .map(|c| {
                let (u, v) = (names.get(c.u), names.get(c.v));
                let (u, v) = if directed || u <= v { (u, v) } else { (v, u) };
                AttrChange {
                    u,
                    v: Some(v),
                    key: c.key.clone(),
                    before: c.before.clone(),
                    after: c.after.clone(),
                }
            })
            .collect();
        cancel::sort_by(&mut edges, |x, y| {
            (x.u, x.v, &x.key).cmp(&(y.u, y.v, &y.key))
        });
        nodes.into_iter().chain(edges)
    }
}

/// Changes between an index version and a descendant target, as normalized per commit.
pub struct DeltaPath<'a> {
    steps: Vec<&'a VersionMeta>,
    names: NamesView,
    directed: bool,
    /// What the steps come to, composed when a net list is first asked for.
    net: Once<(NodeSide, EdgeSide)>,
    net_attrs: Once<(NodeAttrSide, EdgeAttrSide)>,
}

impl fmt::Debug for DeltaPath<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeltaPath")
            .field("version_steps", &self.steps.len())
            .field("directed", &self.directed)
            .finish()
    }
}

impl DeltaPath<'_> {
    /// Number of commits between the index version and the target.
    pub fn version_steps(&self) -> usize {
        self.steps.len()
    }

    /// Whether the graphs are directed.
    pub fn is_directed(&self) -> bool {
        self.directed
    }

    /// Per-commit changes, oldest first. Use these when an algorithm's eligibility depends on
    /// intermediate states (for example "any weight increase on the way").
    pub fn steps(&self) -> impl Iterator<Item = CommitChanges<'_>> + '_ {
        self.steps.iter().map(move |meta| CommitChanges {
            meta,
            names: &self.names,
            directed: self.directed,
        })
    }

    /// Net node changes from the index version to the target (intermediate states that cancel
    /// out are dropped), in unspecified order.
    pub fn net_nodes(&self) -> Vec<NodeChange<'_>> {
        let (nodes, _) = self.net.get_or_init(|| compose(&self.steps));
        nodes
            .iter()
            .inspect(|_| cancel::poll())
            .filter(|(_, (b, a))| b != a)
            .map(|(&h, &(before, after))| NodeChange {
                id: self.names.get(h),
                before,
                after,
            })
            .collect()
    }

    /// Net edge changes from the index version to the target, in unspecified order.
    pub fn net_edges(&self) -> Vec<EdgeChange<'_>> {
        let (_, edges) = self.net.get_or_init(|| compose(&self.steps));
        edges
            .iter()
            .inspect(|_| cancel::poll())
            .filter(|(_, (b, a))| b != a)
            .map(|(&(u, v), &(before, after))| EdgeChange {
                u: self.names.get(u),
                v: self.names.get(v),
                before,
                after,
            })
            .collect()
    }

    /// Net attribute changes from the index version to the target (node attributes have `v:
    /// None`), in unspecified order.
    pub fn net_attrs(&self) -> Vec<AttrChange<'_>> {
        let (nodes, edges) = self.net_attrs.get_or_init(|| compose_attrs(&self.steps));
        let nodes = nodes
            .iter()
            .filter(|(_, (b, a))| b != a)
            .map(|((h, key), (before, after))| AttrChange {
                u: self.names.get(*h),
                v: None,
                key: key.clone(),
                before: before.clone(),
                after: after.clone(),
            });
        let edges =
            edges
                .iter()
                .filter(|(_, (b, a))| b != a)
                .map(|(((u, v), key), (before, after))| AttrChange {
                    u: self.names.get(*u),
                    v: Some(self.names.get(*v)),
                    key: key.clone(),
                    before: before.clone(),
                    after: after.clone(),
                });
        nodes.chain(edges).inspect(|_| cancel::poll()).collect()
    }
}

/// Result of [`IncrementalAlgorithm::advance`].
#[derive(Debug)]
pub struct Updated<S> {
    state: Option<S>,
    mode: UpdateMode,
    reason: Option<String>,
}

impl<S> Updated<S> {
    /// The state was derived incrementally from the previous one.
    pub fn incremental(state: S) -> Self {
        Updated {
            state: Some(state),
            mode: UpdateMode::Incremental,
            reason: None,
        }
    }

    /// The algorithm cannot handle this delta; the library calls `build(target)` and records
    /// `reason`.
    pub fn rebuild(reason: impl Into<String>) -> Self {
        Updated {
            state: None,
            mode: UpdateMode::Rebuild,
            reason: Some(reason.into()),
        }
    }

    /// The algorithm already recomputed the state from scratch.
    pub fn rebuilt(state: S, reason: impl Into<String>) -> Self {
        Updated {
            state: Some(state),
            mode: UpdateMode::Rebuild,
            reason: Some(reason.into()),
        }
    }

    /// Requested mode.
    pub fn mode(&self) -> UpdateMode {
        self.mode
    }

    /// Fallback reason, if any.
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
}

/// A user-defined algorithm whose state can be advanced along version history.
///
/// Implementations receive immutable views only. Returning an error from `build` or
/// `advance` aborts that call; no graph, snapshot or existing index is affected.
pub trait IncrementalAlgorithm: Send + Sync {
    /// Derived state. It must own its data (no borrows of temporary views or iterators).
    type State: Send + Sync + 'static;

    /// Computes the state for `view` from scratch.
    fn build(&self, view: &Snapshot) -> Result<Self::State>;

    /// Derives the state for `target` from `previous`, which is valid for the index version.
    /// `delta` lists the normalized changes on the path from that version to `target`.
    fn advance(
        &self,
        previous: &Self::State,
        delta: &DeltaPath<'_>,
        target: &Snapshot,
    ) -> Result<Updated<Self::State>>;
}

/// A versioned index for a user algorithm. Cloning is `O(1)`.
pub struct Index<A: IncrementalAlgorithm> {
    algorithm: Arc<A>,
    snapshot: Snapshot,
    state: Arc<A::State>,
    mode: UpdateMode,
    reason: Option<Arc<str>>,
    version_steps: u64,
}

impl<A: IncrementalAlgorithm> Clone for Index<A> {
    fn clone(&self) -> Self {
        Index {
            algorithm: self.algorithm.clone(),
            snapshot: self.snapshot.clone(),
            state: self.state.clone(),
            mode: self.mode,
            reason: self.reason.clone(),
            version_steps: self.version_steps,
        }
    }
}

impl<A: IncrementalAlgorithm> fmt::Debug for Index<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Index")
            .field("version_id", &self.snapshot.version_id())
            .field("mode", &self.mode)
            .field("reason", &self.reason)
            .finish()
    }
}

impl<A: IncrementalAlgorithm> Index<A> {
    /// Builds the state for `snapshot` (mode `Build`).
    pub fn build(algorithm: A, snapshot: &Snapshot) -> Result<Self> {
        let state = algorithm.build(snapshot)?;
        Ok(Index {
            algorithm: Arc::new(algorithm),
            snapshot: snapshot.clone(),
            state: Arc::new(state),
            mode: UpdateMode::Build,
            reason: None,
            version_steps: 0,
        })
    }

    /// Index for `target`: the same version (returns a clone) or a strict descendant in the
    /// same lineage (`UnrelatedLineage` / `NotDescendant` otherwise).
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        let Some(steps) = self.snapshot.path_to(target)? else {
            return Ok(self.clone());
        };
        let delta = DeltaPath {
            steps,
            names: target.names(),
            directed: target.is_directed(),
            net: Once::default(),
            net_attrs: Once::default(),
        };
        let version_steps = delta.version_steps() as u64;
        let updated = self.algorithm.advance(&self.state, &delta, target)?;
        let (state, mode) = match updated.state {
            Some(state) => (state, updated.mode),
            None => (self.algorithm.build(target)?, UpdateMode::Rebuild),
        };
        Ok(Index {
            algorithm: self.algorithm.clone(),
            snapshot: target.clone(),
            state: Arc::new(state),
            mode,
            reason: updated.reason.map(Arc::from),
            version_steps,
        })
    }

    /// Current state.
    pub fn state(&self) -> &A::State {
        &self.state
    }

    /// The algorithm instance.
    pub fn algorithm(&self) -> &A {
        &self.algorithm
    }

    /// Snapshot this index describes.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Version this index describes.
    pub fn version_id(&self) -> VersionId {
        self.snapshot.version_id()
    }

    /// How this index was produced.
    pub fn mode(&self) -> UpdateMode {
        self.mode
    }

    /// Fallback reason for rebuilds.
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    /// Commits between the previous index version and this one (0 for a build).
    pub fn version_steps(&self) -> u64 {
        self.version_steps
    }
}
