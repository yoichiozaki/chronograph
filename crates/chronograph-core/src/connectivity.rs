//! Persistent connectivity for undirected graphs (insertion-only incremental).
//!
//! The index is a persistent disjoint-set forest stored in a persistent trie
//! ([`crate::pvec`]): one `(parent, size)` entry per node, union by size, and **no path
//! compression** (queries never mutate shared state). A find follows at most `O(log n)` parent
//! links (union by size), each a persistent-trie read of `O(log_32 n)`, so a query costs
//! `O(log n · log_32 n)`. A union path-copies one trie path (`O(log_32 n)` nodes of 32 entries).
//! Builds label components by BFS so every initial tree has depth one.
//!
//! Advancing to a descendant adds new nodes as singletons and unions inserted edges; weight
//! changes are ignored; any node or edge removal triggers a full rebuild with a reason.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::graph::{SharingReport, Snapshot};
use crate::pvec::{CopyStats, PVec, Slot};
use crate::sssp::{UpdateMode, classify};
use crate::symbols::{Handle, NO_HANDLE};
use crate::version::{VersionId, descendant_path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DsuEntry {
    parent: Handle,
    size: u32,
}

impl Slot for DsuEntry {
    #[inline]
    fn vacant() -> Self {
        DsuEntry {
            parent: NO_HANDLE,
            size: 0,
        }
    }

    #[inline]
    fn is_vacant(&self) -> bool {
        self.parent == NO_HANDLE
    }
}

/// Counters describing how one [`Components`] version was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectivityStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (any kind).
    pub changed_edges: u64,
    /// Adjacency entries examined (builds and rebuilds only; 0 for incremental updates).
    pub scanned_edges: u64,
    /// Nodes added as singleton components (incremental only).
    pub added_nodes: u64,
    /// Unions that merged two different components.
    pub unions: u64,
    /// Parent links followed by finds during the update.
    pub find_steps: u64,
    /// Shared trie nodes copied by path copying (incremental only).
    pub copied_blocks: u64,
}

impl ConnectivityStats {
    fn new(mode: UpdateMode) -> Self {
        ConnectivityStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_edges: 0,
            scanned_edges: 0,
            added_nodes: 0,
            unions: 0,
            find_steps: 0,
            copied_blocks: 0,
        }
    }
}

struct ComponentsInner {
    snapshot: Snapshot,
    dsu: PVec<DsuEntry>,
    count: usize,
    stats: ConnectivityStats,
}

/// Immutable connected-components index of an undirected version. Cloning is `O(1)`.
///
/// ```
/// use chronograph_core::{Graph, UpdateMode, connectivity};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edge("a", "b", 1)?;
/// let c = connectivity(&g.commit("v1"))?;
/// g.add_edge("c", "b", 1)?;
/// let next = c.at(&g.commit("v2"))?;
/// assert_eq!((c.component_count(), next.component_count()), (2, 1));
/// assert!(next.connected("a", "c")? && !c.connected("a", "c")?);
/// assert_eq!(next.mode(), UpdateMode::Incremental);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct Components {
    inner: Arc<ComponentsInner>,
}

impl fmt::Debug for Components {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Components")
            .field("version_id", &self.version_id())
            .field("component_count", &self.inner.count)
            .field("mode", &self.inner.stats.mode)
            .finish()
    }
}

fn find(dsu: &PVec<DsuEntry>, mut x: Handle, steps: &mut u64) -> Handle {
    loop {
        let p = dsu.get(x as usize).expect("node present in index").parent;
        if p == x {
            return x;
        }
        x = p;
        *steps += 1;
    }
}

impl Components {
    /// Builds the index (mode `Build`). Directed graphs are rejected with
    /// `RequiresUndirected` rather than guessing weak or strong connectivity.
    pub fn build(snapshot: &Snapshot) -> Result<Self> {
        if snapshot.is_directed() {
            return Err(Error::RequiresUndirected);
        }
        Ok(Self::full(
            snapshot,
            ConnectivityStats::new(UpdateMode::Build),
        ))
    }

    fn full(snapshot: &Snapshot, mut stats: ConnectivityStats) -> Self {
        let state = snapshot.state();
        let mut dense = vec![DsuEntry::vacant(); state.bound];
        let mut count = 0usize;
        let mut queue = VecDeque::new();
        for (h, _) in state.nodes.iter() {
            let root = h as Handle;
            if !dense[h].is_vacant() {
                continue;
            }
            count += 1;
            dense[h] = DsuEntry {
                parent: root,
                size: 1,
            };
            let mut size = 1u32;
            queue.push_back(root);
            while let Some(x) = queue.pop_front() {
                let out = state.out(x);
                stats.scanned_edges += out.len() as u64;
                for a in out {
                    let slot = &mut dense[a.node as usize];
                    if slot.is_vacant() {
                        *slot = DsuEntry {
                            parent: root,
                            size: 0,
                        };
                        size += 1;
                        queue.push_back(a.node);
                    }
                }
            }
            dense[h].size = size;
        }
        Components {
            inner: Arc::new(ComponentsInner {
                snapshot: snapshot.clone(),
                dsu: PVec::from_dense(&dense),
                count,
                stats,
            }),
        }
    }

    /// Index for `target` (same version or a strict descendant). Same error contract as
    /// [`crate::ShortestPaths::at`].
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        let me = &self.inner.snapshot;
        if !me.same_lineage(target) {
            return Err(Error::UnrelatedLineage);
        }
        if me.same_version(target) {
            return Ok(self.clone());
        }
        let path =
            descendant_path(me.meta(), target.meta()).ok_or_else(|| Error::NotDescendant {
                from: me.version_id().to_string(),
                to: target.version_id().to_string(),
            })?;
        let changes = classify(&path, target, false);
        let mut stats = ConnectivityStats::new(UpdateMode::Rebuild);
        stats.version_steps = path.len() as u64;
        stats.changed_edges = changes.changed_edges;
        if let Some(reason) = changes.reason {
            stats.reason = Some(reason);
            return Ok(Self::full(target, stats));
        }
        stats.mode = UpdateMode::Incremental;
        let mut dsu = self.inner.dsu.clone();
        let mut count = self.inner.count;
        let mut copies = CopyStats::default();
        for &h in &changes.added_nodes {
            dsu.set(h as usize, DsuEntry { parent: h, size: 1 }, &mut copies);
            count += 1;
            stats.added_nodes += 1;
        }
        for &(u, v) in changes.arcs.keys() {
            let ru = find(&dsu, u, &mut stats.find_steps);
            let rv = find(&dsu, v, &mut stats.find_steps);
            if ru == rv {
                continue;
            }
            let (su, sv) = (
                dsu.get(ru as usize).unwrap().size,
                dsu.get(rv as usize).unwrap().size,
            );
            let (big, small) = if su > sv || (su == sv && ru < rv) {
                (ru, rv)
            } else {
                (rv, ru)
            };
            let merged = su
                .checked_add(sv)
                .ok_or(Error::Overflow("component size"))?;
            dsu.set(
                small as usize,
                DsuEntry {
                    parent: big,
                    size: 0,
                },
                &mut copies,
            );
            dsu.set(
                big as usize,
                DsuEntry {
                    parent: big,
                    size: merged,
                },
                &mut copies,
            );
            count -= 1;
            stats.unions += 1;
        }
        stats.copied_blocks = copies.copied;
        Ok(Components {
            inner: Arc::new(ComponentsInner {
                snapshot: target.clone(),
                dsu,
                count,
                stats,
            }),
        })
    }

    /// Whether `u` and `v` are connected (a node is connected to itself). `NodeNotFound` if
    /// either is not in this version.
    pub fn connected(&self, u: &str, v: &str) -> Result<bool> {
        let snap = &self.inner.snapshot;
        let (hu, hv) = (snap.resolve(u)?, snap.resolve(v)?);
        let mut steps = 0;
        Ok(find(&self.inner.dsu, hu, &mut steps) == find(&self.inner.dsu, hv, &mut steps))
    }

    /// Number of connected components (isolated nodes count as components).
    pub fn component_count(&self) -> usize {
        self.inner.count
    }

    /// Version this index describes.
    pub fn version_id(&self) -> VersionId {
        self.inner.snapshot.version_id()
    }

    /// Snapshot this index describes.
    pub fn snapshot(&self) -> &Snapshot {
        &self.inner.snapshot
    }

    /// How this index was produced.
    pub fn mode(&self) -> UpdateMode {
        self.inner.stats.mode
    }

    /// Work counters of the operation that produced this index.
    pub fn stats(&self) -> &ConnectivityStats {
        &self.inner.stats
    }

    /// Diagnostic: union-find trie sharing with another index of the same lineage.
    pub fn storage_sharing(&self, other: &Components) -> SharingReport {
        let (leaves, shared_leaves) = self.inner.dsu.leaf_sharing(&other.inner.dsu);
        SharingReport {
            leaves,
            shared_leaves,
            buckets: 0,
            shared_buckets: 0,
            trie_nodes: self.inner.dsu.node_count(),
        }
    }
}

/// Builds a connectivity index (alias of [`Components::build`]).
pub fn connectivity(snapshot: &Snapshot) -> Result<Components> {
    Components::build(snapshot)
}
