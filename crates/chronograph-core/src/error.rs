//! Error type shared by all chronograph operations.

use std::fmt;

use crate::lp::LpUnfinished;
use crate::merge::Conflict;

/// Result alias used throughout the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Broad error classes. Bindings map them to host exceptions
/// (`InvalidValue` → `ValueError`, `NotFound` → `KeyError`, `Overflow` → `OverflowError`,
/// `Io` → `OSError`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// Invalid argument, duplicate entity or invalid version relationship.
    InvalidValue,
    /// A referenced node or edge does not exist in the addressed version.
    NotFound,
    /// A numeric limit would be exceeded.
    Overflow,
    /// A repository file could not be read or written, or is locked.
    Io,
    /// The computation was stopped before it was done.
    Cancelled,
}

/// Every failing operation returns one of these and leaves all graphs, snapshots, pending
/// change sets and indexes exactly as they were before the call.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A node identifier was the empty string.
    EmptyNodeId,
    /// `add_node` for an identifier that is already present.
    NodeExists(String),
    /// `add_edge` for an edge that is already present (either orientation if undirected).
    EdgeExists(String, String),
    /// A referenced node is not present in the addressed version.
    NodeNotFound(String),
    /// A referenced edge is not present in the addressed version.
    EdgeNotFound(String, String),
    /// A batch listed the same node twice.
    DuplicateNode(String),
    /// A batch listed the same edge twice (for undirected graphs: in either orientation).
    DuplicateEdge(String, String),
    /// The two objects belong to unrelated lineages (different roots).
    UnrelatedLineage,
    /// An index could not follow a timeline to this version.
    AtVersion {
        /// The requested target.
        version: crate::VersionId,
        /// The error of moving or comparing the index.
        source: Box<Error>,
    },
    /// The target version is not the same version or a descendant of the index version.
    NotDescendant {
        /// Version of the index.
        from: String,
        /// Requested target version.
        to: String,
    },
    /// The version is neither the snapshot, one of its ancestors, nor in the history of a version
    /// merged into it (see [`crate::revert`]).
    NotInHistory {
        /// The requested version.
        version: String,
        /// The snapshot's version.
        snapshot: String,
    },
    /// The operation is only defined for undirected graphs.
    RequiresUndirected,
    /// The index source node does not exist in the target version.
    SourceMissing(String),
    /// Two indexes were built from different sources (or roots).
    SourceMismatch {
        /// Source of the left-hand index.
        left: String,
        /// Source of the right-hand index.
        right: String,
    },
    /// A distance or count exceeded the supported range.
    Overflow(&'static str),
    /// More distinct node identifiers than handles available in one lineage (`2^32 − 1`), or
    /// more nodes than one version can hold (`2^32 − 2`, the most a snapshot stores).
    CapacityExceeded,
    /// A user-provided algorithm reported an error (see [`crate::IncrementalAlgorithm`]).
    Algorithm(String),
    /// Two shortest-path indexes have different directions (see [`crate::Direction`]).
    DirectionMismatch,
    /// Two indexes do not belong together for another reason, which the message gives: they answer
    /// different queries, for example, or have different sinks.
    IndexMismatch(String),
    /// The operation is only defined for directed graphs.
    RequiresDirected,
    /// The graph has a directed cycle; `cycle` lists one, starting and ending at the same node.
    NotAcyclic {
        /// Node IDs of one cycle (`[a, b, ..., a]`; a self-loop is `[a, a]`).
        cycle: Vec<String>,
    },
    /// Serialized input is malformed, truncated, corrupted or of an unsupported version.
    InvalidFormat(String),
    /// A change set or merge could not be applied; nothing was changed. Lists every conflict
    /// (see [`crate::Graph::apply_diff`]).
    MergeConflict(Vec<Conflict>),
    /// An algorithm parameter is outside its valid range (for example a damping factor that is
    /// not in `[0, 1]`).
    InvalidArgument(String),
    /// Two change sets cannot be composed: the second does not start where the first ends (see
    /// [`crate::GraphDiff::then`]).
    IncompatibleDiffs(String),
    /// The two graphs differ in directedness.
    DirectednessMismatch,
    /// The sink of a flow index does not exist in the target version.
    SinkMissing(String),
    /// The operation needs a connected graph (strongly connected if directed); the message says
    /// which.
    NotConnected(String),
    /// An iterative method did not reach its tolerance within the given number of iterations.
    NoConvergence(u32),
    /// The search of an integer program needs more nodes or pivots than it may take. The best answer
    /// so far and the proved bound come with it.
    IntegerProgramUnfinished(Box<LpUnfinished>),
    /// A referenced attribute is not set.
    AttributeNotFound {
        /// The node or edge.
        target: AttrTarget,
        /// The attribute key.
        key: String,
    },
    /// A batch listed the same attribute of the same node or edge twice.
    DuplicateAttribute {
        /// The node or edge.
        target: AttrTarget,
        /// The attribute key.
        key: String,
    },
    /// Shortest paths are undefined because of a cycle of negative total cost; `cycle` lists
    /// its nodes, starting and ending at the same node.
    NegativeCycle(Vec<String>),
    /// A commit replayed by [`crate::rebase`] or [`crate::amend`] does not apply on its new base.
    ReplayConflict {
        /// The original version that could not be replayed.
        version: String,
        /// Its conflicts.
        conflicts: Vec<Conflict>,
    },
    /// A commit would be earlier than its parent, and times must not decrease along history.
    TimeOrder {
        /// The version that was to be replayed ([`crate::rebase`], [`crate::Repository::publish`]), or
        /// `None` for a new commit.
        version: Option<String>,
        /// The timestamp of the commit.
        timestamp: i64,
        /// The time of the version that it was to follow.
        parent: i64,
    },
    /// A repository file or directory could not be read or written.
    Io {
        /// The file or directory.
        path: String,
        /// The operating system's description of the failure.
        message: String,
        /// The native error code, if the operating system supplied one.
        raw_os_error: Option<i32>,
    },
    /// No commit object with this ID is stored in the repository.
    CommitNotFound(String),
    /// The repository has no ref with this name.
    RefNotFound(String),
    /// A ref did not hold the expected commit (the compare-and-swap failed): another writer
    /// moved it. `None` means no ref.
    RefConflict {
        /// The ref name.
        name: String,
        /// The commit the caller expected.
        expected: Option<String>,
        /// The commit found.
        actual: Option<String>,
    },
    /// Moving a ref would drop commits: the history of the new commit does not hold the current
    /// one.
    NotFastForward {
        /// The ref name.
        name: String,
        /// The commit the ref holds.
        current: String,
        /// The commit that does not descend from it.
        new: String,
    },
    /// A server took the commits of a push but refuses to move the ref to them (see
    /// [crate::ServerOptions::with_check]). The ref has not moved.
    PushRejected {
        /// The ref name.
        name: String,
        /// What the check of the server says.
        reason: String,
    },
    /// A lock file (the path) is held by another writer, or was left behind by one that stopped.
    Locked(String),
    /// The edges of a multigraph change through their parallel edges (see
    /// [crate::Graph::add_parallel_edge]), not through the single-edge methods.
    RequiresSimpleGraph,
    /// The operation is only defined for multigraphs ([crate::Graph::new_multi]).
    RequiresMultigraph,
    /// A parallel edge with this key already connects the two nodes.
    ParallelEdgeExists {
        /// One endpoint (the tail if directed).
        u: String,
        /// The other endpoint.
        v: String,
        /// The key.
        key: String,
    },
    /// No parallel edge with this key connects the two nodes.
    ParallelEdgeNotFound {
        /// One endpoint (the tail if directed).
        u: String,
        /// The other endpoint.
        v: String,
        /// The key.
        key: String,
    },
    /// A query (see [`crate::query()`]) is malformed.
    QuerySyntax {
        /// What is wrong.
        message: String,
        /// Byte offset of the problem in the query text.
        position: usize,
    },
    /// A resource limit of a computation was exceeded: the facts or work a
    /// [`crate::datalog::Datalog`] evaluation may spend, the work limit of RDFC-1.0
    /// canonicalization ([`crate::rdf`]) on a dataset built to make it exponential, the commits
    /// that one transfer between repositories copies, or the versions that a merge compares for one
    /// element ([`crate::merge()`]). The message names the limit and the reason.
    LimitExceeded(String),
    /// An RDF document (see [`crate::rdf`]) is malformed.
    RdfSyntax {
        /// What is wrong.
        message: String,
        /// Line of the problem (1-based).
        line: usize,
        /// Column of the problem (1-based, in characters).
        column: usize,
        /// Byte offset of the problem.
        offset: usize,
    },
    /// The computation was stopped by the token it was started with (only [`crate::cancel::run`]
    /// returns this).
    Cancelled {
        /// Whether the time of the token was up; otherwise somebody cancelled it.
        timed_out: bool,
    },
}

/// The node or edge an attribute error refers to (edges as given by the caller).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AttrTarget {
    /// A node, by ID.
    Node(String),
    /// An edge `(u, v)`.
    Edge(String, String),
}

impl fmt::Display for AttrTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AttrTarget::Node(n) => write!(f, "node {n:?}"),
            AttrTarget::Edge(u, v) => write!(f, "edge ({u:?}, {v:?})"),
        }
    }
}

impl Error {
    /// Error for user algorithms (see [`crate::IncrementalAlgorithm`]).
    pub fn algorithm(message: impl Into<String>) -> Self {
        Error::Algorithm(message.into())
    }

    /// Classification used by bindings.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Error::AtVersion { source, .. } => source.kind(),
            Error::NodeNotFound(_)
            | Error::EdgeNotFound(..)
            | Error::AttributeNotFound { .. }
            | Error::CommitNotFound(_)
            | Error::RefNotFound(_)
            | Error::ParallelEdgeNotFound { .. } => ErrorKind::NotFound,
            Error::Overflow(_) | Error::CapacityExceeded | Error::LimitExceeded(_) => {
                ErrorKind::Overflow
            }
            Error::Io { .. } | Error::Locked(_) => ErrorKind::Io,
            Error::Cancelled { .. } => ErrorKind::Cancelled,
            _ => ErrorKind::InvalidValue,
        }
    }
}

/// What is wrong with a commit at `timestamp` on a version whose time is `parent`.
pub(crate) fn too_early(timestamp: i64, parent: i64) -> String {
    format!(
        "timestamp {timestamp} is earlier than {parent}, the time of the parent version; timestamps \
         must not decrease along history"
    )
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::EmptyNodeId => write!(f, "node identifiers must be nonempty strings"),
            Error::NodeExists(n) => write!(f, "node {n:?} already exists"),
            Error::EdgeExists(u, v) => write!(f, "edge ({u:?}, {v:?}) already exists"),
            Error::NodeNotFound(n) => write!(f, "node {n:?} not found"),
            Error::EdgeNotFound(u, v) => write!(f, "edge ({u:?}, {v:?}) not found"),
            Error::DuplicateNode(n) => write!(f, "node {n:?} appears more than once in the batch"),
            Error::DuplicateEdge(u, v) => {
                write!(f, "edge ({u:?}, {v:?}) appears more than once in the batch")
            }
            Error::UnrelatedLineage => write!(f, "objects belong to unrelated version lineages"),
            Error::AtVersion { version, source } => write!(f, "version {version}: {source}"),
            Error::NotDescendant { from, to } => {
                write!(f, "version {to} is not a descendant of version {from}")
            }
            Error::NotInHistory { version, snapshot } => write!(
                f,
                "version {version} is neither an ancestor of version {snapshot} nor merged into \
                 its history"
            ),
            Error::RequiresUndirected => write!(
                f,
                "this operation is only defined for undirected graphs \
                 (for connectivity of a directed graph, request weak connectivity)"
            ),
            Error::SourceMissing(s) => {
                write!(f, "source node {s:?} does not exist in the target version")
            }
            Error::SourceMismatch { left, right } => {
                write!(f, "indexes have different sources ({left:?} vs {right:?})")
            }
            Error::Overflow(what) => write!(f, "{what} overflow"),
            Error::CapacityExceeded => write!(
                f,
                "too many distinct node identifiers in one lineage (at most 4294967295) or \
                 nodes in one version (at most 4294967294)"
            ),
            Error::Algorithm(msg) => write!(f, "algorithm error: {msg}"),
            Error::DirectionMismatch => {
                write!(f, "indexes have different directions (forward vs reverse)")
            }
            Error::IndexMismatch(msg) => write!(f, "indexes do not match: {msg}"),
            Error::RequiresDirected => {
                write!(f, "this operation is only defined for directed graphs")
            }
            Error::NotAcyclic { cycle } => {
                write!(f, "graph has a directed cycle: ")?;
                for (i, n) in cycle.iter().enumerate() {
                    if i > 0 {
                        write!(f, " -> ")?;
                    }
                    write!(f, "{n:?}")?;
                }
                Ok(())
            }
            Error::InvalidFormat(msg) => write!(f, "invalid serialized snapshot: {msg}"),
            Error::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Error::IncompatibleDiffs(msg) => write!(f, "change sets do not compose: {msg}"),
            Error::DirectednessMismatch => {
                write!(f, "one graph is directed and the other undirected")
            }
            Error::SinkMissing(s) => {
                write!(f, "sink node {s:?} does not exist in the target version")
            }
            Error::NotConnected(msg) => write!(f, "{msg}"),
            Error::NoConvergence(n) => {
                write!(f, "the iteration did not converge within {n} iterations")
            }
            Error::IntegerProgramUnfinished(so_far) => write!(f, "{so_far}"),
            Error::AttributeNotFound { target, key } => {
                write!(f, "{target} has no attribute {key:?}")
            }
            Error::DuplicateAttribute { target, key } => write!(
                f,
                "attribute {key:?} of {target} appears more than once in the batch"
            ),
            Error::NegativeCycle(cycle) => {
                write!(f, "graph has a cycle of negative cost: ")?;
                for (i, n) in cycle.iter().enumerate() {
                    if i > 0 {
                        write!(f, " -> ")?;
                    }
                    write!(f, "{n:?}")?;
                }
                Ok(())
            }
            Error::MergeConflict(conflicts) => {
                write!(f, "{} merge conflict(s): ", conflicts.len())?;
                write_conflicts(f, conflicts)
            }
            Error::ReplayConflict { version, conflicts } => {
                write!(
                    f,
                    "version {version} does not apply on the new base: {} conflict(s): ",
                    conflicts.len()
                )?;
                write_conflicts(f, conflicts)
            }
            Error::TimeOrder {
                version,
                timestamp,
                parent,
            } => {
                match version {
                    Some(version) => {
                        write!(f, "version {version} is too early for the new base: ")?
                    }
                    None => write!(f, "invalid argument: ")?,
                }
                f.write_str(&too_early(*timestamp, *parent))
            }
            Error::Io { path, message, .. } => write!(f, "{path}: {message}"),
            Error::CommitNotFound(id) => write!(f, "commit {id} is not in the repository"),
            Error::RefNotFound(name) => write!(f, "the repository has no ref named {name:?}"),
            Error::RefConflict {
                name,
                expected,
                actual,
            } => {
                let show = |c: &Option<String>| c.clone().unwrap_or_else(|| "no commit".into());
                write!(
                    f,
                    "ref {name:?} holds {} instead of {} (another writer moved it)",
                    show(actual),
                    show(expected)
                )
            }
            Error::NotFastForward { name, current, new } => write!(
                f,
                "ref {name:?} holds {current}, from which {new} does not descend (not a \
                 fast-forward)"
            ),
            Error::PushRejected { name, reason } => {
                write!(f, "the server refuses to move ref {name:?}: {reason}")
            }
            Error::Locked(path) => write!(
                f,
                "{path} is locked by another writer; if none is running, delete the lock file"
            ),
            Error::RequiresSimpleGraph => write!(
                f,
                "the edges of a multigraph change through its parallel edges (add_parallel_edge, \
                 remove_parallel_edge, set_parallel_edge)"
            ),
            Error::RequiresMultigraph => {
                write!(f, "this operation is only defined for multigraphs")
            }
            Error::ParallelEdgeExists { u, v, key } => {
                write!(
                    f,
                    "parallel edge ({u:?}, {v:?}) with key {key:?} already exists"
                )
            }
            Error::ParallelEdgeNotFound { u, v, key } => {
                write!(f, "parallel edge ({u:?}, {v:?}) with key {key:?} not found")
            }
            Error::QuerySyntax { message, position } => {
                write!(f, "query syntax error at byte {position}: {message}")
            }
            Error::LimitExceeded(message) => write!(f, "limit exceeded: {message}"),
            Error::RdfSyntax {
                message,
                line,
                column,
                offset,
            } => write!(
                f,
                "RDF syntax error at line {line}, column {column} (byte {offset}): {message}"
            ),
            Error::Cancelled { timed_out: true } => {
                write!(f, "the computation was stopped: its time is up")
            }
            Error::Cancelled { timed_out: false } => write!(f, "the computation was cancelled"),
        }
    }
}

/// Up to three conflicts, then the number of the others.
fn write_conflicts(f: &mut fmt::Formatter<'_>, conflicts: &[Conflict]) -> fmt::Result {
    for (i, c) in conflicts.iter().take(3).enumerate() {
        if i > 0 {
            write!(f, "; ")?;
        }
        write!(f, "{c}")?;
    }
    if conflicts.len() > 3 {
        write!(f, "; and {} more", conflicts.len() - 3)?;
    }
    Ok(())
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::AtVersion { source, .. } => Some(source),
            _ => None,
        }
    }
}
